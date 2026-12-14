//! `ToolExecutor` 的 PTC 实现：把一次 `run_code` 调用变成「程序 + 工具桥」。
//!
//! 负责：解析 `{ "code": "…" }`、按白名单构造桥、把 runner 的输出/失败映射成
//! `ToolRun`、执行超时与取消。不负责：审批（上层决定后才会把调用递进来）、
//! 沙箱（工具经 `ToolContext` 拿到的实现自己执行）、多段程序并发（PTC 单段串行）。
//!
//! 稳定错误码（写进 `tool.result` 的 `error_code`）：`unsupported_tool`、
//! `invalid_arguments`、`program_error`、`timeout`、`cancelled`、
//! `node_unavailable`、`io`、`protocol`、`tool_error`、`tool_not_allowed`。

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use drust_agent::{ToolExecutor, ToolRun};
use drust_core::CallId;
use drust_llm::ToolCall;
use drust_tools::{Registry, Tool, ToolContext, ToolOutcome, ToolSpecView};
use serde_json::{json, Value};

use crate::bridge::{RegistryBridge, ToolBridge};
use crate::error::PtcError;

/// 模型唯一能看到的工具名。
pub const RUN_CODE: &str = "run_code";

/// 给模型看的 `run_code` 描述；装配层把它与 [`PtcExecutor::tool_spec`] 一起交给模型。
pub const RUN_CODE_DESCRIPTION: &str =
    "运行一段 JavaScript 程序（async 函数体）。程序里用 `await tools.call(name, args)` 调用本次运行放行的工具，工具结果以字符串返回；`return` 的值作为程序输出，若没有 `return` 则收集 `console.log` 的行。";

/// `run_code` 的审批口径，供上层写进策略说明或落日志时引用。
pub const APPROVAL_POLICY: &str =
    "run_code 在 Ask 策略下也仍需审批；放行与否由上层 approval 决定，拒绝时上层写 error_code = approval_rejected（本 crate 不代批）";

/// 取消轮询的间隔：`ToolExecutor` 只拿到共享原子标志，没有通知通道。
const CANCEL_POLL: Duration = Duration::from_millis(25);

/// 一段程序跑完后的产出。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CodeResult {
    /// 程序给出的输出正文（`return` 的值，或没有 `return` 时收集的 console 行）。
    pub output: String,
    /// 程序自己抛出的错误；`None` 表示正常结束。
    pub error: Option<String>,
    /// 程序运行期间发起的工具调用次数（含被白名单拒掉的尝试）。
    pub tool_calls: usize,
}

/// 执行一段程序的运行时；可替换，默认实现是 [`NodeRunner`](crate::NodeRunner)。
#[async_trait]
pub trait CodeRunner: Send + Sync {
    /// 执行 `code`；程序里每次工具调用都通过 `bridge` 回到宿主。
    ///
    /// # Errors
    ///
    /// runtime 不可用、IO/协议失败、超时或取消时返回 [`PtcError`]；程序自己抛错
    /// 不算 runner 失败，应放在 [`CodeResult::error`] 里。
    async fn run(&self, code: &str, bridge: Arc<dyn ToolBridge>) -> crate::Result<CodeResult>;
}

/// PTC 执行器：模型只调 `run_code`，程序里的工具调用经桥回到宿主。
///
/// 装配层要做三件事：把 [`PtcExecutor::tool_spec`] 作为唯一的工具规格给模型；
/// 审批阶段用 [`PtcExecutor::requires_approval`] 强制 `run_code` 走人工审批；执行
/// 阶段把它当 [`ToolExecutor`] 用（循环的其余部分不需要知道 PTC 的存在）。
pub struct PtcExecutor {
    runner: Arc<dyn CodeRunner>,
    tools: Registry,
    timeout: Duration,
    allowed: BTreeSet<String>,
}

impl PtcExecutor {
    /// 以 `runner` 执行程序、`tools` 为程序可调用的工具表、`timeout` 为单段程序时限。
    ///
    /// 放行集初始为空：程序能调用的工具必须再经 [`PtcExecutor::with_allowed`] 或
    /// [`PtcExecutor::allow_tool`] 显式放行（fail-closed）。
    pub fn new(runner: Arc<dyn CodeRunner>, tools: Registry, timeout: Duration) -> Self {
        Self {
            runner,
            tools,
            timeout,
            allowed: BTreeSet::new(),
        }
    }

    /// 用一组工具名替换放行集。
    pub fn with_allowed<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.allowed = names.into_iter().map(Into::into).collect();
        self
    }

    /// 追加一个放行的工具名；名字不在注册表里也不会报错（调用时才失败）。
    pub fn allow_tool(mut self, name: impl Into<String>) -> Self {
        self.allowed.insert(name.into());
        self
    }

    /// 放行注册表当前的所有工具（装配期快照，之后注册的不在内）。
    pub fn allow_all_registered(mut self) -> Self {
        self.allowed = self.tools.names().into_iter().map(str::to_string).collect();
        self
    }

    /// 当前放行的工具名，按字典序。
    pub fn allowed_tools(&self) -> Vec<&str> {
        self.allowed.iter().map(String::as_str).collect()
    }

    /// 单段程序的时限。
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    /// 该执行器对应的工具规格；模型只应看到这一个工具。
    pub fn tool_spec(&self) -> ToolSpecView {
        run_code_spec()
    }

    /// 名为 `name` 的调用是否需要人工审批：`run_code` 永远为 `true`。
    ///
    /// `ToolExecutor` trait 不携带审批信息，所以上层必须自己问这个方法；执行器
    /// 只执行已经过审批的调用，不替上层批准或拒绝。
    pub fn requires_approval(&self, name: &str) -> bool {
        name == RUN_CODE
    }

    /// 审批口径说明；始终为 [`APPROVAL_POLICY`]。
    pub fn approval_policy(&self) -> Option<&'static str> {
        Some(APPROVAL_POLICY)
    }

    /// 只含 `run_code` 的工具表：交给 turn 循环当「模型可见的工具清单」。
    ///
    /// 真正执行仍由本执行器完成；表里这个条目只负责规格与审批声明，被直接调用
    /// 会返回参数错误（说明装配层忘了 `with_executor`）。
    pub fn registry(&self) -> Registry {
        let mut registry = Registry::new();
        let _ = registry.register(Arc::new(RunCodeTool::new()));
        registry
    }

    /// 执行一段 `run_code`：解析源码、建桥、跑 runner，再把结果映射成 `ToolRun`。
    async fn run_code(
        &self,
        call: &ToolCall,
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> ToolRun {
        let started = Instant::now();
        let code = match parse_code(&call.arguments) {
            Ok(code) => code,
            Err(message) => {
                return ToolRun {
                    outcome: ToolOutcome::error(message),
                    error_code: Some("invalid_arguments".to_string()),
                    duration_ms: elapsed_ms(started),
                };
            }
        };
        let bridge: Arc<dyn ToolBridge> = Arc::new(RegistryBridge::new(
            self.tools.clone(),
            self.allowed.clone(),
            ctx.clone(),
            Arc::clone(cancel),
        ));
        let program = self.runner.run(&code, bridge);
        tokio::pin!(program);
        // 取消优先：程序还在跑时也要能收手，不能等它自然结束或超时。
        let result = tokio::select! {
            () = wait_cancelled(cancel) => Err(PtcError::Cancelled),
            result = tokio::time::timeout(self.timeout, &mut program) => match result {
                Ok(result) => result,
                Err(_) => Err(PtcError::Timeout(self.timeout.as_millis() as u64)),
            },
        };
        let duration_ms = elapsed_ms(started);
        match result {
            Ok(result) => match result.error {
                Some(error) => {
                    let mut content = format!("program failed: {error}");
                    if !result.output.is_empty() {
                        content.push_str("\n--- output ---\n");
                        content.push_str(&result.output);
                    }
                    ToolRun {
                        outcome: ToolOutcome::error(content),
                        error_code: Some("program_error".to_string()),
                        duration_ms,
                    }
                }
                None => ToolRun {
                    outcome: ToolOutcome::ok(result.output),
                    error_code: None,
                    duration_ms,
                },
            },
            Err(err) => ToolRun {
                outcome: ToolOutcome::error(err.to_string()),
                error_code: Some(error_code(&err).to_string()),
                duration_ms,
            },
        }
    }
}

/// 模型可见的 `run_code` 工具条目：只提供规格与审批口径。
///
/// 真正执行由 [`PtcExecutor`]（一个 `ToolExecutor`）完成；这个条目让 turn 循环
/// 能把 `run_code` 展示给模型并强制它逐次审批。若被直接调用（装配层没让 PTC
/// 执行器接管执行），它会返回参数错误而不是静默执行。
#[derive(Debug, Clone)]
pub struct RunCodeTool {
    spec: ToolSpecView,
}

impl RunCodeTool {
    /// 构造 `run_code` 工具条目。
    pub fn new() -> Self {
        Self {
            spec: run_code_spec(),
        }
    }
}

impl Default for RunCodeTool {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Tool for RunCodeTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn description(&self) -> &str {
        &self.spec.description
    }

    fn schema(&self) -> Value {
        self.spec.schema.clone()
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, _args: Value, _ctx: &ToolContext) -> drust_tools::Result<ToolOutcome> {
        Err(drust_tools::ToolError::InvalidArgs(
            "run_code is executed by the PTC executor, not as a tool".to_string(),
        ))
    }
}

// run_code 的规格是固定契约；执行器与工具行都从这里取，避免两处漂移。
fn run_code_spec() -> ToolSpecView {
    ToolSpecView {
        name: RUN_CODE.to_string(),
        description: RUN_CODE_DESCRIPTION.to_string(),
        schema: json!({
            "type": "object",
            "properties": {
                "code": {
                    "type": "string",
                    "description": "要执行的 JavaScript 程序（async 函数体）。"
                }
            },
            "required": ["code"],
            "additionalProperties": false
        }),
    }
}

#[async_trait]
impl ToolExecutor for PtcExecutor {
    async fn execute(
        &self,
        calls: &[(CallId, ToolCall)],
        ctx: &ToolContext,
        cancel: &Arc<AtomicBool>,
    ) -> Vec<Option<ToolRun>> {
        let mut outcomes: Vec<Option<ToolRun>> = vec![None; calls.len()];
        for (index, (_call_id, call)) in calls.iter().enumerate() {
            // 与 NativeExecutor 一致：取消后剩下的调用连槽位都不给（没有结果）。
            if cancel.load(Ordering::SeqCst) {
                return outcomes;
            }
            outcomes[index] = Some(if call.name == RUN_CODE {
                self.run_code(call, ctx, cancel).await
            } else {
                ToolRun {
                    outcome: ToolOutcome::error(format!(
                        "PTC executor only accepts {RUN_CODE} calls; got {:?}",
                        call.name
                    )),
                    error_code: Some("unsupported_tool".to_string()),
                    duration_ms: 0,
                }
            });
        }
        outcomes
    }
}

/// 从调用参数里取程序源码；只接受 `{ "code": "…" }`。
fn parse_code(arguments: &str) -> std::result::Result<String, String> {
    let value: Value = serde_json::from_str(arguments)
        .map_err(|err| format!("run_code arguments are not valid JSON: {err}"))?;
    let Some(code) = value.get("code").and_then(Value::as_str) else {
        return Err("run_code requires a string \"code\" argument".to_string());
    };
    if code.trim().is_empty() {
        return Err("run_code \"code\" argument is empty".to_string());
    }
    Ok(code.to_string())
}

/// 把 PTC 失败映射成稳定的机器可读错误码。
fn error_code(err: &PtcError) -> &'static str {
    match err {
        PtcError::NodeUnavailable => "node_unavailable",
        PtcError::Io(_) => "io",
        PtcError::Timeout(_) => "timeout",
        PtcError::Cancelled => "cancelled",
        PtcError::Protocol(_) => "protocol",
        PtcError::ToolNotAllowed(_) => "tool_not_allowed",
        PtcError::Tool(_) => "tool_error",
        PtcError::InvalidArguments(_) => "invalid_arguments",
    }
}

/// 等共享取消标志被置位；`ToolExecutor` 没有通知通道，只能短间隔轮询。
async fn wait_cancelled(cancel: &Arc<AtomicBool>) {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// 挂钟毫秒数；只用于 `ToolRun` 的观测字段。
fn elapsed_ms(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use drust_agent::{ToolExecutor, ToolRun};
    use drust_tools::ToolContext;
    use serde_json::{json, Value};

    use super::{CodeResult, CodeRunner, PtcExecutor, RUN_CODE};
    use crate::bridge::ToolBridge;
    use crate::error::PtcError;
    use crate::fixtures::{echo_registry, tool_call};

    /// 预置的 runner 失败种类，用来验证错误码映射。
    enum FakeFailure {
        Io,
        Timeout,
        NodeMissing,
    }

    impl FakeFailure {
        fn to_error(&self) -> PtcError {
            match self {
                FakeFailure::Io => PtcError::Io("disk on fire".to_string()),
                FakeFailure::Timeout => PtcError::Timeout(7),
                FakeFailure::NodeMissing => PtcError::NodeUnavailable,
            }
        }
    }

    /// runner 的预置行为。
    enum FakeBehavior {
        Output(CodeResult),
        CallTool { name: String, arguments: Value },
        Failure(FakeFailure),
        Sleep(Duration),
    }

    /// 注入用的 CodeRunner：记录收到的源码，按预置行为作答。
    struct FakeRunner {
        behavior: FakeBehavior,
        seen: Mutex<Vec<String>>,
    }

    impl FakeRunner {
        fn new(behavior: FakeBehavior) -> Self {
            Self {
                behavior,
                seen: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().expect("lock fake runner").clone()
        }
    }

    #[async_trait]
    impl CodeRunner for FakeRunner {
        async fn run(&self, code: &str, bridge: Arc<dyn ToolBridge>) -> crate::Result<CodeResult> {
            self.seen
                .lock()
                .expect("lock fake runner")
                .push(code.to_string());
            match &self.behavior {
                FakeBehavior::Output(result) => Ok(result.clone()),
                FakeBehavior::CallTool { name, arguments } => {
                    // 模拟程序里的一次工具调用：结果必须来自宿主 Registry。
                    let reply = bridge.call_tool(name, arguments.clone()).await?;
                    Ok(CodeResult {
                        output: format!("program says {}", reply.content),
                        error: None,
                        tool_calls: 1,
                    })
                }
                FakeBehavior::Failure(failure) => Err(failure.to_error()),
                FakeBehavior::Sleep(duration) => {
                    tokio::time::sleep(*duration).await;
                    Ok(CodeResult {
                        output: "slept".to_string(),
                        error: None,
                        tool_calls: 0,
                    })
                }
            }
        }
    }

    fn context() -> ToolContext {
        ToolContext::new(std::env::temp_dir())
    }

    async fn run_one(executor: &PtcExecutor, name: &str, arguments: Value) -> ToolRun {
        let calls = vec![tool_call(name, arguments)];
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let runs = executor.execute(&calls, &context(), &cancel).await;
        runs.into_iter()
            .next()
            .flatten()
            .expect("executor should produce one result")
    }

    fn executor_with(behavior: FakeBehavior) -> (PtcExecutor, Arc<FakeRunner>) {
        let runner = Arc::new(FakeRunner::new(behavior));
        let executor = PtcExecutor::new(runner.clone(), echo_registry(), Duration::from_secs(5));
        (executor, runner)
    }

    #[tokio::test]
    async fn only_run_code_is_accepted() {
        let (executor, runner) = executor_with(FakeBehavior::Output(CodeResult {
            output: "hi".to_string(),
            error: None,
            tool_calls: 0,
        }));
        let run = run_one(&executor, "echo", json!({ "text": "hi" })).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("unsupported_tool"));
        // 被拒的调用不能落到 runner。
        assert!(runner.seen().is_empty());
    }

    #[tokio::test]
    async fn runner_output_is_written_back() {
        let (executor, runner) = executor_with(FakeBehavior::Output(CodeResult {
            output: "hello from program".to_string(),
            error: None,
            tool_calls: 2,
        }));
        let run = run_one(
            &executor,
            RUN_CODE,
            json!({ "code": r#"return "hello from program";"# }),
        )
        .await;
        assert!(!run.outcome.is_error);
        assert_eq!(run.outcome.content, "hello from program");
        assert_eq!(run.error_code, None);
        assert_eq!(runner.seen().len(), 1);
    }

    #[tokio::test]
    async fn runner_error_maps_to_tool_error_outcome() {
        let (executor, _) = executor_with(FakeBehavior::Failure(FakeFailure::Io));
        let run = run_one(&executor, RUN_CODE, json!({ "code": r#"return 1;"# })).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("io"));
        assert!(run.outcome.content.contains("disk on fire"));
    }

    #[tokio::test]
    async fn missing_runner_maps_to_node_unavailable() {
        let (executor, _) = executor_with(FakeBehavior::Failure(FakeFailure::NodeMissing));
        let run = run_one(&executor, RUN_CODE, json!({ "code": r#"return 1;"# })).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("node_unavailable"));
    }

    #[tokio::test]
    async fn program_error_maps_to_program_error() {
        let (executor, _) = executor_with(FakeBehavior::Output(CodeResult {
            output: "partial output".to_string(),
            error: Some("boom".to_string()),
            tool_calls: 1,
        }));
        let run = run_one(
            &executor,
            RUN_CODE,
            json!({ "code": r#"throw new Error("boom");"# }),
        )
        .await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("program_error"));
        assert!(run.outcome.content.contains("program failed: boom"));
        assert!(run.outcome.content.contains("partial output"));
    }

    #[tokio::test]
    async fn tool_call_round_trips_through_registry() {
        let (executor, runner) = executor_with(FakeBehavior::CallTool {
            name: "echo".to_string(),
            arguments: json!({ "text": "hi" }),
        });
        let executor = executor.allow_tool("echo");
        let run = run_one(
            &executor,
            RUN_CODE,
            json!({ "code": r#"const echoed = await tools.call("echo", { text: "hi" }); return "program says " + echoed;"# }),
        )
        .await;
        assert!(!run.outcome.is_error, "{}", run.outcome.content);
        assert_eq!(run.outcome.content, "program says hi");
        assert_eq!(runner.seen().len(), 1);
    }

    #[tokio::test]
    async fn empty_allowlist_is_fail_closed() {
        let (executor, _) = executor_with(FakeBehavior::CallTool {
            name: "echo".to_string(),
            arguments: json!({ "text": "hi" }),
        });
        let run = run_one(
            &executor,
            RUN_CODE,
            json!({ "code": r#"return await tools.call("echo", { text: "hi" });"# }),
        )
        .await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("tool_not_allowed"));
    }

    #[tokio::test]
    async fn invalid_arguments_are_rejected_before_running() {
        let (executor, runner) = executor_with(FakeBehavior::Output(CodeResult {
            output: String::new(),
            error: None,
            tool_calls: 0,
        }));
        let run = run_one(&executor, RUN_CODE, json!({ "code": "   " })).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("invalid_arguments"));
        assert!(runner.seen().is_empty());
    }

    #[tokio::test]
    async fn runner_timeout_maps_to_timeout_code() {
        let (executor, _) = executor_with(FakeBehavior::Failure(FakeFailure::Timeout));
        let run = run_one(&executor, RUN_CODE, json!({ "code": r#"return 1;"# })).await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("timeout"));
    }

    #[tokio::test]
    async fn timeout_cancels_the_program() {
        let executor = PtcExecutor::new(
            Arc::new(FakeRunner::new(FakeBehavior::Sleep(Duration::from_secs(
                30,
            )))),
            echo_registry(),
            Duration::from_millis(20),
        );
        let run = run_one(
            &executor,
            RUN_CODE,
            json!({ "code": r#"await new Promise(() => {});"# }),
        )
        .await;
        assert!(run.outcome.is_error);
        assert_eq!(run.error_code.as_deref(), Some("timeout"));
    }

    #[tokio::test]
    async fn cancel_before_first_call_yields_no_slots() {
        let (executor, runner) = executor_with(FakeBehavior::Output(CodeResult {
            output: "never".to_string(),
            error: None,
            tool_calls: 0,
        }));
        let calls = vec![tool_call(RUN_CODE, json!({ "code": r#"return 1;"# }))];
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let runs = executor.execute(&calls, &context(), &cancel).await;
        assert!(runs.iter().all(Option::is_none));
        assert!(runner.seen().is_empty());
    }

    #[test]
    fn approval_and_spec_are_declared() {
        let (executor, _) = executor_with(FakeBehavior::Output(CodeResult {
            output: String::new(),
            error: None,
            tool_calls: 0,
        }));
        assert!(executor.requires_approval(RUN_CODE));
        assert!(!executor.requires_approval("echo"));
        assert!(executor
            .approval_policy()
            .expect("policy must be declared")
            .contains("approval"));
        assert_eq!(executor.tool_spec().name, RUN_CODE);
        assert!(executor.allowed_tools().is_empty());
    }

    #[test]
    fn the_registry_offers_run_code_with_approval() {
        let (executor, _) = executor_with(FakeBehavior::Output(CodeResult {
            output: String::new(),
            error: None,
            tool_calls: 0,
        }));
        let registry = executor.registry();
        assert_eq!(registry.names(), vec![RUN_CODE.to_string()]);
        let spec = registry.specs();
        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0].name, RUN_CODE);
        assert!(registry.requires_approval(RUN_CODE, &serde_json::json!({ "code": "return 1" })));
    }
}
