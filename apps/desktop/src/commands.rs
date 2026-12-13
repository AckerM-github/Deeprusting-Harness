//! 桌面窗口进入后端的唯一通道：一组狭窄的 Tauri 命令，外加无边框窗口控制。
//!
//! 不负责业务逻辑（在 drust-headless / drust-session 里）、审批与提问的状态机
//! （见 state.rs）、计划任务（见 schedule.rs）；这里只做参数校验、调用后端，
//! 并把结果或错误转成前端能消费的 JSON / 字符串。

use drust_headless::{
    list_rows, load_view, run_turn_streaming, search_sessions, CancelToken, SearchResults,
    SessionRow, SessionViewDto, TurnEvent,
};
use drust_presets::{inventory, save_plugin_patch, PluginInventory, PluginPatch};
use drust_telemetry::UsageSummary;
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::{AppHandle, Emitter, State};

use crate::question::Reply;
use crate::schedule::Schedule;
use crate::settings::{SandboxLevel, SettingsView};
use crate::slots::{now_millis, RunInfo, SlotKind, TurnEventEnvelope};
use crate::state::AppState;

/* 工作区改动的读取放在独立的 workspace.rs；这里用 #[path] 直接声明子模块，
 * 免得改 lib.rs 的模块列表：lead 只需在 handler 列表里加一行 commands::workspace_diff。 */
#[path = "workspace.rs"]
pub mod workspace;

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
    /// 是否自动给新会话起标题。
    pub auto_title: Option<bool>,
    /// 压缩阈值（token）；0 表示关闭。
    pub compact_threshold: Option<u64>,
    /// 压缩时保留的最近消息条数。
    pub compact_keep_recent: Option<usize>,
    /// 允许压缩所需的最少消息条数。
    pub compact_min_messages: Option<usize>,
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
        auto_title,
        compact_threshold,
        compact_keep_recent,
        compact_min_messages,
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
    if let Some(value) = auto_title {
        settings.auto_title = value;
    }
    // 阈值允许为 0（关闭）；另外两个与压缩算法的假设绑定，超出范围就夹到可用区间，
    // 避免一个手滑的数字让压缩永远不触发或者把最近上下文压没。
    if let Some(value) = compact_threshold {
        settings.compact_threshold = value;
    }
    if let Some(value) = compact_keep_recent {
        settings.compact_keep_recent = value.clamp(1, 50);
    }
    if let Some(value) = compact_min_messages {
        settings.compact_min_messages = value.clamp(1, 20);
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
    session_id: String,
    approval_id: String,
    allowed: bool,
) -> Result<bool, String> {
    let found = state.decide_approval(&session_id, &approval_id, allowed);
    eprintln!(
        "[drust-desktop] approval_decide session={session_id} {approval_id} allowed={allowed} found={found}"
    );
    Ok(found)
}

/// 回答一个待处理的用户提问。id 不在等待中时返回 false。
///
/// 窗口收到 `question-asked` 后必须回答或跳过；超时、重复点击或过期的
/// 对话框都只是 false，不会凭空产生一个答案。
#[tauri::command]
pub fn question_answer(
    state: State<'_, AppState>,
    session_id: String,
    question_id: String,
    answer: Option<String>,
    dismissed: bool,
) -> Result<bool, String> {
    let reply = if dismissed {
        Reply::Dismissed
    } else {
        Reply::Answered(answer.unwrap_or_default())
    };
    let found = state.resolve_question(&session_id, &question_id, reply);
    eprintln!(
        "[drust-desktop] question_answer session={session_id} {question_id} dismissed={dismissed} found={found}"
    );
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
///
/// 语义在 headless 里（`drust_headless::delete_session`），桌面只做错误文本的
/// 转换，免得两处对「会话不存在 / 正在写入」的判断渐渐走偏。
#[tauri::command]
pub fn session_delete(state: State<'_, AppState>, session_id: String) -> Result<bool, String> {
    // 先撤掉内存槽（还在跑就先取消），否则删完文件后那一轮还会继续写回。
    state.sessions().remove(&session_id);
    drust_headless::delete_session(state.data_dir(), &session_id).map_err(|err| err.to_string())?;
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
    drust_headless::rename_session(state.data_dir(), &session_id, &title)
        .map_err(|err| err.to_string())?;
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

/// 新建计划任务。`every_secs` 与 `at`（本地 `HH:MM`）二选一。
///
/// `utc_offset_secs` 是窗口所在时区相对 UTC 的偏移秒数（东正西负），
/// 由 UI 传 `-new Date().getTimezoneOffset() * 60`；老调用方传 `None` 时按 UTC 理解。
#[tauri::command]
pub fn schedule_create(
    state: State<'_, AppState>,
    prompt: String,
    every_secs: Option<u64>,
    at: Option<String>,
    utc_offset_secs: Option<i32>,
) -> Result<Schedule, String> {
    state
        .schedules()
        .create(&prompt, every_secs, at, utc_offset_secs)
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

/// 编辑一个计划任务的提示词与周期；`every_secs` 与 `at` 的语义同 `schedule_create`。
#[tauri::command]
pub fn schedule_update(
    state: State<'_, AppState>,
    id: String,
    prompt: String,
    every_secs: Option<u64>,
    at: Option<String>,
    utc_offset_secs: Option<i32>,
) -> Result<Schedule, String> {
    state
        .schedules()
        .update(&id, &prompt, every_secs, at, utc_offset_secs)
}

/// 取消某个计划任务正在跑的那一轮；返回是否真的取消到了。
#[tauri::command]
pub fn schedule_cancel(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    Ok(state.schedules().cancel(&id))
}

/// 一条插件配置补丁：只带 id 与新配置，其余字段沿用预设里的行。
#[derive(Debug, Clone, serde::Deserialize)]
pub struct PluginPatchInput {
    /// 目标插件 id。
    pub id: String,
    /// 合并进该行 config 的 JSON。
    pub config: serde_json::Value,
}

/// 读出预设的插件清单：行、schema 与工具行的装配预检结果。
#[tauri::command]
pub fn plugins_get(state: State<'_, AppState>) -> Result<PluginInventory, String> {
    inventory(Some(state.data_dir()), "standard").map_err(|err| err.to_string())
}

/// 把界面上改过的插件配置写进数据目录的 plugins.toml，并返回新的清单。
///
/// 写回的是用户层补丁：内置预设不动，下一次装配（下一轮对话）才生效。
#[tauri::command]
pub fn plugins_set(
    state: State<'_, AppState>,
    patches: Vec<PluginPatchInput>,
) -> Result<PluginInventory, String> {
    let patches: Vec<PluginPatch> = patches
        .into_iter()
        .map(|patch| PluginPatch {
            id: patch.id,
            config: patch.config,
        })
        .collect();
    save_plugin_patch(state.data_dir(), "standard", &patches).map_err(|err| err.to_string())?;
    inventory(Some(state.data_dir()), "standard").map_err(|err| err.to_string())
}

/// 跑一轮对话，把进度事件流式推给窗口。
///
/// 每个会话各占一个槽：同一会话不允许并发，不同会话可以同时跑（上限由
/// `MAX_CONCURRENT_TURNS` 决定）。事件走两条路——提交它的这次 IPC 调用仍从
/// Channel 收到，同时再发一条全局 `turn-event`，让后台会话也能被看见。
#[tauri::command]
pub async fn turn_submit(
    app: AppHandle,
    state: State<'_, AppState>,
    session_id: Option<String>,
    prompt: String,
    on_event: Channel<TurnEvent>,
) -> Result<TurnResult, String> {
    if prompt.trim().is_empty() {
        return Err("a turn needs a prompt".to_string());
    }
    // 新会话先占一个草稿键；turn_started 之后事件改按真实 id 路由，结束后再把槽迁过去。
    let key = match &session_id {
        Some(id) => id.clone(),
        None => format!("draft:{}", now_millis()),
    };
    let title = session_id
        .as_deref()
        .and_then(|id| session_title(&state, id));
    let config = state.turn_config(&key, title.as_deref())?;
    let slot = state.sessions().slot_for(&key, config.clone(), title);
    state
        .sessions()
        .begin(&slot, SlotKind::User, now_millis())
        .map_err(|err| err.to_string())?;
    let cancel = CancelToken::new();
    slot.set_cancel(cancel.clone());
    let result = run(
        app,
        &config,
        &key,
        session_id.as_deref(),
        prompt,
        on_event,
        cancel,
    )
    .await;
    state.sessions().end(&slot);
    if session_id.is_none() {
        if let Ok(outcome) = &result {
            state.sessions().rekey(&key, &outcome.session_id);
        }
    }
    // 每次收尾顺手清一遍太久没用过的空槽，避免长期开着的窗口越积越多。
    state.sessions().sweep_idle(std::time::Instant::now());
    result
}

/// 中止一轮：给了会话 id 只停那个会话，省略则停全部（兼容只有一个停止按钮的旧窗口）。
#[tauri::command]
pub fn turn_abort(state: State<'_, AppState>, session_id: Option<String>) -> bool {
    state.sessions().abort_any(session_id.as_deref())
}

/// 指定会话（省略则全局）是否有轮次在跑。
#[tauri::command]
pub fn turn_status(state: State<'_, AppState>, session_id: Option<String>) -> bool {
    state.sessions().is_running(session_id.as_deref())
}

/// 正在运行的会话列表。
#[tauri::command]
pub fn turn_running(state: State<'_, AppState>) -> Vec<RunInfo> {
    state.sessions().running()
}

// 会话标题只用于对话框展示；读不到（新会话、坏文件）就当没有。
fn session_title(state: &AppState, session_id: &str) -> Option<String> {
    list_rows(state.data_dir())
        .ok()?
        .into_iter()
        .find(|row| row.id == session_id)
        .and_then(|row| row.title)
}

async fn run(
    app: AppHandle,
    config: &drust_headless::HeadlessConfig,
    draft_key: &str,
    session_id: Option<&str>,
    prompt: String,
    on_event: Channel<TurnEvent>,
    cancel: CancelToken,
) -> Result<TurnResult, String> {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
    let mut key = draft_key.to_string();
    // 窗口 Channel 不是 Sync，交给转发任务独占；事件循环因此只碰 tokio
    // sender，不要求 Channel 跨任务共享。全局事件在同一条路径上发出，
    // 保证两条通道的 JSON 完全一致。
    let forwarder = tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            if let TurnEvent::TurnStarted { session_id, .. } = &event {
                // 草稿键在 turn_started 之后就不再需要：改用真实会话 id。
                key = session_id.clone();
            }
            let _ = on_event.send(event.clone());
            let _ = app.emit(
                "turn-event",
                TurnEventEnvelope {
                    session_id: &key,
                    event: &event,
                },
            );
        }
    });
    let outcome = run_turn_streaming(config, &prompt, session_id, tx, cancel).await;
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

/// 读取某个会话工作区里一条改动的 git diff（「工作区改动」卡片点开某一行时调用）。
///
/// 会话的 cwd 决定仓库根；真正的 git 调用、超时与体积上限都在 drust-workspace 里。
///
/// 在 lib.rs 的 invoke_handler 里注册为 `workspace_diff`。
#[tauri::command]
pub fn workspace_diff(
    state: State<'_, AppState>,
    session_id: String,
    path: String,
) -> Result<workspace::WorkspaceDiffView, String> {
    workspace::diff_for_session(state.data_dir(), &session_id, &path)
}
