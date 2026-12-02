//! Tool seam: what a tool is and how a session keeps a set of them.
//!
//! Concrete tools live in `drust-tools-builtin`; this crate stays free of
//! filesystem and process access so a host can supply its own tool set.

mod error;
mod registry;
mod tool;

pub use error::{Result, ToolError};
pub use registry::Registry;
pub use tool::{valid_tool_name, Tool, ToolContext, ToolEffect, ToolOutcome, ToolSpecView};
