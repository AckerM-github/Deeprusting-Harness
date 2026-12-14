//! WorkspaceTracker 的集成测试：在真实的临时 git 仓库上验证状态分类与行数统计。
//!
//! 不测解析层的边角输入（那由 porcelain/numstat 的真实 git 输出覆盖），也不
//! 测超时路径——超时依赖机器负载，放在这里会变成不稳定测试。

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use drust_workspace::{
    diff_path, find_git_root, ChangeStatus, Snapshot, WorkspaceTracker, MAX_DIFF_BYTES, MAX_FILES,
};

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

// 回归：脏文件足够多时 git status 的输出会超过管道缓冲。旧实现先等退出再读 stdout，
// 父子进程互相等死、被 1s 超时误杀，整条快照返回 None（表现为“永久无 diff”）。
// 这里用 600 个长路径文件把输出顶到约 80KiB，并要求默认超时内拿到快照。
#[test]
fn a_large_dirty_tree_does_not_deadlock_the_pipe() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path()).with_timeout(Duration::from_secs(10));
    // 文件名保持足够长，600 条记录 (>64KiB) 一定超过 Windows 管道缓冲。
    let suffix = "x".repeat(110);
    for index in 0..600 {
        let name = format!("dirty-{index:03}-{suffix}.txt");
        std::fs::write(dir.path().join(name), "one\n").expect("write");
    }
    let snapshot = tracker.snapshot().expect("大量脏文件时仍应拿到快照");
    assert_eq!(snapshot.len(), MAX_FILES, "文件数要按上限截断");
    assert!(snapshot.truncated(), "超过上限时 must 标记 truncated");
    assert_eq!(
        snapshot.changed_since(&Snapshot::default()).len(),
        MAX_FILES
    );
}

// find_git_root 从任意子目录向上找到仓库根；非仓库目录返回 None。
#[test]
fn find_git_root_walks_up_from_a_subdirectory() {
    let dir = repo();
    let nested = dir.path().join("src").join("deep");
    std::fs::create_dir_all(&nested).expect("mkdir");
    assert_eq!(find_git_root(&nested).as_deref(), Some(dir.path()));
    let outside = tempfile::tempdir().expect("tempdir");
    assert!(find_git_root(outside.path()).is_none());
}

// 单个文件的 diff：桌面「点开看 git diff」的数据源。
#[test]
fn diff_path_returns_a_patch_for_a_modified_file() {
    let dir = repo();
    std::fs::write(dir.path().join("tracked.txt"), "two\n").expect("write");
    let diff = diff_path(dir.path(), "tracked.txt", MAX_DIFF_BYTES).expect("diff");
    assert!(!diff.truncated);
    assert!(diff.text.contains("+++ b/tracked.txt"), "{}", diff.text);
    assert!(diff.text.contains("-one"), "{}", diff.text);
    assert!(diff.text.contains("+two"), "{}", diff.text);
}

// diff 文本按字节预算截断，并保留 truncated 标记（UI 据此提示“已截断”）。
#[test]
fn diff_path_truncates_to_a_byte_budget() {
    let dir = repo();
    let content: String = (0..500).map(|line| format!("line-{line}\n")).collect();
    std::fs::write(dir.path().join("tracked.txt"), content).expect("write");
    let diff = diff_path(dir.path(), "tracked.txt", 64).expect("diff");
    assert!(diff.truncated, "超过预算时必须标记截断");
    assert!(diff.text.len() <= 64, "{} 字节", diff.text.len());
    assert!(diff.bytes > 64);
}

// 未跟踪文件不在 git diff 里；diff_path 要给出（真实 --no-index 或兜底合成的）补丁。
#[test]
fn diff_path_covers_untracked_files() {
    let dir = repo();
    std::fs::write(dir.path().join("fresh.txt"), "hello\n").expect("write");
    let diff = diff_path(dir.path(), "fresh.txt", MAX_DIFF_BYTES).expect("diff");
    assert!(diff.text.contains("+hello"), "{}", diff.text);
}

// 路径越界（绝对路径 / 上跳 / 空）一律拒绝，命令不能被拿来读仓库外的文件。
#[test]
fn diff_path_rejects_paths_outside_the_repository() {
    let dir = repo();
    let absolute = dir.path().join("tracked.txt");
    let absolute = absolute.to_str().expect("utf-8 temp path");
    assert!(diff_path(dir.path(), absolute, MAX_DIFF_BYTES).is_none());
    assert!(diff_path(dir.path(), "../escape.txt", MAX_DIFF_BYTES).is_none());
    assert!(diff_path(dir.path(), "", MAX_DIFF_BYTES).is_none());
}

// 回归：同长度、同行数的二次修改（覆盖写同一行）不能因为 git 的状态与增删行数
// 没变就被当成「本轮没改」；回归前 e2e 第二次写 e2e-workspace-probe.txt 就没有事件。
#[test]
fn same_length_rewrites_are_still_reported_as_changes() {
    let dir = repo();
    let tracker = WorkspaceTracker::new(dir.path());

    // 已跟踪文件：one → two，都是 4 字节，numstat 都是 +1/-1。
    let before = tracker.snapshot().expect("before");
    std::fs::write(dir.path().join("tracked.txt"), "two\n").expect("write");
    let after = tracker.snapshot().expect("after");
    let changed = after.changed_since(&before);
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].path, "tracked.txt");
    assert_eq!(changed[0].status, ChangeStatus::Modified);

    // 未跟踪文件：aaa → bbb，状态仍是 `? `、行数仍是 0，只能靠内容指纹发现。
    std::fs::write(dir.path().join("fresh.txt"), "aaa\n").expect("write");
    let before = tracker.snapshot().expect("before");
    std::fs::write(dir.path().join("fresh.txt"), "bbb\n").expect("write");
    let after = tracker.snapshot().expect("after");
    let changed = after.changed_since(&before);
    assert_eq!(changed.len(), 1, "{changed:?}");
    assert_eq!(changed[0].path, "fresh.txt");
    assert_eq!(changed[0].status, ChangeStatus::Untracked);

    // 什么都没动时连续两张快照相等，不产生事件。
    let again = tracker.snapshot().expect("again");
    assert!(again.changed_since(&after).is_empty());
}
