//! 插件看到的上下文：类型化服务表 + 清理作用域。
//!
//! 服务按 `TypeId` 存放。[`Ctx`] 绑定插件 id 与它在 `Plugin::provides` 里声明的
//! 契约：构建期只能写入已声明服务，不能重复提供或覆盖其他 owner；内核构建成功后
//! 服务表 seal，晚到的 `Ctx::provide` 被拒绝。raw/any 不再属于核心服务表。
//! [`Scope`] 只记录清理回调与已注册标识，用于失败回滚、卸载与 Q3 待定的 reload；
//! 本文件不做依赖排序与配置校验。

use std::any::{type_name, Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};

use crate::error::{KernelError, Result};
use crate::service::ServiceKey;

type Service = Arc<dyn Any + Send + Sync>;

#[derive(Clone)]
struct ServiceEntry {
    owner: &'static str,
    value: Service,
}

/// 所有上下文句柄共享的类型化服务表。
///
/// 只保留类型化服务这一条核心通道；每个 `TypeId` 至多一个 owner。`provide`
/// 系列返回错误而不是覆盖旧值；构建成功后的 `seal` 让晚到的写入失败。
#[derive(Default)]
pub struct Services {
    map: RwLock<HashMap<TypeId, ServiceEntry>>,
    sealed: AtomicBool,
}

impl Services {
    /// 创建空表（未 seal）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 为独立上下文/预设工具预检直接预置一个类型化服务。
    ///
    /// 这条路径不经过 `Plugin::provides` 声明校验，只用于没有内核构建流程的
    /// standalone 场景；内核装配必须经 [`Ctx::provide`] 进入契约检查。
    ///
    /// # Errors
    ///
    /// 表已 seal 或同一类型已有 owner 时返回错误，不再后写覆盖。
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) -> Result<()> {
        self.insert(
            TypeId::of::<T>(),
            type_name::<T>(),
            Arc::new(value),
            "<direct>",
            false,
        )
    }

    /// 与 [`Services::provide`] 相同，但接收已共享的服务。
    ///
    /// # Errors
    ///
    /// 表已 seal 或同一类型已有 owner 时返回错误。
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) -> Result<()> {
        let value: Service = value;
        self.insert(
            TypeId::of::<T>(),
            type_name::<T>(),
            value,
            "<direct>",
            false,
        )
    }

    /// 按类型取服务。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let stored = self.map.read().get(&TypeId::of::<T>())?.value.clone();
        stored.downcast::<T>().ok()
    }

    /// 把一个服务写入表；检查 seal、重复/覆盖，并记录 owner。
    pub(crate) fn insert(
        &self,
        type_id: TypeId,
        service: &'static str,
        value: Service,
        owner: &'static str,
        allow_sealed: bool,
    ) -> Result<()> {
        if !allow_sealed && self.sealed.load(Ordering::SeqCst) {
            return Err(KernelError::ServiceTableSealed {
                plugin: owner.to_string(),
                service: service.to_string(),
            });
        }
        let mut map = self.map.write();
        if let Some(existing) = map.get(&type_id) {
            return Err(KernelError::ServiceAlreadyProvided {
                service: service.to_string(),
                owner: existing.owner.to_string(),
                plugin: owner.to_string(),
            });
        }
        map.insert(type_id, ServiceEntry { owner, value });
        Ok(())
    }

    /// 构建完成后封住服务表；晚到的普通 `Ctx::provide` 会被拒绝。
    pub(crate) fn seal(&self) {
        self.sealed.store(true, Ordering::SeqCst);
    }

    /// 服务表是否已 seal。
    pub(crate) fn is_sealed(&self) -> bool {
        self.sealed.load(Ordering::SeqCst)
    }

    /// 移除全部已注册服务。
    ///
    /// 内核 dispose 时会在插件清理回调之后调用它，从而撤销 [`Ctx::provide`]
    /// 提供的服务。值先被移出锁再析构，这样服务的析构函数不会和这张表互相
    /// 死锁。
    pub fn clear(&self) {
        let typed = std::mem::take(&mut *self.map.write());
        drop(typed);
    }

    /// 复制当前服务表；reload 失败时用来整表回滚。
    pub(crate) fn snapshot(&self) -> ServicesSnapshot {
        ServicesSnapshot {
            map: self.map.read().clone(),
        }
    }

    /// 用快照恢复服务表。被换下来的旧值先移出锁再析构。
    pub(crate) fn restore(&self, snapshot: ServicesSnapshot) {
        let typed = std::mem::replace(&mut *self.map.write(), snapshot.map);
        drop(typed);
    }

    /// 按作用域登记过的类型移除服务。
    ///
    /// 同类型只允许一个 owner，且插件不能覆盖别人的服务，因此这里按 TypeId 移除
    /// 就等价于撤销该作用域自己的贡献。
    pub(crate) fn remove_registered(&self, scope: &Scope) {
        for (type_id, type_name) in scope.typed_registrations() {
            if self.map.write().remove(&type_id).is_some() {
                tracing::trace!(service = type_name, "removed typed service");
            }
        }
    }
}

/// 服务表的一份快照：reload 失败时用来整表回滚。
pub(crate) struct ServicesSnapshot {
    map: HashMap<TypeId, ServiceEntry>,
}

/// 一个作用域上登记过的服务贡献，用于失败回滚与卸载时按插件撤销。
///
/// 只记录标识（`TypeId` 与类型名），不保留服务值；同一标识在一个作用域里只
/// 记录一次。
#[derive(Default)]
struct Registrations {
    typed: Mutex<Vec<(TypeId, &'static str)>>,
}

impl Registrations {
    fn record_typed<T: 'static>(&self) {
        let mut typed = self.typed.lock();
        if !typed.iter().any(|(id, _)| *id == TypeId::of::<T>()) {
            typed.push((TypeId::of::<T>(), type_name::<T>()));
        }
    }
}

struct ScopeState {
    effects: Mutex<Vec<Effect>>,
    registrations: Registrations,
    disposed: AtomicBool,
}

impl ScopeState {
    fn new() -> Self {
        Self {
            effects: Mutex::new(Vec::new()),
            registrations: Registrations::default(),
            disposed: AtomicBool::new(false),
        }
    }

    fn run(&self) {
        if self.disposed.swap(true, Ordering::SeqCst) {
            return;
        }
        let effects = std::mem::take(&mut *self.effects.lock());
        for effect in effects.into_iter().rev() {
            effect();
        }
    }
}

impl Drop for ScopeState {
    fn drop(&mut self) {
        self.run();
    }
}

type Effect = Box<dyn FnOnce() + Send + 'static>;

/// 一组按注册逆序执行的清理回调。
///
/// 作用域克隆开销很小，所有克隆共享同一组回调与同一个 disposed 标志，因此在
/// 任意克隆上调用 [`Scope::dispose`] 都只会执行一次回调。最后一个克隆被丢弃
/// 时回调也会执行，所以即使忘了显式 dispose，作用域也能当挂载守卫用。
#[derive(Clone)]
pub struct Scope {
    state: Arc<ScopeState>,
}

impl Default for Scope {
    fn default() -> Self {
        Self::new()
    }
}

impl Scope {
    /// 创建一个空的、未释放的作用域。
    pub fn new() -> Self {
        Self {
            state: Arc::new(ScopeState::new()),
        }
    }

    /// 注册一个清理回调。
    ///
    /// 回调按注册逆序执行：最后注册的最先运行。往已释放的作用域上注册会立即
    /// 执行该回调，因此迟到的注册不会被泄漏。
    pub fn effect(&self, cleanup: impl FnOnce() + Send + 'static) {
        if self.state.disposed.load(Ordering::SeqCst) {
            cleanup();
            return;
        }
        let mut effects = self.state.effects.lock();
        // dispose 先换标志再拿锁；这里持锁复查，使并发注册要么排在清理之后
        // 立即执行，要么被正常收进列表，绝不会丢失。
        if self.state.disposed.load(Ordering::SeqCst) {
            drop(effects);
            cleanup();
            return;
        }
        effects.push(Box::new(cleanup));
    }

    /// 记录一次类型化服务注册；由 [`Ctx::provide`] 成功写入后调用。
    pub(crate) fn record_typed<T: 'static>(&self) {
        self.state.registrations.record_typed::<T>();
    }

    /// 本作用域成功注册过的类型化服务（`TypeId` 与类型名），按首次记录顺序。
    pub(crate) fn typed_registrations(&self) -> Vec<(TypeId, &'static str)> {
        self.state.registrations.typed.lock().clone()
    }

    /// 仍在等待执行的回调数量。
    pub fn len(&self) -> usize {
        self.state.effects.lock().len()
    }

    /// 是否没有待执行的回调。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 回调是否已经（或正在）执行过。
    pub fn is_disposed(&self) -> bool {
        self.state.disposed.load(Ordering::SeqCst)
    }

    /// 按注册逆序执行全部已注册回调。
    ///
    /// 幂等：后续调用与最后的 [`Drop`] 都不再做任何事。共享作用域的回调只会
    /// 执行一次，与哪个克隆先释放无关。
    pub fn dispose(self) {
        self.state.run();
    }
}

/// 插件用来登记自己贡献的句柄。
#[derive(Clone)]
pub struct Ctx {
    services: Arc<Services>,
    plugin_id: &'static str,
    scope: Scope,
    declared: &'static [ServiceKey],
    allow_sealed: bool,
}

impl Ctx {
    /// 为一个 standalone 插件创建句柄，并持有独立的清理作用域。
    ///
    /// 没有声明契约的上下文不能通过 [`Ctx::provide`] 写服务；需要提供服务的
    /// 内核插件由 kernel 用其 `Plugin::provides()` 构造上下文。
    pub fn new(services: Arc<Services>, plugin_id: &'static str) -> Self {
        Self {
            services,
            plugin_id,
            scope: Scope::new(),
            declared: &[],
            allow_sealed: false,
        }
    }

    /// 创建一个把清理回调与服务登记都记到既有作用域上的句柄。
    pub(crate) fn with_scope(
        services: Arc<Services>,
        plugin_id: &'static str,
        scope: Scope,
        declared: &'static [ServiceKey],
    ) -> Self {
        Self {
            services,
            plugin_id,
            scope,
            declared,
            allow_sealed: false,
        }
    }

    /// reload 内部使用的上下文：允许在已 seal 的表上重建目标插件的服务。
    pub(crate) fn with_scope_for_reload(
        services: Arc<Services>,
        plugin_id: &'static str,
        scope: Scope,
        declared: &'static [ServiceKey],
    ) -> Self {
        Self {
            services,
            plugin_id,
            scope,
            declared,
            allow_sealed: true,
        }
    }

    /// 持有该句柄的插件 id。
    pub fn plugin_id(&self) -> &'static str {
        self.plugin_id
    }

    /// 为这个插件添加的所有东西登记清理回调。
    ///
    /// 内核 dispose 时按注册逆序执行这些回调，插件因此能在卸载或热重载时撤销
    /// 自己的贡献。释放之后注册会立即执行回调。
    pub fn effect(&self, cleanup: impl FnOnce() + Send + 'static) {
        self.scope.effect(cleanup);
    }

    /// 本句柄与构建它的内核共享的清理作用域。
    pub fn scope(&self) -> &Scope {
        &self.scope
    }

    /// 注册一个服务。成功提供要求：构建期未 seal、服务在 `Plugin::provides`
    /// 声明过、该类型还没有 owner；成功写入后才记入作用域。
    ///
    /// # Errors
    ///
    /// - [`KernelError::ServiceTableSealed`]：内核构建已完成；
    /// - [`KernelError::UndeclaredProvide`]：服务不在本插件的 `provides()` 中；
    /// - [`KernelError::ServiceAlreadyProvided`]：同类型已被提供（含重复提供）。
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) -> Result<()> {
        self.provide_service::<T>(TypeId::of::<T>(), type_name::<T>(), Arc::new(value))
    }

    /// 注册一个已共享的服务；检查与 [`Ctx::provide`] 相同。
    ///
    /// # Errors
    ///
    /// 同 [`Ctx::provide`]。
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) -> Result<()> {
        let value: Service = value;
        self.provide_service::<T>(TypeId::of::<T>(), type_name::<T>(), value)
    }

    fn provide_service<T: Send + Sync + 'static>(
        &self,
        type_id: TypeId,
        type_name: &'static str,
        value: Service,
    ) -> Result<()> {
        let declared = self
            .declared
            .iter()
            .copied()
            .find(|key| key.type_id() == type_id);
        if !self.allow_sealed && self.services.is_sealed() {
            let service = declared.map(|key| key.name()).unwrap_or(type_name);
            return Err(KernelError::ServiceTableSealed {
                plugin: self.plugin_id.to_string(),
                service: service.to_string(),
            });
        }
        let Some(key) = declared else {
            return Err(KernelError::UndeclaredProvide {
                plugin: self.plugin_id.to_string(),
                service: type_name.to_string(),
            });
        };
        self.services.insert(
            type_id,
            key.name(),
            value,
            self.plugin_id,
            self.allow_sealed,
        )?;
        self.scope.record_typed::<T>();
        Ok(())
    }

    /// 按类型取服务，没有则返回 `None`。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.services.get::<T>()
    }

    /// 取一个插件不可或缺的服务。
    pub fn require<T: Send + Sync + 'static>(&self) -> Result<Arc<T>> {
        self.get::<T>().ok_or(KernelError::MissingService {
            service: type_name::<T>(),
        })
    }

    /// 某个服务是否已注册。
    pub fn has<T: Send + Sync + 'static>(&self) -> bool {
        self.services.get::<T>().is_some()
    }
}
