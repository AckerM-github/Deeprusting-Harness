//! `drust-sandbox` seam 的 Windows 后端。
//!
//! 命令在受限令牌下运行（`DISABLE_MAX_PRIVILEGE | LUA_TOKEN | WRITE_RESTRICTED`），
//! 被放进配置了 `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` 的 job object，写权限由授予
//! 合成工作区 SID 的 ACL 条目收窄；任何装配失败都返回 `SandboxError`，
//! runner 绝不静默降级为无限制启动进程。

use std::path::Path;

use drust_sandbox::{
    check_path, CommandOutput, CommandSpec, PathAccess, Sandbox, SandboxError, SandboxMode,
};

#[cfg(windows)]
mod win;

/// 以 Windows 受限令牌、ACL 授予和 job object 为后端的沙箱。
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone)]
pub struct WindowsSandbox {
    mode: SandboxMode,
}

#[cfg(windows)]
impl WindowsSandbox {
    /// 为 `mode` 创建沙箱。
    ///
    /// `WorkspaceWrite` 的根在这里一次性规范化，保证路径策略与合成写 SID 始终指向
    /// 同一个目录。
    ///
    /// # Errors
    ///
    /// 工作区根无法规范化时返回 [`SandboxError::Io`]。
    pub fn new(mode: SandboxMode) -> Result<Self, SandboxError> {
        let mode = match mode {
            SandboxMode::WorkspaceWrite { root } => SandboxMode::WorkspaceWrite {
                root: std::fs::canonicalize(&root).map_err(|error| {
                    SandboxError::io(format!("workspace root {}: {error}", root.display()))
                })?,
            },
            other => other,
        };
        Ok(Self { mode })
    }
}

#[cfg(not(windows))]
impl WindowsSandbox {
    /// 非 Windows 占位实现：Windows 后端无法构造。
    pub fn new(mode: SandboxMode) -> Result<Self, SandboxError> {
        let _ = mode;
        Err(SandboxError::Unsupported(
            "the windows sandbox backend only runs on Windows".to_owned(),
        ))
    }
}

impl Sandbox for WindowsSandbox {
    fn name(&self) -> &'static str {
        "windows-sandbox"
    }

    fn mode(&self) -> SandboxMode {
        self.mode.clone()
    }

    fn check_path(&self, path: &Path, access: PathAccess) -> Result<(), SandboxError> {
        check_path(&self.mode, path, access)
    }

    #[cfg(windows)]
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, SandboxError> {
        win::run(&self.mode, spec)
    }

    #[cfg(not(windows))]
    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, SandboxError> {
        let _ = spec;
        Err(SandboxError::Unsupported(
            "the windows sandbox backend only runs on Windows".to_owned(),
        ))
    }
}

#[cfg(test)]
// 集成级测试：真正启动 cmd/ping，只在 Windows 上有意义。
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .expect("system clock")
                .as_nanos();
            let path = std::env::temp_dir().join(format!(
                "drust-sandbox-windows-{label}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).expect("create test directory");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn file(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.path.join(name);
            std::fs::write(&path, contents).expect("write test file");
            path
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn echo_spec(cwd: &Path) -> CommandSpec {
        CommandSpec::new("cmd", cwd).args(["/d", "/s", "/c", "echo hi"])
    }

    // 名字与模式如实报告给 seam 的调用方。
    #[test]
    fn exposes_its_name_and_mode() {
        let sandbox = WindowsSandbox::new(SandboxMode::ReadOnly).expect("create sandbox");
        assert_eq!(sandbox.name(), "windows-sandbox");
        assert_eq!(sandbox.mode(), SandboxMode::ReadOnly);
    }

    // 构造时把工作区根规范化成真实路径。
    #[test]
    fn canonicalizes_the_workspace_root() {
        let dir = TestDir::new("canonical");
        std::fs::create_dir_all(dir.path().join("nested")).expect("create nested dir");
        let requested = dir.path().join(".").join("nested").join("..");
        let sandbox =
            WindowsSandbox::new(SandboxMode::WorkspaceWrite { root: requested }).expect("sandbox");
        match sandbox.mode() {
            SandboxMode::WorkspaceWrite { root } => {
                assert_eq!(
                    root,
                    std::fs::canonicalize(dir.path()).expect("canonicalize test dir")
                );
            }
            other => panic!("unexpected mode: {other:?}"),
        }
    }

    // 根不存在时构造失败（fail-closed）。
    #[test]
    fn rejects_a_missing_workspace_root() {
        let dir = TestDir::new("missing-root");
        let missing = dir.path().join("absent");
        let error = WindowsSandbox::new(SandboxMode::WorkspaceWrite { root: missing })
            .expect_err("a missing root must fail closed");
        assert!(matches!(error, SandboxError::Io(_)), "error: {error}");
    }

    // ReadOnly：读与执行检查放行，写拒绝。
    #[test]
    fn read_only_policy_denies_writes() {
        let dir = TestDir::new("policy-read-only");
        let file = dir.file("data.txt", "hello");
        let sandbox = WindowsSandbox::new(SandboxMode::ReadOnly).expect("create sandbox");

        sandbox
            .check_path(&file, PathAccess::Read)
            .expect("reads are allowed");
        sandbox
            .check_path(&file, PathAccess::Execute)
            .expect("execute checks are allowed");

        let error = sandbox
            .check_path(&file, PathAccess::Write)
            .expect_err("writes are denied");
        assert!(
            matches!(
                error,
                SandboxError::Denied {
                    access: PathAccess::Write,
                    ..
                }
            ),
            "error: {error}"
        );
    }

    // WorkspaceWrite：根内可写、根外写被拒、读不受限、不存在的路径不可写。
    #[test]
    fn workspace_write_policy_bounds_writes_to_the_root() {
        let dir = TestDir::new("policy-workspace");
        let inside = dir.file("inside.txt", "inside");
        let outside_dir = TestDir::new("policy-outside");
        let outside = outside_dir.file("outside.txt", "outside");
        let sandbox = WindowsSandbox::new(SandboxMode::WorkspaceWrite {
            root: dir.path().to_path_buf(),
        })
        .expect("create sandbox");

        sandbox
            .check_path(&inside, PathAccess::Write)
            .expect("writes inside the root");
        sandbox
            .check_path(dir.path(), PathAccess::Write)
            .expect("the root itself is writable");
        sandbox
            .check_path(&outside, PathAccess::Read)
            .expect("reads are not bounded");

        let error = sandbox
            .check_path(&outside, PathAccess::Write)
            .expect_err("writes outside the root are denied");
        assert!(
            matches!(
                error,
                SandboxError::Denied {
                    access: PathAccess::Write,
                    ..
                }
            ),
            "error: {error}"
        );

        let missing = dir.path().join("absent.txt");
        let error = sandbox
            .check_path(&missing, PathAccess::Write)
            .expect_err("missing paths cannot be written");
        assert!(
            matches!(error, SandboxError::Denied { .. }),
            "error: {error}"
        );
    }

    // danger-full-access 的路径检查放行一切。
    #[test]
    fn danger_full_access_policy_allows_everything() {
        let dir = TestDir::new("policy-danger");
        let file = dir.file("data.txt", "hello");
        let sandbox = WindowsSandbox::new(SandboxMode::DangerFullAccess).expect("create sandbox");
        for access in [PathAccess::Read, PathAccess::Write, PathAccess::Execute] {
            sandbox
                .check_path(&file, access)
                .expect("danger mode allows every path");
        }
    }

    // danger-full-access 直接走无隔离实现，命令可正常执行。
    #[test]
    fn danger_full_access_runs_commands_directly() {
        let dir = TestDir::new("danger-run");
        let sandbox = WindowsSandbox::new(SandboxMode::DangerFullAccess).expect("create sandbox");
        let output = sandbox.run(&echo_spec(dir.path())).expect("run echo");
        assert!(!output.timed_out);
        assert_eq!(output.status, Some(0));
        assert!(output.stdout.contains("hi"), "stdout: {:?}", output.stdout);
        assert!(output.stderr.is_empty(), "stderr: {:?}", output.stderr);
    }

    // danger-full-access 同样执行超时并杀死进程。
    #[test]
    fn danger_full_access_enforces_timeouts() {
        let dir = TestDir::new("danger-timeout");
        let sandbox = WindowsSandbox::new(SandboxMode::DangerFullAccess).expect("create sandbox");
        let spec = CommandSpec::new("ping", dir.path())
            .args(["-n", "10", "127.0.0.1"])
            .timeout_ms(300);
        let started = Instant::now();
        let output = sandbox.run(&spec).expect("run timed command");
        assert!(output.timed_out, "expected a timeout");
        assert_eq!(output.status, None);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "timeout took {:?}",
            started.elapsed()
        );
    }

    // ReadOnly 下命令能在受限令牌里正常跑完。
    #[test]
    fn read_only_runs_commands_under_a_restricted_token() {
        let dir = TestDir::new("read-only-run");
        let sandbox = WindowsSandbox::new(SandboxMode::ReadOnly).expect("create sandbox");
        let output = sandbox.run(&echo_spec(dir.path())).expect("restricted run");
        assert!(!output.timed_out);
        assert_eq!(output.status, Some(0), "stderr: {}", output.stderr);
        assert!(output.stdout.contains("hi"), "stdout: {:?}", output.stdout);
    }

    // ReadOnly 下工作目录内的写也被拒绝。
    #[test]
    fn read_only_denies_writes_inside_the_working_directory() {
        let dir = TestDir::new("read-only-write");
        let sandbox = WindowsSandbox::new(SandboxMode::ReadOnly).expect("create sandbox");
        let spec =
            CommandSpec::new("cmd", dir.path()).args(["/d", "/s", "/c", "echo nope>blocked.txt"]);
        let output = sandbox.run(&spec).expect("restricted run");
        assert!(
            !dir.path().join("blocked.txt").exists(),
            "write was allowed"
        );
        assert_ne!(output.status, Some(0), "stdout: {:?}", output.stdout);
    }

    // WorkspaceWrite 下根内可以创建文件。
    #[test]
    fn workspace_write_can_create_files_inside_the_root() {
        let dir = TestDir::new("workspace-write");
        let sandbox = WindowsSandbox::new(SandboxMode::WorkspaceWrite {
            root: dir.path().to_path_buf(),
        })
        .expect("create sandbox");
        let spec =
            CommandSpec::new("cmd", dir.path()).args(["/d", "/s", "/c", "echo marker>inside.txt"]);
        let output = sandbox.run(&spec).expect("restricted run");
        assert_eq!(output.status, Some(0), "stderr: {}", output.stderr);
        let contents = std::fs::read_to_string(dir.path().join("inside.txt")).expect("read file");
        assert!(contents.contains("marker"), "contents: {contents:?}");
    }

    // WorkspaceWrite 下越出根的写被 ACL 拒绝。
    #[test]
    fn workspace_write_denies_writes_outside_the_root() {
        let dir = TestDir::new("workspace-outside");
        let sandbox = WindowsSandbox::new(SandboxMode::WorkspaceWrite {
            root: dir.path().to_path_buf(),
        })
        .expect("create sandbox");
        let label = format!("drust-sandbox-outside-{}", std::process::id());
        let outside = std::env::temp_dir().join(&label);
        let command = format!("echo nope>..\\{label}");
        let spec = CommandSpec::new("cmd", dir.path()).args(["/d", "/s", "/c", command.as_str()]);
        let output = sandbox.run(&spec).expect("restricted run");
        let _ = std::fs::remove_file(&outside);
        assert!(!outside.exists(), "write outside the root was allowed");
        assert_ne!(output.status, Some(0), "stdout: {:?}", output.stdout);
    }

    // 超时通过终止 job object 杀死整棵进程树。
    #[test]
    fn workspace_write_timeout_kills_the_process_tree() {
        let dir = TestDir::new("workspace-timeout");
        let sandbox = WindowsSandbox::new(SandboxMode::WorkspaceWrite {
            root: dir.path().to_path_buf(),
        })
        .expect("create sandbox");
        let spec = CommandSpec::new("ping", dir.path())
            .args(["-n", "10", "127.0.0.1"])
            .timeout_ms(300);
        let started = Instant::now();
        let output = sandbox.run(&spec).expect("run timed command");
        assert!(output.timed_out, "expected a timeout");
        assert_eq!(output.status, None);
        assert!(
            started.elapsed() < Duration::from_secs(4),
            "timeout took {:?}",
            started.elapsed()
        );
    }
}
