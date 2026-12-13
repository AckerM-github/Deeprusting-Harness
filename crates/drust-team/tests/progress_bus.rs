//! 进度总线的集成测试：每个运行中的子代理把实时进度转发进同一条会话级通道，
//! `list_agents` 报告已发布的事件数。
//!
//! 总线是给前端「订阅一次看全部子代理」用的，测试同时验证无人订阅时计数为 0。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_core::{now_ms, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall, Usage};
use drust_session::{FinishReason, Origin, RunStatus, SessionHeader, SessionWriter};
use drust_team::{AgentProgress, ParentInfo, SubagentHost, SubagentSpec, TeamRuntime, ToolKind};
use drust_tools::{Registry, Result as ToolResult, Tool, ToolContext, ToolOutcome};

/// 延迟后按顺序发放预写回复的 provider。
struct Scripted {
    replies: Mutex<VecDeque<ModelReply>>,
    delay: Duration,
}

impl Scripted {
    fn delayed(replies: Vec<ModelReply>, delay: Duration) -> Self {
        Self {
            replies: Mutex::new(VecDeque::from(replies)),
            delay,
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
    ) -> std::result::Result<ModelReply, LlmError> {
        if !self.delay.is_zero() {
            tokio::time::sleep(self.delay).await;
        }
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
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn tool_reply(name: &str, arguments: Value) -> ModelReply {
    ModelReply {
        text: String::new(),
        reasoning: String::new(),
        tool_calls: vec![ToolCall {
            id: "call_0123456789abcdef".to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        }],
        finish_reason: FinishReason::ToolCalls,
        usage: Some(Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

/// 会忙足够久、让总线有时间送出开始事件的工具。
struct Sleepy;

#[async_trait]
impl Tool for Sleepy {
    fn name(&self) -> &str {
        "sleepy"
    }

    fn description(&self) -> &str {
        "sleep before answering"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> ToolResult<ToolOutcome> {
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ok(ToolOutcome::ok("slept"))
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

fn host_with_tools(
    dir: &Path,
    provider: Arc<dyn LlmProvider>,
    tools: Registry,
) -> Arc<SubagentHost> {
    Arc::new(SubagentHost::new(
        provider,
        "scripted-1",
        tools,
        dir.to_path_buf(),
    ))
}

fn spec(prompt: &str) -> SubagentSpec {
    SubagentSpec {
        prompt: prompt.to_string(),
        ..SubagentSpec::default()
    }
}

async fn list_agents_text(runtime: &Arc<TeamRuntime>, dir: &Path) -> String {
    runtime
        .tool(ToolKind::ListAgents)
        .call(json!({}), &ToolContext::new(dir))
        .await
        .expect("list_agents")
        .content
}

/// 子代理运行期间总线就能看到工具开始事件，也能看到最终终态事件。
#[tokio::test]
async fn the_bus_sees_a_tool_started_while_the_child_runs() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tools = Registry::new();
    tools.register(Arc::new(Sleepy)).expect("register sleepy");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![tool_reply("sleepy", json!({})), reply("slept well")],
        Duration::from_millis(100),
    ));
    let (bus, mut events) = tokio::sync::broadcast::channel(16);
    let runtime =
        TeamRuntime::with_progress_bus(host_with_tools(dir.path(), provider, tools), parent, bus);

    let spawned = runtime
        .spawn(spec("call the sleepy tool"))
        .await
        .expect("spawn");

    let deadline = Instant::now() + Duration::from_secs(1);
    let mut observed = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, events.recv()).await {
            Ok(Ok(event @ AgentProgress::ToolStarted { .. })) => {
                observed = Some(event);
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }

    let Some(AgentProgress::ToolStarted { agent, call, tool }) = observed else {
        panic!("the bus saw no ToolStarted within one second");
    };
    assert_eq!(agent, spawned.name);
    assert_eq!(tool, "sleepy");
    assert!(!call.as_str().is_empty());

    // 子代理还在跑 sleepy 工具：活动在终态 task.state 出现之前就可观测，
    // 这正是总线的意义。
    let running = runtime.list();
    assert_eq!(running[0].status, RunStatus::Running);
    assert!(
        running[0].progress_count() >= 1,
        "a published event is counted on the handle"
    );
    let text = list_agents_text(&runtime, dir.path()).await;
    assert!(
        text.contains("progress="),
        "list_agents must report published progress: {text}"
    );

    let handles = runtime
        .wait(
            std::slice::from_ref(&spawned.name),
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(handles[0].tool_calls, 1);

    // 终态事件也会转发，因此总线监听者能看到完整生命周期，而不只是工具调用。
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut finished = None;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        match tokio::time::timeout(deadline - now, events.recv()).await {
            Ok(Ok(event @ AgentProgress::Finished { .. })) => {
                finished = Some(event);
                break;
            }
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    assert!(
        matches!(finished, Some(AgentProgress::Finished { ref status, .. }) if status == "completed"),
        "the bus relays the terminal event: {finished:?}"
    );
}

/// 没有总线（没人订阅）时发布计数为 0，list_agents 也这么报。
#[tokio::test]
async fn a_runtime_without_a_bus_reports_zero_published_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![reply("done")],
        Duration::from_millis(50),
    ));
    let runtime = TeamRuntime::new(
        host_with_tools(dir.path(), provider, Registry::new()),
        parent,
    );

    runtime.spawn(spec("nobody watches")).await.expect("spawn");
    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    assert_eq!(
        handles[0].progress_count(),
        0,
        "events sent to no receiver are not published"
    );

    let text = list_agents_text(&runtime, dir.path()).await;
    assert!(
        text.contains("progress=0"),
        "an unwatched child reports progress=0: {text}"
    );
}

/// 子代理到终态后转发任务必须被回收：缓存复用的运行时不回收旧任务就会越积越多。
#[tokio::test]
async fn progress_forwarders_are_reclaimed_at_terminal() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (parent, _writer) = new_parent(dir.path());
    let provider = Arc::new(Scripted::delayed(
        vec![reply("done")],
        Duration::from_millis(10),
    ));
    let (bus, _events) = tokio::sync::broadcast::channel(16);
    let runtime = TeamRuntime::with_progress_bus(
        host_with_tools(dir.path(), provider, Registry::new()),
        parent,
        bus,
    );

    runtime.spawn(spec("short lived")).await.expect("spawn");
    // spawn 返回时转发任务已经就位；这条断言同时证明转发确实被创建了。
    assert_eq!(
        runtime.live_progress_forwarders(),
        1,
        "a child with a bus gets one forwarder"
    );

    let handles = runtime.wait(&[], Some(Duration::from_secs(5))).await;
    assert_eq!(handles[0].status, RunStatus::Completed);
    // abort 只是发出取消信号，任务由调度器稍后收尾；给一小段时间再断言归零。
    let deadline = Instant::now() + Duration::from_secs(1);
    while runtime.live_progress_forwarders() > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        runtime.live_progress_forwarders(),
        0,
        "a finished child must not leave a forwarder behind"
    );
}

/// 缓存复用运行时：换总线后旧总线不再收到事件，仍在跑的子代理改由新总线继续转发。
#[tokio::test]
async fn replacing_the_bus_redirects_a_running_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut tools = Registry::new();
    tools.register(Arc::new(Sleepy)).expect("register sleepy");
    let (parent, _writer) = new_parent(dir.path());
    // 首条回复延迟 100ms：换总线时子代理还没开始发进度，旧总线必然是干净的。
    let provider = Arc::new(Scripted::delayed(
        vec![tool_reply("sleepy", json!({})), reply("slept well")],
        Duration::from_millis(100),
    ));
    let (old_bus, mut old_events) = tokio::sync::broadcast::channel(16);
    let runtime = TeamRuntime::with_progress_bus(
        host_with_tools(dir.path(), provider, tools),
        parent,
        old_bus,
    );
    let spawned = runtime
        .spawn(spec("call the sleepy tool"))
        .await
        .expect("spawn");

    let (new_bus, mut new_events) = tokio::sync::broadcast::channel(16);
    runtime.set_progress_bus(Some(new_bus));
    assert_eq!(
        runtime.live_progress_forwarders(),
        1,
        "the running child must be re-attached to the replacement bus"
    );

    // 新总线要看到子代理余下的生命周期，至少包括终端事件。
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_event = false;
    let mut finished = None;
    while Instant::now() < deadline {
        match tokio::time::timeout(Duration::from_millis(500), new_events.recv()).await {
            Ok(Ok(AgentProgress::Finished { status, .. })) => {
                saw_event = true;
                finished = Some(status);
                break;
            }
            Ok(Ok(_)) => saw_event = true,
            Ok(Err(_)) | Err(_) => break,
        }
    }
    assert!(saw_event, "the replacement bus saw no progress at all");
    assert_eq!(finished.as_deref(), Some("completed"));

    let handles = runtime
        .wait(
            std::slice::from_ref(&spawned.name),
            Some(Duration::from_secs(5)),
        )
        .await;
    assert_eq!(handles[0].status, RunStatus::Completed);

    // 旧总线的接收端在换总线后不该再收到任何事件（转发任务已被 abort）。
    assert!(
        matches!(
            old_events.try_recv(),
            Err(tokio::sync::broadcast::error::TryRecvError::Empty)
                | Err(tokio::sync::broadcast::error::TryRecvError::Closed)
        ),
        "the replaced bus must stop receiving events"
    );
}
