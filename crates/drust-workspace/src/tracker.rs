//! 调用 git，并把它的输出解析成变更列表。
//!
//! 只跑两条固定命令（porcelain=v2 status 与 numstat diff），输出用 NUL 分帧，
//! 因此路径里出现空格、引号或换行也不会错位。解析失败或 git 不可用时返回空，
//! 而不是返回错误。

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// 单次 `git` 调用的超时上限，超过就放弃快照。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1_000);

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
}

/// 某一时刻脏路径的视图，按路径索引。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: BTreeMap<String, Entry>,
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
        if let Some(numstat) = self.git(&["diff", "--numstat", "-z", "HEAD"]) {
            apply_numstat(&mut entries, &numstat);
        }
        Some(Snapshot { entries })
    }

    fn git(&self, args: &[&str]) -> Option<Vec<u8>> {
        // 整个函数以“尽力而为”为原则：git 缺失、目录不存在、超时、退出码
        // 非零都统一返回 None，调用方据此跳过，而不是让观测影响 turn 结果。
        if !self.root.exists() {
            return None;
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        if !wait_with_limit(&mut child, self.timeout) {
            return None;
        }
        let mut out = Vec::new();
        child.stdout.take()?.read_to_end(&mut out).ok()?;
        let ok = child.wait().ok()?.success();
        ok.then_some(out)
    }
}

fn wait_with_limit(child: &mut Child, timeout: Duration) -> bool {
    // std 的 Child 没有带超时的 wait，这里用 try_wait 轮询；超时就 kill 并
    // wait 回收，避免留下僵尸进程。5ms 的间隔对每轮一两次调用足够。
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => return false,
        }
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
        });
}

fn parse_count(raw: Option<&str>) -> Option<u64> {
    // `-` 表示二进制文件或计数不可用；解析失败同样按“无计数”处理。
    match raw? {
        "-" => None,
        value => value.parse().ok(),
    }
}
