//! 程序与宿主工具之间的桥：程序里每一次工具调用都回到宿主执行。
//!
//! [`ToolBridge`] 是给 [`CodeRunner`](crate::CodeRunner) 用的抽象：runner 只负责
//! 把「调用 → 结果」搬进程序，不碰注册表；具体实现 `RegistryBridge` 由
//! `PtcExecutor` 构造，逐次喂进当前调用的 `ToolContext`、取消标志与白名单。
//! 审批不在这里（上层决定后再把 `run_code` 递进来），沙箱也不在这里（由
//! `ToolContext` 携带的 sandbox 实现执行）。

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use drust_tools::{Registry, ToolContext};
use serde_json::Value;

use crate::error::{PtcError, Result};

/// 一次工具调用回灌给程序的结果。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolReply {
    /// 回灌的正文（工具结果或错误消息）。
    pub content: String,
    /// 为真表示工具以错误结果结束；runner 应让程序以抛出/失败的形式看到它。
    pub is_error: bool,
}

/// 程序发起一次工具调用时回调宿主的接口。
#[async_trait]
pub trait ToolBridge: Send + Sync {
    /// 用 `arguments` 调用名为 `name` 的工具，返回要回灌给程序的结果。
    ///
    /// # Errors
    ///
    /// 工具不在白名单返回 [`PtcError::ToolNotAllowed`]；turn 已取消返回
    /// [`PtcError::Cancelled`]；注册表执行失败返回 [`PtcError::Tool`]。
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolReply>;
}

/// 每次 `run_code` 调用构造的桥：工具白名单 + 当前调用的上下文与取消标志。
pub(crate) struct RegistryBridge {
    tools: Registry,
    allowed: BTreeSet<String>,
    ctx: ToolContext,
    cancel: Arc<AtomicBool>,
}

impl RegistryBridge {
    /// 以本次调用的注册表、白名单、上下文与取消标志构造桥。
    pub(crate) fn new(
        tools: Registry,
        allowed: BTreeSet<String>,
        ctx: ToolContext,
        cancel: Arc<AtomicBool>,
    ) -> Self {
        Self {
            tools,
            allowed,
            ctx,
            cancel,
        }
    }
}

#[async_trait]
impl ToolBridge for RegistryBridge {
    async fn call_tool(&self, name: &str, arguments: Value) -> Result<ToolReply> {
        if !self.allowed.contains(name) {
            // 放行集默认是空的：没显式放行的工具，程序一律碰不到。
            return Err(PtcError::ToolNotAllowed(name.to_string()));
        }
        if self.cancel.load(Ordering::Relaxed) {
            return Err(PtcError::Cancelled);
        }
        match self.tools.call(name, arguments, &self.ctx).await {
            Ok(outcome) => Ok(ToolReply {
                content: outcome.content,
                is_error: outcome.is_error,
            }),
            Err(err) => Err(PtcError::Tool(err.to_string())),
        }
    }
}
