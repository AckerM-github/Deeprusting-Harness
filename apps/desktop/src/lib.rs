//! DeepRusting desktop shell.
//!
//! The Rust side is deliberately thin: it owns the data directory, the settings
//! file, and the one running turn. Everything else lives in the crates, where
//! it is testable without a window.

mod commands;
mod settings;
mod state;

use state::AppState;

pub fn run() {
    let state = match AppState::new() {
        Ok(state) => state,
        Err(err) => {
            eprintln!("[drust-desktop] cannot start: {err}");
            std::process::exit(1);
        }
    };

    eprintln!("[drust-desktop] data_dir={}", state.data_dir().display());

    let app = tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            commands::settings_get,
            commands::settings_set,
            commands::session_list,
            commands::session_load,
            commands::session_delete,
            commands::session_rename,
            commands::usage_summary,
            commands::session_search,
            commands::turn_submit,
            commands::turn_abort,
            commands::turn_status,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(|_handle, _event| {}),
        Err(err) => {
            eprintln!("[drust-desktop] failed to build tauri app: {err}");
            std::process::exit(1);
        }
    }
}