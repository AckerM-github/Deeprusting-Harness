//! 运行时本体：从 kernel 的服务表读出装配结果。

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use drust_agent::RunHooks;
use drust_kernel::{
    valid_plugin_id, Bundle, BundleEntry, FailureStage, Kernel, KernelError, Mounted, Plugin,
    PluginKind,
};
use drust_presets::HOST_PLUGIN_ID;
use drust_session::{EventIds, EventKind, McpServerData, SessionWriter};

use crate::config::{RuntimeConfig, RuntimeError};
use crate::factory::{BuildEnv, FactoryRegistry};
use crate::mcp::McpService;
use crate::plugin::{
    AgentService, ApprovalService, LlmService, PromptService, PruneService, SandboxService,
    ToolsService, APPROVAL_PLUGIN_ID, POLICY_PLUGIN_ID, PROVIDER_PLUGIN_ID, SANDBOX_PLUGIN_ID,
    SESSION_PLUGIN_ID, TOOLS_PLUGIN_ID,
};
use crate::projection::ProjectionService;
use crate::session::{SessionHandle, SessionService};
use crate::telemetry::TelemetryService;

/// 装配好的运行时（薄 facade）：持有 kernel 与本次装配的会话写入器。
///
/// 能力服务都留在 kernel 的服务表里，宿主用 [`Runtime::service`] 或
/// [`Runtime::require`] 按类型取用；不再把每个能力复制成 `Runtime` 的专用字段。
pub struct Runtime {
    /// 本次装配打开的会话写入器；由调用方通过 take_session_writer 取走。
    writer: Option<SessionWriter>,
    /// 装配后的内核：插件装载报告与配置 schema 都留在这里，供桌面插件页读取。
    kernel: Kernel,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Runtime")
            .field("applied", &self.kernel.applied())
            .field("writer", &self.writer.is_some())
            .field("kernel", &self.kernel)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// 从 kernel 的服务表构造运行时。
    ///
    /// 这里用 Kernel::get 而不是 ctx.require：装配结束时内核就该完整，缺服务
    /// 只可能是插件实现错误，所以按 MissingService 报错。
    ///
    /// SessionService 是必需服务：删掉 runtime-session 行时这里会明确报缺
    /// SessionService，而不是让调用方到更远的地方才失败。
    fn from_kernel(kernel: Kernel) -> Result<Self, RuntimeError> {
        require_service::<LlmService>(&kernel, "LlmService", PROVIDER_PLUGIN_ID)?;
        require_service::<ToolsService>(&kernel, "ToolsService", crate::plugin::TOOLS_PLUGIN_ID)?;
        require_service::<ApprovalService>(&kernel, "ApprovalService", APPROVAL_PLUGIN_ID)?;
        require_service::<SandboxService>(&kernel, "SandboxService", SANDBOX_PLUGIN_ID)?;
        require_service::<PruneService>(&kernel, "PruneService", POLICY_PLUGIN_ID)?;
        require_service::<PromptService>(
            &kernel,
            "PromptService",
            crate::plugin::PROMPT_PLUGIN_ID,
        )?;
        require_service::<SessionService>(&kernel, "SessionService", SESSION_PLUGIN_ID)?;
        let session_handle = kernel
            .get::<SessionHandle>()
            .ok_or(RuntimeError::MissingService {
                service: "SessionHandle",
                row: SESSION_PLUGIN_ID,
            })?;
        let mut writer = Some(
            session_handle
                .take_writer()
                .ok_or(RuntimeError::MissingSessionWriter)?,
        );
        require_service::<ProjectionService>(
            &kernel,
            "ProjectionService",
            crate::plugin::PROJECTION_PLUGIN_ID,
        )?;
        require_service::<AgentService>(&kernel, "AgentService", crate::plugin::AGENT_PLUGIN_ID)?;
        // MCP 的状态转换（starting/ready/failed/stopped）是会话事实：装配层拿到写入器后
        // 立刻补写这一批；之后增删/重连产生的转换留到下一次装配再落盘。
        if let (Some(writer), Some(mcp)) = (writer.as_mut(), kernel.get::<McpService>()) {
            let batch = mcp
                .0
                .take_transitions()
                .into_iter()
                .map(|change| {
                    (
                        EventIds::default(),
                        EventKind::McpServer(McpServerData {
                            server: change.server,
                            state: change.state.to_string(),
                            detail: change.detail,
                        }),
                    )
                })
                .collect::<Vec<_>>();
            if !batch.is_empty() {
                writer.append_batch(batch)?;
            }
        }
        Ok(Self { writer, kernel })
    }

    /// 统一遥测 hooks；删掉 runtime-telemetry 行后返回 None。
    pub fn hooks(&self) -> Option<Arc<dyn RunHooks>> {
        self.kernel
            .get::<TelemetryService>()
            .map(|telemetry| telemetry.hooks())
    }

    /// 装配期由 `runtime-mcp` 行连好的 MCP 宿主。
    ///
    /// 行存在但没有 `mcp.toml`（或 MCP 被关闭）时得到 server_count=0 的空宿主；
    /// 整行被删掉时返回 `None`——没有 MCP 能力，也不是空实现冒充。
    pub fn mcp_host(&self) -> Option<McpService> {
        self.kernel
            .get::<McpService>()
            .map(|service| (*service).clone())
    }

    /// 取走本次装配打开的会话写入器。
    ///
    /// 一次装配只有一个写入器，重复调用会报 MissingSessionWriter。
    pub fn take_session_writer(&mut self) -> Result<SessionWriter, RuntimeError> {
        self.writer.take().ok_or(RuntimeError::MissingSessionWriter)
    }

    /// 装配报告：哪些插件行生效、哪些失败、哪些可选依赖没找到。
    ///
    /// 非 critical 行失败只记在这里，运行时会继续跑；桌面插件页用它显示装载状态。
    pub fn build_report(&self) -> &drust_kernel::BuildReport {
        self.kernel.build_report()
    }

    /// 已应用插件（含内部 HostPlugin）的服务契约快照，按应用顺序。
    ///
    /// 每个条目给出插件 id 与它声明的 `provides` / `requires` /
    /// `optional_requires`；这是诊断入口，不改变运行期依赖解析。
    pub fn plugin_contracts(&self) -> Vec<drust_kernel::PluginContract> {
        self.kernel.plugin_contracts()
    }

    /// 按类型从本次装配的服务表读取一个服务，返回共享句柄。
    ///
    /// 这是给宿主与新消费方的类型化入口：不需要把每个能力都做成 `Runtime`
    /// 的专用字段；缺失返回 `None`，与 `Ctx::get`/`Kernel::get` 的语义一致。
    /// 返回值是 `Arc<T>`，不会跨 `await` 持锁。
    pub fn service<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.kernel.get::<T>()
    }

    /// 按类型读取必需服务；缺失时按 `MissingService { service, row }` 报错。
    ///
    /// 供宿主把「装配保证存在」的核心服务取出来用；可选能力用 [`Runtime::service`]。
    pub fn require<T: Send + Sync + 'static>(
        &self,
        service: &'static str,
        row: &'static str,
    ) -> Result<Arc<T>, RuntimeError> {
        self.kernel
            .get::<T>()
            .ok_or(RuntimeError::MissingService { service, row })
    }

    /// 每个插件行按执行顺序的配置 schema（工具行与 runtime 行；内部 HostPlugin 不在
    /// 此列）。runtime 行在装配期已被要求必须有 schema，因此正常情况下每一项都是
    /// Some；没有 schema 的自定义工具行才会是 None。
    pub fn plugin_schemas(&self) -> Vec<(&'static str, Option<serde_json::Value>)> {
        self.kernel
            .plugin_schemas()
            .into_iter()
            .filter(|(id, _)| *id != HOST_PLUGIN_ID)
            .collect()
    }

    /// 用内置能力层与选中的预设装配运行时。
    ///
    /// 非 standard 预设继承 `CORE_RUNTIME_ROWS` 里的最小 runtime 基线（provider/tools/
    /// approval/sandbox/policy/prompt/session/telemetry/agent/projection）；standard
    /// 额外包含可选能力行（team/goal/interceptors/workspace/ptc/mcp/schedule）。
    /// `preset` 字段的层可以追加/覆盖 runtime 行，或用 `inactive = true` 停用基线能力。
    /// 工具行同样来自选中预设。所有行都挂到同一个主 kernel 上。
    pub async fn build(config: &RuntimeConfig) -> Result<Runtime, RuntimeError> {
        let layers = layers_for_runtime(config)?;
        Self::assemble_with(config, &layers).await
    }

    /// 用调用方提供的 bundle 层装配运行时。
    ///
    /// 这是 build 的测试缝：删行、加行、换配置都不必真的动数据目录里的
    /// plugins.toml。
    pub async fn assemble_with(
        config: &RuntimeConfig,
        layers: &[Bundle],
    ) -> Result<Runtime, RuntimeError> {
        // 候选表可注入（测试/宿主注册新 provider）；默认候选的注册点在
        // drust-llm-catalog，runtime 本身不再认识具体厂商。
        let providers = config.provider_candidates();
        // 旧的分立策略行（runtime-asker 等）在进入 kernel 前迁移成合并后的
        // runtime-policy 行；标准/用户层都经过同一迁移，重复调用幂等。
        let normalized = drust_presets::normalize_legacy_layers(layers);
        let merged = Bundle::merged(&normalized)?;
        let inactive: Vec<String> = merged
            .plugins
            .iter()
            .filter(|row| row.inactive == Some(true))
            .map(|row| row.id.clone())
            .collect();
        let rows: Vec<&BundleEntry> = merged
            .plugins
            .iter()
            .filter(|row| row.inactive != Some(true))
            .collect();

        // 结构性必需行的预检：只检查行是否存在，不构造 provider/session；真正的
        // 构造与打开在插件 apply 中完成。这样删掉行时仍给出 MissingService 的
        // 稳定错误形状，而不是 kernel 的泛化 UnknownRequirement。
        if rows.iter().all(|row| row.plugin != PROVIDER_PLUGIN_ID) {
            return Err(RuntimeError::MissingService {
                service: "LlmService",
                row: PROVIDER_PLUGIN_ID,
            });
        }
        if rows.iter().all(|row| row.plugin != SESSION_PLUGIN_ID) {
            return Err(RuntimeError::MissingService {
                service: "SessionService",
                row: SESSION_PLUGIN_ID,
            });
        }
        let env = BuildEnv {
            config: config.clone(),
            providers,
        };

        let registry = FactoryRegistry::default_registry();
        let mut built: Vec<(&BundleEntry, Box<dyn Plugin>)> = Vec::with_capacity(rows.len());
        let mut factory_failures: Vec<(String, FailureStage, String)> = Vec::new();
        for row in rows {
            if !valid_plugin_id(&row.id) {
                let error = RuntimeError::Bundle(drust_kernel::BundleError::InvalidId {
                    id: row.id.clone(),
                });
                if row.critical {
                    return Err(error);
                }
                factory_failures.push((row.id.clone(), FailureStage::Factory, error.to_string()));
                continue;
            }
            let plugin: Box<dyn Plugin> = match row.kind {
                PluginKind::Runtime => {
                    let Some(factory) = registry.get(&row.plugin) else {
                        let error =
                            RuntimeError::Bundle(drust_kernel::BundleError::MissingFactory {
                                id: row.id.clone(),
                                plugin: row.plugin.clone(),
                            });
                        if row.critical {
                            return Err(error);
                        }
                        tracing::warn!(
                            id = %row.id,
                            plugin = %row.plugin,
                            "runtime plugin factory is unknown; skipping non-critical row"
                        );
                        factory_failures.push((
                            row.id.clone(),
                            FailureStage::Factory,
                            error.to_string(),
                        ));
                        continue;
                    };
                    match factory.build(&env, &row.config).await {
                        Ok(plugin) => plugin,
                        Err(error) => {
                            if row.critical {
                                return Err(error);
                            }
                            factory_failures.push((
                                row.id.clone(),
                                FailureStage::Factory,
                                error.to_string(),
                            ));
                            continue;
                        }
                    }
                }
                PluginKind::Tool => {
                    match drust_presets::build_tool_plugin(&row.plugin, &row.config) {
                        Ok(Some(plugin)) => plugin,
                        Ok(None) => {
                            let error =
                                RuntimeError::Bundle(drust_kernel::BundleError::MissingFactory {
                                    id: row.id.clone(),
                                    plugin: row.plugin.clone(),
                                });
                            if row.critical {
                                return Err(error);
                            }
                            tracing::warn!(
                                id = %row.id,
                                plugin = %row.plugin,
                                "tool plugin factory is unknown; skipping non-critical row"
                            );
                            factory_failures.push((
                                row.id.clone(),
                                FailureStage::Factory,
                                error.to_string(),
                            ));
                            continue;
                        }
                        Err(failure) => {
                            let error = locate_runtime_failure(config, failure);
                            if row.critical {
                                return Err(error);
                            }
                            factory_failures.push((
                                row.id.clone(),
                                FailureStage::Factory,
                                error.to_string(),
                            ));
                            continue;
                        }
                    }
                }
            };
            if plugin.id() != row.id {
                let error = RuntimeError::Bundle(drust_kernel::BundleError::IdMismatch {
                    declared: row.id.clone(),
                    actual: plugin.id().to_string(),
                });
                if row.critical {
                    return Err(error);
                }
                factory_failures.push((row.id.clone(), FailureStage::Factory, error.to_string()));
                continue;
            }
            // runtime 行必须能被插件页发现与校验：没有 schema 的 runtime 插件不允许。
            // 工具行的 schema 由工具行工厂决定；这里只约束 runtime 能力行。
            if row.kind == PluginKind::Runtime && plugin.schema().is_none() {
                let error = RuntimeError::MissingSchema {
                    plugin: row.id.clone(),
                };
                if row.critical {
                    return Err(error);
                }
                factory_failures.push((row.id.clone(), FailureStage::Factory, error.to_string()));
                continue;
            }
            built.push((row, plugin));
        }

        let static_ids: HashMap<&str, &'static str> = built
            .iter()
            .map(|(row, plugin)| (row.id.as_str(), plugin.id()))
            .collect();
        // 非 critical 行失败只记进报告并继续，critical 行失败则中止并回滚；
        // 这样删掉 runtime-telemetry 之类可选能力仍能起运行时。
        // 共享工具宿主必须先于工具行应用；工具行都通过 requires 显式依赖它。
        let mut builder = Kernel::builder()
            .fail_fast(false)
            .mount_critical(Mounted::bare(drust_presets::HostPlugin), true);
        for id in inactive {
            builder = builder.record_inactive(id);
        }
        for (id, stage, error) in factory_failures {
            builder = builder.record_failure(id, false, stage, error);
        }
        for (row, plugin) in built {
            builder = builder.mount_critical(
                Mounted {
                    plugin,
                    config: row.config.clone(),
                },
                row.critical,
            );
            for target in &row.before {
                match static_ids.get(target.as_str()) {
                    Some(id) => builder = builder.order_hint(id, ""),
                    None => {
                        let failure = drust_kernel::KernelError::UnknownOrderTarget {
                            plugin: row.id.clone(),
                            target: target.clone(),
                        };
                        return Err(locate_runtime_failure(config, failure));
                    }
                }
            }
            for target in &row.after {
                match static_ids.get(target.as_str()) {
                    Some(id) => builder = builder.order_hint("", id),
                    None => {
                        let failure = drust_kernel::KernelError::UnknownOrderTarget {
                            plugin: row.id.clone(),
                            target: target.clone(),
                        };
                        return Err(locate_runtime_failure(config, failure));
                    }
                }
            }
            // 工具行必须先于 runtime-tools 收口工具表（不论用户层把它们声明在
            // 哪一行；runtime-tools 缺失时它本来就会在依赖检查里报错）。
            if row.kind == PluginKind::Tool
                && row.id != TOOLS_PLUGIN_ID
                && static_ids.contains_key(TOOLS_PLUGIN_ID)
            {
                builder = builder.order_hint(TOOLS_PLUGIN_ID, "");
            }
        }
        let (kernel, _report) = builder.build_report();
        let kernel = kernel.map_err(|failure| map_kernel_failure(config, failure))?;
        Self::from_kernel(kernel)
    }
}

/// 装配运行时：读取 standard 能力层，异步构建插件，再交给 kernel 排序。
///
/// 保留这个名字是为了既有调用方与测试；新代码应直接用 Runtime::build。
pub async fn assemble(config: &RuntimeConfig) -> Result<Runtime, RuntimeError> {
    Runtime::build(config).await
}

/// 组装本次运行时使用的层：能力行始终来自 standard，工具行来自选中的预设。
///
/// 选择标准预设时直接使用 capability 层（含用户补丁）；选择其它预设时把
/// standard 里的 runtime 行与该预设里的 tool 行拼在一起，两个方向都保留用户
/// 层（`presets/<name>.toml` 与 `plugins.toml`）的补丁。
fn layers_for_runtime(config: &RuntimeConfig) -> Result<Vec<Bundle>, RuntimeError> {
    let capability = drust_presets::layers(Some(&config.data_dir), "standard")
        .map_err(|error| RuntimeError::Preset(error.to_string()))?;
    let selected = config.preset.as_deref().unwrap_or("standard");
    if selected == "standard" {
        return Ok(capability);
    }
    // 非 standard 预设：只继承 core runtime 基线（provider/tools/approval/sandbox/
    // policy/prompt/session/telemetry/agent/projection），不继承 standard 的可选能力行；
    // 选中预设的完整层（runtime 行 + tool 行 + 用户层）作为后层覆盖，因此预设既能
    // 追加/停用能力，也能补丁 runtime 行配置。minimal 因此只装 core runtime + 文件工具，
    // 而不是把 standard 的 team/goal/mcp/ptc/schedule/... 一起装出来。
    let selected_layers = drust_presets::layers(Some(&config.data_dir), selected)
        .map_err(|error| RuntimeError::Preset(error.to_string()))?;
    let runtime_layers = capability.into_iter().map(|layer| Bundle {
        plugins: layer
            .plugins
            .into_iter()
            .filter(|row| {
                row.kind == PluginKind::Runtime && CORE_RUNTIME_ROWS.contains(&row.id.as_str())
            })
            .collect(),
    });
    Ok(runtime_layers.chain(selected_layers).collect())
}

/// 非 standard 预设继承的最小 runtime 能力基线。
///
/// 这些行提供 agent loop 运转与观测必需/基础的服务；其余 runtime 行
/// （team/goal/interceptors/workspace/ptc/mcp/schedule）是 capability，仅在
/// standard 或显式在选中预设/用户层声明时装配。
const CORE_RUNTIME_ROWS: &[&str] = &[
    PROVIDER_PLUGIN_ID,
    TOOLS_PLUGIN_ID,
    APPROVAL_PLUGIN_ID,
    SANDBOX_PLUGIN_ID,
    POLICY_PLUGIN_ID,
    crate::plugin::PROMPT_PLUGIN_ID,
    SESSION_PLUGIN_ID,
    crate::plugin::TELEMETRY_PLUGIN_ID,
    crate::plugin::AGENT_PLUGIN_ID,
    crate::plugin::PROJECTION_PLUGIN_ID,
];

// 插件 apply 失败时，runtime 插件可能把原始 RuntimeError 作为 Apply 的 source
// 带出来（例如 session 打开失败）：优先还原它，避免丢失 UnknownSession/
// InvalidSessionId 等结构化错误；其余失败再按原有路径定位到预设行。
fn map_kernel_failure(config: &RuntimeConfig, failure: KernelError) -> RuntimeError {
    match failure {
        KernelError::Apply { id, source } => match source.downcast::<RuntimeError>() {
            Ok(error) => *error,
            Err(source) => locate_runtime_failure(config, KernelError::Apply { id, source }),
        },
        other => locate_runtime_failure(config, other),
    }
}

// from_kernel 的必需服务检查：装配结束时内核就该完整，缺服务只可能是插件实现
// 错误，按 MissingService 报出服务名与对应能力行。
fn require_service<T: Send + Sync + 'static>(
    kernel: &Kernel,
    service: &'static str,
    row: &'static str,
) -> Result<(), RuntimeError> {
    kernel
        .get::<T>()
        .map(|_| ())
        .ok_or(RuntimeError::MissingService { service, row })
}

// kernel 失败时尽量映射回用户层文件与行号；先按选中的预设找，再退回 standard。
fn locate_runtime_failure(
    config: &RuntimeConfig,
    failure: drust_kernel::KernelError,
) -> RuntimeError {
    let selected = config.preset.as_deref().unwrap_or("standard");
    let mut names = vec![selected];
    if selected != "standard" {
        names.push("standard");
    }
    for name in names {
        if let Some((path, line)) =
            drust_presets::locate_failure_in_layers(Some(&config.data_dir), name, &failure)
        {
            return RuntimeError::KernelAt {
                failure: Box::new(failure),
                path,
                line,
            };
        }
    }
    RuntimeError::Kernel(failure)
}
