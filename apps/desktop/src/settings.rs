//! Desktop settings: provider endpoint and model, kept next to the data.
//!
//! The file is small and human-editable; the UI only ever writes fields the
//! user touched, so a hand-edit in one field survives a change in another.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use drust_headless::HeadlessConfig;
use serde::{Deserialize, Serialize};

/// Stored name for the read-only sandbox level.
pub const SANDBOX_READ_ONLY: &str = "read-only";
/// Stored name for the workspace-write sandbox level.
pub const SANDBOX_WORKSPACE_WRITE: &str = "workspace-write";
/// Stored name for the unrestricted sandbox level.
pub const SANDBOX_DANGER_FULL_ACCESS: &str = "danger-full-access";

/// The sandbox level a stored settings value names.
///
/// Kept as an explicit parse step rather than a serde enum: a hand-edited file
/// with a bad value must not make the whole settings file unreadable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxLevel {
    /// Read anywhere, write nowhere.
    ReadOnly,
    /// Read anywhere, write below the process working directory.
    WorkspaceWrite,
    /// No confinement at all.
    DangerFullAccess,
}

impl SandboxLevel {
    /// Parse a stored value. An unknown value falls back to `workspace-write`
    /// and is reported once; empty counts as unset and silently defaults.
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

    /// The canonical stored value.
    pub fn name(self) -> &'static str {
        match self {
            Self::ReadOnly => SANDBOX_READ_ONLY,
            Self::WorkspaceWrite => SANDBOX_WORKSPACE_WRITE,
            Self::DangerFullAccess => SANDBOX_DANGER_FULL_ACCESS,
        }
    }
}

/// Report a bad stored sandbox value once, so a repeated `settings_get` does
/// not spam the console.
fn warn_unknown_sandbox(value: &str) {
    static WARNED: AtomicBool = AtomicBool::new(false);
    if !WARNED.swap(true, Ordering::Relaxed) {
        eprintln!(
            "[drust-desktop] unknown sandbox setting {value:?}; using \"{SANDBOX_WORKSPACE_WRITE}\" \
             (expected \"{SANDBOX_READ_ONLY}\", \"{SANDBOX_WORKSPACE_WRITE}\" or \"{SANDBOX_DANGER_FULL_ACCESS}\")"
        );
    }
}

/// One stored field, for the trimmed lookups.
#[derive(Debug, Clone, Copy)]
enum Field {
    BaseUrl,
    Model,
    ApiKey,
}

/// What the settings dialog can change.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    /// OpenAI-compatible base URL.
    pub base_url: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Bearer token.
    pub api_key: Option<String>,
    /// System prompt for new turns.
    pub system: Option<String>,
    /// Whether shell-ish tool calls need a confirmation in the window.
    pub ask_shell: bool,
    /// Sandbox level for tool file and command access, as a stored name.
    pub sandbox: String,
    /// Whether subagents can be spawned asynchronously.
    pub async_agents: bool,
    /// Whether new turns start in plan mode (read-only until the model exits).
    pub plan_mode: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            base_url: None,
            model: None,
            api_key: None,
            system: None,
            // Confirm before executing a command unless the user turns it off.
            ask_shell: true,
            // Confine writes to the workspace unless the user opts out.
            sandbox: SANDBOX_WORKSPACE_WRITE.to_string(),
            // The window keeps the process alive, so async delegation works.
            async_agents: true,
            // Start in normal (read-write) mode unless the user opts in.
            plan_mode: false,
        }
    }
}

impl Settings {
    /// Where the file lives.
    pub fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("settings.json")
    }

    /// Read the file, tolerating a missing or corrupt one.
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

    /// Write the file atomically, creating the data directory first.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(data_dir).map_err(|err| err.to_string())?;
        let path = Self::path(data_dir);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|err| err.to_string())?;
        std::fs::write(&tmp, text).map_err(|err| err.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|err| err.to_string())
    }

    /// The message the window receives; the key itself never leaves the process.
    ///
    /// These are the values a turn would actually use, which is what the window
    /// must show. A field supplied by the environment rather than the file is
    /// flagged so the dialog can say where it came from.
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
            /* A value is "from the environment" only when the file does not set
             * it and the process environment does; otherwise the built-in
             * default model would look like an environment override too. */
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
        }
    }

    /// One stored field, trimmed; empty counts as unset.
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

    /// The effective sandbox level; a bad stored value falls back to default.
    pub fn sandbox_level(&self) -> SandboxLevel {
        SandboxLevel::parse(&self.sandbox)
    }
}

/// A non-empty environment variable, trimmed.
pub(crate) fn env_value(name: &str) -> Option<String> {
    let raw = std::env::var(name).ok()?;
    let text = raw.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

/// Settings as the window sees them.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsView {
    /// Data directory in use.
    pub data_dir: String,
    /// Base URL, when configured.
    pub base_url: Option<String>,
    /// Model, when configured.
    pub model: Option<String>,
    /// Whether the base URL comes from the environment, not the file.
    pub base_url_from_env: bool,
    /// Whether the model comes from the environment, not the file.
    pub model_from_env: bool,
    /// System prompt, when configured.
    pub system: Option<String>,
    /// Whether a key is available. The key itself is never sent to the window.
    pub api_key_set: bool,
    /// Whether tool calls must be confirmed in the window first.
    pub ask_shell: bool,
    /// Effective sandbox level: `read-only`, `workspace-write` or
    /// `danger-full-access`.
    pub sandbox: String,
    /// Whether asynchronous delegation is enabled.
    pub async_agents: bool,
    /// Whether new turns start in plan mode.
    pub plan_mode: bool,
}
