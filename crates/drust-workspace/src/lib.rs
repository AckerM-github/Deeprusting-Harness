//! 以 git 为依据、观察一个 turn 在工作树里改了什么 的轻量视图。
//!
//! tracker 直接调用外部 `git`（不依赖任何 git 库）：`status --porcelain=v2 -z`
//! 给出路径与状态，`diff --numstat -z HEAD` 给出增删行数。两条命令都足够便宜，
//! 可以每轮前后各跑一次。
//!
//! 关键不变量：找不到 `git`、根目录不是仓库、或命令超过超时，一律降级为
//! `None`，绝不让工作区观测失败拖垮 turn；本 crate 只读不写工作树。

mod tracker;

pub use tracker::{ChangeStatus, FileChange, Snapshot, WorkspaceTracker, DEFAULT_TIMEOUT};
