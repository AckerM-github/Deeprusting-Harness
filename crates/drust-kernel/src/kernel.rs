//! 把 [`Mounted`] 插件装配成可运行的 [`Kernel`]。
//!
//! 负责收集插件、按 `requires`/`optional_requires`/排序提示做拓扑排序并逐个
//! `apply`，同时记录 [`BuildReport`]。不负责插件 trait 定义、服务存储（见 `ctx`）、
//! 配置校验（见 `validate`）与错误类型定义。不变量：整次构建共用一个 [`Scope`] 和
//! 一张服务表，清理按注册逆序执行，并且服务表要等清理全部跑完才清空。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde_json::Value;

use crate::ctx::{Ctx, Scope, Services};
use crate::error::{KernelError, Result};
use crate::plugin::Mounted;
use crate::validate;

/// 已应用全部插件的内核。
pub struct Kernel {
    // 故意声明在 services 之前：drop 内核时先跑清理回调，此时清理可能用到的
    // 服务表仍然存活。
    scope: Scope,
    services: Arc<Services>,
    report: BuildReport,
    schemas: Vec<(&'static str, Option<Value>)>,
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

    /// 共享的服务表。
    pub fn services(&self) -> &Arc<Services> {
        &self.services
    }

    /// 生成一个新的上下文句柄，用于晚到的注册。
    ///
    /// 句柄与内核共用清理作用域，因此通过它登记的 effect 会和插件自己的
    /// effect 一起被释放。
    pub fn ctx(&self, plugin_id: &'static str) -> Ctx {
        Ctx::with_scope(self.services.clone(), plugin_id, self.scope.clone())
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
    /// 正在运行的插件渲染配置表单，且顺序与运行顺序一致。
    pub fn plugin_schemas(&self) -> Vec<(&'static str, Option<Value>)> {
        self.schemas.clone()
    }

    /// 拆掉内核，执行插件注册的每个清理回调。
    ///
    /// 清理按注册逆序执行（最后注册的最先跑），全部跑完之后才清空服务表，
    /// 因此清理期间仍然可以使用服务。drop 内核会执行同样的清理；这个方法只是
    /// 让拆卸变得显式、可观察。
    ///
    /// 幂等：第二次调用时已经没有可做的事。
    pub fn dispose(&mut self) {
        let scope = std::mem::take(&mut self.scope);
        scope.dispose();
        self.services.clear();
    }
}

/// 因可选依赖缺失而未进入内核的插件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkippedPlugin {
    /// 被跳过插件的 id。
    pub id: &'static str,
    /// 没有任何活跃插件提供的可选依赖名。
    pub missing: Vec<&'static str>,
}

/// `apply` 失败但构建未中止的插件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFailure {
    /// 失败的插件 id。
    pub id: &'static str,
    /// `apply` 返回错误的展示形式。
    pub error: String,
}

/// 一次构建对输入插件的处理结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BuildReport {
    /// 实际应用的插件 id，按应用顺序。
    pub applied: Vec<&'static str>,
    /// 因可选依赖缺失而跳过的插件。
    pub skipped: Vec<SkippedPlugin>,
    /// 被 `fail_fast(false)` 容忍的插件失败。
    pub failed: Vec<PluginFailure>,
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

/// 先收集插件，再按依赖顺序解析它们。
pub struct Builder {
    entries: Vec<Mounted>,
    hints: Vec<OrderHint>,
    validate_config: bool,
    fail_fast: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            hints: Vec::new(),
            validate_config: false,
            fail_fast: true,
        }
    }
}

impl Builder {
    /// 添加一个插件。
    pub fn mount(mut self, mounted: Mounted) -> Self {
        self.entries.push(mounted);
        self
    }

    /// 批量添加插件。
    pub fn mount_all(mut self, mounted: impl IntoIterator<Item = Mounted>) -> Self {
        self.entries.extend(mounted);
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
            plugin: entry.plugin.id(),
            before: (!before.is_empty()).then_some(before),
            after: (!after.is_empty()).then_some(after),
        });
        self
    }

    /// 在应用任何插件之前，用各插件的 `schema` 校验其配置。
    ///
    /// 默认关闭，以保持既有构建行为不变。开启后第一个不合法的配置会以
    /// [`KernelError::Config`] 中止构建，错误里带插件名与形如
    /// `/plugins/0/config/approval` 的 JSON Pointer。
    ///
    /// 只强制执行 `validate` 模块描述的那部分 schema 子集，子集之外的
    /// 关键字会被忽略。
    pub fn validate_config(mut self, validate: bool) -> Self {
        self.validate_config = validate;
        self
    }

    /// 选择第一次 `apply` 失败是否中止构建。
    ///
    /// 默认开启。关闭时失败插件会记录进 [`BuildReport`]，其余插件继续应用；
    /// 此时 [`Builder::build`] 只有在没有任何插件成功应用时才返回失败。
    pub fn fail_fast(mut self, fail_fast: bool) -> Self {
        self.fail_fast = fail_fast;
        self
    }

    /// 构建内核。
    ///
    /// 默认 `fail_fast(true)`：第一次 `apply` 失败即中止构建。`fail_fast(false)`
    /// 时失败会记录进报告，只有所有插件都没应用成功才返回失败。
    ///
    /// 可选依赖缺失的插件只会被跳过，绝不算失败；返回内核上的
    /// [`Kernel::build_report`] 会列出它们。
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

    // 构建主流程：查重 → 校验配置 → 剔除可选依赖缺失者 → 检查硬依赖 → 拓扑排序 → 按序 apply。
    fn assemble(self) -> (Result<Kernel>, BuildReport) {
        let Builder {
            entries,
            hints,
            validate_config,
            fail_fast,
        } = self;
        let mut report = BuildReport::default();

        let mut mounted: HashMap<&'static str, usize> = HashMap::new();
        for (index, entry) in entries.iter().enumerate() {
            let id = entry.plugin.id();
            if mounted.insert(id, index).is_some() {
                return (Err(KernelError::Duplicate(id.to_string())), report);
            }
        }

        if validate_config {
            for (index, entry) in entries.iter().enumerate() {
                let Some(schema) = entry.plugin.schema() else {
                    continue;
                };
                let Some(error) = validate::validate(&schema, &entry.config) else {
                    continue;
                };
                let pointer = format!("/plugins/{index}/config{}", error.pointer);
                return (
                    Err(KernelError::Config {
                        plugin: entry.plugin.id().to_string(),
                        pointer,
                        message: error.message,
                    }),
                    report,
                );
            }
        }

        // 可选依赖按“服务名”匹配：名字被某个活跃插件在 `provides` 中声明，或
        // 恰好是某个活跃插件的 id，就算满足。可选依赖未满足的插件会被跳过，
        // 并连带不再提供自己的服务，所以要迭代到活跃集合不再收缩为止。
        let mut active = vec![true; entries.len()];
        loop {
            let provided: HashSet<&'static str> = entries
                .iter()
                .enumerate()
                .filter(|(index, _)| active[*index])
                .flat_map(|(_, entry)| entry.plugin.provides().iter().copied())
                .collect();
            let active_ids: HashSet<&'static str> = entries
                .iter()
                .enumerate()
                .filter(|(index, _)| active[*index])
                .map(|(_, entry)| entry.plugin.id())
                .collect();
            let mut changed = false;
            for (index, entry) in entries.iter().enumerate() {
                if !active[index] {
                    continue;
                }
                let missing: Vec<&'static str> = entry
                    .plugin
                    .optional_requires()
                    .iter()
                    .copied()
                    .filter(|name| !provided.contains(name) && !active_ids.contains(name))
                    .collect();
                if !missing.is_empty() {
                    active[index] = false;
                    report.skipped.push(SkippedPlugin {
                        id: entry.plugin.id(),
                        missing,
                    });
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }

        // 指向被跳过插件的排序提示直接丢弃而不是报错：插件确实被挂载了，只是
        // 可选依赖没满足。指向“从未挂载过的 id”的提示仍会在下面报错。
        let active_ids: HashSet<&'static str> = entries
            .iter()
            .enumerate()
            .filter(|(index, _)| active[*index])
            .map(|(_, entry)| entry.plugin.id())
            .collect();
        let known_target =
            |target: &'static str| active_ids.contains(target) || !mounted.contains_key(target);
        let hints: Vec<OrderHint> = hints
            .into_iter()
            .filter(|hint| active_ids.contains(hint.plugin))
            .filter(|hint| hint.before.is_none_or(known_target))
            .filter(|hint| hint.after.is_none_or(known_target))
            .collect();

        let entries: Vec<Mounted> = entries
            .into_iter()
            .zip(active)
            .filter_map(|(entry, active)| active.then_some(entry))
            .collect();
        let mut by_id: HashMap<&'static str, usize> = HashMap::with_capacity(entries.len());
        for (index, entry) in entries.iter().enumerate() {
            by_id.insert(entry.plugin.id(), index);
        }
        for entry in &entries {
            for requirement in entry.plugin.requires() {
                if !by_id.contains_key(requirement) {
                    return (
                        Err(KernelError::UnknownRequirement {
                            plugin: entry.plugin.id().to_string(),
                            missing: (*requirement).to_string(),
                        }),
                        report,
                    );
                }
            }
        }

        let order = match resolve_order(&entries, &by_id, &hints) {
            Ok(order) => order,
            Err(error) => return (Err(error), report),
        };
        let services = Arc::new(Services::new());
        // 整次构建共用一个 scope：所有插件句柄共享它，清理按全局注册顺序登记，
        // 释放时逆序执行。它紧跟 `services` 声明，这样构建失败时先 drop scope
        //（把已登记的清理回滚），再 drop 清理可能访问的服务表。
        let scope = Scope::new();
        let mut applied = Vec::with_capacity(order.len());
        let mut schemas = Vec::with_capacity(order.len());

        for index in order {
            let entry = &entries[index];
            let id = entry.plugin.id();
            let schema = entry.plugin.schema();
            let ctx = Ctx::with_scope(services.clone(), id, scope.clone());
            tracing::debug!(plugin = id, "applying plugin");
            match entry.plugin.apply(&ctx, &entry.config) {
                Ok(()) => {
                    applied.push(id);
                    schemas.push((id, schema));
                }
                Err(source) => {
                    if fail_fast {
                        report.applied = applied;
                        return (
                            Err(KernelError::Apply {
                                id: id.to_string(),
                                source: Box::new(ApplyFailure(source.to_string())),
                            }),
                            report,
                        );
                    }
                    tracing::warn!(plugin = id, error = %source, "plugin failed; continuing");
                    report.failed.push(PluginFailure {
                        id,
                        error: source.to_string(),
                    });
                }
            }
        }

        if !fail_fast && applied.is_empty() && !entries.is_empty() {
            return (
                Err(KernelError::NothingApplied {
                    failed: report.failed.len(),
                    skipped: report.skipped.len(),
                }),
                report,
            );
        }

        report.applied = applied;
        let kernel = Kernel {
            scope,
            services,
            report: report.clone(),
            schemas,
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

fn resolve_order(
    entries: &[Mounted],
    by_id: &HashMap<&'static str, usize>,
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
        for requirement in entry.plugin.requires() {
            let dependency =
                by_id
                    .get(*requirement)
                    .ok_or_else(|| KernelError::UnknownRequirement {
                        plugin: entry.plugin.id().to_string(),
                        missing: (*requirement).to_string(),
                    })?;
            dependencies[index].push(*dependency);
        }
    }

    // 已满足的可选依赖同样让提供方排在使用方之前，效果与硬性依赖一致；未满足
    // 的可选依赖在跳过阶段已处理，不会进到这次排序。
    let mut providers: HashMap<&'static str, usize> = HashMap::new();
    for (index, entry) in entries.iter().enumerate() {
        for name in entry.plugin.provides() {
            providers.entry(*name).or_insert(index);
        }
    }
    for (index, entry) in entries.iter().enumerate() {
        for requirement in entry.plugin.optional_requires() {
            let provider = providers
                .get(*requirement)
                .or_else(|| by_id.get(*requirement));
            if let Some(&dependency) = provider {
                if dependency != index {
                    dependencies[index].push(dependency);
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
                    return Err(KernelError::Cycle(entries[index].plugin.id().to_string()));
                }
                Mark::Fresh => {}
            }
            marks[index] = Mark::Visiting;
            stack.push((index, true));
            for dependency in dependencies[index].iter().rev() {
                match marks[*dependency] {
                    Mark::Visiting => {
                        return Err(KernelError::Cycle(
                            entries[*dependency].plugin.id().to_string(),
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
    //! drust-kernel 的装配测试：依赖排序、错误路径、清理顺序、dispose 语义与 schema 报告。
    use super::*;
    use crate::plugin::Plugin;
    use parking_lot::Mutex;
    use serde_json::{json, Value};

    #[derive(Default)]
    struct Recorder(Mutex<Vec<&'static str>>);

    struct Mark {
        id: &'static str,
        needs: &'static [&'static str],
        fails: bool,
    }

    impl Plugin for Mark {
        fn id(&self) -> &'static str {
            self.id
        }
        fn requires(&self) -> &'static [&'static str] {
            self.needs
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
            let recorder = ctx.require::<Recorder>()?;
            recorder.0.lock().push(self.id);
            assert_eq!(*config, json!({"id": self.id}), "config reaches plugin");
            Ok(())
        }
    }

    fn mark(id: &'static str, needs: &'static [&'static str], fails: bool) -> Mounted {
        Mounted::with_config(Mark { id, needs, fails }, json!({"id": id}))
    }

    fn recorder_plugin() -> Mounted {
        struct Provide;
        impl Plugin for Provide {
            fn id(&self) -> &'static str {
                "recorder"
            }
            fn apply(&self, ctx: &Ctx, _config: &Value) -> Result<()> {
                ctx.provide(Recorder::default());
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
            .mount(mark("c", &["b"], false))
            .mount(mark("b", &["a"], false))
            .mount(mark("a", &[], false))
            .build()
            .expect("kernel builds");

        assert_eq!(kernel.applied(), &["recorder", "a", "b", "c"]);
        let recorder = kernel.get::<Recorder>().expect("recorder");
        assert_eq!(*recorder.0.lock(), vec!["a", "b", "c"]);
    }

    #[test]
    fn unknown_requirement_is_rejected() {
        let error = Builder::default()
            .mount(mark("a", &["nope"], false))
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
            .mount(mark("a", &["b"], false))
            .mount(mark("b", &["a"], false))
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
        assert!(kernel.services().get::<Recorder>().is_none());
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
}
