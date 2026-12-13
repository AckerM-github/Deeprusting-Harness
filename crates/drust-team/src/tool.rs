//! 委派的「模型可见」一层：把一次子代理运行包装成 `subagent` 工具。
//!
//! 本文件只做参数校验、调用 host 与生成 `task.state` 效果；它不写日志，
//! 也不决定子代理怎么跑（那是 host 的职责）。因为是单次往返调用，这里只能
//! 观察到终态，没有单独的「已启动」效果。

use std::sync::Arc;

use serde_json::{json, Value};

use drust_agent::BudgetLimits;
use drust_session::RunStatus;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

use crate::{ParentInfo, SubagentHost, SubagentSpec, TeamError};

/// `subagent` 工具：跑一个子代理，只把它的最终文本返回给调用方。
///
/// 实例绑定到注册它的父会话，因此子会话日志总能记到正确的 `parent_id` 与深度。
pub struct SubagentTool {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
}

impl SubagentTool {
    /// 把工具绑定到 host 与调用它的父会话。
    pub(crate) fn new(host: Arc<SubagentHost>, parent: ParentInfo) -> Self {
        Self { host, parent }
    }
}

/// 子 run 结束时上报的 `task.state` 状态名。
fn task_status(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// 折叠空白后只保留前 `limit` 个字符。
///
/// 折叠后为空文本返回 `None`，避免把空串当成有效标题或摘要。
fn summarize(text: &str, limit: usize) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(limit).collect())
}

/// 构造 `task.state` 效果，由 runner 统一落成事件。
fn task_state_effect(task_id: &str, status: &str, title: String, detail: Option<String>) -> Value {
    json!({
        "task_id": task_id,
        "status": status,
        "title": title,
        "detail": detail,
    })
}

#[async_trait::async_trait]
impl Tool for SubagentTool {
    fn name(&self) -> &str {
        "subagent"
    }

    fn description(&self) -> &str {
        "Delegate a self-contained task to a fresh subagent. The subagent runs in \
         its own session with its own context window and returns only its final \
         text, so use it to explore questions without polluting this conversation."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "system": {"type": "string"}
            },
            "required": ["prompt"]
        })
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let prompt = args
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs("prompt is required and must not be blank".to_string())
            })?;
        let system = args
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_string);
        let spec = SubagentSpec {
            prompt: prompt.to_string(),
            system,
            model: None,
            limits: BudgetLimits::default(),
        };

        // 子代理共享父 turn 的取消旗标：停止父 turn 时委派一起停，
        // 否则会出现父会话已结束、子代理还在后台跑的孤儿运行。
        let (session_id, result) = self
            .host
            .spawn_cancellable(&self.parent, spec, Some(ctx.cancel_flag()))
            .await;
        let title = summarize(prompt, 40).unwrap_or_default();
        match result {
            Ok(outcome) => {
                // 这一次工具调用是单次往返，只有终态可见，
                // 因此不会额外产生「已启动」效果。
                let task_id = session_id
                    .as_ref()
                    .map(|id| id.as_str().to_string())
                    .unwrap_or_else(|| outcome.session_id.as_str().to_string());
                let effect = task_state_effect(
                    &task_id,
                    task_status(outcome.status),
                    title,
                    summarize(&outcome.text, 200),
                );
                let text = if outcome.text.is_empty() {
                    "(the subagent produced no text)".to_string()
                } else {
                    outcome.text
                };
                Ok(ToolOutcome::ok(text).with_effect("task.state", effect))
            }
            Err(err) => {
                if matches!(err, TeamError::Cancelled) {
                    let (content, status) = match &session_id {
                        Some(id) => (format!("subagent cancelled (session {id})"), "cancelled"),
                        None => (
                            "subagent cancelled with the parent turn".to_string(),
                            "cancelled",
                        ),
                    };
                    return Ok(match &session_id {
                        Some(id) => ToolOutcome::error(content).with_effect(
                            "task.state",
                            task_state_effect(id.as_str(), status, title, None),
                        ),
                        None => ToolOutcome::error(content),
                    });
                }
                let content = match &session_id {
                    Some(id) => format!("subagent failed (session {id}): {err}"),
                    None => format!("subagent failed: {err}"),
                };
                let outcome = ToolOutcome::error(content);
                // 子会话已经建出来，失败可以在任务面板上展示；
                // 连会话都没建起来的 spawn 没有任务可上报。
                match &session_id {
                    Some(id) => Ok(outcome.with_effect(
                        "task.state",
                        task_state_effect(
                            id.as_str(),
                            "failed",
                            title,
                            summarize(&err.to_string(), 200),
                        ),
                    )),
                    None => Ok(outcome),
                }
            }
        }
    }
}
