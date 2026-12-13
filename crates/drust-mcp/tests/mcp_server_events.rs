//! mcp.server 事件的黄金样本往返测试。
//!
//! 这些黄金行是会话日志里真实出现的字节形态（EventKind 用 tag=type、
//! content=data 编码）。任何一侧改动都会让断言失败：host 的状态转换映射、
//! crates/drust-session 的事件定义、或桌面/CLI 的解析。ARCHITECTURE.md 宣称
//! 「缺一环会被往返测试抓住」，这个文件就是那一环。

use std::collections::BTreeMap;

use drust_core::SessionId;
use drust_mcp::{McpHost, McpServerConfig, McpSettings, McpStartupPolicy, StateChange};
use drust_session::{
    fold, Correlation, Event, EventIds, EventKind, McpServerData, Origin, SessionHeader,
};

/// host 状态转换到会话事件的规范映射；runtime 接线必须与此一致。
fn to_event(change: &StateChange) -> EventKind {
    EventKind::McpServer(McpServerData {
        server: change.server.clone(),
        state: change.state.to_string(),
        detail: change.detail.clone(),
    })
}

/// 逐字节断言黄金行，并验证反序列化、name() 与 correlation() 往返一致。
fn assert_golden(kind: &EventKind, golden: &str) {
    let encoded = serde_json::to_string(kind).expect("serialize");
    assert_eq!(encoded, golden);
    let decoded: EventKind = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(&decoded, kind);
    assert_eq!(kind.name(), "mcp.server");
    assert_eq!(kind.correlation(), Correlation::Free);
}

/// 四种状态的黄金样本：detail 为 None 时必须整个省略该键。
#[test]
fn mcp_server_golden_samples_round_trip() {
    assert_golden(
        &EventKind::McpServer(McpServerData {
            server: "filesystem".into(),
            state: "starting".into(),
            detail: None,
        }),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"starting"}}"#,
    );
    assert_golden(
        &EventKind::McpServer(McpServerData {
            server: "filesystem".into(),
            state: "ready".into(),
            detail: None,
        }),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"ready"}}"#,
    );
    assert_golden(
        &EventKind::McpServer(McpServerData {
            server: "filesystem".into(),
            state: "stopped".into(),
            detail: None,
        }),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"stopped"}}"#,
    );
    assert_golden(
        &EventKind::McpServer(McpServerData {
            server: "filesystem".into(),
            state: "failed".into(),
            detail: Some("handshake failed: timeout".into()),
        }),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"failed","detail":"handshake failed: timeout"}}"#,
    );
}

/// 黄金行必须能写进真实会话日志再读回来，且 fold 忽略这类事件。
#[test]
fn golden_samples_survive_the_session_log_and_are_folded_away() {
    let cwd = std::env::temp_dir();
    let header = SessionHeader::new(
        SessionId::new(),
        0,
        cwd.to_string_lossy().to_string(),
        "headless",
        Origin::Headless,
    );
    let events = vec![Event::new(
        1,
        0,
        EventIds::default(),
        EventKind::McpServer(McpServerData {
            server: "filesystem".into(),
            state: "ready".into(),
            detail: None,
        }),
    )];

    // 逐行编码再逐行解码，模拟日志写入/读取，不能丢失任何字节。
    let mut encoded_lines = Vec::new();
    encoded_lines.push(serde_json::to_string(&header).expect("header"));
    for event in &events {
        encoded_lines.push(serde_json::to_string(event).expect("event"));
    }
    assert_eq!(
        encoded_lines[1],
        r#"{"seq":1,"ts":0,"type":"mcp.server","data":{"server":"filesystem","state":"ready"}}"#
    );
    let parsed_header: SessionHeader =
        serde_json::from_str(&encoded_lines[0]).expect("header round trip");
    assert_eq!(parsed_header.id, header.id);
    let parsed: Vec<Event> = encoded_lines[1..]
        .iter()
        .map(|line| serde_json::from_str(line).expect("event round trip"))
        .collect();
    assert_eq!(parsed, events);

    let view = fold(&header, &parsed);
    assert_eq!(view.last_seq, 1);
    assert!(view.messages.is_empty());
    assert!(view.issues.is_empty());
    assert!(view.state.workspace.is_none());
}

/// host 用真进程启动失败时产生的转换，映射后必须命中上面的黄金行。
#[tokio::test]
async fn host_transitions_map_to_the_golden_samples() {
    let settings = McpSettings {
        servers: vec![McpServerConfig {
            name: "filesystem".into(),
            command: "definitely-not-a-real-mcp-binary-deeprusting".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
        }],
        startup: None,
    };
    let host = McpHost::start(&settings, McpStartupPolicy::Warn).await;
    let transitions = host.take_transitions();
    let observed: Vec<(&str, &str)> = transitions
        .iter()
        .map(|change| (change.server.as_str(), change.state))
        .collect();
    assert_eq!(
        observed,
        vec![("filesystem", "starting"), ("filesystem", "failed")]
    );

    assert_golden(
        &to_event(&transitions[0]),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"starting"}}"#,
    );
    let failed = serde_json::to_string(&to_event(&transitions[1])).expect("serialize");
    assert!(
        failed.starts_with(
            r#"{"type":"mcp.server","data":{"server":"filesystem","state":"failed","detail":"#
        ),
        "unexpected failed event: {failed}"
    );

    // ready / stopped 需要成功启动才能由真进程产生，这里用同一映射函数验证黄金行。
    let ready = StateChange {
        server: "filesystem".into(),
        state: "ready",
        detail: None,
    };
    assert_golden(
        &to_event(&ready),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"ready"}}"#,
    );
    let stopped = StateChange {
        server: "filesystem".into(),
        state: "stopped",
        detail: None,
    };
    assert_golden(
        &to_event(&stopped),
        r#"{"type":"mcp.server","data":{"server":"filesystem","state":"stopped"}}"#,
    );
}
