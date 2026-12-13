//! WorkspaceTracker 的集成测试：在真实的临时 git 仓库上验证状态分类与行数统计。
//!
//! 不测解析层的边角输入（那由 porcelain/numstat 的真实 git 输出覆盖），也不
//! 测超时路径——超时依赖机器负载，放在这里会变成不稳定测试。

use std::path::Path;
use std::process::Command;

use drust_workspace::{ChangeStatus, WorkspaceTracker};

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        status.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&status.stderr)
    );
}

fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    git(dir.path(), &["init", "-q"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    git(dir.path(), &["config", "user.name", "test"]);
    std::fs::write(dir.path().join("tracked.txt"), "one\n").expect("write");
    std::fs::write(dir.path().join("doomed.txt"), "bye\n").expect("write");
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-qm", "init"]);
    dir
}

#[test]
fn a_clean_repository_has_an_empty_snapshot() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path());
    let snapshot = tracker.snapshot().expect("a repo");
    assert!(snapshot.is_empty());
}

// 修改已有文件：状态为 Modified，增删行数来自 numstat。
#[test]
fn a_modified_file_carries_line_counts() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path());
    let before = tracker.snapshot().expect("before");
    std::fs::write(dir.path().join("tracked.txt"), "one\ntwo\nthree\n").expect("write");
    let after = tracker.snapshot().expect("after");
    let changed = after.changed_since(&before);
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].path, "tracked.txt");
    assert_eq!(changed[0].status, ChangeStatus::Modified);
    assert_eq!(changed[0].additions, 2);
    assert_eq!(changed[0].deletions, 0);
}

// 新增/未跟踪与重命名要能区分：未跟踪走 status 的 `? `，重命名走 `2` 条目。
#[test]
fn new_deleted_and_renamed_paths_are_classified() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path());
    let before = tracker.snapshot().expect("before");
    std::fs::write(dir.path().join("fresh.txt"), "new\n").expect("write");
    git(dir.path(), &["mv", "tracked.txt", "moved.txt"]);
    let after = tracker.snapshot().expect("after");
    let mut paths: Vec<(String, ChangeStatus)> = after
        .changed_since(&before)
        .into_iter()
        .map(|change| (change.path, change.status))
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        vec![
            ("fresh.txt".to_string(), ChangeStatus::Untracked),
            ("moved.txt".to_string(), ChangeStatus::Renamed),
        ]
    );
}

// 删除已跟踪文件：状态为 Deleted，并出现在 changed_since 结果中。
#[test]
fn a_deleted_file_is_classified() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path());
    let before = tracker.snapshot().expect("before");
    std::fs::remove_file(dir.path().join("doomed.txt")).expect("rm");
    let after = tracker.snapshot().expect("after");
    let changed = after.changed_since(&before);
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].path, "doomed.txt");
    assert_eq!(changed[0].status, ChangeStatus::Deleted);
}

// 非 git 目录降级为 None（调用方据此跳过 workspace 事件）。
#[test]
fn a_directory_outside_git_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tracker = WorkspaceTracker::new(dir.path());
    assert!(tracker.snapshot().is_none());
}

// 根目录不存在同样降级为 None，而不是报错或 panic。
#[test]
fn a_missing_root_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tracker = WorkspaceTracker::new(dir.path().join("gone"));
    assert!(tracker.snapshot().is_none());
}
