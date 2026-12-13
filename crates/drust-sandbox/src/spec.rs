//! 沙箱策略与命令规格的数据类型。
//!
//! 这里只定义“能做什么”和“要跑什么”，不做策略判断；判断在 [`crate::check_path`]
//! 与具体沙箱实现里。序列化统一用 kebab-case，便于原样转发进会话事件。

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// 调用方想对路径做什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PathAccess {
    /// 以读取方式打开。
    Read,
    /// 创建、修改或删除。
    Write,
    /// 启动，或按可执行文件对待。
    Execute,
}

/// 沙箱被允许做到什么程度。
///
/// 序列化用 kebab-case 名字（`read-only`、`workspace-write`、`danger-full-access`），
/// 这样线上格式可以原样转发给会话事件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SandboxMode {
    /// 任何位置可读，任何位置不可写。
    ReadOnly,
    /// 任何位置可读，只在 `root` 之下可写。
    WorkspaceWrite {
        /// 工作区根；写入被限制在其下。
        root: PathBuf,
    },
    /// 完全没有隔离。
    DangerFullAccess,
}

impl SandboxMode {
    /// 线上名字，例如 `"workspace-write"`。
    pub fn name(&self) -> &'static str {
        match self {
            Self::ReadOnly => "read-only",
            Self::WorkspaceWrite { .. } => "workspace-write",
            Self::DangerFullAccess => "danger-full-access",
        }
    }

    /// 工作区沙箱的可写根（若有）。
    pub fn workspace_root(&self) -> Option<&std::path::Path> {
        match self {
            Self::WorkspaceWrite { root } => Some(root.as_path()),
            _ => None,
        }
    }

    /// 写入是否被工作区根限制。
    pub fn is_workspace_write(&self) -> bool {
        matches!(self, Self::WorkspaceWrite { .. })
    }
}

/// 一条要在沙箱里运行的命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandSpec {
    /// 可执行文件路径或裸程序名。
    pub program: String,
    /// 已拆分好的参数；由沙箱按平台规则加引号。
    pub args: Vec<String>,
    /// 子进程的工作目录。
    pub cwd: PathBuf,
    /// 额外环境变量；`("K","V")` 在继承的环境之上设置 `K=V`。
    pub env: Vec<(String, String)>,
    /// 超过这么多毫秒就杀死子进程。`None` 表示不超时。
    pub timeout_ms: Option<u64>,
}

impl CommandSpec {
    /// 构造一个不带环境覆盖、不带超时的规格。
    pub fn new(program: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: cwd.into(),
            env: Vec::new(),
            timeout_ms: None,
        }
    }

    /// 追加一个参数。
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// 追加多个参数。
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// 添加或替换一个环境变量（同键后者覆盖前者）。
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        let key = key.into();
        let value = value.into();
        self.env.retain(|(existing, _)| existing != &key);
        self.env.push((key, value));
        self
    }

    /// 设置超时（毫秒）。
    pub fn timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }
}

/// 一条沙箱命令的结果。
///
/// 超时被杀的进程保留杀死前捕获的输出，并报告 `status: None`；由调用方决定
/// 这是否算失败。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CommandOutput {
    /// 退出码；仅当进程自行退出并报告了退出码时存在。
    pub status: Option<i32>,
    /// 捕获的标准输出，按 UTF-8 解码，非法字节用替换字符。
    pub stdout: String,
    /// 捕获的标准错误，按 UTF-8 解码，非法字节用替换字符。
    pub stderr: String,
    /// 命令是否因超过超时而被杀。
    pub timed_out: bool,
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;

    // 线上名字和 JSON 形式是协议的一部分，改动即破坏兼容。
    #[test]
    fn mode_wire_names_are_kebab_case() {
        assert_eq!(SandboxMode::ReadOnly.name(), "read-only");
        assert_eq!(
            SandboxMode::WorkspaceWrite {
                root: PathBuf::from("C:\\work")
            }
            .name(),
            "workspace-write"
        );
        assert_eq!(SandboxMode::DangerFullAccess.name(), "danger-full-access");

        let json = serde_json::to_value(SandboxMode::ReadOnly).expect("serialize");
        assert_eq!(json, serde_json::json!("read-only"));
        let json = serde_json::to_value(SandboxMode::WorkspaceWrite {
            root: PathBuf::from("C:\\work"),
        })
        .expect("serialize");
        assert_eq!(
            json,
            serde_json::json!({"workspace-write": {"root": "C:\\work"}})
        );
    }

    // builder 依次合并参数；env 同键时后者覆盖前者。
    #[test]
    fn spec_builder_collects_args_and_env() {
        let spec = CommandSpec::new("cmd", Path::new("C:\\"))
            .arg("/c")
            .args(["echo", "hi"])
            .env("A", "1")
            .env("A", "2")
            .timeout_ms(300);
        assert_eq!(spec.program, "cmd");
        assert_eq!(spec.args, vec!["/c", "echo", "hi"]);
        assert_eq!(spec.env, vec![("A".to_string(), "2".to_string())]);
        assert_eq!(spec.timeout_ms, Some(300));
    }

    // 规格与输出都必须能 JSON 往返，事件日志依赖这一点。
    #[test]
    fn spec_and_output_round_trip_through_json() {
        let spec = CommandSpec::new("cmd", Path::new("C:\\work"))
            .arg("/c")
            .arg("echo hi")
            .env("KEY", "V")
            .timeout_ms(1000);
        let json = serde_json::to_string(&spec).expect("serialize");
        let back: CommandSpec = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(spec, back);

        let output = CommandOutput {
            status: Some(0),
            stdout: "hi\r\n".to_string(),
            stderr: String::new(),
            timed_out: false,
        };
        let json = serde_json::to_string(&output).expect("serialize");
        let back: CommandOutput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(output, back);
    }
}
