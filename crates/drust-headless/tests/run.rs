//! Headless turns driven end to end against a scripted OpenAI-compatible server.
//!
//! These tests exercise the real path: HTTP streaming, the loop, the session
//! log, the fold, and the telemetry files. The only thing faked is the model.

use std::path::Path;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use drust_agent::{AgentError, BudgetLimits};
use drust_headless::{
    list_sessions, resume_turn, run_turn, run_turn_streaming, CancelToken, HeadlessConfig,
    HeadlessError, OutputMode, TurnEvent,
};

/// One canned streaming reply: a text delta, then a usage-bearing stop chunk.
const HELLO_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

/// One canned streaming reply in the Anthropic Messages wire shape: the start
/// frame carries the input usage, the delta frame carries the text, and the
/// finish frames carry the stop reason and the output usage.
const ANTHROPIC_BODY: &str = concat!(
    "event: message_start\n",
    "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"stop_reason\":null,\"stop_sequence\":null,\"usage\":{\"input_tokens\":7,\"output_tokens\":1}}}\n\n",
    "event: content_block_start\n",
    "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
    "event: content_block_delta\n",
    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"hi from anthropic\"}}\n\n",
    "event: content_block_stop\n",
    "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
    "event: message_delta\n",
    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":3}}\n\n",
    "event: message_stop\n",
    "data: {\"type\":\"message_stop\"}\n\n"
);

struct FakeServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    /// Serve `body` as an SSE response to every request, recording each one.
    async fn start(body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                if let Some(request) = read_request(&mut socket).await {
                    recorded.lock().await.push(request);
                }
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
            }
        });
        Self {
            base_url: format!("http://{address}/v1"),
            requests,
        }
    }

    async fn request_bodies(&self) -> Vec<String> {
        self.requests.lock().await.clone()
    }
}

/// Read one HTTP request completely so the client is never writing into a
/// half-closed socket.
async fn read_request(socket: &mut tokio::net::TcpStream) -> Option<String> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        let read = socket.read(&mut chunk).await.ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
        let text = String::from_utf8_lossy(&buffer).to_string();
        if let Some(head_end) = text.find("\r\n\r\n") {
            let length = content_length(&text[..head_end]).unwrap_or(0);
            let body_start = head_end + 4;
            if buffer.len() >= body_start + length {
                return Some(text);
            }
        }
    }
}

fn content_length(head: &str) -> Option<usize> {
    head.lines()
        .find_map(|line| line.strip_prefix("Content-Length: "))
        .and_then(|value| value.trim().parse().ok())
}

fn config(root: &Path, base_url: &str) -> HeadlessConfig {
    HeadlessConfig {
        data_dir: root.to_path_buf(),
        provider: "deepseek".to_string(),
        model: "test-model".to_string(),
        base_url: Some(base_url.to_string()),
        api_key: Some("test-key".to_string()),
        system: Some("be brief".to_string()),
        limits: BudgetLimits::default(),
        mode: OutputMode::Quiet,
        compaction: None,
        auto_title: false,
        approval: drust_headless::ApprovalMode::Allow,
        subagents: true,
        async_agents: false,
        plan_mode: false,
        goal_rounds: 1,
        price_input: None,
        price_output: None,
        mcp: true,
        preset: None,
        approver: None,
        asker: None,
        sandbox: drust_headless::SandboxMode::DangerFullAccess,
        workspace_diff: false,
    }
}

fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("read file")
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn a_turn_writes_the_log_the_trace_and_the_usage_ledger() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    let outcome = run_turn(&config, "say hello", None).await.expect("turn");
    assert_eq!(outcome.text, "hello world");
    assert_eq!(outcome.steps, 1);
    assert_eq!(outcome.tool_calls, 0);
    assert_eq!(outcome.input_tokens, 5);
    assert_eq!(outcome.output_tokens, 2);

    let session = Path::new(&outcome.session_path);
    assert!(session.exists(), "session log written");
    let lines = read_lines(session);
    assert!(lines[0].contains("\"type\":\"session\""));
    assert_eq!(lines.len(), 12, "header plus eleven events: {lines:#?}");
    assert!(lines[1].contains("\"type\":\"model.selected\""));
    assert!(lines[1].contains("\"provider\":\"deepseek\""));
    assert!(lines[11].contains("\"type\":\"run.finished\""));

    let trace = dir
        .path()
        .join("traces")
        .join(format!("{}.jsonl", outcome.run_id));
    let trace_lines = read_lines(&trace);
    let kinds: Vec<String> = trace_lines
        .iter()
        .map(|line| {
            serde_json::from_str::<serde_json::Value>(line).expect("trace json")["kind"]
                .as_str()
                .expect("kind")
                .to_string()
        })
        .collect();
    assert_eq!(kinds, vec!["run_started", "model_call", "run_finished"]);
    assert!(
        !trace_lines[1].contains("say hello"),
        "trace holds no prompt text"
    );

    let usage = read_lines(&dir.path().join("usage").join("usage.jsonl"));
    assert_eq!(usage.len(), 1);
    let record: serde_json::Value = serde_json::from_str(&usage[0]).expect("usage json");
    assert_eq!(record["input_tokens"], 5);
    assert_eq!(record["output_tokens"], 2);
    assert_eq!(record["model"], "test-model");

    let bodies = server.request_bodies().await;
    assert_eq!(bodies.len(), 1);
    assert!(bodies[0].contains("\"stream\":true"));
    assert!(bodies[0].contains("say hello"));
    assert!(bodies[0].contains("be brief"));
}

#[tokio::test]
async fn a_named_session_accumulates_turns_in_one_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    let first = run_turn(&config, "first", None).await.expect("first turn");
    let second = run_turn(&config, "second", Some(&first.session_id))
        .await
        .expect("second turn");
    assert_eq!(second.session_id, first.session_id);
    assert_eq!(second.session_path, first.session_path);

    let lines = read_lines(Path::new(&first.session_path));
    assert_eq!(
        lines.len(),
        22,
        "header plus eleven events, then ten per later turn"
    );
    let sessions = list_sessions(&config.data_dir).expect("list");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].messages, 4);
}

#[tokio::test]
async fn resuming_a_finished_session_is_refused_without_writing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);
    let outcome = run_turn(&config, "one turn", None).await.expect("turn");
    let before = read_lines(Path::new(&outcome.session_path));

    let error = resume_turn(&config, &outcome.session_id)
        .await
        .expect_err("nothing to resume");
    match error {
        HeadlessError::Agent(AgentError::NothingToResume) => {}
        other => panic!("unexpected error: {other}"),
    }
    assert_eq!(read_lines(Path::new(&outcome.session_path)), before);
}

#[tokio::test]
async fn an_empty_prompt_never_reaches_the_provider() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);
    let error = run_turn(&config, "   ", None).await.expect_err("empty");
    assert!(matches!(error, HeadlessError::BadUsage(_)));
    assert!(server.request_bodies().await.is_empty());
}

#[tokio::test]
async fn a_config_without_an_endpoint_is_rejected_before_any_file() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = config(dir.path(), "http://127.0.0.1:1/v1");
    config.base_url = None;
    config.api_key = None;
    let error = run_turn(&config, "hello", None)
        .await
        .expect_err("no endpoint");
    assert!(matches!(error, HeadlessError::Provider(_)));
    assert!(!dir.path().join("sessions").exists());
}
#[tokio::test]
async fn a_stream_reports_a_turn_in_order_and_ends_with_the_reason() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let outcome = run_turn_streaming(&config, "say hello", None, tx, CancelToken::new())
        .await
        .expect("turn");

    let mut events = Vec::new();
    while let Ok(event) = rx.try_recv() {
        events.push(event);
    }
    assert!(!events.is_empty(), "the stream reported something");

    match &events[0] {
        TurnEvent::TurnStarted { session_id, run_id } => {
            assert_eq!(session_id, &outcome.session_id);
            assert_eq!(run_id, &outcome.run_id);
        }
        other => panic!("first event should be turn_started, got {other:?}"),
    }

    let deltas: String = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(deltas, "hello world");

    let messages: Vec<&str> = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::AssistantMessage { message } => Some(message.text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(messages, vec!["hello world".to_string()].as_slice());

    let usage: Vec<(u64, u64)> = events
        .iter()
        .filter_map(|event| match event {
            TurnEvent::Usage {
                input_tokens,
                output_tokens,
            } => Some((*input_tokens, *output_tokens)),
            _ => None,
        })
        .collect();
    assert_eq!(usage, vec![(5, 2)]);

    match events.last().expect("a last event") {
        TurnEvent::TurnFinished {
            status,
            final_text,
            reason,
        } => {
            assert_eq!(status, "completed");
            assert_eq!(final_text, "hello world");
            assert!(matches!(reason, drust_headless::UiTurnReason::Completed));
        }
        other => panic!("last event should be turn_finished, got {other:?}"),
    }

    // The wire shape the window switches on.
    let json = serde_json::to_value(events.last().expect("last")).expect("json");
    assert_eq!(json["type"], "turn_finished");
    assert_eq!(json["status"], "completed");
    assert_eq!(json["finalText"], "hello world");
    assert_eq!(json["reason"]["kind"], "completed");

    let started = serde_json::to_value(&events[0]).expect("json");
    assert_eq!(started["type"], "turn_started");
    assert!(started["sessionId"].is_string());
    assert!(started["runId"].is_string());
}
/// Children are real logs, but they belong to the delegation tree, not the
/// sidebar: `list_sessions` must hide sessions whose origin is `subagent`.
#[test]
fn subagent_sessions_stay_out_of_the_session_list() {
    use drust_core::{now_ms, SessionId};
    use drust_runtime::drust_session::{Origin, SessionHeader, SessionWriter};

    let data_dir = tempfile::tempdir().expect("tempdir");
    let sessions = data_dir.path().join("sessions");
    std::fs::create_dir_all(&sessions).expect("sessions dir");
    let cwd = data_dir.path().display().to_string();

    let parent = SessionHeader::new(
        SessionId::new(),
        now_ms(),
        cwd.clone(),
        "standard",
        Origin::Headless,
    );
    let writer = SessionWriter::create(&sessions, parent).expect("create parent");
    let parent_id = writer.session_id().clone();
    let child = SessionHeader::child(
        SessionId::new(),
        now_ms(),
        cwd,
        "standard",
        parent_id,
        Origin::Subagent,
        1,
    );
    let _child = SessionWriter::create(&sessions, child).expect("create child");
    drop(writer);

    let rows = list_sessions(data_dir.path()).expect("list sessions");
    assert_eq!(rows.len(), 1, "only the parent belongs in the sidebar");
    assert_eq!(rows[0].origin, "headless");
}

#[tokio::test]
async fn a_configured_price_table_prices_the_usage_record() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let mut config = config(dir.path(), &server.base_url);
    config.price_input = Some(1.0);
    config.price_output = Some(2.0);

    run_turn(&config, "say hello", None).await.expect("turn");

    let usage = read_lines(&dir.path().join("usage").join("usage.jsonl"));
    let record: serde_json::Value = serde_json::from_str(&usage[0]).expect("usage json");
    assert_eq!(record["priced"], true);
    let cost = record["cost_usd"].as_f64().expect("cost");
    // 5 input tokens at $1/M plus 2 output tokens at $2/M.
    assert!((cost - 0.000_009).abs() < 1e-12, "cost was {cost}");
    assert!(record.get("parent_session_id").is_none());
}

#[tokio::test]
async fn an_unknown_model_is_recorded_as_unpriced() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    run_turn(&config, "say hello", None).await.expect("turn");

    let usage = read_lines(&dir.path().join("usage").join("usage.jsonl"));
    let record: serde_json::Value = serde_json::from_str(&usage[0]).expect("usage json");
    assert_eq!(record["priced"], false);
    assert_eq!(record["cost_usd"], 0.0);
}

#[tokio::test]
async fn plan_mode_is_recorded_and_reaches_the_prompt() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let mut config = config(dir.path(), &server.base_url);
    config.plan_mode = true;

    let outcome = run_turn(&config, "plan only", None).await.expect("turn");

    let lines = read_lines(Path::new(&outcome.session_path));
    assert!(
        lines.iter().any(|line| line.contains("\"plan.mode\"")),
        "plan mode event recorded: {lines:#?}"
    );
    let bodies = server.request_bodies().await;
    assert!(
        bodies[0].contains("计划模式"),
        "plan prompt reaches the model"
    );
}

#[tokio::test]
async fn a_session_without_a_goal_runs_only_one_turn() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let mut config = config(dir.path(), &server.base_url);
    config.goal_rounds = 4;

    let outcome = run_turn(&config, "say hello", None).await.expect("turn");

    let lines = read_lines(Path::new(&outcome.session_path));
    let runs = lines
        .iter()
        .filter(|line| line.contains("\"run.started\""))
        .count();
    assert_eq!(runs, 1, "no goal means no automatic continuation");
    assert_eq!(server.request_bodies().await.len(), 1);
}

/// The provider/model pair the log recorded as selected.
fn selected_model(lines: &[String]) -> (String, String) {
    for line in lines {
        let event: serde_json::Value = serde_json::from_str(line).expect("log json");
        if event["type"] == "model.selected" {
            return (
                event["data"]["provider"]
                    .as_str()
                    .expect("selected provider")
                    .to_string(),
                event["data"]["model"]
                    .as_str()
                    .expect("selected model")
                    .to_string(),
            );
        }
    }
    panic!("no model.selected event in {lines:#?}");
}

/// The registry turns two fields -- the kind and the endpoint -- into a
/// different wire. Everything else about the turn stays the same.
#[tokio::test]
async fn the_provider_kind_selects_the_wire_and_appears_in_the_log() {
    let deepseek_dir = tempfile::tempdir().expect("tempdir");
    let deepseek_server = FakeServer::start(HELLO_BODY).await;
    let deepseek_config = config(deepseek_dir.path(), &deepseek_server.base_url);
    let deepseek = run_turn(&deepseek_config, "say hello", None)
        .await
        .expect("deepseek turn");
    assert_eq!(deepseek.text, "hello world");

    // The same config, switching only the kind and the endpoint.
    let anthropic_dir = tempfile::tempdir().expect("tempdir");
    let anthropic_server = FakeServer::start(ANTHROPIC_BODY).await;
    let mut anthropic_config = config(anthropic_dir.path(), &anthropic_server.base_url);
    anthropic_config.provider = "anthropic".to_string();
    let anthropic = run_turn(&anthropic_config, "say hello", None)
        .await
        .expect("anthropic turn");
    assert_eq!(anthropic.text, "hi from anthropic");
    assert_eq!(anthropic.input_tokens, 7);
    assert_eq!(anthropic.output_tokens, 3);

    // Each kind spoke its own wire.
    let deepseek_requests = deepseek_server.request_bodies().await;
    assert!(
        deepseek_requests[0].starts_with("POST /v1/chat/completions"),
        "deepseek used the chat completions path: {}",
        deepseek_requests[0]
    );
    let anthropic_requests = anthropic_server.request_bodies().await;
    assert!(
        anthropic_requests[0].starts_with("POST /v1/messages"),
        "anthropic used the messages path: {}",
        anthropic_requests[0]
    );
    assert!(
        anthropic_requests[0].contains("x-api-key: test-key"),
        "anthropic sent its key header"
    );

    // The log names the kind, never the key.
    let deepseek_lines = read_lines(Path::new(&deepseek.session_path));
    assert_eq!(
        selected_model(&deepseek_lines),
        ("deepseek".to_string(), "test-model".to_string())
    );
    let anthropic_lines = read_lines(Path::new(&anthropic.session_path));
    assert_eq!(
        selected_model(&anthropic_lines),
        ("anthropic".to_string(), "test-model".to_string())
    );
    for line in deepseek_lines.iter().chain(anthropic_lines.iter()) {
        assert!(!line.contains("test-key"), "the key never reaches the log");
    }
}

#[tokio::test]
async fn an_unknown_provider_kind_is_refused_with_the_known_kinds() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let mut config = config(dir.path(), &server.base_url);
    config.provider = "mystery".to_string();

    let error = run_turn(&config, "hello", None)
        .await
        .expect_err("unknown kind");
    let rendered = error.to_string();
    assert!(
        rendered.contains("mystery"),
        "the bad kind is named: {rendered}"
    );
    assert!(
        rendered.contains("known kinds"),
        "the known kinds are listed: {rendered}"
    );
    assert!(
        rendered.contains("deepseek"),
        "deepseek is known: {rendered}"
    );
    assert!(
        rendered.contains("anthropic"),
        "anthropic is known: {rendered}"
    );
    assert!(matches!(error, HeadlessError::Provider(_)));
    assert!(server.request_bodies().await.is_empty(), "nothing is sent");
    assert!(!dir.path().join("sessions").exists(), "nothing is written");
}
