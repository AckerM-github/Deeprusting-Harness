//! 插件的定义。
//!
//! 一个插件由五部分组成（对齐 DSH）：稳定 id、硬依赖服务列表、可选依赖服务列表、
//! 配置 JSON Schema，以及通过 [`Ctx`] 注册服务、工具或钩子的 `apply`。
//! 本文件只定义接口与挂载容器，不负责依赖排序（`kernel`）与配置校验
//! （`validate`）。

use serde_json::Value;

use crate::ctx::Ctx;
use crate::error::Result;
use crate::service::ServiceKey;

/// 一个能力单元：内核装配与依赖排序的最小单位。
pub trait Plugin: Send + Sync {
    /// 稳定 id，用于配置与诊断输出。
    fn id(&self) -> &'static str;

    /// 必须先于本插件应用的 service 契约。
    ///
    /// 硬依赖缺失会直接中止构建；若插件缺少某项能力仍能工作，改用
    /// [`Plugin::optional_requires`]。
    fn requires(&self) -> &'static [ServiceKey] {
        &[]
    }

    /// 本插件可以使用、但不强求存在的 service 契约。
    ///
    /// 满足的条件：其他插件在 [`Plugin::provides`] 里声明了同一 `TypeId`。不满足
    /// 时内核**不会跳过本插件**：插件照常 `apply`，自行用
    /// [`Ctx::get`](crate::Ctx::get) 判断能力是否可用并选择降级行为；缺失的可读
    /// 名字记进 [`BuildReport::missing_optional`](crate::BuildReport)，绝不让构建
    /// 失败。
    ///
    /// 满足的可选依赖和硬依赖一样，会把对应提供方排在本插件之前；不满足时只是
    /// 不加排序边。
    fn optional_requires(&self) -> &'static [ServiceKey] {
        &[]
    }

    /// 本插件应用后提供的 service 契约。
    ///
    /// 内核用它匹配其他插件的 `requires`/`optional_requires` 并决定应用顺序；
    /// 宿主也用于诊断与设置页。声明按 `TypeId` 匹配，`name` 只作可读标签。声明
    /// 必须与 `apply` 实际通过 [`Ctx::provide`](crate::Ctx::provide) 写入的类型化
    /// 服务一致：内核构建期会拒绝未声明/重复写入，并在 apply 后对照声明与实际
    /// 集合（[`KernelError::ProvidesMismatch`](crate::KernelError)）。条件提供
    /// 必须在这个方法里返回实际会提供的子集（例如 team 在 subagents=false 时为空，
    /// goal 依赖 session 时声明为硬依赖）。
    fn provides(&self) -> &'static [ServiceKey] {
        &[]
    }

    /// 本插件配置节对应的 JSON Schema（可选）。
    fn schema(&self) -> Option<Value> {
        None
    }

    /// 注册本插件贡献的全部能力。
    fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()>;
}

/// 一个已应用插件的服务契约快照，供宿主诊断与测试读取。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PluginContract {
    /// 插件 id。
    pub id: &'static str,
    /// 本插件声明的服务契约。
    pub provides: &'static [ServiceKey],
    /// 本插件的硬依赖服务契约。
    pub requires: &'static [ServiceKey],
    /// 本插件的可选依赖服务契约。
    pub optional_requires: &'static [ServiceKey],
}

/// 挂载进内核的插件及其配置。
pub struct Mounted {
    /// 插件本体。
    pub plugin: Box<dyn Plugin>,
    /// 该插件的配置节。
    pub config: Value,
}

impl Mounted {
    /// 以空配置挂载插件。
    pub fn bare(plugin: impl Plugin + 'static) -> Self {
        Self {
            plugin: Box::new(plugin),
            config: Value::Object(Default::default()),
        }
    }

    /// 带配置节挂载插件。
    pub fn with_config(plugin: impl Plugin + 'static, config: Value) -> Self {
        Self {
            plugin: Box::new(plugin),
            config,
        }
    }
}
