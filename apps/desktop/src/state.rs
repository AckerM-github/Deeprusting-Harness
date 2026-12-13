//! Process-wide state: the settings, the provider configuration, and the one
//! running turn.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use drust_agent::{Approver, QuestionAsker};
use drust_headless::{CancelToken, CompactionPolicy, HeadlessConfig, OutputMode};

use crate::approval::TauriApprover;
use crate::question::{Reply, TauriAsker};
use crate::schedule::ScheduleHost;
use crate::settings::{SandboxLevel, Settings};

/// Everything a command needs, held for the life of the window.
pub struct AppState {
    data_dir: PathBuf,
    settings: Mutex<Settings>,
    config: Mutex<HeadlessConfig>,
    cancel: Mutex<CancelToken>,
    running: AtomicBool,
    approver: Mutex<Option<Arc<TauriApprover>>>,
    asker: Mutex<Option<Arc<TauriAsker>>>,
    schedules: ScheduleHost,
}

impl AppState {
    /// Resolve the data directory and load the settings file.
    pub fn new() -> Result<Self, String> {
        let data_dir = drust_headless::data_dir().map_err(|err| err.to_string())?;
        let settings = Settings::load(&data_dir);
        let config = build_config(&data_dir, &settings, None, None)?;
        Ok(Self {
            schedules: ScheduleHost::new(&data_dir),
            data_dir,
            settings: Mutex::new(settings),
            config: Mutex::new(config),
            cancel: Mutex::new(CancelToken::new()),
            running: AtomicBool::new(false),
            approver: Mutex::new(None),
            asker: Mutex::new(None),
        })
    }

    /// Root data directory.
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// The schedule table and its ticker.
    pub fn schedules(&self) -> &ScheduleHost {
        &self.schedules
    }

    /// Start the schedule ticker for this window.
    pub fn start_scheduler(&self, app: tauri::AppHandle) {
        self.schedules.start(app);
    }

    /// Stop the schedule ticker on window exit.
    pub fn stop_scheduler(&self) {
        self.schedules.stop();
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
        let config = build_config(&self.data_dir, &settings, self.approver(), self.asker())?;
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
        match build_config(&self.data_dir, &settings, Some(attached), self.asker()) {
            Ok(config) => {
                if let Ok(mut slot) = self.config.lock() {
                    *slot = config;
                }
            }
            Err(err) => eprintln!("[drust-desktop] cannot rebuild the configuration: {err}"),
        }
    }

    /// The window approver, when one is attached.
    fn approver(&self) -> Option<Arc<dyn Approver>> {
        self.approver.lock().ok().and_then(|slot| {
            slot.as_ref()
                .map(|approver| approver.clone() as Arc<dyn Approver>)
        })
    }

    /// 挂上窗口提问器，并按它重建配置。
    ///
    /// 与 set_approver 同理：只在 Tauri setup 里调用一次，配置和真实能力必须同步。
    pub fn set_asker(&self, asker: Arc<TauriAsker>) {
        let attached: Arc<dyn QuestionAsker> = asker.clone();
        if let Ok(mut slot) = self.asker.lock() {
            *slot = Some(asker);
        }
        let settings = self.settings();
        match build_config(&self.data_dir, &settings, self.approver(), Some(attached)) {
            Ok(config) => {
                if let Ok(mut slot) = self.config.lock() {
                    *slot = config;
                }
            }
            Err(err) => eprintln!("[drust-desktop] cannot rebuild the configuration: {err}"),
        }
    }

    /// 窗口提问器，挂上之后才有。
    fn asker(&self) -> Option<Arc<dyn QuestionAsker>> {
        self.asker.lock().ok().and_then(|slot| {
            slot.as_ref()
                .map(|asker| asker.clone() as Arc<dyn QuestionAsker>)
        })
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

    /// 回答一个待处理的提问。返回该 id 是否还在等待。
    pub fn resolve_question(&self, question_id: &str, reply: Reply) -> bool {
        let asker = self
            .asker
            .lock()
            .ok()
            .and_then(|slot| slot.as_ref().cloned());
        match asker {
            Some(asker) => asker.resolve(question_id, reply),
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
    asker: Option<Arc<dyn QuestionAsker>>,
) -> Result<HeadlessConfig, String> {
    Ok(HeadlessConfig {
        data_dir: data_dir.to_path_buf(),
        // The window has no provider picker yet; the env var is the escape
        // hatch, and the default keeps the deepseek wire that always worked.
        provider: crate::settings::env_value("DRUST_PROVIDER")
            .unwrap_or_else(|| "deepseek".to_string()),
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
        // The window keeps a process alive across turns, so async delegation is
        // actually usable here: spawn in one turn, wait/list in the next. The
        // setting lets the user turn that off when it is not wanted.
        async_agents: settings.async_agents,
        mcp: true,
        preset: None,
        approver: if settings.ask_shell { approver } else { None },
        asker,
        // The sandbox level comes from the settings; `workspace-write` anchors
        // at the process working directory so a prompt-injected command cannot
        // reach the rest of the disk.
        sandbox: sandbox_mode(settings)?,
        // Plan mode is a per-session flag on the loop; the window lets the
        // user start new sessions in it from the settings dialog.
        plan_mode: settings.plan_mode,
        // One round per turn: goal-driven continuation is a CLI affordance, the
        // window keeps turns explicit (the user can send a follow-up).
        goal_rounds: 1,
        // Prices come from the built-in table; the window has no per-model price
        // editor yet, and an unknown model simply records the run as unpriced.
        price_input: None,
        price_output: None,
        // The window is the place where a diff card is worth showing, so it
        // keeps the per-turn workspace snapshot on.
        workspace_diff: true,
    })
}

/// Map the stored sandbox level to the runtime mode.
///
/// `workspace-write` needs a root, resolved once here; the other two levels map
/// straight through. A working directory that cannot be resolved is an error
/// rather than a silent fallback, so the window never runs less confined than
/// the settings say.
fn sandbox_mode(settings: &Settings) -> Result<drust_headless::SandboxMode, String> {
    Ok(match settings.sandbox_level() {
        SandboxLevel::ReadOnly => drust_headless::SandboxMode::ReadOnly,
        SandboxLevel::WorkspaceWrite => drust_headless::SandboxMode::WorkspaceWrite {
            root: std::env::current_dir().map_err(|err| {
                format!("cannot resolve the working directory for the sandbox: {err}")
            })?,
        },
        SandboxLevel::DangerFullAccess => drust_headless::SandboxMode::DangerFullAccess,
    })
}
