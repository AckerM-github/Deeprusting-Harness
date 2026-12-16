//! 内核与 bundle 组装的错误类型。

use thiserror::Error;

/// 插件/Capability 失败的构建阶段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureStage {
    /// 工厂构造/行级前置校验失败（插件实例尚未进入 apply）。
    Factory,
    /// 插件 apply 返回错误（含 apply 内的契约写入错误）。
    Apply,
    /// apply 成功后声明/实际服务集合不符（ProvidesMismatch）。
    Contract,
}

impl std::fmt::Display for FailureStage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Factory => "factory",
            Self::Apply => "apply",
            Self::Contract => "contract",
        })
    }
}

/// 装配或运行内核时可能出现的错误。
#[derive(Debug, Error)]
pub enum KernelError {
    /// 插件声明了没有任何插件提供的服务契约。
    #[error("plugin {plugin} requires unknown service {missing}")]
    UnknownRequirement {
        /// 提出该依赖的插件。
        plugin: String,
        /// 未被任何插件提供的服务名。
        missing: String,
    },
    /// 依赖图存在环。
    #[error("plugin dependency cycle through {0}")]
    Cycle(String),
    /// 两个条目的 id 相同。
    #[error("plugin {0} is mounted twice")]
    Duplicate(String),
    /// 多个插件声明提供同一个服务契约（按类型身份）。
    #[error("service {service} is provided by multiple plugins: {providers:?}")]
    DuplicateService {
        /// 冲突服务契约的可读名字。
        service: String,
        /// 声明提供该服务的插件 id。
        providers: Vec<String>,
    },
    /// 插件声明提供的服务与实际 `ctx.provide` 出来的集合不一致。
    #[error(
        "plugin {plugin} provides mismatch: missing [{missing:?}], unexpected [{unexpected:?}]"
    )]
    ProvidesMismatch {
        /// 声明/实际不一致的插件 id。
        plugin: String,
        /// 已声明但 apply 没有实际提供的服务名。
        missing: Vec<String>,
        /// apply 实际提供但没有声明的服务名。
        unexpected: Vec<String>,
    },
    /// 插件通过类型化通道提供了未在 `Plugin::provides` 声明的服务。
    #[error("plugin {plugin} provided undeclared service {service}")]
    UndeclaredProvide {
        /// 尝试写入服务的插件。
        plugin: String,
        /// 未声明的服务名。
        service: String,
    },
    /// 同一服务类型已被某个 owner 提供；内核不允许多写覆盖。
    #[error(
        "service {service} is already provided by {owner}; plugin {plugin} cannot provide it again"
    )]
    ServiceAlreadyProvided {
        /// 冲突服务名。
        service: String,
        /// 现有 owner（插件 id 或 `<direct>`）。
        owner: String,
        /// 尝试再次提供的插件 id。
        plugin: String,
    },
    /// 内核构建已完成、服务表已 seal，晚到写入被拒绝。
    #[error("service table is sealed; plugin {plugin} cannot provide {service}")]
    ServiceTableSealed {
        /// 尝试晚到写入的插件/上下文 id。
        plugin: String,
        /// 被拒绝的服务名。
        service: String,
    },
    /// 要热重载的插件没有在内核里应用过。
    #[error("plugin {id} is not applied")]
    UnknownPlugin {
        /// 未在内核里找到的插件 id。
        id: String,
    },
    /// 插件的 `apply` 失败。
    #[error("plugin {id} failed to apply: {source}")]
    Apply {
        /// 插件 id。
        id: String,
        /// 底层错误。
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// 插件请求了一个没人提供的服务。
    #[error("service {service} is not registered")]
    MissingService {
        /// 缺失服务的类型名。
        service: &'static str,
    },
    /// 插件配置与它声明的 schema 不符。
    #[error("plugin {plugin} has invalid config at {pointer}: {message}")]
    Config {
        /// 配置非法的插件。
        plugin: String,
        /// 指向已挂载配置的 JSON Pointer，例如
        /// `/plugins/0/config/approval`。
        pointer: String,
        /// schema 子集校验器给出的可读原因。
        message: String,
    },
    /// 非 fail-fast 构建时一个插件都没能应用成功。
    #[error("no plugin was applied ({failed} failed, {skipped} skipped)")]
    NothingApplied {
        /// `apply` 失败的插件数。
        failed: usize,
        /// 因可选依赖缺失被跳过的插件数。
        skipped: usize,
    },
    /// 进入 apply 前已经记录的插件失败（例如工厂构造失败）。
    #[error("plugin {id} failed at {stage}: {error}")]
    EntryFailed {
        /// 失败行的稳定 id。
        id: String,
        /// 失败阶段。
        stage: FailureStage,
        /// 失败文本。
        error: String,
    },
    /// 显式排序提示指向了未挂载的插件。
    #[error("plugin {plugin} orders against unknown plugin {target}")]
    UnknownOrderTarget {
        /// 声明该提示的插件。
        plugin: String,
        /// 未挂载的提示目标。
        target: String,
    },
    /// bundle 无法解析或组装。
    #[error("bundle composition failed: {0}")]
    Bundle(#[from] BundleError),
}

/// 解析或组装 bundle 时可能出现的错误。
///
/// 这些错误会被包装进 `KernelError::Bundle`；错误信息保持英文，以便原样出现在
/// 日志与 CLI 输出里。
#[derive(Debug, Error)]
pub enum BundleError {
    /// bundle 文本不是合法 TOML。TOML 解析器会在消息里给出行列号。
    #[error("invalid bundle TOML: {0}")]
    Toml(#[from] toml::de::Error),
    /// 同一层里重复列出了同一个插件 id。
    #[error("bundle entry {id} appears twice in one layer")]
    DuplicateId {
        /// 重复的 id。
        id: String,
    },
    /// 后续层改变了某个条目的插件工厂名。
    #[error("bundle entry {id} changed its plugin from {from} to {to}")]
    PluginChanged {
        /// 被补丁的条目 id。
        id: String,
        /// 较早层指定的工厂名。
        from: String,
        /// 较晚层指定的工厂名。
        to: String,
    },
    /// 声明的 id 不是合法的插件 id。
    #[error("bundle entry id {id:?} is not a valid plugin id")]
    InvalidId {
        /// 被拒绝的 id。
        id: String,
    },
    /// 关键条目引用了没人注册的工厂。
    #[error("bundle entry {id} uses unknown plugin factory {plugin}")]
    MissingFactory {
        /// 缺少工厂的条目。
        id: String,
        /// 未注册的工厂名。
        plugin: String,
    },
    /// 工厂构建出的插件 id 与声明不符。
    #[error(
        "plugin id mismatch: bundle entry declares {declared} but the plugin reports {actual}"
    )]
    IdMismatch {
        /// bundle 里声明的 id。
        declared: String,
        /// 插件实际报告的 id。
        actual: String,
    },
    /// 工厂拒绝了它的配置。
    #[error("factory for bundle entry {id} failed: {source}")]
    Factory {
        /// 工厂失败的条目。
        id: String,
        /// 底层工厂错误，原样交给调用方。
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// 排序提示指向了不在本次组装中的插件。
    #[error("bundle entry {id} orders against unknown plugin {target}")]
    UnknownOrderTarget {
        /// 声明该提示的条目。
        id: String,
        /// 组装中不存在的提示目标。
        target: String,
    },
}

/// 内核结果简写。
pub type Result<T> = std::result::Result<T, KernelError>;
