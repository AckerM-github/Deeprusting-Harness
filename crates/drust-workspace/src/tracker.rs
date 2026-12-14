//! 调用 git，并把它的输出解析成变更列表。
//!
//! 只跑固定几条只读命令（porcelain=v2 status、numstat diff、单路径 diff），输出用
//! NUL 分帧，因此路径里出现空格、引号或换行也不会错位。git 缺失、目录不存在、
//! 超时或退出码非零都统一降级为“没有观测”，而不是让观测影响 turn 结果。
//!
//! 两条来自审查的硬约束：
//! 1. 子进程 stdout 必须边跑边读。git 的输出可能超过管道缓冲（Windows 约 64KiB），
//!    先等退出再读会让父子进程互相等死，最后被超时误杀——旧实现因此“脏文件一多就
//!    永久无 diff”。下面的实现把两个管道交给独立线程，父进程只做带超时的 wait。
//! 2. 任何一次调用的输出、保留文件数、返回给 UI 的 diff 文本都有上限，事件与日志
//!    不能随仓库规模膨胀。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// 单次 `git` 调用的超时上限，超过就放弃本次调用。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1_000);

/// 单次 git 调用保留的 stdout 上限。超出部分会继续读掉但丢弃，避免子进程写满管道阻塞。
pub const MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;

/// stderr 只保留尾部用于日志，上限比 stdout 更小。
const MAX_STDERR_BYTES: usize = 8 * 1024;

/// 一条快照最多保留的变更文件数；超出部分按路径序截断并告警（事件有体积上限）。
pub const MAX_FILES: usize = 256;

/// 单路径 diff 文本的默认上限；桌面「点开看 git diff」按这个大小截断。
pub const MAX_DIFF_BYTES: usize = 256 * 1024;

/// 计算内容指纹时最多读取的字节数；更大的文件只用长度与修改时间。
const FINGERPRINT_MAX_BYTES: u64 = 1024 * 1024;

/// 等待子进程退出时 try_wait 的轮询间隔。
const POLL_INTERVAL: Duration = Duration::from_millis(5);

/// 平台上的“空设备”路径，用于给未跟踪文件生成补丁。
#[cfg(windows)]
const NULL_DEVICE: &str = "NUL";
/// 平台上的“空设备”路径，用于给未跟踪文件生成补丁。
#[cfg(not(windows))]
const NULL_DEVICE: &str = "/dev/null";

/// 一个路径发生了什么变更。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeStatus {
    /// 路径现在存在，之前不存在。
    Added,
    /// 路径原本存在，内容发生了变化。
    Modified,
    /// 路径原本存在，现在已删除。
    Deleted,
    /// 路径被移动/重命名；`path` 是目标位置。
    Renamed,
    /// 路径未被 git 跟踪。
    Untracked,
}

impl ChangeStatus {
    /// 事件与 UI 中使用的稳定名称。
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Untracked => "untracked",
        }
    }
}

/// 一个变更文件；git 能给出时附带增删行数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// 相对仓库根的路径。
    pub path: String,
    /// 变更状态。
    pub status: ChangeStatus,
    /// 新增行数（git 给出数字时）。
    pub additions: u64,
    /// 删除行数（git 给出数字时）。
    pub deletions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    status: ChangeStatus,
    additions: u64,
    deletions: u64,
    // git 的状态与增删行数不足以发现「同长度、同行数」的再次修改
    // （例如覆盖写同一行），所以每个脏路径再带一个内容指纹。
    fingerprint: u64,
}

/// 某一时刻脏路径的视图，按路径索引。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: BTreeMap<String, Entry>,
    /// 是否有文件因为超过 `MAX_FILES` 被截断；调用方可以据此提示“只显示前 N 个”。
    truncated: bool,
}

impl Snapshot {
    /// 状态或增删行数与 `before` 不同的文件。
    ///
    /// `self` 是较晚的快照。结果为空表示在 git 看来这个 turn 什么都没改。
    pub fn changed_since(&self, before: &Snapshot) -> Vec<FileChange> {
        self.entries
            .iter()
            .filter(|(path, entry)| before.entries.get(*path) != Some(*entry))
            .map(|(path, entry)| FileChange {
                path: path.clone(),
                status: entry.status,
                additions: entry.additions,
                deletions: entry.deletions,
            })
            .collect()
    }

    /// 工作树是否完全没有脏路径。
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 快照里的文件数（已被 `MAX_FILES` 截断时就是上限值）。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// 是否因超过 `MAX_FILES` 而丢掉了部分文件。
    pub fn truncated(&self) -> bool {
        self.truncated
    }
}

/// 读取以 `root` 为根的工作树。
#[derive(Debug, Clone)]
pub struct WorkspaceTracker {
    root: PathBuf,
    timeout: Duration,
}

impl WorkspaceTracker {
    /// 跟踪 `root` 处的工作树。
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// 覆盖单条命令的超时。
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// 被跟踪的根目录。
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// 根目录是 git 工作树时返回 `Some(snapshot)`，否则返回 `None`；调用方
    /// 正是靠这个 `None` 决定跳过 workspace 事件。
    pub fn snapshot(&self) -> Option<Snapshot> {
        let status = self.git(&["status", "--porcelain=v2", "-z"])?;
        let mut entries = parse_status(&status);
        match self.git_quiet(&["diff", "--numstat", "-z", "HEAD"]) {
            Some(numstat) => apply_numstat(&mut entries, &numstat),
            // 空仓库（还没有第一个 commit）时 HEAD 不存在，numstat 必然失败；
            // 这不是错误，保留 0 行数即可，所以只记 debug。
            None => tracing::debug!(
                root = %self.root.display(),
                "git diff --numstat 不可用（空仓库或仓库未就绪），行数按 0 处理"
            ),
        }
        let truncated = entries.len() > MAX_FILES;
        // 指纹只对保留在快照里的脏路径计算；被截断掉的不参与比较。
        for (path, entry) in entries.iter_mut() {
            entry.fingerprint = path_fingerprint(&self.root, path);
        }
        if truncated {
            let total = entries.len();
            entries = entries.into_iter().take(MAX_FILES).collect();
            tracing::warn!(
                root = %self.root.display(),
                total,
                kept = MAX_FILES,
                "workspace 变更文件数超过上限，已按路径序截断"
            );
        }
        Some(Snapshot { entries, truncated })
    }

    fn git(&self, args: &[&str]) -> Option<Vec<u8>> {
        let output = run_git(&self.root, args, self.timeout)?;
        if !output.success {
            tracing::warn!(
                root = %self.root.display(),
                args = ?args,
                stderr = %tail(&output.stderr),
                "git 调用失败，本次 workspace 观测跳过"
            );
            return None;
        }
        Some(complete_frames(output))
    }

    /// 失败只记 debug 的调用：`git diff --numstat HEAD` 在空仓库里失败属于正常降级。
    fn git_quiet(&self, args: &[&str]) -> Option<Vec<u8>> {
        let output = run_git(&self.root, args, self.timeout)?;
        if !output.success {
            tracing::debug!(
                root = %self.root.display(),
                args = ?args,
                stderr = %tail(&output.stderr),
                "可选的 git 调用失败，按降级处理"
            );
            return None;
        }
        Some(complete_frames(output))
    }
}

/// 从 `start` 开始向上找第一个包含 `.git` 的目录（普通工作树、子模块与 worktree
/// 都用 `.git` 文件/目录标记，不区分类型）。找不到返回 `None`。
pub fn find_git_root(start: impl AsRef<Path>) -> Option<PathBuf> {
    let start = start.as_ref();
    let mut current = if start.is_absolute() {
        start.to_path_buf()
    } else {
        std::env::current_dir().ok()?.join(start)
    };
    // 允许传入文件路径：从它所在的目录开始找。
    if !current.is_dir() {
        current = current.parent()?.to_path_buf();
    }
    loop {
        if current.join(".git").exists() {
            return Some(current);
        }
        match current.parent() {
            Some(parent) if parent != current => current = parent.to_path_buf(),
            _ => return None,
        }
    }
}

/// 单路径 diff 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathDiff {
    /// 统一格式（unified）的补丁文本；未跟踪文件退化为合成的“新增文件”补丁。
    pub text: String,
    /// 是否因为超过 `max_bytes` 或 git 输出上限被截断。
    pub truncated: bool,
    /// 补丁的总字节数（截断时是上限前读到的长度）。
    pub bytes: u64,
}

/// 读取 `root` 下 `path` 的 git 补丁，最多保留 `max_bytes` 字节。
///
/// `path` 必须是相对仓库根的路径；绝对路径与含 `..` 的路径会被拒绝，避免桌面
/// 命令被拿来越界读文件。未跟踪文件不在 `git diff` 里，这里用 `--no-index` 对
/// 空设备生成补丁，失败时退化成“整个文件都是新增行”的合成补丁。
pub fn diff_path(root: &Path, path: &str, max_bytes: usize) -> Option<PathDiff> {
    let relative = relative_path(path)?;
    let relative_str = relative.to_str()?;
    // -- 之后的路径永不被当成选项，--no-color 只是给日志/UI 保证稳定输出。
    let mut patch = run_git(
        root,
        &["diff", "--no-color", "--", relative_str],
        DEFAULT_TIMEOUT,
    )
    // 第一次 git 调用可能因为冷启动或超过 1s 超时返回 None；那只是“这次没读到”，
    // 不应该让整次观测失败——继续走 --no-index 与合成补丁两条兜底。
    .unwrap_or(GitOutput {
        stdout: Vec::new(),
        stderr: String::new(),
        success: false,
        truncated: false,
    });
    if patch.stdout.is_empty() {
        // 未跟踪文件：用 --no-index 对空设备生成补丁；--no-index 有差异时退出码是 1，
        // 这里只看 stdout，不看 success。空设备写法在 Windows/Unix 不同。
        if let Some(no_index) = run_git(
            root,
            &[
                "diff",
                "--no-color",
                "--no-index",
                "--",
                NULL_DEVICE,
                relative_str,
            ],
            DEFAULT_TIMEOUT,
        ) {
            if !no_index.stdout.is_empty() {
                patch = no_index;
            }
        }
    }
    if patch.stdout.is_empty() {
        // 平台空设备不可用时的兜底：把文件内容整体当作新增行，保证 UI 能看到内容。
        patch.stdout = synthesized_patch(root, &relative, max_bytes);
    }
    let total = patch.stdout.len();
    let (text, cut) = clip_utf8(&patch.stdout, max_bytes);
    Some(PathDiff {
        text,
        truncated: patch.truncated || cut || total > max_bytes,
        bytes: total as u64,
    })
}

fn synthesized_patch(root: &Path, relative: &Path, max_bytes: usize) -> Vec<u8> {
    let Some(content) = std::fs::read(root.join(relative)).ok() else {
        return Vec::new();
    };
    let (content, _) = clip_utf8(&content, max_bytes);
    let mut patch = format!("--- /dev/null\n+++ b/{}\n", relative.display());
    for line in content.lines() {
        patch.push('+');
        patch.push_str(line);
        patch.push('\n');
    }
    patch.into_bytes()
}

/// 按字节上限截断文本，并退回到最近的换行边界，避免把 UTF-8 字符切成两半。
fn clip_utf8(raw: &[u8], max_bytes: usize) -> (String, bool) {
    if raw.len() <= max_bytes {
        return (String::from_utf8_lossy(raw).into_owned(), false);
    }
    let mut cut = String::from_utf8_lossy(&raw[..max_bytes]).into_owned();
    if let Some(position) = cut.rfind('\n') {
        cut.truncate(position + 1);
    }
    (cut, true)
}

/// 只接受相对仓库根的普通路径分量；绝对路径、`..` 与盘符前缀一律拒绝。
fn relative_path(path: &str) -> Option<PathBuf> {
    if path.is_empty() {
        return None;
    }
    let candidate = Path::new(path);
    if candidate.is_absolute() {
        return None;
    }
    let mut out = PathBuf::new();
    for component in candidate.components() {
        match component {
            Component::Normal(part) => out.push(part),
            Component::CurDir => {}
            _ => return None,
        }
    }
    if out.as_os_str().is_empty() {
        None
    } else {
        Some(out)
    }
}

struct GitOutput {
    stdout: Vec<u8>,
    stderr: String,
    success: bool,
    truncated: bool,
}

/// 跑一次 git 并把 stdout 读进内存；超时、启动失败、读取线程崩溃都返回 `None`。
fn run_git(root: &Path, args: &[&str], timeout: Duration) -> Option<GitOutput> {
    if !root.exists() {
        return None;
    }
    // 整个函数以“尽力而为”为原则：观测失败不应该让 turn 变红。
    let mut child = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| {
            tracing::warn!(
                root = %root.display(),
                args = ?args,
                error = %error,
                "无法启动 git，本次观测跳过"
            )
        })
        .ok()?;
    // 先把两个管道交给独立线程再等退出：git 的输出一旦超过管道缓冲，父进程不读、
    // 子进程不退出，双方会一直等到超时（旧实现的死锁就在这里）。
    let stdout = child.stdout.take()?;
    let stderr = child.stderr.take()?;
    let stdout_reader = std::thread::spawn(move || read_capped(stdout, MAX_OUTPUT_BYTES));
    let stderr_reader = std::thread::spawn(move || read_capped(stderr, MAX_STDERR_BYTES));
    let status = wait_timeout(&mut child, timeout);
    // 超时分支已经 kill + wait，管道随之关闭，读线程一定会结束，join 不会永久阻塞。
    let (stdout, truncated) = stdout_reader.join().unwrap_or_default();
    let (stderr, _) = stderr_reader.join().unwrap_or_default();
    let Some(status) = status else {
        tracing::warn!(
            root = %root.display(),
            args = ?args,
            timeout = ?timeout,
            "git 调用超时，已终止子进程"
        );
        return None;
    };
    Some(GitOutput {
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        success: status.success(),
        truncated,
    })
}

/// 读满 `cap` 字节后继续把管道读空但丢弃，避免子进程写满管道阻塞。
fn read_capped(mut reader: impl Read, cap: usize) -> (Vec<u8>, bool) {
    let mut out = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut truncated = false;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                if out.len() < cap {
                    let take = (cap - out.len()).min(read);
                    out.extend_from_slice(&buffer[..take]);
                    if take < read {
                        truncated = true;
                    }
                } else {
                    truncated = true;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    (out, truncated)
}

/// 带超时等待退出；超时就 kill 并回收，避免留下僵尸进程。
fn wait_timeout(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(POLL_INTERVAL);
            }
            Err(error) => {
                tracing::warn!(error = %error, "等待 git 子进程失败，本次观测跳过");
                return None;
            }
        }
    }
}

/// 输出被上限截断时，最后一个 NUL 帧可能是半条记录，解析前先丢掉它。
fn complete_frames(output: GitOutput) -> Vec<u8> {
    let mut stdout = output.stdout;
    if output.truncated {
        match stdout.iter().rposition(|byte| *byte == 0) {
            Some(position) => stdout.truncate(position + 1),
            None => stdout.clear(),
        }
    }
    stdout
}

fn tail(stderr: &str) -> String {
    let trimmed = stderr.trim();
    let limit = MAX_STDERR_BYTES;
    if trimmed.len() <= limit {
        return trimmed.to_string();
    }
    // 只保留尾部，前面的上下文对定位失败没有帮助。
    match trimmed
        .char_indices()
        .nth(trimmed.chars().count().saturating_sub(limit))
    {
        Some((position, _)) => trimmed[position..].to_string(),
        None => trimmed.to_string(),
    }
}

fn parse_status(raw: &[u8]) -> BTreeMap<String, Entry> {
    // porcelain=v2 的 -z 输出以 NUL 分帧：`1 <xy> ...` 是普通条目，
    // `2 ...` 是重命名条目且旧路径单独占下一帧，`? ` 是未跟踪，`! ` 是忽略。
    // 字段一律按位置切分，因为路径在末尾且已被 NUL 保证原样。
    let mut out = BTreeMap::new();
    let mut records = raw.split(|byte| *byte == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = String::from_utf8_lossy(record);
        let text = text.trim_end_matches('\n');
        if let Some(path) = text.strip_prefix("? ") {
            insert(&mut out, path, ChangeStatus::Untracked);
            continue;
        }
        if text.starts_with("! ") {
            continue;
        }
        let head = text.split(' ').next().unwrap_or_default();
        if head == "1" {
            let mut parts = text.splitn(9, ' ');
            let _kind = parts.next();
            let xy = parts.next().unwrap_or_default();
            if let Some(path) = parts.nth(6) {
                insert(&mut out, path, status_from_xy(xy));
            }
        } else if head == "2" {
            let mut parts = text.splitn(10, ' ');
            let _kind = parts.next();
            let _xy = parts.next();
            if let Some(path) = parts.nth(7) {
                insert(&mut out, path, ChangeStatus::Renamed);
                // 旧路径是单独的一帧，必须消费掉，否则会被当成下一条记录解析。
                let _ = records.next();
            }
        }
    }
    out
}

fn insert(out: &mut BTreeMap<String, Entry>, path: &str, status: ChangeStatus) {
    if path.is_empty() {
        return;
    }
    out.insert(
        path.to_string(),
        Entry {
            status,
            additions: 0,
            deletions: 0,
            fingerprint: 0,
        },
    );
}

fn status_from_xy(xy: &str) -> ChangeStatus {
    // XY 两位分别表示暂存区与工作区状态，同一路径可能同时命中多个字母；
    // 按“重命名/复制 > 删除 > 新增 > 修改”的优先级取最能描述结果的那个。
    if xy.contains('R') || xy.contains('C') {
        return ChangeStatus::Renamed;
    }
    if xy.contains('D') {
        return ChangeStatus::Deleted;
    }
    if xy.contains('A') {
        return ChangeStatus::Added;
    }
    ChangeStatus::Modified
}

/// 脏路径的内容指纹：小文件按内容做 FNV-1a，超限时退化成「长度 + 修改时间」。
///
/// 只读元数据或至多 [`FINGERPRINT_MAX_BYTES`] 字节，避免一个几 GB 的构建产物把每轮
/// 快照拖慢；读取失败（例如文件刚被删）时返回 0，调用方仍能靠状态变化发现它。
fn path_fingerprint(root: &Path, path: &str) -> u64 {
    let full = root.join(path);
    let Ok(meta) = std::fs::metadata(&full) else {
        return 0;
    };
    if !meta.is_file() {
        return 0;
    }
    if meta.len() <= FINGERPRINT_MAX_BYTES {
        if let Ok(bytes) = std::fs::read(&full) {
            return fnv1a(&bytes) ^ meta.len();
        }
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    meta.len().wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ mtime
}

/// 64 位 FNV-1a：不需要密码学强度，只要同样内容得同样结果。
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

fn apply_numstat(entries: &mut BTreeMap<String, Entry>, raw: &[u8]) {
    // numstat 每帧是 `<add>\t<del>\t<path>`；二进制文件用 `-` 表示计数不可用。
    // 重命名时 path 为空，旧/新路径各占后续一帧。
    let mut records = raw.split(|byte| *byte == 0).filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
        let text = String::from_utf8_lossy(record);
        let mut parts = text.splitn(3, '\t');
        let additions = parse_count(parts.next());
        let deletions = parse_count(parts.next());
        let path = parts.next().unwrap_or_default().trim_end_matches('\n');
        let (additions, deletions) = match (additions, deletions) {
            (Some(add), Some(del)) => (add, del),
            _ => continue,
        };
        if path.is_empty() {
            // 重命名：接下来两帧依次是旧路径与新路径，取新路径作为目标。
            let _old = records.next();
            let new = records
                .next()
                .map(|r| String::from_utf8_lossy(r).to_string());
            if let Some(new) = new {
                apply_one(entries, new.trim_end_matches('\n'), additions, deletions);
            }
            continue;
        }
        apply_one(entries, path, additions, deletions);
    }
}

fn apply_one(entries: &mut BTreeMap<String, Entry>, path: &str, additions: u64, deletions: u64) {
    if path.is_empty() {
        return;
    }
    entries
        .entry(path.to_string())
        .and_modify(|entry| {
            // 状态以 status 的输出为准，numstat 只补行数：同一路径在两个命令里
            // 的呈现必须合并，不能因为 numstat 覆盖而丢掉 Renamed/Untracked。
            entry.additions = additions;
            entry.deletions = deletions;
        })
        .or_insert(Entry {
            status: ChangeStatus::Modified,
            additions,
            deletions,
            fingerprint: 0,
        });
}

fn parse_count(raw: Option<&str>) -> Option<u64> {
    // `-` 表示二进制文件或计数不可用；解析失败同样按“无计数”处理。
    match raw? {
        "-" => None,
        value => value.parse().ok(),
    }
}
