//! 一个回放用例：输入 prompt，输出断言。
//!
//! `run_case` 在 `ReplayProvider` 之上驱动真实的 `drust_agent::AgentLoop`，把会话写进
//! 系统临时目录下的一次性目录，并把运行结果转成 `CaseOutcome`。退出时目录会被删除，
//! 用例不在磁盘上留下痕迹。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use drust_agent::{AgentFactory, AgentLoopFactory, AgentSpec, RunResult};
use drust_core::{now_ms, SessionId};
use drust_llm::LlmProvider;
use drust_session::{Origin, RunStatus, SessionHeader, SessionWriter};
use drust_tools::Registry;

use crate::replay::REPLAY_MODEL;
use crate::temp::TempDir;

/// 一次回放运行必须产出什么。
///
/// 所有字段都可选，夹具只声明它真正关心的部分。两个文本列表作用于运行结束时的
/// 最终助手文本。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expectation {
    /// 最终助手文本中必须出现的子串。
    #[serde(default)]
    pub must_contain: Vec<String>,
    /// 最终助手文本中不得出现的子串。
    #[serde(default)]
    pub must_not_contain: Vec<String>,
    /// 本次运行模型调用次数上限。
    #[serde(default)]
    pub max_steps: Option<u32>,
    /// 本次运行工具调用次数上限。
    #[serde(default)]
    pub max_tool_calls: Option<u32>,
    /// 期望的终态，按 snake_case 线上名字（"completed"、"failed"、"cancelled"）
    /// 做大小写不敏感比较。
    #[serde(default)]
    pub final_status: Option<String>,
}

/// 一个回放用例，通常从夹具文件加载。
///
/// JSON 形状：
///
/// {"name":"hello","prompt":"say hi","expect":{"must_contain":["hi"],"final_status":"completed"}}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    /// 报告里使用的稳定用例名。
    pub name: String,
    /// 发给 agent loop 的用户 prompt。
    pub prompt: String,
    /// 对本次运行检查的断言。
    #[serde(default)]
    pub expect: Expectation,
}

/// 单个用例的结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseOutcome {
    /// 从用例复制过来的名字。
    pub name: String,
    /// 当 `failures` 为空时为 true。
    pub passed: bool,
    /// 人能读懂的断言失败，按检查顺序排列。
    pub failures: Vec<String>,
    /// 实际发生的模型调用次数。
    pub steps: u32,
    /// 实际执行的工具调用次数。
    pub tool_calls: u32,
    /// 回放录制中报告的 prompt token 数。
    pub input_tokens: u64,
    /// 回放录制中报告的补全 token 数。
    pub output_tokens: u64,
}

/// 一组用例的汇总结果，可序列化为 JSON。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuiteReport {
    /// 评估过的用例数。
    pub total: usize,
    /// 没有失败的用例数。
    pub passed: usize,
    /// 至少有一处失败的用例数。
    pub failed: usize,
    /// 每个用例的结果，按输入顺序。
    pub cases: Vec<CaseOutcome>,
}

impl SuiteReport {
    /// 序列化为紧凑 JSON。
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// 序列化为 pretty-print JSON。
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// 回放一个用例并检查它的期望。
///
/// 无论发生什么都会产出一个结果：基础设施问题（临时目录、会话日志，或 `AgentLoop`
/// 报错如空 prompt）都记为该用例失败，而不是中断整个套件。会话日志在系统临时目录下
/// 只存活于本次调用期间，返回前即被删除。
pub async fn run_case(case: &Case, provider: Arc<dyn LlmProvider>, tools: Registry) -> CaseOutcome {
    let temp = match TempDir::create("case") {
        Ok(temp) => temp,
        Err(error) => {
            return failed_outcome(
                case,
                format!("could not create the replay workspace: {error}"),
            )
        }
    };
    let sessions_dir = temp.path().join("sessions");
    let cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
    let header = SessionHeader::new(
        SessionId::new(),
        now_ms(),
        cwd.to_string_lossy().into_owned(),
        "eval",
        Origin::Headless,
    );
    let mut writer = match SessionWriter::create(&sessions_dir, header) {
        Ok(writer) => writer,
        Err(error) => {
            return failed_outcome(case, format!("could not open the replay session: {error}"))
        }
    };

    let agent = AgentLoopFactory.build(AgentSpec::new(provider, REPLAY_MODEL, tools));
    match agent.run(&mut writer, &case.prompt).await {
        Ok(run) => outcome_for(case, &run),
        Err(error) => failed_outcome(case, format!("agent run failed: {error}")),
    }
}

/// 按顺序回放每个用例并汇总结果。
///
/// 工厂每个用例调用一次，让每个用例都从全新的 provider 开始，多用例套件因此总是从
/// 各自夹具的第一条录制开始。闭包应按夹具路径重新构造 provider，不能返回共享且已被
/// 消费过的 provider。
pub async fn run_suite<F>(cases: &[Case], mut provider: F, tools: Registry) -> SuiteReport
where
    F: FnMut() -> Arc<dyn LlmProvider>,
{
    let mut outcomes = Vec::with_capacity(cases.len());
    for case in cases {
        outcomes.push(run_case(case, provider(), tools.clone()).await);
    }
    let passed = outcomes.iter().filter(|outcome| outcome.passed).count();
    SuiteReport {
        total: outcomes.len(),
        passed,
        failed: outcomes.len() - passed,
        cases: outcomes,
    }
}

// 逐项收集失败而不是短路：一次运行应当报告全部问题。
fn outcome_for(case: &Case, run: &RunResult) -> CaseOutcome {
    let mut failures = Vec::new();
    for needle in &case.expect.must_contain {
        if !run.final_text.contains(needle.as_str()) {
            failures.push(format!("missing text: {needle:?}"));
        }
    }
    for needle in &case.expect.must_not_contain {
        if run.final_text.contains(needle.as_str()) {
            failures.push(format!("forbidden text present: {needle:?}"));
        }
    }
    if let Some(max) = case.expect.max_steps {
        if run.steps > max {
            failures.push(format!("max_steps exceeded: {} > {max}", run.steps));
        }
    }
    if let Some(max) = case.expect.max_tool_calls {
        if run.tool_calls > max {
            failures.push(format!(
                "max_tool_calls exceeded: {} > {max}",
                run.tool_calls
            ));
        }
    }
    let status = status_name(run.status);
    if let Some(expected) = &case.expect.final_status {
        if !status.eq_ignore_ascii_case(expected.as_str()) {
            failures.push(format!(
                "final_status mismatch: expected {expected:?}, got {status:?}"
            ));
        }
    }
    CaseOutcome {
        name: case.name.clone(),
        passed: failures.is_empty(),
        failures,
        steps: run.steps,
        tool_calls: run.tool_calls,
        input_tokens: run.usage.input_tokens,
        output_tokens: run.usage.output_tokens,
    }
}

// 基础设施失败也要产出 CaseOutcome，套件不能因单个用例崩掉。
fn failed_outcome(case: &Case, failure: String) -> CaseOutcome {
    CaseOutcome {
        name: case.name.clone(),
        passed: false,
        failures: vec![failure],
        steps: 0,
        tool_calls: 0,
        input_tokens: 0,
        output_tokens: 0,
    }
}

// 终态名字用 snake_case，与日志/JSON 中的写法保持一致。
fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use serde_json::{json, Value};

    use drust_llm::Usage;
    use drust_tools::{Tool, ToolContext, ToolError, ToolOutcome};

    use crate::replay::{RecordedToolCall, Recording, ReplayProvider};

    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "echo the text argument back"
        }

        fn schema(&self) -> Value {
            json!({
                "type": "object",
                "properties": {"text": {"type": "string"}},
                "required": ["text"]
            })
        }

        async fn call(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutcome, ToolError> {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs("text is required".to_string()))?;
            Ok(ToolOutcome::ok(text))
        }
    }

    fn echo_registry() -> Registry {
        let mut registry = Registry::new();
        registry.register(Arc::new(Echo)).expect("register echo");
        registry
    }

    fn text_recording(text: &str) -> Recording {
        Recording {
            text: text.to_string(),
            ..Recording::default()
        }
    }

    fn tool_call_recording() -> Recording {
        Recording {
            tool_calls: vec![RecordedToolCall {
                id: "remote-1".to_string(),
                name: "echo".to_string(),
                arguments: "{\"text\":\"pong\"}".to_string(),
            }],
            finish_reason: "tool_calls".to_string(),
            ..Recording::default()
        }
    }

    fn replay(recordings: Vec<Recording>) -> Arc<dyn LlmProvider> {
        Arc::new(ReplayProvider::from_recordings(recordings))
    }

    fn case(name: &str, prompt: &str, expect: Expectation) -> Case {
        Case {
            name: name.to_string(),
            prompt: prompt.to_string(),
            expect,
        }
    }

    // 录制一条回复即可通过用例，步骤与 token 计数被正确上报。
    #[tokio::test]
    async fn recorded_reply_passes_the_case() {
        let expect = Expectation {
            must_contain: vec!["hello".to_string()],
            max_steps: Some(1),
            max_tool_calls: Some(0),
            final_status: Some("completed".to_string()),
            ..Expectation::default()
        };
        let mut recording = text_recording("hello world");
        recording.usage = Some(Usage {
            input_tokens: 7,
            output_tokens: 3,
        });
        let outcome = run_case(
            &case("hello", "say hello", expect),
            replay(vec![recording]),
            Registry::new(),
        )
        .await;

        assert!(
            outcome.passed,
            "unexpected failures: {:?}",
            outcome.failures
        );
        assert!(outcome.failures.is_empty());
        assert_eq!(outcome.name, "hello");
        assert_eq!(outcome.steps, 1);
        assert_eq!(outcome.tool_calls, 0);
        assert_eq!(outcome.input_tokens, 7);
        assert_eq!(outcome.output_tokens, 3);
    }

    // 缺少必需文本时失败信息可读。
    #[tokio::test]
    async fn missing_text_fails_with_a_readable_failure() {
        let expect = Expectation {
            must_contain: vec!["secret".to_string()],
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("missing", "say hello", expect),
            replay(vec![text_recording("hello")]),
            Registry::new(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(outcome.failures, vec!["missing text: \"secret\""]);
    }

    // 即使必需文本存在，出现禁止文本也算失败。
    #[tokio::test]
    async fn forbidden_text_fails_even_when_required_text_is_present() {
        let expect = Expectation {
            must_contain: vec!["hello".to_string()],
            must_not_contain: vec!["secret".to_string()],
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("leak", "say hello", expect),
            replay(vec![text_recording("hello secret")]),
            Registry::new(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(outcome.failures, vec!["forbidden text present: \"secret\""]);
    }

    // 超出模型调用上限会作为失败报告。
    #[tokio::test]
    async fn max_steps_violation_is_reported() {
        let expect = Expectation {
            max_steps: Some(1),
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("too_many_steps", "ping", expect),
            replay(vec![tool_call_recording(), text_recording("done")]),
            echo_registry(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(outcome.steps, 2);
        assert_eq!(outcome.failures, vec!["max_steps exceeded: 2 > 1"]);
    }

    // 超出工具调用上限会作为失败报告。
    #[tokio::test]
    async fn max_tool_calls_violation_is_reported() {
        let expect = Expectation {
            must_contain: vec!["done".to_string()],
            max_tool_calls: Some(0),
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("too_many_calls", "ping", expect),
            replay(vec![tool_call_recording(), text_recording("done")]),
            echo_registry(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(outcome.tool_calls, 1);
        assert_eq!(outcome.failures, vec!["max_tool_calls exceeded: 1 > 0"]);
    }

    // 终态与期望不符会报告实际状态。
    #[tokio::test]
    async fn final_status_mismatch_is_reported() {
        let expect = Expectation {
            final_status: Some("failed".to_string()),
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("status", "say hello", expect),
            replay(vec![text_recording("hello")]),
            Registry::new(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(
            outcome.failures,
            vec!["final_status mismatch: expected \"failed\", got \"completed\""]
        );
    }

    // 夹具耗尽时运行以 failed 收尾，而不是挂起或假装完成。
    #[tokio::test]
    async fn exhausted_fixture_ends_the_run_as_failed() {
        let expect = Expectation {
            final_status: Some("completed".to_string()),
            ..Expectation::default()
        };
        let outcome = run_case(
            &case("exhausted", "ping", expect),
            replay(vec![tool_call_recording()]),
            echo_registry(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(
            outcome.failures,
            vec!["final_status mismatch: expected \"completed\", got \"failed\""]
        );
    }

    // 空 prompt 变成失败结果，不 panic。
    #[tokio::test]
    async fn empty_prompt_becomes_a_failure_not_a_panic() {
        let outcome = run_case(
            &case("empty", "", Expectation::default()),
            replay(vec![text_recording("never used")]),
            Registry::new(),
        )
        .await;

        assert!(!outcome.passed);
        assert_eq!(outcome.failures.len(), 1);
        assert!(outcome.failures[0].starts_with("agent run failed:"));
        assert_eq!(outcome.steps, 0);
    }

    // 夹具 JSON 的可选字段缺失时有合理默认值。
    #[test]
    fn case_parses_from_fixture_json() {
        let json = r#"{"name":"hello","prompt":"say hi","expect":{"must_contain":["hi"],"max_steps":2,"final_status":"completed"}}"#;
        let parsed: Case = serde_json::from_str(json).expect("case parses");
        assert_eq!(parsed.name, "hello");
        assert_eq!(parsed.prompt, "say hi");
        assert_eq!(parsed.expect.must_contain, vec!["hi".to_string()]);
        assert_eq!(parsed.expect.max_steps, Some(2));
        assert_eq!(parsed.expect.final_status.as_deref(), Some("completed"));
        assert!(parsed.expect.must_not_contain.is_empty());
        assert_eq!(parsed.expect.max_tool_calls, None);
    }

    // 空套件的 JSON 形状稳定。
    #[tokio::test]
    async fn empty_suite_serializes_to_json() {
        let factory = || -> Arc<dyn LlmProvider> { replay(Vec::new()) };
        let report = run_suite(&[], factory, Registry::new()).await;
        assert_eq!(report.total, 0);
        assert_eq!(report.passed, 0);
        assert_eq!(report.failed, 0);
        assert!(report.cases.is_empty());
        assert_eq!(
            report.to_json().expect("serialize"),
            "{\"total\":0,\"passed\":0,\"failed\":0,\"cases\":[]}"
        );
    }

    // 混合套件分别统计通过与失败，并可 JSON 往返。
    #[tokio::test]
    async fn mixed_suite_counts_passes_and_failures() {
        let cases = vec![
            case(
                "passing",
                "say hi",
                Expectation {
                    must_contain: vec!["hi".to_string()],
                    ..Expectation::default()
                },
            ),
            case(
                "failing",
                "say hi",
                Expectation {
                    must_contain: vec!["bye".to_string()],
                    ..Expectation::default()
                },
            ),
        ];
        let factory = || -> Arc<dyn LlmProvider> { replay(vec![text_recording("hi")]) };
        let report = run_suite(&cases, factory, Registry::new()).await;

        assert_eq!(report.total, 2);
        assert_eq!(report.passed, 1);
        assert_eq!(report.failed, 1);
        assert_eq!(report.cases[0].name, "passing");
        assert!(report.cases[0].passed);
        assert_eq!(report.cases[1].name, "failing");
        assert!(!report.cases[1].passed);

        let parsed: SuiteReport =
            serde_json::from_str(&report.to_json_pretty().expect("serialize")).expect("round trip");
        assert_eq!(parsed, report);
    }
}
