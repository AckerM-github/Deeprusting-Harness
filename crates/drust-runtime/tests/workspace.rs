//! WorkspaceWatch / WorkspaceService 的集成测试：两次快照之间 git 工作区的变化
//! 被压成一条 `workspace.changed` 事件；没有变化不写事件，非 git 目录降级为不记录。
//!
//! 同时覆盖 runtime-workspace 插件：服务独立可挂载、行存在时 Runtime 暴露服务、
//! 删行后降级为不记录，以及行配置的 schema 与 deny_unknown_fields。

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use async_trait::async_trait;
use drust_kernel::{Bundle, Kernel, Mounted};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, Usage};
use drust_runtime::drust_core::SessionId;
use drust_runtime::drust_session::{
    read_session, FinishReason, Origin, SessionHeader, SessionWriter,
};
use drust_runtime::{
    AgentService, OutputMode, Runtime, RuntimeConfig, SessionService, WorkspacePlugin,
    WorkspaceService, WorkspaceWatch, WORKSPACE_PLUGIN_ID,
};

/// 不需要网络的假 provider：直接回一句固定文本，用来跑通“删行后仍能跑一轮”。
struct ReplyProvider;

#[async_trait]
impl LlmProvider for ReplyProvider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let reply = ModelReply {
            text: "ok".to_string(),
            reasoning: String::new(),
            tool_calls: Vec::new(),
            finish_reason: FinishReason::Stop,
            usage: Some(Usage {
                input_tokens: 1,
                output_tokens: 1,
            }),
        };
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

/// 内置 standard 能力层（不含任何用户层）。
fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

/// 装配用配置：假 provider、静默输出，其余取默认值。
fn base_config(dir: &Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(dir).with_provider(Arc::new(ReplyProvider));
    config.output = OutputMode::Quiet;
    config
}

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

// 服务单独挂载即可提供自己的类型化服务。
#[test]
fn the_workspace_plugin_mounts_alone_and_provides_its_service() {
    let kernel = Kernel::builder()
        .mount(Mounted::bare(WorkspacePlugin::new(WorkspaceService::new(
            true,
        ))))
        .build()
        .expect("workspace plugin mounts alone");
    let service = kernel
        .get::<WorkspaceService>()
        .expect("workspace service is provided");
    assert!(service.is_enabled());
}

// 关闭的服务发 disabled watcher：record 记 0 且不配置 git。
#[test]
fn a_disabled_service_hands_out_disabled_watchers() {
    let dir = tempfile::tempdir().unwrap();
    let (_, mut writer) = writer(dir.path());
    let service = WorkspaceService::new(false);
    let mut watch = service.watch_for(&writer);
    assert!(!watch.is_enabled());
    assert_eq!(watch.record(&mut writer).unwrap(), 0);
}

// standard 运行时通过 runtime-workspace 行提供默认启用的服务，并暴露行配置 schema。
#[tokio::test]
async fn the_standard_runtime_exposes_an_enabled_workspace_service() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = Runtime::build(&base_config(dir.path()))
        .await
        .expect("standard runtime assembles");
    let service = runtime
        .service::<WorkspaceService>()
        .expect("runtime-workspace row provides the service");
    assert!(
        service.is_enabled(),
        "RuntimeConfig::workspace_diff defaults to true"
    );

    let schemas = runtime.plugin_schemas();
    let (_, schema) = schemas
        .iter()
        .find(|(id, _)| *id == WORKSPACE_PLUGIN_ID)
        .expect("the workspace row has a schema slot");
    let schema = schema
        .as_ref()
        .expect("runtime-workspace exposes its schema");
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["properties"]["workspace_diff"]["type"], "boolean");
    assert_eq!(schema["additionalProperties"], false);
}

// RuntimeConfig 关闭开关时服务仍在（行没删），但 watch_for 返回 disabled。
#[tokio::test]
async fn workspace_diff_false_disables_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = base_config(dir.path());
    config.workspace_diff = false;

    let runtime = Runtime::build(&config)
        .await
        .expect("standard runtime assembles");
    let service = runtime
        .service::<WorkspaceService>()
        .expect("the row still provides the service");
    assert!(!service.is_enabled());
}

// 行配置可以覆盖 RuntimeConfig：workspace_diff = false 关闭记录。
#[tokio::test]
async fn a_workspace_row_can_disable_recording() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-workspace"
plugin = "runtime-workspace"
kind = "runtime"

[plugins.config]
workspace_diff = false
"#,
        )
        .expect("workspace patch parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("patched runtime assembles");
    let service = runtime
        .service::<WorkspaceService>()
        .expect("runtime-workspace row provides the service");
    assert!(!service.is_enabled());
}

// 行里的未知字段被 deny_unknown_fields 拒绝，错误指向 runtime-workspace 行。
#[tokio::test]
async fn an_unknown_workspace_row_field_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-workspace"
plugin = "runtime-workspace"
kind = "runtime"

[plugins.config]
enabled = true
"#,
        )
        .expect("workspace patch parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("a non-critical runtime-workspace factory failure must not abort");
    let report = runtime.build_report();
    let failure = report
        .failed
        .iter()
        .find(|failure| failure.id == WORKSPACE_PLUGIN_ID)
        .expect("runtime-workspace is reported as failed");
    assert!(failure.error.contains("enabled"), "{}", failure.error);
    assert!(runtime.service::<WorkspaceService>().is_none());
}

// 删掉 runtime-workspace 行后装配照样成功，Runtime 没有该服务，一轮仍能跑且不写 workspace 事件。
#[tokio::test]
async fn removing_the_workspace_row_degrades_to_no_service_and_no_event() {
    let dir = tempfile::tempdir().unwrap();
    let merged = Bundle::merged(&standard_layers(dir.path())).expect("standard layers compose");
    let bundle = Bundle {
        plugins: merged
            .plugins
            .into_iter()
            .filter(|row| row.id != WORKSPACE_PLUGIN_ID)
            .collect(),
    };

    let mut runtime = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect("a runtime without the workspace row still assembles");
    assert!(runtime.service::<WorkspaceService>().is_none());
    let mut writer = runtime.take_session_writer().unwrap();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .expect("a turn still runs without workspace tracking");
    assert_eq!(result.final_text, "ok");
    let session_id = writer.session_id().clone();
    drop(writer);

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), &session_id)
        .expect("session readable");
    assert!(
        loaded
            .events
            .iter()
            .all(|event| event.kind.name() != "workspace.changed"),
        "no workspace event when the row is gone"
    );
}

// 服务的 watcher 以会话 header 的 cwd（而不是进程 cwd）为根：改的是会话工作区，
// 所以即使进程工作区没变也会记录一条事件。
#[tokio::test]
async fn the_service_watch_is_anchored_at_the_session_cwd() {
    let repo_dir = repo();
    let data = tempfile::tempdir().unwrap();
    let mut config = base_config(data.path());
    config.cwd = repo_dir.path().to_path_buf();

    let mut runtime = Runtime::build(&config)
        .await
        .expect("runtime with a git session cwd");
    let mut writer = runtime.take_session_writer().unwrap();
    let service = runtime
        .service::<WorkspaceService>()
        .expect("workspace service is present");
    let mut watch = service.watch_for(&writer);
    assert!(watch.is_enabled(), "the session cwd is a git worktree");

    std::fs::write(repo_dir.path().join("a.txt"), "one\ntwo\n").unwrap();
    assert_eq!(watch.record(&mut writer).unwrap(), 1);
    let session_id = writer.session_id().clone();
    drop(writer);

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(data.path(), &session_id)
        .expect("session readable");
    assert_eq!(
        loaded.events.last().unwrap().name(),
        "workspace.changed",
        "the service watcher records changes in the session cwd"
    );
}
