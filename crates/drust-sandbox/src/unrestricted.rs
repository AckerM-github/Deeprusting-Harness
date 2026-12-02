use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::{
    check_path, CommandOutput, CommandSpec, PathAccess, Sandbox, SandboxError, SandboxMode,
};

/// The escape hatch: runs commands with plain `std::process` and applies no
/// isolation.
///
/// Used for [`SandboxMode::DangerFullAccess`] and as the non-Windows
/// implementation. The environment is inherited and stdin is closed so a child
/// cannot block waiting for input.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unrestricted;

impl Unrestricted {
    /// Create the sandbox.
    pub fn new() -> Self {
        Self
    }
}

impl Sandbox for Unrestricted {
    fn name(&self) -> &'static str {
        "unrestricted"
    }

    fn mode(&self) -> SandboxMode {
        SandboxMode::DangerFullAccess
    }

    fn check_path(&self, path: &Path, access: PathAccess) -> std::result::Result<(), SandboxError> {
        check_path(&SandboxMode::DangerFullAccess, path, access)
    }

    fn run(&self, spec: &CommandSpec) -> std::result::Result<CommandOutput, SandboxError> {
        run_unrestricted(spec)
    }
}

/// Spawn `spec` without isolation, capture its output and enforce its timeout.
///
/// Exposed so an isolating implementation can delegate its
/// [`SandboxMode::DangerFullAccess`] branch here instead of keeping a second
/// copy of the process plumbing.
pub fn run_unrestricted(spec: &CommandSpec) -> std::result::Result<CommandOutput, SandboxError> {
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(&spec.cwd)
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = command
        .spawn()
        .map_err(|error| SandboxError::spawn(format!("{}: {error}", spec.program)))?;

    let pipe_sender = spawn_reader_threads(&mut child)?;
    let mut timed_out = false;

    let status = match spec.timeout_ms {
        None => child
            .wait()
            .map_err(|error| SandboxError::io(format!("wait for {}: {error}", spec.program)))?,
        Some(timeout_ms) => {
            let deadline = Duration::from_millis(timeout_ms);
            match wait_with_timeout(&mut child, deadline)? {
                Some(status) => status,
                None => {
                    timed_out = true;
                    child.kill().map_err(|error| {
                        SandboxError::spawn(format!(
                            "timed out after {timeout_ms} ms and could not kill {}: {error}",
                            spec.program
                        ))
                    })?;
                    child.wait().map_err(|error| {
                        SandboxError::io(format!("reap {}: {error}", spec.program))
                    })?
                }
            }
        }
    };

    let (stdout, stderr) = pipe_sender.collect()?;
    Ok(CommandOutput {
        status: if timed_out { None } else { status.code() },
        stdout,
        stderr,
        timed_out,
    })
}

/// Poll the child until it exits or `timeout` elapses.
fn wait_with_timeout(
    child: &mut Child,
    timeout: Duration,
) -> std::result::Result<Option<std::process::ExitStatus>, SandboxError> {
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child
            .try_wait()
            .map_err(|error| SandboxError::io(format!("poll child: {error}")))?
        {
            return Ok(Some(status));
        }
        if start.elapsed() >= timeout {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// The receiver end of the stdout/stderr pipe threads.
struct PipeOutput {
    stdout: mpsc::Receiver<io::Result<Vec<u8>>>,
    stderr: mpsc::Receiver<io::Result<Vec<u8>>>,
}

impl PipeOutput {
    /// Wait for both readers and decode the captured bytes.
    fn collect(self) -> std::result::Result<(String, String), SandboxError> {
        let stdout = self
            .stdout
            .recv()
            .map_err(|error| SandboxError::io(format!("read stdout: {error}")))?
            .map_err(|error| SandboxError::io(format!("read stdout: {error}")))?;
        let stderr = self
            .stderr
            .recv()
            .map_err(|error| SandboxError::io(format!("read stderr: {error}")))?
            .map_err(|error| SandboxError::io(format!("read stderr: {error}")))?;
        Ok((
            String::from_utf8_lossy(&stdout).into_owned(),
            String::from_utf8_lossy(&stderr).into_owned(),
        ))
    }
}

/// Drain the child's stdout and stderr on two threads so a chatty child cannot
/// fill a pipe buffer and deadlock while we wait for it to exit.
fn spawn_reader_threads(child: &mut Child) -> std::result::Result<PipeOutput, SandboxError> {
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| SandboxError::spawn("child stdout pipe was not created"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| SandboxError::spawn("child stderr pipe was not created"))?;
    let (stdout_sender, stdout_receiver) = mpsc::channel();
    let (stderr_sender, stderr_receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let result = stdout.read_to_end(&mut buffer).map(|_| buffer);
        let _ = stdout_sender.send(result);
    });
    thread::spawn(move || {
        let mut buffer = Vec::new();
        let result = stderr.read_to_end(&mut buffer).map(|_| buffer);
        let _ = stderr_sender.send(result);
    });
    Ok(PipeOutput {
        stdout: stdout_receiver,
        stderr: stderr_receiver,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::test_support::TestDir;

    #[cfg(windows)]
    fn echo_spec(cwd: &Path) -> CommandSpec {
        CommandSpec::new("cmd", cwd).args(["/d", "/s", "/c", "echo hi"])
    }

    #[cfg(not(windows))]
    fn echo_spec(cwd: &Path) -> CommandSpec {
        CommandSpec::new("sh", cwd).args(["-c", "echo hi"])
    }

    #[cfg(windows)]
    fn sleep_spec(cwd: &Path) -> CommandSpec {
        // ping is present on every supported Windows and never returns faster
        // than its interval count.
        CommandSpec::new("ping", cwd).args(["-n", "10", "127.0.0.1"])
    }

    #[cfg(not(windows))]
    fn sleep_spec(cwd: &Path) -> CommandSpec {
        CommandSpec::new("sh", cwd).args(["-c", "sleep 5"])
    }

    #[test]
    fn name_and_mode_describe_the_escape_hatch() {
        let sandbox = Unrestricted::new();
        assert_eq!(sandbox.name(), "unrestricted");
        assert_eq!(sandbox.mode(), SandboxMode::DangerFullAccess);
    }

    #[test]
    fn runs_a_command_and_captures_stdout() {
        let dir = TestDir::new("echo");
        let output = Unrestricted.run(&echo_spec(dir.path())).expect("run echo");
        assert!(!output.timed_out);
        assert_eq!(output.status, Some(0));
        assert!(output.stdout.contains("hi"), "stdout: {:?}", output.stdout);
        assert!(output.stderr.is_empty(), "stderr: {:?}", output.stderr);
    }

    #[test]
    fn reports_non_zero_exit_status() {
        let dir = TestDir::new("false");
        #[cfg(windows)]
        let spec = CommandSpec::new("cmd", dir.path()).args(["/d", "/s", "/c", "exit 3"]);
        #[cfg(not(windows))]
        let spec = CommandSpec::new("sh", dir.path()).args(["-c", "exit 3"]);
        let output = Unrestricted.run(&spec).expect("run failing command");
        assert!(!output.timed_out);
        assert_eq!(output.status, Some(3));
    }

    #[test]
    fn kills_a_command_after_its_timeout() {
        let dir = TestDir::new("timeout");
        let spec = sleep_spec(dir.path()).timeout_ms(300);
        let started = std::time::Instant::now();
        let output = Unrestricted.run(&spec).expect("run timed command");
        assert!(output.timed_out, "expected a timeout");
        assert_eq!(output.status, None);
        assert!(started.elapsed() < std::time::Duration::from_secs(4));
    }

    #[test]
    fn spawn_failure_is_an_error() {
        let dir = TestDir::new("missing");
        let spec = CommandSpec::new("drust-this-program-does-not-exist", dir.path());
        let error = Unrestricted
            .run(&spec)
            .expect_err("missing program must fail");
        assert!(matches!(error, SandboxError::Spawn { .. }), "{error}");
    }

    #[test]
    fn pass_through_child_environment() {
        let dir = TestDir::new("env");
        #[cfg(windows)]
        let spec = CommandSpec::new("cmd", dir.path()).args([
            "/d",
            "/s",
            "/c",
            "echo %DRUST_SANDBOX_TEST%",
        ]);
        #[cfg(not(windows))]
        let spec =
            CommandSpec::new("sh", dir.path()).args(["-c", "printf %s \"$DRUST_SANDBOX_TEST\""]);
        let output = Unrestricted
            .run(&spec.env("DRUST_SANDBOX_TEST", "marker"))
            .expect("run env probe");
        assert!(
            output.stdout.contains("marker"),
            "stdout: {:?}",
            output.stdout
        );
    }
}
