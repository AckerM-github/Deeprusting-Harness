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

#[test]
fn a_directory_outside_git_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tracker = WorkspaceTracker::new(dir.path());
    assert!(tracker.snapshot().is_none());
}

#[test]
fn a_missing_root_is_skipped() {
    let dir = tempfile::tempdir().expect("tempdir");
    let tracker = WorkspaceTracker::new(dir.path().join("gone"));
    assert!(tracker.snapshot().is_none());
}
