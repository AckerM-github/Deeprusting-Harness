//! Desktop settings: provider endpoint and model, kept next to the data.
//!
//! The file is small and human-editable; the UI only ever writes fields the
//! user touched, so a hand-edit in one field survives a change in another.

use std::path::{Path, PathBuf};

use drust_headless::HeadlessConfig;
use serde::{Deserialize, Serialize};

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
}

