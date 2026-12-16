//! 把 [`Mounted`] 插件装配成可运行的 [`Kernel`]。
//!
//! 负责收集插件、按 `requires`/`optional_requires`/排序提示做拓扑排序并逐个
//! `apply`，同时记录 [`BuildReport`]。不负责插件 trait 定义、服务存储（见 `ctx`）、
//! 配置校验（见 `validate`）与错误类型定义。不变量：每个插件 `apply` 时拿到自己的
//! [`Scope`]，清理按插件应用逆序、插件内按注册逆序执行，并且服务表要等清理全部
//! 跑完才清空；内核保留每个已应用插件的实例与生效配置，因此可以只重载一个插件。

use std::any::TypeId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::ctx::{Ctx, Scope, Services};
use crate::error::{FailureStage, KernelError, Result};
use crate::plugin::{Mounted, Plugin, PluginContract};
use crate::service::ServiceKey;
use crate::validate;

/// 一个已应用插件：实例、生效配置、独立作用域与构建时的 schema。
struct PluginRecord {
    /// 插件实例；热重载时用同一实例配新配置重新 `apply`。
    plugin: Box<dyn Plugin>,
    /// 生效配置；reload 成功后换成新配置。
    config: Value,
    /// 本插件自己的清理作用域与服务登记，重载时整体释放。
    scope: Scope,
    /// 构建时取到的 schema，供 `plugin_schemas` 与重载校验复用。
    schema: Option<Value>,
}

/// 已应用全部插件的内核。
pub struct Kernel {
    // 故意声明在 services 之前：显式 Drop 先跑清理回调，此时清理可能用到的
    // 服务表仍然存活。
    scope: Scope,
    services: Arc<Services>,
    /// 已应用插件，按应用顺序；每个插件持有自己的作用域与生效配置。
    plugins: Vec<PluginRecord>,
    report: BuildReport,
    /// 构建时是否启用了 schema 校验；reload 沿用同一开关。
    validate_config: bool,
}

impl std::fmt::Debug for Kernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Kernel")
            .field("applied", &self.applied())
            .finish_non_exhaustive()
    }
}

impl Kernel {
    /// 开始构建。
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// 生成一个新的上下文句柄，用于晚到的注册。
    ///
    /// 句柄使用内核级作用域：它比所有插件作用域更晚释放，因此通过它登记的
    /// effect 最先被清理，登记的服务也随内核 dispose 一起清空。
    pub fn ctx(&self, plugin_id: &'static str) -> Ctx {
        Ctx::with_scope(self.services.clone(), plugin_id, self.scope.clone(), &[])
    }

    /// 取一个服务。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<T>()
    }

    /// 已应用插件的 id，按应用顺序。
    pub fn applied(&self) -> &[&'static str] {
        &self.report.applied
    }

    /// 构建结果：已应用、被跳过和失败的插件。
    ///
    /// 这是 [`Plugin::optional_requires`](crate::Plugin::optional_requires) 和
    /// [`Builder::fail_fast`] 的最终消费者：宿主可以准确展示哪些插件跑了、哪些
    /// 没跑以及为什么，而不必再从日志里反推。
    pub fn build_report(&self) -> &BuildReport {
        &self.report
    }

    /// 已应用插件的配置 schema，按应用顺序。
    ///
    /// 这是 [`Plugin::schema`](crate::Plugin::schema) 的消费者：宿主可以只为
    /// 正在运行的插件渲染配置表单，且顺序与运行顺序一致。热重载不会改变顺序。
    pub fn plugin_schemas(&self) -> Vec<(&'static str, Option<Value>)> {
        self.plugins
            .iter()
            .map(|record| (record.plugin.id(), record.schema.clone()))
            .collect()
    }

    /// 已应用插件的服务契约快照，按应用顺序。
    ///
    /// 返回每个插件声明的 `provides` / `requires` / `optional_requires`；这是
    /// 只读诊断，不参与运行期依赖判断。插件是构建时的静态集合，因此返回的
    /// slice 都是 `'static` 的。
    pub fn plugin_contracts(&self) -> Vec<PluginContract> {
        self.plugins
            .iter()
            .map(|record| PluginContract {
                id: record.plugin.id(),
                provides: record.plugin.provides(),
                requires: record.plugin.requires(),
                optional_requires: record.plugin.optional_requires(),
            })
            .collect()
    }

    /// 某个已应用插件的生效配置；没有该插件时返回 `None`。
    ///
    /// 返回的是构建时（或最近一次成功 [`Kernel::reload`] 时）克隆下来的快照，
    /// 改它不会影响运行中的插件。
    pub fn plugin_config(&self, id: &str) -> Option<&Value> {
        self.plugins
            .iter()
            .find(|record| record.plugin.id() == id)
            .map(|record| &record.config)
    }

    /// 用新配置只重载一个插件。
    ///
    /// 流程：校验新配置（构建启用了 [`Builder::validate_config`] 时）→ 释放该插件
    /// 自己的 [`Scope`]，逆序执行它的清理回调 → 从服务表移除它登记过的类型化服务
    /// → 用同一插件实例和新配置 `apply` 到一个新作用域（内部受控重载允许在 sealed
    /// 表上重新写入并再次校验 provides）。其他插件的作用域、
    /// 服务与实例都不动。
    ///
    /// 语义：
    /// - 依赖方在 `apply` 时拿到的 `Arc` 不会被替换：旧实例继续存活到所有引用消失，
    ///   只是服务表里换成了新实例；重载之后重新查表得到的是新实例。
    /// - 插件实例本身复用，新配置既不校验（除非构建时开启了校验）也不合并旧配置。
    /// - 成功时 [`Kernel::applied`]、[`Kernel::plugin_schemas`] 与已应用顺序保持不变。
    /// - 配置不合法时在动任何东西之前返回 [`KernelError::Config`]，服务表与旧清理
    ///   回调都原样保留；pointer 用该插件在已应用列表中的位置，与构建时
    ///   `/plugins/<位置>/config` 的形状一致。
    /// - 新配置 `apply` 失败时返回 [`KernelError::Apply`] 并把服务表整表回滚到重载前
    ///   （新 `apply` 登记的服务一并撤销）。但旧作用域的清理回调已经执行过，这一步
    ///   不可撤销；插件记录保留旧实例与被释放的旧作用域，因此之后 dispose 不会重复
    ///   执行旧回调。
    ///
    /// 未知 id 返回 [`KernelError::UnknownPlugin`]。
    pub fn reload(&mut self, id: &str, config: &Value) -> Result<()> {
        let index = self
            .plugins
            .iter()
            .position(|record| record.plugin.id() == id)
            .ok_or_else(|| KernelError::UnknownPlugin { id: id.to_string() })?;

        // 坏配置必须在任何变更之前被拒绝：先校验，再拆旧实例。
        if self.validate_config {
            if let Some(schema) = self.plugins[index].schema.clone() {
                if let Some(error) = validate::validate(&schema, config) {
                    return Err(KernelError::Config {
                        plugin: id.to_string(),
                        pointer: format!("/plugins/{index}/config{}", error.pointer),
                        message: error.message,
                    });
                }
            }
        }

        // 把记录摘出来；成功或失败都原样放回原位，保持应用顺序元数据不变。
        let mut record = self.plugins.remove(index);

        // 旧实例退场：先跑清理回调，此时服务表还在，清理可以访问服务。
        record.scope.clone().dispose();
        // 快照要在旧清理跑完之后拍，失败回滚才不会丢掉清理本身对服务表的修改。
        let snapshot = self.services.snapshot();
        self.services.remove_registered(&record.scope);

        // 新实例进场：复用插件实例，把新配置 apply 到全新作用域。
        let scope = Scope::new();
        let declared = record.plugin.provides();
        let ctx = Ctx::with_scope_for_reload(
            self.services.clone(),
            record.plugin.id(),
            scope.clone(),
            declared,
        );
        tracing::debug!(plugin = id, "reloading plugin");
        let result = record
            .plugin
            .apply(&ctx, config)
            .and_then(|()| verify_contract(record.plugin.as_ref(), &scope));
        match result {
            Ok(()) => {
                record.scope = scope;
                record.config = config.clone();
                self.plugins.insert(index, record);
                Ok(())
            }
            Err(source) => {
                // 新 apply 登记的回调要执行掉；服务表整表回滚到重载前。
                scope.dispose();
                self.services.restore(snapshot);
                self.plugins.insert(index, record);
                let already_apply = matches!(
                    &source,
                    KernelError::Apply { id: inner, .. } if inner.as_str() == id
                );
                let contract_error = matches!(source, KernelError::ProvidesMismatch { .. });
                if already_apply || contract_error {
                    Err(source)
                } else {
                    Err(KernelError::Apply {
                        id: id.to_string(),
                        source: Box::new(ApplyFailure(source.to_string())),
                    })
                }
            }
        }
    }

    /// 拆掉内核，执行插件注册的每个清理回调。
    ///
    /// 顺序与注册顺序相反：内核级（晚到）作用域先释放，然后按插件应用逆序释放每个
    /// 插件自己的作用域；插件内部同样按注册逆序执行。全部跑完之后才清空服务表，
    /// 因此清理期间仍然可以使用服务。drop 内核会执行同样的清理；这个方法只是让
    /// 拆卸变得显式、可观察。
    ///
    /// 幂等：第二次调用时已经没有可做的事。
    pub fn dispose(&mut self) {
        // 晚到的注册发生在所有插件之后，按逆序最先清理。
        let scope = std::mem::take(&mut self.scope);
        scope.dispose();
        for record in self.plugins.iter().rev() {
            record.scope.clone().dispose();
        }
        self.services.clear();
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        // 显式清理保证跨插件的释放顺序也是应用逆序（Vec 自身按正序析构）。
        self.dispose();
    }
}

/// 因可选依赖缺失而未进入内核的插件。
///
/// 历史结构：可选依赖语义改为「不跳过插件、由插件自行判断」之后，内核不再因为
/// 可选依赖缺失而跳过插件，这个类型与 [`BuildReport::skipped`] 仅为兼容既有读取
/// 方而保留（当前实现始终为空）。缺失信息见 [`BuildReport::missing_optional`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedPlugin {
    /// 被跳过插件的 id。
    pub id: &'static str,
    /// 没有任何活跃插件提供的可选依赖名。
    pub missing: Vec<&'static str>,
}

/// 可选依赖未满足、但插件仍照常应用的记录。
///
/// 内核不再因为可选依赖缺失而跳过插件：插件照常 `apply`，自行用
/// [`Ctx::get`](crate::Ctx::get) 判断能力是否可用；缺失的名字记在这里，供宿主在
/// 插件页或日志里展示「这个插件在降级模式运行」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingOptional {
    /// 插件 id。
    pub id: &'static str,
    /// 插件声明了、但没有插件在 `provides` 中提供（按类型身份）的可选依赖名。
    pub missing: Vec<&'static str>,
}

/// `apply` 失败但构建未中止的插件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFailure {
    /// 失败的插件 id。
    pub id: String,
    /// 失败发生阶段：factory / apply / contract。
    pub stage: FailureStage,
    /// `apply` 返回错误的展示形式。
    pub error: String,
}

/// 一次构建对输入插件的处理结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// 实际应用的插件 id，按应用顺序。
    pub applied: Vec<&'static str>,
    /// 历史字段：内核不再因可选依赖缺失跳过插件（见 [`MissingOptional`]），
    /// 当前实现始终为空，保留以兼容既有读取方。
    pub skipped: Vec<SkippedPlugin>,
    /// 可选依赖未满足、但插件仍成功应用的记录，按应用顺序。
    pub missing_optional: Vec<MissingOptional>,
    /// 被 `fail_fast(false)` 容忍的插件失败。
    pub failed: Vec<PluginFailure>,
    /// 运行时装配层标记为 inactive 的行 id（未进入本内核）。
    pub inactive: Vec<String>,
}

/// 附加在某个已挂载插件上的一条显式排序约束。
#[derive(Clone, Copy)]
struct OrderHint {
    /// 提示所属的插件（最近挂载的那个）。
    plugin: &'static str,
    /// 必须排在本插件之后的 id，可能没有。
    before: Option<&'static str>,
    /// 必须排在本插件之前的 id，可能没有。
    after: Option<&'static str>,
}

/// 一个已挂载插件提供的服务及其在 entries 中的位置。
#[derive(Clone, Copy)]
struct ProviderRef {
    index: usize,
    /// 提供方声明该服务时使用的可读名字（用于诊断）。
    name: &'static str,
}

/// 一个挂载条目：插件实例、配置，以及它是否为关键行。
///
/// critical 放在 Builder 侧而不是 [`Mounted`] 里，避免改动已有的字面量构造点
/// （运行时与预设都直接用 `Mounted { plugin, config }`）。
struct MountedEntry {
    mounted: Mounted,
    /// 关键行：即使宿主选择 `fail_fast(false)`，它失败也要中止构建。
    critical: bool,
}

/// 构建前已经失败的条目（运行时工厂阶段产生），由 Builder 统一应用失败策略。
struct PendingFailure {
    id: String,
    critical: bool,
    stage: FailureStage,
    error: String,
}

/// 先收集插件，再按依赖顺序解析它们。
pub struct Builder {
    entries: Vec<MountedEntry>,
    hints: Vec<OrderHint>,
    validate_config: bool,
    fail_fast: bool,
    pending_failures: Vec<PendingFailure>,
    inactive: Vec<String>,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            hints: Vec::new(),
            // 默认开启校验：真实装配路径（presets/runtime）不必再显式打开，
            // 坏配置在 apply 之前就以带 pointer 的错误暴露。
            validate_config: true,
            fail_fast: true,
            pending_failures: Vec::new(),
            inactive: Vec::new(),
        }
    }
}

impl Builder {
    /// 添加一个非关键行插件。
    ///
    /// 非关键行只在 `fail_fast(false)` 时才享受失败隔离；默认的
    /// `fail_fast(true)` 仍会在它失败时中止构建。
    pub fn mount(mut self, mounted: Mounted) -> Self {
        self.entries.push(MountedEntry {
            mounted,
            critical: false,
        });
        self
    }

    /// 添加一个插件并声明它是否为关键行。
    ///
    /// 关键行 `apply` 失败时，即使构建选择了 `fail_fast(false)` 也会中止并回滚
    /// 已应用插件；非关键行则记录进 [`BuildReport::failed`] 后继续。包文件里的
    /// `critical` 字段经 `drust-kernel::bundle` 透传到这个入口。
    pub fn mount_critical(mut self, mounted: Mounted, critical: bool) -> Self {
        self.entries.push(MountedEntry { mounted, critical });
        self
    }

    /// 批量添加插件。
    pub fn mount_all(mut self, mounted: impl IntoIterator<Item = Mounted>) -> Self {
        self.entries
            .extend(mounted.into_iter().map(|mounted| MountedEntry {
                mounted,
                critical: false,
            }));
        self
    }

    /// 把最近挂载的插件相对邻居排序。
    ///
    /// `before` 非空表示最近挂载的插件必须排在该 id 之前；`after` 非空表示必须
    /// 排在其后；不需要约束的一侧传空字符串。排序提示与 requires 一起参与拓扑
    /// 排序，因此与依赖冲突的提示最终会以环的形式暴露出来。
    /// # Panics
    ///
    /// 尚未挂载任何插件时 panic。提示属于最近一次 mount 传入的条目，所以先发
    /// 提示属于宿主编程错误，绝不是包文件里的输入。
    pub fn order_hint(mut self, before: &'static str, after: &'static str) -> Self {
        let Some(entry) = self.entries.last() else {
            panic!("Builder::order_hint called before any plugin was mounted");
        };
        self.hints.push(OrderHint {
            plugin: entry.mounted.plugin.id(),
            before: (!before.is_empty()).then_some(before),
            after: (!after.is_empty()).then_some(after),
        });
        self
    }

    /// 在应用任何插件之前，用各插件的 `schema` 校验其配置。
    ///
    /// 默认开启。第一个不合法的配置会以
    /// [`KernelError::Config`] 中止构建，错误里带插件名与形如
    /// `/plugins/0/config/approval` 的 JSON Pointer。
    ///
    /// 关闭后 schema 退化为建议：只有插件自己在 `apply` 里检查配置。
    ///
    /// 只强制执行 `validate` 模块描述的那部分 schema 子集，子集之外的
    /// 关键字会被忽略。
    pub fn validate_config(mut self, validate: bool) -> Self {
        self.validate_config = validate;
        self
    }

    /// 选择第一次 `apply` 失败是否中止构建。
    ///
    /// 默认开启。关闭时失败按行处理：非关键行失败会记录进 [`BuildReport`]，
    /// 其余插件继续应用；关键行（见 [`Builder::mount_critical`]）失败仍然中止。
    /// 此时 [`Builder::build`] 只有在没有任何插件成功应用时才返回失败。
    pub fn fail_fast(mut self, fail_fast: bool) -> Self {
        self.fail_fast = fail_fast;
        self
    }

    /// 记录一条进入 apply 前已失败的条目（例如工厂构造失败）。
    ///
    /// 记录后仍使用本 Builder 的 `fail_fast` 与 `critical` 语义：`fail_fast(true)`
    /// 或关键条目失败会以 [`KernelError::EntryFailed`] 中止；否则进入
    /// [`BuildReport::failed`] 并继续装配（stage 取 `Factory`）。
    pub fn record_failure(
        mut self,
        id: impl Into<String>,
        critical: bool,
        stage: FailureStage,
        error: impl Into<String>,
    ) -> Self {
        self.pending_failures.push(PendingFailure {
            id: id.into(),
            critical,
            stage,
            error: error.into(),
        });
        self
    }

    /// 记录被运行时装配层过滤掉的 inactive 行 id；只进入 [`BuildReport::inactive`]。
    pub fn record_inactive(mut self, id: impl Into<String>) -> Self {
        self.inactive.push(id.into());
        self
    }

    /// 构建内核。
    ///
    /// 默认 `fail_fast(true)`：第一次 `apply` 失败即中止构建。`fail_fast(false)`
    /// 时非关键行失败会记录进报告，只有所有插件都没应用成功才返回失败。
    ///
    /// 可选依赖缺失不会跳过插件，也不会失败：插件照常应用，缺失名字记进
    /// [`BuildReport::missing_optional`]。
    pub fn build(self) -> Result<Kernel> {
        self.assemble().0
    }

    /// 构建内核并返回报告，即使构建失败也保留报告。
    ///
    /// 这是 [`Builder::build`] 的保留错误形态：宿主想展示插件为何被跳过或失败
    /// 时，可以同时查看报告与错误。成功时内核与 `build` 返回的是同一个值。
    pub fn build_report(self) -> (Result<Kernel>, BuildReport) {
        self.assemble()
    }

    // 构建主流程：查重 → 校验配置 → 检查硬依赖 → 拓扑排序 → 按序 apply（失败时按行 critical 决定中止或继续）。
    fn assemble(self) -> (Result<Kernel>, BuildReport) {
        let Builder {
            entries,
            hints,
            validate_config,
            fail_fast,
            pending_failures,
            inactive,
        } = self;
        let mut report = BuildReport {
            inactive,
            ..BuildReport::default()
        };
        for failure in pending_failures {
            if fail_fast || failure.critical {
                return (
                    Err(KernelError::EntryFailed {
                        id: failure.id,
                        stage: failure.stage,
                        error: failure.error,
                    }),
                    report,
                );
            }
            report.failed.push(PluginFailure {
                id: failure.id,
                stage: failure.stage,
                error: failure.error,
            });
        }

        let mut mounted: HashMap<&'static str, usize> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let id = entry.mounted.plugin.id();
            if mounted.insert(id, index).is_some() {
                return (Err(KernelError::Duplicate(id.to_string())), report);
            }
        }

        if validate_config {
            for (index, entry) in entries.iter().enumerate() {
                let plugin = &entry.mounted.plugin;
                let Some(schema) = plugin.schema() else {
                    continue;
                };
                let Some(error) = validate::validate(&schema, &entry.mounted.config) else {
                    continue;
                };
                let pointer = format!("/plugins/{index}/config{}", error.pointer);
                return (
                    Err(KernelError::Config {
                        plugin: plugin.id().to_string(),
                        pointer,
                        message: error.message,
                    }),
                    report,
                );
            }
        }

        // 服务依赖按类型身份解析：先建立提供方表，重复提供直接中止构建。
        let providers = match collect_providers(&entries) {
            Ok(providers) => providers,
            Err(error) => return (Err(error), report),
        };

        // 可选依赖缺失不再跳过插件（设计：插件照常 apply，自行用 ctx.get 判断
        // 能力是否可用），内核只把缺失名字记进报告。契约的 key 按 TypeId 匹配。
        let missing_optional: HashMap<&'static str, Vec<&'static str>> = entries
            .iter()
            .filter_map(|entry| {
                let plugin = &entry.mounted.plugin;
                let missing: Vec<&'static str> = plugin
                    .optional_requires()
                    .iter()
                    .filter(|key| !providers.contains_key(&key.type_id()))
                    .map(|key| key.name())
                    .collect();
                (!missing.is_empty()).then(|| (plugin.id(), missing))
            })
            .collect();

        let mut by_id: HashMap<&'static str, usize> = HashMap::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            by_id.insert(entry.mounted.plugin.id(), index);
        }
        for entry in &entries {
            for requirement in entry.mounted.plugin.requires() {
                if !providers.contains_key(&requirement.type_id()) {
                    return (
                        Err(KernelError::UnknownRequirement {
                            plugin: entry.mounted.plugin.id().to_string(),
                            missing: requirement.name().to_string(),
                        }),
                        report,
                    );
                }
            }
        }

        let order = match resolve_order(&entries, &by_id, &providers, &hints) {
            Ok(order) => order,
            Err(error) => return (Err(error), report),
        };
        // 每个插件在 apply 前拿到自己的作用域与服务登记：释放该作用域只会撤销
        // 这一个插件的贡献，单插件热重载因此可以做到。槽位用 `Option` 以便按顺序
        // 取出实例的所有权。
        let mut entries: Vec<Option<MountedEntry>> = entries.into_iter().map(Some).collect();
        let ordered = order.len();
        let services = Arc::new(Services::new());
        let mut applied = Vec::with_capacity(ordered);
        let mut records: Vec<PluginRecord> = Vec::with_capacity(ordered);

        for index in order {
            // `order` 是 entries 下标的排列，每个槽位只会被取走一次。
            let MountedEntry {
                mounted: Mounted { plugin, config },
                critical,
            } = entries[index]
                .take()
                .expect("plugin order visits each entry once");
            let id = plugin.id();
            let schema = plugin.schema();
            let scope = Scope::new();
            let declared = plugin.provides();
            let ctx = Ctx::with_scope(services.clone(), id, scope.clone(), declared);
            tracing::debug!(plugin = id, "applying plugin");
            let apply_result = plugin.apply(&ctx, &config);
            let failure_stage = if apply_result.is_ok() {
                FailureStage::Contract
            } else {
                FailureStage::Apply
            };
            let result = apply_result.and_then(|()| verify_contract(plugin.as_ref(), &scope));
            match result {
                Ok(()) => {
                    applied.push(id);
                    if let Some(missing) = missing_optional.get(id) {
                        report.missing_optional.push(MissingOptional {
                            id,
                            missing: missing.clone(),
                        });
                    }
                    records.push(PluginRecord {
                        plugin,
                        config,
                        scope,
                        schema,
                    });
                }
                Err(source) => {
                    // apply 可能已经登记了清理回调或服务：释放本次作用域来撤销
                    // 半成品；服务也要从共享表移除，不能留给后续插件。
                    scope.clone().dispose();
                    services.remove_registered(&scope);
                    // 关键行永远中止；非关键行只在 fail_fast(false) 下被容忍。
                    // 这是包文件 critical 字段在真实装配路径上的落点。
                    if fail_fast || critical {
                        report.applied = applied;
                        // 已应用插件按应用逆序回滚，效果与旧的整作用域释放一致。
                        for record in records.into_iter().rev() {
                            record.scope.clone().dispose();
                            services.remove_registered(&record.scope);
                        }
                        // 插件若已用同一插件 id 的 Apply 携带结构化 source（例如
                        // runtime 把 RuntimeError 作为 source 交出来），保留它而不是
                        // 再字符串化，调用方才能还原原始错误；其他错误仍按原路径包装。
                        let already_apply = matches!(
                            &source,
                            KernelError::Apply { id: inner, .. } if inner.as_str() == id
                        );
                        let contract_error = matches!(source, KernelError::ProvidesMismatch { .. });
                        let failure = if already_apply || contract_error {
                            source
                        } else {
                            KernelError::Apply {
                                id: id.to_string(),
                                source: Box::new(ApplyFailure(source.to_string())),
                            }
                        };
                        return (Err(failure), report);
                    }
                    tracing::warn!(plugin = id, error = %source, "plugin failed; continuing");
                    report.failed.push(PluginFailure {
                        id: id.to_string(),
                        stage: failure_stage,
                        error: source.to_string(),
                    });
                }
            }
        }

        if !fail_fast && applied.is_empty() && ordered > 0 {
            return (
                Err(KernelError::NothingApplied {
                    failed: report.failed.len(),
                    skipped: report.skipped.len(),
                }),
                report,
            );
        }

        report.applied = applied;
        // 构建成功后封住服务表：运行期只读，晚到 provide 被拒绝；reload 走内部
        // 过渡上下文（Q3 待定的 reload 语义暂不改变）。
        services.seal();
        let kernel = Kernel {
            // 内核级作用域：晚到的注册比所有插件作用域更晚释放。
            scope: Scope::new(),
            services,
            plugins: records,
            report: report.clone(),
            validate_config,
        };
        (Ok(kernel), report)
    }
}

#[derive(Debug)]
struct ApplyFailure(String);

impl std::fmt::Display for ApplyFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ApplyFailure {}

/// 建立服务提供方表：同一个 `TypeId` 只能由一个插件声明提供。
///
/// 同一插件重复声明同一个 key 视为冗余声明并忽略；两个不同插件声明同一类型
/// 则报 [`KernelError::DuplicateService`]，避免静默覆盖让依赖落到不确定的提供方。
fn collect_providers(entries: &[MountedEntry]) -> Result<HashMap<TypeId, ProviderRef>> {
    let mut providers: HashMap<TypeId, ProviderRef> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for key in entry.mounted.plugin.provides() {
            if let Some(existing) = providers.get(&key.type_id()).copied() {
                if existing.index != index {
                    return Err(KernelError::DuplicateService {
                        service: existing.name.to_string(),
                        providers: vec![
                            entries[existing.index].mounted.plugin.id().to_string(),
                            entry.mounted.plugin.id().to_string(),
                        ],
                    });
                }
                continue;
            }
            providers.insert(
                key.type_id(),
                ProviderRef {
                    index,
                    name: key.name(),
                },
            );
        }
    }
    Ok(providers)
}

/// 对照插件声明与实际写入服务表的 TypeId 集合。
///
/// `Ctx::provide` 已拒绝未声明写入；这里补上“声明了但 apply 没有提供”的
/// 条件分支（例如开关关闭时提前返回），也作为实际集合的最终校验。
fn verify_contract(plugin: &dyn Plugin, scope: &Scope) -> Result<()> {
    let declared: HashSet<TypeId> = plugin.provides().iter().map(ServiceKey::type_id).collect();
    let actual_entries = scope.typed_registrations();
    let actual: HashSet<TypeId> = actual_entries.iter().map(|(type_id, _)| *type_id).collect();
    if declared == actual {
        return Ok(());
    }
    let missing = plugin
        .provides()
        .iter()
        .filter(|key| !actual.contains(&key.type_id()))
        .map(|key| key.name().to_string())
        .collect();
    let unexpected = actual_entries
        .iter()
        .filter(|(type_id, _)| !declared.contains(type_id))
        .map(|(_, name)| (*name).to_string())
        .collect();
    Err(KernelError::ProvidesMismatch {
        plugin: plugin.id().to_string(),
        missing,
        unexpected,
    })
}

fn resolve_order(
    entries: &[MountedEntry],
    by_id: &HashMap<&'static str, usize>,
    providers: &HashMap<TypeId, ProviderRef>,
    hints: &[OrderHint],
) -> Result<Vec<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Fresh,
        Visiting,
        Done,
    }

    // 每个节点的依赖集合 = requires + “必须排在我前面”的排序提示：提示的
    // `after` 目标是直接依赖；`before` 目标则反过来依赖提示所属插件。指向
    // 不存在目标的提示一律报错，绝不静默忽略。
    let mut dependencies: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    for (index, entry) in entries.iter().enumerate() {
        for requirement in entry.mounted.plugin.requires() {
            let dependency = providers.get(&requirement.type_id()).ok_or_else(|| {
                KernelError::UnknownRequirement {
                    plugin: entry.mounted.plugin.id().to_string(),
                    missing: requirement.name().to_string(),
                }
            })?;
            dependencies[index].push(dependency.index);
        }
    }

    // 已满足的可选依赖同样让提供方排在使用方之前，效果与硬性依赖一致；未满足
    // 的可选依赖不加边（插件照常应用，自行判断能力是否可用）。
    for (index, entry) in entries.iter().enumerate() {
        for requirement in entry.mounted.plugin.optional_requires() {
            if let Some(provider) = providers.get(&requirement.type_id()) {
                if provider.index != index {
                    dependencies[index].push(provider.index);
                }
            }
        }
    }
    for hint in hints {
        let Some(&plugin) = by_id.get(hint.plugin) else {
            continue;
        };
        if let Some(target) = hint.before {
            let target = by_id
                .get(target)
                .ok_or_else(|| KernelError::UnknownOrderTarget {
                    plugin: hint.plugin.to_string(),
                    target: target.to_string(),
                })?;
            dependencies[*target].push(plugin);
        }
        if let Some(target) = hint.after {
            let target = by_id
                .get(target)
                .ok_or_else(|| KernelError::UnknownOrderTarget {
                    plugin: hint.plugin.to_string(),
                    target: target.to_string(),
                })?;
            dependencies[plugin].push(*target);
        }
    }

    let mut marks = vec![Mark::Fresh; entries.len()];
    let mut order = Vec::with_capacity(entries.len());

    // 迭代式后序遍历 DFS：用显式栈代替递归，插件数量多时不会压爆调用栈，
    // 且按声明顺序得到确定性结果。
    for root in 0..entries.len() {
        if marks[root] == Mark::Done {
            continue;
        }
        let mut stack: Vec<(usize, bool)> = vec![(root, false)];
        while let Some((index, expanded)) = stack.pop() {
            if expanded {
                if marks[index] != Mark::Done {
                    marks[index] = Mark::Done;
                    order.push(index);
                }
                continue;
            }
            match marks[index] {
                Mark::Done => continue,
                Mark::Visiting => {
                    return Err(KernelError::Cycle(
                        entries[index].mounted.plugin.id().to_string(),
                    ));
                }
                Mark::Fresh => {}
            }
            marks[index] = Mark::Visiting;
            stack.push((index, true));
            for dependency in dependencies[index].iter().rev() {
                match marks[*dependency] {
                    Mark::Visiting => {
                        return Err(KernelError::Cycle(
                            entries[*dependency].mounted.plugin.id().to_string(),
                        ));
                    }
                    Mark::Done => {}
                    Mark::Fresh => stack.push((*dependency, false)),
                }
            }
        }
    }

    Ok(order)
}

/// 用默认构建选项应用一组插件，供测试和小工具使用。
pub fn build(entries: Vec<Mounted>) -> Result<Kernel> {
    Builder::default().mount_all(entries).build()
}

/// 拒绝无法在配置键中往返的插件 id。
///
/// 规则：非空、长度不超过 64、只含 ASCII 小写字母/数字/连字符，且不能以连字符
/// 开头或结尾；这是配置键能安全承载的字符集。
pub fn valid_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

#[cfg(test)]
mod tests {
    //! drust-kernel 的装配测试：依赖排序、错误路径、清理顺序、dispose 语义、schema 报告
    //! 与单插件热重载。
    use super::*;
    use crate::plugin::Plugin;
    use crate::service::ServiceKey;
    use parking_lot::Mutex;
    use serde_json::{json, Value};

    struct SvcA;
    struct SvcB;
    struct SvcNone;
    const A: ServiceKey = ServiceKey::of::<SvcA>("a");
    const B: ServiceKey = ServiceKey::of::<SvcB>("b");
    const NOPE: ServiceKey = ServiceKey::of::<SvcNone>("nope");
    const REQ_A: &[ServiceKey] = &[A];
    const REQ_B: &[ServiceKey] = &[B];
    const REQ_NOPE: &[ServiceKey] = &[NOPE];
    const PROV_A: &[ServiceKey] = &[A];
    const PROV_B: &[ServiceKey] = &[B];

    #[derive(Default)]
    struct Recorder(Mutex<Vec<&'static str>>);
    const RECORDER_SERVICE: ServiceKey = ServiceKey::of::<Recorder>("Recorder");

    struct Mark {
        id: &'static str,
        needs: &'static [ServiceKey],
        provides: &'static [ServiceKey],
        fails: bool,
    }

    impl Plugin for Mark {
        fn id(&self) -> &'static str {
            self.id
        }
        fn requires(&self) -> &'static [ServiceKey] {
            self.needs
        }
        fn provides(&self) -> &'static [ServiceKey] {
            self.provides
        }
        fn schema(&self) -> Option<Value> {
            Some(json!({"type": "object"}))
        }
        fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()> {
            if self.fails {
                return Err(crate::error::KernelError::MissingService {
                    service: "simulated",
                });
            }
            for key in self.provides {
                if *key == A {
                    ctx.provide(SvcA)?;
                } else if *key == B {
                    ctx.provide(SvcB)?;
                }
            }
            let recorder = ctx.require::<Recorder>()?;
            recorder.0.lock().push(self.id);
            assert_eq!(*config, json!({"id": self.id}), "config reaches plugin");
            Ok(())
        }
    }

    fn mark(id: &'static str, needs: &'static [ServiceKey], fails: bool) -> Mounted {
        mark_with(id, needs, &[], fails)
    }

    fn mark_with(
        id: &'static str,
        needs: &'static [ServiceKey],
        provides: &'static [ServiceKey],
        fails: bool,
    ) -> Mounted {
        Mounted::with_config(
            Mark {
                id,
                needs,
                provides,
                fails,
            },
            json!({"id": id}),
        )
    }

    fn recorder_plugin() -> Mounted {
        struct Provide;
        impl Plugin for Provide {
            fn id(&self) -> &'static str {
                "recorder"
            }
            fn provides(&self) -> &'static [ServiceKey] {
                &[RECORDER_SERVICE]
            }
            fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
                ctx.provide(Recorder::default())?;
                Ok(())
            }
        }
        Mounted::bare(Provide)
    }

    // ---- 依赖排序与构建错误 ----
    #[test]
    fn dependencies_apply_before_dependents() {
        let kernel = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("c", REQ_B, false))
            .mount(mark_with("b", REQ_A, PROV_B, false))
            .mount(mark_with("a", &[], PROV_A, false))
            .build()
            .expect("kernel builds");

        assert_eq!(kernel.applied(), &["recorder", "a", "b", "c"]);
        let recorder = kernel.get::<Recorder>().expect("recorder");
        assert_eq!(*recorder.0.lock(), vec!["a", "b", "c"]);
    }

    #[test]
    fn unknown_requirement_is_rejected() {
        let error = Builder::default()
            .mount(mark("a", REQ_NOPE, false))
            .build()
            .expect_err("must fail");
        assert!(matches!(
            error,
            KernelError::UnknownRequirement { ref missing, .. } if missing == "nope"
        ));
    }

    #[test]
    fn cycles_are_rejected() {
        let error = Builder::default()
            .mount(mark_with("a", REQ_B, PROV_A, false))
            .mount(mark_with("b", REQ_A, PROV_B, false))
            .build()
            .expect_err("must fail");
        assert!(matches!(error, KernelError::Cycle(_)));
    }

    #[test]
    fn duplicate_ids_are_rejected() {
        let error = Builder::default()
            .mount(mark("a", &[], false))
            .mount(mark("a", &[], false))
            .build()
            .expect_err("must fail");
        assert!(matches!(error, KernelError::Duplicate(_)));
    }

    #[test]
    fn failing_plugin_reports_its_id() {
        let error = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("bad", &[], true))
            .build()
            .expect_err("must fail");
        match error {
            KernelError::Apply { id, .. } => assert_eq!(id, "bad"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn plugin_ids_are_validated() {
        assert!(valid_plugin_id("drust-llm-openai"));
        assert!(!valid_plugin_id(""));
        assert!(!valid_plugin_id("Bad"));
        assert!(!valid_plugin_id("-leading"));
    }

    /// 一个注册三个清理回调的插件，每个回调把 `base + index` 追加到共享向量。
    struct Cleaner {
        id: &'static str,
        order: Arc<Mutex<Vec<u32>>>,
        base: u32,
        schema: Option<Value>,
    }

    impl Plugin for Cleaner {
        fn id(&self) -> &'static str {
            self.id
        }
        fn schema(&self) -> Option<Value> {
            self.schema.clone()
        }
        fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
            for index in 1..=3 {
                let order = self.order.clone();
                let value = self.base + index;
                ctx.effect(move || order.lock().push(value));
            }
            Ok(())
        }
    }

    fn cleaner(id: &'static str, order: &Arc<Mutex<Vec<u32>>>, base: u32) -> Mounted {
        Mounted::bare(Cleaner {
            id,
            order: order.clone(),
            base,
            schema: None,
        })
    }

    // ---- 清理回调的逆序执行与 dispose 幂等 ----
    #[test]
    fn cleanups_run_in_reverse_registration_order() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn dispose_is_idempotent() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        kernel.dispose();
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn cleanups_from_later_plugins_run_first() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(cleaner("first", &order, 0))
            .mount(cleaner("second", &order, 3))
            .build()
            .expect("kernel builds");
        kernel.dispose();
        assert_eq!(*order.lock(), vec![6, 5, 4, 3, 2, 1]);
    }

    // ---- drop 内核与作用域自身的释放语义 ----
    #[test]
    fn dropping_the_kernel_runs_cleanups() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let kernel = Builder::default()
            .mount(cleaner("cleaner", &order, 0))
            .build()
            .expect("kernel builds");
        drop(kernel);
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    #[test]
    fn scope_disposes_exactly_once() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let scope = Scope::new();
        for index in 1..=3 {
            let order = order.clone();
            scope.effect(move || order.lock().push(index));
        }
        assert_eq!(scope.len(), 3);
        scope.clone().dispose();
        assert!(scope.is_disposed());
        drop(scope);
        assert_eq!(*order.lock(), vec![3, 2, 1]);
    }

    // ---- 构建元数据（applied/schema）与晚注册上下文 ----
    #[test]
    fn dispose_without_effects_leaves_plugin_metadata_alone() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        assert_eq!(kernel.applied(), &["recorder"]);
        let schemas = kernel.plugin_schemas();
        kernel.dispose();
        assert_eq!(kernel.applied(), &["recorder"]);
        assert_eq!(kernel.plugin_schemas(), schemas);
        assert!(kernel.get::<Recorder>().is_none());
    }

    #[test]
    fn dispose_clears_the_service_table() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        assert!(kernel.get::<Recorder>().is_some());
        kernel.dispose();
        assert!(kernel.get::<Recorder>().is_none());
    }

    #[test]
    fn plugin_schemas_follow_execution_order() {
        let kernel = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("a", &[], false))
            .build()
            .expect("kernel builds");
        let schemas = kernel.plugin_schemas();
        assert_eq!(schemas.len(), 2);
        assert_eq!(schemas[0].0, "recorder");
        assert!(schemas[0].1.is_none());
        assert_eq!(schemas[1].0, "a");
        assert_eq!(schemas[1].1, Some(json!({"type": "object"})));
    }

    #[test]
    fn effects_registered_from_a_late_context_are_disposed() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .build()
            .expect("kernel builds");
        let order = Arc::new(Mutex::new(Vec::new()));
        let ctx = kernel.ctx("late");
        let sink = order.clone();
        ctx.effect(move || sink.lock().push(9));
        kernel.dispose();
        assert_eq!(*order.lock(), vec![9]);
    }

    // ---- 单插件热重载 ----

    /// 一个可重载的插件：按配置写类型化服务，并登记可观察的清理回调。
    struct ConfigService {
        id: &'static str,
        order: Arc<Mutex<Vec<u32>>>,
    }

    /// 配置服务写入的类型化服务，用来区分重载前后的实例。
    #[derive(Debug, PartialEq, Eq)]
    struct Counter(u32);
    const COUNTER_SERVICE: ServiceKey = ServiceKey::of::<Counter>("Counter");

    impl Plugin for ConfigService {
        fn id(&self) -> &'static str {
            self.id
        }
        fn schema(&self) -> Option<Value> {
            Some(json!({
                "type": "object",
                "required": ["value"],
                "properties": {
                    "value": {"type": "integer"},
                    "effects": {"type": "integer"},
                    "fail": {"type": "boolean"},
                },
                "additionalProperties": false,
            }))
        }
        fn provides(&self) -> &'static [ServiceKey] {
            &[COUNTER_SERVICE]
        }
        fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()> {
            let value = config["value"].as_u64().unwrap_or(0) as u32;
            let effects = config["effects"].as_u64().unwrap_or(0) as u32;
            let fail = config["fail"].as_bool().unwrap_or(false);
            ctx.provide(Counter(value))?;
            for index in 1..=effects {
                let order = self.order.clone();
                ctx.effect(move || order.lock().push(index));
            }
            // 在登记服务与回调之后失败，用来固定回滚语义。
            if fail {
                return Err(KernelError::MissingService {
                    service: "simulated",
                });
            }
            Ok(())
        }
    }

    fn config_service(order: &Arc<Mutex<Vec<u32>>>) -> ConfigService {
        ConfigService {
            id: "service",
            order: order.clone(),
        }
    }

    #[test]
    fn reload_replaces_the_service_instance() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(Mounted::with_config(
                config_service(&order),
                json!({"value": 1}),
            ))
            .build()
            .expect("kernel builds");
        let before = kernel.get::<Counter>().expect("service");
        assert_eq!(*before, Counter(1));

        kernel
            .reload("service", &json!({"value": 2}))
            .expect("reload succeeds");

        // 旧 Arc 不会被替换：依赖方手里的引用继续看到旧实例。
        assert_eq!(*before, Counter(1));
        let after = kernel.get::<Counter>().expect("service");
        assert_eq!(*after, Counter(2));
        assert!(!Arc::ptr_eq(&before, &after));
        // 重新查表指向新配置。
        assert_eq!(kernel.plugin_config("service"), Some(&json!({"value": 2})));
    }

    #[test]
    fn reload_runs_only_the_target_plugins_cleanups() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(Mounted::with_config(
                config_service(&order),
                json!({"value": 1, "effects": 3}),
            ))
            .mount(cleaner("other", &order, 3))
            .build()
            .expect("kernel builds");
        // 构建不会执行清理回调。
        assert!(order.lock().is_empty());

        kernel
            .reload("service", &json!({"value": 2, "effects": 0}))
            .expect("reload succeeds");
        // 只有目标插件的三个回调按逆序跑过，另一个插件不受影响。
        assert_eq!(*order.lock(), vec![3, 2, 1]);

        kernel.dispose();
        // 另一个插件的回调在最终 dispose 时各执行一次。
        assert_eq!(*order.lock(), vec![3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn reload_unknown_plugin_is_an_error() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(Mounted::with_config(
                config_service(&order),
                json!({"value": 1}),
            ))
            .build()
            .expect("kernel builds");

        let error = kernel
            .reload("ghost", &json!({"value": 2}))
            .expect_err("unknown plugin must fail");
        assert!(matches!(
            error,
            KernelError::UnknownPlugin { ref id } if id == "ghost"
        ));
        // 报错不动已有的服务与元数据。
        assert_eq!(*kernel.get::<Counter>().expect("service"), Counter(1));
        assert_eq!(kernel.plugin_config("ghost"), None);
        assert_eq!(kernel.applied(), &["service"]);
    }

    #[test]
    fn reload_keeps_metadata_order() {
        let mut kernel = Builder::default()
            .mount(recorder_plugin())
            .mount(mark("a", &[], false))
            .mount(mark("b", &[], false))
            .build()
            .expect("kernel builds");
        let applied = kernel.applied().to_vec();
        let schemas = kernel.plugin_schemas();

        kernel
            .reload("a", &json!({"id": "a"}))
            .expect("reload succeeds");

        assert_eq!(kernel.applied(), applied);
        assert_eq!(kernel.plugin_schemas(), schemas);
        assert_eq!(applied, vec!["recorder", "a", "b"]);
    }

    #[test]
    fn reload_rejects_invalid_config_and_keeps_services() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .validate_config(true)
            .mount(Mounted::with_config(
                config_service(&order),
                json!({"value": 1, "effects": 2}),
            ))
            .build()
            .expect("kernel builds");

        let error = kernel
            .reload("service", &json!({"value": "bad"}))
            .expect_err("invalid config must be rejected");
        match error {
            KernelError::Config {
                plugin, pointer, ..
            } => {
                assert_eq!(plugin, "service");
                assert_eq!(pointer, "/plugins/0/config/value");
            }
            other => panic!("unexpected {other:?}"),
        }
        // 校验先于一切变更：旧服务、旧配置与旧清理回调原样保留。
        assert_eq!(*kernel.get::<Counter>().expect("service"), Counter(1));
        assert_eq!(
            kernel.plugin_config("service"),
            Some(&json!({"value": 1, "effects": 2}))
        );
        assert!(order.lock().is_empty());

        kernel.dispose();
        assert_eq!(*order.lock(), vec![2, 1]);
    }

    #[test]
    fn failed_reload_rolls_the_service_table_back() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut kernel = Builder::default()
            .mount(Mounted::with_config(
                config_service(&order),
                json!({"value": 1}),
            ))
            .build()
            .expect("kernel builds");

        let error = kernel
            .reload("service", &json!({"value": 9, "effects": 2, "fail": true}))
            .expect_err("failing apply must fail the reload");
        match error {
            KernelError::Apply { id, .. } => assert_eq!(id, "service"),
            other => panic!("unexpected {other:?}"),
        }
        // 服务表整表回滚：旧实例（而不是失败 apply 写入的 9）仍在。
        assert_eq!(*kernel.get::<Counter>().expect("service"), Counter(1));
        assert_eq!(kernel.plugin_config("service"), Some(&json!({"value": 1})));
        assert_eq!(kernel.applied(), &["service"]);
        // 新 apply 登记的回调被释放；旧作用域没有回调，因此最终 dispose 不再新增。
        assert_eq!(*order.lock(), vec![2, 1]);
        kernel.dispose();
        assert_eq!(*order.lock(), vec![2, 1]);
    }
}
