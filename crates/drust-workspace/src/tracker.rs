//! Running git and turning its output into changes.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long a single `git` call may take before the tracker gives up.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_millis(1_000);

/// What happened to one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeStatus {
    /// The path exists now and did not before.
    Added,
    /// The path existed and its content changed.
    Modified,
    /// The path existed and is gone now.
    Deleted,
    /// The path moved; `path` is the destination.
    Renamed,
    /// The path is not tracked by git.
    Untracked,
}

impl ChangeStatus {
    /// Stable name used in events and UI.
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

/// One changed file, with line counts when git can supply them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    /// Path relative to the repository root.
    pub path: String,
    /// What happened to it.
    pub status: ChangeStatus,
    /// Lines added, when git reports a number.
    pub additions: u64,
    /// Lines removed, when git reports a number.
    pub deletions: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    status: ChangeStatus,
    additions: u64,
    deletions: u64,
}

/// A point-in-time view of the dirty paths, keyed by path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    entries: BTreeMap<String, Entry>,
}

impl Snapshot {
    /// Files whose status or line counts differ from `before`.
    ///
    /// `self` is the later snapshot. An empty result means the turn changed
    /// nothing as far as git can tell.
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

    /// Whether the tree had no dirty paths at all.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Reads the working tree rooted at `root`.
#[derive(Debug, Clone)]
pub struct WorkspaceTracker {
    root: PathBuf,
    timeout: Duration,
}

impl WorkspaceTracker {
    /// Track the work tree at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// Override the per-command timeout.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// The tracked root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// `Some(snapshot)` when the root is a git work tree, `None` otherwise,
    /// which is how every caller learns to skip the workspace event.
    pub fn snapshot(&self) -> Option<Snapshot> {
        let status = self.git(&["status", "--porcelain=v2", "-z"])?;
        let mut entries = parse_status(&status);
        if let Some(numstat) = self.git(&["diff", "--numstat", "-z", "HEAD"]) {
            apply_numstat(&mut entries, &numstat);
        }
        Some(Snapshot { entries })
    }

    fn git(&self, args: &[&str]) -> Option<Vec<u8>> {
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
        let head = text.splitn(2, ' ').next().unwrap_or_default();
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
                // The original path is its own NUL-terminated record.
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
            // Renames put the old and new path in the next two records.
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
    match raw? {
        "-" => None,
        value => value.parse().ok(),
    }
}
