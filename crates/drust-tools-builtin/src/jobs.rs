//! jobs 工具：后台启动命令，之后再读输出或停止它。
//!
//! job 表是进程级全局的：本进程内所有会话共用一张表，用随机 id 索引；
//! 输出被截进有界缓冲区（超限时丢最旧的头部、保留最新的尾部），
//! 因此再能刷输出的命令也不会让内存无界增长。
//! 本模块不负责 shell 的启动细节（见 shell 模块），也不做跨进程持久化。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};
use tokio::io::AsyncReadExt;

use drust_tools::{Result, Tool, ToolContext, ToolError, ToolOutcome};

// 每个 job 保留的输出字节上限；超出后从头部丢弃，优先保住最新输出。
const OUTPUT_LIMIT: usize = 256 * 1024;
// 默认不等待：一次 output 调用立刻返回当前快照。
const DEFAULT_WAIT_MS: u64 = 0;
// 单次 output 的最长等待 60 秒，避免把 turn 挂死。
const MAX_WAIT_MS: u64 = 60_000;

/// 一个后台命令及其共享句柄；读输出任务与 kill 任务通过 Arc 共享这些状态。
struct Job {
    id: String,
    command: String,
    started: std::time::Instant,
    cancel: Arc<AtomicBool>,
    output: Arc<Mutex<String>>,
    status: Arc<Mutex<JobStatus>>,
}

/// job 的生命周期状态；终态一旦写入就不再回到 Running。
#[derive(Clone, PartialEq, Eq)]
enum JobStatus {
    Running,
    Exited(Option<i32>),
    Killed,
}

impl JobStatus {
    // 回显用稳定字符串（running/exited(code)/killed），测试与会话历史都依赖它。
    fn name(&self) -> String {
        match self {
            Self::Running => "running".to_string(),
            Self::Exited(Some(code)) => format!("exited({code})"),
            Self::Exited(None) => "exited(unknown)".to_string(),
            Self::Killed => "killed".to_string(),
        }
    }
}

// 进程级单例：OnceLock 保证只初始化一次，Mutex 串行化对 job 表的增删查。
fn table() -> &'static Mutex<BTreeMap<String, Job>> {
    static JOBS: OnceLock<Mutex<BTreeMap<String, Job>>> = OnceLock::new();
    JOBS.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// 后台命令管理工具：start / list / output / kill。
pub struct Jobs;

#[async_trait::async_trait]
impl Tool for Jobs {
    fn name(&self) -> &str {
        "jobs"
    }

    fn description(&self) -> &str {
        "Run a command in the background without blocking the turn. Actions: \
         start (returns a job id), list, output (optionally wait_ms), kill."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "action": {"type": "string", "enum": ["start", "list", "output", "kill"]},
                "command": {"type": "string", "description": "Command to start; required for start."},
                "job_id": {"type": "string", "description": "Job to read or stop."},
                "wait_ms": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": MAX_WAIT_MS,
                    "description": "For output: wait this long for the job to finish."
                }
            },
            "required": ["action"],
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        // 会改动全局 job 表，并发调用无法保证 start 与 kill 的先后语义。
        false
    }

    fn requires_approval(&self, args: &Value) -> bool {
        // 只有 start 会真正执行命令，因此仅它需要审批；查询类动作不打扰用户。
        args.get("action").and_then(Value::as_str) == Some("start")
    }

    async fn call(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("action must be a string".into()))?;
        match action {
            "start" => self.start(&args, ctx).await,
            "list" => Ok(ToolOutcome::ok(self.list())),
            "output" => self.output(&args).await,
            "kill" => self.kill(&args).await,
            other => Err(ToolError::InvalidArgs(format!(
                "unknown action {other:?}; expected start, list, output or kill"
            ))),
        }
    }
}

impl Jobs {
    // 启动子进程并 spawn 一个收集任务；返回的 id 是之后 output/kill 的唯一凭据。
    async fn start(&self, args: &Value, ctx: &ToolContext) -> Result<ToolOutcome> {
        let command = args
            .get("command")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::InvalidArgs("command must be a string".into()))?
            .to_string();

        let mut child = crate::shell::spawn_shell(&command, ctx.cwd())?;
        let id = format!("job_{}", &uuid_ish()[..12]);
        let cancel = Arc::new(AtomicBool::new(false));
        let output = Arc::new(Mutex::new(String::new()));
        let status = Arc::new(Mutex::new(JobStatus::Running));

        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let job = Job {
            id: id.clone(),
            command: command.clone(),
            started: std::time::Instant::now(),
            cancel: Arc::clone(&cancel),
            output: Arc::clone(&output),
            status: Arc::clone(&status),
        };
        table()
            .lock()
            .map_err(|_| ToolError::Io("job table is poisoned".into()))?
            .insert(id.clone(), job);

        // stdout/stderr 汇入同一个缓冲区，且用 select 与 kill 信号竞争：
        // 被 kill 时直接终止子进程并置 Killed，不再等读任务自然结束。
        tokio::spawn(async move {
            let out = Arc::clone(&output);
            let err = Arc::clone(&output);
            let read_out = async move {
                if let Some(mut stdout) = stdout {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = stdout.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        push(&out, &buf[..n]);
                    }
                }
            };
            let read_err = async move {
                if let Some(mut stderr) = stderr {
                    let mut buf = [0u8; 8192];
                    while let Ok(n) = stderr.read(&mut buf).await {
                        if n == 0 {
                            break;
                        }
                        push(&err, &buf[..n]);
                    }
                }
            };
            let killer = async {
                loop {
                    if cancel.load(Ordering::SeqCst) {
                        return;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            };
            tokio::select! {
                _ = async { tokio::join!(read_out, read_err); } => {}
                _ = killer => {
                    let _ = child.kill().await;
                    if let Ok(mut guard) = status.lock() {
                        *guard = JobStatus::Killed;
                    }
                    return;
                }
            }
            let code = child.wait().await.ok().and_then(|status| status.code());
            if let Ok(mut guard) = status.lock() {
                if *guard != JobStatus::Killed {
                    *guard = JobStatus::Exited(code);
                }
            }
        });

        Ok(ToolOutcome::ok(format!(
            "started {id}: {command}\nuse jobs {{\"action\":\"output\",\"job_id\":\"{id}\"}} to read it"
        )))
    }

    fn list(&self) -> String {
        let Ok(jobs) = table().lock() else {
            return "job table is poisoned".to_string();
        };
        if jobs.is_empty() {
            return "(no jobs)".to_string();
        }
        jobs.values()
            .map(|job| {
                let status = job
                    .status
                    .lock()
                    .map(|s| s.name())
                    .unwrap_or_else(|_| "unknown".to_string());
                format!(
                    "{}  {:>7.1}s  {}  {}",
                    job.id,
                    job.started.elapsed().as_secs_f64(),
                    status,
                    shorten(&job.command, 60)
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    // 轮询等待：每 100ms 取一次快照，直到 job 离开 running 或到达 deadline。
    // 用轮询而不是通知，是为了不把 job 的完成信号暴露给工具层。
    async fn output(&self, args: &Value) -> Result<ToolOutcome> {
        let id = job_id(args)?;
        let wait_ms = args
            .get("wait_ms")
            .and_then(Value::as_u64)
            .map(|value| value.min(MAX_WAIT_MS))
            .unwrap_or(DEFAULT_WAIT_MS);
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(wait_ms);
        loop {
            let (status, text) = {
                let jobs = table()
                    .lock()
                    .map_err(|_| ToolError::Io("job table is poisoned".into()))?;
                let job = jobs
                    .get(&id)
                    .ok_or_else(|| ToolError::NotFound(format!("unknown job {id}")))?;
                let status = job
                    .status
                    .lock()
                    .map(|s| s.name())
                    .unwrap_or_else(|_| "unknown".to_string());
                let text = job
                    .output
                    .lock()
                    .map(|buffer| buffer.clone())
                    .unwrap_or_default();
                (status, text)
            };
            if status != "running" || std::time::Instant::now() >= deadline {
                let mut text = text;
                if text.trim().is_empty() {
                    text = "(no output yet)".to_string();
                }
                return Ok(ToolOutcome::ok(format!("status: {status}\n{text}")));
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    async fn kill(&self, args: &Value) -> Result<ToolOutcome> {
        let id = job_id(args)?;
        let cancel = {
            let jobs = table()
                .lock()
                .map_err(|_| ToolError::Io("job table is poisoned".into()))?;
            let job = jobs
                .get(&id)
                .ok_or_else(|| ToolError::NotFound(format!("unknown job {id}")))?;
            Arc::clone(&job.cancel)
        };
        cancel.store(true, Ordering::SeqCst);
        // 最多等 3 秒（30 × 100ms）让收集任务收尾；超时也算已发 kill 请求。
        for _ in 0..30 {
            let status = {
                let jobs = table()
                    .lock()
                    .map_err(|_| ToolError::Io("job table is poisoned".into()))?;
                jobs.get(&id)
                    .and_then(|job| job.status.lock().ok().map(|s| s.name()))
            };
            if let Some(status) = status {
                if status != "running" {
                    return Ok(ToolOutcome::ok(format!("{id}: {status}")));
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok(ToolOutcome::ok(format!(
            "{id}: kill requested; it is still shutting down"
        )))
    }
}

// 统一的 job_id 参数读取：缺失或非字符串都报参数错误。
fn job_id(args: &Value) -> Result<String> {
    args.get("job_id")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| ToolError::InvalidArgs("job_id must be a string".into()))
}

// 有界追加：先按 UTF-8 有损解码，再按字符边界裁掉超限的头部片段，
// 保证缓冲区始终是合法字符串且不超过 OUTPUT_LIMIT。
fn push(buffer: &Arc<Mutex<String>>, bytes: &[u8]) {
    if let Ok(mut text) = buffer.lock() {
        text.push_str(&String::from_utf8_lossy(bytes));
        if text.len() > OUTPUT_LIMIT {
            let mut cut = text.len() - OUTPUT_LIMIT;
            while !text.is_char_boundary(cut) {
                cut += 1;
            }
            text.drain(..cut);
        }
    }
}

// 按字符（不是字节）截断，避免把多字节字符切成半个。
fn shorten(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// 便宜的唯一 id 后缀：用时间纳秒 + 进程 id 做哈希，避免为生成 id 引入 uuid 依赖。
fn uuid_ish() -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        .hash(&mut hasher);
    std::process::id().hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}
// 测试覆盖 start→output 回读、list、kill、未知 job 与缺参校验。
#[cfg(test)]
mod tests {
    use super::*;

    // 统一用临时目录作为会话 cwd，测试不碰真实工作区。
    fn ctx() -> ToolContext {
        ToolContext::new(std::env::temp_dir())
    }

    // 跨平台的 echo 命令：Windows 用 PowerShell，其它平台用 sh。
    fn echo(value: &str) -> String {
        if cfg!(windows) {
            format!("Write-Output '{value}'")
        } else {
            format!("echo '{value}'")
        }
    }

    // 跨平台的休眠命令，用于构造需要被 kill 的长任务。
    fn sleep_ms(ms: u64) -> String {
        if cfg!(windows) {
            format!("Start-Sleep -Milliseconds {ms}; Write-Output slept")
        } else {
            format!("sleep {}; echo slept", ms as f64 / 1000.0)
        }
    }

    // 启动→等待→回读：输出内容与退出码都要出现在回执里。
    #[tokio::test]
    async fn a_started_job_reports_its_output_and_exit_code() {
        let tool = Jobs;
        let started = tool
            .call(
                json!({"action": "start", "command": echo("hello-job")}),
                &ctx(),
            )
            .await
            .expect("start");
        assert!(!started.is_error, "{}", started.content);
        let id = started
            .content
            .split_whitespace()
            .nth(1)
            .expect("job id in the reply")
            .trim_end_matches(':')
            .to_string();

        let read = tool
            .call(
                json!({"action": "output", "job_id": id, "wait_ms": 5000}),
                &ctx(),
            )
            .await
            .expect("output");
        assert!(!read.is_error, "{}", read.content);
        assert!(read.content.contains("hello-job"), "{}", read.content);
        assert!(
            read.content.starts_with("status: exited(0)"),
            "{}",
            read.content
        );
    }

    // list 能看到已启动的 job 及其命令。
    #[tokio::test]
    async fn list_shows_the_job_and_its_state() {
        let tool = Jobs;
        let started = tool
            .call(
                json!({"action": "start", "command": echo("listed-job")}),
                &ctx(),
            )
            .await
            .expect("start");
        let id = started
            .content
            .split_whitespace()
            .nth(1)
            .unwrap()
            .trim_end_matches(':')
            .to_string();
        let _ = tool
            .call(
                json!({"action": "output", "job_id": id, "wait_ms": 5000}),
                &ctx(),
            )
            .await
            .expect("output");

        let listed = tool
            .call(json!({"action": "list"}), &ctx())
            .await
            .expect("list");
        assert!(listed.content.contains(&id), "{}", listed.content);
        assert!(listed.content.contains("listed-job"), "{}", listed.content);
    }

    // kill 长任务后状态应变为 killed。
    #[tokio::test]
    async fn killing_a_long_job_stops_it() {
        let tool = Jobs;
        let started = tool
            .call(
                json!({"action": "start", "command": sleep_ms(30_000)}),
                &ctx(),
            )
            .await
            .expect("start");
        let id = started
            .content
            .split_whitespace()
            .nth(1)
            .unwrap()
            .trim_end_matches(':')
            .to_string();

        let killed = tool
            .call(json!({"action": "kill", "job_id": id}), &ctx())
            .await
            .expect("kill");
        assert!(!killed.is_error, "{}", killed.content);
        assert!(killed.content.contains("killed"), "{}", killed.content);
    }

    // 未知 job_id 映射为 NotFound。
    #[tokio::test]
    async fn an_unknown_job_is_not_found() {
        let tool = Jobs;
        let err = tool
            .call(json!({"action": "output", "job_id": "job_nope"}), &ctx())
            .await
            .expect_err("unknown job");
        assert!(matches!(err, ToolError::NotFound(_)), "{err:?}");
    }

    // start 缺 command 是参数错误。
    #[tokio::test]
    async fn starting_without_a_command_is_invalid() {
        let tool = Jobs;
        let err = tool
            .call(json!({"action": "start"}), &ctx())
            .await
            .expect_err("missing command");
        assert!(matches!(err, ToolError::InvalidArgs(_)), "{err:?}");
    }
}
