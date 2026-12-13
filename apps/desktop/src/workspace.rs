//! 「工作区改动」在桌面端的读取逻辑：从会话的 cwd 找到 git 仓库，再取单个文件的补丁。
//!
//! 真正的 git 调用、超时与体积上限都在 `drust-workspace`（tracker.rs）里，这里只做三件事：
//! 1. 从会话视图拿 cwd —— 打包后的窗口进程 cwd 是安装目录，与仓库无关，不能拿它当仓库根；
//! 2. 把「没有 git 仓库 / 路径越界 / 没有改动」翻译成前端能展示的中文错误；
//! 3. 整理成前端可直接消费的结构（serde camelCase），与投影里的字段名保持一致。
//!
//! 逻辑拆成纯函数，测试直接用临时仓库跑真 git，不需要启动 Tauri 窗口。

use std::path::Path;

use drust_headless::load_view;
use drust_workspace::{diff_path, find_git_root, MAX_DIFF_BYTES};
use serde::Serialize;

/// 点开一条工作区改动时看到的补丁。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceDiffView {
    /// 仓库根（绝对路径）；前端用它在卡片标题里标出文件属于哪个仓库。
    pub root: String,
    /// 请求的文件路径，保持前端传进来的相对路径形式。
    pub path: String,
    /// unified diff 文本；超过 `MAX_DIFF_BYTES` 时只保留前缀。
    pub diff: String,
    /// diff 是否被字节预算截断（`bytes` 记的仍是截断前的总大小）。
    pub truncated: bool,
    /// diff 的完整字节数。
    pub bytes: u64,
}

/// 按会话 id 读 diff：会话记录里的 cwd 决定仓库根。
///
/// 每个会话可以在不同目录里工作，所以必须用会话日志里的 cwd，
/// 不能用 `std::env::current_dir()`（打包后的窗口里它是安装目录）。
pub fn diff_for_session(
    data_dir: &Path,
    session_id: &str,
    path: &str,
) -> Result<WorkspaceDiffView, String> {
    let view = load_view(data_dir, session_id).map_err(|err| err.to_string())?;
    diff_for_cwd(&view.cwd, path)
}

/// 从会话 cwd 读 diff；单独抽出来，让「cwd 为空」的错误分支不用落会话日志也能测。
pub fn diff_for_cwd(cwd: &str, path: &str) -> Result<WorkspaceDiffView, String> {
    let cwd = cwd.trim();
    if cwd.is_empty() {
        return Err("该会话没有工作目录，无法读取 git diff".to_string());
    }
    diff_view(Path::new(cwd), path)
}

/// 从工作目录向上找仓库根，再取指定文件的 diff。
pub fn diff_view(cwd: &Path, path: &str) -> Result<WorkspaceDiffView, String> {
    let root = find_git_root(cwd)
        .ok_or_else(|| format!("{} 不在 git 仓库里，无法读取改动", cwd.display()))?;
    // diff_path 自己会拒绝绝对路径与 `..`，这里不再重复校验，避免两套规则漂移。
    let patch =
        diff_path(&root, path, MAX_DIFF_BYTES).ok_or_else(|| format!("{path} 没有可展示的改动"))?;
    Ok(WorkspaceDiffView {
        root: root.display().to_string(),
        path: path.to_string(),
        diff: patch.text,
        truncated: patch.truncated,
        bytes: patch.bytes,
    })
}

#[cfg(test)]
mod tests {
    //! 桌面 crate 没有 dev-dependency：测试自己建临时仓库并调用系统 git。
    //! 机器上没有 git 时直接跳过（桌面构建本身不依赖 git）。
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    /// 每次测试用唯一的临时目录，避免并发测试互相踩。
    fn temp_dir(tag: &str) -> PathBuf {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|delta| delta.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "drust-desktop-ws-{tag}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("创建临时目录");
        dir
    }

    /// 跑一条 git 命令，返回是否成功；测试里统一用这个，失败时断言信息能定位到命令。
    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    fn git_available() -> bool {
        Command::new("git")
            .arg("--version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }

    /// 建一个已有提交的仓库（a.txt 已提交后改成 two），返回仓库根。
    fn repo(tag: &str) -> Option<PathBuf> {
        if !git_available() {
            eprintln!("跳过：PATH 里没有 git");
            return None;
        }
        let dir = temp_dir(tag);
        assert!(git(&dir, &["init", "-q"]), "git init 失败");
        assert!(git(&dir, &["config", "user.email", "test@example.com"]));
        assert!(git(&dir, &["config", "user.name", "DeepRusting Test"]));
        std::fs::write(dir.join("a.txt"), "one\n").expect("写初始文件");
        assert!(git(&dir, &["add", "a.txt"]), "git add 失败");
        assert!(git(&dir, &["commit", "-qm", "init"]), "git commit 失败");
        std::fs::write(dir.join("a.txt"), "two\n").expect("写修改后的文件");
        Some(dir)
    }

    #[test]
    fn diff_view_reads_a_modified_file_from_the_repository_root() {
        let Some(dir) = repo("root") else { return };
        let view = diff_view(&dir, "a.txt").expect("应能读到 diff");
        assert!(view.diff.contains("-one"), "diff = {}", view.diff);
        assert!(view.diff.contains("+two"), "diff = {}", view.diff);
        assert!(!view.truncated);
        assert!(view.bytes > 0);
        assert_eq!(view.path, "a.txt");
        // 仓库根应当是传入目录的规范化路径（find_git_root 逐级向上找到 .git）。
        assert_eq!(
            std::fs::canonicalize(&view.root).expect("规范化仓库根"),
            std::fs::canonicalize(&dir).expect("规范化临时目录")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_view_walks_up_from_a_subdirectory() {
        let Some(dir) = repo("sub") else { return };
        let nested = dir.join("nested");
        std::fs::create_dir_all(&nested).expect("建子目录");
        let view = diff_view(&nested, "a.txt").expect("子目录里也应能读到 diff");
        assert_eq!(
            std::fs::canonicalize(&view.root).expect("规范化仓库根"),
            std::fs::canonicalize(&dir).expect("规范化临时目录")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn diff_view_rejects_non_repositories_and_escaping_paths() {
        let Some(dir) = repo("reject") else { return };
        let plain = temp_dir("plain");
        let err = diff_view(&plain, "a.txt").expect_err("非仓库目录必须报错");
        assert!(err.contains("不在 git 仓库"), "err = {err}");
        // `..` 越界必须被 diff_path 拒绝，命令不能拿来越界读文件。
        let err = diff_view(&dir, "../escape.txt").expect_err("越界路径必须报错");
        assert!(err.contains("没有可展示的改动"), "err = {err}");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&plain);
    }

    #[test]
    fn diff_for_cwd_reports_a_missing_working_directory() {
        let err = diff_for_cwd("   ", "a.txt").expect_err("空 cwd 必须报错");
        assert!(err.contains("没有工作目录"), "err = {err}");
    }

    #[test]
    fn diff_for_session_reports_an_unknown_session() {
        let data_dir = temp_dir("data");
        let err = diff_for_session(&data_dir, "session-does-not-exist", "a.txt")
            .expect_err("未知会话必须报错");
        assert!(!err.is_empty(), "错误信息不能为空");
        let _ = std::fs::remove_dir_all(&data_dir);
    }
}
