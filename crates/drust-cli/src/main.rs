//! `drust` 命令行入口：把无 GUI、以日志为先的 headless 运行时接到终端上。
//!
//! 本文件只做三件事：解析参数、把参数覆盖到 [`HeadlessConfig`]、把子命令转交给
//! drust-headless；它不实现 run loop，也不决定会话日志格式。
//! 关键不变量：成败统一体现在进程退出码上——只有 turn 状态为 completed、或 eval
//! 的全部 case 都通过时才是 0。

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};

use drust_headless::{
    delete_session, fork_session, list_sessions, rename_session, resume_turn, run_turn,
    run_turn_streaming, search_session, search_sessions, ApprovalMode, CancelToken,
    CompactionPolicy, HeadlessConfig, HeadlessError, OutputMode, RunStatus, TurnEvent, TurnOutcome,
};
use drust_llm::LlmProvider;
use drust_mcp::{McpHost, McpServerStatus, McpSettings, ServerState};
use drust_telemetry::UsageSummary;

/// 命令行参数总表：全局开关加一个子命令。
#[derive(Parser)]
#[command(
    name = "drust",
    version,
    about = "DeepRusting: a log-first coding agent",
    long_about = "Every turn is appended to a JSONL session log before the next step runs, so a run can always be replayed or resumed."
)]
struct Cli {
    /// 数据目录（默认取 $DRUST_HOME，否则 ~/.drust）。
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// 模型 id。
    #[arg(long, global = true, value_name = "MODEL")]
    model: Option<String>,
    /// wire 适配器：deepseek（OpenAI 兼容）、anthropic（Messages API）、openai。
    ///
    /// 默认取 $DRUST_PROVIDER，未设置时用 deepseek。
    #[arg(long, global = true, value_name = "KIND")]
    provider: Option<String>,
    /// OpenAI 兼容的 base URL。
    #[arg(long, global = true, value_name = "URL")]
    base_url: Option<String>,
    /// Bearer token。
    #[arg(long, global = true, value_name = "KEY")]
    api_key: Option<String>,
    /// 进度输出方式。
    #[arg(long, global = true, value_enum, default_value_t = Mode::Text)]
    mode: Mode,
    /// 打印诊断日志。
    #[arg(long, global = true)]
    verbose: bool,
    /// 估算 token 超过此值才把最老的消息摘要掉；0 表示关闭压缩。
    #[arg(long, global = true, value_name = "N", default_value_t = 6000)]
    compact_threshold: u64,
    /// 上下文尾部逐字保留的消息条数。
    #[arg(long, global = true, value_name = "N", default_value_t = 6)]
    compact_keep_recent: usize,
    /// 消息数低于此值时永不尝试压缩。
    #[arg(long, global = true, value_name = "N", default_value_t = 4)]
    compact_min_messages: usize,
    /// 把保留上下文瞄准到这个 token 数；不设则按条数裁剪。
    #[arg(long, global = true, value_name = "N")]
    compact_target: Option<u64>,
    /// 首轮结束后让模型给新会话起标题。
    #[arg(long, global = true)]
    auto_title: bool,
    /// 需要确认的工具如何处理。
    #[arg(long, global = true, value_enum, default_value_t = Approval::Allow)]
    approval: Approval,
    /// 不注册委派类工具。
    #[arg(long, global = true)]
    no_subagents: bool,
    /// 改用异步委派：以 spawn_agent / wait_agent / list_agents / send_message /
    /// interrupt_agent 取代阻塞式 subagent 工具。
    #[arg(long, global = true)]
    async_agents: bool,
    /// 不加载 <data-dir>/mcp.toml。
    #[arg(long, global = true)]
    no_mcp: bool,
    /// 从 preset 组装工具集，而不是用内置 registry。
    #[arg(long, global = true, value_name = "NAME")]
    preset: Option<String>,
    /// 用操作系统沙箱限制每一次工具调用。
    #[arg(long, global = true, value_enum, default_value_t = Sandbox::DangerFullAccess)]
    sandbox: Sandbox,
    /// 每个新 turn 都从 plan 模式开始：exit_plan_mode 之前只读。
    #[arg(long, global = true)]
    plan: bool,
    /// 模型设置 goal 之后的自动续跑轮数（0 关闭）。
    #[arg(long, global = true, value_name = "N", default_value_t = 1)]
    goal_rounds: u32,
    /// 每百万输入 token 的美元单价；覆盖内置价目表。
    #[arg(long, global = true, value_name = "USD")]
    price_in: Option<f64>,
    /// 每百万输出 token 的美元单价；覆盖内置价目表。
    #[arg(long, global = true, value_name = "USD")]
    price_out: Option<f64>,
    /// 不在每个 turn 前后记录工作区 git 快照。
    #[arg(long, global = true)]
    no_workspace_diff: bool,
    /// 换成 PTC 执行：模型只能调 run_code，程序里的工具调用再回灌给宿主
    /// （需要本机有 node）。
    #[arg(long, global = true)]
    ptc: bool,
    /// 要执行的子命令。
    #[command(subcommand)]
    command: Command,
}

/// 顶层子命令。
#[derive(Subcommand)]
enum Command {
    /// 跑一个 turn；不指定 --session 时新建会话。
    Run {
        /// 提示词；多个词按空格拼起来。
        #[arg(value_name = "PROMPT", num_args = 0..)]
        prompt: Vec<String>,
        /// 接着已有会话，而不是新开一个。
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// 继续 --session 里未完成的 run，不带新提示词。
        #[arg(long, requires = "session")]
        resume: bool,
        /// 本 turn 的 system prompt。
        #[arg(long, value_name = "TEXT")]
        system: Option<String>,
        /// 模型调用达到此数后停止。
        #[arg(long, value_name = "N")]
        max_steps: Option<u32>,
        /// token 用量达到此值后停止。
        #[arg(long, value_name = "N")]
        max_tokens: Option<u64>,
        /// 把这一轮的事件按 JSONL 逐行写到 stdout（含 subagent_progress），
        /// 最后再补一行 `type=turn` 的整轮汇总。
        #[arg(long)]
        stream: bool,
    },
    /// 列出编译进二进制的 preset。
    Presets,
    /// 把会话按某个 turn 边界复制成一个新会话。
    Fork {
        /// 从哪个会话 id 分叉。
        #[arg(value_name = "SESSION")]
        session: String,
        /// 分叉处的事件 seq；默认取最后一个完整 turn。
        #[arg(long, value_name = "SEQ")]
        at: Option<u64>,
        /// 输出 JSON，而不是裸 id。
        #[arg(long)]
        json: bool,
    },
    /// 列出记录下来的会话，最新的在前。
    Sessions {
        /// 输出 JSON，而不是表格。
        #[arg(long)]
        json: bool,
    },
    /// 删除一个会话日志。
    Delete {
        /// 要删除的会话 id。
        #[arg(value_name = "SESSION")]
        session: String,
        /// 输出 JSON，而不是一行文本。
        #[arg(long)]
        json: bool,
    },
    /// 重命名一个会话：追加一条标题事件，日志本身不改写。
    Rename {
        /// 要重命名的会话 id。
        #[arg(value_name = "SESSION")]
        session: String,
        /// 新标题；多个词按空格拼起来，超过 60 个字符按字符截断。
        #[arg(value_name = "TITLE", num_args = 1..)]
        title: Vec<String>,
        /// 输出 JSON，而不是一行文本。
        #[arg(long)]
        json: bool,
    },
    /// 聚合写在会话旁边的用量账本。
    Usage {
        /// 输出 JSON，而不是表格。
        #[arg(long)]
        json: bool,
    },
    /// 离线回放录制的模型回复，核对其是否符合预期。
    Eval {
        /// JSON 文件，内容是一个 case 数组。
        #[arg(long, value_name = "FILE")]
        cases: std::path::PathBuf,
        /// JSONL 文件，每行一条录制的回复。
        #[arg(long, value_name = "FILE")]
        recordings: std::path::PathBuf,
        /// 报告以 JSON 输出。
        #[arg(long)]
        json: bool,
    },
    /// 跨会话搜索消息文本。
    Search {
        /// 要搜的词；多个按空格拼起来。
        #[arg(value_name = "QUERY", num_args = 1..)]
        query: Vec<String>,
        /// 只搜一个会话。
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// 最多返回的命中数。
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// 输出 JSON，而不是表格。
        #[arg(long)]
        json: bool,
    },
    /// 查看或重启 mcp.toml 里配置的 MCP server。
    Mcp {
        /// MCP 子命令。
        #[command(subcommand)]
        command: McpCommand,
    },
}

/// `drust mcp` 的子命令。
#[derive(Subcommand)]
enum McpCommand {
    /// 列出每个已配置 server 的状态与工具数。
    Status {
        /// 输出 JSON，而不是表格。
        #[arg(long)]
        json: bool,
    },
    /// 重新拉起一个 server 并报告它的新状态。
    Restart {
        /// 配置里的 server 名。
        #[arg(value_name = "NAME")]
        name: String,
        /// 输出 JSON，而不是一行文本。
        #[arg(long)]
        json: bool,
    },
}

/// 进度输出方式。
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// 只输出 assistant 文本。
    Text,
    /// 每行一个 JSON 对象。
    Json,
    /// 不输出任何进度。
    Quiet,
}

/// 沙箱模式，取值与运行时的沙箱模式一一对应。
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Sandbox {
    /// 哪儿都能读，哪儿都不能写。
    ReadOnly,
    /// 哪儿都能读，只能写工作目录之下。
    WorkspaceWrite,
    /// 不做限制；这是默认值。
    DangerFullAccess,
}

/// 需要确认的工具的处置策略。
#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Approval {
    /// 执行需要确认的工具。
    Allow,
    /// 拒绝它们，并记一条失败结果。
    Deny,
}

/// 把 CLI 的 [`Mode`] 映射到运行时的输出模式（逐个变体一一对应）。
impl From<Mode> for OutputMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Text => OutputMode::Text,
            Mode::Json => OutputMode::Json,
            Mode::Quiet => OutputMode::Quiet,
        }
    }
}

/// 进程入口：verbose 时初始化 tracing，然后把 `run` 的错误打一行 `error: …` 并转成失败码。
#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    // 诊断日志只写 stderr：stdout 留给 assistant 文本和 JSON/表格输出。
    if cli.verbose {
        let filter = tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .init();
    }
    match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

/// 把 CLI 参数合并进 [`HeadlessConfig`] 并分派子命令。
///
/// 命令行上显式给出的值覆盖由环境变量推导出的配置（同名字段逐个覆盖）。
///
/// # Errors
/// 参数组合不合法（如 `--resume` 缺 `--session`）或子命令执行失败时返回 [`HeadlessError`]。
async fn run(cli: Cli) -> Result<ExitCode, HeadlessError> {
    let mut config = HeadlessConfig::from_env()?;
    if let Some(dir) = cli.data_dir {
        config.data_dir = dir;
    }
    if let Some(model) = cli.model {
        config.model = model;
    }
    if let Some(kind) = cli.provider {
        config.provider = kind;
    }
    if let Some(url) = cli.base_url {
        config.base_url = Some(url);
    }
    if let Some(key) = cli.api_key {
        config.api_key = Some(key);
    }
    config.mode = cli.mode.into();
    config.auto_title = cli.auto_title;
    config.approval = match cli.approval {
        Approval::Allow => ApprovalMode::Allow,
        Approval::Deny => ApprovalMode::Deny,
    };
    config.subagents = !cli.no_subagents;
    config.async_agents = cli.async_agents;
    config.mcp = !cli.no_mcp;
    config.preset = cli.preset.clone();
    config.sandbox = match cli.sandbox {
        Sandbox::ReadOnly => drust_headless::SandboxMode::ReadOnly,
        Sandbox::WorkspaceWrite => drust_headless::SandboxMode::WorkspaceWrite {
            root: std::env::current_dir()?,
        },
        Sandbox::DangerFullAccess => drust_headless::SandboxMode::DangerFullAccess,
    };
    config.plan_mode = cli.plan;
    config.goal_rounds = cli.goal_rounds;
    config.price_input = cli.price_in;
    config.price_output = cli.price_out;
    config.workspace_diff = !cli.no_workspace_diff;
    config.ptc = cli.ptc;
    config.compaction = Some(CompactionPolicy {
        threshold_tokens: cli.compact_threshold,
        keep_recent: cli.compact_keep_recent,
        min_messages: cli.compact_min_messages,
        target_tokens: cli.compact_target,
    });

    match cli.command {
        Command::Run {
            prompt,
            session,
            resume,
            system,
            max_steps,
            max_tokens,
            stream,
        } => {
            if let Some(system) = system {
                config.system = Some(system);
            }
            config.limits.max_steps = max_steps;
            config.limits.max_tokens = max_tokens;
            let prompt = prompt.join(" ");
            // 续跑没有模型流可放，混着 --stream 只会让两种输出格式打架，直接拒。
            if resume && stream {
                return Err(HeadlessError::BadUsage(
                    "--resume cannot be combined with --stream".to_string(),
                ));
            }
            // --resume 续跑的是已存在的 run，语义上不接收新提示词；带了就按用法错误拒掉。
            if resume {
                if !prompt.trim().is_empty() {
                    return Err(HeadlessError::BadUsage(
                        "a resumed run does not accept a new prompt".to_string(),
                    ));
                }
                let session = session.ok_or_else(|| {
                    HeadlessError::BadUsage("--resume needs --session <ID>".to_string())
                })?;
                let outcome = resume_turn(&config, &session).await?;
                return Ok(report(&config, &outcome));
            }
            if stream {
                return stream_turn(&config, &prompt, session.as_deref()).await;
            }
            let outcome = run_turn(&config, &prompt, session.as_deref()).await?;
            Ok(report(&config, &outcome))
        }
        Command::Presets => {
            for name in drust_presets::builtin_names() {
                println!("{name}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Fork { session, at, json } => {
            let id = fork_session(&config.data_dir, &session, at)?;
            if json || cli.mode == Mode::Json {
                let payload = serde_json::json!({ "from": session, "at": at, "session": id });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
                );
            } else {
                // stdout 只放新会话 id（方便 $(drust fork …) 取值），补充信息走 stderr。
                println!("{id}");
                eprintln!("forked {session} at {at:?} into {id}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Sessions { json } => {
            let json = json || cli.mode == Mode::Json;
            let sessions = list_sessions(&config.data_dir)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&sessions).unwrap_or_else(|_| "[]".to_string())
                );
                return Ok(ExitCode::SUCCESS);
            }
            for session in sessions {
                // 还没有标题时（首轮未结束或关了 auto_title）退回 cwd，保证每行都有可读标识。
                let title = session.title.clone().unwrap_or_else(|| session.cwd.clone());
                println!(
                    "{}  messages={:<3} seq={:<4} {}",
                    session.id, session.messages, session.last_seq, title
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Delete { session, json } => {
            delete_session(&config.data_dir, &session)?;
            if json || cli.mode == Mode::Json {
                let payload = serde_json::json!({ "session": session, "deleted": true });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("deleted {session}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Rename {
            session,
            title,
            json,
        } => {
            let title = title.join(" ");
            let row = rename_session(&config.data_dir, &session, &title)?;
            // 标题事件已经落盘，这里以读回来的值为准（它经过了 trim 与截断）。
            let title = row.title.unwrap_or(title);
            if json || cli.mode == Mode::Json {
                let payload = serde_json::json!({ "session": session, "title": title });
                println!(
                    "{}",
                    serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
                );
            } else {
                println!("renamed {session} -> {title}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Command::Usage { json } => {
            let json = json || cli.mode == Mode::Json;
            let summary = drust_telemetry::summarize(&config.data_dir)
                .map_err(|err| HeadlessError::BadUsage(err.to_string()))?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&summary).unwrap_or_else(|_| "{}".to_string())
                );
                return Ok(ExitCode::SUCCESS);
            }
            print_usage(&summary);
            Ok(ExitCode::SUCCESS)
        }
        Command::Eval {
            cases,
            recordings,
            json,
        } => {
            let json = json || cli.mode == Mode::Json;
            let cases_text = std::fs::read_to_string(&cases).map_err(|err| {
                HeadlessError::BadUsage(format!("could not read {}: {err}", cases.display()))
            })?;
            let cases: Vec<drust_eval::Case> =
                serde_json::from_str(&cases_text).map_err(|err| {
                    HeadlessError::BadUsage(format!(
                        "{} is not a case list: {err}",
                        cases.display()
                    ))
                })?;
            let recordings_text = std::fs::read_to_string(&recordings).map_err(|err| {
                HeadlessError::BadUsage(format!("could not read {}: {err}", recordings.display()))
            })?;
            drust_eval::ReplayProvider::from_jsonl_str(&recordings_text)
                .map_err(|err| HeadlessError::BadUsage(format!("bad recordings: {err}")))?;
            // 评测是离线回放：经预设工具行构建工具表，不再走 tools-builtin 的硬编码回退。
            let preset = config.preset.as_deref().unwrap_or("standard");
            let tools =
                drust_presets::tool_registry(Some(&config.data_dir), preset).map_err(|err| {
                    HeadlessError::Preset(format!("could not build the evaluation tools: {err}"))
                })?;
            // 录制文件上面已校验过；这里按 case 重新构造 provider，让每个 case 都从回放
            // 开头开始，不共享回放进度。
            let report = drust_eval::run_suite(
                &cases,
                || {
                    Arc::new(
                        drust_eval::ReplayProvider::from_jsonl_str(&recordings_text)
                            .expect("recordings were validated before the suite ran"),
                    ) as Arc<dyn LlmProvider>
                },
                tools,
            )
            .await;
            if json {
                println!(
                    "{}",
                    report.to_json_pretty().unwrap_or_else(|_| "{}".into())
                );
            } else {
                for outcome in &report.cases {
                    println!(
                        "{}  {}  steps={} tools={} tokens={}/{}",
                        if outcome.passed { "ok  " } else { "FAIL" },
                        outcome.name,
                        outcome.steps,
                        outcome.tool_calls,
                        outcome.input_tokens,
                        outcome.output_tokens
                    );
                    for failure in &outcome.failures {
                        println!("      {failure}");
                    }
                }
                eprintln!("{}/{} case(s) passed", report.passed, report.total);
            }
            // 有 case 失败就让退出码非 0，CI 可直接据此判定。
            Ok(if report.failed == 0 {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Command::Search {
            query,
            session,
            limit,
            json,
        } => {
            let json = json || cli.mode == Mode::Json;
            let query = query.join(" ");
            let results = match session {
                Some(id) => search_session(&config.data_dir, &id, &query, limit)?,
                None => search_sessions(&config.data_dir, &query, limit)?,
            };
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&results).unwrap_or_else(|_| "{}".to_string())
                );
                return Ok(ExitCode::SUCCESS);
            }
            for hit in &results.hits {
                println!("{}  seq={}  {}", hit.session_id, hit.seq, hit.role);
                if let Some(title) = &hit.title {
                    println!("  {title}");
                }
                println!("  {}", hit.snippet);
            }
            // 命中明细走 stdout，汇总行走 stderr，管道消费时不会混进结果。
            eprintln!(
                "{} hit(s) in {} session(s){}",
                results.hits.len(),
                results.sessions_matched,
                if results.truncated { ", truncated" } else { "" }
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Mcp { command } => {
            // 管理面是进程外的：`drust mcp` 不装配 runtime、不建会话，只按 mcp.toml
            // 临时起一个 host 打印状态或做一次重启。运行中的会话由 `runtime-mcp`
            // 插件持有自己的 McpHost（McpService），进程退出后两者不共享状态；这里
            // 保留直接读配置起 host，语义与 McpRuntime::start/restart 一致。
            let path = config.data_dir.join("mcp.toml");
            match command {
                McpCommand::Status { json } => {
                    let json = json || cli.mode == Mode::Json;
                    let Some(settings) = read_mcp_settings(&path)? else {
                        // mcp.toml 不存在是正常情况：JSON 模式同样给出空 servers，
                        // 保持输出形状稳定，脚本不必区分两种形态。
                        if json {
                            let payload = serde_json::json!({"mcp_toml": false, "servers": []});
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&payload)
                                    .unwrap_or_else(|_| "{}".into())
                            );
                        } else {
                            println!("no mcp.toml");
                        }
                        return Ok(ExitCode::SUCCESS);
                    };
                    let host = McpHost::start(&settings, settings.startup_policy()).await;
                    let status = host.status();
                    if json {
                        let servers: Vec<serde_json::Value> =
                            status.iter().map(mcp_status_json).collect();
                        let payload = serde_json::json!({"mcp_toml": true, "servers": servers});
                        println!(
                            "{}",
                            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".into())
                        );
                    } else {
                        for server in &status {
                            println!("{}", mcp_status_line(server));
                        }
                        eprintln!("{} mcp server(s) from {}", status.len(), path.display());
                    }
                    Ok(ExitCode::SUCCESS)
                }
                McpCommand::Restart { name, json } => {
                    let json = json || cli.mode == Mode::Json;
                    let Some(settings) = read_mcp_settings(&path)? else {
                        return Err(HeadlessError::BadUsage(format!(
                            "no mcp.toml in {}; nothing to restart",
                            config.data_dir.display()
                        )));
                    };
                    if !settings.servers.iter().any(|server| server.name == name) {
                        let known: Vec<&str> = settings
                            .servers
                            .iter()
                            .map(|server| server.name.as_str())
                            .collect();
                        let hint = if known.is_empty() {
                            "mcp.toml has no servers".to_string()
                        } else {
                            format!("configured: {}", known.join(", "))
                        };
                        return Err(HeadlessError::BadUsage(format!(
                            "unknown mcp server {name:?}; {hint}"
                        )));
                    }
                    // 独立进程里没有前一个 host，restart 等价于重新 start 这一个。
                    let host = McpHost::start(&settings, settings.startup_policy()).await;
                    let restart = host.restart(&name).await;
                    if let Some(status) =
                        host.status().into_iter().find(|server| server.name == name)
                    {
                        if json {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&mcp_status_json(&status))
                                    .unwrap_or_else(|_| "{}".into())
                            );
                        } else {
                            println!("{}", mcp_status_line(&status));
                        }
                    }
                    restart.map_err(|error| {
                        HeadlessError::BadUsage(format!(
                            "mcp server {name:?} failed to restart: {error}"
                        ))
                    })?;
                    Ok(ExitCode::SUCCESS)
                }
            }
        }
    }
}

/// 从数据目录读 mcp.toml；`Ok(None)` 表示文件不存在（这不是错误）。
///
/// # Errors
/// 文件存在但读不出来或解析失败时返回 [`HeadlessError::BadUsage`]。
fn read_mcp_settings(path: &std::path::Path) -> Result<Option<McpSettings>, HeadlessError> {
    if !path.exists() {
        return Ok(None);
    }
    let text = std::fs::read_to_string(path).map_err(|error| {
        HeadlessError::BadUsage(format!("could not read {}: {error}", path.display()))
    })?;
    McpSettings::parse(&text)
        .map(Some)
        .map_err(|error| HeadlessError::BadUsage(format!("{}: {error}", path.display())))
}

/// 把 [`ServerState`] 映射成稳定的字符串，供表格与 JSON 两种输出共用。
fn mcp_state_name(state: &ServerState) -> &'static str {
    match state {
        ServerState::Starting => "starting",
        ServerState::Ready => "ready",
        ServerState::Failed { .. } => "failed",
    }
}

/// 一行表格：名字、状态、工具数、启动时间；失败时再补原因和录到的 stderr 尾巴。
fn mcp_status_line(status: &McpServerStatus) -> String {
    let mut line = format!(
        "{}  {}  tools={}  started_at={}",
        status.name,
        mcp_state_name(&status.state),
        status.tool_count,
        status.started_at
    );
    if let ServerState::Failed {
        reason,
        stderr_tail,
    } = &status.state
    {
        line.push_str(&format!("  reason={reason}"));
        let tail = stderr_tail.trim();
        if !tail.is_empty() {
            line.push_str(&format!("  stderr_tail={tail}"));
        }
    }
    line
}

/// 把 server 状态转成 JSON；failed 时带上 reason 与 stderr_tail。
///
/// # Invariants
/// 字段名就是 `drust mcp status --json` 的输出契约，不要随意改名。
fn mcp_status_json(status: &McpServerStatus) -> serde_json::Value {
    let (state, reason, stderr_tail) = match &status.state {
        ServerState::Starting => ("starting", None, None),
        ServerState::Ready => ("ready", None, None),
        ServerState::Failed {
            reason,
            stderr_tail,
        } => ("failed", Some(reason.clone()), Some(stderr_tail.clone())),
    };
    serde_json::json!({
        "name": status.name,
        "state": state,
        "tool_count": status.tool_count,
        "started_at": status.started_at,
        "last_error_at": status.last_error_at,
        "reason": reason,
        "stderr_tail": stderr_tail,
    })
}

/// 把用量汇总按“总量 / 最近 14 天 / 按模型 / 按会话”四段打印成人类可读的表格。
fn print_usage(summary: &UsageSummary) {
    let totals = &summary.totals;
    println!(
        "runs={} input={} output={} cost=${:.4}",
        totals.runs, totals.input_tokens, totals.output_tokens, totals.cost_usd
    );
    if !summary.by_day.is_empty() {
        println!();
        // by_day 按日期升序存放，倒序后只取最近 14 天。
        for day in summary.by_day.iter().rev().take(14) {
            println!(
                "{}  runs={:<3} input={:<8} output={:<7} cost=${:.4}",
                day.date, day.runs, day.input_tokens, day.output_tokens, day.cost_usd
            );
        }
    }
    if !summary.by_model.is_empty() {
        println!();
        for model in &summary.by_model {
            println!(
                "{}/{}  runs={:<3} tokens={}",
                model.provider,
                model.model,
                model.runs,
                model.input_tokens + model.output_tokens
            );
        }
    }
    if !summary.by_session.is_empty() {
        println!();
        // 会话表只列前 10 个，避免输出过长。
        for session in summary.by_session.iter().take(10) {
            println!(
                "{}  runs={:<3} tokens={}",
                session.session_id,
                session.runs,
                session.input_tokens + session.output_tokens
            );
        }
    }
    if summary.skipped_lines > 0 {
        eprintln!("{} unreadable usage line(s) skipped", summary.skipped_lines);
    }
}

/// 流式跑一轮：每个 [`TurnEvent`] 序列化成一行 JSON 写到 stdout，最后一行是整轮汇总。
///
/// 事件行与汇总行都是 JSON，脚本可以直接 `drust run --stream | jq`；顺序稳定在
/// 汇总行之前，因为只有 `run_turn_streaming` 返回、通道关闭之后才打印汇总。
///
/// # Errors
/// 配置非法、provider 装配失败或 loop 失败时返回错误；被取消不算错误，只体现在
/// 汇总行与退出码上。
async fn stream_turn(
    config: &HeadlessConfig,
    prompt: &str,
    session: Option<&str>,
) -> Result<ExitCode, HeadlessError> {
    // 单独一个打印任务，主流程专心跑 agent：stdout 快慢不该卡住模型流。
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<TurnEvent>();
    let printer = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match serde_json::to_string(&event) {
                Ok(line) => println!("{line}"),
                // 事件序列化理论上不会失败；真失败也只丢这一行，不能让整轮因此失败。
                Err(err) => eprintln!("error: cannot serialize a stream event: {err}"),
            }
        }
    });
    let outcome = run_turn_streaming(config, prompt, session, tx, CancelToken::new()).await;
    // run_turn_streaming 返回时通道已关闭；等打印机排空，保证 turn_finished 与
    // 汇总行是 stdout 的最后两行，不会被乱序插队。
    let _ = printer.await;
    let outcome = outcome?;
    // 汇总行固定 type=turn，与普通 JSON 模式的输出结构一致。
    println!("{}", outcome.to_json());
    if outcome.status == RunStatus::Completed {
        Ok(ExitCode::SUCCESS)
    } else {
        Ok(ExitCode::FAILURE)
    }
}

/// 按输出模式打印 turn 结果，并把 turn 状态折算成进程退出码。
fn report(config: &HeadlessConfig, outcome: &TurnOutcome) -> ExitCode {
    match config.mode {
        OutputMode::Text => {
            println!();
            // 文本模式下 stdout 只留 assistant 文本，摘要一律走 stderr。
            eprintln!("{}", outcome.summary());
        }
        OutputMode::Json => {
            println!("{}", outcome.to_json());
        }
        OutputMode::Quiet => {}
    }
    if outcome.status == RunStatus::Completed {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
