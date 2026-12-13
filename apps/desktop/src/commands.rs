//! The window's only way in: a handful of narrow commands, no generic escape
//! hatch. Nothing here can read a file or run a program on behalf of a document.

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

/// Longest title a rename accepts, in characters.
const MAX_TITLE_CHARS: usize = 60;

/// What a finished turn reports back.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnResult {
    /// Session the turn ran in, which is new when none was named.
    pub session_id: String,
    /// Run id.
    pub run_id: String,
    /// Terminal status.
    pub status: String,
    /// Final assistant text.
    pub final_text: String,
}

/// Current settings, without the key.
#[tauri::command]
pub fn settings_get(state: State<'_, AppState>) -> SettingsView {
    state.settings_view()
}

/// A partial settings update.
///
/// Omitted (`None`) fields are left alone; an empty string clears a field.
/// This is a struct rather than loose arguments because a Tauri command maps
/// one IPC argument per parameter, and seven optionals would be unreadable
/// (and trip clippy's `too_many_arguments`).
#[derive(Debug, Default, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SettingsPatch {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub system: Option<String>,
    pub ask_shell: Option<bool>,
    pub sandbox: Option<String>,
    pub async_agents: Option<bool>,
    pub plan_mode: Option<bool>,
}

/// Change settings. An empty string clears a field; omitting it leaves it alone.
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
    // Store the canonical name: an unknown incoming value (never the dialog, but
    // possibly a hand-written IPC call) is normalized like a bad file value.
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

/// Answer one pending tool confirmation. Returns false for an unknown id.
///
/// The window is expected to answer every `approval-requested` it receives;
/// an id that is gone (timeout, stale dialog, second click) is simply false.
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

/// Sessions, newest first.
#[tauri::command]
pub fn session_list(state: State<'_, AppState>) -> Result<Vec<SessionRow>, String> {
    let rows = list_rows(state.data_dir()).map_err(|err| err.to_string());
    match &rows {
        Ok(rows) => eprintln!("[drust-desktop] session_list -> {} rows", rows.len()),
        Err(err) => eprintln!("[drust-desktop] session_list failed: {err}"),
    }
    rows
}

/// One session's transcript.
#[tauri::command]
pub fn session_load(
    state: State<'_, AppState>,
    session_id: String,
) -> Result<SessionViewDto, String> {
    load_view(state.data_dir(), &session_id).map_err(|err| err.to_string())
}

/// Delete one session log, unless a live writer holds its lock.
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

/// Rename a session by appending a `session.title` event.
///
/// The header is immutable, so a title is just another fact in the log. The
/// writer holds the session lock for the append, which keeps a rename from
/// interleaving with a running turn.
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
            // `session.title` is a free event: it belongs to the session, not a step.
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

/// Lifetime usage totals, by session, day, and model.
#[tauri::command]
pub fn usage_summary(state: State<'_, AppState>) -> Result<UsageSummary, String> {
    drust_telemetry::summarize(state.data_dir()).map_err(|err| err.to_string())
}

/// Full-text search across every readable session log.
#[tauri::command]
pub fn session_search(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> Result<SearchResults, String> {
    search_sessions(state.data_dir(), &query, limit).map_err(|err| err.to_string())
}

/// Schedules, in insertion order.
#[tauri::command]
pub fn schedule_list(state: State<'_, AppState>) -> Result<Vec<Schedule>, String> {
    Ok(state.schedules().list())
}

/// Add a schedule. `every_secs` and `at` (a UTC `HH:MM`) are exclusive.
#[tauri::command]
pub fn schedule_create(
    state: State<'_, AppState>,
    prompt: String,
    every_secs: Option<u64>,
    at: Option<String>,
) -> Result<Schedule, String> {
    state.schedules().create(&prompt, every_secs, at)
}

/// Pause or resume one schedule; omitting `paused` flips the current state.
#[tauri::command]
pub fn schedule_toggle(
    state: State<'_, AppState>,
    id: String,
    paused: Option<bool>,
) -> Result<Schedule, String> {
    state.schedules().toggle(&id, paused)
}

/// Delete one schedule. Returns whether the id existed.
#[tauri::command]
pub fn schedule_delete(state: State<'_, AppState>, id: String) -> Result<bool, String> {
    state.schedules().delete(&id)
}

/// Run one turn, streaming progress to the window.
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

/// Stop the running turn. Returns whether one was attached.
#[tauri::command]
pub fn turn_abort(state: State<'_, AppState>) -> bool {
    state.abort()
}

/// Whether a turn is in flight.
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
    // The window channel is not Sync, so a forwarder owns it and the loop only
    // ever touches a tokio sender.
    let forwarder = tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            let _ = on_event.send(event);
        }
    });
    let cancel = CancelToken::new();
    state.set_cancel(cancel.clone());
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

fn status_name(status: drust_headless::RunStatus) -> String {
    match status {
        drust_headless::RunStatus::Running => "running",
        drust_headless::RunStatus::Completed => "completed",
        drust_headless::RunStatus::Failed => "failed",
        drust_headless::RunStatus::Cancelled => "cancelled",
    }
    .to_string()
}

fn clean(value: String) -> Option<String> {
    let value = value.trim().to_string();
    if value.is_empty() {
        None
    } else {
        Some(value)
    }
}

/// Window chrome for a frameless window.
///
/// The three buttons are commands rather than exposed Tauri APIs so the page
/// can never do anything with the window besides minimise, toggle, and close.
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

/// Whether the window is currently maximised, so the front end can swap the
/// glyph and drop the shell's rounded corners.
#[tauri::command]
pub fn window_is_maximized(window: tauri::WebviewWindow) -> Result<bool, String> {
    window.is_maximized().map_err(|err| err.to_string())
}

/// Start a native drag from the custom title bar.
#[tauri::command]
pub fn window_start_drag(window: tauri::WebviewWindow) -> Result<(), String> {
    window.start_dragging().map_err(|err| err.to_string())
}
