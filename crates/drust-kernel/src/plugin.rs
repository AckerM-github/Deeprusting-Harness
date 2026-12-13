//! 插件的定义。
//!
//! 一个插件由五部分组成（对齐 DSH）：稳定 id、硬依赖列表、可选依赖列表、
//! 配置 JSON Schema，以及通过 [`Ctx`] 注册服务、工具或钩子的 `apply`。
//! 本文件只定义接口与挂载容器，不负责依赖排序（`kernel`）与配置校验
//! （`validate`）。

use serde_json::Value;

use crate::ctx::Ctx;
use crate::error::Result;

/// 一个能力单元：内核装配与依赖排序的最小单位。
pub trait Plugin: Send + Sync {
    /// 稳定 id，用于配置与诊断输出。
    fn id(&self) -> &'static str;

    /// 必须先于本插件应用的插件 id。
    ///
    /// 硬依赖缺失会直接中止构建；若插件缺少某项能力仍能工作，改用
    /// [`Plugin::optional_requires`]。
    fn requires(&self) -> &'static [&'static str] {
        &[]
    }

    /// 本插件可以使用、但不强求存在的服务名。
    ///
    /// 名字满足的条件：其他插件在 [`Plugin::provides`] 里声明了它，或者它本身
    /// 是一个已挂载插件的 id。不满足时内核**不会跳过本插件**：插件照常 `apply`，
    /// 自行用 [`Ctx::get`](crate::Ctx::get) 判断能力是否可用并选择降级行为；
    /// 缺失的名字记进 [`BuildReport::missing_optional`](crate::BuildReport)，
    /// 绝不让构建失败。
    ///
    /// 满足的可选依赖和硬依赖一样，会把对应提供方排在本插件之前；不满足时只是
    /// 不加排序边。
    fn optional_requires(&self) -> &'static [&'static str] {
        &[]
    }

    /// 本插件应用后会注册的服务名。
    ///
    /// 内核用它匹配其他插件的可选依赖，宿主也可用于诊断与设置页。这些名字是
    /// 声明式的：不要求真的通过 [`Ctx::provide_raw`](crate::Ctx::provide_raw)
    /// 注册，虽然那是共享裸服务的常规做法。
    fn provides(&self) -> &'static [&'static str] {
        &[]
    }

    /// 本插件配置节对应的 JSON Schema（可选）。
    fn schema(&self) -> Option<Value> {
        None
    }

    /// 注册本插件贡献的全部能力。
    fn apply(&self, ctx: &Ctx, config: &Value) -> Result<()>;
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
