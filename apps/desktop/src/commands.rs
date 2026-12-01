//! The window's only way in: a handful of narrow commands, no generic escape
//! hatch. Nothing here can read a file or run a program on behalf of a document.

use drust_headless::{
    list_rows, load_view, run_turn_streaming, CancelToken, SessionRow, SessionViewDto, TurnEvent,
};
use serde::Serialize;
use tauri::ipc::Channel;
use tauri::State;

use crate::settings::SettingsView;
use crate::state::AppState;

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

/// Change settings. An empty string clears a field; omitting it leaves it alone.
#[tauri::command]
pub fn settings_set(
    state: State<'_, AppState>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    system: Option<String>,
) -> Result<SettingsView, String> {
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
    state.update_settings(settings)?;
    Ok(state.settings_view())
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