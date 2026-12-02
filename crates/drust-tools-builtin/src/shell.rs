//! The shell tool: run one command, capture combined output.

use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use tokio::process::Command;

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

const DEFAULT_TIMEOUT_MS: u64 = 120_000;
const MAX_TIMEOUT_MS: u64 = 600_000;
const OUTPUT_LIMIT: usize = 64 * 1024;

/// Run a command in the session cwd and return its output.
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
        false
    }

    fn requires_approval(&self, _args: &Value) -> bool {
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
                // Dropping the wait future drops the child, and kill_on_drop reaps it.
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

/// Run one command through a sandbox, trying the shell candidates in order.
///
/// The sandbox launches the child itself (restricted token on Windows), so this
/// runs on a blocking thread and never touches tokio's process table.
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
fn shell_candidates() -> &'static [&'static str] {
    if cfg!(windows) {
        &["pwsh", "powershell.exe"]
    } else {
        &["bash", "sh"]
    }
}

fn shell_args(command: &str) -> Vec<&str> {
    if cfg!(windows) {
        vec!["-NoProfile", "-NonInteractive", "-Command", command]
    } else {
        vec!["-lc", command]
    }
}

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
    // Keep the head (setup context) and the tail (the failure itself).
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

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn truncation_keeps_both_ends() {
        let text = format!("{}{}", "a".repeat(100), "z".repeat(100));
        let cut = truncate(text, 40);
        assert!(cut.contains("truncated"));
        assert!(cut.starts_with('a'));
        assert!(cut.ends_with('z'));
    }
}
