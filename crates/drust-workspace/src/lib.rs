//! A thin, git-backed view of what a turn changed in the working tree.
//!
//! The tracker shells out to `git` (never to a git library): `status
//! --porcelain=v2 -z` gives the paths and their status, `diff --numstat -z HEAD`
//! gives the line counts. Both are cheap enough to run around every turn, and a
//! missing `git`, a non-repository root, or a command that takes longer than the
//! timeout all degrade to `None` instead of failing the turn.

mod tracker;

pub use tracker::{ChangeStatus, FileChange, Snapshot, WorkspaceTracker, DEFAULT_TIMEOUT};
