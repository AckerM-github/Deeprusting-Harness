//! Turn-scoped workspace snapshots (B9).
//!
//! The watcher takes a `git status` / `git diff` snapshot before a turn and
//! again after it; only paths whose status or line counts changed become one
//! `workspace.changed` event. A root that is not a git work tree (or a machine
//! without git) degrades to no events at all, never to a failed turn.

use std::path::PathBuf;

use drust_session::{
    EventIds, EventKind, SessionError, SessionWriter, WorkspaceChangedData, WorkspaceFileData,
};
use drust_workspace::{Snapshot, WorkspaceTracker};

/// Records what the next turn changes in the working tree.
pub struct WorkspaceWatch {
    tracker: WorkspaceTracker,
    before: Option<Snapshot>,
}

impl WorkspaceWatch {
    /// Start watching `root`; the first snapshot is taken eagerly.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let tracker = WorkspaceTracker::new(root);
        let before = tracker.snapshot();
        Self { tracker, before }
    }

    /// A watcher that never records anything, for callers that disabled it.
    pub fn disabled() -> Self {
        Self {
            tracker: WorkspaceTracker::new(PathBuf::from(".")),
            before: None,
        }
    }

    /// Whether the root is a git work tree, i.e. whether recording can do anything.
    pub fn is_enabled(&self) -> bool {
        self.before.is_some()
    }

    /// Append one `workspace.changed` event when the tree moved since the last call.
    ///
    /// Returns how many files changed. The snapshot is always advanced, so a turn
    /// that changed nothing leaves no event and the next turn compares against the
    /// tree as it is now.
    pub fn record(&mut self, writer: &mut SessionWriter) -> Result<usize, SessionError> {
        let Some(now) = self.tracker.snapshot() else {
            return Ok(0);
        };
        let Some(before) = self.before.as_ref() else {
            self.before = Some(now);
            return Ok(0);
        };
        let changes = now.changed_since(before);
        self.before = Some(now);
        if changes.is_empty() {
            return Ok(0);
        }
        let files = changes
            .into_iter()
            .map(|change| WorkspaceFileData {
                path: change.path,
                status: change.status.as_str().to_string(),
                additions: change.additions,
                deletions: change.deletions,
            })
            .collect::<Vec<_>>();
        let count = files.len();
        writer.append(
            EventIds::default(),
            EventKind::WorkspaceChanged(WorkspaceChangedData { files }),
        )?;
        Ok(count)
    }
}
