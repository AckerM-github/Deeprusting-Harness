//! 预设加载与装配过程中的失败。
//!
//! 每个变体都尽量带上层文件路径等上下文，宿主可直接展示而不必再猜。
//! 本文件只有错误类型，不含加载逻辑，也不做 IO。

use std::path::PathBuf;

use thiserror::Error;

use drust_kernel::{BundleError, KernelError};

/// 加载预设时可能出现的失败。
///
/// 每个变体都尽量携带足以定位到出错层文件的上下文，方便宿主直接报告。
#[derive(Debug, Error)]
pub enum PresetError {
    /// 预设文件存在但读取失败。
    #[error("failed to read preset file {path}: {source}")]
    Io {
        /// 读不了的文件。
        path: PathBuf,
        /// 操作系统层的失败原因。
        #[source]
        source: std::io::Error,
    },
    /// 预设层文件不是合法 TOML，或其行无法组合成 kernel
    /// （非法 id、未知排序目标、critical 工厂缺失、插件配置被拒）。
    #[error("invalid preset file {path}: {message}")]
    Toml {
        /// 失败所属的文件。
        path: PathBuf,
        /// 失败的英文描述（底层错误文本原样透传）。
        message: String,
    },
    /// 没有任何内置预设叫这个名字。
    #[error("unknown preset {name:?}; built-in presets are \"standard\" and \"minimal\"")]
    UnknownPreset {
        /// 请求的预设名。
        name: String,
    },
    /// 组合内嵌预设失败；没有用户文件可归因。
    #[error(transparent)]
    Bundle(#[from] BundleError),
    /// kernel 应用插件失败。
    #[error(transparent)]
    Kernel(#[from] KernelError),
    /// 装配出的 kernel 没有提供预设所需的服务。
    #[error("preset requires service {service}, which the kernel does not provide")]
    MissingService {
        /// 缺失服务的类型名。
        service: &'static str,
    },
    /// 预设层共享的锁在注册/读取工具期间被 poison。
    #[error("a lock shared by the preset layer was poisoned")]
    Poisoned,
}
