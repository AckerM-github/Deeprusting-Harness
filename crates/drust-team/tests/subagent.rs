//! 子代理委派的集成测试，全部针对脚本化 provider，不联网。
//!
//! 重点验证子会话与父会话日志的隔离、`parent_id`/`origin`/`delegation_depth`
//! 的正确写入，以及 `subagent` 工具的参数校验与 task.state 效果。

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;

use drust_agent::{EventBus, PolicyHook};
use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::event::TaskStateData;
use drust_session::paths::session_file;
use drust_session::{
    read_session, EventKind, FinishReason, Origin, RunStatus, SessionHeader, SessionWriter,
};
use drust_team::{run_all, ParentInfo, SubagentHost, SubagentSpec, TeamError};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

/// 按顺序发放预写回复的 provider。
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
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

/// 一次工具调用回复，用来让子代理走到策略总线。
fn tool_reply(call: ToolCall) -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![call],
        finish_reason: FinishReason::ToolCalls,
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn new_parent(dir: &Path) -> (ParentInfo, SessionWriter) {
    let header = SessionHeader::new(
        SessionId::new(),
        now_ms(),
        dir.display().to_string(),
        "standard",
        Origin::User,
    );
    let writer = SessionWriter::create(dir, header).expect("create parent session");
    let parent = ParentInfo {
        session_id: writer.session_id().clone(),
        depth: 0,
        cwd: dir.to_path_buf(),
    };
    (parent, writer)
}

fn new_host(dir: &Path, provider: Arc<Scripted>) -> Arc<SubagentHost> {
    Arc::new(SubagentHost::new(
        provider,
        "scripted-1",
        Registry::new(),
        dir.to_path_buf(),
    ))
}

fn spec(prompt: &str) -> SubagentSpec {
    SubagentSpec {
        prompt: prompt.to_string(),
        ..SubagentSpec::default()
    }
}

/// 目录下所有会话日志文件，排除锁文件与临时文件，并按路径排序。
fn session_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("read sessions dir")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    files
}

fn line_count(path: &Path) -> usize {
    std::fs::read_to_string(path)
        .expect("read session log")
        .lines()
        .count()
}

fn user_texts(dir: &Path, id: &SessionId) -> Vec<String> {
    let loaded = read_session(dir, id.clone()).expect("read child session");
    loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::UserMessage(data) => Some(data.message.text()),
            _ => None,
        })
        .collect()
}

fn assistant_texts(dir: &Path, id: &SessionId) -> Vec<String> {
    let loaded = read_session(dir, id.clone()).expect("read child session");
    loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::AssistantMessage(data) => Some(data.message.text()),
            _ => None,
        })
        .collect()
}

/// 子会话日志带正确的 parent_id、origin 与深度。
#[tokio::test]
async fn child_session_is_recorded_with_parent_link() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(dir.path(), Arc::new(Scripted::new(vec![reply("sub text")])));

    let outcome = host
        .run(&parent, spec("explore the repo"))
        .await
        .expect("run subagent");

    assert_eq!(outcome.text, "sub text");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(outcome.steps, 1);
    assert_eq!(outcome.tool_calls, 0);
    assert_eq!(outcome.input_tokens, 10);
    assert_eq!(outcome.output_tokens, 5);
    assert_ne!(outcome.session_id, parent.session_id);

    let loaded = read_session(dir.path(), outcome.session_id.clone()).expect("read child session");
    assert_eq!(loaded.header.parent_id, Some(parent.session_id.clone()));
    assert_eq!(loaded.header.origin, Origin::Subagent);
    assert_eq!(loaded.header.delegation_depth, 1);
    assert_eq!(loaded.header.preset, "standard");
    assert_eq!(
        user_texts(dir.path(), &outcome.session_id),
        vec!["explore the repo".to_string()]
    );
}

/// 子代理运行期间父会话日志一行都不多。
#[tokio::test]
async fn parent_log_is_not_written_by_a_subagent() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let parent_log = session_file(dir.path(), &parent.session_id);
    let before = line_count(&parent_log);
    let host = new_host(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("quiet work")])),
    );

    host.run(&parent, spec("look around")).await.expect("run");

    assert_eq!(line_count(&parent_log), before);
    assert_eq!(before, 1, "only the header should be on disk");
}

/// subagent 工具把子代理文本作为成功结果返回。
#[tokio::test]
async fn subagent_tool_returns_child_text_as_a_successful_outcome() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("tool text")])),
    );
    let tool = host.tool(parent.clone());

    assert_eq!(tool.name(), "subagent");
    assert!(tool.parallel_safe());
    assert_eq!(
        tool.schema(),
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "system": {"type": "string"}
            },
            "required": ["prompt"]
        })
    );

    let outcome = tool
        .call(
            json!({"prompt": "say hi", "system": "be brief"}),
            &ToolContext::new(dir.path()),
        )
        .await
        .expect("tool call");
    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "tool text");
}

/// subagent 工具发出可被 runner 消费的终态 task.state 效果。
#[tokio::test]
async fn subagent_tool_emits_a_terminal_task_state_effect() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("effect text")])),
    );
    let tool = host.tool(parent.clone());

    let outcome = tool
        .call(
            json!({"prompt": "explore the repo"}),
            &ToolContext::new(dir.path()),
        )
        .await
        .expect("tool call");
    assert!(!outcome.is_error);
    assert_eq!(outcome.effects.len(), 1);

    let effect = &outcome.effects[0];
    assert_eq!(effect.kind, "task.state");
    // 效果里的 task_id 必须是 host 实际创建的子会话。
    let parent_log = session_file(dir.path(), &parent.session_id);
    let child_files: Vec<PathBuf> = session_files(dir.path())
        .into_iter()
        .filter(|path| *path != parent_log)
        .collect();
    assert_eq!(child_files.len(), 1);
    let child_id = SessionId::parse(
        child_files[0]
            .file_stem()
            .and_then(|stem| stem.to_str())
            .expect("child session file stem"),
    )
    .expect("parse child session id");
    assert_eq!(effect.data["task_id"], json!(child_id.as_str()));
    assert_eq!(effect.data["status"], json!("completed"));
    assert_eq!(effect.data["title"], json!("explore the repo"));
    assert_eq!(effect.data["detail"], json!("effect text"));

    // 载荷必须能原样反序列化成 task.state 的数据结构，runner 才会把它落成事件。
    let payload: TaskStateData =
        serde_json::from_value(effect.data.clone()).expect("task.state payload");
    assert_eq!(payload.task_id, child_id.as_str());
    assert_eq!(payload.status, "completed");
    assert_eq!(payload.assignee, None);
}

/// 超过深度上限不建会话，且不消耗 provider 的回复。
#[tokio::test]
async fn exceeding_max_depth_creates_no_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = Arc::new(
        SubagentHost::new(
            Arc::new(Scripted::new(vec![reply("only reply")])),
            "scripted-1",
            Registry::new(),
            dir.path().to_path_buf(),
        )
        .with_max_depth(1),
    );
    let before = session_files(dir.path()).len();
    let deep = ParentInfo {
        depth: 1,
        ..parent.clone()
    };

    let err = host
        .run(&deep, spec("too deep"))
        .await
        .expect_err("depth limit must reject");
    assert!(matches!(err, TeamError::DepthExceeded { max: 1 }));
    assert_eq!(session_files(dir.path()).len(), before);

    // 被拒的调用没有消耗任何资源：同一个 host 仍留着那条回复。
    let outcome = host.run(&parent, spec("shallow")).await.expect("run");
    assert_eq!(outcome.text, "only reply");
    assert_eq!(outcome.status, RunStatus::Completed);
}

/// run_all 让两个 spec 各用独立会话，日志互不串。
#[tokio::test]
async fn run_all_completes_two_specs_with_independent_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(
        dir.path(),
        Arc::new(Scripted::new(vec![reply("alpha"), reply("beta")])),
    );

    let results = run_all(&host, &parent, vec![spec("first"), spec("second")]).await;
    assert_eq!(results.len(), 2);
    let outcomes: Vec<_> = results
        .into_iter()
        .map(|result| result.expect("both specs succeed"))
        .collect();
    assert_ne!(outcomes[0].session_id, outcomes[1].session_id);

    let mut texts: Vec<String> = outcomes
        .iter()
        .map(|outcome| outcome.text.clone())
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["alpha".to_string(), "beta".to_string()]);

    let mut prompts = Vec::new();
    for outcome in &outcomes {
        let loaded =
            read_session(dir.path(), outcome.session_id.clone()).expect("read child session");
        assert_eq!(loaded.header.parent_id, Some(parent.session_id.clone()));
        assert_eq!(loaded.header.origin, Origin::Subagent);
        assert_eq!(loaded.header.delegation_depth, 1);
        let child_prompts = user_texts(dir.path(), &outcome.session_id);
        assert_eq!(child_prompts.len(), 1, "exactly one user message per child");
        prompts.push(child_prompts[0].clone());
        assert_eq!(
            assistant_texts(dir.path(), &outcome.session_id),
            vec![outcome.text.clone()],
            "each log holds its own final text"
        );
    }
    prompts.sort();
    assert_eq!(prompts, vec!["first".to_string(), "second".to_string()]);
}

/// 缺少、空白或非字符串 prompt 都按参数错误拒绝，且不建子会话。
#[tokio::test]
async fn subagent_tool_rejects_missing_or_blank_prompt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(dir.path(), Arc::new(Scripted::new(Vec::new())));
    let tool = host.tool(parent.clone());
    let ctx = ToolContext::new(dir.path());

    let err = tool
        .call(json!({"prompt": "   "}), &ctx)
        .await
        .expect_err("blank prompt must be rejected");
    assert!(matches!(err, ToolError::InvalidArgs(_)));

    let err = tool
        .call(json!({}), &ctx)
        .await
        .expect_err("missing prompt must be rejected");
    assert!(matches!(err, ToolError::InvalidArgs(_)));

    let err = tool
        .call(json!({"prompt": 7}), &ctx)
        .await
        .expect_err("non-string prompt must be rejected");
    assert!(matches!(err, ToolError::InvalidArgs(_)));

    assert_eq!(
        session_files(dir.path()).len(),
        1,
        "only the parent log exists"
    );
}

/// 子代理无文本时用占位文本作为工具结果。
#[tokio::test]
async fn subagent_tool_uses_a_placeholder_when_the_child_says_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let host = new_host(dir.path(), Arc::new(Scripted::new(vec![reply("")])));
    let tool = host.tool(parent.clone());

    let outcome = tool
        .call(
            json!({"prompt": "say nothing"}),
            &ToolContext::new(dir.path()),
        )
        .await
        .expect("tool call");
    assert!(!outcome.is_error);
    assert_eq!(outcome.content, "(the subagent produced no text)");
}

/// 子代理继承父会话的策略总线：被否决的调用不执行，只记 hook.denied。
#[tokio::test]
async fn a_child_inherits_the_parent_event_bus() {
    struct WriteFile {
        executed: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl Tool for WriteFile {
        fn name(&self) -> &str {
            "write_file"
        }

        fn description(&self) -> &str {
            "writes a file"
        }

        fn schema(&self) -> serde_json::Value {
            json!({"type": "object", "properties": {"path": {"type": "string"}}})
        }

        async fn call(
            &self,
            _args: serde_json::Value,
            _ctx: &ToolContext,
        ) -> Result<ToolOutcome, ToolError> {
            self.executed.fetch_add(1, Ordering::SeqCst);
            Ok(ToolOutcome::ok("wrote it"))
        }
    }

    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _parent_writer) = new_parent(dir.path());
    let executed = Arc::new(AtomicUsize::new(0));
    let mut tools = Registry::new();
    tools
        .register(Arc::new(WriteFile {
            executed: Arc::clone(&executed),
        }))
        .expect("register write_file");
    let bus = Arc::new(
        EventBus::new().with_tool_call(Arc::new(PolicyHook::deny_tools("policy", ["write_file"]))),
    );
    let host = Arc::new(
        SubagentHost::new(
            Arc::new(Scripted::new(vec![
                tool_reply(ToolCall {
                    id: "call_0123456789abcdef".to_string(),
                    name: "write_file".to_string(),
                    arguments: "{\"path\":\"side.txt\"}".to_string(),
                }),
                reply("done after the veto"),
            ])),
            "scripted-1",
            tools,
            dir.path().to_path_buf(),
        )
        .with_event_bus(bus),
    );

    let outcome = host
        .run(&parent, spec("write the file"))
        .await
        .expect("run subagent");
    assert_eq!(outcome.status, RunStatus::Completed);
    assert_eq!(
        outcome.tool_calls, 1,
        "the vetoed call is still accounted for"
    );
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "a vetoed child call never runs"
    );
    assert_eq!(outcome.text, "done after the veto");

    let loaded = read_session(dir.path(), outcome.session_id.clone()).expect("read child session");
    assert_eq!(loaded.header.parent_id, Some(parent.session_id.clone()));
    let denied: Vec<_> = loaded
        .events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::HookDenied(data) => Some(data),
            _ => None,
        })
        .collect();
    assert_eq!(denied.len(), 1, "one hook.denied event in the child log");
    assert_eq!(denied[0].hook, "policy");
    assert_eq!(denied[0].tool, "write_file");
}
