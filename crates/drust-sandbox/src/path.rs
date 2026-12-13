//! 唯一的路径策略实现：[`check_path`]。
//!
//! 先 canonicalise 再判断：无法 canonicalise 的路径对所有访问一律拒绝，这正是
//! “写一个不存在的路径”fail-closed 的来源。两个沙箱实现都委托到这里，不要复制这份
//! 规则——第二份副本就是第二个出错的地方。

use std::path::Path;

use std::result::Result;

use crate::{PathAccess, SandboxError, SandboxMode};

/// 判断在 `mode` 下 `path` 是否可用 `access` 访问。
///
/// 策略：
///
/// * 先规范化路径；无法规范化的路径对所有访问都拒绝（这使“写一个不存在的路径”
///   fail-closed）；
/// * [`SandboxMode::ReadOnly`] 只允许 `Read` 与 `Execute`；
///   [`SandboxMode::WorkspaceWrite`] 额外允许规范化工作区根之下的 `Write`；
///   [`SandboxMode::DangerFullAccess`] 允许一切。
///
/// # Errors
///
/// 策略不允许访问时返回 [`SandboxError::Denied`]。
///
/// 实现都应当委托到这里，而不是复制规则；第二份策略就是第二个出错的地方。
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

    // ReadOnly 只放行读与执行，写被拒。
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

    // 不存在的路径无法 canonicalise，三种访问都拒绝。
    #[test]
    fn read_only_denies_missing_paths() {
        let dir = TestDir::new("ro-missing");
        let missing = dir.path().join("nope.txt");
        for access in [PathAccess::Read, PathAccess::Execute, PathAccess::Write] {
            assert!(check_path(&SandboxMode::ReadOnly, &missing, access).is_err());
        }
    }

    // 写被限制在根内；读与执行不查根，因此根外也放行。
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
        // 读与执行不受工作区根限制。
        assert!(check_path(&mode, &outside_file, PathAccess::Read).is_ok());
        assert!(check_path(&mode, &outside_file, PathAccess::Execute).is_ok());
        // 根目录本身可写。
        assert!(check_path(&mode, root.path(), PathAccess::Write).is_ok());
    }

    // 根内不存在的目标同样拒绝——路径必须先存在才能 canonicalise。
    #[test]
    fn workspace_write_denies_missing_destination() {
        let root = TestDir::new("ww-missing");
        let missing = root.path().join("new-file.txt");
        assert!(check_path(&workspace_mode(root.path()), &missing, PathAccess::Write).is_err());
    }

    // 前缀相同的兄弟目录不算根内（按路径分量比较）。
    #[test]
    fn workspace_write_does_not_treat_sibling_prefix_as_inside() {
        let root = TestDir::new("prefix-root");
        let sibling = TestDir::new("prefix-root-sibling");
        let file = sibling.path().join("file.txt");
        fs::write(&file, "x").expect("write");
        assert!(check_path(&workspace_mode(root.path()), &file, PathAccess::Write).is_err());
    }

    // 根不存在时写 fail-closed；读不查根，仍然放行。
    #[test]
    fn workspace_write_with_missing_root_denies_writes() {
        let root = TestDir::new("ww-missing-root");
        let other = TestDir::new("ww-missing-root-file");
        let root_path = root.path().join("does-not-exist");
        let file = other.file("file.txt", "x");
        assert!(check_path(&workspace_mode(&root_path), &file, PathAccess::Write).is_err());
        // ……而读不查根，所以仍然放行。
        assert!(check_path(&workspace_mode(&root_path), &file, PathAccess::Read).is_ok());
    }

    // danger 模式对三种访问都放行。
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
