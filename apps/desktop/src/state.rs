//! Process-wide state: the settings, the provider configuration, and the one
//! running turn.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use drust_agent::Approver;
use drust_headless::{CancelToken, CompactionPolicy, HeadlessConfig, OutputMode};

use crate::approval::TauriApprover;
use crate::settings::Settings;

/// Everything a command needs, held for the life of the window.
pub struct AppState {
    data_dir: PathBuf,
    settings: Mutex<Settings>,
    config: Mutex<HeadlessConfig>,
    cancel: Mutex<CancelToken>,
    running: AtomicBool,
    approver: Mutex<Option<Arc<TauriApprover>>>,
}

impl AppState {
    /// Resolve the data directory and load the settings file.
    pub fn new() -> Result<Self, String> {
        let data_dir = drust_headless::data_dir().map_err(|err| err.to_string())?;
        let settings = Settings::load(&data_dir);
        let config = build_config(&data_dir, &settings, None);
        Ok(Self {
            data_dir,
            settings: Mutex::new(settings),
            config: Mutex::new(config),
            cancel: Mutex::new(CancelToken::new()),
            running: AtomicBool::new(false),
            approver: Mutex::new(None),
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
        let config = build_config(&self.data_dir, &settings, self.approver());
        if let Ok(mut slot) = self.config.lock() {
            *slot = config;
        }
        if let Ok(mut slot) = self.settings.lock() {
            *slot = settings;
        }
        Ok(())
    }

    /// Attach the window approver and rebuild the configuration around it.
    ///
    /// Called once from the Tauri setup hook: the handle only exists after the
    /// builder starts, and the window must not be able to hold a config whose
    /// approval mode expects an approver it does not have.
    pub fn set_approver(&self, approver: Arc<TauriApprover>) {
        let attached: Arc<dyn Approver> = approver.clone();
        if let Ok(mut slot) = self.approver.lock() {
            *slot = Some(approver);
        }
        let settings = self.settings();
        let config = build_config(&self.data_dir, &settings, Some(attached));
        if let Ok(mut slot) = self.config.lock() {
            *slot = config;
        }
    }

    /// The window approver, when one is attached.
    fn approver(&self) -> Option<Arc<dyn Approver>> {
        self.approver
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().map(|approver| approver.clone() as Arc<dyn Approver>))
    }

    /// Resolve one pending confirmation. Returns whether the id was waiting.
    pub fn decide_approval(&self, approval_id: &str, allowed: bool) -> bool {
        let approver = self
            .approver
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        match approver {
            Some(approver) => approver.resolve(approval_id, allowed),
            None => false,
        }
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

fn build_config(
    data_dir: &std::path::Path,
    settings: &Settings,
    approver: Option<Arc<dyn Approver>>,
) -> HeadlessConfig {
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
        // With the window's confirmation dialog attached, tools that ask for
        // approval are gated on it. Without one (never in the running app, but
        // possible during tests) the headless default stays Allow.
        approval: if settings.ask_shell {
            drust_headless::ApprovalMode::Ask
        } else {
            drust_headless::ApprovalMode::Allow
        },
        subagents: true,
        mcp: true,
        preset: None,
        approver: if settings.ask_shell { approver } else { None },
        // The window runs with the user's own permissions, exactly like the
        // headless default; OS-level confinement is not selectable from the UI.
        sandbox: drust_headless::SandboxMode::DangerFullAccess,
    }
}