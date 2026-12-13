//! Portable fallback sandbox: the path policy applies, process spawning does not.
//!
//! [`PathGuardSandbox`] is the backend for platforms that have no real sandbox:
//! reads are always allowed (as in the Windows backend), writes are confined to
//! the workspace root, and [`Sandbox::run`] always fails. A path-level check
//! cannot confine a child process, so refusing to spawn is the honest answer;
//! faking confinement would be worse than refusing.
//!
//! The write check deliberately does not delegate to [`crate::check_path`]. That
//! function canonicalises the whole path, so it must deny destinations that do
//! not exist yet, while a write to a new file below the root has to be allowed.
//! This module applies the same policy with that one difference: it canonicalises
//! the nearest existing ancestor of the destination and appends the still missing
//! tail lexically.

use std::path::{Component, Path, PathBuf};

use crate::{CommandOutput, CommandSpec, PathAccess, Sandbox, SandboxError, SandboxMode};

/// Why process spawning is refused: the sandbox only constrains paths.
const EXECUTE_REASON: &str = "path-guard cannot confine child processes on this platform; use danger-full-access if you accept that";

/// Why `danger-full-access` cannot be handled by a path guard.
const DANGER_UNSUPPORTED_REASON: &str =
    "path-guard does not apply to danger-full-access; use Unrestricted";

/// Sandbox that enforces [`SandboxMode`]'s path policy and refuses to spawn.
#[derive(Debug, Clone)]
pub struct PathGuardSandbox {
    mode: SandboxMode,
}

impl PathGuardSandbox {
    /// Create a sandbox for `mode`.
    ///
    /// [`SandboxMode::ReadOnly`] and [`SandboxMode::WorkspaceWrite`] are
    /// accepted as given. The workspace root is canonicalised on every write
    /// check rather than here, so a root that does not exist (yet) makes writes
    /// fail closed instead of making construction fail.
    pub fn new(mode: SandboxMode) -> Result<Self, SandboxError> {
        match mode {
            SandboxMode::DangerFullAccess => Err(SandboxError::Unsupported(
                DANGER_UNSUPPORTED_REASON.to_owned(),
            )),
            accepted => Ok(Self { mode: accepted }),
        }
    }
}

/// Confine one write to `root`.
fn check_workspace_write(root: &Path, path: &Path, access: PathAccess) -> Result<(), SandboxError> {
    if !path.is_absolute() {
        return Err(SandboxError::denied(
            path,
            access,
            "path-guard needs an absolute path to confine a write; the caller's working directory is unknown",
        ));
    }
    let Some(target) = lexical_normalize(path) else {
        return Err(SandboxError::denied(
            path,
            access,
            "path traverses above the filesystem root",
        ));
    };
    let canonical_root = std::fs::canonicalize(root).map_err(|error| {
        SandboxError::denied(
            path,
            access,
            format!(
                "workspace root {} cannot be canonicalised: {error}",
                root.display()
            ),
        )
    })?;
    let ancestor = nearest_existing_ancestor(&target).ok_or_else(|| {
        SandboxError::denied(
            path,
            access,
            format!(
                "path has no existing ancestor to compare against workspace root {}",
                canonical_root.display()
            ),
        )
    })?;
    let canonical_ancestor = std::fs::canonicalize(ancestor).map_err(|error| {
        SandboxError::denied(
            path,
            access,
            format!(
                "nearest existing ancestor {} cannot be canonicalised: {error}",
                ancestor.display()
            ),
        )
    })?;
    let tail = target.strip_prefix(ancestor).map_err(|error| {
        SandboxError::denied(
            path,
            access,
            format!("path normalisation mismatch: {error}"),
        )
    })?;
    let canonical_target = canonical_ancestor.join(tail);
    if path_is_within(&canonical_root, &canonical_target) {
        Ok(())
    } else {
        Err(SandboxError::denied(
            path,
            access,
            format!(
                "path resolves outside workspace root {}",
                canonical_root.display()
            ),
        ))
    }
}

impl Sandbox for PathGuardSandbox {
    fn name(&self) -> &'static str {
        "path-guard"
    }

    fn mode(&self) -> SandboxMode {
        self.mode.clone()
    }

    fn check_path(&self, path: &Path, access: PathAccess) -> Result<(), SandboxError> {
        match (&self.mode, access) {
            (SandboxMode::ReadOnly, PathAccess::Read) => Ok(()),
            (SandboxMode::ReadOnly, PathAccess::Write) => Err(SandboxError::denied(
                path,
                access,
                "path-guard is read-only: reads are allowed, writes are not",
            )),
            (SandboxMode::ReadOnly, PathAccess::Execute)
            | (SandboxMode::WorkspaceWrite { .. }, PathAccess::Execute) => {
                Err(SandboxError::denied(path, access, EXECUTE_REASON))
            }
            (SandboxMode::WorkspaceWrite { .. }, PathAccess::Read) => Ok(()),
            (SandboxMode::WorkspaceWrite { root }, PathAccess::Write) => {
                check_workspace_write(root, path, access)
            }
            // Construction rejects this mode; keep the check fail-closed anyway.
            (SandboxMode::DangerFullAccess, _) => Err(SandboxError::Unsupported(
                DANGER_UNSUPPORTED_REASON.to_owned(),
            )),
        }
    }

    fn run(&self, spec: &CommandSpec) -> Result<CommandOutput, SandboxError> {
        Err(SandboxError::denied(
            spec.cwd.clone(),
            PathAccess::Execute,
            EXECUTE_REASON,
        ))
    }
}

/// Normalise an absolute path by segments only, without touching the filesystem.
///
/// `.` components are dropped and `..` pops the previous segment. Returning
/// `None` means the path is not rooted, or `..` tried to climb above the
/// filesystem root; both are denied by the caller.
fn lexical_normalize(path: &Path) -> Option<PathBuf> {
    let mut prefix: Option<std::ffi::OsString> = None;
    let mut rooted = false;
    let mut parts: Vec<std::ffi::OsString> = Vec::new();
    for component in path.components() {
        match component {
            Component::Prefix(value) => prefix = Some(value.as_os_str().to_os_string()),
            Component::RootDir => rooted = true,
            Component::CurDir => {}
            Component::ParentDir => {
                // Climbing above the root is not a path this guard accepts.
                parts.pop()?;
            }
            Component::Normal(part) => parts.push(part.to_os_string()),
        }
    }
    if !rooted {
        return None;
    }
    let mut normalized = PathBuf::new();
    if let Some(prefix) = prefix {
        normalized.push(prefix);
    }
    normalized.push(std::path::MAIN_SEPARATOR_STR);
    normalized.extend(parts);
    Some(normalized)
}

/// The closest ancestor of `path` that exists, without following a final link.
///
/// `symlink_metadata` is used so a dangling symlink counts as existing: the
/// following `canonicalize` then fails and the write fails closed, instead of
/// silently appending a tail to the link's parent.
fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    let mut current = path;
    loop {
        if std::fs::symlink_metadata(current).is_ok() {
            return Some(current);
        }
        current = current.parent()?;
    }
}

/// Whether `target` is `root` or below it.
///
/// Both arguments are expected to be canonicalised paths; on Windows the
/// comparison folds ASCII case because Windows paths are case-insensitive.
#[cfg(not(windows))]
fn path_is_within(root: &Path, target: &Path) -> bool {
    target.starts_with(root)
}

#[cfg(windows)]
fn path_is_within(root: &Path, target: &Path) -> bool {
    let mut root_components = root.components();
    for target_component in target.components() {
        let Some(root_component) = root_components.next() else {
            return true;
        };
        if !os_str_eq_ignore_ascii_case(root_component.as_os_str(), target_component.as_os_str()) {
            return false;
        }
    }
    root_components.next().is_none()
}

#[cfg(windows)]
fn os_str_eq_ignore_ascii_case(left: &std::ffi::OsStr, right: &std::ffi::OsStr) -> bool {
    use std::os::windows::ffi::OsStrExt;

    let mut left = left.encode_wide();
    let mut right = right.encode_wide();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(left), Some(right)) => {
                if fold_ascii(left) != fold_ascii(right) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

#[cfg(windows)]
fn fold_ascii(unit: u16) -> u16 {
    if (0x41..=0x5A).contains(&unit) {
        unit + 0x20
    } else {
        unit
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use super::*;
    use crate::test_support::TestDir;

    fn read_only() -> PathGuardSandbox {
        PathGuardSandbox::new(SandboxMode::ReadOnly).expect("read-only sandbox")
    }

    fn workspace(root: &Path) -> PathGuardSandbox {
        PathGuardSandbox::new(SandboxMode::WorkspaceWrite {
            root: root.to_path_buf(),
        })
        .expect("workspace sandbox")
    }

    fn expect_denied_write(error: SandboxError) -> (PathBuf, String) {
        match error {
            SandboxError::Denied {
                path,
                access,
                reason,
            } => {
                assert_eq!(access, PathAccess::Write);
                (path, reason)
            }
            other => panic!("expected a write deny, got {other:?}"),
        }
    }

    #[test]
    fn name_and_mode_describe_the_sandbox() {
        let read_only = read_only();
        assert_eq!(read_only.name(), "path-guard");
        assert_eq!(read_only.mode(), SandboxMode::ReadOnly);

        let root = TestDir::new("pg-mode");
        let sandbox = workspace(root.path());
        assert_eq!(sandbox.name(), "path-guard");
        assert_eq!(
            sandbox.mode(),
            SandboxMode::WorkspaceWrite {
                root: root.path().to_path_buf()
            }
        );
    }

    #[test]
    fn danger_full_access_is_unsupported() {
        let error = PathGuardSandbox::new(SandboxMode::DangerFullAccess)
            .expect_err("danger-full-access must not construct a path guard");
        assert_eq!(
            error,
            SandboxError::Unsupported(DANGER_UNSUPPORTED_REASON.to_owned())
        );
    }

    #[test]
    fn workspace_write_allows_writes_inside() {
        let dir = TestDir::new("pg-inside");
        let file = dir.file("file.txt", "x");
        let nested = dir.path().join("nested").join("file.txt");
        fs::create_dir_all(nested.parent().expect("nested parent")).expect("create nested");
        let sandbox = workspace(dir.path());

        assert!(sandbox.check_path(&file, PathAccess::Write).is_ok());
        assert!(sandbox.check_path(&nested, PathAccess::Write).is_ok());
        assert!(sandbox.check_path(dir.path(), PathAccess::Write).is_ok());
    }

    #[test]
    fn workspace_write_denies_writes_outside() {
        let root = TestDir::new("pg-outside-root");
        let outside = TestDir::new("pg-outside-file");
        let file = outside.file("file.txt", "x");
        let sandbox = workspace(root.path());

        let error = sandbox
            .check_path(&file, PathAccess::Write)
            .expect_err("write outside the root must be denied");
        let (denied_path, reason) = expect_denied_write(error);
        assert_eq!(denied_path, file);
        assert!(reason.contains("outside"), "reason: {reason}");
    }

    #[test]
    fn workspace_write_denies_parent_traversal() {
        let root = TestDir::new("pg-traverse-root");
        let outside = TestDir::new("pg-traverse-outside");
        fs::create_dir_all(root.path().join("nested")).expect("create nested");
        let outside_name = outside.path().file_name().expect("outside name");
        let direct = root.path().join("..").join(outside_name);
        let nested = root
            .path()
            .join("nested")
            .join("..")
            .join("..")
            .join(outside_name);
        let sandbox = workspace(root.path());

        for target in [direct, nested] {
            let error = sandbox
                .check_path(&target, PathAccess::Write)
                .expect_err("`..` traversal above the root must be denied");
            let (_, reason) = expect_denied_write(error);
            assert!(reason.contains("outside"), "reason: {reason}");
        }
    }

    #[test]
    fn workspace_write_allows_missing_files_below_root() {
        let root = TestDir::new("pg-missing-inside");
        fs::create_dir_all(root.path().join("nested")).expect("create nested");
        let missing = root.path().join("nested").join("new.txt");
        assert!(!missing.exists());
        assert!(workspace(root.path())
            .check_path(&missing, PathAccess::Write)
            .is_ok());
    }

    #[test]
    fn workspace_write_denies_missing_files_whose_parent_is_outside() {
        let root = TestDir::new("pg-missing-root");
        let outside = TestDir::new("pg-missing-outside");
        let missing = outside.path().join("nested").join("new.txt");
        let sandbox = workspace(root.path());

        let error = sandbox
            .check_path(&missing, PathAccess::Write)
            .expect_err("a missing file outside the root must be denied");
        let (denied_path, reason) = expect_denied_write(error);
        assert_eq!(denied_path, missing);
        assert!(reason.contains("outside"), "reason: {reason}");
    }

    #[test]
    fn workspace_write_denies_relative_paths() {
        let root = TestDir::new("pg-relative");
        let sandbox = workspace(root.path());
        let error = sandbox
            .check_path(Path::new("relative.txt"), PathAccess::Write)
            .expect_err("relative paths cannot be confined");
        let (_, reason) = expect_denied_write(error);
        assert!(reason.contains("absolute"), "reason: {reason}");
    }

    #[test]
    fn workspace_write_denies_writes_when_root_is_missing() {
        let dir = TestDir::new("pg-missing-root-dir");
        let root = dir.path().join("absent");
        let file = dir.file("file.txt", "x");
        let sandbox = workspace(&root);
        let error = sandbox
            .check_path(&file, PathAccess::Write)
            .expect_err("a missing workspace root must fail closed");
        let (_, reason) = expect_denied_write(error);
        assert!(reason.contains("canonicalised"), "reason: {reason}");
    }

    #[test]
    fn workspace_write_allows_reads_everywhere() {
        let root = TestDir::new("pg-read-root");
        let outside = TestDir::new("pg-read-outside");
        let file = outside.file("file.txt", "x");
        let missing = outside.path().join("missing.txt");
        let sandbox = workspace(root.path());

        assert!(sandbox.check_path(&file, PathAccess::Read).is_ok());
        assert!(sandbox.check_path(&missing, PathAccess::Read).is_ok());
        assert!(sandbox
            .check_path(Path::new("relative.txt"), PathAccess::Read)
            .is_ok());
    }

    #[test]
    fn workspace_write_denies_execute() {
        let root = TestDir::new("pg-execute");
        let file = root.file("file.txt", "x");
        let error = workspace(root.path())
            .check_path(&file, PathAccess::Execute)
            .expect_err("a path-level sandbox cannot confine execution");
        match error {
            SandboxError::Denied { access, reason, .. } => {
                assert_eq!(access, PathAccess::Execute);
                assert!(reason.contains("path-guard"), "reason: {reason}");
                assert!(reason.contains("danger-full-access"), "reason: {reason}");
            }
            other => panic!("expected a deny, got {other:?}"),
        }
    }

    #[test]
    fn workspace_write_does_not_treat_sibling_prefix_as_inside() {
        let root = TestDir::new("pg-prefix");
        let sibling_name = format!(
            "{}-sibling",
            root.path()
                .file_name()
                .expect("root name")
                .to_string_lossy()
        );
        let sibling = root.path().parent().expect("temp dir").join(sibling_name);
        fs::create_dir_all(&sibling).expect("create sibling");
        let file = sibling.join("file.txt");
        fs::write(&file, "x").expect("write sibling file");

        let result = workspace(root.path()).check_path(&file, PathAccess::Write);
        let _ = fs::remove_dir_all(&sibling);
        assert!(result.is_err(), "sibling prefix must not count as inside");
    }

    #[test]
    fn read_only_allows_reads_and_denies_writes() {
        let dir = TestDir::new("pg-readonly");
        let file = dir.file("file.txt", "x");
        let missing = dir.path().join("missing.txt");
        let sandbox = read_only();

        assert!(sandbox.check_path(&file, PathAccess::Read).is_ok());
        assert!(sandbox.check_path(&missing, PathAccess::Read).is_ok());
        assert!(sandbox
            .check_path(Path::new("relative.txt"), PathAccess::Read)
            .is_ok());
        let error = sandbox
            .check_path(&file, PathAccess::Write)
            .expect_err("read-only must deny writes");
        let (denied_path, reason) = expect_denied_write(error);
        assert_eq!(denied_path, file);
        assert!(reason.contains("read-only"), "reason: {reason}");
    }

    #[test]
    fn read_only_denies_execute() {
        let dir = TestDir::new("pg-readonly-exec");
        let file = dir.file("file.txt", "x");
        let error = read_only()
            .check_path(&file, PathAccess::Execute)
            .expect_err("read-only path guard cannot confine execution");
        match error {
            SandboxError::Denied { access, reason, .. } => {
                assert_eq!(access, PathAccess::Execute);
                assert!(reason.contains("path-guard"), "reason: {reason}");
            }
            other => panic!("expected a deny, got {other:?}"),
        }
    }

    #[test]
    fn run_is_denied_and_names_the_path_guard() {
        let dir = TestDir::new("pg-run");
        let spec = CommandSpec::new("drust-path-guard-never-runs", dir.path()).arg("--version");
        let error = workspace(dir.path())
            .run(&spec)
            .expect_err("a path guard must refuse to spawn");
        match error {
            SandboxError::Denied {
                path,
                access,
                reason,
            } => {
                assert_eq!(path, dir.path().to_path_buf());
                assert_eq!(access, PathAccess::Execute);
                assert!(reason.contains("path-guard"), "reason: {reason}");
                assert!(reason.contains("danger-full-access"), "reason: {reason}");
            }
            other => panic!("expected a deny, got {other:?}"),
        }
    }

    #[cfg(windows)]
    #[test]
    fn containment_is_case_insensitive_on_windows() {
        let root = Path::new(r"\\?\C:\Users\Example\Work");
        assert!(path_is_within(
            root,
            Path::new(r"\\?\c:\users\example\work\src\main.rs")
        ));
        assert!(!path_is_within(
            root,
            Path::new(r"\\?\C:\Users\Example\Workshop\main.rs")
        ));
        assert!(!path_is_within(root, Path::new(r"\\?\C:\Users\Example")));
    }

    #[cfg(not(windows))]
    #[test]
    fn containment_is_component_based_on_unix() {
        assert!(path_is_within(
            Path::new("/work"),
            Path::new("/work/src/main.rs")
        ));
        assert!(!path_is_within(
            Path::new("/work"),
            Path::new("/workshop/main.rs")
        ));
    }
}
