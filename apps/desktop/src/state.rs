//! 进程级状态：设置、数据目录、会话槽登记表与计划任务。
//!
//! 由 Tauri 托管、所有命令共享；锁只保护短小的读写，不跨 await 持有。
//! 每个 turn 的配置在提交时冻结进它自己的槽，运行中改设置不影响已经在跑的那一轮。

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use drust_agent::{Approver, QuestionAsker};
use drust_headless::{CompactionPolicy, HeadlessConfig, OutputMode};

use crate::approval::{SessionApprover, TauriApprover};
use crate::question::{Reply, SessionAsker, TauriAsker};
use crate::schedule::ScheduleHost;
use crate::settings::{SandboxLevel, Settings};
use crate::slots::{SessionRegistry, MAX_CONCURRENT_TURNS};

/// 命令所需的一切，在整个窗口生命周期内持有。
pub struct AppState {
    data_dir: PathBuf,
    settings: Mutex<Settings>,
    /// 只给设置视图用的基础配置（不含会话级审批器/提问器）。
    config: Mutex<HeadlessConfig>,
    /// 全部会话槽；turn 的启动、停止与状态查询都从这里路由。
    sessions: SessionRegistry,
    approver: Mutex<Option<Arc<TauriApprover>>>,
    asker: Mutex<Option<Arc<TauriAsker>>>,
    schedules: ScheduleHost,
}

impl AppState {
    /// 解析数据目录并读取设置文件。
    pub fn new() -> Result<Self, String> {
        let data_dir = drust_headless::data_dir().map_err(|err| err.to_string())?;
        let settings = Settings::load(&data_dir);
        let config = build_config(&data_dir, &settings, None, None)?;
        Ok(Self {
            schedules: ScheduleHost::new(&data_dir),
            sessions: SessionRegistry::new(MAX_CONCURRENT_TURNS),
            data_dir,
            settings: Mutex::new(settings),
            config: Mutex::new(config),
            approver: Mutex::new(None),
            asker: Mutex::new(None),
        })
    }

    /// 数据根目录。
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
    }

    /// 会话槽登记表。
    pub fn sessions(&self) -> &SessionRegistry {
        &self.sessions
    }

    /// 计划任务表及其 ticker。
    pub fn schedules(&self) -> &ScheduleHost {
        &self.schedules
    }

    /// 为当前窗口启动计划任务 ticker。
    pub fn start_scheduler(&self, app: tauri::AppHandle) {
        self.schedules.start(app);
    }

    /// 窗口退出时停掉计划任务 ticker。
    pub fn stop_scheduler(&self) {
        self.schedules.stop();
    }

    /// 当前设置。
    pub fn settings(&self) -> Settings {
        self.settings
            .lock()
            .map(|settings| settings.clone())
            .unwrap_or_default()
    }

    /// 窗口应展示的设置：某个 turn 实际会用的值。
    pub fn settings_view(&self) -> crate::settings::SettingsView {
        let settings = self.settings();
        let config = self.config();
        settings.view(&self.data_dir, config.as_ref())
    }

    /// 基础配置（不含会话级审批/提问器），只用于设置视图与兼容旧调用点。
    pub fn config(&self) -> Option<HeadlessConfig> {
        self.config.lock().ok().map(|config| config.clone())
    }

    /// 为某个会话冻结一份提交用的配置：审批与提问都会带上会话 id 与标题。
    pub fn turn_config(
        &self,
        session: &str,
        title: Option<&str>,
    ) -> Result<HeadlessConfig, String> {
        let approver = self.approver_handle().map(|inner| {
            Arc::new(SessionApprover::new(
                inner,
                session,
                title.map(str::to_string),
            )) as Arc<dyn Approver>
        });
        let asker = self.asker_handle().map(|inner| {
            Arc::new(SessionAsker::new(inner, session, title.map(str::to_string)))
                as Arc<dyn QuestionAsker>
        });
        build_config(&self.data_dir, &self.settings(), approver, asker)
    }

    /// 替换设置、持久化，并重建基础配置。
    pub fn update_settings(&self, settings: Settings) -> Result<(), String> {
        settings.save(&self.data_dir)?;
        let config = build_config(&self.data_dir, &settings, None, None)?;
        if let Ok(mut slot) = self.config.lock() {
            *slot = config;
        }
        if let Ok(mut slot) = self.settings.lock() {
            *slot = settings;
        }
        Ok(())
    }

    /// 挂上窗口审批器。
    ///
    /// 只在 Tauri setup 钩子里调用一次：句柄要等 builder 启动后才存在。
    pub fn set_approver(&self, approver: Arc<TauriApprover>) {
        if let Ok(mut slot) = self.approver.lock() {
            *slot = Some(approver);
        }
    }

    /// 来自窗口的审批器句柄（挂上之后才有）。
    fn approver_handle(&self) -> Option<Arc<TauriApprover>> {
        self.approver.lock().ok().and_then(|slot| slot.clone())
    }

    /// 挂上窗口提问器。
    pub fn set_asker(&self, asker: Arc<TauriAsker>) {
        if let Ok(mut slot) = self.asker.lock() {
            *slot = Some(asker);
        }
    }

    /// 窗口提问器句柄（挂上之后才有）。
    fn asker_handle(&self) -> Option<Arc<TauriAsker>> {
        self.asker.lock().ok().and_then(|slot| slot.clone())
    }

    /// 结束某个会话里的待处理确认请求，返回该 id 是否仍在等待。
    pub fn decide_approval(&self, session: &str, approval_id: &str, allowed: bool) -> bool {
        match self.approver_handle() {
            Some(approver) => approver.resolve(session, approval_id, allowed),
            None => false,
        }
    }

    /// 回答某个会话里的提问。返回该 id 是否还在等待。
    pub fn resolve_question(&self, session: &str, question_id: &str, reply: Reply) -> bool {
        match self.asker_handle() {
            Some(asker) => asker.resolve(session, question_id, reply),
            None => false,
        }
    }
}

// 由设置、环境变量与本次会话的审批/提问器，拼出这一 turn 使用的 HeadlessConfig。
pub(crate) fn build_config(
    data_dir: &std::path::Path,
    settings: &Settings,
    approver: Option<Arc<dyn Approver>>,
    asker: Option<Arc<dyn QuestionAsker>>,
) -> Result<HeadlessConfig, String> {
    Ok(HeadlessConfig {
        data_dir: data_dir.to_path_buf(),
        // 窗口目前没有 provider 选择器：环境变量是逃生口，默认沿用一直可用的 deepseek wire。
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
        // 窗口负责画进度；stdout 必须保持干净。
        mode: OutputMode::Quiet,
        // 长会话按 loop 的默认阈值压缩，而不是一直增长到 provider 拒绝 prompt。
        // 阈值、保留条数与最小条数都来自设置；阈值 0 表示彻底关闭自动压缩。
        compaction: Some(CompactionPolicy {
            threshold_tokens: settings.compact_threshold,
            keep_recent: settings.compact_keep_recent,
            min_messages: settings.compact_min_messages,
            // 预算模式（按 token 选块）留给 CLI；窗口只暴露条数口径的三个参数。
            target_tokens: None,
        }),
        // 给会话命名会在其首次运行后花一次小模型调用，而这正是侧边栏显示标题、
        // 而不是派生首行的原因。用户可以在设置里关掉这次额外请求。
        auto_title: settings.auto_title,
        // 挂上窗口的确认对话框后，需要审批的工具都以它为准；没有对话框时默认 Allow。
        approval: if settings.ask_shell {
            drust_headless::ApprovalMode::Ask
        } else {
            drust_headless::ApprovalMode::Allow
        },
        subagents: true,
        // 窗口让进程跨 turn 存活，所以异步委托在这里真正可用。
        async_agents: settings.async_agents,
        mcp: true,
        preset: None,
        approver: if settings.ask_shell { approver } else { None },
        asker,
        // 沙箱级别来自设置；`workspace-write` 锚定在进程工作目录。
        sandbox: sandbox_mode(settings)?,
        // plan 模式是 loop 上的按会话标志。
        plan_mode: settings.plan_mode,
        // 每个 turn 只跑一轮：goal 驱动的续跑是 CLI 的能力。
        goal_rounds: 1,
        // 价格取内置表；窗口还没有按模型编辑价格的界面。
        price_input: None,
        price_output: None,
        // 窗口正是值得展示 diff 卡片的地方，所以保留按 turn 的工作区快照。
        workspace_diff: true,
        ptc: false,
        // 窗口暂不挂工具调用策略钩子：钩子是宿主注入的扩展点，桌面没有对应设置项。
        event_bus: None,
    })
}

/// 把存储的沙箱级别映射为运行时模式。
///
/// `workspace-write` 需要一个根目录，在这里解析一次；另外两级直接映射。工作目录解析
/// 失败时报错而不是静默回退，这样窗口运行的受限程度永远不会低于设置所声明。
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
