//! 输出观察者：把一轮运行的过程实时写到 stdout。
//!
//! 入口是流式回调而不是最终结果，所以进度必须在发生时就能看到；这些回调原先
//! 在 `drust-headless`，现在归 runtime，因为打印只是 telemetry 行安装的又一个
//! 观察者。这里只负责展示，不写会话日志，也不改变本轮结果。

use std::io::Write;
use std::sync::Arc;

use drust_agent::{ContextPlan, RunHooks};
use drust_core::Message;
use drust_core::{CallId, RunId};
use drust_llm::ModelReply;
use drust_session::RunStatus;
use drust_tools::ToolOutcome;

use crate::config::OutputMode;

/// 把本轮运行过程写到 stdout 的观察者；格式由 [`OutputMode`] 决定。
pub struct OutputHooks {
    mode: OutputMode,
}

impl OutputHooks {
    /// 为某个输出模式构造观察者。
    pub fn new(mode: OutputMode) -> Self {
        Self { mode }
    }
}

impl RunHooks for OutputHooks {
    fn run_started(&self, run: &RunId) {
        if self.mode == OutputMode::Json {
            line(&format!(r#"{{"type":"run_started","run_id":"{run}"}}"#));
        }
    }

    fn text_delta(&self, delta: &str) {
        match self.mode {
            OutputMode::Text => {
                let mut out = std::io::stdout().lock();
                let _ = out.write_all(delta.as_bytes());
                let _ = out.flush();
            }
            OutputMode::Json => {
                line(&format!(
                    r#"{{"type":"text_delta","delta":{}}}"#,
                    serde_json::to_string(delta).unwrap_or_else(|_| "null".to_string())
                ));
            }
            OutputMode::Quiet => {}
        }
    }

    fn reasoning_delta(&self, delta: &str) {
        if self.mode == OutputMode::Json {
            line(&format!(
                r#"{{"type":"reasoning_delta","delta":{}}}"#,
                serde_json::to_string(delta).unwrap_or_else(|_| "null".to_string())
            ));
        }
    }

    fn tool_call_started(&self, call: &CallId, name: &str, _arguments: &str) {
        if self.mode == OutputMode::Json {
            line(&format!(
                r#"{{"type":"tool_started","call_id":"{call}","name":{}}}"#,
                serde_json::to_string(name).unwrap_or_else(|_| "null".to_string())
            ));
        }
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        _duration_ms: u64,
    ) {
        if self.mode == OutputMode::Json {
            line(&format!(
                r#"{{"type":"tool_finished","call_id":"{call}","name":{},"is_error":{}}}"#,
                serde_json::to_string(name).unwrap_or_else(|_| "null".to_string()),
                outcome.is_error
            ));
        }
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        if self.mode == OutputMode::Json {
            line(&format!(
                r#"{{"type":"run_finished","status":"{}","text":{}}}"#,
                status_name(status),
                serde_json::to_string(text).unwrap_or_else(|_| "null".to_string())
            ));
        }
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

fn line(text: &str) {
    // JSON 模式每行一个事件并立即 flush：下游按行消费，缓冲会破坏流式语义。
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
}

/// 把每个回调按序转发给多个观察者。
///
/// # Invariants
///
/// 转发顺序就是注册顺序：打印观察者排在流式 sink 之前，慢的 sink 不会拖慢
/// 终端输出。
pub struct FanoutHooks {
    sinks: Vec<Arc<dyn RunHooks>>,
}

impl FanoutHooks {
    /// 在给定的观察者列表上构造 fan-out。
    pub fn new(sinks: Vec<Arc<dyn RunHooks>>) -> Self {
        Self { sinks }
    }

    /// 观察者数量。
    pub fn len(&self) -> usize {
        self.sinks.len()
    }

    /// 是否没有任何观察者。
    pub fn is_empty(&self) -> bool {
        self.sinks.is_empty()
    }
}

impl RunHooks for FanoutHooks {
    fn run_started(&self, run: &RunId) {
        for sink in &self.sinks {
            sink.run_started(run);
        }
    }

    fn step_started(&self, step: u32) {
        for sink in &self.sinks {
            sink.step_started(step);
        }
    }

    fn text_delta(&self, delta: &str) {
        for sink in &self.sinks {
            sink.text_delta(delta);
        }
    }

    fn reasoning_delta(&self, delta: &str) {
        for sink in &self.sinks {
            sink.reasoning_delta(delta);
        }
    }

    fn assistant_message(&self, message: &Message) {
        for sink in &self.sinks {
            sink.assistant_message(message);
        }
    }

    fn model_call_finished(
        &self,
        step: u32,
        duration_ms: u64,
        request: &ContextPlan,
        reply: &ModelReply,
    ) {
        for sink in &self.sinks {
            sink.model_call_finished(step, duration_ms, request, reply);
        }
    }

    fn tool_call_started(&self, call: &CallId, name: &str, arguments: &str) {
        for sink in &self.sinks {
            sink.tool_call_started(call, name, arguments);
        }
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        arguments: &str,
        outcome: &ToolOutcome,
        duration_ms: u64,
    ) {
        for sink in &self.sinks {
            sink.tool_call_finished(call, name, arguments, outcome, duration_ms);
        }
    }

    fn compacted(&self, id: &str, covered: usize, summary_tokens: u64) {
        for sink in &self.sinks {
            sink.compacted(id, covered, summary_tokens);
        }
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        for sink in &self.sinks {
            sink.run_finished(status, text);
        }
    }
}
