//! 可移植兜底沙箱：只执行路径策略，绝不启动进程。
//!
//! [`PathGuardSandbox`] 面向没有真实沙箱的平台：读永远放行（与 Windows 实现一致），写限制在
//! 工作区根内，[`Sandbox::run`] 永远失败；路径级检查无法约束子进程，拒绝启动才是诚实的答案。
//! 写检查刻意不复用 [`crate::check_path`]：后者规范化整个路径，必须拒绝尚不存在的目标，
//! 而“在根下新建文件”必须允许——本模块改用最近的存在祖先做规范化，再按字面拼回缺失尾部。

use std::path::{Component, Path, PathBuf};

use crate::{CommandOutput, CommandSpec, PathAccess, Sandbox, SandboxError, SandboxMode};

/// 拒绝启动进程的原因：本沙箱只能约束路径。
const EXECUTE_REASON: &str = "path-guard cannot confine child processes on this platform; use danger-full-access if you accept that";

/// `danger-full-access` 为什么不能交给 path-guard。
const DANGER_UNSUPPORTED_REASON: &str =
    "path-guard does not apply to danger-full-access; use Unrestricted";

/// 执行 [`SandboxMode`] 路径策略、但拒绝启动进程的沙箱。
#[derive(Debug, Clone)]
pub struct PathGuardSandbox {
    mode: SandboxMode,
}

impl PathGuardSandbox {
    /// 为 `mode` 创建沙箱。
    ///
    /// # Errors
    ///
    /// [`SandboxMode::ReadOnly`] 与 [`SandboxMode::WorkspaceWrite`] 按传入值接受；
    /// `danger-full-access` 返回 [`SandboxError::Unsupported`]。工作区根在每次写检查时
    /// 才规范化（而非此处），因此根暂时不存在会让写 fail-closed，而不是让构造失败。
    pub fn new(mode: SandboxMode) -> Result<Self, SandboxError> {
        match mode {
            SandboxMode::DangerFullAccess => Err(SandboxError::Unsupported(
                DANGER_UNSUPPORTED_REASON.to_owned(),
            )),
            accepted => Ok(Self { mode: accepted }),
        }
    }
}

/// 把一次写约束在 `root` 内。
///
/// 不能直接规范化目标（它可能尚不存在，例如新建文件）：先字面规范化路径，再找到最近的
/// 存在祖先做真实路径规范化，最后把缺失的尾部拼回去，用得到的结果判断是否仍在根内。
fn check_workspace_write(root: &Path, path: &Path, access: PathAccess) -> Result<(), SandboxError> {
    // 相对路径没有可比较的根，直接拒绝。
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
            // 构造已拒绝该模式；这里仍保持 fail-closed 作为兜底。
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

/// 只按路径分量规范化绝对路径，不碰文件系统。
///
/// 丢弃 `.` 分量，`..` 弹掉上一段。返回 `None` 表示路径不是绝对路径，或 `..` 试图
/// 爬过文件系统根；两者都由调用方拒绝。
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
                // 爬过文件系统根之上不是本守卫接受的路径。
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

/// `path` 最近的存在祖先，不跟随最后一段链接。
///
/// 用 `symlink_metadata` 是为了让悬空符号链接也算“存在”：随后的 `canonicalize` 会失败，
/// 写随之 fail-closed，而不是悄悄把尾部拼到链接的父目录上。
fn nearest_existing_ancestor(path: &Path) -> Option<&Path> {
    let mut current = path;
    loop {
        if std::fs::symlink_metadata(current).is_ok() {
            return Some(current);
        }
        current = current.parent()?;
    }
}

/// `target` 是否为 `root` 或其下。
///
/// 两个参数都应是规范化后的路径；Windows 上比较会折叠 ASCII 大小写，因为 Windows
/// 路径不区分大小写。
#[cfg(not(windows))]
fn path_is_within(root: &Path, target: &Path) -> bool {
    target.starts_with(root)
}

#[cfg(windows)]
/// Windows 版：按分量比较并折叠 ASCII 大小写。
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
/// 按 ASCII 大小写不敏感比较两个 Windows 字符串（逐 UTF-16 码元）。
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
/// 只折叠 ASCII 大写字母，与 Windows 的路径大小写规则一致。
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

    // name/mode 如实反映构造时传入的模式。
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

    // path-guard 不处理 danger-full-access，构造必须失败。
    #[test]
    fn danger_full_access_is_unsupported() {
        let error = PathGuardSandbox::new(SandboxMode::DangerFullAccess)
            .expect_err("danger-full-access must not construct a path guard");
        assert_eq!(
            error,
            SandboxError::Unsupported(DANGER_UNSUPPORTED_REASON.to_owned())
        );
    }

    // 根内（含根自身与嵌套新文件）可写。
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

    // 根外写被拒，错误里带上被拒路径与原因。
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

    // `..` 穿越出根必须经字面规范化后拒绝，不能被当成根内。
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

    // 根下尚不存在的文件允许写（这是与 check_path 的关键差异）。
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

    // 父目录在根外时，缺失文件同样拒绝。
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

    // 相对路径无法被约束，拒绝。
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

    // 根不存在时写 fail-closed。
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

    // 读完全不受根约束，也不要求路径存在。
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

    // 路径级沙箱不能约束执行，Execute 一律拒绝。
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

    // 同名前缀的兄弟目录（如 root-sibling）不算根内。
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

    // ReadOnly 允许读（含不存在的路径），拒绝写。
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

    // ReadOnly 同样拒绝执行检查。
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

    // run 永远拒绝，错误应指引用户改用 danger-full-access。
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
    // Windows 路径包含判断折叠 ASCII 大小写。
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
    // Unix 按路径分量比较：`/work` 不含 `/workshop`。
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
