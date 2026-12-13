//! 能力层的契约测试：内置 standard 层之上追加、覆盖、删除运行时行。
//!
//! 这些是 B2 的验收点：later layer 能改运行时行配置、未知工厂按 critical
//! 决定失败或跳过、删掉 runtime-telemetry 行仍能跑完一轮、删掉 runtime-session
//! 行必须明确报缺 SessionService。全部离线，不访问网络。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_agent::{AgentLoop, ApprovalPolicy, BudgetLimits};
use drust_kernel::{Bundle, BundleError};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, Usage};
use drust_runtime::{Runtime, RuntimeConfig, RuntimeError, SESSION_PLUGIN_ID, TELEMETRY_PLUGIN_ID};
use drust_session::{FinishReason, RunStatus};

/// 不接网络的 provider：任何请求都直接失败。
struct FakeProvider;

#[async_trait]
impl LlmProvider for FakeProvider {
    fn name(&self) -> &str {
        "fake"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        Err(LlmError::Protocol("fake provider".to_string()))
    }
}

/// 按脚本回答的 provider：用来证明删掉遥测行后一轮仍能跑完。
struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
}

impl Scripted {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
        }
    }
}

#[async_trait]
impl LlmProvider for Scripted {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let reply = self
            .replies
            .lock()
            .map_err(|_| LlmError::Protocol("scripted provider poisoned".into()))?
            .pop_front()
            .ok_or_else(|| LlmError::Protocol("no scripted reply left".into()))?;
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

fn reply(text: &str) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: Vec::new(),
        finish_reason: FinishReason::Stop,
        usage: Some(Usage {
            input_tokens: 3,
            output_tokens: 2,
        }),
    }
}

fn base_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(FakeProvider))
}

fn scripted_config(dir: &Path) -> RuntimeConfig {
    RuntimeConfig::new(dir).with_provider(Arc::new(Scripted::new(vec![reply("ok")])))
}

/// 内置 standard 能力层（不含任何用户层）。
fn standard_layers(dir: &Path) -> Vec<Bundle> {
    drust_presets::layers(Some(dir), "standard").expect("built-in standard layers")
}

/// 把标准层折成一份 bundle，方便删行。
fn standard_merged(dir: &Path) -> Bundle {
    Bundle::merged(&standard_layers(dir)).expect("standard layers compose")
}

fn without_row(bundle: Bundle, id: &str) -> Bundle {
    Bundle {
        plugins: bundle
            .plugins
            .into_iter()
            .filter(|row| row.id != id)
            .collect(),
    }
}

/// 标准层只给默认策略：不追加时审批是放行。
#[tokio::test]
async fn the_standard_layers_leave_the_approval_at_allow() {
    let dir = tempfile::tempdir().unwrap();

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &standard_layers(dir.path()))
        .await
        .expect("standard layers assemble");

    assert!(matches!(runtime.approval, ApprovalPolicy::Allow));
}

/// 追加层按 id 打补丁：runtime-policy 行的 config 改掉审批档位。
#[tokio::test]
async fn a_later_layer_patches_the_policy_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-policy"
plugin = "runtime-policy"
kind = "runtime"

[plugins.config]
approval = "deny"
"#,
        )
        .expect("policy override layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("patched layers assemble");

    assert!(matches!(runtime.approval, ApprovalPolicy::Deny));
}

/// critical 的未知工厂必须让装配失败，错误里带上行 id 与工厂名。
#[tokio::test]
async fn an_unknown_critical_runtime_row_fails_the_build() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-mystery"
plugin = "runtime-mystery"
kind = "runtime"
critical = true
"#,
        )
        .expect("unknown critical layer parses"),
    );

    let error = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect_err("an unknown critical factory must abort");

    match error {
        RuntimeError::Bundle(BundleError::MissingFactory { id, plugin }) => {
            assert_eq!(id, "runtime-mystery");
            assert_eq!(plugin, "runtime-mystery");
        }
        other => panic!("unexpected error: {other}"),
    }
}

/// 非 critical 的未知工厂只记警告并跳过，其余行照常装配。
#[tokio::test]
async fn an_unknown_optional_runtime_row_is_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut layers = standard_layers(dir.path());
    layers.push(
        Bundle::parse(
            r#"
[[plugins]]
id = "runtime-mystery"
plugin = "runtime-mystery"
kind = "runtime"
"#,
        )
        .expect("unknown optional layer parses"),
    );

    let runtime = Runtime::assemble_with(&base_config(dir.path()), &layers)
        .await
        .expect("a non-critical unknown row must be skipped");

    assert!(
        runtime.telemetry.is_some(),
        "the other runtime rows still build"
    );
    assert!(!runtime.tools.names().is_empty());
}

/// 验收 (a)：删掉 runtime-telemetry 行后没有遥测 hooks，但一轮照样跑完，
/// 会话日志里有完整的 run.finished，也没有创建 traces/usage 账本。
#[tokio::test]
async fn a_runtime_without_the_telemetry_row_still_runs_a_turn() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), TELEMETRY_PLUGIN_ID);

    let mut runtime = Runtime::assemble_with(&scripted_config(dir.path()), &[bundle])
        .await
        .expect("layers without telemetry assemble");
    assert!(runtime.telemetry.is_none());
    assert!(runtime.hooks().is_none());

    let mut writer = runtime
        .take_session_writer()
        .expect("assembly opens one session");
    let session_id = writer.session_id().clone();
    let agent = AgentLoop::new(
        runtime.provider.clone(),
        "scripted-model",
        runtime.tools.clone(),
    )
    .with_system(runtime.system.clone())
    .with_limits(BudgetLimits::default())
    .with_approval(runtime.approval.clone());

    let result = agent
        .run(&mut writer, "hello")
        .await
        .expect("a turn must still run without telemetry");
    assert!(matches!(result.status, RunStatus::Completed));
    assert_eq!(result.final_text, "ok");
    drop(writer);

    let loaded = runtime
        .session
        .read(dir.path(), &session_id)
        .expect("the session log is readable");
    let names: Vec<&str> = loaded
        .events
        .iter()
        .map(|event| event.kind.name())
        .collect();
    assert!(names.contains(&"run.finished"), "log: {names:?}");
    assert!(names.contains(&"assistant.message"), "log: {names:?}");
    assert!(!dir.path().join("traces").exists());
    assert!(!dir.path().join("usage").exists());
}

/// 验收 (b)：删掉 runtime-session 行后不能静默继续，必须报缺 SessionService。
#[tokio::test]
async fn removing_the_session_row_reports_missing_session_service() {
    let dir = tempfile::tempdir().unwrap();
    let bundle = without_row(standard_merged(dir.path()), SESSION_PLUGIN_ID);

    let error = Runtime::assemble_with(&base_config(dir.path()), &[bundle])
        .await
        .expect_err("a runtime without a session service must fail");

    match error {
        RuntimeError::MissingService { service, row } => {
            assert_eq!(service, "SessionService");
            // 报错必须指出缺的是哪一类装配职责，不然只能靠人猜预设文件。
            assert_eq!(row, "runtime-session");
        }
        other => panic!("unexpected error: {other}"),
    }
}
