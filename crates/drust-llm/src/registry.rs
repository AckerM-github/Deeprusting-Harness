//! provider 注册表的门面。
//!
//! 在此重导出，使 runtime 与各 CLI 共用同一条 provider 选择导入路径，而实现
//! 仍留在 crate::spec。本文件不包含任何逻辑。

pub use crate::spec::{
    provider_row_schema, ProviderFactory, ProviderMetadata, ProviderRegistry, ProviderSpec,
};
