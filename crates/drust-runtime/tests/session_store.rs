//! 会话存储后端的行为测试：内存实现与落盘实现必须对同一操作给出同样的可见结果。
//!
//! 覆盖 [MemorySessionStore] 的新建/追加/读回、未知 id 报错，以及与
//! [FsSessionStore] 的 header 与事件数一致性；装配行为由 layers.rs 负责。

use std::path::Path;

use drust_core::SessionId;
use drust_runtime::{
    FsSessionStore, MemorySessionStore, RuntimeConfig, RuntimeError, SessionStore,
};
use drust_session::{EventIds, EventKind, Origin, TodoData, TodoWrittenData};

fn config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir)
}

/// 一条 free 关联事件，任何写入器都能追加。
fn todo() -> EventKind {
    EventKind::TodoWritten(TodoWrittenData {
        todos: vec![TodoData {
            content: "todo".to_string(),
            status: "pending".to_string(),
        }],
    })
}

// 新建内存会话 → 追加一条事件 → load 读回，事件与 header 都一致。
#[test]
fn memory_store_creates_appends_and_loads_events() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemorySessionStore::from_config(&config(dir.path()), "test-provider", "test-model");

    let mut writer = store.open(dir.path(), None).expect("new memory session");
    let id = writer.session_id().clone();
    assert_eq!(store.ids(), vec![id.to_string()]);
    writer
        .append(EventIds::default(), todo())
        .expect("append todo");
    drop(writer);

    let loaded = store.load(id.as_str()).expect("load memory session");
    assert_eq!(loaded.header.id, id);
    let names: Vec<&str> = loaded
        .events
        .iter()
        .map(|event| event.kind.name())
        .collect();
    assert_eq!(names, vec!["model.selected", "todo.written"]);
    assert_eq!(
        loaded
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );

    // trait 的 read 与 load 必须看到同一份日志。
    let via_read = store.read(dir.path(), &id).expect("trait read");
    assert_eq!(via_read.events, loaded.events);
    assert_eq!(via_read.header, loaded.header);

    // 写者关闭后可以按 id 重新打开同一个内存会话，编号接着已有事件。
    let mut reopened = store
        .open(dir.path(), Some(id.as_str()))
        .expect("reopen memory session");
    assert_eq!(reopened.last_seq(), 2);
    reopened
        .append(EventIds::default(), todo())
        .expect("append after reopen");
    drop(reopened);
    let loaded = store.load(id.as_str()).expect("reload memory session");
    assert_eq!(loaded.events.len(), 3);
}

// 未知会话与非法 id 分别是 UnknownSession 与 InvalidSessionId，不发明 writer。
#[test]
fn memory_store_rejects_an_unknown_session() {
    let dir = tempfile::tempdir().unwrap();
    let store = MemorySessionStore::from_config(&config(dir.path()), "test-provider", "test-model");
    let missing = SessionId::new();

    match store.open(dir.path(), Some(missing.as_str())) {
        Err(RuntimeError::UnknownSession(reported)) => assert_eq!(reported, missing.to_string()),
        Err(other) => panic!("expected UnknownSession, got {other}"),
        Ok(_) => panic!("expected UnknownSession, got a writer"),
    }
    assert!(matches!(
        store.load(missing.as_str()),
        Err(RuntimeError::UnknownSession(_))
    ));
    assert!(matches!(
        store.open(dir.path(), Some("not-a-session")),
        Err(RuntimeError::InvalidSessionId(_))
    ));
    assert!(store.ids().is_empty());
}

// Fs 与 Memory 对同一操作（新建 → 追加 → 读回）给出同样的 header 与事件数。
#[test]
fn fs_and_memory_backends_agree_on_the_visible_outcome() {
    let dir = tempfile::tempdir().unwrap();
    let config = config(dir.path());
    let fs = FsSessionStore::from_config(&config, "test-provider", "test-model");
    let memory = MemorySessionStore::from_config(&config, "test-provider", "test-model");

    let mut fs_writer = fs.open(dir.path(), None).expect("new fs session");
    let mut memory_writer = memory.open(dir.path(), None).expect("new memory session");
    let fs_id = fs_writer.session_id().clone();
    let memory_id = memory_writer.session_id().clone();
    for writer in [&mut fs_writer, &mut memory_writer] {
        writer
            .append(EventIds::default(), todo())
            .expect("append todo");
    }
    drop(fs_writer);
    drop(memory_writer);

    let fs_loaded = fs.read(dir.path(), &fs_id).expect("read fs session");
    let memory_loaded = memory
        .load(memory_id.as_str())
        .expect("load memory session");
    assert_eq!(fs_loaded.header.schema, memory_loaded.header.schema);
    assert_eq!(fs_loaded.header.cwd, memory_loaded.header.cwd);
    assert_eq!(fs_loaded.header.preset, memory_loaded.header.preset);
    assert_eq!(fs_loaded.header.origin, memory_loaded.header.origin);
    let fs_names: Vec<&str> = fs_loaded
        .events
        .iter()
        .map(|event| event.kind.name())
        .collect();
    let memory_names: Vec<&str> = memory_loaded
        .events
        .iter()
        .map(|event| event.kind.name())
        .collect();
    assert_eq!(fs_loaded.events.len(), memory_loaded.events.len());
    assert_eq!(fs_names, memory_names);
    assert_eq!(
        fs_loaded
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>(),
        memory_loaded
            .events
            .iter()
            .map(|event| event.seq)
            .collect::<Vec<_>>()
    );
    assert_eq!(fs_names, vec!["model.selected", "todo.written"]);
}

// 新会话的 header 与首条事件必须照抄配置：preset 名、cwd、origin、provider/model。
// 两种后端都要一致，否则会话元数据会随后端悄悄漂移。
#[test]
fn a_new_session_records_the_configured_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = config(dir.path());
    config.preset = Some("minimal".to_string());
    config.session_origin = Origin::Schedule;
    let expected_cwd = config.cwd.display().to_string();

    let stores: Vec<(&str, Box<dyn SessionStore>)> = vec![
        (
            "fs",
            Box::new(FsSessionStore::from_config(
                &config,
                "test-provider",
                "test-model",
            )),
        ),
        (
            "memory",
            Box::new(MemorySessionStore::from_config(
                &config,
                "test-provider",
                "test-model",
            )),
        ),
    ];
    for (backend, store) in stores {
        let writer = store
            .open(dir.path(), None)
            .unwrap_or_else(|error| panic!("{backend}: {error}"));
        let id = writer.session_id().clone();
        drop(writer);
        let loaded = store
            .read(dir.path(), &id)
            .unwrap_or_else(|error| panic!("{backend}: {error}"));
        assert_eq!(loaded.header.preset, "minimal", "{backend}");
        assert_eq!(loaded.header.cwd, expected_cwd, "{backend}");
        assert_eq!(loaded.header.origin, Origin::Schedule, "{backend}");
        match loaded.events.first().map(|event| &event.kind) {
            Some(EventKind::ModelSelected(selected)) => {
                assert_eq!(selected.provider, "test-provider", "{backend}");
                assert_eq!(selected.model, "test-model", "{backend}");
            }
            other => panic!("{backend}: expected model.selected, got {other:?}"),
        }
    }
}
