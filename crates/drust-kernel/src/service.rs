//! 类型化服务契约：把服务身份绑定到 Rust 类型，名字只作诊断。
//!
//! 本文件只定义 [`ServiceKey`]；不负责服务存储（`ctx`）、依赖解析（`kernel`）
//! 或配置校验（`validate`）。关键不变量：两个 key 相等当且仅当它们解析出的
//! `TypeId` 相同；同一个服务类型必须始终使用同一个规范名字（名字漂移只影响诊断
//! 文本）。`TypeId::of` 在 MSRV 1.85 上还不是 const，因此 key 以函数指针保存
//! 取 `TypeId` 的方式，仍可放在 `'static` 常量/切片中。

use std::any::TypeId;
use std::hash::{Hash, Hasher};

/// 一个服务契约的身份：解析按 `type_id`，`name` 只用于错误、报告与文档。
#[derive(Clone, Copy, Debug)]
pub struct ServiceKey {
    name: &'static str,
    type_id: fn() -> TypeId,
}

impl ServiceKey {
    /// 以 Rust 类型 `T` 和可读名字构造一个服务契约。
    ///
    /// 同一服务类型在提供方与消费方必须使用同一个类型 `T`；名字是诊断标签。
    pub const fn of<T: 'static>(name: &'static str) -> Self {
        Self {
            name,
            type_id: type_id_of::<T>,
        }
    }

    /// 服务的可读名字，只用于错误、`missing_optional` 报告、文档与插件页。
    pub const fn name(&self) -> &'static str {
        self.name
    }

    /// 服务的类型身份，依赖解析与去重都以它为准。
    pub fn type_id(&self) -> TypeId {
        (self.type_id)()
    }
}

impl PartialEq for ServiceKey {
    fn eq(&self, other: &Self) -> bool {
        self.type_id() == other.type_id()
    }
}

impl Eq for ServiceKey {}

impl Hash for ServiceKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.type_id().hash(state);
    }
}

fn type_id_of<T: 'static>() -> TypeId {
    TypeId::of::<T>()
}

impl std::fmt::Display for ServiceKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name)
    }
}

#[cfg(test)]
mod tests {
    use super::ServiceKey;

    struct Alpha;
    struct Beta;

    #[test]
    fn identity_is_the_type_not_the_display_name() {
        let named = ServiceKey::of::<Alpha>("alpha");
        let aliased = ServiceKey::of::<Alpha>("alpha-alias");
        let other = ServiceKey::of::<Beta>("alpha");

        assert_eq!(named, aliased);
        assert_ne!(named, other);
        assert_eq!(named.name(), "alpha");
        assert_eq!(other.name(), "alpha");
        assert_eq!(aliased.name(), "alpha-alias");
        assert_eq!(named.to_string(), "alpha");
    }
}
