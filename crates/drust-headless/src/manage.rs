//! 会话的删除与重命名，语义与桌面端命令保持一致。
//!
//! 删除只移除 `<id>.jsonl`；重命名以追加一条 `session.title` 事件记录，既不重写
//! 已有日志也不触碰 header。写者锁对两个操作都生效：锁被占用时拒绝，避免在 turn
//! 运行期间删掉正在追加的文件或把标题插到半个事件之后。标题上限与桌面端一致，
//! 超出部分按字符截断而不是报错。

use std::path::Path;

use drust_core::SessionId;
use drust_runtime::drust_session::event::TitleData;
use drust_runtime::drust_session::paths::{lock_file, session_file};
use drust_runtime::drust_session::{EventIds, EventKind, SessionError, SessionWriter};

use crate::error::{HeadlessError, Result};
use crate::paths::sessions_dir;
use crate::view::{load_view, SessionRow};

/// 标题的字符上限，与桌面端保持一致。
const MAX_TITLE_CHARS: usize = 60;

/// 删除一个会话的日志文件。
///
/// 只删 `<id>.jsonl`；锁文件由持有它的写者自行释放，这里不代为清理。
///
/// # Errors
///
/// id 不合法返回 [`HeadlessError::InvalidSessionId`]，会话不存在返回
/// [`HeadlessError::UnknownSession`]，写者锁被占用返回 [`HeadlessError::SessionBusy`]，
/// 删除文件失败时透传 IO 错误。
pub fn delete_session(data_dir: &Path, id: &str) -> Result<()> {
    let parsed = parse_session_id(id)?;
    let dir = sessions_dir(data_dir);
    // 先判锁再判存在，与桌面端一致：锁被占说明某个写者正要继续追加，此时删除
    // 会让它的下一次写入落到已消失的路径上，所以按“正在写入”拒绝。
    if lock_file(&dir, &parsed).exists() {
        return Err(HeadlessError::SessionBusy(id.to_string()));
    }
    let path = session_file(&dir, &parsed);
    if !path.exists() {
        return Err(HeadlessError::UnknownSession(id.to_string()));
    }
    std::fs::remove_file(&path)?;
    Ok(())
}

/// 重命名一个会话：追加一条标题事件，然后返回更新后的会话行。
///
/// 标题会先去掉首尾空白，再按字符截断到 60 个；空标题视为用法错误。
///
/// # Errors
///
/// id 不合法返回 [`HeadlessError::InvalidSessionId`]，标题为空返回
/// [`HeadlessError::BadUsage`]，会话不存在返回 [`HeadlessError::UnknownSession`]，
/// 写者锁被占用返回 [`HeadlessError::SessionBusy`]，其余会话日志错误原样透传。
pub fn rename_session(data_dir: &Path, id: &str, title: &str) -> Result<SessionRow> {
    let parsed = parse_session_id(id)?;
    let title = normalized_title(title)?;
    let dir = sessions_dir(data_dir);
    let path = session_file(&dir, &parsed);
    if !path.exists() {
        return Err(HeadlessError::UnknownSession(id.to_string()));
    }
    let mut writer = SessionWriter::open(&dir, parsed).map_err(|err| map_open_error(err, id))?;
    writer.append(
        EventIds::default(),
        EventKind::SessionTitle(TitleData {
            title,
            source: "user".to_string(),
        }),
    )?;
    // 尽早释放写者锁，后面的读视图不需要它。
    drop(writer);
    let view = load_view(data_dir, id)?;
    Ok(SessionRow {
        id: view.id,
        title: view.title,
        created_at: view.created_at,
        cwd: view.cwd,
        message_count: view.messages.len(),
        last_seq: view.last_seq,
    })
}

// 会话 id 在 headless 各入口的解析口径必须一致，错误里保留调用方给的原文。
fn parse_session_id(raw: &str) -> Result<SessionId> {
    SessionId::parse(raw).map_err(|_| HeadlessError::InvalidSessionId(raw.to_string()))
}

// 标题清洗：trim 判空后再截断，避免 61 个字符的标题被静默拒绝。
fn normalized_title(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(HeadlessError::BadUsage(
            "a session title cannot be empty".to_string(),
        ));
    }
    Ok(trimmed.chars().take(MAX_TITLE_CHARS).collect())
}

// 打开写者时的失败要按调用方语义分类：锁被占是“稍后重试”，日志消失是未知会话。
fn map_open_error(err: SessionError, id: &str) -> HeadlessError {
    match err {
        SessionError::Locked(_) => HeadlessError::SessionBusy(id.to_string()),
        SessionError::Io(io) if io.kind() == std::io::ErrorKind::NotFound => {
            HeadlessError::UnknownSession(id.to_string())
        }
        other => HeadlessError::Session(other),
    }
}
