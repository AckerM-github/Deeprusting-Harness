//! 运行时：把一次 agent 会话需要的所有能力，装配成一个都来自 kernel 的服务表。
//!
//! 这里是 headless 里原先那段手写装配的归宿。每一项能力都是一个
//! [`Plugin`]：
//!
//! - `runtime-provider`：提供 [`LlmService`]（provider 由调用方构造好后传进来）；
//! - `runtime-tools`：提供 [`ToolsService`]（preset / 内置 / MCP / subagent 工具）；
//! - `runtime-policy`：提供 [`PolicyService`]（审批、沙箱、提问、压缩、裁剪、自动标题）；
//! - `runtime-prompt`：提供 [`PromptService`]（系统提示与每轮上下文）。
//!
//! 插件之间的依赖用 `Plugin::requires` 声明：tools 依赖 provider，policy 依赖
//! tools，prompt 不依赖任何插件。依赖顺序由 kernel 的拓扑排序决定，所以
//! [`assemble`] 只做「挂载」这一件事，没有任何手写 if 分支。
//!
//! [`assemble`] 之所以是 async：MCP 的 stdio 传输在连接后仍会反复读写子进程，
//! 这些 I/O 必须在最终调用工具的同一个 tokio 运行时上驱动，因此连接只能发生在
//! 调用方的 async 上下文里。

mod config;
mod mcp;
mod plugin;
mod prompt;
mod runtime;
mod tz;

pub use config::{ApprovalMode, RuntimeConfig, RuntimeError, APPROVAL_TIMEOUT};
// provider 的声明式选择与注册表；embedder 直接构造 spec 交给 runtime。
pub use drust_llm::{ProviderRegistry, ProviderSpec};
/// 子会话 hooks 工厂的类型别名，供 embedder 构造 `RuntimeConfig` 时使用。
pub use drust_team::HooksFactory;
pub use plugin::{
    default_provider_registry, LlmService, PolicyPlugin, PolicyService, PromptPlugin,
    PromptService, ProviderPlugin, ToolsPlugin, ToolsService, POLICY_PLUGIN_ID, PROMPT_PLUGIN_ID,
    PROVIDER_PLUGIN_ID, TOOLS_PLUGIN_ID,
};
pub use prompt::DEFAULT_PERSONA;
pub use runtime::{assemble, Runtime};
