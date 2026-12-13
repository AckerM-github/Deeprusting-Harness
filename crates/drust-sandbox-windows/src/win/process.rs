//! 受限进程的启动、job object 准入、输出捕获与超时。
//!
//! 顺序是硬约束：挂起创建 → 放进 job object → 恢复线程；先恢复线程则子进程可能在
//! 受控前就运行或派生。任何一步失败都终止进程并返回错误，绝不放行。

use std::ffi::c_void;
use std::io::Read;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    GetLastError, SetHandleInformation, ERROR_PRIVILEGE_NOT_HELD, HANDLE, HANDLE_FLAG_INHERIT,
    WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{GRANT_ACCESS, REVOKE_ACCESS};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::{
    CreateProcessAsUserW, CreateProcessWithTokenW, GetExitCodeProcess, ResumeThread,
    TerminateProcess, WaitForSingleObject, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, INFINITE,
    PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
};

use crate::win::handle::OwnedHandle;
use crate::win::sid::Sid;
use crate::win::{acl, env, token, util};

use drust_sandbox::{CommandOutput, CommandSpec, Sandbox, SandboxError, SandboxMode};

/// 按请求的沙箱模式运行一条命令。
pub(crate) fn run(mode: &SandboxMode, spec: &CommandSpec) -> Result<CommandOutput, SandboxError> {
    match mode {
        SandboxMode::DangerFullAccess => drust_sandbox::Unrestricted::new().run(spec),
        SandboxMode::ReadOnly => run_restricted(None, spec),
        SandboxMode::WorkspaceWrite { root } => run_restricted(Some(root), spec),
    }
}

/// 在受限令牌下运行命令；`root` 存在时以工作区模式授予写权限。
fn run_restricted(root: Option<&Path>, spec: &CommandSpec) -> Result<CommandOutput, SandboxError> {
    let workspace_sid = match root {
        Some(root) => Some(Sid::workspace_write(root)?),
        None => None,
    };

    // 工作区授予是常驻的：运行结束后仍保留，后续命令不必重新授权就能继续写。
    if let (Some(root), Some(workspace_sid)) = (root, workspace_sid.as_ref()) {
        acl::set_dir_ace(root, workspace_sid, GRANT_ACCESS, token::GRANT_MASK)?;
    }

    let temp = match workspace_sid.as_ref() {
        Some(workspace_sid) => Some(TempWorkspace::create(workspace_sid)?),
        None => None,
    };

    // TEMP/TMP 指向私有临时目录，否则受限子进程写用户 TEMP 会被 ACL 拒绝。
    let mut overrides: Vec<(String, String)> = Vec::new();
    if let Some(temp) = temp.as_ref() {
        let text = temp.text();
        overrides.push(("TEMP".to_owned(), text.clone()));
        overrides.push(("TMP".to_owned(), text));
    }
    overrides.extend(spec.env.iter().cloned());

    // 读模式没有工作区 SID，退而用 Everyone 作为默认 DACL 的授权对象。
    let default_dacl_sid = match workspace_sid.as_ref() {
        Some(sid) => sid.clone(),
        None => Sid::world()?,
    };
    let restricted = token::restricted(workspace_sid.as_ref(), &default_dacl_sid)?;
    let environment = if overrides.is_empty() {
        None
    } else {
        Some(env::environment_block(&overrides)?)
    };

    spawn(restricted.raw(), environment.as_deref(), spec)
}

/// 仅为一次运行授予合成工作区 SID 的私有临时目录；Drop 时撤销 ACE 并删除目录。
struct TempWorkspace {
    path: PathBuf,
    workspace_sid: Sid,
}

impl TempWorkspace {
    fn create(workspace_sid: &Sid) -> Result<Self, SandboxError> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default();
        let path =
            std::env::temp_dir().join(format!("drust-sandbox-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).map_err(|error| {
            SandboxError::io(format!("create private temp {}: {error}", path.display()))
        })?;
        if let Err(error) = acl::set_dir_ace(&path, workspace_sid, GRANT_ACCESS, token::GRANT_MASK)
        {
            let _ = std::fs::remove_dir_all(&path);
            return Err(error);
        }
        Ok(Self {
            path,
            workspace_sid: workspace_sid.clone(),
        })
    }

    fn text(&self) -> String {
        self.path.to_string_lossy().into_owned()
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = acl::set_dir_ace(&self.path, &self.workspace_sid, REVOKE_ACCESS, 0);
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// kill-on-close 的 job object：关闭最后一个句柄会杀死 job 里仍在运行的进程，
/// 因此辅助进程无法比本次运行活得更久。
struct Job {
    handle: OwnedHandle,
}

impl Job {
    fn create() -> Result<Self, SandboxError> {
        let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        let handle = OwnedHandle::new(raw)
            .ok_or_else(|| SandboxError::io(util::win32_error("CreateJobObjectW")))?;
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                handle.raw(),
                JobObjectExtendedLimitInformation,
                &info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION as *const c_void,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(SandboxError::io(util::win32_error(
                "SetInformationJobObject",
            )));
        }
        Ok(Self { handle })
    }

    fn raw(&self) -> HANDLE {
        self.handle.raw()
    }
}

/// 一根匿名管道；`read` 与 `write` 是两端。
struct Pipe {
    read: OwnedHandle,
    write: OwnedHandle,
}

impl Pipe {
    fn create() -> Result<Self, SandboxError> {
        let attributes = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: 1,
        };
        let mut read: HANDLE = std::ptr::null_mut();
        let mut write: HANDLE = std::ptr::null_mut();
        if unsafe { CreatePipe(&mut read, &mut write, &attributes, 0) } == 0 {
            return Err(SandboxError::io(util::win32_error("CreatePipe")));
        }
        let read = OwnedHandle::new(read)
            .ok_or_else(|| SandboxError::io("CreatePipe returned an invalid read handle"))?;
        let write = OwnedHandle::new(write)
            .ok_or_else(|| SandboxError::io("CreatePipe returned an invalid write handle"))?;
        Ok(Self { read, write })
    }
}

/// 三条标准流在父进程侧与子进程侧的句柄。
struct Stdio {
    stdin_read: OwnedHandle,
    stdin_write: OwnedHandle,
    stdout_read: OwnedHandle,
    stdout_write: OwnedHandle,
    stderr_read: OwnedHandle,
    stderr_write: OwnedHandle,
}

impl Stdio {
    fn create() -> Result<Self, SandboxError> {
        let stdin = Pipe::create()?;
        let stdout = Pipe::create()?;
        let stderr = Pipe::create()?;

        // 只有子进程那一端可以继承，父进程端必须清掉继承位。
        clear_inherit(&stdin.write)?;
        clear_inherit(&stdout.read)?;
        clear_inherit(&stderr.read)?;

        Ok(Self {
            stdin_read: stdin.read,
            stdin_write: stdin.write,
            stdout_read: stdout.read,
            stdout_write: stdout.write,
            stderr_read: stderr.read,
            stderr_write: stderr.write,
        })
    }
}

/// 清掉句柄的继承位。
fn clear_inherit(handle: &OwnedHandle) -> Result<(), SandboxError> {
    if unsafe { SetHandleInformation(handle.raw(), HANDLE_FLAG_INHERIT, 0) } == 0 {
        return Err(SandboxError::io(util::win32_error("SetHandleInformation")));
    }
    Ok(())
}

/// 以指定令牌与可选环境块启动子进程，并在超时内等待、收集输出。
fn spawn(
    token: HANDLE,
    environment: Option<&[u16]>,
    spec: &CommandSpec,
) -> Result<CommandOutput, SandboxError> {
    let job = Job::create()?;
    let stdio = Stdio::create()?;

    let mut startup: STARTUPINFOW = unsafe { std::mem::zeroed() };
    startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
    startup.dwFlags = STARTF_USESTDHANDLES;
    startup.hStdInput = stdio.stdin_read.raw();
    startup.hStdOutput = stdio.stdout_write.raw();
    startup.hStdError = stdio.stderr_write.raw();

    let mut command_line = util::command_line(&spec.program, &spec.args);
    let current_directory = util::wide_path(&spec.cwd);
    let environment_pointer =
        environment.map_or(std::ptr::null(), |block| block.as_ptr().cast::<c_void>());
    // 先挂起创建：等进程放进 job object 后再 ResumeThread，避免它在受控前就派生。
    let creation_flags = CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT;

    let mut process_info: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    let created = unsafe {
        CreateProcessAsUserW(
            token,
            std::ptr::null(),
            command_line.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1,
            creation_flags,
            environment_pointer,
            current_directory.as_ptr(),
            &startup,
            &mut process_info,
        )
    };
    if created == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_PRIVILEGE_NOT_HELD {
            return Err(SandboxError::spawn(format!(
                "CreateProcessAsUserW({}): win32 error {error}",
                spec.program
            )));
        }
        // 没有 SeAssignPrimaryTokenPrivilege 时退到基于令牌的 CreateProcessWithTokenW；
        // 它再失败也照样 fail-closed。
        let created = unsafe {
            CreateProcessWithTokenW(
                token,
                0,
                std::ptr::null(),
                command_line.as_mut_ptr(),
                creation_flags,
                environment_pointer,
                current_directory.as_ptr(),
                &startup,
                &mut process_info,
            )
        };
        if created == 0 {
            return Err(SandboxError::spawn(format!(
                "CreateProcessWithTokenW({}): win32 error {}",
                spec.program,
                unsafe { GetLastError() }
            )));
        }
    }

    let process = OwnedHandle::new(process_info.hProcess)
        .ok_or_else(|| SandboxError::io("CreateProcess returned no process handle"))?;
    let thread = OwnedHandle::new(process_info.hThread)
        .ok_or_else(|| SandboxError::io("CreateProcess returned no thread handle"))?;

    // 子进程已继承它的管道端；关闭父进程这边的副本，读线程才能看到 EOF。
    drop(stdio.stdin_read);
    drop(stdio.stdout_write);
    drop(stdio.stderr_write);

    // 进不了 job 就杀掉并报错：不能放一个不受 job 约束的进程继续跑。
    if unsafe { AssignProcessToJobObject(job.raw(), process.raw()) } == 0 {
        unsafe {
            TerminateProcess(process.raw(), 1);
        }
        return Err(SandboxError::spawn(util::win32_error(
            "AssignProcessToJobObject",
        )));
    }
    // 恢复失败同样先终止进程，再报错。
    if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
        unsafe {
            TerminateProcess(process.raw(), 1);
        }
        return Err(SandboxError::spawn(util::win32_error("ResumeThread")));
    }

    // 不向子进程 stdin 写任何东西：立刻关掉写端以发出 EOF。
    drop(stdio.stdin_write);

    let stdout_reader = spawn_reader(stdio.stdout_read);
    let stderr_reader = spawn_reader(stdio.stderr_read);

    let wait_ms = match spec.timeout_ms {
        Some(milliseconds) => milliseconds.min(u64::from(INFINITE - 1)) as u32,
        None => INFINITE,
    };
    let wait_result = unsafe { WaitForSingleObject(process.raw(), wait_ms) };

    let mut timed_out = false;
    // 超时先终止整个 job（含子进程树），5 秒内仍未退出再 TerminateProcess，
    // 两者都失败才报 Timeout——Timeout 表示“超时无法被强制执行”。
    if wait_result == WAIT_TIMEOUT {
        timed_out = true;
        unsafe {
            TerminateJobObject(job.raw(), 1);
        }
        if unsafe { WaitForSingleObject(process.raw(), 5_000) } != WAIT_OBJECT_0 {
            unsafe {
                TerminateProcess(process.raw(), 1);
            }
            if unsafe { WaitForSingleObject(process.raw(), 5_000) } != WAIT_OBJECT_0 {
                return Err(SandboxError::Timeout(spec.timeout_ms.unwrap_or_default()));
            }
        }
    } else if wait_result != WAIT_OBJECT_0 {
        return Err(SandboxError::io(format!(
            "WaitForSingleObject({}): win32 error {}",
            spec.program,
            unsafe { GetLastError() }
        )));
    }

    let mut exit_code = 0u32;
    if unsafe { GetExitCodeProcess(process.raw(), &mut exit_code) } == 0 {
        return Err(SandboxError::io(util::win32_error("GetExitCodeProcess")));
    }

    drop(thread);
    drop(process);
    drop(job);

    let stdout = collect(stdout_reader);
    let stderr = collect(stderr_reader);

    Ok(CommandOutput {
        status: if timed_out {
            None
        } else {
            Some(exit_code as i32)
        },
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        timed_out,
    })
}

/// 在后台线程里把管道读到 mpsc；句柄所有权随线程转移。
fn spawn_reader(handle: OwnedHandle) -> mpsc::Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    // 裸 handle 不是 Send：以 usize 传过线程边界，进了读线程后立刻变回 File，
    // 由该线程独占所有权并负责关闭。
    let raw = handle.into_raw() as usize;
    thread::spawn(move || {
        let mut file = unsafe { std::fs::File::from_raw_handle(raw as HANDLE) };
        let mut chunk = [0u8; 8192];
        loop {
            match file.read(&mut chunk) {
                Ok(0) => break,
                Ok(count) => {
                    if sender.send(chunk[..count].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });
    receiver
}

/// 收集读线程的全部输出；最多再等 5 秒，避免句柄异常时永久阻塞。
fn collect(receiver: mpsc::Receiver<Vec<u8>>) -> Vec<u8> {
    let mut bytes = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    bytes
}
