//! 桌面窗口进入后端的唯一通道：一组狭窄的 Tauri 命令，外加无边框窗口控制。
//!
//! 不负责业务逻辑（在 drust-headless / drust-session 里）、审批与提问的状态机
//! （见 state.rs）、计划任务（见 schedule.rs）；这里只做参数校验、调用后端，
//! 并把结果或错误转成前端能消费的 JSON / 字符串。

use drust_core::SessionId;
use drust_headless::{
    list_rows, load_view, run_turn_streaming, search_sessions, CancelToken, SearchResults,
    SessionRow, SessionViewDto, TurnEvent,
};
use drust_session::event::TitleData;
use drust_session::paths::{lock_file, session_file, sessions_dir};
use drust_session::{EventIds, EventKind, SessionWriter};
use drust_telemetry::UsageSummary;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::State;

use crate::question::Reply;
use crate::schedule::Schedule;
use crate::settings::{SandboxLevel, SettingsView};
use crate::state::AppState;

/// 重命名会话允许的最长标题，按字符（不是字节）计。
const MAX_TITLE_CHARS: usize = 60;

/// 一轮对话结束后的回执。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnResult {
    /// 本轮所在的会话 id；请求未指定会话时是新建的会话。
    pub session_id: String,
    /// 运行 id。
    pub run_id: String,
    /// 终态名：`running`、`completed`、`failed` 或 `cancelled`。
    pub status: String,
    /// 最终助手文本。
    pub final_text: String,
}

/// 读取当前设置，但不包含 API key。
#[tauri::command]
pub fn settings_get(state: State<'_, AppState>) -> SettingsView {
    state.settings_view()
}

/// 设置的部分更新补丁。
///
/// 字段为 `None` 表示保持原值，空字符串表示清空该字段。用结构体而不是多个
/// 参数，是因为 Tauri 命令一个参数对应一个 IPC 参数，七个可选参数既难读又会
/// 触发 clippy 的 `too_many_arguments`。
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    /// 模型服务地址。
    pub base_url: Option<String>,
    /// 模型名。
    pub model: Option<String>,
    /// API key；只写不读，设置视图不会回传。
    pub api_key: Option<String>,
    /// 追加到系统提示词的自定义文本。
    pub system: Option<String>,
    /// 执行 shell 前是否需要用户确认。
    pub ask_shell: Option<bool>,
    /// 沙箱级别名；未知值由 SandboxLevel::parse 规范化。
    pub sandbox: Option<String>,
    /// 是否允许异步（后台）代理。
    pub async_agents: Option<bool>,
    /// 是否开启计划模式。
    pub plan_mode: Option<bool>,
}

/// 修改设置：空字符串清空字段，`None` 保持不变。
#[tauri::command]
pub fn settings_set(
    state: State<'_, AppState>,
    patch: SettingsPatch,
) -> Result<SettingsView, String> {
    let SettingsPatch {
        base_url,
        model,
        api_key,
        system,
        ask_shell,
        sandbox,
        async_agents,
        plan_mode,
    } = patch;
    let mut settings = state.settings();
    if let Some(value) = base_url {
        settings.base_url = clean(value);
    }
    if let Some(value) = model {
        settings.model = clean(value);
    }
    if let Some(value) = api_key {
        settings.api_key = clean(value);
    }
    if let Some(value) = system {
        settings.system = clean(value);
    }
    if let Some(value) = ask_shell {
        settings.ask_shell = value;
    }
    // 只存规范化后的名字：未知的传入值（正常对话框不会产生，但手写的 IPC
    // 调用可能）和文件里的非法值一样会被归一成默认级别。
    if let Some(value) = sandbox {
        settings.sandbox = SandboxLevel::parse(&value).name().to_string();
    }
    if let Some(value) = async_agents {
        settings.async_agents = value;
    }
    if let Some(value) = plan_mode {
        settings.plan_mode = value;
    }
    state.update_settings(settings)?;
    Ok(state.settings_view())
}

/// 回答一个待处理的工具确认；id 未知（超时、过期或重复点击）时返回 false。
///
/// 窗口应当为收到的每个 `approval-requested` 作答，但已经消失的 id 只会得到
/// false，不会替别的请求产生一次决定。
#[tauri::command]
pub fn approval_decide(
    state: State<'_, AppState>,
    approval_id: String,
    allowed: bool,
) -> Result<bool, String> {
    let found = state.decide_approval(&approval_id, allowed);
    eprintln!("[drust-desktop] approval_decide {approval_id} allowed={allowed} found={found}");
    Ok(found)
}

/// 回答一个待处理的用户提问。id 不在等待中时返回 false。
///
/// 窗口收到 `question-asked` 后必须回答或跳过；超时、重复点击或过期的
/// 对话框都只是 false，不会凭空产生一个答案。
#[tauri::command]
pub fn question_answer(
    state: State<'_, AppState>,
    question_id: String,
    answer: Option<String>,
    dismissed: bool,
) -> Result<bool, String> {
    let reply = if dismissed {
        Reply::Dismissed
    } else {
        Reply::Answered(answer.unwrap_or_default())
    };
    let found = state.resolve_question(&question_id, reply);
    eprintln!("[drust-desktop] question_answer {question_id} dismissed={dismissed} found={found}");
    Ok(found)
}

/// 列出所有会话，最新的在前。
#[tauri::command]
pub fn session_list(state: State<'_, AppState>) -> Result<Vec<SessionRow>, String> {
    let rows = list_rows(state.data_dir()).map_err(|err| err.to_string());
    match &rows {
        Ok(rows) => eprintln!("[drust-desktop] session_list -> {} rows", rows.len()),
        Err(err) => eprintln!("[drust-desktop] session_list failed: {err}"),
    }
    rows
}

/// 读取一个会话的完整转录。
#[tauri::command]
pub fn session_load(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<SessionViewDto, String> {
    load_view(state.data_dir(), &session_id).map_err(|err| err.to_string())
}

/// 删除一个会话日志；仍有活着的写入者持有锁时拒绝删除。
#[tauri::command]
pub fn session_delete(state: State<'_, AppState>, session_id: String) -> Result<bool, String> {
    let id = SessionId::parse(&session_id).map_err(|err| err.to_string())?;
    let dir = sessions_dir(state.data_dir());
    if lock_file(&dir, &id).exists() {
        return Err("session is being written: try again after the current turn".to_string());
    }
    let path = session_file(&dir, &id);
    if !path.exists() {
        return Err("unknown session".to_string());
    }
    std::fs::remove_file(&path).map_err(|err| err.to_string())?;
    eprintln!("[drust-desktop] session_delete {session_id}");
    Ok(true)
}

/// 通过追加一条 `session.title` 事件来重命名会话。
///
/// 会话头不可变，标题只是日志里的另一条事实。追加期间写入者持有会话锁，
/// 因此重命名不会与正在运行的一轮交错。
#[tauri::command]
pub fn session_rename(
    state: State<'_, AppState>,
    session_id: String,
    title: String,
) -> Result<bool, String> {
    let id = SessionId::parse(&session_id).map_err(|err| err.to_string())?;
    let title = title.trim().to_string();
    if title.is_empty() {
        return Err("a session title cannot be empty".to_string());
    }
    if title.chars().count() > MAX_TITLE_CHARS {
        return Err(format!(
            "a session title cannot be longer than {MAX_TITLE_CHARS} characters"
        ));
    }
    let dir = sessions_dir(state.data_dir());
    let mut writer = SessionWriter::open(&dir, id).map_err(|err| err.to_string())?;
    writer
        .append(
            // `session.title` 是自由事件：属于会话本身，不属于某个 step。
            EventIds::default(),
            EventKind::SessionTitle(TitleData {
                title,
                source: "user".to_string(),
            }),
        )
        .map_err(|err| err.to_string())?;
    drop(writer);
    eprintln!("[drust-desktop] session_rename {session_id}");
    Ok(true)
}

/// 按会话、日期和模型统计的累计用量。
#[tauri::command]
pub fn usage_summary(state: State<'_, AppState>) -> Result<UsageSummary, String> {
    drust_telemetry::summarize(state.data_dir()).map_err(|err| err.to_string())
}

/// 在所有可读的会话日志里做全文搜索。
#[tauri::command]
pub fn session_search(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> Result<SearchResults, String> {
    search_sessions(state.data_dir(), &query, limit).map_err(|err| err.to_string())
}

/// 按插入顺序列出计划任务。
#[tauri::command]
pub fn schedule_list(state: State<'_, AppState>) -> Result<Vec<Schedule>, String> {
    Ok(state.schedules().list())
}

/// 新建计划任务。`every_secs` 与 `at`（UTC 的 `HH:MM`）二选一。
#[tauri::command]
pub fn schedule_create(
    state: State<'_, AppState>,
    prompt: String,
    every_secs: Option<u64>,
    at: Option<String>,
) -> Result<Schedule, String> {
    state.schedules().create(&prompt, every_secs, at)
}

/// 暂停或恢复一个计划任务；省略 `paused` 表示翻转当前状态。
#[tauri::command]
pub fn schedule_toggle(
    state: State<'_, AppState>,
    id: String,
    paused: Option<bool>,
) -> Result<Schedule, String> {
    state.schedules().toggle(&id, paused)
}

/// 删除一个计划任务，返回 id 是否存在。
#[tauri::command]
pub fn schedule_delete(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.schedules().delete(&id)
}

/// 跑一轮对话，把进度事件流式推给窗口。
#[tauri::command]
pub async fn turn_submit(
    state: State<'_, AppState>,
    session_id: Option<String>,
    prompt: String,
    on_event: Channel<TurnEvent>,
) -> Result<TurnResult, String> {
    if prompt.trim().is_empty() {
        return Err("a turn needs a prompt".to_string());
    }
    if !state.begin_turn() {
        return Err("a turn is already running".to_string());
    }
    let result = run(&state, session_id, prompt, on_event).await;
    state.end_turn();
    result
}

/// 中止正在运行的一轮；返回是否确有运行中的轮次。
#[tauri::command]
pub fn turn_abort(state: State<'_, AppState>) -> bool {
    state.abort()
}

/// 当前是否有轮次在跑。
#[tauri::command]
pub fn turn_status(state: State<'_, AppState>) -> bool {
    state.is_running()
}

async fn run(
    state: &AppState,
    session_id: Option<String>,
    prompt: String,
    on_event: Channel<TurnEvent>,
) -> Result<TurnResult, String> {
    let config = state
        .config()
        .ok_or_else(|| "the configuration is unavailable".to_string())?;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
    // 窗口 Channel 不是 Sync，交给转发任务独占；事件循环因此只碰 tokio
    // sender，不要求 Channel 跨任务共享。
    let forwarder = tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            let _ = on_event.send(event);
        }
    });
    let cancel = CancelToken::new();
    state.set_cancel(cancel.clone());
    // 先登记取消令牌再开跑，turn_abort 才能取消这一轮。
    let outcome = run_turn_streaming(&config, &prompt, session_id.as_deref(), tx, cancel).await;
    let _ = forwarder.await;
    let outcome = outcome.map_err(|err| err.to_string())?;
    Ok(TurnResult {
        session_id: outcome.session_id,
        run_id: outcome.run_id,
        status: status_name(outcome.status),
        final_text: outcome.text,
    })
}

// 把内核的 RunStatus 映射成稳定的 IPC 字符串，前端只认这些字面量。
fn status_name(status: drust_headless::RunStatus) -> String {
    match status {
        drust_headless::RunStatus::Running => "running",
        drust_headless::RunStatus::Completed => "completed",
        drust_headless::RunStatus::Failed => "failed",
        drust_headless::RunStatus::Cancelled => "cancelled",
    }
    .to_string()
}

// 统一“清空字段”的约定：trim 后为空视为清空（None），否则存 trim 后的值。
fn clean(value: String) -> Option<String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// 无边框窗口的标题栏按钮：最小化、最大/还原、关闭。
///
/// 做成命令而不是直接暴露 Tauri 窗口 API，是为了让页面除了这三个动作之外
/// 无法对窗口做别的事。
#[tauri::command]
pub fn window_control(window: tauri::WebviewWindow, action: String) -> Result<bool, String> {
    match action.as_str() {
        "minimize" => window.minimize().map_err(|err| err.to_string())?,
        "toggle-maximize" => {
            if window.is_maximized().map_err(|err| err.to_string())? {
                window.unmaximize().map_err(|err| err.to_string())?;
            } else {
                window.maximize().map_err(|err| err.to_string())?;
            }
        }
        "close" => window.close().map_err(|err| err.to_string())?,
        other => return Err(format!("unknown window action: {other}")),
    }
    Ok(true)
}

/// 窗口当前是否最大化，供前端切换图标并去掉外壳圆角。
#[tauri::command]
pub fn window_is_maximized(window: tauri::WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|err| err.to_string())
}

/// 从自绘标题栏开始拖动窗口。
#[tauri::command]
pub fn window_start_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(|err| err.to_string())
}
