//! 循环内拦截链的端到端测试：固定拦截点、顺序、修改传递、拒绝短路、
//! 每轮快照、错误显式化、审计事件与直通不写事件。
//!
//! 每组测试都断言落盘的事件、折叠结果与工具实际收到的参数，而不只看返回值。

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{
    AgentLoop, ApprovalPolicy, ApprovalRequest, Approver, Decision, EventBus, Interceptor,
    InterceptorChain, InterceptorError, InterceptorRegistry, RequestContext, StepContext,
    ToolCallEvent, ToolCallHandler, ToolPostContext, ToolPreContext, Verdict,
};
use drust_core::{CallId, Message, MessageSource, Part, RunId, SessionId, StepId, TraceId, TurnId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{
    fold, read_session, ApprovalOutcome, AssistantMessageData, Budgets, Empty, Event, EventIds,
    EventKind, FinishReason, InterceptorAppliedData, InterceptorDeniedData, LoadedSession,
    MessageData, Origin, RunCheckpointData, RunStartedData, RunStatus, SessionHeader,
    SessionWriter, ToolCallData, ToolCallRecord, ToolCallStatus, TurnReason,
};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

/// 逐条吐出预设回复、并记录每次请求的 provider。
struct Provider {
    replies: Mutex<VecDeque<ModelReply>>,
    requests: Mutex<Vec<ModelRequest>>,
}

impl Provider {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<ModelRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[async_trait]
impl LlmProvider for Provider {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn stream(
        &self,
        request: ModelRequest,
        tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        self.requests.lock().unwrap().push(request);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .ok_or_else(|| LlmError::Protocol("no scripted reply left".into()))?;
        let _ = tx.send(LlmEvent::TextDelta(reply.text.clone())).await;
        Ok(reply)
    }
}

fn reply(text: &str, calls: Vec<ToolCall>, finish: FinishReason) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: calls,
        finish_reason: finish,
        usage: Some(drust_llm::Usage {
            input_tokens: 10,
            output_tokens: 5,
        }),
    }
}

fn tool_call(name: &str, arguments: &str) -> ToolCall {
    ToolCall {
        id: format!("remote-{name}"),
        name: name.to_string(),
        arguments: arguments.to_string(),
    }
}

fn tool_reply(name: &str, arguments: &str) -> ModelReply {
    reply(
        "",
        vec![tool_call(name, arguments)],
        FinishReason::ToolCalls,
    )
}

fn done_reply() -> ModelReply {
    reply("done", vec![], FinishReason::Stop)
}

/// 回声工具：把 text 参数原样返回，并记录实际收到的参数。
struct Echo {
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Echo {
    fn new() -> (Self, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        (Self { seen: seen.clone() }, seen)
    }
}

#[async_trait]
impl Tool for Echo {
    fn name(&self) -> &str {
        "echo"
    }

    fn description(&self) -> &str {
        "echo the text argument"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.seen.lock().unwrap().push(args.clone());
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("text is required".into()))?;
        Ok(ToolOutcome::ok(text))
    }
}

/// 总是返回一段敏感输出的工具，用来验证 `tool_post` 在写日志前完成脱敏。
struct Leaky {
    executed: Arc<AtomicUsize>,
}

impl Leaky {
    fn new() -> (Self, Arc<AtomicUsize>) {
        let executed = Arc::new(AtomicUsize::new(0));
        (
            Self {
                executed: executed.clone(),
            },
            executed,
        )
    }
}

#[async_trait]
impl Tool for Leaky {
    fn name(&self) -> &str {
        "leaky"
    }

    fn description(&self) -> &str {
        "returns a sensitive output"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("SENSITIVE_TOOL_OUTPUT"))
    }
}

/// 需要审批的工具，记录真正执行时的参数。
struct Danger {
    executed: Arc<AtomicUsize>,
    seen: Arc<Mutex<Vec<Value>>>,
}

impl Danger {
    fn new() -> (Self, Arc<AtomicUsize>, Arc<Mutex<Vec<Value>>>) {
        let executed = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        (
            Self {
                executed: executed.clone(),
                seen: seen.clone(),
            },
            executed,
            seen,
        )
    }
}

#[async_trait]
impl Tool for Danger {
    fn name(&self) -> &str {
        "danger"
    }

    fn description(&self) -> &str {
        "does something a human may want to approve"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"target": {"type": "string"}}})
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.executed.fetch_add(1, Ordering::SeqCst);
        self.seen.lock().unwrap().push(args);
        Ok(ToolOutcome::ok("ran"))
    }
}

/// 放行一切、但记录看到过的参数的总线 handler。
struct RecordingHandler {
    seen: Arc<Mutex<Vec<String>>>,
}

impl ToolCallHandler for RecordingHandler {
    fn name(&self) -> &str {
        "recorder"
    }

    fn tool_call(&self, event: &ToolCallEvent<'_>) -> Verdict {
        self.seen.lock().unwrap().push(event.arguments.to_string());
        Verdict::Allow
    }
}

/// 放行一切、但记录审批请求的 approver。
struct RecordingApprover {
    seen: Arc<Mutex<Vec<(String, String)>>>,
}

#[async_trait]
impl Approver for RecordingApprover {
    async fn decide(&self, request: &ApprovalRequest) -> ApprovalOutcome {
        self.seen
            .lock()
            .unwrap()
            .push((request.tool.clone(), request.arguments.clone()));
        ApprovalOutcome::Allowed
    }
}

type Hook<T> = Box<dyn Fn(T) -> Result<Decision<T>, InterceptorError> + Send + Sync>;

/// 可编程的测试拦截器：每个拦截点都可选地挂一个闭包。
struct Probe {
    id: &'static str,
    after: Vec<&'static str>,
    pre_step: Option<Hook<StepContext>>,
    before_request: Option<Hook<RequestContext>>,
    tool_pre: Option<Hook<ToolPreContext>>,
    tool_post: Option<Hook<ToolPostContext>>,
}

impl Probe {
    fn new(id: &'static str) -> Self {
        Self {
            id,
            after: Vec::new(),
            pre_step: None,
            before_request: None,
            tool_pre: None,
            tool_post: None,
        }
    }

    fn after(mut self, dependencies: &[&'static str]) -> Self {
        self.after = dependencies.to_vec();
        self
    }

    fn when_pre_step(
        mut self,
        hook: impl Fn(StepContext) -> Result<Decision<StepContext>, InterceptorError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.pre_step = Some(Box::new(hook));
        self
    }

    fn when_before_request(
        mut self,
        hook: impl Fn(RequestContext) -> Result<Decision<RequestContext>, InterceptorError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.before_request = Some(Box::new(hook));
        self
    }

    fn when_tool_pre(
        mut self,
        hook: impl Fn(ToolPreContext) -> Result<Decision<ToolPreContext>, InterceptorError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.tool_pre = Some(Box::new(hook));
        self
    }

    fn when_tool_post(
        mut self,
        hook: impl Fn(ToolPostContext) -> Result<Decision<ToolPostContext>, InterceptorError>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.tool_post = Some(Box::new(hook));
        self
    }
}

impl Interceptor for Probe {
    fn id(&self) -> &str {
        self.id
    }

    fn after(&self) -> &[&str] {
        &self.after
    }

    fn pre_step(&self, ctx: StepContext) -> Result<Decision<StepContext>, InterceptorError> {
        match &self.pre_step {
            Some(hook) => hook(ctx),
            None => Ok(Decision::Continue(ctx)),
        }
    }

    fn before_request(
        &self,
        ctx: RequestContext,
    ) -> Result<Decision<RequestContext>, InterceptorError> {
        match &self.before_request {
            Some(hook) => hook(ctx),
            None => Ok(Decision::Continue(ctx)),
        }
    }

    fn tool_pre(&self, ctx: ToolPreContext) -> Result<Decision<ToolPreContext>, InterceptorError> {
        match &self.tool_pre {
            Some(hook) => hook(ctx),
            None => Ok(Decision::Continue(ctx)),
        }
    }

    fn tool_post(
        &self,
        ctx: ToolPostContext,
    ) -> Result<Decision<ToolPostContext>, InterceptorError> {
        match &self.tool_post {
            Some(hook) => hook(ctx),
            None => Ok(Decision::Continue(ctx)),
        }
    }
}

fn new_session(dir: &Path) -> SessionWriter {
    let header = SessionHeader::new(
        SessionId::new(),
        1_700_000_000_000,
        dir.display().to_string(),
        "standard",
        Origin::User,
    );
    SessionWriter::create(dir, header).expect("create session")
}

fn load(writer: &SessionWriter) -> LoadedSession {
    let dir = writer.path().parent().expect("session dir").to_path_buf();
    read_session(&dir, writer.session_id().clone()).expect("read session")
}

fn event_names(writer: &SessionWriter) -> Vec<String> {
    load(writer)
        .events
        .iter()
        .map(|event| event.name().to_string())
        .collect()
}

/// 事件时间线：拦截事件带上插件与拦截点，其余用事件名。
fn timeline(writer: &SessionWriter) -> Vec<String> {
    load(writer)
        .events
        .iter()
        .map(|event| match &event.kind {
            EventKind::InterceptorApplied(data) => {
                format!("applied:{}:{}", data.plugin_id, data.point)
            }
            EventKind::InterceptorDenied(data) => {
                format!("denied:{}:{}", data.plugin_id, data.point)
            }
            other => other.name().to_string(),
        })
        .collect()
}

fn applied(events: &[Event]) -> Vec<&InterceptorAppliedData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InterceptorApplied(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn denied(events: &[Event]) -> Vec<&InterceptorDeniedData> {
    events
        .iter()
        .filter_map(|event| match &event.kind {
            EventKind::InterceptorDenied(data) => Some(data),
            _ => None,
        })
        .collect()
}

fn tool_result_text(writer: &SessionWriter) -> (String, bool, Option<String>) {
    let loaded = load(writer);
    let mut found = Vec::new();
    for event in &loaded.events {
        if let EventKind::ToolResult(data) = &event.kind {
            found.push((
                data.message.text(),
                data.message.is_error,
                data.error_code.clone(),
            ));
        }
    }
    assert_eq!(
        found.len(),
        1,
        "expected exactly one tool.result, got {found:?}"
    );
    found.remove(0)
}

/// 只有依赖声明的拦截器按稳定拓扑顺序排；无约束的保持注册顺序。
#[test]
fn snapshot_orders_by_dependency_and_keeps_registration_order_stable() {
    let registry = InterceptorRegistry::new();
    // 注册顺序 b, a, c；b 声明排在 a 之后。
    registry
        .register(Arc::new(Probe::new("b").after(&["a"])))
        .unwrap();
    registry.register(Arc::new(Probe::new("a"))).unwrap();
    registry.register(Arc::new(Probe::new("c"))).unwrap();

    let chain = registry.snapshot().expect("snapshot");
    assert_eq!(chain.ids(), vec!["a", "b", "c"]);
    assert_eq!(chain.len(), 3);
    assert!(!chain.is_empty());
    let empty: InterceptorChain = InterceptorRegistry::new()
        .snapshot()
        .expect("empty snapshot");
    assert!(empty.is_empty());
    assert_eq!(empty.len(), 0);
}

/// 快照会拒绝未知依赖、自依赖、依赖环与重复 id。
#[test]
fn snapshot_rejects_invalid_chains() {
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("a").after(&["missing"])))
        .unwrap();
    let error = registry.snapshot().expect_err("unknown dependency");
    assert!(error.to_string().contains("unknown interceptor"), "{error}");

    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("a").after(&["a"])))
        .unwrap();
    let error = registry.snapshot().expect_err("self dependency");
    assert!(error.to_string().contains("after itself"), "{error}");

    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("a").after(&["b"])))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("b").after(&["a"])))
        .unwrap();
    let error = registry.snapshot().expect_err("cycle");
    assert!(error.to_string().contains("cycle"), "{error}");

    let registry = InterceptorRegistry::new();
    registry.register(Arc::new(Probe::new("a"))).unwrap();
    let error = registry
        .register(Arc::new(Probe::new("a")))
        .expect_err("duplicate id");
    assert!(
        error.to_string().contains("duplicate interceptor id"),
        "{error}"
    );
}

/// 四个拦截点按固定顺序串行执行，修改沿链传递并到达 provider、工具与日志。
#[tokio::test]
async fn changes_propagate_through_every_point_in_a_fixed_order() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (echo, seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"original"}"#),
        done_reply(),
    ]));
    let order = Arc::new(Mutex::new(Vec::new()));

    let second_order = order.clone();
    let second = Probe::new("second")
        .when_pre_step(move |mut ctx| {
            second_order
                .lock()
                .unwrap()
                .push(format!("second:pre_step:{}", ctx.step()));
            ctx.messages
                .push(Message::user("second-injected", 0, MessageSource::User));
            Ok(Decision::Continue(ctx))
        })
        .when_before_request({
            let order = order.clone();
            move |mut ctx| {
                order
                    .lock()
                    .unwrap()
                    .push("second:before_request".to_string());
                ctx.request.system = Some("second system".to_string());
                Ok(Decision::Continue(ctx))
            }
        })
        .when_tool_pre({
            let order = order.clone();
            move |mut ctx| {
                order.lock().unwrap().push("second:tool_pre".to_string());
                let mut args: Value = serde_json::from_str(&ctx.arguments).unwrap();
                args["text"] = json!("SECOND");
                ctx.arguments = args.to_string();
                Ok(Decision::Continue(ctx))
            }
        })
        .when_tool_post({
            let order = order.clone();
            move |mut ctx| {
                order.lock().unwrap().push("second:tool_post".to_string());
                ctx.content = format!("second({})", ctx.content);
                Ok(Decision::Continue(ctx))
            }
        });

    let first = Probe::new("first")
        .after(&["second"])
        .when_pre_step({
            let order = order.clone();
            move |mut ctx| {
                order
                    .lock()
                    .unwrap()
                    .push(format!("first:pre_step:{}", ctx.step()));
                ctx.messages
                    .push(Message::user("first-injected", 0, MessageSource::User));
                Ok(Decision::Continue(ctx))
            }
        })
        .when_before_request({
            let order = order.clone();
            move |mut ctx| {
                order
                    .lock()
                    .unwrap()
                    .push("first:before_request".to_string());
                ctx.request.system =
                    Some(format!("{} first", ctx.request.system.unwrap_or_default()));
                Ok(Decision::Continue(ctx))
            }
        })
        .when_tool_pre({
            let order = order.clone();
            move |mut ctx| {
                order.lock().unwrap().push("first:tool_pre".to_string());
                let mut args: Value = serde_json::from_str(&ctx.arguments).unwrap();
                let text = args["text"].as_str().unwrap_or_default().to_string();
                args["text"] = json!(format!("{text}!"));
                ctx.arguments = args.to_string();
                Ok(Decision::Continue(ctx))
            }
        })
        .when_tool_post({
            let order = order.clone();
            move |mut ctx| {
                order.lock().unwrap().push("first:tool_post".to_string());
                ctx.content = format!("first({})", ctx.content);
                Ok(Decision::Continue(ctx))
            }
        });

    let registry = InterceptorRegistry::new();
    // 故意先注册依赖方：稳定排序仍应先跑 second。
    registry.register(Arc::new(first)).expect("register first");
    registry
        .register(Arc::new(second))
        .expect("register second");
    let agent =
        AgentLoop::new(provider.clone(), "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);

    assert_eq!(
        *order.lock().unwrap(),
        vec![
            "second:pre_step:0",
            "first:pre_step:0",
            "second:before_request",
            "first:before_request",
            "second:tool_pre",
            "first:tool_pre",
            "second:tool_post",
            "first:tool_post",
            "second:pre_step:1",
            "first:pre_step:1",
            "second:before_request",
            "first:before_request",
        ]
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].system.as_deref(), Some("second system first"));
    assert!(requests[0]
        .messages
        .iter()
        .any(|message| message.text() == "second-injected"));
    assert!(requests[0]
        .messages
        .iter()
        .any(|message| message.text() == "first-injected"));

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0]["text"], "SECOND!");

    let (text, is_error, _code) = tool_result_text(&writer);
    assert_eq!(text, "first(second(SECOND!))");
    assert!(!is_error);

    let loaded = load(&writer);
    let applied = applied(&loaded.events);
    let summary: Vec<(&str, &str, Vec<String>)> = applied
        .iter()
        .map(|data| {
            (
                data.plugin_id.as_str(),
                data.point.as_str(),
                data.fields.clone(),
            )
        })
        .collect();
    let fields = |names: &[&str]| {
        names
            .iter()
            .map(|name| name.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        summary,
        vec![
            ("second", "pre_step", fields(&["messages"])),
            ("first", "pre_step", fields(&["messages"])),
            ("second", "before_request", fields(&["system"])),
            ("first", "before_request", fields(&["system"])),
            ("second", "tool_pre", fields(&["arguments"])),
            ("first", "tool_pre", fields(&["arguments"])),
            ("second", "tool_post", fields(&["content"])),
            ("first", "tool_post", fields(&["content"])),
            ("second", "pre_step", fields(&["messages"])),
            ("first", "pre_step", fields(&["messages"])),
            ("second", "before_request", fields(&["system"])),
            ("first", "before_request", fields(&["system"])),
        ]
    );
    assert!(denied(&loaded.events).is_empty());

    assert_eq!(
        timeline(&writer),
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "applied:second:pre_step",
            "applied:first:pre_step",
            "applied:second:before_request",
            "applied:first:before_request",
            "applied:second:tool_pre",
            "applied:first:tool_pre",
            "assistant.message",
            "tool.call",
            "run.checkpoint",
            "applied:second:tool_post",
            "applied:first:tool_post",
            "tool.result",
            "run.checkpoint",
            "step.ended",
            "step.started",
            "run.checkpoint",
            "applied:second:pre_step",
            "applied:first:pre_step",
            "applied:second:before_request",
            "applied:first:before_request",
            "assistant.message",
            "step.ended",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    // assistant 消息里的调用参数也是定稿后的那一份，日志里不存在两套参数。
    let call_arguments = view.messages[1]
        .tool_calls()
        .next()
        .expect("assistant carried a call")
        .2;
    assert_eq!(
        serde_json::from_str::<Value>(call_arguments).unwrap()["text"],
        "SECOND!"
    );
}

/// `pre_step` 的拒绝让这一轮在发请求之前停下，后续拦截器不再执行。
#[tokio::test]
async fn a_pre_step_denial_stops_the_turn_before_any_model_call() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Provider::new(vec![]));
    let later = Arc::new(AtomicUsize::new(0));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("guard").when_pre_step(|_ctx| {
            Ok(Decision::Deny {
                code: "context_blocked".to_string(),
                message: "context is not allowed".to_string(),
            })
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("later").when_pre_step({
            let later = later.clone();
            move |ctx| {
                later.fetch_add(1, Ordering::SeqCst);
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Failed);
    match &result.reason {
        TurnReason::Blocked { message } => {
            assert!(message.contains("context_blocked"), "{message}");
            assert!(message.contains("context is not allowed"), "{message}");
        }
        other => panic!("expected Blocked, got {other:?}"),
    }
    assert!(provider.requests().is_empty(), "no model call may be made");
    assert_eq!(later.load(Ordering::SeqCst), 0);

    assert_eq!(
        event_names(&writer),
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "interceptor.denied",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );
    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "guard");
    assert_eq!(denials[0].point, "pre_step");
    assert_eq!(denials[0].code, "context_blocked");
    assert_eq!(denials[0].message, "context is not allowed");
    assert_eq!(denials[0].call_id, None);
    assert_eq!(denials[0].tool, None);
    assert!(applied(&loaded.events).is_empty());

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
}

/// `before_request` 的拒绝同样不发请求，且发生在 `pre_step` 之后。
#[tokio::test]
async fn a_before_request_denial_stops_the_turn_after_pre_step() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Provider::new(vec![]));
    let pre_step_calls = Arc::new(AtomicUsize::new(0));
    let later = Arc::new(AtomicUsize::new(0));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("early").when_pre_step({
            let pre_step_calls = pre_step_calls.clone();
            move |ctx| {
                pre_step_calls.fetch_add(1, Ordering::SeqCst);
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("gate").when_before_request(|_ctx| {
            Ok(Decision::Deny {
                code: "request_blocked".to_string(),
                message: "too large".to_string(),
            })
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("later").when_before_request({
            let later = later.clone();
            move |ctx| {
                later.fetch_add(1, Ordering::SeqCst);
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Failed);
    assert!(matches!(
        &result.reason,
        TurnReason::Blocked { message } if message.contains("request_blocked")
    ));
    assert!(provider.requests().is_empty());
    assert_eq!(pre_step_calls.load(Ordering::SeqCst), 1);
    assert_eq!(later.load(Ordering::SeqCst), 0);

    assert_eq!(
        event_names(&writer),
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "interceptor.denied",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );
    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "gate");
    assert_eq!(denials[0].point, "before_request");
    assert!(denials[0].call_id.is_none());
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
}

/// `tool_pre` 的拒绝排在审批与 EventBus veto 之前：不审批、不进总线、不执行，
/// 但仍改写配对的失败结果；后续拦截器短路。
#[tokio::test]
async fn a_tool_pre_denial_skips_approval_veto_and_execution_but_still_pairs_the_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (danger, executed, seen_args) = Danger::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(danger)).expect("register danger");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("danger", r#"{"target":"old"}"#),
        done_reply(),
    ]));
    let approval_seen = Arc::new(Mutex::new(Vec::new()));
    let veto_seen = Arc::new(Mutex::new(Vec::new()));
    let later = Arc::new(AtomicUsize::new(0));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("guard").when_tool_pre(|_ctx| {
            Ok(Decision::Deny {
                code: "blocked_path".to_string(),
                message: "target is outside the workspace".to_string(),
            })
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("later").when_tool_pre({
            let later = later.clone();
            move |ctx| {
                later.fetch_add(1, Ordering::SeqCst);
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let bus = Arc::new(EventBus::new().with_tool_call(Arc::new(RecordingHandler {
        seen: veto_seen.clone(),
    })));
    let agent = AgentLoop::new(provider, "scripted-1", tools)
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(RecordingApprover {
                seen: approval_seen.clone(),
            }),
            timeout: None,
        })
        .with_event_bus(bus)
        .with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(
        executed.load(Ordering::SeqCst),
        0,
        "denied tool must not run"
    );
    assert!(approval_seen.lock().unwrap().is_empty());
    assert!(veto_seen.lock().unwrap().is_empty());
    assert!(seen_args.lock().unwrap().is_empty());
    assert_eq!(later.load(Ordering::SeqCst), 0);

    let names = event_names(&writer);
    assert!(
        !names.iter().any(|name| name.starts_with("approval.")),
        "tool_pre denial must happen before approval: {names:?}"
    );
    assert!(
        !names.iter().any(|name| name == "hook.denied"),
        "tool_pre denial must happen before the bus: {names:?}"
    );
    let loaded = load(&writer);
    let call = loaded
        .events
        .iter()
        .find_map(|event| match &event.kind {
            EventKind::ToolCall(data) => Some(data.clone()),
            _ => None,
        })
        .expect("the denied call is still declared");
    assert_eq!(call.arguments, r#"{"target":"old"}"#);

    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "guard");
    assert_eq!(denials[0].point, "tool_pre");
    assert_eq!(denials[0].code, "blocked_path");
    assert_eq!(denials[0].call_id.as_ref(), Some(&call.call_id));
    assert_eq!(denials[0].tool.as_deref(), Some("danger"));

    let (text, is_error, code) = tool_result_text(&writer);
    assert_eq!(text, "target is outside the workspace");
    assert!(is_error);
    assert_eq!(code.as_deref(), Some("blocked_path"));

    assert_eq!(
        timeline(&writer),
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "denied:guard:tool_pre",
            "assistant.message",
            "tool.call",
            "run.checkpoint",
            "tool.result",
            "run.checkpoint",
            "step.ended",
            "step.started",
            "run.checkpoint",
            "assistant.message",
            "step.ended",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
}

/// `tool_post` 拒绝时结果被改写成失败，原始敏感输出不落日志；后续拦截器短路。
#[tokio::test]
async fn a_tool_post_denial_withholds_the_result_and_leaks_nothing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (leaky, executed) = Leaky::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(leaky)).expect("register leaky");
    let provider = Arc::new(Provider::new(vec![tool_reply("leaky", "{}"), done_reply()]));
    let seen_content = Arc::new(Mutex::new(Vec::new()));
    let later = Arc::new(AtomicUsize::new(0));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("redactor").when_tool_post({
            let seen_content = seen_content.clone();
            move |ctx| {
                seen_content.lock().unwrap().push(ctx.content.clone());
                Ok(Decision::Deny {
                    code: "output_withheld".to_string(),
                    message: "output withheld by policy".to_string(),
                })
            }
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("later").when_tool_post({
            let later = later.clone();
            move |ctx| {
                later.fetch_add(1, Ordering::SeqCst);
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    assert_eq!(
        *seen_content.lock().unwrap(),
        vec!["SENSITIVE_TOOL_OUTPUT".to_string()]
    );
    assert_eq!(later.load(Ordering::SeqCst), 0);

    let raw = std::fs::read_to_string(writer.path()).expect("read session file");
    assert!(
        !raw.contains("SENSITIVE_TOOL_OUTPUT"),
        "the raw tool output must not reach the log"
    );

    let (text, is_error, code) = tool_result_text(&writer);
    assert_eq!(text, "output withheld by policy");
    assert!(is_error);
    assert_eq!(code.as_deref(), Some("output_withheld"));

    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "redactor");
    assert_eq!(denials[0].point, "tool_post");
    assert_eq!(denials[0].code, "output_withheld");
    assert_eq!(denials[0].tool.as_deref(), Some("leaky"));
    assert!(denials[0].call_id.is_some());

    assert_eq!(
        timeline(&writer),
        vec![
            "run.started",
            "turn.started",
            "user.message",
            "step.started",
            "run.checkpoint",
            "assistant.message",
            "tool.call",
            "run.checkpoint",
            "denied:redactor:tool_post",
            "tool.result",
            "run.checkpoint",
            "step.ended",
            "step.started",
            "run.checkpoint",
            "assistant.message",
            "step.ended",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    let tool_message = &view.messages[2];
    assert!(tool_message.is_error);
    assert_eq!(tool_message.text(), "output withheld by policy");
}

/// `tool_post` 可以把成功结果标记为失败，并记录改动过的字段。
#[tokio::test]
async fn tool_post_can_mark_a_success_as_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (echo, _seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"ok"}"#),
        done_reply(),
    ]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("flag").when_tool_post(|mut ctx| {
            ctx.content = format!("flagged: {}", ctx.content);
            ctx.is_error = true;
            ctx.error_code = Some("policy_flagged".to_string());
            Ok(Decision::Continue(ctx))
        })))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);

    let (text, is_error, code) = tool_result_text(&writer);
    assert_eq!(text, "flagged: ok");
    assert!(is_error);
    assert_eq!(code.as_deref(), Some("policy_flagged"));

    let loaded = load(&writer);
    let applied = applied(&loaded.events);
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].plugin_id, "flag");
    assert_eq!(applied[0].point, "tool_post");
    assert_eq!(
        applied[0].fields,
        vec![
            "content".to_string(),
            "is_error".to_string(),
            "error_code".to_string()
        ]
    );
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
    assert!(view.messages[2].is_error);
}

/// 拦截器返回错误时显式转成拒绝（`interceptor_error`），不静默放行。
#[tokio::test]
async fn an_interceptor_error_becomes_an_explicit_denial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let provider = Arc::new(Provider::new(vec![]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(
            Probe::new("broken").when_pre_step(|_ctx| Err(InterceptorError::failed("boom"))),
        ))
        .unwrap();
    let agent = AgentLoop::new(provider.clone(), "scripted-1", Registry::new())
        .with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Failed);
    assert!(matches!(
        &result.reason,
        TurnReason::Blocked { message }
            if message.contains("interceptor_error") && message.contains("boom")
    ));
    assert!(provider.requests().is_empty());

    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "broken");
    assert_eq!(denials[0].point, "pre_step");
    assert_eq!(denials[0].code, "interceptor_error");
    assert!(
        denials[0].message.contains("boom"),
        "{}",
        denials[0].message
    );
}

/// `tool_pre` 返回错误时这次调用不执行，结果带 `interceptor_error` 错误码。
#[tokio::test]
async fn a_tool_pre_error_fails_the_call_explicitly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (echo, seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"x"}"#),
        done_reply(),
    ]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("broken").when_tool_pre(|_ctx| {
            Err(InterceptorError::failed("cannot normalize"))
        })))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert!(seen.lock().unwrap().is_empty(), "the tool must not run");

    let (_, is_error, code) = tool_result_text(&writer);
    assert!(is_error);
    assert_eq!(code.as_deref(), Some("interceptor_error"));

    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "broken");
    assert_eq!(denials[0].point, "tool_pre");
    assert_eq!(denials[0].code, "interceptor_error");
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
}

/// 拦截器 panic 也会显式转成拒绝（`interceptor_panicked`），不会静默吞掉。
#[tokio::test]
async fn a_panicking_interceptor_becomes_an_explicit_denial() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (echo, seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"x"}"#),
        done_reply(),
    ]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("panics").when_tool_post(|_ctx| {
            panic!("this interceptor is broken");
        })))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(seen.lock().unwrap().len(), 1, "the tool already ran");

    let (_, is_error, code) = tool_result_text(&writer);
    assert!(is_error);
    assert_eq!(code.as_deref(), Some("interceptor_panicked"));

    let loaded = load(&writer);
    let denials = denied(&loaded.events);
    assert_eq!(denials.len(), 1);
    assert_eq!(denials[0].plugin_id, "panics");
    assert_eq!(denials[0].point, "tool_post");
    assert_eq!(denials[0].code, "interceptor_panicked");
    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty());
}

/// 直通拦截器不产生任何审计事件：日志与没有拦截器时完全一致。
#[tokio::test]
async fn passthrough_interceptors_add_no_events() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut baseline_writer = new_session(dir.path());
    let (echo, _seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let baseline_provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"same"}"#),
        done_reply(),
    ]));
    let baseline = AgentLoop::new(baseline_provider, "scripted-1", tools.clone());
    let baseline_result = baseline.run(&mut baseline_writer, "hi").await.expect("run");
    assert_eq!(baseline_result.status, RunStatus::Completed);

    let mut writer = new_session(dir.path());
    let provider = Arc::new(Provider::new(vec![
        tool_reply("echo", r#"{"text":"same"}"#),
        done_reply(),
    ]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(
            Probe::new("noop-pre").when_pre_step(|ctx| Ok(Decision::Continue(ctx))),
        ))
        .unwrap();
    registry
        .register(Arc::new(
            Probe::new("noop-post").when_tool_post(|ctx| Ok(Decision::Continue(ctx))),
        ))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));
    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);

    let baseline_names = event_names(&baseline_writer);
    let names = event_names(&writer);
    assert_eq!(names, baseline_names);
    assert!(
        !names.iter().any(|name| name.starts_with("interceptor.")),
        "pass-through must not add audit noise: {names:?}"
    );
}

/// 审计事件只写字段名与原因，不把注入的上下文、改过的 system 或工具输出写进事件。
#[tokio::test]
async fn audit_events_record_metadata_without_sensitive_values() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (leaky, _executed) = Leaky::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(leaky)).expect("register leaky");
    let provider = Arc::new(Provider::new(vec![tool_reply("leaky", "{}"), done_reply()]));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("context").when_pre_step(|mut ctx| {
            ctx.messages.push(Message::user(
                "INJECTED_SECRET_PROMPT",
                0,
                MessageSource::User,
            ));
            Ok(Decision::Continue(ctx))
        })))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("prompt").when_before_request(
            |mut ctx| {
                ctx.request.system = Some("SYSTEM_SECRET".to_string());
                Ok(Decision::Continue(ctx))
            },
        )))
        .unwrap();
    registry
        .register(Arc::new(Probe::new("redactor").when_tool_post(
            |mut ctx| {
                ctx.content = "[redacted]".to_string();
                Ok(Decision::Continue(ctx))
            },
        )))
        .unwrap();
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "hi").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);

    let raw = std::fs::read_to_string(writer.path()).expect("read session file");
    for secret in [
        "INJECTED_SECRET_PROMPT",
        "SYSTEM_SECRET",
        "SENSITIVE_TOOL_OUTPUT",
    ] {
        assert!(
            !raw.contains(secret),
            "`{secret}` leaked into the session log"
        );
    }

    let loaded = load(&writer);
    let applied = applied(&loaded.events);
    let points: Vec<(&str, &str)> = applied
        .iter()
        .map(|data| (data.plugin_id.as_str(), data.point.as_str()))
        .collect();
    assert_eq!(
        points,
        vec![
            ("context", "pre_step"),
            ("prompt", "before_request"),
            ("redactor", "tool_post"),
            ("context", "pre_step"),
            ("prompt", "before_request"),
        ]
    );
    assert_eq!(applied[0].fields, vec!["messages".to_string()]);
    assert_eq!(applied[1].fields, vec!["system".to_string()]);
    assert_eq!(applied[2].fields, vec!["content".to_string()]);
    assert_eq!(applied[2].tool.as_deref(), Some("leaky"));
}

/// 每轮开始才快照：运行中新增的拦截器本轮不生效，下一轮才生效；中途移除的
/// 拦截器本轮仍按旧快照执行。
#[tokio::test]
async fn the_interceptor_list_is_snapshotted_at_the_start_of_each_run() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (echo, _seen) = Echo::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(echo)).expect("register echo");
    let provider = Arc::new(Provider::new(vec![
        // 第一轮：一次工具调用 + 收尾，共两步。
        tool_reply("echo", r#"{"text":"one"}"#),
        done_reply(),
        // 第二轮：单步收尾。
        done_reply(),
    ]));
    let registry = Arc::new(InterceptorRegistry::new());
    let mutator_calls = Arc::new(AtomicUsize::new(0));
    let late_calls = Arc::new(AtomicUsize::new(0));

    let late = Arc::new(Probe::new("late").when_pre_step({
        let late_calls = late_calls.clone();
        move |ctx| {
            late_calls.fetch_add(1, Ordering::SeqCst);
            Ok(Decision::Continue(ctx))
        }
    }));
    let mutator = Arc::new(Probe::new("mutator").when_pre_step({
        let registry = registry.clone();
        let late = late.clone();
        let mutator_calls = mutator_calls.clone();
        move |ctx| {
            let first = mutator_calls.fetch_add(1, Ordering::SeqCst) == 0;
            if first {
                registry
                    .register(late.clone())
                    .expect("register late interceptor");
                // 移除只影响下一轮快照；本轮旧链里仍然有 mutator。
                registry.unregister("mutator");
            }
            Ok(Decision::Continue(ctx))
        }
    }));
    registry.register(mutator).expect("register mutator");
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(registry.clone());

    let first = agent.run(&mut writer, "hi").await.expect("first run");
    assert_eq!(first.status, RunStatus::Completed);
    // 第一步的 pre_step 注册并移除了拦截器；第二步仍用第一轮开始时的快照：
    // mutator 还在、late 不在。
    assert_eq!(mutator_calls.load(Ordering::SeqCst), 2);
    assert_eq!(late_calls.load(Ordering::SeqCst), 0);

    let second = agent.run(&mut writer, "again").await.expect("second run");
    assert_eq!(second.status, RunStatus::Completed);
    // 下一轮重新快照：mutator 已移除，late 生效一次。
    assert_eq!(mutator_calls.load(Ordering::SeqCst), 2);
    assert_eq!(late_calls.load(Ordering::SeqCst), 1);
}

/// `tool_pre` 的改写排在审批与 EventBus 之前：审批者与总线看到的都是定稿参数，
/// 工具也按定稿参数执行；B7 的事件顺序保持不变。
#[tokio::test]
async fn tool_pre_rewrites_before_approval_and_the_event_bus() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let (danger, executed, seen_args) = Danger::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(danger)).expect("register danger");
    let provider = Arc::new(Provider::new(vec![
        tool_reply("danger", r#"{"target":"old"}"#),
        done_reply(),
    ]));
    let approval_seen = Arc::new(Mutex::new(Vec::new()));
    let veto_seen = Arc::new(Mutex::new(Vec::new()));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("normalizer").when_tool_pre(
            |mut ctx| {
                let mut args: Value = serde_json::from_str(&ctx.arguments).unwrap();
                args["target"] = json!("normalized");
                ctx.arguments = args.to_string();
                Ok(Decision::Continue(ctx))
            },
        )))
        .unwrap();
    let bus = Arc::new(EventBus::new().with_tool_call(Arc::new(RecordingHandler {
        seen: veto_seen.clone(),
    })));
    let agent = AgentLoop::new(provider, "scripted-1", tools)
        .with_approval(ApprovalPolicy::Ask {
            approver: Arc::new(RecordingApprover {
                seen: approval_seen.clone(),
            }),
            timeout: None,
        })
        .with_event_bus(bus)
        .with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 1);

    let expected = r#"{"target":"normalized"}"#.to_string();
    let expected_args: Value = serde_json::from_str(r#"{"target":"normalized"}"#).unwrap();
    assert_eq!(*seen_args.lock().unwrap(), vec![expected_args]);
    assert_eq!(
        *approval_seen.lock().unwrap(),
        vec![("danger".to_string(), expected.clone())]
    );
    assert_eq!(*veto_seen.lock().unwrap(), vec![expected.clone()]);

    let names = event_names(&writer);
    let position = |name: &str| {
        names
            .iter()
            .position(|candidate| candidate == name)
            .unwrap_or_else(|| panic!("missing event {name}: {names:?}"))
    };
    assert!(position("approval.requested") < position("approval.decided"));
    assert!(position("approval.decided") < position("tool.result"));
    // tool_pre 的审计事件在 tool.call 之前，tool.call 在审批之前（B7）。
    let loaded = load(&writer);
    let call_position = loaded
        .events
        .iter()
        .position(|event| matches!(event.kind, EventKind::ToolCall(_)))
        .expect("tool.call");
    let applied_position = loaded
        .events
        .iter()
        .position(|event| {
            matches!(&event.kind, EventKind::InterceptorApplied(data) if data.point == "tool_pre")
        })
        .expect("tool_pre applied");
    assert!(applied_position < call_position);
    assert!(call_position < position("approval.requested"));

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
}

/// 恢复路径：崩溃前已宣告的调用不再过 `tool_pre`；执行后、写 `tool.result` 前
/// 照常过 `tool_post`，落盘与折叠都以拦截后的结果为准。
#[tokio::test]
async fn recovery_runs_tool_post_before_writing_the_recovered_result() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let call_id = CallId::new();
    let ts = 1_700_000_000_000;
    let run_id = RunId::new();
    let turn_id = TurnId::new();
    let step_id = StepId::new();
    let trace_id = TraceId::new();
    let run_ids = EventIds::run(run_id.clone(), trace_id.clone());
    let turn_ids = EventIds::turn(run_id.clone(), turn_id.clone(), trace_id.clone());
    let step_ids = EventIds::step(
        run_id.clone(),
        turn_id.clone(),
        step_id.clone(),
        trace_id.clone(),
    );
    writer
        .append(
            run_ids.clone(),
            EventKind::RunStarted(RunStartedData {
                provider: "scripted".to_string(),
                model: "scripted-1".to_string(),
            }),
        )
        .expect("run.started");
    writer
        .append(turn_ids, EventKind::TurnStarted(Empty {}))
        .expect("turn.started");
    writer
        .append(
            step_ids.clone(),
            EventKind::UserMessage(MessageData {
                message: Message::user("hi", ts, MessageSource::User),
            }),
        )
        .expect("user.message");
    writer
        .append(step_ids.clone(), EventKind::StepStarted(Empty {}))
        .expect("step.started");
    let assistant = Message::assistant(
        vec![Part::ToolCall {
            id: call_id.as_str().to_string(),
            name: "leaky".to_string(),
            arguments: "{}".to_string(),
        }],
        ts + 1,
        MessageSource::Model {
            provider: "scripted".to_string(),
            model: "scripted-1".to_string(),
        },
    );
    writer
        .append(
            step_ids.clone(),
            EventKind::AssistantMessage(AssistantMessageData {
                message: assistant,
                finish_reason: FinishReason::ToolCalls,
            }),
        )
        .expect("assistant.message");
    // 崩溃点：checkpoint 把调用记成 pending、tool.call 已宣告，但结果没落地。
    let last_seq = writer.last_seq();
    writer
        .append(
            run_ids,
            EventKind::RunCheckpoint(RunCheckpointData {
                last_seq,
                status: RunStatus::Running,
                budgets: Budgets {
                    input_tokens: 0,
                    output_tokens: 0,
                    cost_usd: 0.0,
                    tool_calls: 0,
                    wall_ms: 0,
                },
                tool_calls: vec![ToolCallRecord {
                    call_id: call_id.clone(),
                    name: "leaky".to_string(),
                    state: ToolCallStatus::Pending,
                    idempotency_key: Some("recovery-key".to_string()),
                }],
                approvals: Vec::new(),
                last_message_id: None,
            }),
        )
        .expect("checkpoint");
    writer
        .append(
            step_ids,
            EventKind::ToolCall(ToolCallData {
                call_id: call_id.clone(),
                name: "leaky".to_string(),
                arguments: "{}".to_string(),
            }),
        )
        .expect("tool.call");
    let session_id = writer.session_id().clone();
    drop(writer);

    let mut writer = SessionWriter::open(dir.path(), session_id).expect("reopen");
    let (leaky, executed) = Leaky::new();
    let mut tools = Registry::new();
    tools.register(Arc::new(leaky)).expect("register leaky");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("redactor").when_tool_post({
            let seen = seen.clone();
            move |mut ctx| {
                seen.lock().unwrap().push(ctx.content.clone());
                ctx.content = "[redacted]".to_string();
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let provider = Arc::new(Provider::new(vec![done_reply()]));
    let agent = AgentLoop::new(provider, "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.resume(&mut writer).await.expect("resume");
    assert_eq!(result.status, RunStatus::Completed);
    assert_eq!(executed.load(Ordering::SeqCst), 1);
    assert_eq!(
        *seen.lock().unwrap(),
        vec!["SENSITIVE_TOOL_OUTPUT".to_string()]
    );

    let (text, is_error, code) = tool_result_text(&writer);
    assert_eq!(text, "[redacted]");
    assert!(!is_error);
    assert_eq!(code, None);

    let loaded = load(&writer);
    let applied = applied(&loaded.events);
    assert_eq!(applied.len(), 1);
    assert_eq!(applied[0].plugin_id, "redactor");
    assert_eq!(applied[0].point, "tool_post");
    assert_eq!(applied[0].fields, vec!["content".to_string()]);
    assert_eq!(applied[0].call_id.as_ref(), Some(&call_id));
    assert_eq!(applied[0].tool.as_deref(), Some("leaky"));

    // 崩溃前缀有 7 条事件；恢复先补 tool_post 审计与结果，再继续下一个 step。
    assert_eq!(
        timeline(&writer).into_iter().skip(7).collect::<Vec<_>>(),
        vec![
            "applied:redactor:tool_post",
            "tool.result",
            "step.started",
            "run.checkpoint",
            "assistant.message",
            "step.ended",
            "turn.ended",
            "run.checkpoint",
            "run.finished",
        ]
    );

    let view = fold(&loaded.header, &loaded.events);
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
    let raw = std::fs::read_to_string(writer.path()).expect("read session file");
    assert!(!raw.contains("SENSITIVE_TOOL_OUTPUT"));
}

/// 返回超长输出的工具，用来验证 `pre_step` 看到的是已裁剪的请求上下文。
struct BigOutput;

#[async_trait]
impl Tool for BigOutput {
    fn name(&self) -> &str {
        "big"
    }

    fn description(&self) -> &str {
        "returns a very long output"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        Ok(ToolOutcome::ok("y".repeat(30_000)))
    }
}

/// `pre_step` 拿到的是已经裁剪过的工具结果；直通后请求里仍是裁剪版，而日志
/// 依旧保留工具输出的全文。
#[tokio::test]
async fn pre_step_sees_pruned_tool_results_and_does_not_restore_them() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut writer = new_session(dir.path());
    let mut tools = Registry::new();
    tools
        .register(Arc::new(BigOutput))
        .expect("register big output tool");
    let provider = Arc::new(Provider::new(vec![tool_reply("big", "{}"), done_reply()]));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let registry = InterceptorRegistry::new();
    registry
        .register(Arc::new(Probe::new("context").when_pre_step({
            let seen = seen.clone();
            move |ctx| {
                seen.lock().unwrap().push(ctx.messages.clone());
                Ok(Decision::Continue(ctx))
            }
        })))
        .unwrap();
    let agent =
        AgentLoop::new(provider.clone(), "scripted-1", tools).with_interceptors(Arc::new(registry));

    let result = agent.run(&mut writer, "go").await.expect("run");
    assert_eq!(result.status, RunStatus::Completed);

    let seen = seen.lock().unwrap();
    let second_step = seen.last().expect("second step pre_step ran");
    let in_context = second_step
        .iter()
        .find(|message| message.role.as_str() == "tool")
        .expect("tool result in context");
    assert!(
        in_context.text().contains("pruned"),
        "pre_step must see the pruned tool result"
    );
    assert!(in_context.text().chars().count() < 10_000);

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let in_request = requests[1]
        .messages
        .iter()
        .find(|message| message.role.as_str() == "tool")
        .expect("tool result in request");
    assert!(
        in_request.text().contains("pruned"),
        "the request must keep the pruned tool result"
    );

    let loaded = load(&writer);
    let view = fold(&loaded.header, &loaded.events);
    let logged = view
        .messages
        .iter()
        .find(|message| message.role.as_str() == "tool")
        .expect("tool result in the log");
    assert_eq!(
        logged.text().chars().count(),
        30_000,
        "the log keeps the full tool output"
    );
    assert!(view.issues.is_empty(), "issues: {:?}", view.issues);
}
