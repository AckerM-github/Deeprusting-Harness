//! WorkspaceWatch 的集成测试：两次快照之间 git 工作区的变化被压成一条
//! `workspace.changed` 事件；没有变化不写事件，非 git 目录降级为不记录。

use std::path::Path;
use std::process::Command;

use drust_runtime::drust_core::SessionId;
use drust_runtime::drust_session::{read_session, Origin, SessionHeader, SessionWriter};
use drust_runtime::WorkspaceWatch;

// 用固定身份调用 git，避免依赖开发者本机的 git 配置。
fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=test@example.com", "-c", "user.name=test"])
        .args(args)
        .status()
        .expect("git must be installed for this test");
    assert!(status.success(), "git {args:?} failed in {}", dir.display());
}

// 建一个只有 a.txt 的临时 git 仓库，作为快照基线。
fn repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
    git(dir.path(), &["init", "--quiet"]);
    git(dir.path(), &["add", "a.txt"]);
    git(dir.path(), &["commit", "--quiet", "-m", "init"]);
    dir
}

// 在给定根下建 sessions 目录与会话 writer，事件写到临时目录而不是真实数据目录。
fn writer(root: &Path) -> (SessionId, SessionWriter) {
    let sessions = root.join("sessions");
    std::fs::create_dir_all(&sessions).unwrap();
    let id = SessionId::new();
    let cwd = root.to_string_lossy().to_string();
    let header = SessionHeader::new(
        id.clone(),
        1_700_000_000_000,
        cwd,
        "standard",
        Origin::Headless,
    );
    let writer = SessionWriter::create(&sessions, header).unwrap();
    (id, writer)
}

#[test]
// 两次快照之间改动一个文件，只产生一条 workspace.changed 事件，且带文件路径、
// 修改状态与行数增量。
fn a_change_between_snapshots_becomes_one_workspace_event() {
    let repo = repo();
    let (id, mut writer) = writer(repo.path());
    let sessions = repo.path().join("sessions");
    let mut watch = WorkspaceWatch::new(repo.path());
    assert!(watch.is_enabled());

    std::fs::write(repo.path().join("a.txt"), "one\ntwo\n").unwrap();
    let changed = watch.record(&mut writer).unwrap();
    assert_eq!(changed, 1);

    let loaded = read_session(&sessions, id).unwrap();
    assert_eq!(loaded.events.last().unwrap().name(), "workspace.changed");
    let json = serde_json::to_string(loaded.events.last().unwrap()).unwrap();
    assert!(json.contains("a.txt"), "{json}");
    assert!(json.contains(r#""status":"modified""#), "{json}");
    assert!(json.contains(r#""additions":1"#), "{json}");
}

#[test]
// 工作区没变时 record 返回 0，日志里不新增任何事件。
fn an_unchanged_tree_records_nothing() {
    let repo = repo();
    let (id, mut writer) = writer(repo.path());
    let sessions = repo.path().join("sessions");
    let mut watch = WorkspaceWatch::new(repo.path());

    assert_eq!(watch.record(&mut writer).unwrap(), 0);
    assert_eq!(watch.record(&mut writer).unwrap(), 0);

    let loaded = read_session(&sessions, id).unwrap();
    assert!(loaded.events.is_empty());
}

#[test]
// 非 git 目录：watcher 报告 disabled，record 记 0 且不报错。
fn a_non_git_root_degrades_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut writer) = writer(dir.path());
    let mut watch = WorkspaceWatch::new(dir.path());
    assert!(!watch.is_enabled());
    assert_eq!(watch.record(&mut writer).unwrap(), 0);
}
