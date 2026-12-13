//! 桌面端设置：provider 端点、模型等，与数据放在一起。
//!
//! 文件很小且可手改；UI 只写用户真正改过的字段，所以在某个字段上的手工编辑不会被
//! 另一字段的修改覆盖。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use drust_headless::HeadlessConfig;
use serde::{Deserialize, Serialize};

/// 只读沙箱级别的存储名。
pub const SANDBOX_READ_ONLY: &str = "read-only";
/// workspace-write 沙箱级别的存储名。
pub const SANDBOX_WORKSPACE_WRITE: &str = "workspace-write";
/// 不受限沙箱级别的存储名。
pub const SANDBOX_DANGER_FULL_ACCESS: &str = "danger-full-access";

/// 存储值所命名的沙箱级别。
///
/// 这里是显式解析而不是 serde enum：手改过的文件里出现坏值，不能让整个设置文件
/// 变得不可读。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxLevel {
    /// 任何位置可读、不可写。
    ReadOnly,
    /// 任何位置可读，只能写进程工作目录之下。
    WorkspaceWrite,
    /// 完全不设限。
    DangerFullAccess,
}

impl SandboxLevel {
    /// 解析存储值。未知值回退到 `workspace-write` 并只告警一次；空值视为未设置，
    /// 静默走默认。
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            SANDBOX_READ_ONLY => Self::ReadOnly,
            SANDBOX_DANGER_FULL_ACCESS => Self::DangerFullAccess,
            SANDBOX_WORKSPACE_WRITE | "" => Self::WorkspaceWrite,
            other => {
                warn_unknown_sandbox(other);
                Self::WorkspaceWrite
            }
        }
    }

    /// 规范化后的存储值。
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => SANDBOX_READ_ONLY,
            Self::WorkspaceWrite => SANDBOX_WORKSPACE_WRITE,
            Self::DangerFullAccess => SANDBOX_DANGER_FULL_ACCESS,
        }
    }
}

/// 只报告一次坏掉的沙箱设置值，避免重复 `settings_get` 刷屏。
fn warn_unknown_sandbox(value: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[drust-desktop] unknown sandbox setting {value:?}; using \"{SANDBOX_WORKSPACE_WRITE}\" \
             (expected \"{SANDBOX_READ_ONLY}\", \"{SANDBOX_WORKSPACE_WRITE}\" or \"{SANDBOX_DANGER_FULL_ACCESS}\")"
        );
    }
}

/// 用于裁剪查询的单个存储字段。
#[derive(Debug, Clone, Copy)]
enum Field {
    BaseUrl,
    Model,
    ApiKey,
}

/// 设置对话框能改的内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// 兼容 OpenAI 的 base URL。
    pub base_url: Option<String>,
    /// 模型 id。
    pub model: Option<String>,
    /// Bearer token。
    pub api_key: Option<String>,
    /// 新 turn 使用的系统提示。
    pub system: Option<String>,
    /// 类 shell 的工具调用是否需要在窗口里确认。
    pub ask_shell: bool,
    /// 工具读写文件与执行命令的沙箱级别，以存储名表示。
    pub sandbox: String,
    /// 子 agent 是否允许异步派生。
    pub async_agents: bool,
    /// 新 turn 是否以 plan 模式启动（只读，直到模型退出该模式）。
    pub plan_mode: bool,
    /// 新会话首次运行后是否让模型顺手起个标题（会多一次小请求）。
    pub auto_title: bool,
    /// 自动压缩的触发阈值（token 数）；0 表示不自动压缩。
    pub compact_threshold: u64,
    /// 压缩时保留在上下文里的最近消息条数。
    pub compact_keep_recent: usize,
    /// 至少要有多少条消息才允许压缩。
    pub compact_min_messages: usize,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: None,
            model: None,
            api_key: None,
            system: None,
            // 执行命令前默认先确认，除非用户关掉。
            ask_shell: true,
            // 默认把写限制在工作区内，除非用户主动放开。
            sandbox: SANDBOX_WORKSPACE_WRITE.to_string(),
            // 窗口保持进程存活，因此异步派生子 agent 可用。
            async_agents: true,
            // 默认从普通（可读写）模式开始，除非用户主动开启 plan 模式。
            plan_mode: false,
            // 窗口里侧边栏要显示标题，默认让模型给新会话起名。
            auto_title: true,
            // 与 loop 的默认压缩策略一致：6000 token 触发，保留最近 6 条，至少 4 条才压。
            compact_threshold: 6000,
            compact_keep_recent: 6,
            compact_min_messages: 4,
        }
    }
}

impl Settings {
    /// 设置文件所在位置。
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    /// 读取文件；文件缺失或损坏都可容忍。
    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path(data_dir);
        let Ok(text) = std::fs::read_to_string(&path) else {
            return Self::default();
        };
        match serde_json::from_str(&text) {
            Ok(settings) => settings,
            Err(err) => {
                eprintln!(
                    "[drust-desktop] ignoring unreadable settings file {}: {err}",
                    path.display()
                );
                Self::default()
            }
        }
    }

    /// 先建数据目录，再原子地写入文件。
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir).map_err(|err| err.to_string())?;
        let path = Self::path(data_dir);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
    }

    /// 发给窗口的设置视图；key 本身永远不出进程。
    ///
    /// 这里给出的是某个 turn 实际会用的值，也正是窗口应当展示的内容。由环境变量
    /// 而非文件提供的字段会被标记出来，好让对话框说明来源。
    pub fn view(&self, data_dir: &Path, config: Option<&HeadlessConfig>) -> SettingsView {
        let base_url = config
            .and_then(|config| config.base_url.clone())
            .or_else(|| self.clean(Field::BaseUrl));
        let model = config
            .map(|config| config.model.clone())
            .or_else(|| self.clean(Field::Model));
        let api_key = config
            .and_then(|config| config.api_key.clone())
            .or_else(|| self.clean(Field::ApiKey));
        SettingsView {
            data_dir: data_dir.display().to_string(),
            /* 只有文件未设置、而进程环境提供了值时，才算“来自环境”；否则内置的
             * 默认模型也会看起来像环境覆盖。 */
            base_url_from_env: self.clean(Field::BaseUrl).is_none()
                && env_value("DRUST_BASE_URL").is_some(),
            model_from_env: self.clean(Field::Model).is_none()
                && env_value("DRUST_MODEL").is_some(),
            base_url,
            model,
            system: self.system.clone(),
            api_key_set: api_key.is_some_and(|key| !key.is_empty()),
            ask_shell: self.ask_shell,
            sandbox: self.sandbox_level().name().to_string(),
            async_agents: self.async_agents,
            plan_mode: self.plan_mode,
            auto_title: self.auto_title,
            compact_threshold: self.compact_threshold,
            compact_keep_recent: self.compact_keep_recent,
            compact_min_messages: self.compact_min_messages,
        }
    }

    /// 读取单个存储字段并裁剪；空值视为未设置。
    fn clean(&self, field: Field) -> Option<String> {
        let value = match field {
            Field::BaseUrl => self.base_url.as_deref(),
            Field::Model => self.model.as_deref(),
            Field::ApiKey => self.api_key.as_deref(),
        }?;
        let value = value.trim();
        if value.is_empty() {
            None
        } else {
            Some(value.to_string())
        }
    }

    /// 生效的沙箱级别；存储值坏掉时回退到默认。
    pub fn sandbox_level(&self) -> SandboxLevel {
        SandboxLevel::parse(&self.sandbox)
    }
}

/// 取一个非空的环境变量并裁剪。
pub(crate) fn env_value(name: &str) -> Option<String> {
    let raw = std::env::var(name).ok()?;
    let text = raw.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// 窗口看到的设置。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    /// 正在使用的数据目录。
    pub data_dir: String,
    /// 已配置的 base URL。
    pub base_url: Option<String>,
    /// 已配置的模型。
    pub model: Option<String>,
    /// base URL 是否来自环境而非文件。
    pub base_url_from_env: bool,
    /// 模型是否来自环境而非文件。
    pub model_from_env: bool,
    /// 已配置的系统提示。
    pub system: Option<String>,
    /// 是否有可用的 key。key 本身从不发给窗口。
    pub api_key_set: bool,
    /// 工具调用是否必须先经窗口确认。
    pub ask_shell: bool,
    /// 生效的沙箱级别：`read-only`、`workspace-write` 或
    /// `danger-full-access`。
    pub sandbox: String,
    /// 是否启用异步委托。
    pub async_agents: bool,
    /// 新 turn 是否以 plan 模式启动。
    pub plan_mode: bool,
    /// 新会话是否自动起标题。
    pub auto_title: bool,
    /// 压缩阈值（token）；0 表示关闭。
    pub compact_threshold: u64,
    /// 压缩时保留的最近消息条数。
    pub compact_keep_recent: usize,
    /// 允许压缩所需的最少消息条数。
    pub compact_min_messages: usize,
}
