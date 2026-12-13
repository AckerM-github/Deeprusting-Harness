//! 每个会话默认携带的内置工具集：文件访问、shell、待办、交付物、目录探查、
//! skill、memory 与 web。
//!
//! 这里只做模块声明与统一注册；每个工具的实现与约束在各子模块文件头说明。
//! 工具不写会话日志：需要落盘的事实通过 `ToolEffect` 交给 turn 循环（见 B6）。

// 各工具的模块声明；顺序不影响注册结果。
mod fs;
mod goal;
mod guard;
mod jobs;
mod memory;
mod persistent_shell;
mod plan;
mod present;
mod shell;
mod skill;
mod todo;
mod web_fetch;
mod workdir;

// 交互类工具：向用户提问。
mod ask_user;

/// 向用户提问并等待回答（由 loop 代为处理，见 `asks_user`）。
pub use ask_user::AskUserQuestion;
/// 文件工具：读、写、编辑、列目录。
pub use fs::{EditFile, ListDir, ReadFile, WriteFile};
/// 结束当前目标（goal）的工具。
pub use goal::Goal;
/// 后台作业（jobs）的启动与查询。
pub use jobs::Jobs;
/// 跨会话记忆的读写。
pub use memory::Memory;
/// 跨调用保留状态的持久 shell。
pub use persistent_shell::PersistentShell;
/// 退出计划模式、切换到执行的工具。
pub use plan::ExitPlanMode;
/// 向宿主展示交付文件。
pub use present::Present;
/// 一次性执行的 shell 工具。
pub use shell::Shell;
/// 加载并管理 skill。
pub use skill::Skill;
/// 写入/更新待办清单。
pub use todo::TodoWrite;
/// 抓取并提取网页正文。
pub use web_fetch::WebFetch;
/// 查看/切换工具调用的工作目录。
pub use workdir::WorkingDirectory;

use std::sync::Arc;

use drust_tools::{Registry, Result, Tool};

/// 把默认工具集注册进给定表。
///
/// # Errors
///
/// 任一工具名非法或重名时返回错误（表可能已被部分写入）。
pub fn register_builtin(registry: &mut Registry) -> Result<()> {
    registry.register_all([
        Arc::new(ReadFile) as Arc<dyn Tool>,
        Arc::new(WriteFile),
        Arc::new(ListDir),
        Arc::new(EditFile),
        Arc::new(Shell),
        Arc::new(PersistentShell),
        Arc::new(TodoWrite),
        Arc::new(Present),
        Arc::new(WorkingDirectory),
        Arc::new(Skill),
        Arc::new(Memory),
        Arc::new(Jobs),
        Arc::new(AskUserQuestion),
        Arc::new(ExitPlanMode),
        Arc::new(Goal),
        Arc::new(WebFetch),
    ])
}

/// 新建一张只含默认工具集的工具表。
///
/// # Errors
///
/// 同 [register_builtin]。
pub fn builtin_registry() -> Result<Registry> {
    let mut registry = Registry::new();
    register_builtin(&mut registry)?;
    Ok(registry)
}

#[cfg(test)]
mod tests {
    // 默认工具集的名字、数量与两个新工具的可达性。
    #[test]
    fn registers_the_default_tool_set() {
        let registry = super::builtin_registry().unwrap();
        assert_eq!(
            registry.names(),
            [
                "ask_user_question",
                "edit_file",
                "exit_plan_mode",
                "goal",
                "jobs",
                "list_dir",
                "memory",
                "present",
                "read_file",
                "shell",
                "shell_persistent",
                "skill",
                "todo_write",
                "web_fetch",
                "working_directory",
                "write_file",
            ]
        );
        assert_eq!(registry.specs().len(), 16);
        // 两个新工具不仅要列出来，还要能按名字取到。
        assert!(registry.get("exit_plan_mode").is_some());
        assert!(registry.get("goal").is_some());
    }
}
