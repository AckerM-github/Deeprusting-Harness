//! 以 git 为依据、观察一个 turn 在工作树里改了什么 的轻量视图。
//!
//! tracker 直接调用外部 `git`（不依赖任何 git 库）：`status --porcelain=v2 -z`
//! 给出路径与状态，`diff --numstat -z HEAD` 给出增删行数。两条命令都足够便宜，
//! 可以每轮前后各跑一次。
//!
//! 关键不变量：找不到 `git`、根目录不是仓库、或命令超过超时，一律降级为
//! `None`，绝不让工作区观测失败拖垮 turn；本 crate 只读不写工作树。
//!
//! 输出有上限：快照最多保留 [`MAX_FILES`] 个文件、单次 git stdout 最多
//! [`MAX_OUTPUT_BYTES`] 字节；[`diff_path`] 给桌面的「点开看 git diff」用，
//! 按字节预算截断。所有失败都会写 `tracing` 日志，不再静默丢 diff。

mod tracker;

pub use tracker::{
    diff_path, find_git_root, ChangeStatus, FileChange, PathDiff, Snapshot, WorkspaceTracker,
    DEFAULT_TIMEOUT, MAX_DIFF_BYTES, MAX_FILES, MAX_OUTPUT_BYTES,
};
