//! 运行时本体：从 kernel 的服务表读出装配结果。

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use drust_agent::{
    ApprovalPolicy, CompactionPolicy, PrunePolicy, RunHooks, SharedQuestionAsker, TitlePolicy,
};
use drust_kernel::{
    valid_plugin_id, Bundle, BundleEntry, Kernel, KernelError, Mounted, Plugin, PluginKind,
};
use drust_llm::LlmProvider;
use drust_presets::HOST_PLUGIN_ID;
use drust_sandbox::Sandbox;
use drust_schedule::ScheduleService;
use drust_session::{EventIds, EventKind, McpServerData, SessionWriter};
use drust_team::TeamService;
use drust_tools::Registry;

use crate::config::{RuntimeConfig, RuntimeError};
use crate::factory::{BuildEnv, FactoryRegistry};
use crate::goal::GoalService;
use crate::mcp::McpService;
use crate::plugin::{
    AgentService, ApprovalService, AskerService, AutoTitleService, CompactionService, LlmService,
    PromptService, PruneService, PtcService, SandboxService, ToolsService, AGENT_PLUGIN_ID,
    APPROVAL_PLUGIN_ID, PROVIDER_PLUGIN_ID, PRUNE_PLUGIN_ID, SANDBOX_PLUGIN_ID, SESSION_PLUGIN_ID,
    TOOLS_PLUGIN_ID,
};
use crate::projection::ProjectionService;
use crate::session::{SessionHandle, SessionService};
use crate::telemetry::TelemetryService;
use crate::workspace::WorkspaceService;

/// 装配好的运行时：headless 直接把它铺到 AgentLoop 上。
///
/// 除 agent 需要的字段外，这里还保留装配阶段得到的服务：会话、遥测、投影、
/// MCP。headless 不再自己构造其中任何一个，只按需取用。
pub struct Runtime {
    /// 装配好的 agent 循环；runtime-agent 行被删除时装配直接报缺服务。
    pub agent: AgentService,
    /// 当前 provider。
    pub provider: Arc<dyn LlmProvider>,
    /// 最终工具表。
    pub tools: Registry,
    /// 审批策略。
    pub approval: ApprovalPolicy,
    /// 沙箱；None 表示完全放行。
    pub sandbox: Option<Arc<dyn Sandbox>>,
    /// 提问通道。
    pub asker: Option<SharedQuestionAsker>,
    /// 压缩策略。
    pub compaction: Option<CompactionPolicy>,
    /// 工具结果裁剪策略。
    pub prune: PrunePolicy,
    /// 自动标题策略。
    pub auto_title: Option<TitlePolicy>,
    /// 系统提示。
    pub system: Option<String>,
    /// 每轮附加上下文。
    pub turn_context: Option<String>,
    /// 会话服务：打开、读取、折叠会话都走它。
    pub session: SessionService,
    /// 遥测服务；删掉 runtime-telemetry 行后为 None。
    pub telemetry: Option<TelemetryService>,
    /// 投影服务：把折叠后的会话渲染成结构化视图。
    pub projection: ProjectionService,
    /// MCP 服务：`runtime-mcp` 行拥有并提供的 host；删掉该行后为 `None`。
    pub mcp: Option<McpService>,
    /// 团队服务：runtime-team 行成功启用时存在；删行/关闭委派时为 None。
    pub team: Option<TeamService>,
    /// PTC 服务：删掉 runtime-ptc 行后为 None；行存在但关闭时 executor 为 None。
    pub ptc: Option<PtcService>,
    /// 工作区服务：runtime-workspace 行存在时提供 per-turn 快照入口；
    /// 删行后为 None（不产生 workspace.changed 事件）。
    pub workspace: Option<WorkspaceService>,
    /// 目标驱动服务；runtime-goal 行被删除时为 None（不自动续跑）。
    pub goal: Option<GoalService>,
    /// 调度服务：runtime-schedule 行提供时存在；删行后为 None（宿主据此不提供调度能力）。
    pub schedule: Option<ScheduleService>,
    /// 本次装配打开的会话写入器；由调用方通过 take_session_writer 取走。
    writer: Option<SessionWriter>,
    /// 装配后的内核：插件装载报告与配置 schema 都留在这里，供桌面插件页读取。
    kernel: Kernel,
}

impl fmt::Debug for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let approval = match &self.approval {
            ApprovalPolicy::Allow => "allow",
            ApprovalPolicy::Deny => "deny",
            ApprovalPolicy::Ask { .. } => "ask",
        };
        f.debug_struct("Runtime")
            .field("provider", &self.provider.name())
            .field("tools", &self.tools.names())
            .field("approval", &approval)
            .field(
                "sandbox",
                &self.sandbox.as_ref().map(|sandbox| sandbox.name()),
            )
            .field("asker", &self.asker.is_some())
            .field("compaction", &self.compaction)
            .field("prune", &self.prune)
            .field("auto_title", &self.auto_title)
            .field("system", &self.system.is_some())
            .field("turn_context", &self.turn_context.is_some())
            .field("session", &self.session)
            .field("telemetry", &self.telemetry.is_some())
            .field("projection", &self.projection)
            .field("mcp", &self.mcp.is_some())
            .field("team", &self.team.is_some())
            .field("ptc", &self.ptc.as_ref().map(PtcService::enabled))
            .field(
                "workspace",
                &self.workspace.as_ref().map(|service| service.is_enabled()),
            )
            .field("goal", &self.goal.is_some())
            .field("schedule", &self.schedule.is_some())
            .field("agent", &"<runtime-agent>")
            .field("writer", &self.writer.is_some())
            .field("kernel", &self.kernel)
            .finish()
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
        let llm = kernel
            .get::<LlmService>()
            .ok_or(RuntimeError::MissingService {
                service: "LlmService",
                row: PROVIDER_PLUGIN_ID,
            })?;
        let tools = kernel
            .get::<ToolsService>()
            .ok_or(RuntimeError::MissingService {
                service: "ToolsService",
                row: crate::plugin::TOOLS_PLUGIN_ID,
            })?;
        let approval = kernel
            .get::<ApprovalService>()
            .ok_or(RuntimeError::MissingService {
                service: "ApprovalService",
                row: APPROVAL_PLUGIN_ID,
            })?;
        let sandbox = kernel
            .get::<SandboxService>()
            .ok_or(RuntimeError::MissingService {
                service: "SandboxService",
                row: SANDBOX_PLUGIN_ID,
            })?;
        let prune = kernel
            .get::<PruneService>()
            .ok_or(RuntimeError::MissingService {
                service: "PruneService",
                row: PRUNE_PLUGIN_ID,
            })?;
        // 可缺省能力：行被删掉时按约定降级（无人可问 / 关闭压缩 / 关闭自动标题）。
        let asker = kernel.get::<AskerService>();
        let compaction = kernel.get::<CompactionService>();
        let auto_title = kernel.get::<AutoTitleService>();
        let prompt = kernel
            .get::<PromptService>()
            .ok_or(RuntimeError::MissingService {
                service: "PromptService",
                row: crate::plugin::PROMPT_PLUGIN_ID,
            })?;
        let session = kernel
            .get::<SessionService>()
            .ok_or(RuntimeError::MissingService {
                service: "SessionService",
                row: crate::plugin::SESSION_PLUGIN_ID,
            })?;
        let session_handle = kernel
            .get::<SessionHandle>()
            .ok_or(RuntimeError::MissingService {
                service: "SessionHandle",
                row: crate::plugin::SESSION_PLUGIN_ID,
            })?;
        let mut writer = Some(
            session_handle
                .take_writer()
                .ok_or(RuntimeError::MissingSessionWriter)?,
        );
        let projection = kernel
            .get::<ProjectionService>()
            .ok_or(RuntimeError::MissingService {
                service: "ProjectionService",
                row: crate::plugin::PROJECTION_PLUGIN_ID,
            })?;
        let telemetry = kernel.get::<TelemetryService>();
        let mcp = kernel.get::<McpService>();
        let team = kernel.get::<TeamService>();
        let ptc = kernel.get::<PtcService>();
        let workspace = kernel.get::<WorkspaceService>();
        let goal = kernel.get::<GoalService>();
        let schedule = kernel.get::<ScheduleService>();
        let agent = kernel
            .get::<AgentService>()
            .ok_or(RuntimeError::MissingService {
                service: "AgentService",
                row: AGENT_PLUGIN_ID,
            })?;
        // MCP 的状态转换（starting/ready/failed/stopped）是会话事实：装配层拿到写入器后
        // 立刻补写这一批；之后增删/重连产生的转换留到下一次装配再落盘。
        if let (Some(writer), Some(mcp)) = (writer.as_mut(), mcp.as_ref()) {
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
        Ok(Self {
            agent: (*agent).clone(),
            provider: llm.0.clone(),
            tools: tools.registry(),
            approval: approval.policy.clone(),
            sandbox: sandbox.sandbox.clone(),
            asker: asker.and_then(|service| service.asker.clone()),
            compaction: compaction.and_then(|service| service.policy),
            prune: prune.policy,
            auto_title: auto_title.and_then(|service| service.policy),
            system: prompt.system.clone(),
            turn_context: prompt.turn_context.clone(),
            session: (*session).clone(),
            telemetry: telemetry.map(|service| (*service).clone()),
            projection: (*projection).clone(),
            mcp: mcp.map(|service| (*service).clone()),
            team: team.map(|service| (*service).clone()),
            ptc: ptc.map(|service| (*service).clone()),
            workspace: workspace.map(|service| (*service).clone()),
            goal: goal.map(|service| (*service).clone()),
            schedule: schedule.map(|service| (*service).clone()),
            writer,
            kernel,
        })
    }

    /// 统一遥测 hooks；删掉 runtime-telemetry 行后返回 None。
    pub fn hooks(&self) -> Option<Arc<dyn RunHooks>> {
        self.telemetry.as_ref().map(|telemetry| telemetry.hooks())
    }

    /// 装配期由 `runtime-mcp` 行连好的 MCP 宿主。
    ///
    /// 行存在但没有 `mcp.toml`（或 MCP 被关闭）时得到 server_count=0 的空宿主；
    /// 整行被删掉时返回 `None`——没有 MCP 能力，也不是空实现冒充。
    pub fn mcp_host(&self) -> Option<McpService> {
        self.mcp.clone()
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
    /// 返回值是 `Arc<T>`，不会跨 `await` 持锁；现有专用字段在第一批保持兼容。
    pub fn service<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.kernel.get::<T>()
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

    /// 用内置能力层与选中的工具预设装配运行时。
    ///
    /// 能力行固定来自 `standard`（否则 minimal 之类没有 runtime 行会缺服务）；
    /// `preset` 字段决定工具行来自哪个内置预设（缺省 standard，`minimal` 只装
    /// 文件工具）。工具行与能力行都挂到同一个主 kernel 上。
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
        let merged = Bundle::merged(layers)?;
        let rows: Vec<&BundleEntry> = merged.plugins.iter().collect();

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
        for row in rows {
            if !valid_plugin_id(&row.id) {
                return Err(RuntimeError::Bundle(drust_kernel::BundleError::InvalidId {
                    id: row.id.clone(),
                }));
            }
            let plugin: Box<dyn Plugin> = match row.kind {
                PluginKind::Runtime => {
                    let Some(factory) = registry.get(&row.plugin) else {
                        if row.critical {
                            return Err(RuntimeError::Bundle(
                                drust_kernel::BundleError::MissingFactory {
                                    id: row.id.clone(),
                                    plugin: row.plugin.clone(),
                                },
                            ));
                        }
                        tracing::warn!(
                            id = %row.id,
                            plugin = %row.plugin,
                            "runtime plugin factory is unknown; skipping non-critical row"
                        );
                        continue;
                    };
                    factory.build(&env, &row.config).await?
                }
                PluginKind::Tool => {
                    match drust_presets::build_tool_plugin(&row.plugin, &row.config) {
                        Ok(Some(plugin)) => plugin,
                        Ok(None) => {
                            if row.critical {
                                return Err(RuntimeError::Bundle(
                                    drust_kernel::BundleError::MissingFactory {
                                        id: row.id.clone(),
                                        plugin: row.plugin.clone(),
                                    },
                                ));
                            }
                            tracing::warn!(
                                id = %row.id,
                                plugin = %row.plugin,
                                "tool plugin factory is unknown; skipping non-critical row"
                            );
                            continue;
                        }
                        Err(failure) => return Err(locate_runtime_failure(config, failure)),
                    }
                }
            };
            if plugin.id() != row.id {
                return Err(RuntimeError::Bundle(
                    drust_kernel::BundleError::IdMismatch {
                        declared: row.id.clone(),
                        actual: plugin.id().to_string(),
                    },
                ));
            }
            // runtime 行必须能被插件页发现与校验：没有 schema 的 runtime 插件不允许。
            // 工具行的 schema 由工具行工厂决定；这里只约束 runtime 能力行。
            if row.kind == PluginKind::Runtime && plugin.schema().is_none() {
                return Err(RuntimeError::MissingSchema {
                    plugin: row.id.clone(),
                });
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
    let tools = drust_presets::layers(Some(&config.data_dir), selected)
        .map_err(|error| RuntimeError::Preset(error.to_string()))?;
    let runtime_layers = capability.into_iter().map(|layer| Bundle {
        plugins: layer
            .plugins
            .into_iter()
            .filter(|row| row.kind == PluginKind::Runtime)
            .collect(),
    });
    let tool_layers = tools.into_iter().map(|layer| Bundle {
        plugins: layer
            .plugins
            .into_iter()
            .filter(|row| row.kind == PluginKind::Tool)
            .collect(),
    });
    Ok(runtime_layers.chain(tool_layers).collect())
}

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
