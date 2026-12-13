//! 工具接缝（tool seam）的核心定义。
//!
//! 一个工具 = 名字 + 参数的 JSON Schema + 一个 async 调用。
//! 它不知道模型，也不知道会话日志：只返回正文与可选副作用，
//! 由 turn 循环负责把结果写成 `tool.result` 事件（工具自身不写日志，见 B6）。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use serde_json::Value;

use crate::error::Result;

/// 工具要求 loop 额外记录的一条会话级事实（正文之外）。
///
/// 工具层不碰日志：只给出事件 kind 和载荷，是否允许写这种事件由 loop 决定。
/// 这是“工具不写日志”约束（B6）的具体形状。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolEffect {
    /// 期望写入的事件类型，例如 `todo.written`。
    pub kind: String,
    /// 事件载荷，已按会话 schema 的形状拼好。
    pub data: Value,
}

impl ToolEffect {
    /// 构造一条 kind 为 `kind`、载荷为 `data` 的副作用记录。
    pub fn new(kind: impl Into<String>, data: Value) -> Self {
        Self {
            kind: kind.into(),
            data,
        }
    }
}

/// 一次工具调用产出的东西。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolOutcome {
    /// 模型会看到的正文。
    pub content: String,
    /// 为真表示正文描述的是失败而不是结果；loop 据此写 `is_error`。
    pub is_error: bool,
    /// 工具结果之后应由 loop 追加记录的事实。
    pub effects: Vec<ToolEffect>,
}

impl ToolOutcome {
    /// 构造一个成功结果。
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: false,
            effects: Vec::new(),
        }
    }

    /// 构造一个失败结果：模型能看到，并可以据此调整下一步。
    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            is_error: true,
            effects: Vec::new(),
        }
    }

    /// 追加一条希望 loop 记录到会话日志的副作用。
    pub fn with_effect(mut self, kind: impl Into<String>, data: Value) -> Self {
        self.effects.push(ToolEffect::new(kind, data));
        self
    }
}

/// 工具运行期间可以接触到的全部环境：工作目录、取消标志、可选沙箱。
///
/// 字段私有，避免工具绕过这里直接拿全局状态。
#[derive(Clone)]
pub struct ToolContext {
    cwd: PathBuf,
    cancelled: Arc<AtomicBool>,
    sandbox: Option<Arc<dyn drust_sandbox::Sandbox>>,
}

impl ToolContext {
    /// 以 `cwd` 为工作目录、不带沙箱和取消标志的上下文。
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self {
            cwd: cwd.into(),
            cancelled: Arc::new(AtomicBool::new(false)),
            sandbox: None,
        }
    }

    /// 复用 loop 的取消标志：loop 置位后工具轮询 `is_cancelled` 提前退出。
    pub fn with_cancel_flag(cwd: impl Into<PathBuf>, cancelled: Arc<AtomicBool>) -> Self {
        Self {
            cwd: cwd.into(),
            cancelled,
            sandbox: None,
        }
    }

    /// 给工具挂一个 OS 级沙箱（路径守卫 / 受限 token 等）。
    pub fn with_sandbox(mut self, sandbox: Arc<dyn drust_sandbox::Sandbox>) -> Self {
        self.sandbox = Some(sandbox);
        self
    }

    /// 取 loop 挂上的沙箱；没有则返回 `None`。
    pub fn sandbox(&self) -> Option<Arc<dyn drust_sandbox::Sandbox>> {
        self.sandbox.clone()
    }

    /// 相对路径解析所基于的目录。
    pub fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// 把模型给的路径按 cwd 解析成绝对路径（本身绝对则原样返回）。
    ///
    /// 只做拼接，不做 canonicalize，也不做越界检查——是否允许越界由沙箱与工具自己判断。
    pub fn resolve(&self, path: &str) -> PathBuf {
        let path = Path::new(path);
        if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    /// 轮询 loop 是否已取消本 turn（`Relaxed` 足够：只用于尽快退出，不用于同步数据）。
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// 取出共享的取消标志，交给需要自己轮询的长时间子任务。
    pub fn cancel_flag(&self) -> Arc<AtomicBool> {
        self.cancelled.clone()
    }
}

/// 模型可以调用的一个能力（工具）。
///
/// 实现者只负责“名字、描述、schema、怎么跑”；审批、日志、错误配对由 loop 统一处理。
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    /// 模型必须使用的工具名；需满足 `valid_tool_name`。
    fn name(&self) -> &str;

    /// 给模型看的一段描述（会进入系统提示里的工具清单）。
    fn description(&self) -> &str;

    /// 参数对象的 JSON Schema。
    fn schema(&self) -> Value;

    /// 本工具的调用能否与其他调用并发执行；默认安全。
    fn parallel_safe(&self) -> bool {
        true
    }

    /// 本次调用是否需要人工审批；默认不需要。
    fn requires_approval(&self, _args: &Value) -> bool {
        false
    }

    /// 本工具的调用是“向用户提问”而不是“执行动作”。
    ///
    /// 这类调用由 loop 亲自处理：写 `question.requested`、等待回答、写
    /// `question.answered`，然后才记录工具结果。返回 true 的工具永远不会被真正
    /// 执行，因此它必须没有副作用。
    fn asks_user(&self) -> bool {
        false
    }

    /// 执行调用；loop 会把返回的 `ToolOutcome` 原样记成工具结果。
    ///
    /// 错误以 `Err` 返回时由 loop 转成错误型结果，工具无需自己写日志。
    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome>;
}

/// 模型层需要的工具规格，尚未拼成各 provider 的 wire 格式。
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpecView {
    /// 工具名。
    pub name: String,
    /// 给模型看的描述。
    pub description: String,
    /// 参数的 JSON Schema。
    pub schema: Value,
}

/// 判断工具名是否合法：非空、≤64 字节、仅 ASCII 字母数字/`_`/`-`、且以字母开头。
///
/// 限制来自 provider 协议对函数名的约束，避免注册出模型无法调用的名字。
pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
}
