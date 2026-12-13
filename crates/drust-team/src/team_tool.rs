//! 团队的「模型可见」一层：一次工具调用扇出多个子代理。
//!
//! 本文件只做参数解析（任务数、并发上限）、调用 [`run_all_with_limit`] 和
//! 生成 `task.state` / `task.handoff` / `task.handoff.result` 效果；它不写日志，
//! 也不实现并发控制本身。关键不变量：任务数 ≤ `MAX_TASKS`，返回结果顺序与请求
//! 顺序一致，单个任务失败不影响其他任务。

use std::sync::Arc;

use serde_json::{json, Value};

use drust_agent::BudgetLimits;
use drust_session::RunStatus;
use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

use crate::{run_all_with_limit, ParentInfo, SubagentHost, SubagentSpec, TeamError};

/// 模型没指定数量时同时运行的子代理数。
const DEFAULT_MAX_CONCURRENCY: usize = 4;

/// 任务数与并发数的共同上限。
const MAX_TASKS: usize = 8;

/// 每个子代理最终文本折回父上下文的字符上限。
const TEXT_LIMIT: usize = 1500;

/// 交接备注与详情允许的最大长度。
const NOTE_LIMIT: usize = 200;

/// `team` 工具：有界并发地一次扇出多个委派。
///
/// 每个任务像 `subagent` 工具那样各起独立子会话；区别在于父会话一次要一整批，
/// 并按请求顺序拿回每个任务的结果。
pub struct TeamTool {
    host: Arc<SubagentHost>,
    parent: ParentInfo,
}

impl TeamTool {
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
fn summarize(text: &str, limit: usize) -> Option<String> {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    Some(collapsed.chars().take(limit).collect())
}

/// 原样保留子代理文本的前 `limit` 个字符，超出部分标出截断。
fn clip(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut clipped: String = text.chars().take(limit).collect();
    clipped.push_str("\n   ...(truncated)");
    clipped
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

/// 一次父到子的任务交接。
fn handoff_effect(task_id: &str, from: &str, to: &str, note: Option<String>) -> Value {
    json!({
        "task_id": task_id,
        "from": from,
        "to": to,
        "note": note,
    })
}

/// 该次交接的结果。
fn handoff_result_effect(
    task_id: &str,
    from: &str,
    to: &str,
    ok: bool,
    detail: Option<String>,
) -> Value {
    json!({
        "task_id": task_id,
        "from": from,
        "to": to,
        "ok": ok,
        "detail": detail,
    })
}

/// 一个解析后的任务请求。
struct TaskRequest {
    prompt: String,
    system: Option<String>,
    model: Option<String>,
}

/// 校验并解析 `tasks` 参数；空数组、超过 `MAX_TASKS` 或缺少 prompt 都算参数错误。
fn parse_tasks(value: Option<&Value>) -> Result<Vec<TaskRequest>> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Err(ToolError::InvalidArgs(
            "tasks is required and must be an array".to_string(),
        ));
    };
    if items.is_empty() {
        return Err(ToolError::InvalidArgs(
            "tasks must contain at least one task".to_string(),
        ));
    }
    if items.len() > MAX_TASKS {
        return Err(ToolError::InvalidArgs(format!(
            "tasks may contain at most {MAX_TASKS} tasks"
        )));
    }
    let mut tasks = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let prompt = item
            .get("prompt")
            .and_then(Value::as_str)
            .filter(|prompt| !prompt.trim().is_empty())
            .ok_or_else(|| {
                ToolError::InvalidArgs(format!(
                    "tasks[{index}].prompt is required and must not be blank"
                ))
            })?;
        tasks.push(TaskRequest {
            prompt: prompt.to_string(),
            system: item
                .get("system")
                .and_then(Value::as_str)
                .map(str::to_string),
            model: item
                .get("model")
                .and_then(Value::as_str)
                .filter(|model| !model.trim().is_empty())
                .map(str::to_string),
        });
    }
    Ok(tasks)
}

#[async_trait::async_trait]
impl Tool for TeamTool {
    fn name(&self) -> &str {
        "team"
    }

    fn description(&self) -> &str {
        "Delegate several independent tasks at once, each to its own subagent. \
         Every task runs in a fresh session with its own context window and \
         returns only its final text. Use this instead of several `subagent` \
         calls when the parts are independent: they run in parallel and the \
         results come back in the order you asked for them."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "tasks": {
                    "type": "array",
                    "minItems": 1,
                    "maxItems": MAX_TASKS,
                    "items": {
                        "type": "object",
                        "properties": {
                            "prompt": {"type": "string"},
                            "system": {"type": "string"},
                            "model": {"type": "string"}
                        },
                        "required": ["prompt"],
                        "additionalProperties": false
                    }
                },
                "max_concurrency": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TASKS
                }
            },
            "required": ["tasks"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let requests = parse_tasks(args.get("tasks"))?;
        let max_concurrency = args
            .get("max_concurrency")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, MAX_TASKS))
            .unwrap_or(DEFAULT_MAX_CONCURRENCY);

        let parent_id = self.parent.session_id.as_str().to_string();
        let titles: Vec<String> = requests
            .iter()
            .map(|task| summarize(&task.prompt, 40).unwrap_or_default())
            .collect();
        let specs: Vec<SubagentSpec> = requests
            .iter()
            .map(|task| SubagentSpec {
                prompt: task.prompt.clone(),
                system: task.system.clone(),
                model: task.model.clone(),
                limits: BudgetLimits::default(),
            })
            .collect();

        let outcomes = run_all_with_limit(
            &self.host,
            &self.parent,
            specs,
            max_concurrency,
            Some(ctx.cancel_flag()),
        )
        .await;

        let mut lines = Vec::new();
        let mut effects: Vec<(&'static str, Value)> = Vec::new();
        let mut completed = 0usize;
        let mut cancelled = 0usize;
        let mut failed = 0usize;

        for (index, (task, outcome)) in requests.iter().zip(outcomes).enumerate() {
            let number = index + 1;
            let title = titles[index].clone();
            match outcome {
                Ok(child) => {
                    let status = task_status(child.status);
                    match child.status {
                        RunStatus::Completed => completed += 1,
                        RunStatus::Cancelled => cancelled += 1,
                        _ => failed += 1,
                    }
                    lines.push(format!(
                        "#{number} {status} ({}): {} step(s), {} tool(s), {} in / {} out tokens",
                        child.session_id.as_str(),
                        child.steps,
                        child.tool_calls,
                        child.input_tokens,
                        child.output_tokens
                    ));
                    if child.text.trim().is_empty() {
                        lines.push("   (the subagent produced no text)".to_string());
                    } else {
                        lines.push(format!("   {}", clip(&child.text, TEXT_LIMIT)));
                    }

                    let Ok(session_id) = drust_core::SessionId::parse(child.session_id.as_str())
                    else {
                        continue;
                    };
                    let task_id = session_id.as_str().to_string();
                    let ok = child.status == RunStatus::Completed;
                    let detail = summarize(&child.text, NOTE_LIMIT);
                    effects.push((
                        "task.state",
                        task_state_effect(&task_id, status, title, detail.clone()),
                    ));
                    effects.push((
                        "task.handoff",
                        handoff_effect(
                            &task_id,
                            &parent_id,
                            &task_id,
                            summarize(&task.prompt, NOTE_LIMIT),
                        ),
                    ));
                    effects.push((
                        "task.handoff.result",
                        handoff_result_effect(&task_id, &parent_id, &task_id, ok, detail),
                    ));
                }
                Err(TeamError::Cancelled) => {
                    cancelled += 1;
                    lines.push(format!("#{number} cancelled with the parent turn"));
                }
                Err(err) => {
                    failed += 1;
                    lines.push(format!("#{number} failed: {err}"));
                }
            }
        }

        let mut text = format!(
            "team: {} task(s) - {completed} completed, {failed} failed, {cancelled} cancelled (concurrency {max_concurrency})",
            requests.len()
        );
        for line in lines {
            text.push('\n');
            text.push_str(&line);
        }

        let mut outcome = if completed == 0 {
            ToolOutcome::error(text)
        } else {
            ToolOutcome::ok(text)
        };
        for (kind, data) in effects {
            outcome = outcome.with_effect(kind, data);
        }
        Ok(outcome)
    }
}
