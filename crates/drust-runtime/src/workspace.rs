//! 轮级工作区快照：每轮开始前与结束后各取一次 `git status` / `git diff` 快照，
//! 只有状态或增删行数变化的路径才合并成一条 `workspace.changed` 事件。
//!
//! [`WorkspaceService`] 是 runtime-workspace 行提供的类型化服务：它只保存开关与
//! 构造 per-turn watcher 的入口，watcher 的根取会话 header 的 cwd。根目录不是 git
//! 工作树（或机器上没有 git）时退化为「不产生事件」，绝不会把一轮变成失败。
//! 快照只由本模块推进，事件写入统一走 [`SessionWriter`]。

use std::path::PathBuf;

use drust_session::{
    EventIds, EventKind, SessionError, SessionWriter, WorkspaceChangedData, WorkspaceFileData,
};
use drust_workspace::{Snapshot, WorkspaceTracker};

/// 类型化服务：轮级工作区快照与差异记录。
///
/// 是否启用由 runtime-workspace 行的配置与 `RuntimeConfig::workspace_diff`
/// 决定；服务本身不持有工作区状态，每轮通过 [`WorkspaceService::watch_for`] 取一个
/// 新的 [`WorkspaceWatch`]，因此续跑与多会话不会串用快照。
#[derive(Clone, Debug)]
pub struct WorkspaceService {
    enabled: bool,
}

impl WorkspaceService {
    /// 按工作区改动开关构造服务。
    pub fn new(enabled: bool) -> Self {
        Self { enabled }
    }

    /// 服务是否启用；关闭时 [`WorkspaceService::watch_for`] 返回 disabled watcher。
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// 为本轮取一个 watcher：基准快照与会话 header 的 cwd 绑定。
    ///
    /// 根目录取 header 而不是进程 cwd，桌面多会话才不会把改动记到启动目录上；
    /// 服务关闭时返回 [`WorkspaceWatch::disabled`]，调用方无需再判断配置。
    pub fn watch_for(&self, writer: &SessionWriter) -> WorkspaceWatch {
        if !self.enabled {
            return WorkspaceWatch::disabled();
        }
        WorkspaceWatch::new(writer.header().cwd.clone())
    }
}

/// 记录下一轮在工作树里改了什么；对比基准是上一次快照。
pub struct WorkspaceWatch {
    tracker: WorkspaceTracker,
    before: Option<Snapshot>,
}

impl WorkspaceWatch {
    /// 开始观察 `root`；构造时立即取第一张快照作为基准。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let tracker = WorkspaceTracker::new(root);
        let before = tracker.snapshot();
        Self { tracker, before }
    }

    /// 永不记录任何东西的观察者，供显式关闭该功能的调用方使用。
    pub fn disabled() -> Self {
        Self {
            tracker: WorkspaceTracker::new(PathBuf::from(".")),
            before: None,
        }
    }

    /// 根目录是否是 git 工作树，也就是记录是否可能产生事件。
    pub fn is_enabled(&self) -> bool {
        self.before.is_some()
    }

    /// 工作树相对上次快照有变化时追加一条 `workspace.changed` 事件。
    ///
    /// 返回变化的文件数。无论有没有变化都会推进快照：没改动的一轮不留事件，
    /// 下一轮比较的是此刻的树。
    ///
    /// # Errors
    ///
    /// 事件写入失败时透传 [`SessionError`]。
    pub fn record(&mut self, writer: &mut SessionWriter) -> Result<usize, SessionError> {
        // 非 git 工作树没有快照，直接当作「没有变化」；这不是错误。
        let Some(now) = self.tracker.snapshot() else {
            return Ok(0);
        };
        let Some(before) = self.before.as_ref() else {
            self.before = Some(now);
            return Ok(0);
        };
        let changes = now.changed_since(before);
        self.before = Some(now);
        if changes.is_empty() {
            return Ok(0);
        }
        let files = changes
            .into_iter()
            .map(|change| WorkspaceFileData {
                path: change.path,
                status: change.status.as_str().to_string(),
                additions: change.additions,
                deletions: change.deletions,
            })
            .collect::<Vec<_>>();
        let count = files.len();
        writer.append(
            EventIds::default(),
            EventKind::WorkspaceChanged(WorkspaceChangedData { files }),
        )?;
        Ok(count)
    }
}
