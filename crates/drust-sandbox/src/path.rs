use std::path::Path;

use std::result::Result;

use crate::{PathAccess, SandboxError, SandboxMode};

/// Decide whether `path` may be accessed with `access` under `mode`.
///
/// Policy:
///
/// * the path is canonicalised first; a path that cannot be canonicalised is
///   denied for every access (this is what makes a write to a non-existent path
///   fail closed), and
/// * [`SandboxMode::ReadOnly`] allows `Read` and `Execute` only,
///   [`SandboxMode::WorkspaceWrite`] additionally allows `Write` below the
///   canonical workspace root, and [`SandboxMode::DangerFullAccess`] allows
///   everything.
///
/// Implementations should delegate here instead of duplicating the rules; a
/// second copy of the policy is a second place to get it wrong.
pub fn check_path(mode: &SandboxMode, path: &Path, access: PathAccess) -> Result<(), SandboxError> {
    let canonical = path.canonicalize().map_err(|error| {
        SandboxError::denied(
            path,
            access,
            format!("path cannot be canonicalised: {error}"),
        )
    })?;

    match mode {
        SandboxMode::DangerFullAccess => Ok(()),
        SandboxMode::ReadOnly => match access {
            PathAccess::Read | PathAccess::Execute => Ok(()),
            PathAccess::Write => Err(SandboxError::denied(path, access, "read-only sandbox")),
        },
        SandboxMode::WorkspaceWrite { root } => match access {
            PathAccess::Read | PathAccess::Execute => Ok(()),
            PathAccess::Write => {
                let root = root.canonicalize().map_err(|error| {
                    SandboxError::denied(
                        root,
                        PathAccess::Write,
                        format!("workspace root cannot be canonicalised: {error}"),
                    )
                })?;
                if canonical.starts_with(&root) {
                    Ok(())
                } else {
                    Err(SandboxError::denied(
                        path,
                        access,
                        format!("path is outside workspace root {}", root.display()),
                    ))
                }
            }
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::test_support::TestDir;

    fn workspace_mode(root: &Path) -> SandboxMode {
        SandboxMode::WorkspaceWrite {
            root: root.to_path_buf(),
        }
    }

    #[test]
    fn read_only_allows_read_and_execute_but_not_write() {
        let dir = TestDir::new("ro");
        let file = dir.path().join("file.txt");
        fs::write(&file, "hi").expect("write fixture");
        let path = file.canonicalize().expect("canonicalise fixture");

        assert!(check_path(&SandboxMode::ReadOnly, &path, PathAccess::Read).is_ok());
        assert!(check_path(&SandboxMode::ReadOnly, &path, PathAccess::Execute).is_ok());
        let denied = check_path(&SandboxMode::ReadOnly, &path, PathAccess::Write)
            .expect_err("read-only must deny writes");
        assert_eq!(
            denied,
            SandboxError::denied(&path, PathAccess::Write, "read-only sandbox")
        );
    }

    #[test]
    fn read_only_denies_missing_paths() {
        let dir = TestDir::new("ro-missing");
        let missing = dir.path().join("nope.txt");
        for access in [PathAccess::Read, PathAccess::Execute, PathAccess::Write] {
            assert!(check_path(&SandboxMode::ReadOnly, &missing, access).is_err());
        }
    }

    #[test]
    fn workspace_write_allows_writes_below_root_only() {
        let root = TestDir::new("ww-root");
        let outside = TestDir::new("ww-outside");
        let inside = root.path().join("nested").join("file.txt");
        fs::create_dir_all(inside.parent().expect("parent")).expect("mkdir");
        fs::write(&inside, "in").expect("write inside");
        let outside_file = outside.path().join("file.txt");
        fs::write(&outside_file, "out").expect("write outside");

        let mode = workspace_mode(root.path());
        assert!(check_path(&mode, &inside, PathAccess::Write).is_ok());
        assert!(check_path(&mode, &inside, PathAccess::Read).is_ok());
        assert!(check_path(&mode, &outside_file, PathAccess::Write).is_err());
        // Reads and executes are not confined by the workspace root.
        assert!(check_path(&mode, &outside_file, PathAccess::Read).is_ok());
        assert!(check_path(&mode, &outside_file, PathAccess::Execute).is_ok());
        // The root itself is writable.
        assert!(check_path(&mode, root.path(), PathAccess::Write).is_ok());
    }

    #[test]
    fn workspace_write_denies_missing_destination() {
        let root = TestDir::new("ww-missing");
        let missing = root.path().join("new-file.txt");
        assert!(check_path(&workspace_mode(root.path()), &missing, PathAccess::Write).is_err());
    }

    #[test]
    fn workspace_write_does_not_treat_sibling_prefix_as_inside() {
        let root = TestDir::new("prefix-root");
        let sibling = TestDir::new("prefix-root-sibling");
        let file = sibling.path().join("file.txt");
        fs::write(&file, "x").expect("write");
        assert!(check_path(&workspace_mode(root.path()), &file, PathAccess::Write).is_err());
    }

    #[test]
    fn workspace_write_with_missing_root_denies_writes() {
        let root = TestDir::new("ww-missing-root");
        let other = TestDir::new("ww-missing-root-file");
        let root_path = root.path().join("does-not-exist");
        let file = other.file("file.txt", "x");
        assert!(check_path(&workspace_mode(&root_path), &file, PathAccess::Write).is_err());
        // ...while reads stay unconfined, because they never consult the root.
        assert!(check_path(&workspace_mode(&root_path), &file, PathAccess::Read).is_ok());
    }

    #[test]
    fn danger_full_access_allows_everything() {
        let dir = TestDir::new("danger");
        let file = dir.path().join("file.txt");
        fs::write(&file, "hi").expect("write fixture");
        for access in [PathAccess::Read, PathAccess::Write, PathAccess::Execute] {
            assert!(check_path(&SandboxMode::DangerFullAccess, &file, access).is_ok());
        }
    }
}
