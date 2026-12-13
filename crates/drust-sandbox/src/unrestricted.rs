//! 逃生舱实现：直接用 `std::process` 运行命令，不做任何隔离。
//!
//! [`Unrestricted`] 用于 [`SandboxMode::DangerFullAccess`]，也是非 Windows 平台的实现。
//! 环境变量继承、stdin 关闭（避免子进程等待输入而死锁）；超时由本模块自己轮询执行。
//! 它不负责任何隔离：需要约束时请走路径检查或真实的沙箱实现。

use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use crate::{
    check_path, CommandOutput, CommandSpec, PathAccess, Sandbox, SandboxError, SandboxMode,
};

/// 逃生舱：用普通 `std::process` 运行命令，不施加隔离。
///
/// 用于 [`SandboxMode::DangerFullAccess`]，也是非 Windows 平台的实现。环境变量继承，
/// stdin 被关闭，子进程无法因等待输入而阻塞。
#[derive(Debug, Clone, Copy, Default)]
pub struct Unrestricted;

impl Unrestricted {
    /// 创建该沙箱。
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

/// 无隔离地启动 `spec`，捕获输出并执行超时。
///
/// 暴露出来是为了让隔离实现把 [`SandboxMode::DangerFullAccess`] 分支委托到这里，
/// 而不是维护第二份进程管线代码。
///
/// # Errors
///
/// 进程无法创建、等待失败或流读取失败时返回 [`SandboxError`]；超时后无法杀死
/// 子进程时返回 [`SandboxError::Spawn`]。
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

    // 先起读线程再等待：子进程输出写满管道缓冲时会阻塞，必须持续有人读。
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
                    // 超时后必须 kill 并回收，否则留下孤儿进程；kill 失败按 Spawn 报错。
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

/// 轮询子进程，直到它退出或 `timeout` 到期。
///
/// Windows 没有可靠的带超时阻塞等待，5ms 轮询简单且误差可接受到百毫秒级。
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
        // 轮询间隔：足够细以让超时测试稳定，又不至于烧 CPU。
        thread::sleep(Duration::from_millis(5));
    }
}

/// stdout/stderr 读线程的接收端。
struct PipeOutput {
    stdout: mpsc::Receiver<io::Result<Vec<u8>>>,
    stderr: mpsc::Receiver<io::Result<Vec<u8>>>,
}

impl PipeOutput {
    /// 等待两个读线程结束并解码捕获的字节。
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

/// 用两个线程分别抽干子进程的 stdout 与 stderr，避免话多的子进程写满管道缓冲后
/// 与等待它退出的父进程互相死锁。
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
        // ping 在所有受支持的 Windows 上都存在，且不会比间隔计数更快返回。
        CommandSpec::new("ping", cwd).args(["-n", "10", "127.0.0.1"])
    }

    #[cfg(not(windows))]
    fn sleep_spec(cwd: &Path) -> CommandSpec {
        CommandSpec::new("sh", cwd).args(["-c", "sleep 5"])
    }

    // 名字与模式体现它就是 danger-full-access 的直通实现。
    #[test]
    fn name_and_mode_describe_the_escape_hatch() {
        let sandbox = Unrestricted::new();
        assert_eq!(sandbox.name(), "unrestricted");
        assert_eq!(sandbox.mode(), SandboxMode::DangerFullAccess);
    }

    // 正常命令：退出码 0，stdout 被捕获，stderr 为空。
    #[test]
    fn runs_a_command_and_captures_stdout() {
        let dir = TestDir::new("echo");
        let output = Unrestricted.run(&echo_spec(dir.path())).expect("run echo");
        assert!(!output.timed_out);
        assert_eq!(output.status, Some(0));
        assert!(output.stdout.contains("hi"), "stdout: {:?}", output.stdout);
        assert!(output.stderr.is_empty(), "stderr: {:?}", output.stderr);
    }

    // 非零退出码原样报告，不算执行错误。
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

    // 超时命令被杀死：timed_out=true 且 status=None。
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

    // 程序不存在时报 Spawn，而不是静默成功。
    #[test]
    fn spawn_failure_is_an_error() {
        let dir = TestDir::new("missing");
        let spec = CommandSpec::new("drust-this-program-does-not-exist", dir.path());
        let error = Unrestricted
            .run(&spec)
            .expect_err("missing program must fail");
        assert!(matches!(error, SandboxError::Spawn { .. }), "{error}");
    }

    // 额外环境变量会传给子进程。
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
