//! DeepRusting desktop shell.
//!
//! The Rust side is deliberately thin: it owns the data directory, the settings
//! file, and the one running turn. Everything else lives in the crates, where
//! it is testable without a window.

mod approval;
mod commands;
mod question;
mod schedule;
mod settings;
mod state;

use state::AppState;
use tauri::Manager;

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
        .setup(|app| {
            // The approver needs the window handle, which only exists here.
            // Attaching it rebuilds the config so Ask mode has its authority.
            let approver = std::sync::Arc::new(approval::TauriApprover::new(app.handle().clone()));
            app.state::<AppState>().set_approver(approver);
            // 提问器同样需要窗口句柄；挂上之后 ask_user_question 才有回答的人。
            let asker = std::sync::Arc::new(question::TauriAsker::new(app.handle().clone()));
            app.state::<AppState>().set_asker(asker);
            // The schedule ticker starts with the window and stops on exit;
            // schedules only fire while the app is running.
            app.state::<AppState>()
                .start_scheduler(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::approval_decide,
            commands::question_answer,
            commands::settings_get,
            commands::settings_set,
            commands::session_list,
            commands::session_load,
            commands::session_delete,
            commands::session_rename,
            commands::usage_summary,
            commands::session_search,
            commands::schedule_list,
            commands::schedule_create,
            commands::schedule_toggle,
            commands::schedule_delete,
            commands::turn_submit,
            commands::turn_abort,
            commands::turn_status,
            commands::window_control,
            commands::window_is_maximized,
            commands::window_start_drag,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(|handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                handle.state::<AppState>().stop_scheduler();
            }
        }),
        Err(err) => {
            eprintln!("[drust-desktop] failed to build tauri app: {err}");
            std::process::exit(1);
        }
    }
}
