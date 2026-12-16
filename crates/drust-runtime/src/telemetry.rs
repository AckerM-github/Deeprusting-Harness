//! 遥测：trace 与 usage 记录——只记做了什么，不记说了什么。
//!
//! 会话日志保存对话，这里的文件只保存 hash、计数与时延；两者分离，会话可以共享
//! 而成本画像留在本地。trace / usage 写失败只记 warn：遥测不是事实来源。
//!
//! [`TelemetryService`] 是 `runtime-telemetry` 行安装的 kernel 服务：把运行时自己的
//! 遥测 fan-out 给调用方 observer，headless 只需向 runtime 要 hooks。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::config::{OutputMode, RuntimeConfig};
use crate::hooks::{FanoutHooks, OutputHooks};
use crate::plugin::ModelInfoService;
use drust_agent::{ContextPlan, RunHooks};
use drust_core::{now_ms, CallId, RunId, SessionId};
use drust_llm::ModelReply;
use drust_session::RunStatus;
use drust_telemetry::PriceTable;
use drust_telemetry::{append_usage, hash_text, TraceEvent, TraceWriter, UsageRecord};
use drust_tools::ToolOutcome;
use serde::Deserialize;

/// 类型化服务：子会话 hooks 工厂。
///
/// 由 `runtime-telemetry` 在 apply 时提供（宿主注入的 `RuntimeConfig.subagent_hooks`
/// 优先）；`runtime-team` 通过可选依赖读取它，缺失时退回宿主注入值。
#[derive(Clone)]
pub struct SubagentHooksService(drust_team::HooksFactory);

impl SubagentHooksService {
    /// 用子会话 hooks 工厂构造服务。
    pub fn new(hooks: drust_team::HooksFactory) -> Self {
        Self(hooks)
    }

    /// 克隆一份 hooks 工厂。
    pub fn hooks(&self) -> drust_team::HooksFactory {
        self.0.clone()
    }
}

impl std::fmt::Debug for SubagentHooksService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubagentHooksService")
            .finish_non_exhaustive()
    }
}

/// 类型化服务：统一了遥测与调用方 observer 的 fanout。
#[derive(Clone)]
pub struct TelemetryService(
    /// 组合后的 hooks；agent loop 与子 agent host 都用它。
    pub Arc<dyn RunHooks>,
);

impl TelemetryService {
    /// 取出 hooks。
    pub fn hooks(&self) -> Arc<dyn RunHooks> {
        Arc::clone(&self.0)
    }
}

/// 打印进度并记录本轮 trace 与 usage 的观察者。
///
/// # Invariants
///
/// 在 `data_dir/traces` 与 `data_dir/usage` 下追加文件；任何写入失败都只记 warn，
/// 不改变本轮结果——缺一份 trace 绝不能丢掉一轮。
pub struct TelemetryHooks {
    output: OutputHooks,
    traces_dir: PathBuf,
    usage_dir: PathBuf,
    session_id: String,
    provider: String,
    model: String,
    state: Mutex<TraceState>,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    /// 计价表；模型不在表里时记录 `priced=false`、成本记 0，绝不瞎猜。
    price: PriceTable,
    /// 子会话的父会话 id；父会话自己的记录没有这个字段。
    parent_session_id: Option<String>,
}

impl TelemetryHooks {
    /// 为一次会话构造 hooks；trace 与 usage 都写到 `data_dir` 下。
    pub fn new(
        output: OutputHooks,
        data_dir: &Path,
        session_id: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            output,
            traces_dir: data_dir.join("traces"),
            usage_dir: data_dir.join("usage"),
            session_id: session_id.into(),
            provider: provider.into(),
            model: model.into(),
            state: Mutex::new(TraceState::default()),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            price: drust_telemetry::builtin(),
            parent_session_id: None,
        }
    }

    /// 用给定的价目表替换内置表（`--price-in` / `--price-out` 走这里）。
    pub fn with_price(mut self, price: PriceTable) -> Self {
        self.price = price;
        self
    }

    /// 标记这份遥测属于某个父会话的子 agent（同一账本，按父会话归因）。
    pub fn with_parent_session(mut self, parent: impl Into<String>) -> Self {
        self.parent_session_id = Some(parent.into());
        self
    }

    fn with_trace(&self, action: impl FnOnce(&mut TraceWriter)) {
        // 遥测是尽力而为：锁中毒或 writer 尚未就绪时静默跳过，不把错误带回 loop。
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(writer) = state.writer.as_mut() {
            action(writer);
        }
    }
}

#[derive(Default)]
/// trace 写入器的可变状态：一轮开始时创建，轮内共享。
struct TraceState {
    writer: Option<TraceWriter>,
    run_id: Option<String>,
    started: Option<std::time::Instant>,
    args: HashMap<String, String>,
}

impl RunHooks for TelemetryHooks {
    fn run_started(&self, run: &RunId) {
        self.output.run_started(run);
        let run_id = run.to_string();
        let writer = match TraceWriter::create(&self.traces_dir, &run_id) {
            Ok(writer) => writer,
            Err(err) => {
                tracing::warn!(%err, "cannot open trace file");
                return;
            }
        };
        if let Ok(mut state) = self.state.lock() {
            state.writer = Some(writer);
            state.run_id = Some(run_id);
            state.started = Some(std::time::Instant::now());
            state.args.clear();
        }
        self.with_trace(|writer| {
            let _ = writer.record(&TraceEvent::RunStarted {
                provider: self.provider.clone(),
                model: self.model.clone(),
            });
        });
    }

    fn step_started(&self, step: u32) {
        self.output.step_started(step);
    }

    fn text_delta(&self, delta: &str) {
        self.output.text_delta(delta);
    }

    fn reasoning_delta(&self, delta: &str) {
        self.output.reasoning_delta(delta);
    }

    fn assistant_message(&self, message: &drust_core::Message) {
        self.output.assistant_message(message);
    }

    fn model_call_finished(
        &self,
        step: u32,
        duration_ms: u64,
        request: &ContextPlan,
        reply: &ModelReply,
    ) {
        // provider 没回 usage 时用请求侧的估算 token 兜底，输出侧只能记 0。
        let (input_tokens, output_tokens) = match reply.usage.as_ref() {
            Some(usage) => (usage.input_tokens, usage.output_tokens),
            None => (request.estimated_tokens, 0),
        };
        self.input_tokens.fetch_add(input_tokens, Ordering::Relaxed);
        self.output_tokens
            .fetch_add(output_tokens, Ordering::Relaxed);
        let request_hash = request_hash(request);
        self.with_trace(|writer| {
            let _ = writer.record(&TraceEvent::ModelCall {
                step,
                duration_ms,
                input_tokens,
                output_tokens,
                finish_reason: finish_reason(&reply.finish_reason),
                request_hash,
            });
        });
    }

    fn tool_call_started(&self, call: &CallId, name: &str, arguments: &str) {
        self.output.tool_call_started(call, name, arguments);
        if let Ok(mut state) = self.state.lock() {
            state
                .args
                .insert(call.as_str().to_string(), hash_text(arguments));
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
        self.output
            .tool_call_finished(call, name, arguments, outcome, duration_ms);
        // 优先用开始时记下的参数 hash：两次回调收到的参数理论上可能不一致，
        // trace 要记录的是调用发起时那一份。
        let args_hash = self
            .state
            .lock()
            .ok()
            .and_then(|state| state.args.get(call.as_str()).cloned())
            .unwrap_or_else(|| hash_text(arguments));
        self.with_trace(|writer| {
            let _ = writer.record(&TraceEvent::ToolCall {
                call_id: call.as_str().to_string(),
                name: name.to_string(),
                duration_ms,
                is_error: outcome.is_error,
                args_hash,
            });
        });
    }

    fn run_finished(&self, status: RunStatus, text: &str) {
        self.output.run_finished(status, text);
        let (run_id, wall_ms) = self
            .state
            .lock()
            .ok()
            .map(|state| {
                (
                    state.run_id.clone().unwrap_or_default(),
                    state
                        .started
                        .map(|started| started.elapsed().as_millis() as u64)
                        .unwrap_or(0),
                )
            })
            .unwrap_or_default();
        // 没有 run_id 说明 run_started 没能建出 trace，整轮都没记过，usage 也不写。
        self.with_trace(|writer| {
            let _ = writer.record(&TraceEvent::RunFinished {
                status: status_name(status).to_string(),
                wall_ms,
            });
        });
        if run_id.is_empty() {
            return;
        }
        let input_tokens = self.input_tokens.load(Ordering::Relaxed);
        let output_tokens = self.output_tokens.load(Ordering::Relaxed);
        let cost = self.price.cost(&self.model, input_tokens, output_tokens);
        let record = UsageRecord {
            run_id,
            session_id: self.session_id.clone(),
            ts: now_ms(),
            provider: self.provider.clone(),
            model: self.model.clone(),
            input_tokens,
            output_tokens,
            cost_usd: cost.unwrap_or(0.0),
            priced: cost.is_some(),
            parent_session_id: self.parent_session_id.clone(),
        };
        if let Err(err) = append_usage(&self.usage_dir, &record) {
            tracing::warn!(%err, "cannot append usage record");
        }
    }
}

fn request_hash(plan: &ContextPlan) -> String {
    // 只拼系统提示、消息与工具名做 hash，绝不落原文：trace 里不能出现 prompt。
    let mut text = String::new();
    if let Some(system) = plan.system.as_deref() {
        text.push_str(system);
        text.push('\n');
    }
    for message in &plan.messages {
        text.push_str(&serde_json::to_string(message).unwrap_or_default());
        text.push('\n');
    }
    for tool in &plan.tools {
        text.push_str(&tool.name);
        text.push('\n');
    }
    hash_text(&text)
}

fn finish_reason(reason: &drust_session::FinishReason) -> String {
    match reason {
        drust_session::FinishReason::Stop => "stop",
        drust_session::FinishReason::ToolCalls => "tool_calls",
        drust_session::FinishReason::Length => "length",
        drust_session::FinishReason::Error => "error",
        drust_session::FinishReason::Aborted => "aborted",
        drust_session::FinishReason::ContentFilter => "content_filter",
    }
    .to_string()
}

fn status_name(status: RunStatus) -> &'static str {
    match status {
        RunStatus::Running => "running",
        RunStatus::Completed => "completed",
        RunStatus::Failed => "failed",
        RunStatus::Cancelled => "cancelled",
    }
}

/// telemetry 行的配置：只允许覆盖输出模式。
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TelemetryRowConfig {
    /// 覆盖 [`RuntimeConfig::output`] 的输出模式。
    #[serde(default)]
    pub(crate) output: Option<OutputMode>,
}

/// 按配置、生效模型信息与会话句柄构造统一 hooks：内置遥测在前，调用方 observer 在后。
pub(crate) fn build_service(
    config: &RuntimeConfig,
    mode: OutputMode,
    model_info: &ModelInfoService,
    session_id: &str,
) -> TelemetryService {
    // 内置遥测排在前、调用方 observer 排在后，保证 UI 在终端输出之后收到事件。
    let price = price_table(config, &model_info.model);
    let telemetry = TelemetryHooks::new(
        OutputHooks::new(mode),
        &config.data_dir,
        session_id.to_string(),
        model_info.provider_label.clone(),
        model_info.model.clone(),
    )
    .with_price(price);
    let mut sinks: Vec<Arc<dyn RunHooks>> = vec![Arc::new(telemetry)];
    if let Some(observer) = config.observer.clone() {
        sinks.push(observer);
    }
    TelemetryService(Arc::new(FanoutHooks::new(sinks)))
}

/// 子会话的 hooks 工厂：与父会话同一份账本，按父会话归因。
pub(crate) fn subagent_hooks(
    config: &RuntimeConfig,
    model_info: &ModelInfoService,
    parent: &str,
) -> drust_team::HooksFactory {
    let data_dir = config.data_dir.clone();
    let mode = config.output;
    let provider = model_info.provider_label.clone();
    let model = model_info.model.clone();
    let parent = parent.to_string();
    let price = price_table(config, &model);
    Arc::new(move |child: &SessionId| {
        let hooks = TelemetryHooks::new(
            OutputHooks::new(mode),
            &data_dir,
            child.to_string(),
            provider.clone(),
            model.clone(),
        )
        .with_price(price.clone())
        .with_parent_session(parent.clone());
        Arc::new(hooks) as Arc<dyn RunHooks>
    })
}

/// 价目表：内置表，再用配置里的单价覆盖当前模型的单价。
pub(crate) fn price_table(config: &RuntimeConfig, model: &str) -> PriceTable {
    // 只在显式覆盖单价时改写当前模型这一项；其余模型继续用内置价目表。
    let mut table = drust_telemetry::builtin();
    let builtin = table.lookup(model);
    if config.price_input.is_some() || config.price_output.is_some() {
        let input = config
            .price_input
            .or_else(|| builtin.as_ref().map(|price| price.input_per_million))
            .unwrap_or(0.0);
        let output = config
            .price_output
            .or_else(|| builtin.as_ref().map(|price| price.output_per_million))
            .unwrap_or(0.0);
        table.insert(
            model,
            drust_telemetry::Price {
                input_per_million: input,
                output_per_million: output,
            },
        );
    }
    table
}
