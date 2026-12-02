//! One replay case: prompt in, assertions out.
//!
//! run_case drives the real drust_agent::AgentLoop over a ReplayProvider, writes
//! the session into a throwaway directory under the system temp dir, and turns
//! the run result into a CaseOutcome. The session directory is removed again on
//! the way out, so a case leaves no trace on disk.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use drust_agent::{AgentLoop, RunResult};
use drust_core::{now_ms, SessionId};
use drust_llm::LlmProvider;
use drust_session::{Origin, RunStatus, SessionHeader, SessionWriter};
use drust_tools::Registry;

use crate::replay::REPLAY_MODEL;
use crate::temp::TempDir;

/// What a replayed run must produce.
///
/// Every field is optional so a fixture only states what it actually cares
/// about. The two text lists apply to the final assistant text of the run.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Expectation {
    /// Substrings that must appear in the final assistant text.
    #[serde(default)]
    pub must_contain: Vec<String>,
    /// Substrings that must not appear in the final assistant text.
    #[serde(default)]
    pub must_not_contain: Vec<String>,
    /// Upper bound on model calls made during the run.
    #[serde(default)]
    pub max_steps: Option<u32>,
    /// Upper bound on tool calls executed during the run.
    #[serde(default)]
    pub max_tool_calls: Option<u32>,
    /// Expected terminal status, compared case-insensitively against the
    /// snake_case wire name ("completed", "failed", "cancelled").
    #[serde(default)]
    pub final_status: Option<String>,
}

/// One replay case, usually loaded from a fixture file.
///
/// JSON shape:
///
/// {"name":"hello","prompt":"say hi","expect":{"must_contain":["hi"],"final_status":"completed"}}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Case {
    /// Stable case name used in reports.
    pub name: String,
    /// User prompt sent to the agent loop.
    pub prompt: String,
    /// Assertions checked against the run.
    #[serde(default)]
    pub expect: Expectation,
}

/// How one case turned out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaseOutcome {
    /// Name copied from the case.
    pub name: String,
    /// True when failures is empty.
    pub passed: bool,
    /// Human-readable assertion failures, in evaluation order.
    pub failures: Vec<String>,
    /// Model calls made.
    pub steps: u32,
    /// Tool calls executed.
    pub tool_calls: u32,
    /// Prompt tokens reported by the replayed recordings.
    pub input_tokens: u64,
    /// Completion tokens reported by the replayed recordings.
    pub output_tokens: u64,
}

/// Aggregate result for a list of cases, serializable as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SuiteReport {
    /// Number of cases evaluated.
    pub total: usize,
    /// Cases without failures.
    pub passed: usize,
    /// Cases with at least one failure.
    pub failed: usize,
    /// Per-case outcomes, in input order.
    pub cases: Vec<CaseOutcome>,
}

impl SuiteReport {
    /// Serialize the report as compact JSON.
    pub fn to_json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    /// Serialize the report as pretty-printed JSON.
    pub fn to_json_pretty(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self)
    }
}

/// Replay one case and check its expectations.
///
/// The run always produces an outcome: infrastructure problems (temporary
/// directory, session log, or an AgentLoop error such as an empty prompt) are
/// recorded as a failure instead of aborting the suite. The session log lives
/// under std::env::temp_dir() for the duration of the call and is deleted
/// before this function returns.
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

    match AgentLoop::new(provider, REPLAY_MODEL, tools)
        .run(&mut writer, &case.prompt)
        .await
    {
        Ok(run) => outcome_for(case, &run),
        Err(error) => failed_outcome(case, format!("agent run failed: {error}")),
    }
}

/// Replay every case in order and sum up the results.
///
/// The factory is called once per case so each case starts from a fresh
/// provider, which keeps a multi-case suite on the first recording of each
/// fixture. Use a closure that rebuilds the provider from the fixture path; it
/// must not return a provider that is shared and already consumed.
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
