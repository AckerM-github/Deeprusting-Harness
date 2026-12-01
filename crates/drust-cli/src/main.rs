//! The `drust` binary: a headless, log-first coding agent.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};

use drust_headless::{
    list_sessions, resume_turn, run_turn, CompactionPolicy, HeadlessConfig, HeadlessError,
    OutputMode, RunStatus, TurnOutcome,
};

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
    /// List recorded sessions, newest first.
    Sessions {
        /// Emit JSON instead of a table.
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
    if let Some(url) = cli.base_url {
        config.base_url = Some(url);
    }
    if let Some(key) = cli.api_key {
        config.api_key = Some(key);
    }
    config.mode = cli.mode.into();
    config.compaction = Some(CompactionPolicy {
        threshold_tokens: cli.compact_threshold,
        keep_recent: cli.compact_keep_recent,
        min_messages: cli.compact_min_messages,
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
        Command::Sessions { json } => {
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
