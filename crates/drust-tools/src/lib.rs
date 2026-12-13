//! 工具接缝（tool seam）：定义“工具是什么”，以及一个会话如何持有一组工具。
//!
//! 本文件只做模块声明与导出，不实现任何具体工具。
//! 具体工具放在 `drust-tools-builtin`；本 crate 刻意不碰文件系统与进程，
//! 这样宿主可以整套餐换掉工具集，而不必依赖内置实现。

mod error;
mod registry;
mod tool;

/// 工具层错误类型与结果别名。
pub use error::{Result, ToolError};
/// 一个会话的工具表（按名字索引，顺序确定）。
pub use registry::Registry;
/// 工具 trait、调用上下文、结果/副作用类型与名字校验。
pub use tool::{valid_tool_name, Tool, ToolContext, ToolEffect, ToolOutcome, ToolSpecView};
