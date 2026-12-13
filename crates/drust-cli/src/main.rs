//! The `drust` binary: a headless, log-first coding agent.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use clap::{Parser, Subcommand, ValueEnum};

use drust_headless::{
    fork_session, list_sessions, resume_turn, run_turn, search_session, search_sessions,
    ApprovalMode, CompactionPolicy, HeadlessConfig, HeadlessError, OutputMode, RunStatus,
    TurnOutcome,
};
use drust_llm::LlmProvider;
use drust_mcp::{McpHost, McpServerStatus, McpSettings, ServerState};
use drust_telemetry::UsageSummary;

#[derive(Parser)]
#[command(
    name = "drust",
    version,
    about = "DeepRusting: a log-first coding agent",
    long_about = "Every turn is appended to a JSONL session log before the next step runs, so a run can always be replayed or resumed."
)]
struct Cli {
    /// Data directory (defaults to $DRUST_HOME or ~/.drust).
    #[arg(long, global = true, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Model id.
    #[arg(long, global = true, value_name = "MODEL")]
    model: Option<String>,
    /// Wire adapter: deepseek (OpenAI-compatible), anthropic (Messages API), openai.
    ///
    /// Defaults to $DRUST_PROVIDER, or deepseek when that is unset.
    #[arg(long, global = true, value_name = "KIND")]
    provider: Option<String>,
    /// OpenAI-compatible base URL.
    #[arg(long, global = true, value_name = "URL")]
    base_url: Option<String>,
    /// Bearer token.
    #[arg(long, global = true, value_name = "KEY")]
    api_key: Option<String>,
    /// How to print progress.
    #[arg(long, global = true, value_enum, default_value_t = Mode::Text)]
    mode: Mode,
    /// Print diagnostics.
    #[arg(long, global = true)]
    verbose: bool,
    /// Estimated tokens before the oldest messages are summarised; 0 disables it.
    #[arg(long, global = true, value_name = "N", default_value_t = 6000)]
    compact_threshold: u64,
    /// Messages kept verbatim at the tail of the context.
    #[arg(long, global = true, value_name = "N", default_value_t = 6)]
    compact_keep_recent: usize,
    /// Message count below which compaction is never attempted.
    #[arg(long, global = true, value_name = "N", default_value_t = 4)]
    compact_min_messages: usize,
    /// Aim the retained context at this many tokens; unset keeps the count-based cut.
    #[arg(long, global = true, value_name = "N")]
    compact_target: Option<u64>,
    /// Let the model name a new session once its first turn ends.
    #[arg(long, global = true)]
    auto_title: bool,
    /// How tools that want confirmation are treated.
    #[arg(long, global = true, value_enum, default_value_t = Approval::Allow)]
    approval: Approval,
    /// Do not register the delegation tools.
    #[arg(long, global = true)]
    no_subagents: bool,
    /// Delegate asynchronously: spawn_agent / wait_agent / list_agents /
    /// send_message / interrupt_agent instead of the blocking subagent tool.
    #[arg(long, global = true)]
    async_agents: bool,
    /// Do not load <data-dir>/mcp.toml.
    #[arg(long, global = true)]
    no_mcp: bool,
    /// Assemble the tool set from a preset instead of the built-in registry.
    #[arg(long, global = true, value_name = "NAME")]
    preset: Option<String>,
    /// Confine every tool call with the OS sandbox.
    #[arg(long, global = true, value_enum, default_value_t = Sandbox::DangerFullAccess)]
    sandbox: Sandbox,
    /// Start every new turn in plan mode: read-only until exit_plan_mode.
    #[arg(long, global = true)]
    plan: bool,
    /// Automatic continuation rounds after the model sets a goal (0 disables).
    #[arg(long, global = true, value_name = "N", default_value_t = 1)]
    goal_rounds: u32,
    /// USD per million input tokens; overrides the built-in price table.
    #[arg(long, global = true, value_name = "USD")]
    price_in: Option<f64>,
    /// USD per million output tokens; overrides the built-in price table.
    #[arg(long, global = true, value_name = "USD")]
    price_out: Option<f64>,
    /// Do not record a git snapshot of the working tree around each turn.
    #[arg(long, global = true)]
    no_workspace_diff: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Run one turn, creating a session unless --session names one.
    Run {
        /// Prompt words; joined with spaces.
        #[arg(value_name = "PROMPT", num_args = 0..)]
        prompt: Vec<String>,
        /// Continue an existing session instead of starting one.
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Continue the unfinished run of --session, with no new prompt.
        #[arg(long, requires = "session")]
        resume: bool,
        /// System prompt for this turn.
        #[arg(long, value_name = "TEXT")]
        system: Option<String>,
        /// Stop after this many model calls.
        #[arg(long, value_name = "N")]
        max_steps: Option<u32>,
        /// Stop after this many tokens.
        #[arg(long, value_name = "N")]
        max_tokens: Option<u64>,
    },
    /// List the presets compiled into the binary.
    Presets,
    /// Copy a session up to a turn boundary into a new session.
    Fork {
        /// Session id to branch from.
        #[arg(value_name = "SESSION")]
        session: String,
        /// Event seq to branch at; defaults to the last complete turn.
        #[arg(long, value_name = "SEQ")]
        at: Option<u64>,
        /// Emit JSON instead of a bare id.
        #[arg(long)]
        json: bool,
    },
    /// List recorded sessions, newest first.
    Sessions {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Aggregate the usage ledger written next to the sessions.
    Usage {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Replay recorded model replies against expectations, offline.
    Eval {
        /// JSON file holding an array of cases.
        #[arg(long, value_name = "FILE")]
        cases: std::path::PathBuf,
        /// JSONL file holding one recorded reply per line.
        #[arg(long, value_name = "FILE")]
        recordings: std::path::PathBuf,
        /// Emit the report as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Search message text across sessions.
    Search {
        /// Words to look for; joined with spaces.
        #[arg(value_name = "QUERY", num_args = 1..)]
        query: Vec<String>,
        /// Limit the search to one session.
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Maximum number of hits.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Inspect or restart the MCP servers configured in mcp.toml.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
}

#[derive(Subcommand)]
enum McpCommand {
    /// Show every configured server with its state and tool count.
    Status {
        /// Emit JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Start one server again and report its new state.
    Restart {
        /// Configured server name.
        #[arg(value_name = "NAME")]
        name: String,
        /// Emit JSON instead of a line.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Mode {
    /// Assistant text only.
    Text,
    /// One JSON object per line.
    Json,
    /// No progress output.
    Quiet,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Sandbox {
    /// Read anywhere, write nowhere.
    ReadOnly,
    /// Read anywhere, write only below the working directory.
    WorkspaceWrite,
    /// No confinement; the default.
    DangerFullAccess,
}

#[derive(Copy, Clone, PartialEq, Eq, ValueEnum)]
enum Approval {
    /// Run tools that want confirmation.
    Allow,
    /// Refuse them and record a failed result.
    Deny,
}

impl From<Mode> for OutputMode {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Text => OutputMode::Text,
            Mode::Json => OutputMode::Json,
            Mode::Quiet => OutputMode::Quiet,
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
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
        } => {
            if let Some(system) = system {
                config.system = Some(system);
            }
            config.limits.max_steps = max_steps;
            config.limits.max_tokens = max_tokens;
            let prompt = prompt.join(" ");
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
                let title = session.title.clone().unwrap_or_else(|| session.cwd.clone());
                println!(
                    "{}  messages={:<3} seq={:<4} {}",
                    session.id, session.messages, session.last_seq, title
                );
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
            let report = drust_eval::run_suite(
                &cases,
                || {
                    Arc::new(
                        drust_eval::ReplayProvider::from_jsonl_str(&recordings_text)
                            .expect("recordings were validated before the suite ran"),
                    ) as Arc<dyn LlmProvider>
                },
                drust_tools_builtin::builtin_registry().map_err(|err| {
                    HeadlessError::BadUsage(format!("could not build the built-in tools: {err}"))
                })?,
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
            eprintln!(
                "{} hit(s) in {} session(s){}",
                results.hits.len(),
                results.sessions_matched,
                if results.truncated { ", truncated" } else { "" }
            );
            Ok(ExitCode::SUCCESS)
        }
        Command::Mcp { command } => {
            // 管理面是进程外的：直接读 mcp.toml、起 host、打印状态，不建会话。
            let path = config.data_dir.join("mcp.toml");
            match command {
                McpCommand::Status { json } => {
                    let json = json || cli.mode == Mode::Json;
                    let Some(settings) = read_mcp_settings(&path)? else {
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

/// Read mcp.toml from the data dir; None means the file does not exist.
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

fn mcp_state_name(state: &ServerState) -> &'static str {
    match state {
        ServerState::Starting => "starting",
        ServerState::Ready => "ready",
        ServerState::Failed { .. } => "failed",
    }
}

/// One table row: name, state, tool count and start time; failures add the reason
/// and the captured stderr tail.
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

fn print_usage(summary: &UsageSummary) {
    let totals = &summary.totals;
    println!(
        "runs={} input={} output={} cost=${:.4}",
        totals.runs, totals.input_tokens, totals.output_tokens, totals.cost_usd
    );
    if !summary.by_day.is_empty() {
        println!();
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

fn report(config: &HeadlessConfig, outcome: &TurnOutcome) -> ExitCode {
    match config.mode {
        OutputMode::Text => {
            println!();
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
