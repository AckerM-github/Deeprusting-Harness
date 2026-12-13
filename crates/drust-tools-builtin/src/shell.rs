//! shell 工具：执行一条命令，捕获合并后的输出。
//!
//! 有沙箱时交给沙箱启动子进程（Windows 上是受限令牌），无沙箱时直接 spawn；
//! stdout 与 stderr 合并返回，并按字节上限截断（保留头部与尾部）。
//! 本模块不负责后台/交互式进程（见 jobs 与 persistent_shell）。
//! 关键不变量：每次调用都是独立进程，非零退出码映射为工具错误而不是 Err。

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

// 未指定 timeout_ms 时的默认超时 2 分钟，与常见构建/测试耗时匹配。
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
// 超时上限 10 分钟：再长就不该由前台 shell 承担。
const MAX_TIMEOUT_MS: u64 = 600_000;
// 返回给模型的输出字节上限；超出后截头留尾。
const OUTPUT_LIMIT: usize = 64 * 1024;

/// 在会话 cwd 下执行一条 shell 命令并返回其输出的工具。
///
/// 非零退出码与超时都以 `is_error` 的工具结果返回（正文仍带输出），
/// 只有进程根本没跑起来或等待失败才返回 `Err`。
pub struct Shell;

#[async_trait::async_trait]
impl Tool for Shell {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        if cfg!(windows) {
            "Run a PowerShell command in the workspace and return combined stdout \
             and stderr plus the exit code. Each call runs in a fresh pwsh process."
        } else {
            "Run a bash command in the workspace and return combined stdout and \
             stderr plus the exit code."
        }
    }

    fn schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "command": {"type": "string", "description": "Command to run."},
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1000,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Kill the command after this many milliseconds."
                }
            },
            "required": ["command"]
        })
    }

    fn parallel_safe(&self) -> bool {
        // 命令可能有任意副作用，无法判定彼此独立，因此一律串行。
        false
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        // 任意命令执行都必须经过用户审批。
        true
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("command must be a string".into()))?;
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map(|value| value.clamp(1_000, MAX_TIMEOUT_MS))
            .unwrap_or(DEFAULT_TIMEOUT_MS);

        if let Some(sandbox) = ctx.sandbox() {
            let command = command.to_string();
            let cwd = ctx.cwd().to_path_buf();
            // 沙箱自己启动子进程，是阻塞 API，放到阻塞线程池以免卡住 tokio worker。
            return tokio::task::spawn_blocking(move || {
                run_sandboxed(sandbox, &command, cwd, timeout_ms)
            })
            .await
            .map_err(|err| ToolError::Io(format!("sandbox task failed: {err}")))?;
        }

        let child = spawn_shell(command, ctx.cwd())?;

        let output =
            match tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait_with_output())
                .await
            {
                Ok(Ok(output)) => output,
                Ok(Err(err)) => return Err(ToolError::Io(format!("wait failed: {err}"))),
                // 丢掉 wait future 会连带丢掉 child，而 kill_on_drop 会负责回收该进程。
                Err(_) => {
                    return Ok(ToolOutcome::error(format!(
                        "timed out after {timeout_ms} ms"
                    )))
                }
            };

        let mut combined = String::new();
        combined.push_str(&String::from_utf8_lossy(&output.stdout));
        combined.push_str(&String::from_utf8_lossy(&output.stderr));
        let combined = truncate(combined, OUTPUT_LIMIT);

        let code = output.status.code();
        let mut text = format!(
            "exit code: {}",
            code.map_or("killed".to_string(), |c| c.to_string())
        );
        if !combined.trim().is_empty() {
            text.push('\n');
            text.push_str(combined.trim_end());
        }
        if output.status.success() {
            Ok(ToolOutcome::ok(text))
        } else {
            Ok(ToolOutcome::error(text))
        }
    }
}

/// 通过沙箱执行一条命令，按候选 shell 顺序逐个尝试。
///
/// 子进程由沙箱自己启动（Windows 上是受限令牌），因此本函数运行在阻塞线程上，
/// 不碰 tokio 的进程表。候选全都失败时返回 `ToolError::Denied`，
/// 错误正文带上每个候选的失败原因。
fn run_sandboxed(
    sandbox: std::sync::Arc<dyn drust_sandbox::Sandbox>,
    command: &str,
    cwd: std::path::PathBuf,
    timeout_ms: u64,
) -> Result<ToolOutcome> {
    let mut last_error = None;
    for candidate in shell_candidates() {
        let mut spec =
            drust_sandbox::CommandSpec::new(*candidate, cwd.clone()).timeout_ms(timeout_ms);
        for arg in shell_args(command) {
            spec = spec.arg(arg);
        }
        match sandbox.run(&spec) {
            Ok(out) => {
                let mut combined = String::new();
                combined.push_str(&out.stdout);
                combined.push_str(&out.stderr);
                let combined = truncate(combined, OUTPUT_LIMIT);
                let status = if out.timed_out {
                    "killed".to_string()
                } else {
                    out.status.map_or("killed".to_string(), |c| c.to_string())
                };
                let mut text = format!("exit code: {status}");
                if !combined.trim().is_empty() {
                    text.push('\n');
                    text.push_str(combined.trim_end());
                }
                if out.timed_out {
                    return Ok(ToolOutcome::error(format!(
                        "timed out after {timeout_ms} ms\n{text}"
                    )));
                }
                return Ok(if out.status == Some(0) {
                    ToolOutcome::ok(text)
                } else {
                    ToolOutcome::error(text)
                });
            }
            Err(err) => last_error = Some(format!("{candidate}: {err}")),
        }
    }
    Err(ToolError::Denied(format!(
        "no usable shell found ({})",
        last_error.unwrap_or_else(|| "none".to_string())
    )))
}

/// Candidate shells in preference order. pwsh is not always on PATH, so fall
/// back to the Windows PowerShell that ships with the OS.
// 候选 shell 按偏好排序：pwsh 不一定在 PATH 上，所以回退到系统自带 Windows PowerShell。
fn shell_candidates() -> &'static [&'static str] {
    if cfg!(windows) {
        &["pwsh", "powershell.exe"]
    } else {
        &["bash", "sh"]
    }
}

// 各 shell 的非交互调用参数：PowerShell 关掉 profile 与交互，POSIX shell 用 -lc 读命令。
fn shell_args(command: &str) -> Vec<&str> {
    if cfg!(windows) {
        vec!["-NoProfile", "-NonInteractive", "-Command", command]
    } else {
        vec!["-lc", command]
    }
}

/// 在给定 cwd 下 spawn 一个非交互 shell 子进程，stdout/stderr 走管道。
///
/// 供 jobs 等后台工具复用；`kill_on_drop` 保证句柄被丢弃时进程会被回收。
/// # Errors
/// 所有候选 shell 都不可用时返回 `ToolError::Io`，正文带各候选的失败原因。
pub(crate) fn spawn_shell(command: &str, cwd: &std::path::Path) -> Result<tokio::process::Child> {
    let mut last_error = None;
    for candidate in shell_candidates() {
        let mut process = Command::new(candidate);
        process.args(shell_args(command));
        process
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        match process.spawn() {
            Ok(child) => return Ok(child),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                last_error = Some(format!("{candidate}: {err}"));
            }
            Err(err) => {
                return Err(ToolError::Io(format!("spawn {candidate} failed: {err}")));
            }
        }
    }
    Err(ToolError::Io(format!(
        "no usable shell found ({})",
        last_error.unwrap_or_else(|| "none".to_string())
    )))
}

fn truncate(text: String, limit: usize) -> String {
    if text.len() <= limit {
        return text;
    }
    // 头部留少量预算（准备阶段的上下文），其余给尾部——失败信息通常在末尾。
    let head_budget = limit / 8;
    let mut head_end = head_budget;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - (limit - head_budget);
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    format!(
        "{}\n\n[... {} bytes truncated ...]\n\n{}",
        &text[..head_end],
        tail_start - head_end,
        &text[tail_start..]
    )
}

// 测试覆盖沙箱/直连两条执行路径、输出与退出码、超限截断。
#[cfg(test)]
mod tests {
    use super::*;

    // 挂了沙箱时必须走沙箱执行，而不是直接 spawn。
    #[tokio::test]
    async fn runs_through_a_sandbox_when_one_is_attached() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path())
            .with_sandbox(std::sync::Arc::new(drust_sandbox::Unrestricted::new()));
        let out = Shell
            .call(serde_json::json!({"command": "echo sandboxed-ok"}), &ctx)
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("sandboxed-ok"));
        assert!(out.content.contains("exit code: 0"));
    }

    // 直连路径：合并输出里能看到命令输出与 exit code。
    #[tokio::test]
    async fn captures_output_and_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let tool = Shell;
        let out = tool
            .call(
                serde_json::json!({"command": "echo drust-shell-ok"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("drust-shell-ok"));
        assert!(out.content.contains("exit code: 0"));
    }

    // 非零退出码是工具错误（is_error），但正文仍保留输出。
    #[tokio::test]
    async fn non_zero_exit_is_a_tool_error_with_output() {
        let dir = tempfile::tempdir().unwrap();
        let tool = Shell;
        let out = tool
            .call(
                serde_json::json!({"command": "exit 3"}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(out.is_error);
        assert!(out.content.contains("exit code: 3"));
    }

    // 命令在会话 cwd 下执行，相对路径能命中上下文目录里的文件。
    #[tokio::test]
    async fn runs_in_the_context_directory() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("marker.txt"), "x").unwrap();
        let command = if cfg!(windows) {
            "Get-ChildItem -Name marker.txt"
        } else {
            "ls marker.txt"
        };
        let tool = Shell;
        let out = tool
            .call(
                serde_json::json!({"command": command}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap();
        assert!(out.content.contains("marker.txt"), "{}", out.content);
    }

    // 截断保留头尾两端，中间给出被丢弃的字节数。
    #[test]
    fn truncation_keeps_both_ends() {
        let text = format!("{}{}", "a".repeat(100), "z".repeat(100));
        let cut = truncate(text, 40);
        assert!(cut.contains("truncated"));
        assert!(cut.starts_with('a'));
        assert!(cut.ends_with('z'));
    }
}
