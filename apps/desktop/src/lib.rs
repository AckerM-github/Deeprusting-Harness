//! DeepRusting 桌面外壳。
//!
//! Rust 这一侧刻意保持轻薄：只拥有数据目录、设置文件与当前正在跑的那一个 turn；
//! 其余逻辑都在各 crate 里，不依赖窗口即可测试。

mod approval;
mod commands;
mod question;
mod schedule;
mod settings;
mod slots;
mod state;

use state::AppState;
use tauri::Manager;

/// 构建并运行 Tauri 应用；初始化失败时打印错误并以退出码 1 终止。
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
            // 审批器需要窗口句柄，而句柄只在这里存在。
            // 挂上审批器会重建 config，Ask 模式才具备它的权限。
            let approver = std::sync::Arc::new(approval::TauriApprover::new(app.handle().clone()));
            app.state::<AppState>().set_approver(approver);
            // 提问器同样需要窗口句柄；挂上之后 ask_user_question 才有回答的人。
            let asker = std::sync::Arc::new(question::TauriAsker::new(app.handle().clone()));
            app.state::<AppState>().set_asker(asker);
            // 调度 ticker 随窗口启动、随退出停止；
            // 因此计划任务只在应用运行期间触发。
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
            commands::plugins_get,
            commands::plugins_set,
            commands::session_search,
            commands::workspace_diff,
            commands::schedule_list,
            commands::schedule_create,
            commands::schedule_toggle,
            commands::schedule_delete,
            commands::schedule_update,
            commands::schedule_cancel,
            commands::turn_submit,
            commands::turn_abort,
            commands::turn_status,
            commands::turn_running,
            commands::window_control,
            commands::window_is_maximized,
            commands::window_start_drag,
        ])
        .build(tauri::generate_context!());

    match app {
        Ok(app) => app.run(|handle, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                // 先让每一轮都收到取消，再停 ticker；退出不等待它们收尾，
                // 已写到一半的事件由各自的 writer 负责收口。
                handle.state::<AppState>().sessions().abort_all();
                handle.state::<AppState>().stop_scheduler();
            }
        }),
        Err(err) => {
            eprintln!("[drust-desktop] failed to build tauri app: {err}");
            std::process::exit(1);
        }
    }
}
