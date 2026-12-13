//! 插件看到的上下文：类型化服务表 + 清理作用域。
//!
//! 服务按 `TypeId` 存放在类型表里，插件只能取到自己显式请求的类型；另一张按
//! 字符串索引的裸 JSON 表（[`Ctx::provide_raw`]）让第三方插件共享
//! `serde_json::Value` 而无需导出 Rust 类型；第三张按名字索引的 Any 表
//! （[`Ctx::provide_any`]）让第三方插件交换 `Arc<dyn Any + Send + Sync>`
//! 里的富类型而不必让消费方依赖提供方的 crate。每个上下文还持有一个 [`Scope`]：
//! [`Ctx::effect`] 注册的清理回调在作用域释放时按注册逆序各执行一次，服务注册
//! （类型化服务的 `TypeId`/类型名与裸服务 key）也记在所属作用域上。两者叠加
//! 起来才能以插件为单位卸载或热重载。本文件不做依赖排序与配置校验。

use std::any::{type_name, Any, TypeId};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::{Mutex, RwLock};
use serde_json::Value;

use crate::error::{KernelError, Result};

type Service = Arc<dyn Any + Send + Sync>;

/// 注册在 [`Scope`] 上的一个清理回调。
type Effect = Box<dyn FnOnce() + Send + 'static>;

/// 所有上下文句柄共享的服务表。
///
/// 同一生命周期里有两张表：按 [`TypeId`] 索引的类型化服务（由
/// [`Ctx::provide`] 写入）和按字符串索引的裸 JSON 值（由
/// [`Ctx::provide_raw`] 写入）。两个命名空间彼此隔离，裸名字不可能遮蔽类型化
/// 服务，两类服务可以共存。
#[derive(Default)]
pub struct Services {
    map: RwLock<HashMap<TypeId, Service>>,
    raw: RwLock<HashMap<String, Value>>,
    // 具名富类型服务：名字由提供方定义，消费方用同一名字 downcast。与类型化表
    // 分开是为了允许“不导出类型”的跨 crate 协作；与 JSON 裸表分开是因为值不是
    // `Value` 而是任意 `Arc<dyn Any>`。
    any: RwLock<HashMap<&'static str, Service>>,
}

impl Services {
    /// 创建空表。
    pub fn new() -> Self {
        Self::default()
    }

    /// 存入一个服务，替换同类型的旧值。
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) {
        self.map.write().insert(TypeId::of::<T>(), Arc::new(value));
    }

    /// 存入一个已共享的服务。
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        self.map.write().insert(TypeId::of::<T>(), value);
    }

    /// 按类型取服务。
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        let stored = self.map.read().get(&TypeId::of::<T>())?.clone();
        stored.downcast::<T>().ok()
    }

    /// 存入一个具名裸值。
    ///
    /// 同名后写覆盖先写（last writer wins）。这张表没有类型，内核无法检查
    /// 两个插件对同名值的结构理解是否一致。
    pub fn provide_raw(&self, name: &str, value: Value) {
        self.raw.write().insert(name.to_string(), value);
    }

    /// 取一个具名裸值，没有则返回 `None`。
    pub fn get_raw(&self, name: &str) -> Option<Value> {
        self.raw.read().get(name).cloned()
    }

    /// 当前已注册的裸服务名，按字典序排序。
    pub fn raw_names(&self) -> Vec<String> {
        let mut names: Vec<String> = self.raw.read().keys().cloned().collect();
        names.sort();
        names
    }

    /// 存入一个具名富类型服务（`Arc<dyn Any + Send + Sync>`）。
    ///
    /// 与 [`Services::provide_raw`] 的区别是值不必是 JSON，适合传递计数器、句柄、
    /// 回调注册表之类不适合序列化的共享对象。同名后写覆盖先写。
    pub fn provide_any(&self, name: &'static str, value: Service) {
        self.any.write().insert(name, value);
    }

    /// 按名字取富类型服务并用类型 `T` downcast；名字不存在或类型不符都返回 `None`。
    pub fn get_any<T: Any + Send + Sync>(&self, name: &'static str) -> Option<Arc<T>> {
        let stored = self.any.read().get(name)?.clone();
        stored.downcast::<T>().ok()
    }

    /// 当前已注册的具名富类型服务名，按字典序排序。
    pub fn any_names(&self) -> Vec<&'static str> {
        let mut names: Vec<&'static str> = self.any.read().keys().copied().collect();
        names.sort_unstable();
        names
    }

    /// 移除全部已注册服务。
    ///
    /// 内核 dispose 时会在插件清理回调之后调用它，从而撤销 [`Ctx::provide`]
    /// 提供的服务。值先被移出锁再析构，这样服务的析构函数不会和这张表互相
    /// 死锁。
    pub fn clear(&self) {
        let typed = std::mem::take(&mut *self.map.write());
        let raw = std::mem::take(&mut *self.raw.write());
        let any = std::mem::take(&mut *self.any.write());
        drop(typed);
        drop(raw);
        drop(any);
    }

    /// 复制当前两张表。值都是共享指针或小型 JSON，克隆很便宜。
    pub(crate) fn snapshot(&self) -> ServicesSnapshot {
        ServicesSnapshot {
            map: self.map.read().clone(),
            raw: self.raw.read().clone(),
            any: self.any.read().clone(),
        }
    }

    /// 用快照替换当前两张表。
    ///
    /// 热重载失败时用它把服务表恢复到重载前：新 apply 期间写入的任何服务（包括
    /// 覆盖旧值的条目）都会被撤销。被换下来的旧值先移出锁再析构，避免服务析构时
    /// 与表互相死锁。
    pub(crate) fn restore(&self, snapshot: ServicesSnapshot) {
        let typed = std::mem::replace(&mut *self.map.write(), snapshot.map);
        let raw = std::mem::replace(&mut *self.raw.write(), snapshot.raw);
        let any = std::mem::replace(&mut *self.any.write(), snapshot.any);
        drop(typed);
        drop(raw);
        drop(any);
    }

    /// 按作用域登记过的标识移除服务。
    ///
    /// 这是热重载里“旧实例退场”的一步：类型化服务按 [`TypeId`] 移除，裸服务按
    /// key 移除。服务表是 last-writer-wins 的、不记录来源，因此若别的插件后来
    /// 覆盖过同名服务，那次覆盖也会被移除。
    pub(crate) fn remove_registered(&self, scope: &Scope) {
        for (type_id, type_name) in scope.typed_registrations() {
            if self.map.write().remove(&type_id).is_some() {
                tracing::trace!(service = type_name, "removed typed service on reload");
            }
        }
        for name in scope.raw_registrations() {
            self.raw.write().remove(&name);
        }
        for name in scope.any_registrations() {
            self.any.write().remove(name);
        }
    }
}

/// 服务表的一份快照：热重载失败时用来整表回滚。
pub(crate) struct ServicesSnapshot {
    map: HashMap<TypeId, Service>,
    raw: HashMap<String, Value>,
    any: HashMap<&'static str, Service>,
}

/// 一个作用域上登记过的服务贡献，用于热重载时按插件撤销。
///
/// 只记录标识——类型化服务记 [`TypeId`] 与类型名，裸服务记 key——不保留服务值。
/// 同一标识在一个作用域里只记录一次。
#[derive(Default)]
struct Registrations {
    typed: Mutex<Vec<(TypeId, &'static str)>>,
    raw: Mutex<Vec<String>>,
    any: Mutex<Vec<&'static str>>,
}

impl Registrations {
    fn record_typed<T: 'static>(&self) {
        let mut typed = self.typed.lock();
        if !typed.iter().any(|(id, _)| *id == TypeId::of::<T>()) {
            typed.push((TypeId::of::<T>(), type_name::<T>()));
        }
    }

    fn record_raw(&self, name: &str) {
        let mut raw = self.raw.lock();
        if !raw.iter().any(|known| known == name) {
            raw.push(name.to_string());
        }
    }

    fn record_any(&self, name: &'static str) {
        let mut any = self.any.lock();
        if !any.contains(&name) {
            any.push(name);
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

    /// 记录一次类型化服务注册；由 [`Ctx`] 的 `provide` 系列调用。
    pub(crate) fn record_typed<T: 'static>(&self) {
        self.state.registrations.record_typed::<T>();
    }

    /// 记录一次裸服务注册；由 [`Ctx::provide_raw`] 调用。
    pub(crate) fn record_raw(&self, name: &str) {
        self.state.registrations.record_raw(name);
    }

    /// 记录一次具名富类型服务注册；由 [`Ctx::provide_any`] 调用。
    pub(crate) fn record_any(&self, name: &'static str) {
        self.state.registrations.record_any(name);
    }

    /// 本作用域登记过的类型化服务（`TypeId` 与类型名），按首次注册顺序。
    pub(crate) fn typed_registrations(&self) -> Vec<(TypeId, &'static str)> {
        self.state.registrations.typed.lock().clone()
    }

    /// 本作用域登记过的裸服务 key，按首次注册顺序。
    pub(crate) fn raw_registrations(&self) -> Vec<String> {
        self.state.registrations.raw.lock().clone()
    }

    /// 本作用域登记过的具名富类型服务名，按首次注册顺序。
    pub(crate) fn any_registrations(&self) -> Vec<&'static str> {
        self.state.registrations.any.lock().clone()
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
}

impl Ctx {
    /// 为一个插件创建句柄，并持有独立的清理作用域。
    pub fn new(services: Arc<Services>, plugin_id: &'static str) -> Self {
        Self {
            services,
            plugin_id,
            scope: Scope::new(),
        }
    }

    /// 创建一个把清理回调与服务登记都记到既有作用域上的句柄。
    pub(crate) fn with_scope(
        services: Arc<Services>,
        plugin_id: &'static str,
        scope: Scope,
    ) -> Self {
        Self {
            services,
            plugin_id,
            scope,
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

    /// 注册一个其他插件可以请求的服务。
    ///
    /// 注册同时记到本句柄的作用域上，内核重载该插件时按登记撤销服务。
    pub fn provide<T: Send + Sync + 'static>(&self, value: T) {
        self.scope.record_typed::<T>();
        self.services.provide(value);
    }

    /// 注册一个供调用方共享的服务。
    pub fn provide_arc<T: Send + Sync + 'static>(&self, value: Arc<T>) {
        self.scope.record_typed::<T>();
        self.services.provide_arc(value);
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

    /// 注册一个具名裸服务。
    ///
    /// 裸服务让插件用字符串 key 共享任意 JSON 值，不必导出 Rust 类型。它和
    /// [`Ctx::provide`] 写入的类型化服务分属两张表，永远不会冲突。
    pub fn provide_raw(&self, name: &str, value: Value) {
        self.scope.record_raw(name);
        self.services.provide_raw(name, value);
    }

    /// 取一个具名裸服务，没有则返回 `None`。
    ///
    /// 返回值是从表里克隆出来的，调用方无法就地修改共享条目；要发布新值必须
    /// 重新调用 [`Ctx::provide_raw`]。裸值预期是小型配置或状态快照，所以克隆
    /// 可以接受。
    pub fn get_raw(&self, name: &str) -> Option<Value> {
        self.services.get_raw(name)
    }

    /// 注册一个具名富类型服务。
    ///
    /// 消费方不必依赖提供方 crate：双方约定一个稳定的字符串名字，提供方把
    /// `Arc<Counter>` 之类的共享对象放进来，消费方用 [`Ctx::get_any`] 取回并
    /// downcast。注册同样记进作用域，热重载时按名字撤销。
    pub fn provide_any(&self, name: &'static str, value: Arc<dyn Any + Send + Sync>) {
        self.scope.record_any(name);
        self.services.provide_any(name, value);
    }

    /// 按名字取富类型服务并 downcast；名字不存在或类型不符返回 `None`。
    pub fn get_any<T: Any + Send + Sync>(&self, name: &'static str) -> Option<Arc<T>> {
        self.services.get_any::<T>(name)
    }
}
