//! 进程级状态：设置、provider 配置，以及当前唯一在跑的那个 turn。
//!
//! 由 Tauri 托管、所有命令共享；锁只保护短小的读写，不跨 await 持有。
//! 这里只保存内存态并组装配置，业务逻辑仍在各 crate 中。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use drust_agent::{Approver, QuestionAsker};
use drust_headless::{CancelToken, CompactionPolicy, HeadlessConfig, OutputMode};

use crate::approval::TauriApprover;
use crate::question::{Reply, TauriAsker};
use crate::schedule::ScheduleHost;
use crate::settings::{SandboxLevel, Settings};

/// 命令所需的一切，在整个窗口生命周期内持有。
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
    /// 解析数据目录并读取设置文件。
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

    /// 数据根目录。
    pub fn data_dir(&self) -> &PathBuf {
        &self.data_dir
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

    /// 为一次 turn 复制一份 provider 配置。
    pub fn config(&self) -> Option<HeadlessConfig> {
        self.config.lock().ok().map(|config| config.clone())
    }

    /// 替换设置、持久化，并重建配置。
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

    /// 挂上窗口审批器，并围绕它重建配置。
    ///
    /// 只在 Tauri setup 钩子里调用一次：句柄要等 builder 启动后才存在，而窗口不能持有
    /// 一份“审批模式期望审批器、实际却没有”的配置。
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

    /// 来自窗口的审批器（挂上之后才有）。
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

    /// 结束一个待处理的确认请求，返回该 id 是否仍在等待。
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

    /// 占用唯一运行中 turn 的槽位。
    pub fn begin_turn(&self) -> bool {
        !self.running.swap(true, Ordering::SeqCst)
    }

    /// 释放运行中 turn 的槽位。
    pub fn end_turn(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    /// 是否有 turn 正在运行。
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }

    /// 把停止按钮指向一个即将开始的 turn。
    pub fn set_cancel(&self, token: CancelToken) {
        if let Ok(mut slot) = self.cancel.lock() {
            *slot = token;
        }
    }

    /// 请求正在运行的 turn 停止，返回是否附着过 turn。
    pub fn abort(&self) -> bool {
        self.cancel
            .lock()
            .map(|token| token.cancel())
            .unwrap_or(false)
    }
}

// 由设置、环境变量与已挂上的审批/提问器，拼出这一 turn 使用的 HeadlessConfig。
fn build_config(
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
        // 而不是派生首行的原因。
        // 用户可以在设置里关掉这次额外请求；关掉后侧边栏改用首条用户消息推导标题。
        auto_title: settings.auto_title,
        // 挂上窗口的确认对话框后，需要审批的工具都以它为准。没有对话框时（运行中的应用
        // 不会出现，但测试里可能）headless 默认保持 Allow。
        approval: if settings.ask_shell {
            drust_headless::ApprovalMode::Ask
        } else {
            drust_headless::ApprovalMode::Allow
        },
        subagents: true,
        // 窗口让进程跨 turn 存活，所以异步委托在这里真正可用：一个 turn 派生、
        // 下一个 turn wait/list。用户不想要时可以用设置关掉。
        async_agents: settings.async_agents,
        mcp: true,
        preset: None,
        approver: if settings.ask_shell { approver } else { None },
        asker,
        // 沙箱级别来自设置；`workspace-write` 锚定在进程工作目录，因此被注入的命令
        // 碰不到磁盘的其余部分。
        sandbox: sandbox_mode(settings)?,
        // plan 模式是 loop 上的按会话标志；窗口允许用户从设置对话框以该模式开新会话。
        plan_mode: settings.plan_mode,
        // 每个 turn 只跑一轮：goal 驱动的续跑是 CLI 的能力，窗口保持 turn 显式
        // （用户可自行再发一条）。
        goal_rounds: 1,
        // 价格取内置表；窗口还没有按模型编辑价格的界面，未知模型直接把运行记为未定价。
        price_input: None,
        price_output: None,
        // 窗口正是值得展示 diff 卡片的地方，所以保留按 turn 的工作区快照。
        workspace_diff: true,
        ptc: false,
        // 窗口暂不挂工具调用策略钩子：钩子是宿主注入的扩展点，桌面没有对应设置项，
        // 先留空，需要时再从这里传入。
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
