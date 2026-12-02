//! The executor seam: batching, overlap, cancellation, and failure mapping.
//!
//! These tests drive NativeExecutor directly, with no provider or session, so
//! the timing of a batch is the observable under test.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::{json, Value};

use drust_agent::{AgentLoop, NativeExecutor, RunHooks, ToolExecutor, ToolRun};
use drust_core::{CallId, SessionId};
use drust_llm::{LlmError, LlmEvent, LlmProvider, ModelReply, ModelRequest, ToolCall};
use drust_session::{FinishReason, Origin, SessionHeader, SessionWriter};
use drust_tools::{Registry, Tool, ToolContext, ToolError, ToolOutcome};

/// A tool that sleeps for its configured delay, then echoes the text argument.
struct Slow {
    name: &'static str,
    parallel: bool,
    delay: Duration,
}

impl Slow {
    fn new(name: &'static str, parallel: bool, delay_ms: u64) -> Self {
        Self {
            name,
            parallel,
            delay: Duration::from_millis(delay_ms),
        }
    }
}

#[async_trait]
impl Tool for Slow {
    fn name(&self) -> &str {
        self.name
    }

    fn description(&self) -> &str {
        "sleep, then echo"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"text": {"type": "string"}}})
    }

    fn parallel_safe(&self) -> bool {
        self.parallel
    }

    async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        tokio::time::sleep(self.delay).await;
        let text = args
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or(self.name)
            .to_string();
        Ok(ToolOutcome::ok(text))
    }
}

/// Flips the shared cancellation flag, then reports success.
struct Canceller {
    cancel: Arc<AtomicBool>,
}

#[async_trait]
impl Tool for Canceller {
    fn name(&self) -> &str {
        "canceller"
    }

    fn description(&self) -> &str {
        "ask the run to stop"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.cancel.store(true, Ordering::SeqCst);
        Ok(ToolOutcome::ok("cancelled"))
    }
}

/// Counts how many times it actually ran. It is not parallel-safe, so it can
/// only ever form its own batch after the previous batch finished.
struct Recorder {
    runs: Arc<AtomicUsize>,
}

#[async_trait]
impl Tool for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }

    fn description(&self) -> &str {
        "count runs"
    }

    fn schema(&self) -> Value {
        json!({"type": "object"})
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        Ok(ToolOutcome::ok("ran"))
    }
}

/// Records hook callbacks in order.
#[derive(Default)]
struct RecordingHooks {
    events: Mutex<Vec<String>>,
}

impl RunHooks for RecordingHooks {
    fn tool_call_started(&self, _call: &CallId, name: &str, _arguments: &str) {
        self.events
            .lock()
            .expect("hooks lock")
            .push(format!("started:{name}"));
    }

    fn tool_call_finished(
        &self,
        _call: &CallId,
        name: &str,
        _arguments: &str,
        _outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
        self.events
            .lock()
            .expect("hooks lock")
            .push(format!("finished:{name}"));
    }
}

fn registry(tools: Vec<Arc<dyn Tool>>) -> Registry {
    let mut registry = Registry::new();
    for tool in tools {
        registry.register(tool).expect("register tool");
    }
    registry
}

fn call(name: &str, arguments: &str) -> (CallId, ToolCall) {
    let id = CallId::new();
    (
        id.clone(),
        ToolCall {
            id: id.as_str().to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        },
    )
}

fn context() -> ToolContext {
    ToolContext::new(".")
}

#[tokio::test]
async fn parallel_batch_keeps_model_order() {
    let executor = NativeExecutor::new(registry(vec![
        Arc::new(Slow::new("slow", true, 200)),
        Arc::new(Slow::new("mid", true, 10)),
        Arc::new(Slow::new("fast", true, 100)),
    ]));
    let calls = vec![
        call("slow", "{\"text\":\"a\"}"),
        call("mid", "{\"text\":\"b\"}"),
        call("fast", "{\"text\":\"c\"}"),
    ];
    let cancel = Arc::new(AtomicBool::new(false));

    let started = Instant::now();
    let runs = executor.execute(&calls, &context(), &cancel).await;
    let elapsed = started.elapsed();

    assert_eq!(runs.len(), 3);
    let contents: Vec<&str> = runs
        .iter()
        .map(|run| run.as_ref().expect("ran").outcome.content.as_str())
        .collect();
    assert_eq!(contents, vec!["a", "b", "c"]);
    // The three sleeps overlap: the batch costs the longest delay, not the sum.
    assert!(
        elapsed < Duration::from_millis(300),
        "parallel batch took {elapsed:?}"
    );
    let durations: Vec<u64> = runs
        .iter()
        .map(|run| run.as_ref().expect("ran").duration_ms)
        .collect();
    assert!(durations[0] >= 150, "slow duration {durations:?}");
    assert!(durations[1] >= 5, "mid duration {durations:?}");
    assert!(durations[2] >= 70, "fast duration {durations:?}");
}

#[tokio::test]
async fn exclusive_tool_forms_a_barrier() {
    let executor = NativeExecutor::new(registry(vec![
        Arc::new(Slow::new("pair", true, 150)),
        Arc::new(Slow::new("solo", false, 150)),
    ]));
    let calls = vec![call("pair", "{}"), call("solo", "{}"), call("pair", "{}")];
    let cancel = Arc::new(AtomicBool::new(false));

    let started = Instant::now();
    let runs = executor.execute(&calls, &context(), &cancel).await;
    let elapsed = started.elapsed();

    assert!(runs.iter().all(Option::is_some));
    // Batches run one after another: pair, then solo, then pair.
    assert!(
        elapsed >= Duration::from_millis(400),
        "barrier did not serialize: {elapsed:?}"
    );

    // Control: the same two calls without the exclusive tool do overlap.
    let control = NativeExecutor::new(registry(vec![Arc::new(Slow::new("pair", true, 150))]));
    let started = Instant::now();
    let runs = control
        .execute(
            &[call("pair", "{}"), call("pair", "{}")],
            &context(),
            &cancel,
        )
        .await;
    let elapsed = started.elapsed();
    assert!(runs.iter().all(Option::is_some));
    assert!(
        elapsed < Duration::from_millis(280),
        "parallel control took {elapsed:?}"
    );
}

#[tokio::test]
async fn cancellation_between_batches_leaves_later_slots_empty() {
    let cancel = Arc::new(AtomicBool::new(false));
    let runs = Arc::new(AtomicUsize::new(0));
    let executor = NativeExecutor::new(registry(vec![
        Arc::new(Canceller {
            cancel: Arc::clone(&cancel),
        }),
        Arc::new(Recorder {
            runs: Arc::clone(&runs),
        }),
    ]));
    let calls = vec![call("canceller", "{}"), call("recorder", "{}")];

    let out = executor.execute(&calls, &context(), &cancel).await;

    assert!(out[0].is_some(), "the call that cancelled still ran");
    assert!(out[1].is_none(), "the next batch was skipped");
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn already_cancelled_run_starts_nothing() {
    let cancel = Arc::new(AtomicBool::new(true));
    let runs = Arc::new(AtomicUsize::new(0));
    let executor = NativeExecutor::new(registry(vec![Arc::new(Recorder {
        runs: Arc::clone(&runs),
    })]));

    let out = executor
        .execute(&[call("recorder", "{}")], &context(), &cancel)
        .await;

    assert!(out.iter().all(Option::is_none));
    assert_eq!(runs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn unknown_tool_reports_an_error_without_panicking() {
    let executor = NativeExecutor::new(Registry::new());
    let cancel = Arc::new(AtomicBool::new(false));

    let out = executor
        .execute(&[call("ghost", "{}")], &context(), &cancel)
        .await;

    let run = out[0].as_ref().expect("the call still gets a slot");
    assert!(run.outcome.is_error);
    assert_eq!(run.error_code.as_deref(), Some("unknown_tool"));
    assert!(
        run.outcome.content.contains("ghost"),
        "content: {}",
        run.outcome.content
    );
}

#[tokio::test]
async fn invalid_json_arguments_are_a_tool_error() {
    let executor = NativeExecutor::new(registry(vec![Arc::new(Slow::new("echo", true, 0))]));
    let cancel = Arc::new(AtomicBool::new(false));

    let out = executor
        .execute(&[call("echo", "{not json")], &context(), &cancel)
        .await;

    let run = out[0].as_ref().expect("the call still gets a slot");
    assert!(run.outcome.is_error);
    assert_eq!(run.error_code.as_deref(), Some("invalid_arguments"));
    assert!(run.outcome.content.contains("not valid JSON"));
}

#[tokio::test]
async fn hooks_see_each_call_start_and_finish_in_order() {
    let hooks = Arc::new(RecordingHooks::default());
    let executor = NativeExecutor::new(registry(vec![
        Arc::new(Slow::new("a", true, 20)),
        Arc::new(Slow::new("b", true, 20)),
    ]))
    .with_hooks(hooks.clone());
    let calls = vec![call("a", "{}"), call("b", "{}")];
    let cancel = Arc::new(AtomicBool::new(false));

    let _ = executor.execute(&calls, &context(), &cancel).await;

    assert_eq!(
        *hooks.events.lock().expect("hooks lock"),
        vec!["started:a", "started:b", "finished:a", "finished:b"]
    );
}

/// A provider that returns scripted replies, one per model call.
struct Scripted {
    replies: Mutex<Vec<ModelReply>>,
}

impl Scripted {
    fn new(replies: Vec<ModelReply>) -> Self {
        Self {
            replies: Mutex::new(replies),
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
        _tx: tokio::sync::mpsc::Sender<LlmEvent>,
    ) -> Result<ModelReply, LlmError> {
        let mut replies = self
            .replies
            .lock()
            .map_err(|_| LlmError::Protocol("scripted provider poisoned".into()))?;
        if replies.is_empty() {
            return Err(LlmError::Protocol("no scripted reply left".into()));
        }
        Ok(replies.remove(0))
    }
}

fn reply(text: &str, calls: Vec<ToolCall>, finish: FinishReason) -> ModelReply {
    ModelReply {
        text: text.to_string(),
        reasoning: String::new(),
        tool_calls: calls,
        finish_reason: finish,
        usage: None,
    }
}

/// An executor that answers every call itself and counts how many it saw.
struct FixedExecutor {
    calls: Arc<AtomicUsize>,
}

#[async_trait]
impl ToolExecutor for FixedExecutor {
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        _ctx: &ToolContext,
        _cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>> {
        self.calls.fetch_add(calls.len(), Ordering::SeqCst);
        calls
            .iter()
            .map(|(_, call)| {
                Some(ToolRun {
                    outcome: ToolOutcome::ok(format!("custom:{}", call.name)),
                    error_code: None,
                    duration_ms: 0,
                })
            })
            .collect()
    }
}

#[tokio::test]
async fn agent_loop_delegates_to_the_injected_executor() {
    let dir = tempfile::tempdir().expect("tempdir");
    let header = SessionHeader::new(
        SessionId::new(),
        1_700_000_000_000,
        dir.path().display().to_string(),
        "standard",
        Origin::User,
    );
    let mut writer = SessionWriter::create(dir.path(), header).expect("create session");
    let provider = Arc::new(Scripted::new(vec![
        reply(
            "",
            vec![ToolCall {
                id: "remote-1".to_string(),
                name: "echo".to_string(),
                arguments: "{}".to_string(),
            }],
            FinishReason::ToolCalls,
        ),
        reply("done", vec![], FinishReason::Stop),
    ]));
    let calls = Arc::new(AtomicUsize::new(0));
    let agent = AgentLoop::new(provider, "scripted-1", Registry::new()).with_executor(Arc::new(
        FixedExecutor {
            calls: Arc::clone(&calls),
        },
    ));

    let result = agent.run(&mut writer, "ping").await.expect("run");

    assert_eq!(result.final_text, "done");
    assert_eq!(result.tool_calls, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
