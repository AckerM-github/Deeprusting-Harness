//! 循环内拦截链：唯一能改变循环行为的扩展机制。
//!
//! 本模块定义四个固定拦截点 `pre_step` / `before_request` / `tool_pre` /
//! `tool_post`、统一返回 [`Decision`] 的 [`Interceptor`] 接口，以及按依赖稳定
//! 排序的不可变链 [`InterceptorChain`]。它不观察流式事件、不写日志：修改与拒绝
//! 的审计事件由循环在调用链之后写成 `interceptor.applied` / `interceptor.denied`。
//! 观察仍归 `RunHooks`，广播与既有工具否决仍归 `EventBus`。
//!
//! 关键不变量：拦截器串行执行，`Deny` 短路；拦截器返回的错误与 panic 都显式转成
//! 拒绝；链只在每轮 run 开始时从 [`InterceptorRegistry`] 快照一次，回合中途的增删
//! 不生效。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex, MutexGuard};

use drust_core::{CallId, Message};
use drust_llm::ModelRequest;
use drust_tools::ToolEffect;
use thiserror::Error;

use crate::executor::ToolRun;

/// 拦截器未给决策码时使用的稳定码。
pub const INTERCEPTOR_DENIED_CODE: &str = "interceptor_denied";
/// 拦截器返回错误时写进拒绝的稳定码。
pub const INTERCEPTOR_ERROR_CODE: &str = "interceptor_error";
/// 拦截器 panic 时写进拒绝的稳定码。
pub const INTERCEPTOR_PANIC_CODE: &str = "interceptor_panicked";

/// 固定拦截点；不提供动态 waterfall，也不接受运行期新增的拦截点。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InterceptPoint {
    /// 每个 step 的最终请求发出之前，拿当前消息上下文与步骤序号。
    PreStep,
    /// 最终模型请求发出之前，拿 system、tools 与请求参数。
    BeforeRequest,
    /// 工具调用参数定稿（写 `tool.call`/checkpoint）之前。
    ToolPre,
    /// 工具执行之后、写 `tool.result` 之前。
    ToolPost,
}

impl InterceptPoint {
    /// 写进审计事件与日志的稳定名字。
    pub fn as_str(self) -> &'static str {
        match self {
            InterceptPoint::PreStep => "pre_step",
            InterceptPoint::BeforeRequest => "before_request",
            InterceptPoint::ToolPre => "tool_pre",
            InterceptPoint::ToolPost => "tool_post",
        }
    }
}

/// 一个拦截点的决定：放行（带最终值）或拒绝。
#[derive(Debug, Clone, PartialEq)]
pub enum Decision<T> {
    /// 放行，继续使用给定的值（可以是原值，也可以是拦截器修改后的值）。
    Continue(T),
    /// 拒绝本次操作并短路后续拦截器。
    Deny {
        /// 稳定的机器可读决策码；为空时链补 [`INTERCEPTOR_DENIED_CODE`]。
        code: String,
        /// 给模型与审计事件看的原因摘要。
        message: String,
    },
}

/// 拦截器执行失败或拦截链无法建立的原因。
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum InterceptorError {
    /// 拦截器自身返回了错误；链会把它显式转成拒绝，不会静默跳过。
    #[error("{0}")]
    Failed(String),
    /// 拦截链快照无效：重名、未知依赖或依赖环。
    #[error("interceptor chain is invalid: {0}")]
    Invalid(String),
}

impl InterceptorError {
    /// 用一段说明构造执行失败。
    pub fn failed(message: impl Into<String>) -> Self {
        Self::Failed(message.into())
    }
}

/// 循环内拦截器：在固定拦截点读写上下文或拒绝操作。
///
/// 所有方法都有直通默认实现；拦截器通常只实现真正关心的点。实现必须是同步的：
/// 链在循环里串行调用，不做异步等待，也不应阻塞执行线程。返回错误或 panic 都会
/// 被链显式转成拒绝（[`INTERCEPTOR_ERROR_CODE`] / [`INTERCEPTOR_PANIC_CODE`]）。
pub trait Interceptor: Send + Sync {
    /// 拦截器的稳定 id；写进审计事件，并在链内唯一。
    fn id(&self) -> &str;

    /// 必须排在哪些拦截器 id 之后；链按它做稳定拓扑排序，未知依赖在快照时报错。
    fn after(&self) -> &[&str] {
        &[]
    }

    /// `pre_step`：最终请求发出前读写消息上下文；返回修改后的上下文或拒绝。
    ///
    /// # Errors
    ///
    /// 返回 [`InterceptorError`] 时链把这次操作显式转成拒绝。
    fn pre_step(
        &self,
        ctx: StepContext,
    ) -> std::result::Result<Decision<StepContext>, InterceptorError> {
        Ok(Decision::Continue(ctx))
    }

    /// `before_request`：最终请求发出前读写 system、tools 与请求参数。
    ///
    /// # Errors
    ///
    /// 返回 [`InterceptorError`] 时链把这次操作显式转成拒绝。
    fn before_request(
        &self,
        ctx: RequestContext,
    ) -> std::result::Result<Decision<RequestContext>, InterceptorError> {
        Ok(Decision::Continue(ctx))
    }

    /// `tool_pre`：工具调用参数定稿前校验、规范化或改写参数。
    ///
    /// # Errors
    ///
    /// 返回 [`InterceptorError`] 时链把这次调用显式转成拒绝。
    fn tool_pre(
        &self,
        ctx: ToolPreContext,
    ) -> std::result::Result<Decision<ToolPreContext>, InterceptorError> {
        Ok(Decision::Continue(ctx))
    }

    /// `tool_post`：写 `tool.result` 前改写/脱敏正文或标记失败。
    ///
    /// 只能改正文、失败标记与错误码；`effects` 由工具产生，链按原样保留。
    ///
    /// # Errors
    ///
    /// 返回 [`InterceptorError`] 时链把这次结果显式转成失败。
    fn tool_post(
        &self,
        ctx: ToolPostContext,
    ) -> std::result::Result<Decision<ToolPostContext>, InterceptorError> {
        Ok(Decision::Continue(ctx))
    }
}

/// `pre_step` 的上下文：当前 step 序号与将要发送的消息。
#[derive(Debug, Clone, PartialEq)]
pub struct StepContext {
    step: u32,
    /// 当前消息上下文；拦截器可注入、裁剪或改写（只影响本次请求，不写日志）。
    pub messages: Vec<Message>,
}

impl StepContext {
    /// 从 0 开始的 step 序号，与 `RunHooks::step_started` 一致。
    pub fn step(&self) -> u32 {
        self.step
    }

    fn changed_fields(&self, next: &Self) -> Vec<&'static str> {
        if self.messages == next.messages {
            Vec::new()
        } else {
            vec!["messages"]
        }
    }
}

/// `before_request` 的上下文：当前 step 序号与最终模型请求。
#[derive(Debug, Clone, PartialEq)]
pub struct RequestContext {
    step: u32,
    /// 即将发出的请求；可修改 system、tools、消息与采样参数。
    pub request: ModelRequest,
}

impl RequestContext {
    /// 从 0 开始的 step 序号，与 `RunHooks::step_started` 一致。
    pub fn step(&self) -> u32 {
        self.step
    }

    fn changed_fields(&self, next: &Self) -> Vec<&'static str> {
        let before = &self.request;
        let after = &next.request;
        let mut fields = Vec::new();
        if before.model != after.model {
            fields.push("model");
        }
        if before.system != after.system {
            fields.push("system");
        }
        if before.messages != after.messages {
            fields.push("messages");
        }
        if before.tools != after.tools {
            fields.push("tools");
        }
        if before.temperature != after.temperature {
            fields.push("temperature");
        }
        if before.max_tokens != after.max_tokens {
            fields.push("max_tokens");
        }
        fields
    }
}

/// `tool_pre` 的上下文：一次工具调用的身份与可定稿的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPreContext {
    step: u32,
    call_id: CallId,
    tool: String,
    /// 模型产出的原始 JSON 参数字符串；拦截器可校验、规范化或改写。
    pub arguments: String,
}

impl ToolPreContext {
    /// 从 0 开始的 step 序号。
    pub fn step(&self) -> u32 {
        self.step
    }

    /// 循环为这次调用分配的 call id。
    pub fn call_id(&self) -> &CallId {
        &self.call_id
    }

    /// 工具名（只读：改名会绕开审批与工具表语义，链不允许）。
    pub fn tool(&self) -> &str {
        &self.tool
    }

    fn changed_fields(&self, next: &Self) -> Vec<&'static str> {
        if self.arguments == next.arguments {
            Vec::new()
        } else {
            vec!["arguments"]
        }
    }
}

/// `tool_post` 的上下文：一次工具执行的结果与可改写的输出字段。
///
/// `effects` 是工具产生的副作用事实，拦截器只能观察；循环以工具产出的 effects
/// 为准，拦截器不能增删。
#[derive(Debug, Clone)]
pub struct ToolPostContext {
    step: u32,
    call_id: CallId,
    tool: String,
    arguments: String,
    effects: Vec<ToolEffect>,
    duration_ms: u64,
    /// 模型将看到的正文；拦截器可改写或脱敏。
    pub content: String,
    /// 为真表示最终结果按失败记录；拦截器可标记失败。
    pub is_error: bool,
    /// 失败时的稳定错误码；拦截器可调整。
    pub error_code: Option<String>,
}

impl ToolPostContext {
    /// 从 0 开始的 step 序号。
    pub fn step(&self) -> u32 {
        self.step
    }

    /// 循环为这次调用分配的 call id。
    pub fn call_id(&self) -> &CallId {
        &self.call_id
    }

    /// 工具名。
    pub fn tool(&self) -> &str {
        &self.tool
    }

    /// 定稿后实际执行的 JSON 参数。
    pub fn arguments(&self) -> &str {
        &self.arguments
    }

    /// 工具产生的副作用事实（只读）。
    pub fn effects(&self) -> &[ToolEffect] {
        &self.effects
    }

    /// 工具执行的挂钟耗时，单位毫秒。
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    fn changed_fields(&self, next: &Self) -> Vec<&'static str> {
        let mut fields = Vec::new();
        if self.content != next.content {
            fields.push("content");
        }
        if self.is_error != next.is_error {
            fields.push("is_error");
        }
        if self.error_code != next.error_code {
            fields.push("error_code");
        }
        fields
    }
}

/// `tool_post` 的最终结果；`effects` 原样来自工具。
#[derive(Debug, Clone)]
pub struct ToolPostValue {
    /// 最终正文。
    pub content: String,
    /// 最终是否失败。
    pub is_error: bool,
    /// 最终错误码。
    pub error_code: Option<String>,
    /// 工具产生的副作用事实。
    pub effects: Vec<ToolEffect>,
}

/// 一个拦截器修改了值的审计记录；只记字段名，不记字段值。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedChange {
    /// 做出修改的拦截器 id。
    pub plugin_id: String,
    /// 拦截点。
    pub point: InterceptPoint,
    /// 被修改的字段名，按稳定顺序排列。
    pub fields: Vec<&'static str>,
}

/// 一个拦截点的拒绝；拦截器返回错误或 panic 也显式转换成它。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InterceptorDenial {
    /// 拒绝或出错的拦截器 id。
    pub plugin_id: String,
    /// 拦截点。
    pub point: InterceptPoint,
    /// 稳定决策码。
    pub code: String,
    /// 原因（给模型与审计事件；审计事件再截成摘要）。
    pub message: String,
}

/// 拦截链在一个拦截点的结果。
#[derive(Debug, Clone)]
pub struct InterceptOutcome<T> {
    /// 放行时的最终值；被拒绝时是拒绝发生前的值。
    pub value: T,
    /// 按执行顺序记录的修改；没有修改时为空。
    pub applied: Vec<AppliedChange>,
    /// 第一个拒绝；出现后不再执行后续拦截器。
    pub denied: Option<InterceptorDenial>,
}

/// 一次 run 开头快照出的不可变拦截链；按依赖顺序稳定排序。
#[derive(Clone, Default)]
pub struct InterceptorChain {
    entries: Vec<Arc<dyn Interceptor>>,
}

impl std::fmt::Debug for InterceptorChain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterceptorChain")
            .field("ids", &self.ids())
            .finish()
    }
}

impl InterceptorChain {
    /// 没有任何拦截器的空链：所有拦截点直通。
    pub fn empty() -> Self {
        Self::default()
    }

    /// 链里的拦截器数量。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 没有拦截器时为真。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 有序的拦截器 id，用于诊断与测试。
    pub fn ids(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|interceptor| interceptor.id().to_string())
            .collect()
    }

    /// 运行 `pre_step` 拦截链，返回最终消息上下文。
    ///
    /// 被拒绝时 `value` 是拒绝发生前的消息；调用方应按拒绝处理，不再发请求。
    pub fn pre_step(&self, step: u32, messages: Vec<Message>) -> InterceptOutcome<Vec<Message>> {
        let point = InterceptPoint::PreStep;
        let mut ctx = StepContext { step, messages };
        let mut applied = Vec::new();
        for interceptor in &self.entries {
            let id = interceptor.id().to_string();
            let decision = match decide(&id, point, || interceptor.pre_step(ctx.clone())) {
                Ok(decision) => decision,
                Err(denial) => {
                    return InterceptOutcome {
                        value: ctx.messages,
                        applied,
                        denied: Some(denial),
                    }
                }
            };
            match decision {
                Decision::Continue(next) => {
                    let fields = ctx.changed_fields(&next);
                    if !fields.is_empty() {
                        applied.push(AppliedChange {
                            plugin_id: id,
                            point,
                            fields,
                        });
                    }
                    ctx = next;
                }
                Decision::Deny { code, message } => {
                    return InterceptOutcome {
                        value: ctx.messages,
                        applied,
                        denied: Some(denial_of(&id, point, code, message)),
                    }
                }
            }
        }
        InterceptOutcome {
            value: ctx.messages,
            applied,
            denied: None,
        }
    }

    /// 运行 `before_request` 拦截链，返回最终模型请求。
    ///
    /// 被拒绝时 `value` 是拒绝发生前的请求；调用方应按拒绝处理，不再发请求。
    pub fn before_request(
        &self,
        step: u32,
        request: ModelRequest,
    ) -> InterceptOutcome<ModelRequest> {
        let point = InterceptPoint::BeforeRequest;
        let mut ctx = RequestContext { step, request };
        let mut applied = Vec::new();
        for interceptor in &self.entries {
            let id = interceptor.id().to_string();
            let decision = match decide(&id, point, || interceptor.before_request(ctx.clone())) {
                Ok(decision) => decision,
                Err(denial) => {
                    return InterceptOutcome {
                        value: ctx.request,
                        applied,
                        denied: Some(denial),
                    }
                }
            };
            match decision {
                Decision::Continue(next) => {
                    let fields = ctx.changed_fields(&next);
                    if !fields.is_empty() {
                        applied.push(AppliedChange {
                            plugin_id: id,
                            point,
                            fields,
                        });
                    }
                    ctx = next;
                }
                Decision::Deny { code, message } => {
                    return InterceptOutcome {
                        value: ctx.request,
                        applied,
                        denied: Some(denial_of(&id, point, code, message)),
                    }
                }
            }
        }
        InterceptOutcome {
            value: ctx.request,
            applied,
            denied: None,
        }
    }

    /// 运行 `tool_pre` 拦截链，返回定稿后的 JSON 参数。
    ///
    /// 被拒绝时 `value` 是拒绝发生前的参数（可能已被更早的拦截器规范化）；调用方
    /// 宣告这次调用时仍使用它，但绝不执行。
    pub fn tool_pre(
        &self,
        step: u32,
        call_id: CallId,
        tool: &str,
        arguments: String,
    ) -> InterceptOutcome<String> {
        let point = InterceptPoint::ToolPre;
        let mut ctx = ToolPreContext {
            step,
            call_id,
            tool: tool.to_string(),
            arguments,
        };
        let mut applied = Vec::new();
        for interceptor in &self.entries {
            let id = interceptor.id().to_string();
            let decision = match decide(&id, point, || interceptor.tool_pre(ctx.clone())) {
                Ok(decision) => decision,
                Err(denial) => {
                    return InterceptOutcome {
                        value: ctx.arguments,
                        applied,
                        denied: Some(denial),
                    }
                }
            };
            match decision {
                Decision::Continue(next) => {
                    let fields = ctx.changed_fields(&next);
                    if !fields.is_empty() {
                        applied.push(AppliedChange {
                            plugin_id: id,
                            point,
                            fields,
                        });
                    }
                    ctx = next;
                }
                Decision::Deny { code, message } => {
                    return InterceptOutcome {
                        value: ctx.arguments,
                        applied,
                        denied: Some(denial_of(&id, point, code, message)),
                    }
                }
            }
        }
        InterceptOutcome {
            value: ctx.arguments,
            applied,
            denied: None,
        }
    }

    /// 运行 `tool_post` 拦截链，返回模型最终看到的结果。
    ///
    /// 被拒绝时 `value` 仍是拒绝发生前的结果（含原样的 `effects`）；调用方应按
    /// 拒绝把正文与错误码改写成失败。
    pub fn tool_post(
        &self,
        step: u32,
        call_id: CallId,
        tool: &str,
        arguments: &str,
        run: ToolRun,
    ) -> InterceptOutcome<ToolPostValue> {
        let point = InterceptPoint::ToolPost;
        let ToolRun {
            outcome,
            error_code,
            duration_ms,
        } = run;
        let mut ctx = ToolPostContext {
            step,
            call_id,
            tool: tool.to_string(),
            arguments: arguments.to_string(),
            effects: outcome.effects,
            duration_ms,
            content: outcome.content,
            is_error: outcome.is_error,
            error_code,
        };
        let mut applied = Vec::new();
        for interceptor in &self.entries {
            let id = interceptor.id().to_string();
            let decision = match decide(&id, point, || interceptor.tool_post(ctx.clone())) {
                Ok(decision) => decision,
                Err(denial) => return finish_tool_post(ctx, applied, Some(denial)),
            };
            match decision {
                Decision::Continue(next) => {
                    let fields = ctx.changed_fields(&next);
                    if !fields.is_empty() {
                        applied.push(AppliedChange {
                            plugin_id: id,
                            point,
                            fields,
                        });
                    }
                    ctx = next;
                }
                Decision::Deny { code, message } => {
                    return finish_tool_post(
                        ctx,
                        applied,
                        Some(denial_of(&id, point, code, message)),
                    )
                }
            }
        }
        finish_tool_post(ctx, applied, None)
    }
}

/// 把 `tool_post` 的上下文收成最终值；`effects` 原样保留。
fn finish_tool_post(
    ctx: ToolPostContext,
    applied: Vec<AppliedChange>,
    denied: Option<InterceptorDenial>,
) -> InterceptOutcome<ToolPostValue> {
    let value = ToolPostValue {
        content: ctx.content,
        is_error: ctx.is_error,
        error_code: ctx.error_code,
        effects: ctx.effects,
    };
    InterceptOutcome {
        value,
        applied,
        denied,
    }
}

/// 调用一个拦截器方法，把返回的错误与 panic 都显式转成拒绝。
fn decide<T>(
    plugin_id: &str,
    point: InterceptPoint,
    call: impl FnOnce() -> std::result::Result<Decision<T>, InterceptorError>,
) -> std::result::Result<Decision<T>, InterceptorDenial> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(call)) {
        Ok(Ok(decision)) => Ok(decision),
        Ok(Err(err)) => {
            let message = err.to_string();
            Err(InterceptorDenial {
                plugin_id: plugin_id.to_string(),
                point,
                code: INTERCEPTOR_ERROR_CODE.to_string(),
                message: if message.trim().is_empty() {
                    format!("interceptor `{plugin_id}` failed")
                } else {
                    message
                },
            })
        }
        Err(_) => {
            tracing::warn!(
                plugin = plugin_id,
                point = point.as_str(),
                "an interceptor panicked; turning it into an explicit denial"
            );
            Err(InterceptorDenial {
                plugin_id: plugin_id.to_string(),
                point,
                code: INTERCEPTOR_PANIC_CODE.to_string(),
                message: format!("interceptor `{plugin_id}` panicked"),
            })
        }
    }
}

/// 把 `Decision::Deny` 归一成稳定的拒绝结构：空码/空原因有兜底。
fn denial_of(
    plugin_id: &str,
    point: InterceptPoint,
    code: String,
    message: String,
) -> InterceptorDenial {
    let code = code.trim();
    let message = message.trim();
    InterceptorDenial {
        plugin_id: plugin_id.to_string(),
        point,
        code: if code.is_empty() {
            INTERCEPTOR_DENIED_CODE.to_string()
        } else {
            code.to_string()
        },
        message: if message.is_empty() {
            format!("denied by interceptor `{plugin_id}`")
        } else {
            message.to_string()
        },
    }
}

/// 拦截器注册表：装配期填好（也可在运行期增删），每轮 run 开头快照成链。
#[derive(Default)]
pub struct InterceptorRegistry {
    entries: Mutex<Vec<Arc<dyn Interceptor>>>,
}

impl std::fmt::Debug for InterceptorRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InterceptorRegistry")
            .field("ids", &self.ids())
            .finish()
    }
}

impl InterceptorRegistry {
    /// 空注册表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个拦截器；同 id 已存在时返回错误而不是覆盖。
    ///
    /// # Errors
    ///
    /// 已有同 id 的拦截器或注册表锁不可用时返回 [`InterceptorError::Invalid`]。
    pub fn register(&self, interceptor: Arc<dyn Interceptor>) -> Result<(), InterceptorError> {
        let id = interceptor.id();
        let mut entries = self.lock()?;
        if entries.iter().any(|existing| existing.id() == id) {
            return Err(InterceptorError::Invalid(format!(
                "duplicate interceptor id `{id}`"
            )));
        }
        entries.push(interceptor);
        Ok(())
    }

    /// 按 id 移除一个拦截器；返回是否真的移除了。
    ///
    /// 移除只影响下一次快照：正在跑的 run 持有的链不会改变。
    pub fn unregister(&self, id: &str) -> bool {
        let Ok(mut entries) = self.lock() else {
            return false;
        };
        let before = entries.len();
        entries.retain(|entry| entry.id() != id);
        entries.len() != before
    }

    /// 当前注册的拦截器 id，按注册顺序排列。
    pub fn ids(&self) -> Vec<String> {
        match self.lock() {
            Ok(entries) => entries.iter().map(|entry| entry.id().to_string()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// 快照成不可变链：校验重名/未知依赖/环，并按依赖稳定排序。
    ///
    /// 排序规则：没有依赖约束的拦截器保持注册顺序；`after()` 声明的依赖先于
    /// 依赖方执行。`Deny` 的短路与审计由链上的拦截点方法负责。
    ///
    /// # Errors
    ///
    /// 重名、依赖未知拦截器或依赖成环时返回 [`InterceptorError::Invalid`]。
    pub fn snapshot(&self) -> Result<InterceptorChain, InterceptorError> {
        let entries = self.lock()?;
        let mut ids = Vec::with_capacity(entries.len());
        let mut index_of: HashMap<&str, usize> = HashMap::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            let id = entry.id();
            if index_of.insert(id, index).is_some() {
                return Err(InterceptorError::Invalid(format!(
                    "duplicate interceptor id `{id}`"
                )));
            }
            ids.push(id.to_string());
        }
        let mut edges: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
        let mut indegree = vec![0usize; entries.len()];
        for (index, entry) in entries.iter().enumerate() {
            for dependency in entry.after() {
                let Some(&dep_index) = index_of.get(dependency) else {
                    return Err(InterceptorError::Invalid(format!(
                        "interceptor `{}` must run after unknown interceptor `{dependency}`",
                        ids[index]
                    )));
                };
                if dep_index == index {
                    return Err(InterceptorError::Invalid(format!(
                        "interceptor `{}` must run after itself",
                        ids[index]
                    )));
                }
                // 同一条依赖写两遍只算一条边，避免入度虚高。
                if edges[dep_index].contains(&index) {
                    continue;
                }
                edges[dep_index].push(index);
                indegree[index] += 1;
            }
        }
        // BTreeSet 按注册下标取最小者，保证无依赖约束时保持注册顺序。
        let mut ready: BTreeSet<usize> = indegree
            .iter()
            .enumerate()
            .filter(|(_, degree)| **degree == 0)
            .map(|(index, _)| index)
            .collect();
        let mut order = Vec::with_capacity(entries.len());
        while let Some(index) = ready.pop_first() {
            order.push(index);
            for &next in &edges[index] {
                indegree[next] -= 1;
                if indegree[next] == 0 {
                    ready.insert(next);
                }
            }
        }
        if order.len() != entries.len() {
            let cycle: Vec<&str> = ids
                .iter()
                .enumerate()
                .filter(|(index, _)| indegree[*index] > 0)
                .map(|(_, id)| id.as_str())
                .collect();
            return Err(InterceptorError::Invalid(format!(
                "dependency cycle among interceptors: {}",
                cycle.join(", ")
            )));
        }
        let mut ordered = Vec::with_capacity(entries.len());
        for index in order {
            ordered.push(Arc::clone(&entries[index]));
        }
        Ok(InterceptorChain { entries: ordered })
    }

    fn lock(&self) -> Result<MutexGuard<'_, Vec<Arc<dyn Interceptor>>>, InterceptorError> {
        self.entries.lock().map_err(|_| {
            InterceptorError::Invalid("the interceptor registry lock is poisoned".to_string())
        })
    }
}
