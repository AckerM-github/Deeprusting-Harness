//! Process-wide state: the settings, the provider configuration, and the one
//! running turn.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use drust_headless::{CancelToken, CompactionPolicy, HeadlessConfig, OutputMode};

use crate::settings::Settings;

/// Everything a command needs, held for the life of the window.
pub struct AppState {
    data_dir: PathBuf,
    settings: Mutex<Settings>,
    config: Mutex<HeadlessConfig>,
    cancel: Mutex<CancelToken>,
    running: AtomicBool,
}

impl AppState {
    /// Resolve the data directory and load the settings file.
    pub fn new() -> Result<Self, String> {
        let data_dir = drust_headless::data_dir().map_err(|err| err.to_string())?;
        let settings = Settings::load(&data_dir);
        let config = build_config(&data_dir, &settings);
        Ok(Self {
            data_dir,
            settings: Mutex::new(settings),
            config: Mutex::new(config),
            cancel: Mutex::new(CancelToken::new()),
            running: AtomicBool::new(false),
        })
    }

    /// Root data directory.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// The current settings.
    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default()
    }

    /// The settings the window should show: the values a turn would use.
    pub fn settings_view(&self) -> crate::settings::SettingsView {
        let settings = self.settings();
        let config = self.config();
        settings.view(&self.data_dir, config.as_ref())
    }

    /// A copy of the provider configuration for one turn.
    pub fn config(&self) -> Option<HeadlessConfig> {
        self.config.lock().ok().map(|config| config.clone())
    }

    /// Replace the settings, persist them, and rebuild the configuration.
    pub fn update_settings(&self, settings: Settings) -> Result<(), String> {
        settings.save(&self.data_dir)?;
        let config = build_config(&self.data_dir, &settings);
        if let Ok(mut slot) = self.config.lock() {
            *slot = config;
        }
        if let Ok(mut slot) = self.settings.lock() {
            *slot = settings;
        }
        Ok(())
    }

    /// Claim the single running-turn slot.
    pub fn begin_turn(&self) -> bool {
        !self.running.swap(true, Ordering::SeqCst)
    }

    /// Release the running-turn slot.
    pub fn end_turn(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// Whether a turn is in flight.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// Point the stop button at a turn that is about to start.
    pub fn set_cancel(&self, token: CancelToken) {
        if let Ok(mut slot) = self.cancel.lock() {
            *slot = token;
        }
    }

    /// Ask the running turn to stop. Returns whether one was attached.
    pub fn abort(&self) -> bool {
        self.cancel
            .lock()
            .map(|token| token.cancel())
            .unwrap_or(false)
    }
}

fn build_config(data_dir: &std::path::Path, settings: &Settings) -> HeadlessConfig {
    HeadlessConfig {
        data_dir: data_dir.to_path_buf(),
        model: settings
            .model
            .clone()
            .or_else(|| crate::settings::env_value("DRUST_MODEL"))
            .unwrap_or_else(|| "deepseek-chat".to_string()),
        base_url: settings
            .base_url
            .clone()
            .or_else(|| crate::settings::env_value("DRUST_BASE_URL")),
        api_key: settings
            .api_key
            .clone()
            .or_else(|| crate::settings::env_value("DRUST_API_KEY")),
        system: settings.system.clone(),
        limits: Default::default(),
        // The window draws progress; stdout must stay clean.
        mode: OutputMode::Quiet,
        // Long sessions compact on the loop default threshold instead of growing
        // until the provider rejects the prompt.
        compaction: Some(CompactionPolicy::default()),
        // Naming a session costs one small model call after its first run, and
        // it is what puts a title in the sidebar instead of a derived first line.
        auto_title: true,
        // The window has no approval UI yet, so tools that ask for it run
        // unattended; a read-only registry is still the safer default later.
        approval: drust_headless::ApprovalMode::Allow,
        subagents: true,
        mcp: true,
        preset: None,
    }
}