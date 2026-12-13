//! 读取数据目录：列出会话、定位会话日志、在 turn 边界上 fork 会话。
//!
//! 本模块只读会话日志并折叠出摘要，不做写入（fork 是唯一的例外，它由下层
//! drust-session 完成并只追加一条 `session.forked`）。坏文件/坏 id 一律跳过，
//! 不让单个坏会话拖垮整个列表；子 agent 会话不在这里展示。

use std::path::Path;

use serde::Serialize;

use drust_core::SessionId;
use drust_runtime::drust_session::{fold, read_session, Origin};

use crate::error::{HeadlessError, Result};

/// 会话列表的一行，直接序列化给 CLI 的 JSON 输出。
#[derive(Debug, Clone, Serialize)]
pub struct SessionSummary {
    /// 会话 id。
    pub id: String,
    /// 创建时间，epoch 毫秒。
    pub created_at: i64,
    /// 创建会话时的工作目录。
    pub cwd: String,
    /// 会话使用的 preset。
    pub preset: String,
    /// 创建来源（user / headless / subagent / fork / schedule）。
    pub origin: String,
    /// 持久化消息条数。
    pub messages: usize,
    /// 已折叠事件的最高 seq。
    pub last_seq: u64,
    /// 记录过的标题；没有记录时由首条用户消息推导。
    pub title: Option<String>,
    /// 日志文件路径。
    pub path: String,
}

/// 在某个 turn 边界上 fork 会话，返回新会话 id；`at` 为 `None` 时取最后一个边界。
///
/// 源日志除追加一条 `session.forked` 记录外不会被改动，因此 fork 可审计、原会话
/// 仍可完整回放。
///
/// # Errors
///
/// id 不合法返回 [`HeadlessError::InvalidSessionId`]，会话不存在返回
/// [`HeadlessError::UnknownSession`]，其余下层失败归入 `BadUsage`。
pub fn fork_session(data_dir: &Path, session: &str, at: Option<u64>) -> Result<String> {
    let id = SessionId::parse(session)
        .map_err(|_| HeadlessError::InvalidSessionId(session.to_string()))?;
    let new_id =
        drust_runtime::drust_session::fork(data_dir, &id, at).map_err(|err| match err {
            drust_runtime::drust_session::ForkError::UnknownSession { .. } => {
                HeadlessError::UnknownSession(session.to_string())
            }
            other => HeadlessError::BadUsage(format!("fork failed: {other}")),
        })?;
    Ok(new_id.to_string())
}
/// 列出数据目录下所有可读会话，按创建时间从新到旧排序。
///
/// 读不出来的日志直接跳过，只有列目录本身失败才返回错误。
pub fn list_sessions(data_dir: &Path) -> Result<Vec<SessionSummary>> {
    let dir = crate::paths::sessions_dir(data_dir);
    let mut summaries = Vec::new();
    if !dir.exists() {
        return Ok(summaries);
    }
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };
        let Ok(id) = SessionId::parse(stem) else {
            continue;
        };
        // 读不出来的会话不值得让整个列表失败，跳过它继续列下一个。
        match read_session(&dir, id.clone()) {
            Ok(loaded) => {
                // 子 agent 会话也是真实日志，但属于委派树而不是侧边栏：它们通过父级
                // 的 tool result 与 inspector 展示，这里不列。
                if loaded.header.origin == drust_runtime::drust_session::Origin::Subagent {
                    continue;
                }
                let view = fold(&loaded.header, &loaded.events);
                summaries.push(SessionSummary {
                    id: id.to_string(),
                    created_at: loaded.header.created_at,
                    cwd: loaded.header.cwd.clone(),
                    preset: loaded.header.preset.clone(),
                    origin: origin_name(loaded.header.origin),
                    messages: view.messages.len(),
                    last_seq: view.last_seq,
                    title: view
                        .state
                        .title
                        .clone()
                        .or_else(|| crate::view::derive_title(&view.messages)),
                    path: loaded.path.display().to_string(),
                });
            }
            Err(_) => continue,
        }
    }
    summaries.sort_by_key(|summary| std::cmp::Reverse(summary.created_at));
    Ok(summaries)
}

/// 按文本 id 找到已有会话日志的路径。
///
/// # Errors
///
/// id 不合法返回 [`HeadlessError::InvalidSessionId`]，文件不存在返回
/// [`HeadlessError::UnknownSession`]。
pub fn session_path(data_dir: &Path, id: &str) -> Result<(SessionId, std::path::PathBuf)> {
    let parsed =
        SessionId::parse(id).map_err(|_| HeadlessError::InvalidSessionId(id.to_string()))?;
    let path = crate::paths::sessions_dir(data_dir).join(format!("{parsed}.jsonl"));
    if !path.exists() {
        return Err(HeadlessError::UnknownSession(id.to_string()));
    }
    Ok((parsed, path))
}

// 来源字符串是 JSON 输出的取值，属对外契约，拼写不要随手改。
fn origin_name(origin: Origin) -> String {
    match origin {
        Origin::User => "user",
        Origin::Headless => "headless",
        Origin::Subagent => "subagent",
        Origin::Fork => "fork",
        Origin::Schedule => "schedule",
    }
    .to_string()
}
