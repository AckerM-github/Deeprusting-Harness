//! The persistent shell tool: one interpreter that keeps state between calls.
//!
//! [`Shell`](crate::Shell) starts a new process for every command, so
//! variables and the current directory die with the call. This tool keeps a
//! single long-lived interpreter per working-directory key instead: every call
//! writes the command plus a sentinel line to the session's stdin and reads
//! until the sentinel comes back, which yields both the output and the exit
//! code of that call.
//!
//! Sessions are process-global (see [`sessions`]) and the table lock is never
//! held across an await point: a call removes its session, drives it, then puts
//! it back. A session that dies mid-call (a command like `exit`, a crashed
//! shell, a broken pipe) is dropped and remembered in [`restart_marks`]; the
//! next call starts a fresh session and prefixes its reply with
//! `session restarted`.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

/// Timeout used when the caller does not pass `timeout_ms`.
const DEFAULT_TIMEOUT_MS: u64 = 120_000;
/// Largest timeout a caller may ask for.
const MAX_TIMEOUT_MS: u64 = 600_000;
/// Maximum number of characters kept from one call's combined output.
const OUTPUT_LIMIT: usize = 16_000;
/// How many characters of the head survive truncation.
const OUTPUT_HEAD: usize = 12_000;
/// How many characters of the tail survive truncation.
const OUTPUT_TAIL: usize = 4_000;
/// Upper bound on the bytes captured per stream, to bound memory use.
const MAX_CAPTURE_BYTES: usize = 256 * 1024;
/// How often a waiting call checks the cancellation flag.
const CANCEL_POLL: Duration = Duration::from_millis(25);
/// Line separator used to assemble scripts and result text.
const NEWLINE: &str = "\n";
/// Byte form of [`NEWLINE`] for byte-oriented line reads.
const NEWLINE_BYTE: u8 = b'\n';

/// Arguments that keep a PowerShell alive and let it read commands from stdin.
const WINDOWS_SHELL_ARGS: &[&str] = &["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "-"];
/// Arguments for a non-interactive bash on Unix.
const UNIX_SHELL_ARGS: &[&str] = &["--noprofile", "--norc"];

/// Run a command in a shell that survives between calls.
pub struct PersistentShell;

#[async_trait]
impl Tool for PersistentShell {
    fn name(&self) -> &str {
        "shell_persistent"
    }

    fn description(&self) -> &str {
        "Run a command in a shell that stays alive between calls, so variables and the working directory persist. A non-zero exit code is reported as an error but keeps the session; a session that died is restarted on the next call. Commands must not read from stdin. Windows uses PowerShell, Unix uses bash."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Command to run in the persistent shell."
                },
                "timeout_ms": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": MAX_TIMEOUT_MS,
                    "description": "Kill and reset the session after this many milliseconds."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        false
    }

    fn requires_approval(&self, _args: &Value) -> bool {
        true
    }

    async fn call(&self, args: Value, context: &ToolContext) -> Result<ToolOutcome> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("command must be a string".to_string()))?;
        if command.trim().is_empty() {
            return Err(ToolError::InvalidArgs(
                "command must not be empty".to_string(),
            ));
        }
        let timeout_ms = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_TIMEOUT_MS, |value| value.clamp(1, MAX_TIMEOUT_MS));

        if context.sandbox().is_some() {
            return Err(ToolError::Denied(
                "shell_persistent cannot run under an OS sandbox; use shell instead".to_string(),
            ));
        }
        if context.is_cancelled() {
            if let Some(mut session) = take_session(&session_key(context.cwd())) {
                kill_session(&mut session).await;
            }
            return Err(ToolError::Cancelled);
        }

        let key = session_key(context.cwd());
        let mut restarted = take_restart_mark(&key);
        let mut session = match take_session(&key) {
            Some(mut existing) => match existing.child.try_wait() {
                Ok(None) => existing,
                _ => {
                    restarted = true;
                    spawn_session(context.cwd())?
                }
            },
            None => spawn_session(context.cwd())?,
        };

        let capture = Arc::new(Mutex::new(Capture::new()));
        let step = run_step(
            &mut session,
            command,
            timeout_ms,
            context,
            Arc::clone(&capture),
        )
        .await;

        match step {
            Step::Done { code } => {
                // The stderr pump is a separate task, so give it a moment to
                // drain bytes the command wrote before the sentinel reached us.
                tokio::time::sleep(Duration::from_millis(10)).await;
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                put_session(key, session);
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(&mut text, &format!("exit code: {code}"));
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(if code == 0 {
                    ToolOutcome::ok(text)
                } else {
                    ToolOutcome::error(text)
                })
            }
            Step::TimedOut => {
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                kill_session(&mut session).await;
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(
                    &mut text,
                    &format!("timed out after {timeout_ms} ms; session reset after timeout"),
                );
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(ToolOutcome::error(text))
            }
            Step::Cancelled => {
                kill_session(&mut session).await;
                Err(ToolError::Cancelled)
            }
            Step::Lost(reason) => {
                let (body, body_seen) = take_capture(&capture);
                let (err_text, err_seen) = take_stderr(&session);
                drop(session);
                mark_restart(&key);
                let combined = format!("{body}{err_text}");
                let output = truncate_output(&combined, body_seen + err_seen);
                let mut text = String::new();
                if restarted {
                    push_line(&mut text, "session restarted");
                }
                push_line(
                    &mut text,
                    &format!("session lost: {reason}; the next call will start a fresh session"),
                );
                if !output.trim().is_empty() {
                    text.push_str(output.trim_end());
                }
                Ok(ToolOutcome::error(text))
            }
        }
    }
}

/// One live shell process, driven line by line over its stdio pipes.
struct ShellSession {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<Capture>>,
}

/// A bounded text capture fed by the stdout pump or the stderr reader.
struct Capture {
    text: String,
    seen: usize,
}

impl Capture {
    fn new() -> Self {
        Self {
            text: String::new(),
            seen: 0,
        }
    }

    /// Append one chunk, dropping the oldest bytes once the cap is reached.
    fn push(&mut self, chunk: &[u8]) {
        let text = String::from_utf8_lossy(chunk);
        self.seen += text.chars().count();
        self.text.push_str(&text);
        if self.text.len() > MAX_CAPTURE_BYTES {
            let mut cut = self.text.len() - MAX_CAPTURE_BYTES;
            while cut < self.text.len() && !self.text.is_char_boundary(cut) {
                cut += 1;
            }
            self.text.drain(..cut);
        }
    }

    /// Remove the captured text, returning it with its total character count.
    fn take(&mut self) -> (String, usize) {
        let seen = self.seen;
        self.seen = 0;
        (std::mem::take(&mut self.text), seen)
    }
}

/// What one command round-trip ended with.
enum Step {
    /// The sentinel came back with this exit code.
    Done { code: i32 },
    /// The deadline passed and the session was killed.
    TimedOut,
    /// The turn was cancelled and the session was killed.
    Cancelled,
    /// The pipe broke or the process exited before the sentinel came back.
    Lost(String),
}

/// Every live session, keyed by the canonical working directory.
fn sessions() -> &'static Mutex<HashMap<String, ShellSession>> {
    static SESSIONS: OnceLock<Mutex<HashMap<String, ShellSession>>> = OnceLock::new();
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Directories whose session died and whose next call must announce a restart.
fn restart_marks() -> &'static Mutex<HashSet<String>> {
    static MARKS: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    MARKS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Lock the session table, ignoring poisoning from an unrelated panic.
fn table() -> MutexGuard<'static, HashMap<String, ShellSession>> {
    sessions()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Lock a capture, ignoring poisoning from an unrelated panic.
fn lock_capture(capture: &Mutex<Capture>) -> MutexGuard<'_, Capture> {
    capture
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Take the session for `key` out of the table when one exists.
fn take_session(key: &str) -> Option<ShellSession> {
    table().remove(key)
}

/// Put a healthy session back into the table.
fn put_session(key: String, session: ShellSession) {
    table().insert(key, session);
}

/// Remember that `key` lost its session, so the next call announces a restart.
fn mark_restart(key: &str) {
    restart_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key.to_string());
}

/// Take and clear the restart flag for `key`.
fn take_restart_mark(key: &str) -> bool {
    restart_marks()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .remove(key)
}

/// Append a line plus a trailing newline to `text`.
fn push_line(text: &mut String, line: &str) {
    text.push_str(line);
    text.push_str(NEWLINE);
}

/// The canonical form of `cwd`, used as the session key.
fn session_key(cwd: &Path) -> String {
    std::fs::canonicalize(cwd)
        .unwrap_or_else(|_| cwd.to_path_buf())
        .to_string_lossy()
        .into_owned()
}

/// Append one chunk to the capture behind `capture`.
fn push_capture(capture: &Mutex<Capture>, chunk: &[u8]) {
    lock_capture(capture).push(chunk);
}

fn take_capture(capture: &Mutex<Capture>) -> (String, usize) {
    lock_capture(capture).take()
}

fn take_stderr(session: &ShellSession) -> (String, usize) {
    take_capture(&session.stderr)
}

/// Kill a session and wait briefly for its process to go away.
async fn kill_session(session: &mut ShellSession) {
    let _ = session.child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), session.child.wait()).await;
}

/// A unique hex-only sentinel, so output can be told apart from the command.
fn new_sentinel() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    format!("{:x}{:x}{:x}", std::process::id(), nanos, count)
}

/// The script that runs `command` and then echoes the sentinel with the status.
fn sentinel_script(command: &str, sentinel: &str) -> String {
    let sentinel_line = if cfg!(windows) {
        format!("Write-Output \"__DRUST_{sentinel}__$LASTEXITCODE\"")
    } else {
        format!("echo \"__DRUST_{sentinel}__$?\"")
    };
    let mut script = if cfg!(windows) {
        "$global:LASTEXITCODE = 0".to_string()
    } else {
        String::new()
    };
    script.push_str(NEWLINE);
    script.push_str(command);
    script.push_str(NEWLINE);
    script.push_str(&sentinel_line);
    script.push_str(NEWLINE);
    script
}

/// Find `needle` inside `haystack`, returning its byte offset.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Read lines until the sentinel shows up, then return the exit code after it.
async fn pump_until_sentinel(
    reader: &mut BufReader<ChildStdout>,
    marker: &str,
    capture: &Mutex<Capture>,
) -> std::io::Result<Option<String>> {
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        let read = reader.read_until(NEWLINE_BYTE, &mut buffer).await?;
        if read == 0 {
            return Ok(None);
        }
        if let Some(position) = find_subslice(&buffer, marker.as_bytes()) {
            if position > 0 {
                push_capture(capture, &buffer[..position]);
            }
            let code = String::from_utf8_lossy(&buffer[position + marker.len()..]);
            return Ok(Some(code.trim().to_string()));
        }
        push_capture(capture, &buffer);
    }
}

/// Read a session's stderr into its shared capture until the pipe closes.
fn spawn_stderr_reader(stderr: ChildStderr, capture: Arc<Mutex<Capture>>) {
    tokio::spawn(async move {
        let mut reader = BufReader::new(stderr);
        let mut buffer = Vec::new();
        loop {
            buffer.clear();
            match reader.read_until(NEWLINE_BYTE, &mut buffer).await {
                Ok(0) => break,
                Ok(_) => push_capture(&capture, &buffer),
                Err(_) => break,
            }
        }
    });
}

/// Start a fresh shell session in `cwd`.
fn spawn_session(cwd: &Path) -> Result<ShellSession> {
    let candidates: &[(&str, &[&str])] = if cfg!(windows) {
        &[
            ("pwsh", WINDOWS_SHELL_ARGS),
            ("powershell.exe", WINDOWS_SHELL_ARGS),
        ]
    } else {
        &[("bash", UNIX_SHELL_ARGS)]
    };
    let mut last_error = None;
    for (program, args) in candidates {
        let mut command = Command::new(program);
        command
            .args(*args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        match command.spawn() {
            Ok(mut child) => {
                let stdin = child
                    .stdin
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stdin".to_string()))?;
                let stdout = child
                    .stdout
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stdout".to_string()))?;
                let stderr = child
                    .stderr
                    .take()
                    .ok_or_else(|| ToolError::Io("persistent shell has no stderr".to_string()))?;
                let capture = Arc::new(Mutex::new(Capture::new()));
                spawn_stderr_reader(stderr, Arc::clone(&capture));
                return Ok(ShellSession {
                    child,
                    stdin,
                    stdout: BufReader::new(stdout),
                    stderr: capture,
                });
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {
                last_error = Some(error);
            }
            Err(error) => {
                return Err(ToolError::Io(format!("failed to start {program}: {error}")));
            }
        }
    }
    let reason = last_error.map_or_else(
        || "no candidate program".to_string(),
        |error| error.to_string(),
    );
    Err(ToolError::Io(format!(
        "no persistent shell program was found: {reason}"
    )))
}

/// Run one command round-trip: write the script, then wait for the sentinel.
async fn run_step(
    session: &mut ShellSession,
    command: &str,
    timeout_ms: u64,
    context: &ToolContext,
    capture: Arc<Mutex<Capture>>,
) -> Step {
    let sentinel = new_sentinel();
    let marker = format!("__DRUST_{sentinel}__");
    let script = sentinel_script(command, &sentinel);
    if let Err(error) = session.stdin.write_all(script.as_bytes()).await {
        return Step::Lost(format!("could not write to the shell: {error}"));
    }
    if let Err(error) = session.stdin.flush().await {
        return Step::Lost(format!("could not flush the shell input: {error}"));
    }

    let step = {
        let read = pump_until_sentinel(&mut session.stdout, &marker, &capture);
        tokio::pin!(read);
        let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
        tokio::pin!(deadline);
        let cancel = wait_for_cancel(context);
        tokio::pin!(cancel);
        tokio::select! {
            result = &mut read => match result {
                Ok(Some(code)) => Step::Done { code: parse_exit_code(&code) },
                Ok(None) => Step::Lost("the shell exited before the command finished".to_string()),
                Err(error) => Step::Lost(format!("could not read from the shell: {error}")),
            },
            _ = &mut deadline => Step::TimedOut,
            _ = &mut cancel => Step::Cancelled,
        }
    };
    step
}

/// Resolve once the turn is cancelled.
async fn wait_for_cancel(context: &ToolContext) {
    while !context.is_cancelled() {
        tokio::time::sleep(CANCEL_POLL).await;
    }
}

/// Turn the text after the sentinel marker into an exit code.
fn parse_exit_code(text: &str) -> i32 {
    text.trim().parse::<i32>().unwrap_or(0)
}

/// Trim combined output to [`OUTPUT_LIMIT`] characters, keeping both ends.
fn truncate_output(text: &str, seen: usize) -> String {
    if seen <= OUTPUT_LIMIT {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= OUTPUT_HEAD + OUTPUT_TAIL {
        return format!(
            "[... {} characters omitted ...]\n{text}",
            seen.saturating_sub(chars.len())
        );
    }
    let head: String = chars[..OUTPUT_HEAD].iter().collect();
    let tail: String = chars[chars.len() - OUTPUT_TAIL..].iter().collect();
    format!(
        "{head}\n\n[... {} characters omitted ...]\n\n{tail}",
        seen.saturating_sub(OUTPUT_HEAD + OUTPUT_TAIL)
    )
}

/// Kill a session by key without an async wait; used by test cleanup.
#[cfg(test)]
fn kill_session_now(key: &str) {
    if let Some(mut session) = take_session(key) {
        let _ = session.child.start_kill();
    }
}

/// Whether a live session exists for `key`; used by tests.
#[cfg(test)]
fn has_session(key: &str) -> bool {
    table().contains_key(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Kill whatever session a test left behind, even when the test fails.
    struct SessionCleanup(String);

    impl Drop for SessionCleanup {
        fn drop(&mut self) {
            kill_session_now(&self.0);
        }
    }

    fn setup() -> (tempfile::TempDir, drust_tools::ToolContext, SessionCleanup) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let context = drust_tools::ToolContext::new(directory.path());
        let cleanup = SessionCleanup(session_key(directory.path()));
        (directory, context, cleanup)
    }

    fn shell_command(powershell: &str, bash: &str) -> String {
        if cfg!(windows) {
            powershell.to_string()
        } else {
            bash.to_string()
        }
    }

    fn echo(text: &str) -> String {
        if cfg!(windows) {
            format!("Write-Output '{text}'")
        } else {
            format!("echo '{text}'")
        }
    }

    async fn run(
        tool: &PersistentShell,
        context: &drust_tools::ToolContext,
        command: String,
    ) -> drust_tools::ToolOutcome {
        tool.call(serde_json::json!({ "command": command }), context)
            .await
            .expect("persistent shell call")
    }

    #[test]
    fn metadata_follows_the_shell_conventions() {
        let tool = PersistentShell;
        assert_eq!(tool.name(), "shell_persistent");
        assert!(!tool.parallel_safe());
        assert!(tool.requires_approval(&serde_json::json!({})));
        let schema = tool.schema();
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert_eq!(schema["required"], serde_json::json!(["command"]));
        assert_eq!(
            schema["properties"]["command"]["minLength"],
            serde_json::json!(1)
        );
    }

    #[test]
    fn truncation_keeps_the_head_and_the_tail() {
        let text = format!("{}z", "x".repeat(20_000));
        let truncated = truncate_output(&text, 20_001);
        assert!(truncated.contains("characters omitted"), "{truncated}");
        assert!(truncated.starts_with('x'));
        assert!(truncated.ends_with('z'));
        // The head keeps OUTPUT_HEAD characters and the tail holds the rest.
        assert_eq!(
            truncated.chars().filter(|value| *value == 'x').count(),
            OUTPUT_LIMIT - 1
        );
        assert_eq!(truncate_output("short", 5), "short");
    }

    #[tokio::test]
    async fn empty_command_is_rejected() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let missing = tool.call(serde_json::json!({}), &context).await;
        assert!(matches!(
            missing,
            Err(drust_tools::ToolError::InvalidArgs(_))
        ));
        let blank = tool
            .call(serde_json::json!({ "command": "   " }), &context)
            .await;
        assert!(matches!(blank, Err(drust_tools::ToolError::InvalidArgs(_))));
    }

    #[tokio::test]
    async fn variables_survive_between_calls() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let set = run(
            &tool,
            &context,
            shell_command("$drust_persisted = 41", "drust_persisted=41"),
        )
        .await;
        assert!(!set.is_error, "{}", set.content);
        let read = run(
            &tool,
            &context,
            shell_command("$drust_persisted + 1", "echo $((drust_persisted + 1))"),
        )
        .await;
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("42"), "{}", read.content);
    }

    #[tokio::test]
    async fn working_directory_survives_between_calls() {
        let (directory, context, _cleanup) = setup();
        let inner = directory.path().join("inner");
        std::fs::create_dir_all(&inner).expect("inner directory");
        let tool = PersistentShell;
        let moved = run(
            &tool,
            &context,
            shell_command("Set-Location 'inner'", "cd inner"),
        )
        .await;
        assert!(!moved.is_error, "{}", moved.content);
        let located = run(&tool, &context, shell_command("(Get-Location).Path", "pwd")).await;
        assert!(!located.is_error, "{}", located.content);
        assert!(located.content.contains("inner"), "{}", located.content);
    }

    #[tokio::test]
    async fn nonzero_exit_code_is_an_error_but_keeps_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let failed = run(
            &tool,
            &context,
            shell_command("cmd /c exit 3", "sh -c 'exit 3'"),
        )
        .await;
        assert!(failed.is_error, "{}", failed.content);
        assert!(
            failed.content.contains("exit code: 3"),
            "{}",
            failed.content
        );
        assert!(has_session(&key));
        let alive = run(&tool, &context, echo("still-alive")).await;
        assert!(!alive.is_error, "{}", alive.content);
        assert!(alive.content.contains("still-alive"), "{}", alive.content);
        assert!(
            !alive.content.contains("session restarted"),
            "{}",
            alive.content
        );
    }

    #[tokio::test]
    async fn timeout_resets_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let timed_out = tool
            .call(
                serde_json::json!({
                    "command": shell_command("Start-Sleep -Seconds 5", "sleep 5"),
                    "timeout_ms": 300,
                }),
                &context,
            )
            .await
            .expect("persistent shell call");
        assert!(timed_out.is_error, "{}", timed_out.content);
        assert!(
            timed_out.content.contains("timed out"),
            "{}",
            timed_out.content
        );
        assert!(
            timed_out.content.contains("session reset after timeout"),
            "{}",
            timed_out.content
        );
        assert!(!has_session(&key));
        let revived = run(&tool, &context, echo("after-timeout")).await;
        assert!(!revived.is_error, "{}", revived.content);
    }

    #[tokio::test]
    async fn long_output_is_truncated_keeping_both_ends() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let output = run(
            &tool,
            &context,
            shell_command(
                "Write-Output ('x' * 20000)",
                "printf 'x%.0s' $(seq 1 20000)",
            ),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(
            output.content.contains("characters omitted"),
            "{}",
            output.content
        );
        assert!(output.content.chars().count() <= OUTPUT_LIMIT + 200);
    }

    #[tokio::test]
    async fn cancellation_kills_the_session() {
        let (_directory, context, _cleanup) = setup();
        let key = session_key(context.cwd());
        let tool = PersistentShell;
        let first = run(&tool, &context, echo("before-cancel")).await;
        assert!(!first.is_error, "{}", first.content);
        context
            .cancel_flag()
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let cancelled = tool
            .call(
                serde_json::json!({ "command": echo("after-cancel") }),
                &context,
            )
            .await;
        assert!(matches!(cancelled, Err(drust_tools::ToolError::Cancelled)));
        assert!(!has_session(&key));
    }

    #[tokio::test]
    async fn dead_session_is_restarted_on_the_next_call() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let exited = run(&tool, &context, shell_command("exit", "exit")).await;
        assert!(exited.is_error, "{}", exited.content);
        let revived = run(&tool, &context, echo("revived")).await;
        assert!(!revived.is_error, "{}", revived.content);
        assert!(
            revived.content.starts_with("session restarted"),
            "{}",
            revived.content
        );
        assert!(revived.content.contains("revived"), "{}", revived.content);
    }

    #[tokio::test]
    async fn stderr_is_merged_into_the_output() {
        let (_directory, context, _cleanup) = setup();
        let tool = PersistentShell;
        let output = run(
            &tool,
            &context,
            shell_command(
                "[Console]::Error.WriteLine('drust-stderr-marker')",
                "echo drust-stderr-marker 1>&2",
            ),
        )
        .await;
        assert!(!output.is_error, "{}", output.content);
        assert!(
            output.content.contains("drust-stderr-marker"),
            "{}",
            output.content
        );
    }
}
