//! 桌面端要画的事件流：把 agent loop 的回调翻译成 JSON 事件。
//!
//! 会话日志是“发生了什么”的记录，本模块只是它到达 UI 的方式。事件本身不携带
//! 权威状态，丢一条也不会丢一轮：任何时候都能重读日志重建视图。
//!
//! 本模块不写日志、不做持久化；唯一的跨调用状态是累计 token 数与当前 run_id。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use drust_agent::{ContextPlan, RunHooks};
use drust_core::{now_ms, CallId, Message, Part, Role, RunId};
use drust_runtime::drust_llm::ModelReply;
use drust_runtime::drust_session::{AbortBy, RunStatus, TurnReason};
use drust_runtime::drust_team::AgentProgress;
use drust_runtime::drust_tools::ToolOutcome;
use serde::Serialize;
use tokio::sync::mpsc::UnboundedSender;

/// 按 UI 需要摊平的一条消息：文本、工具调用与标志位。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiMessage {
    /// 角色，小写字符串（system / user / assistant / tool / developer）。
    pub role: String,
    /// 所有文本部分用空行拼成的一段文本。
    pub text: String,
    /// 推理文本；模型没给推理内容时序列化时省略该字段。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<String>,
    /// assistant 发起的工具调用；为空时序列化时省略该字段。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<UiToolCall>,
    /// tool result 对应回答的调用 id；非 tool 消息为 `None`。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// 该 tool result 是否为错误；为 false 时序列化时省略该字段。
    #[serde(skip_serializing_if = "is_false")]
    pub is_error: bool,
    /// 这条消息是否由 fold 补出来的修复占位（原调用没有留下结果）；为 false 时省略。
    /// UI 用它把「用户中途停止」画成中性的已停止，而不是工具失败。
    #[serde(skip_serializing_if = "is_false")]
    pub repair: bool,
    /// 创建时间，epoch 毫秒。
    pub created_at: i64,
}

impl UiMessage {
    /// 把一条持久化消息摊平成展示用结构。
    ///
    /// 图片部分会被丢弃：事件流只承载可序列化的文本与调用，UI 需要图时自己按
    /// 会话日志取。
    pub fn from_message(message: &Message) -> Self {
        let mut text = String::new();
        let mut reasoning = String::new();
        let mut tool_calls = Vec::new();
        for part in &message.content {
            match part {
                Part::Text { text: value } => {
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(value);
                }
                Part::Reasoning { text: value } => {
                    if !reasoning.is_empty() {
                        reasoning.push_str("\n\n");
                    }
                    reasoning.push_str(value);
                }
                Part::ToolCall {
                    id,
                    name,
                    arguments,
                } => tool_calls.push(UiToolCall {
                    id: id.as_str().to_string(),
                    name: name.clone(),
                    arguments: arguments.clone(),
                }),
                Part::Image { .. } => {}
            }
        }
        Self {
            role: role_name(message.role).to_string(),
            text,
            reasoning: if reasoning.is_empty() {
                None
            } else {
                Some(reasoning)
            },
            tool_calls,
            tool_call_id: message
                .tool_call_id
                .as_ref()
                .map(|id| id.as_str().to_string()),
            is_error: message.is_error,
            repair: message.id.is_repair(),
            created_at: message.created_at,
        }
    }
}

/// 消息里的一次工具调用。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiToolCall {
    /// 调用 id，tool result 用它配对。
    pub id: String,
    /// 工具名。
    pub name: String,
    /// 原始参数 JSON，与模型产出时逐字节一致，不做解析或重排。
    pub arguments: String,
}

/// 一轮停止的原因，形状便于前端直接按 `kind` 分支处理。
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum UiTurnReason {
    /// 模型正常答完。
    Completed,
    /// 被人或进程中止。
    Aborted {
        /// 谁中止的（user / provider / disposed）。
        by: String,
        /// 可选说明；没有时序列化省略。
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    /// 出错导致本轮结束。
    Error {
        /// 可读的失败信息。
        message: String,
        /// 稳定的错误码，脚本可据此分支；没有时省略。
        #[serde(skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },
    /// 撞到步数预算。
    MaxSteps {
        /// 配置的上限。
        limit: u32,
    },
    /// 撞到 token 预算。
    MaxTokens {
        /// 配置的上限。
        #[serde(skip_serializing_if = "Option::is_none", rename = "limit")]
        limit: Option<u64>,
    },
    /// 被策略拦截。
    Blocked {
        /// 拦截原因。
        message: String,
    },
}

impl UiTurnReason {
    /// 把持久化的停止原因投影成 UI 结构，枚举分支一一对应。
    pub fn from_reason(reason: &TurnReason) -> Self {
        match reason {
            TurnReason::Completed => Self::Completed,
            TurnReason::Aborted { by, message } => Self::Aborted {
                by: abort_by(*by).to_string(),
                message: message.clone(),
            },
            TurnReason::Error { message, code } => Self::Error {
                message: message.clone(),
                code: code.clone(),
            },
            TurnReason::MaxSteps { limit } => Self::MaxSteps { limit: *limit },
            TurnReason::MaxTokens { limit } => Self::MaxTokens { limit: *limit },
            TurnReason::Blocked { message } => Self::Blocked {
                message: message.clone(),
            },
        }
    }
}

/// 运行中的一轮按顺序上报的全部事件。
#[derive(Debug, Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum TurnEvent {
    /// 会话里开始了一轮 run。
    TurnStarted {
        /// run 所属会话 id。
        session_id: String,
        /// run id。
        run_id: String,
    },
    /// assistant 文本增量（流式）。
    TextDelta {
        /// 本次追加的文本。
        text: String,
    },
    /// assistant 推理文本增量（流式）。
    ReasoningDelta {
        /// 本次追加的推理文本。
        text: String,
    },
    /// 一条已落盘的 assistant 消息（增量结束后给出完整消息）。
    AssistantMessage {
        /// 摊平后的消息。
        message: UiMessage,
    },
    /// 一个工具即将执行。
    ToolCallStarted {
        /// 调用 id，与随后的 ToolFinished 配对。
        call_id: String,
        /// 工具名。
        name: String,
        /// 原始参数 JSON。
        arguments: String,
    },
    /// 一个工具执行完毕。
    ToolFinished {
        /// 调用 id，与 ToolFinished 的 call_id 配对。
        call_id: String,
        /// 工具名。
        name: String,
        /// 该调用是否失败。
        is_error: bool,
        /// 结果文本；错误时是错误信息。
        content: String,
        /// 工具执行耗时，毫秒。
        duration_ms: u64,
    },
    /// 截止当前的累计 token 用量。
    Usage {
        /// 累计输入 token。
        input_tokens: u64,
        /// 累计输出 token。
        output_tokens: u64,
    },
    /// 旧消息被摘要替换（压缩完成）。
    Compacted {
        /// 确定性的压缩 id。
        id: String,
        /// 被替换掉的消息条数。
        covered: usize,
        /// 摘要的估算 token 数。
        summary_tokens: u64,
    },
    /// 本轮到达终止状态；由 runner 而不是 loop 发出。
    TurnFinished {
        /// 终止状态。
        status: String,
        /// 最终的 assistant 文本。
        final_text: String,
        /// 停止原因。
        reason: UiTurnReason,
    },
    /// loop 自身报告之外发生的失败（装配、驱动错误等）。
    Error {
        /// 可读的失败信息。
        message: String,
    },
    /// 运行中的子 agent 上报了一个步骤（瞬态事件，永不进日志）。
    ///
    /// 只有与该 `kind` 相关的字段会出现，前端按 `kind` 分支：`tool_started`、
    /// `tool_finished`、`text_delta`、`finished`。
    #[serde(rename = "subagent_progress")]
    SubagentProgress {
        /// 子 agent 的运行时名字，例如 `agent-1`。
        agent: String,
        /// 发生了什么：`tool_started`、`tool_finished`、`text_delta` 或 `finished`。
        kind: String,
        /// 工具开始与结果共用的调用 id，仅工具事件有。
        #[serde(skip_serializing_if = "Option::is_none")]
        call_id: Option<String>,
        /// 工具名，仅工具事件有。
        #[serde(skip_serializing_if = "Option::is_none")]
        tool: Option<String>,
        /// 工具调用是否失败，仅 `tool_finished` 有。
        #[serde(skip_serializing_if = "Option::is_none")]
        ok: Option<bool>,
        /// 子 agent 追加的文本，仅 `text_delta` 有。
        #[serde(skip_serializing_if = "Option::is_none")]
        delta: Option<String>,
        /// 终止状态，仅 `finished` 有。
        #[serde(skip_serializing_if = "Option::is_none")]
        status: Option<String>,
        /// 最终文本或失败原因，仅 `finished` 有。
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// 子 agent 进度通道跟不上、丢了事件（瞬态事件，永不进日志）。
    ///
    /// 这只说明观察者丢了若干条进度，本轮本身没有失败，所以不能伪装成
    /// [`TurnEvent::Error`]：前端应当提示「进度显示可能不完整」，而不是判失败。
    #[serde(rename = "subagent_progress_lagged")]
    SubagentProgressLagged {
        /// 因通道滞后而丢弃的事件条数。
        missed: u64,
    },
}

impl TurnEvent {
    /// 把一条实时的子 agent 进度投影成 turn 事件。
    ///
    /// 进度是瞬态的：这类事件永不写进会话日志，日志只留子 agent 最终的
    /// `task.state`。所有 kind 共有 agent、kind 两个字段，其余字段随 kind 变化。
    pub fn from_agent_progress(progress: &AgentProgress) -> Self {
        match progress {
            AgentProgress::ToolStarted { agent, call, tool } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "tool_started".to_string(),
                call_id: Some(call.as_str().to_string()),
                tool: Some(tool.clone()),
                ok: None,
                delta: None,
                status: None,
                reason: None,
            },
            AgentProgress::ToolFinished {
                agent,
                call,
                tool,
                ok,
            } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "tool_finished".to_string(),
                call_id: Some(call.as_str().to_string()),
                tool: Some(tool.clone()),
                ok: Some(*ok),
                delta: None,
                status: None,
                reason: None,
            },
            AgentProgress::TextDelta { agent, delta } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "text_delta".to_string(),
                call_id: None,
                tool: None,
                ok: None,
                delta: Some(delta.clone()),
                status: None,
                reason: None,
            },
            AgentProgress::Finished {
                agent,
                status,
                reason,
            } => Self::SubagentProgress {
                agent: agent.clone(),
                kind: "finished".to_string(),
                call_id: None,
                tool: None,
                ok: None,
                delta: None,
                status: Some(status.clone()),
                reason: Some(reason.clone()),
            },
        }
    }
}

/// 把 loop 回调转成 channel 上的事件。
pub struct StreamHooks {
    tx: UnboundedSender<TurnEvent>,
    /// 会话 id 可以在装配之后才确定（装配会先打开会话）；运行开始前必须写入。
    session_id: Mutex<String>,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    run_id: Mutex<Option<String>>,
}

impl StreamHooks {
    /// 为某个会话构造一条事件流。
    pub fn new(session_id: impl Into<String>, tx: UnboundedSender<TurnEvent>) -> Self {
        Self {
            tx,
            session_id: Mutex::new(session_id.into()),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            run_id: Mutex::new(None),
        }
    }

    /// 为尚未打开会话的调用方构造事件流；打开会话后调用 [set_session_id]。
    pub fn deferred(tx: UnboundedSender<TurnEvent>) -> Self {
        Self::new(String::new(), tx)
    }

    /// 补上会话 id；必须在 loop 开始产生事件之前调用。
    pub fn set_session_id(&self, session_id: impl Into<String>) {
        if let Ok(mut slot) = self.session_id.lock() {
            *slot = session_id.into();
        }
    }

    /// 发送一个事件；接收端已关闭时静默丢弃。
    ///
    /// 前端断开不应让 turn 失败，所以这里不返回错误。
    pub fn send(&self, event: TurnEvent) {
        let _ = self.tx.send(event);
    }

    /// 上报终止状态；由 runner 调用，loop 不负责这一步。
    pub fn finished(&self, status: RunStatus, text: &str, reason: &TurnReason) {
        self.send(TurnEvent::TurnFinished {
            status: status_name(status).to_string(),
            final_text: text.to_string(),
            reason: UiTurnReason::from_reason(reason),
        });
    }

    /// 上报 loop 没能转成会话事件的失败。
    pub fn failed(&self, message: impl Into<String>) {
        self.send(TurnEvent::Error {
            message: message.into(),
        });
    }
}

impl RunHooks for StreamHooks {
    fn run_started(&self, run: &RunId) {
        if let Ok(mut slot) = self.run_id.lock() {
            *slot = Some(run.to_string());
        }
        let session_id = self
            .session_id
            .lock()
            .map(|id| id.clone())
            .unwrap_or_default();
        self.send(TurnEvent::TurnStarted {
            session_id,
            run_id: run.to_string(),
        });
    }

    fn text_delta(&self, delta: &str) {
        if !delta.is_empty() {
            self.send(TurnEvent::TextDelta {
                text: delta.to_string(),
            });
        }
    }

    fn reasoning_delta(&self, delta: &str) {
        if !delta.is_empty() {
            self.send(TurnEvent::ReasoningDelta {
                text: delta.to_string(),
            });
        }
    }

    fn assistant_message(&self, message: &Message) {
        self.send(TurnEvent::AssistantMessage {
            message: UiMessage::from_message(message),
        });
    }

    fn model_call_finished(
        &self,
        _step: u32,
        _duration_ms: u64,
        request: &ContextPlan,
        reply: &ModelReply,
    ) {
        let (input, output) = match reply.usage.as_ref() {
            Some(usage) => (usage.input_tokens, usage.output_tokens),
            None => (request.estimated_tokens, 0),
        };
        let input_tokens = self.input_tokens.fetch_add(input, Ordering::Relaxed) + input;
        let output_tokens = self.output_tokens.fetch_add(output, Ordering::Relaxed) + output;
        self.send(TurnEvent::Usage {
            input_tokens,
            output_tokens,
        });
    }

    fn tool_call_started(&self, call: &CallId, name: &str, arguments: &str) {
        self.send(TurnEvent::ToolCallStarted {
            call_id: call.as_str().to_string(),
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
    }

    fn tool_call_finished(
        &self,
        call: &CallId,
        name: &str,
        _arguments: &str,
        outcome: &ToolOutcome,
        duration_ms: u64,
    ) {
        self.send(TurnEvent::ToolFinished {
            call_id: call.as_str().to_string(),
            name: name.to_string(),
            is_error: outcome.is_error,
            content: outcome.content.clone(),
            duration_ms,
        });
    }

    fn compacted(&self, id: &str, covered: usize, summary_tokens: u64) {
        self.send(TurnEvent::Compacted {
            id: id.to_string(),
            covered,
            summary_tokens,
        });
    }
}

// serde 的 skip_serializing_if 需要按引用判断；false 是默认值，不必出现在 JSON 里。
fn is_false(value: &bool) -> bool {
    !*value
}

// 这些字面量是 JSON 输出的取值，属对外契约。
fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
        Role::Developer => "developer",
    }
}

// 同上：中止来源的字符串取值前端会直接展示或匹配，别改拼写。
fn abort_by(by: AbortBy) -> &'static str {
    match by {
        AbortBy::User => "user",
        AbortBy::Provider => "provider",
        AbortBy::Disposed => "disposed",
    }
}

// 终止状态字符串；run.rs 的文本摘要与 JSON 共用同一套拼写。
fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// 当前时间，epoch 毫秒，供 UI 算相对时间。
pub fn now_millis() -> i64 {
    now_ms()
}

#[cfg(test)]
mod tests {
    // 只测子 agent 进度 → 事件的映射与 JSON 形状（前端按这些字段解析）。
    use super::*;
    use drust_core::CallId;

    fn call() -> CallId {
        CallId::parse("call_0123456789abcdef").expect("valid call id")
    }

    #[test]
    /// 工具开始事件序列化后带 `type=subagent_progress`、kind、agent、callId、tool。
    fn a_tool_start_serializes_as_subagent_progress() {
        let progress = AgentProgress::ToolStarted {
            agent: "agent-1".to_string(),
            call: call(),
            tool: "read_file".to_string(),
        };
        let json = serde_json::to_string(&TurnEvent::from_agent_progress(&progress))
            .expect("serialize subagent progress");
        assert!(json.contains("\"type\":\"subagent_progress\""), "{json}");
        assert!(json.contains("\"kind\":\"tool_started\""), "{json}");
        assert!(json.contains("\"agent\":\"agent-1\""), "{json}");
        assert!(
            json.contains("\"callId\":\"call_0123456789abcdef\""),
            "{json}"
        );
        assert!(json.contains("\"tool\":\"read_file\""), "{json}");
    }

    #[test]
    /// 四种进度各自映射成对应的 kind，不会串台。
    fn every_progress_kind_maps_to_its_own_event() {
        let tool_finished = AgentProgress::ToolFinished {
            agent: "agent-1".to_string(),
            call: call(),
            tool: "sleepy".to_string(),
            ok: false,
        };
        let text_delta = AgentProgress::TextDelta {
            agent: "agent-1".to_string(),
            delta: "hello".to_string(),
        };
        let finished = AgentProgress::Finished {
            agent: "agent-1".to_string(),
            status: "completed".to_string(),
            reason: "all done".to_string(),
        };

        let cases = [
            (tool_finished, "tool_finished"),
            (text_delta, "text_delta"),
            (finished, "finished"),
        ];
        for (progress, expected) in cases {
            match TurnEvent::from_agent_progress(&progress) {
                TurnEvent::SubagentProgress { kind, .. } => assert_eq!(kind, expected),
                other => panic!("unexpected event for {expected}: {other:?}"),
            }
        }
    }

    #[test]
    /// 进度滞后是「观察者掉队」，序列化成独立事件而不是 Error，前端才不会误判失败。
    fn lagged_progress_is_its_own_event_and_not_an_error() {
        let json = serde_json::to_string(&TurnEvent::SubagentProgressLagged { missed: 7 })
            .expect("serialize lagged progress");
        assert!(
            json.contains("\"type\":\"subagent_progress_lagged\""),
            "{json}"
        );
        assert!(json.contains("\"missed\":7"), "{json}");
        assert!(
            !json.contains("\"type\":\"error\""),
            "lagging is not a failure: {json}"
        );
    }
}
