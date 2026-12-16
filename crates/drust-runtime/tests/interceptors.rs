//! runtime-interceptors 插件与注入 seam 的集成测试：拦截器经服务进入循环，
//! 修改/拒绝落成审计事件；行缺失时按约定降级或使用宿主的显式注入。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use drust_agent::{Decision, Interceptor, InterceptorError, InterceptorRegistry, ToolPreContext};
use drust_kernel::Bundle;
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_runtime::{AgentService, Runtime, RuntimeConfig, SessionService, INTERCEPTOR_PLUGIN_ID};
use drust_session::{FinishReason, RunStatus};

/// 按脚本回复的 provider。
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

fn write_tool_reply() -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_write".to_string(),
            name: "write_file".to_string(),
            arguments: r#"{"path":"blocked.txt","content":"nope"}"#.to_string(),
        }],
        finish_reason: FinishReason::ToolCalls,
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

/// 拦截所有 write_file 调用的插件。
struct DenyWrites;

impl Interceptor for DenyWrites {
    fn id(&self) -> &str {
        "policy-deny-writes"
    }

    fn tool_pre(&self, ctx: ToolPreContext) -> Result<Decision<ToolPreContext>, InterceptorError> {
        if ctx.tool() == "write_file" {
            return Ok(Decision::Deny {
                code: "policy_denied".to_string(),
                message: "no writes under test policy".to_string(),
            });
        }
        Ok(Decision::Continue(ctx))
    }
}

fn base_config(dir: &std::path::Path) -> RuntimeConfig {
    let mut config = RuntimeConfig::new(dir).with_provider(Arc::new(Scripted::new(vec![
        write_tool_reply(),
        reply("done"),
    ])));
    config.workspace_diff = false;
    config.subagents = false;
    config.cwd = dir.to_path_buf();
    config
}

fn standard() -> Vec<Bundle> {
    drust_presets::layers(None, "standard").expect("standard layers")
}

fn without_row(layers: Vec<Bundle>, id: &str) -> Vec<Bundle> {
    layers
        .into_iter()
        .map(|layer| Bundle {
            plugins: layer
                .plugins
                .into_iter()
                .filter(|row| row.id != id)
                .collect(),
        })
        .collect()
}

#[tokio::test]
async fn an_injected_interceptor_denies_a_tool_and_writes_the_audit_event() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(InterceptorRegistry::new());
    registry
        .register(Arc::new(DenyWrites))
        .expect("register interceptor");
    let config = base_config(dir.path()).with_interceptors(Arc::clone(&registry));

    let mut runtime = Runtime::assemble_with(&config, &standard())
        .await
        .expect("runtime with runtime-interceptors");
    assert!(
        runtime
            .plugin_schemas()
            .iter()
            .any(|(id, schema)| *id == INTERCEPTOR_PLUGIN_ID && schema.is_some()),
        "runtime-interceptors row is visible with its schema"
    );
    let mut writer = runtime.take_session_writer().unwrap();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "write it")
        .await
        .unwrap();
    assert_eq!(result.status, RunStatus::Completed);
    assert!(
        !dir.path().join("blocked.txt").exists(),
        "the write must be denied"
    );

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), writer.session_id())
        .expect("session readable");
    assert!(
        loaded
            .events
            .iter()
            .any(|event| event.kind.name() == "interceptor.denied"),
        "the denial must be recorded as an audit event"
    );
}

#[tokio::test]
async fn removing_the_row_keeps_the_loop_degrading_and_honours_explicit_injection() {
    let dir = tempfile::tempdir().unwrap();
    let registry = Arc::new(InterceptorRegistry::new());
    registry
        .register(Arc::new(DenyWrites))
        .expect("register interceptor");
    let config = base_config(dir.path()).with_interceptors(Arc::clone(&registry));
    let layers = without_row(standard(), INTERCEPTOR_PLUGIN_ID);

    let mut runtime = Runtime::assemble_with(&config, &layers)
        .await
        .expect("runtime without runtime-interceptors still assembles");
    let mut writer = runtime.take_session_writer().unwrap();
    runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "write it")
        .await
        .unwrap();

    let loaded = runtime
        .service::<SessionService>()
        .expect("SessionService")
        .read(dir.path(), writer.session_id())
        .expect("session readable");
    assert!(
        loaded
            .events
            .iter()
            .any(|event| event.kind.name() == "interceptor.denied"),
        "explicit RuntimeConfig injection still applies when the row is gone"
    );

    // 没有注入也没有行：退化为无拦截器直通，一轮照常完成。
    let dir = tempfile::tempdir().unwrap();
    let config = base_config(dir.path());
    let mut runtime =
        Runtime::assemble_with(&config, &without_row(standard(), INTERCEPTOR_PLUGIN_ID))
            .await
            .expect("runtime without interceptors");
    let mut writer = runtime.take_session_writer().unwrap();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "write it")
        .await
        .unwrap();
    assert_eq!(result.status, RunStatus::Completed);
    assert!(dir.path().join("blocked.txt").exists());
}

#[tokio::test]
async fn the_standard_runtime_includes_the_interceptors_row() {
    let dir = tempfile::tempdir().unwrap();
    let mut runtime = Runtime::assemble_with(&base_config(dir.path()), &standard())
        .await
        .expect("standard runtime");
    assert!(runtime
        .plugin_schemas()
        .iter()
        .any(|(id, _)| *id == INTERCEPTOR_PLUGIN_ID));
    let mut writer = runtime.take_session_writer().unwrap();
    let result = runtime
        .service::<AgentService>()
        .expect("AgentService")
        .0
        .run(&mut writer, "hello")
        .await
        .unwrap();
    assert_eq!(result.status, RunStatus::Completed);
}
