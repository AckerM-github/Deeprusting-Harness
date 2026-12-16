//! headless 单轮 turn 的端到端测试：真实 HTTP 流式、真实 loop、真实会话日志、
//! 真实 fold 与遥测文件；唯一被替换掉的是模型（用本地假 server 回放固定响应）。
//!
//! 不变量：测试自己起 TCP 监听，不访问外网；每个用例用独立临时数据目录，互不
//! 污染；断言覆盖会话日志、trace、usage 三份落盘产物。

use std::path::Path;
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::Mutex;

use drust_agent::{AgentError, BudgetLimits, EventBus, PolicyHook};
use drust_headless::{
    list_sessions, resume_turn, run_turn, run_turn_streaming, CancelToken, HeadlessConfig,
    HeadlessError, OutputMode, SessionHost, TurnEvent,
};

/// 一段固定的 OpenAI 兼容流式响应：文本增量，然后带 usage 的 stop 帧。
const HELLO_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

/// 同一轮对话的 Anthropic Messages 协议形态：start 帧带输入 usage，delta 帧带
/// 文本，收尾帧带 stop reason 与输出 usage。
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
    /// 对每个请求都回同一段 SSE 响应，同时把收到的请求原文记录下来供断言。
    async fn start(body: &'static str) -> Self {
        Self::start_sequence(vec![body]).await
    }

    /// 按顺序回放多段 SSE 响应（用完重复最后一段），用来模拟多步 turn。
    async fn start_sequence(bodies: Vec<&'static str>) -> Self {
        assert!(!bodies.is_empty(), "a fake server needs at least one body");
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = requests.clone();
        tokio::spawn(async move {
            let mut served = 0usize;
            while let Ok((mut socket, _)) = listener.accept().await {
                if let Some(request) = read_request(&mut socket).await {
                    recorded.lock().await.push(request);
                }
                let body = bodies[served.min(bodies.len() - 1)];
                served += 1;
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

/// 完整读完一个 HTTP 请求再返回，避免客户端还在写时服务端已关闭连接。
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

// 只从请求头里取 Content-Length（header 名大小写不敏感）；取不到时按 0 处理，
// 请求没有 body 也能继续。
fn content_length(head: &str) -> Option<usize> {
    head.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("content-length")
            .then(|| value.trim().parse().ok())
            .flatten()
    })
}

// 测试用配置：指向本地假 server、关闭 workspace diff、不装沙箱，其余取默认值。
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
        ptc: false,
        event_bus: None,
    }
}

// 宿主只转发配置：limits / ptc / workspace_diff 等开关原样进入 RuntimeConfig，
// 能力本身仍由 runtime 行装配（headless 不构造执行器或工具）。
#[test]
fn runtime_config_forwards_host_limits_ptc_and_workspace_switches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = config(dir.path(), "http://127.0.0.1:1/v1");
    config.limits.max_steps = Some(7);
    config.limits.max_tokens = Some(1234);
    config.ptc = true;
    config.workspace_diff = false;
    config.mcp = false;
    config.subagents = false;
    config.plan_mode = true;
    config.goal_rounds = 3;

    let runtime = config.runtime_config(config.provider(), None);
    assert_eq!(runtime.limits.max_steps, Some(7));
    assert_eq!(runtime.limits.max_tokens, Some(1234));
    assert!(runtime.ptc);
    assert!(!runtime.workspace_diff);
    assert!(!runtime.mcp);
    assert!(!runtime.subagents);
    assert!(runtime.plan_mode);
    assert_eq!(runtime.goal_rounds, 3);
    // 宿主不注入后端/调度实例：这些能力由 runtime 行或嵌入方按需提供。
    assert!(runtime.ptc_backend.is_none());
    assert!(runtime.ptc_runners.is_none());
    assert!(runtime.schedule_service.is_none());
}

// 按行读文本文件；日志与 trace 都是 JSONL，一行一个事件。
fn read_lines(path: &Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .expect("read file")
        .lines()
        .map(str::to_string)
        .collect()
}

// 一轮跑完应同时留下会话日志（12 行）、trace（3 条）与 usage 账本（1 条），且
// trace 不含 prompt 原文。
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

// 指定已有会话再跑一轮：复用同一文件，事件追加而新开文件。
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

// 已完成的会话没有可续的 run：报 NothingToResume，且日志一个字节都不变。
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

// 空白 prompt 在装配 provider 之前就按 BadUsage 拒绝，假 server 收不到任何请求。
#[tokio::test]
async fn an_empty_prompt_never_reaches_the_provider() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);
    let error = run_turn(&config, "   ", None).await.expect_err("empty");
    assert!(matches!(error, HeadlessError::BadUsage(_)));
    assert!(server.request_bodies().await.is_empty());
}

// 缺端点/缺 key 时在写任何文件之前就报 Provider 错误，sessions 目录都不会创建。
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
// 流式路径的事件顺序：turn_started → 文本增量/assistant 消息/usage → turn_finished，
// 且 JSON 字段名（camelCase、type/kind）是前端依赖的 wire 形状。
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

    // 前端按这些字段名分支，改字段等于破坏协议。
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
// 子 agent 会话是真实日志，但属于委派树而不是侧边栏：list_sessions 必须过滤掉
// origin = subagent 的会话。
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

// 配置了单价后 usage 记录带 priced=true 与 cost_usd，且顶层会话不带
// parent_session_id。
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
    // 5 个输入 token × $1/M + 2 个输出 token × $2/M = 0.000009 美元。
    assert!((cost - 0.000_009).abs() < 1e-12, "cost was {cost}");
    assert!(record.get("parent_session_id").is_none());
}

// 价格表里没有的模型记为 priced=false、cost_usd=0，而不是报错或猜一个价格。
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

// plan_mode 既要写进会话日志（plan.mode 事件），也要真的出现在发给模型的提示词里。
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

// 没有 goal 时即使 goal_rounds=4 也只跑一轮：自动续跑只由 active goal 触发。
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

/// 从日志里取出 model.selected 记录的 provider/model 组合。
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

// 注册表把 kind 与端点两个字段翻译成不同的 wire 协议；一轮 turn 的其它行为不变。
// deepseek 与 anthropic 各走各的路径与鉴权头；日志只记 kind、绝不落 api key。
#[tokio::test]
async fn the_provider_kind_selects_the_wire_and_appears_in_the_log() {
    let deepseek_dir = tempfile::tempdir().expect("tempdir");
    let deepseek_server = FakeServer::start(HELLO_BODY).await;
    let deepseek_config = config(deepseek_dir.path(), &deepseek_server.base_url);
    let deepseek = run_turn(&deepseek_config, "say hello", None)
        .await
        .expect("deepseek turn");
    assert_eq!(deepseek.text, "hello world");

    // 同一份配置，只改 kind 与端点。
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

    // 两种 kind 各自使用自己的协议。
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

    // 日志只记 kind，不记 key。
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

// 未知 kind 在开工前失败：错误里点名坏 kind 并列出已知 kind，且不写会话、不发请求。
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

// PTC 模式把模型可见的工具压到只剩 run_code：其它工具由程序内的 JSON 协议
// 回灌给宿主执行，所以请求体里不该再出现 list_dir 之类的名字。
#[tokio::test]
async fn ptc_mode_offers_only_run_code_to_the_model() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let mut config = config(dir.path(), &server.base_url);
    config.ptc = true;

    let outcome = run_turn(&config, "say hello", None).await.expect("turn");
    assert_eq!(outcome.text, "hello world");

    let bodies = server.request_bodies().await;
    assert_eq!(bodies.len(), 1, "one model call");
    let json = bodies[0].split("\r\n\r\n").nth(1).expect("request body");
    let body: serde_json::Value = serde_json::from_str(json).expect("json body");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("tool name"))
        .collect();
    assert_eq!(names, vec!["run_code"], "ptc hides every other tool");
}

// 默认不请求 PTC：模型看到普通工具表，run_code 不出现；headless 只做配置转发，
// 由 runtime-ptc 行决定是否装配执行器。
#[tokio::test]
async fn ptc_is_off_unless_the_host_requests_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    let outcome = run_turn(&config, "say hello", None).await.expect("turn");
    assert_eq!(outcome.text, "hello world");

    let bodies = server.request_bodies().await;
    assert_eq!(bodies.len(), 1, "one model call");
    let json = bodies[0].split("\r\n\r\n").nth(1).expect("request body");
    let body: serde_json::Value = serde_json::from_str(json).expect("json body");
    let names: Vec<&str> = body["tools"]
        .as_array()
        .expect("tools array")
        .iter()
        .map(|tool| tool["function"]["name"].as_str().expect("tool name"))
        .collect();
    assert!(!names.contains(&"run_code"), "ptc stays off: {names:?}");
    assert!(
        names.contains(&"read_file"),
        "normal tools remain: {names:?}"
    );
}

/// 一次请求 `write_file` 的流式回复（OpenAI 兼容），用来被策略钩子否决。
const WRITE_TOOL_BODY: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_write_1","type":"function","function":{"name":"write_file","arguments":"{\"path\":\"vetoed.txt\",\"content\":\"nope\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
    "\n\n",
    "data: [DONE]\n\n"
);

// 策略钩子接进 headless：被否决的调用绝不执行，结果照旧配对，本轮仍能收尾；
// 否决理由进日志（hook.denied），模型拿到配对的错误结果后继续。
#[tokio::test]
async fn a_policy_hook_vetoes_a_tool_and_the_turn_still_finishes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start_sequence(vec![WRITE_TOOL_BODY, HELLO_BODY]).await;
    let mut config = config(dir.path(), &server.base_url);
    config.event_bus = Some(Arc::new(
        EventBus::new().with_tool_call(Arc::new(PolicyHook::deny_tools("policy", ["write_file"]))),
    ));

    let outcome = run_turn(&config, "write the file", None)
        .await
        .expect("turn");
    assert_eq!(outcome.status, drust_headless::RunStatus::Completed);
    assert_eq!(
        outcome.text, "hello world",
        "the turn continues after the veto"
    );
    assert_eq!(
        outcome.tool_calls, 1,
        "the vetoed call is still accounted for"
    );
    assert!(
        !dir.path().join("vetoed.txt").exists(),
        "a vetoed call never runs"
    );

    let lines = read_lines(Path::new(&outcome.session_path));
    let denied: Vec<&String> = lines
        .iter()
        .filter(|line| line.contains("\"type\":\"hook.denied\""))
        .collect();
    assert_eq!(denied.len(), 1, "the veto is in the log: {lines:#?}");
    assert!(
        denied[0].contains("\"tool\":\"write_file\""),
        "{}",
        denied[0]
    );
    assert!(denied[0].contains("\"hook\":\"policy\""), "{}", denied[0]);

    let bodies = server.request_bodies().await;
    assert_eq!(
        bodies.len(),
        2,
        "the model is asked again after the denial: {bodies:#?}"
    );
    assert!(
        bodies[1].to_ascii_lowercase().contains("denied by hook"),
        "the model is told about the veto: {}",
        bodies[1]
    );
}

// SessionHost 复用同一份 HostServices，并把未指定会话的第一轮 id 固定给后续轮次：
// 两轮只产生一个会话，且后续轮次不需要调用方手工传 session id。
#[tokio::test]
async fn session_host_reuses_host_services_and_session_across_turns() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY).await;
    let config = config(dir.path(), &server.base_url);

    let mut host = SessionHost::new(&config, None);
    assert!(host.session_id().is_none());
    let first = host.run_turn("first").await.expect("first turn");
    assert_eq!(host.session_id(), Some(first.session_id.as_str()));

    let second = host.run_turn("second").await.expect("second turn");
    assert_eq!(
        second.session_id, first.session_id,
        "the second turn keeps writing the first session"
    );
    assert_eq!(host.session_id(), Some(second.session_id.as_str()));

    let sessions = list_sessions(dir.path()).expect("list sessions");
    assert_eq!(sessions.len(), 1, "two turns produce one session log");
    let lines = read_lines(Path::new(&second.session_path));
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.contains("\"type\":\"run.started\""))
            .count(),
        2,
        "both turns are appended to the same log"
    );
    assert_eq!(
        server.request_bodies().await.len(),
        2,
        "both turns reached the model"
    );
}
