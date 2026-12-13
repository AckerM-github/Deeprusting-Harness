//! 把一个会话的前缀复制成新会话。
//!
//! fork 是纯日志操作：新日志 = 源 header 的副本（换新 ID，并用 `parent_id` +
//! `fork_at` 指回源会话）+ 源事件中截止到某个“已闭合 turn 边界”的那一段。
//! 源日志从不被改写，只在末尾追加一个 `session.forked` 标记，使血缘在父会话里
//! 也可见。
//!
//! 关键不变量：切点必须落在闭合边界上，否则复制出的历史会缺一个 turn 的尾部；
//! 新文件先写临时文件再 rename，失败时不留半份日志。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use drust_core::SessionId;
use thiserror::Error;

use crate::envelope::{Event, EventIds};
use crate::error::SessionError;
use crate::event::{EventKind, SessionForkedData};
use crate::header::{Origin, SessionHeader};
use crate::paths;
use crate::reader::read_session;
use crate::writer::{SessionWriter, MAX_LINE_BYTES};

/// fork 被拒绝的原因。
#[derive(Debug, Error)]
pub enum ForkError {
    /// 数据目录里没有该 ID 的会话。
    #[error("session {id} not found")]
    UnknownSession {
        /// 请求的 ID。
        id: SessionId,
    },
    /// `at` 不是闭合 turn 的末尾。
    #[error("event {at} is not a turn boundary")]
    NotABoundary {
        /// 显式请求或被默认推算出的 seq。
        at: u64,
    },
    /// `at` 超出日志范围。
    #[error("event {at} is out of range, the session has {len} events")]
    OutOfRange {
        /// 请求的 seq。
        at: u64,
        /// 源日志的事件总数。
        len: usize,
    },
    /// 源日志或其 header 无法理解。
    #[error("cannot fork session: {detail}")]
    Corrupt {
        /// 具体原因。
        detail: String,
    },
    /// 另一个写者持有源会话。
    #[error("session {id} is locked by another writer")]
    Locked {
        /// 被锁住的会话。
        id: SessionId,
    },
    /// 写副本时发生 IO 失败。
    #[error("fork I/O failure: {0}")]
    Io(#[from] std::io::Error),
}

/// 把 `id` 的闭合前缀复制成新会话，返回新会话 ID。
///
/// `at` 是 1-based 事件序号，副本包含事件 `1..=at`。不传 `at` 时落在最后一个
/// 闭合 turn 边界上，从而保留最后一个 `turn.ended` 之后所有完整事件。从未开始
/// 过 turn 的会话只能在 `run.finished` 处 fork，且其后不能还有 turn。
///
/// 源会话会多出一个 `session.forked` 事件；副本 header 中 `origin = fork`、
/// `parent_id = id`、`fork_at = at`。
///
/// # Errors
///
/// 源会话不存在（[ForkError::UnknownSession]）、被其他写者锁定
/// （[ForkError::Locked]）、`at` 越界或不在边界上、header 校验失败、写副本或
/// 追加标记失败时返回错误。追加标记失败时会删除刚写好的副本，避免留下父日志
/// 未曾提及的会话。
pub fn fork(data_dir: &Path, id: &SessionId, at: Option<u64>) -> Result<SessionId, ForkError> {
    let dir = paths::sessions_dir(data_dir);
    // 在整个“快照 + 标记”期间持有源锁，使被复制的前缀与标记描述同一版本日志；
    // 否则并发写者可能在读取与追加标记之间插入新事件，让 `at` 失去意义。
    let mut source =
        SessionWriter::open(&dir, id.clone()).map_err(|err| map_source_error(id, err))?;
    let loaded = read_session(&dir, id.clone()).map_err(|err| map_source_error(id, err))?;

    let at = match at {
        Some(at) => {
            if at == 0 || at > loaded.events.len() as u64 {
                return Err(ForkError::OutOfRange {
                    at,
                    len: loaded.events.len(),
                });
            }
            if !is_boundary(&loaded.events, at as usize) {
                return Err(ForkError::NotABoundary { at });
            }
            at
        }
        None => last_boundary(&loaded.events).ok_or(ForkError::NotABoundary {
            at: loaded.events.len() as u64,
        })?,
    };

    let new_id = SessionId::new();
    let mut header = loaded.header.clone();
    header.id = new_id.clone();
    header.created_at = drust_core::now_ms();
    header.parent_id = Some(id.clone());
    header.fork_at = Some(at);
    header.origin = Origin::Fork;
    header.validate().map_err(|err| ForkError::Corrupt {
        detail: err.to_string(),
    })?;

    let target = paths::session_file(&dir, &new_id);
    if target.exists() {
        return Err(already_exists(&target));
    }
    let tmp = paths::header_tmp_file(&dir, &new_id);
    write_copy(&tmp, &header, &loaded.events[..at as usize])?;
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(ForkError::Io(err));
    }

    let marker = SessionForkedData {
        from: id.as_str().to_string(),
        at_event: at,
        new_session: new_id.as_str().to_string(),
    };
    if let Err(err) = source.append(EventIds::default(), EventKind::SessionForked(marker)) {
        // 不留下一份父日志没有提及的副本：要么两者都在，要么都不在。
        let _ = fs::remove_file(&target);
        return Err(map_source_error(id, err));
    }
    Ok(new_id)
}

/// 判断复制 `events[..len]` 后日志是否停在闭合 turn 上。
///
/// 合格条件：结尾没有未闭合的 turn，且最后一个 turn 级事件是 `turn.ended`；
/// turn 之间写入的完整事件（todo、标题等）留在切点安全的一侧。完全没有 turn 的
/// 前缀只有以 `run.finished` 结尾、且其后不再有 turn 时才算合格——所以这里要
/// 看 `events[len..]` 的后缀，而不只是前缀内部。
fn is_boundary(events: &[Event], len: usize) -> bool {
    if len == 0 || len > events.len() {
        return false;
    }
    let mut turn_open = false;
    let mut saw_turn = false;
    for event in &events[..len] {
        match &event.kind {
            EventKind::TurnStarted(_) => {
                turn_open = true;
                saw_turn = true;
            }
            EventKind::TurnEnded(_) => {
                turn_open = false;
                saw_turn = true;
            }
            _ => {}
        }
    }
    if turn_open {
        return false;
    }
    if saw_turn {
        return true;
    }
    matches!(&events[len - 1].kind, EventKind::RunFinished(_))
        && !events[len..]
            .iter()
            .any(|event| matches!(&event.kind, EventKind::TurnStarted(_)))
}

/// 最后一个闭合边界的 seq；日志里没有这样的边界时返回 `None`。
///
/// 从后往前找：越靠后的边界保留越多历史，是“不指定 at”时的默认语义。
fn last_boundary(events: &[Event]) -> Option<u64> {
    (1..=events.len())
        .rev()
        .find(|len| is_boundary(events, *len))
        .map(|len| len as u64)
}

/// 先写临时文件：新 header 加被复制的事件。
fn write_copy(tmp: &Path, header: &SessionHeader, events: &[Event]) -> Result<(), ForkError> {
    let outcome = write_lines(tmp, header, events);
    if outcome.is_err() {
        let _ = fs::remove_file(tmp);
    }
    outcome
}

/// 与 `SessionWriter::create` 同样的纪律：临时文件先 flush + sync 再 rename，
/// 读侧永远不会看到半份日志。
fn write_lines(tmp: &Path, header: &SessionHeader, events: &[Event]) -> Result<(), ForkError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let header_line = serde_json::to_vec(header).map_err(corrupt)?;
    check_line(header_line.len())?;
    file.write_all(&header_line)?;
    file.write_all(b"\n")?;
    for event in events {
        let line = serde_json::to_vec(event).map_err(corrupt)?;
        check_line(line.len())?;
        file.write_all(&line)?;
        file.write_all(b"\n")?;
    }
    file.flush()?;
    file.sync_all()?;
    Ok(())
}

/// 复制出的单行同样受写侧行长度上限约束，避免产生本 crate 读不回来的日志。
fn check_line(bytes: usize) -> Result<(), ForkError> {
    if bytes > MAX_LINE_BYTES {
        return Err(ForkError::Corrupt {
            detail: format!("a copied line is {bytes} bytes, over the {MAX_LINE_BYTES} byte limit"),
        });
    }
    Ok(())
}

/// 把序列化失败包装成“源日志无法理解”。
fn corrupt(err: serde_json::Error) -> ForkError {
    ForkError::Corrupt {
        detail: err.to_string(),
    }
}

/// 目标文件已存在：用 AlreadyExists 的 IO 错误表达，调用方据 kind 识别。
fn already_exists(path: &Path) -> ForkError {
    ForkError::Io(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        format!("session file {} already exists", path.display()),
    ))
}

/// 把源会话错误映射到 fork 的错误面。
///
/// NotFound 映射为 UnknownSession（对调用方而言“没有这个会话”比“文件不存在”
/// 更有意义），Locked 带上会话 ID，其余归为 Corrupt。
fn map_source_error(id: &SessionId, err: SessionError) -> ForkError {
    match err {
        SessionError::Io(err) if err.kind() == std::io::ErrorKind::NotFound => {
            ForkError::UnknownSession { id: id.clone() }
        }
        SessionError::Io(err) => ForkError::Io(err),
        SessionError::Locked(_) => ForkError::Locked { id: id.clone() },
        other => ForkError::Corrupt {
            detail: other.to_string(),
        },
    }
}
