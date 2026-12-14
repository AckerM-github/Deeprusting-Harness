//! `drust` 命令行契约的集成测试：每一例都真的起一次二进制。
//!
//! 覆盖退出码、stdout/stderr 的分工、help 里可发现的开关，以及坏输入与坏配置的
//! 报错；模型本身的行为不在这里验证（那部分靠录制回放）。

use std::io::{Read, Write};
use std::process::{Command, Output};

/// 用临时数据目录和清空后的 DRUST_* 环境跑一次二进制，返回完整输出。
///
/// 清环境是为了让结果只由参数决定，不受开发机上已有配置的影响。
fn drust(args: &[&str], data_dir: &std::path::Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_drust"))
        .args(["--data-dir", data_dir.to_str().expect("utf8 path")])
        .args(args)
        .env_remove("DRUST_HOME")
        .env_remove("DRUST_MODEL")
        .env_remove("DRUST_BASE_URL")
        .env_remove("DRUST_API_KEY")
        .env_remove("DRUST_PROVIDER")
        .output()
        .expect("run drust")
}

/// 把子进程的 stderr 取成文本（断言失败时直接打印它）。
fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

/// 把子进程的 stdout 取成文本。
fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

// 空数据目录下列表为空，且命令成功。
#[test]
fn an_empty_data_directory_lists_no_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["sessions"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "");
}

// 顶层 --help 至少能看到 run 与 sessions。
#[test]
fn help_names_both_subcommands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["--help"], dir.path());
    assert!(output.status.success());
    let help = stdout(&output);
    assert!(help.contains("run"), "{help}");
    assert!(help.contains("sessions"), "{help}");
}

// 三个压缩预算参数在 help 里可见；threshold=0 关闭压缩。
#[test]
fn compaction_budgets_are_discoverable_and_can_be_disabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["run", "--help"], dir.path());
    assert!(help.status.success());
    let help = stdout(&help);
    assert!(help.contains("--compact-threshold"), "{help}");
    assert!(help.contains("--compact-keep-recent"), "{help}");
    assert!(help.contains("--compact-min-messages"), "{help}");

    // threshold=0 关闭压缩；这次 run 仍会因缺 endpoint 失败，而不是因为这个 flag。
    let output = drust(&["--compact-threshold", "0", "run", "hello"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("missing API key"),
        "{}",
        stderr(&output)
    );
}

// plan / goal-rounds / price-in / price-out / ptc 出现在 --help。
#[test]
fn plan_goal_and_price_flags_are_discoverable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success());
    let help = stdout(&help);
    for flag in [
        "--plan",
        "--goal-rounds",
        "--price-in",
        "--price-out",
        "--ptc",
    ] {
        assert!(help.contains(flag), "{flag} missing from:\n{help}");
    }
}

// run --resume 缺 --session 属于用法错误（退出码 2）。
#[test]
fn resume_without_a_session_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["run", "--resume"], dir.path());
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("--session"), "{}", stderr(&output));
}

// resume 带新提示词时在查会话之前就被拒。
#[test]
fn resume_with_a_prompt_is_refused_before_any_lookup() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(
        &[
            "run",
            "--session",
            "session-00000000-0000-4000-8000-000000000000",
            "--resume",
            "keep going",
        ],
        dir.path(),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("a resumed run does not accept a new prompt"),
        "{}",
        stderr(&output)
    );
}

// 缺 API key 时明确报错，且不写任何会话文件。
#[test]
fn run_without_an_endpoint_says_what_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["run", "hello"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(message.contains("missing API key"), "{message}");
    assert!(!dir.path().join("sessions").exists(), "nothing written");
}

// 未知 provider 报错时把已知种类列出来。
#[test]
fn the_provider_flag_is_discoverable_and_unknown_kinds_list_the_known_ones() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success(), "{}", stderr(&help));
    assert!(stdout(&help).contains("--provider"), "{}", stdout(&help));

    // 两种凭据都给了，所以失败的是 provider 种类本身；而且在写会话文件之前就失败。
    let output = drust(
        &[
            "--provider",
            "mystery",
            "--base-url",
            "http://127.0.0.1:9/v1",
            "--api-key",
            "test-key",
            "run",
            "hello",
        ],
        dir.path(),
    );
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(message.contains("mystery"), "{message}");
    assert!(message.contains("known kinds"), "{message}");
    assert!(message.contains("deepseek"), "{message}");
    assert!(message.contains("anthropic"), "{message}");
    assert!(!dir.path().join("sessions").exists(), "nothing written");
}

// usage 读账本汇总；--mode json 与 --json 两种写法等价。
#[test]
fn usage_reads_the_ledger_and_can_be_asked_for_json() {
    let dir = tempfile::tempdir().expect("tempdir");
    let ledger = dir.path().join("usage");
    std::fs::create_dir_all(&ledger).expect("mkdir");
    std::fs::write(
        ledger.join("usage.jsonl"),
        concat!(
            r#"{"run_id":"run_1","session_id":"session-11111111-1111-4111-8111-111111111111","provider":"p","model":"m","input_tokens":100,"output_tokens":10,"cost_usd":0.5,"ts":1764000000000}"#,
            "\n"
        ),
    )
    .expect("write ledger");

    let text = drust(&["usage"], dir.path());
    assert!(text.status.success(), "{}", stderr(&text));
    let body = stdout(&text);
    assert!(body.contains("runs=1"), "{body}");
    assert!(body.contains("input=100"), "{body}");

    // --mode 是全局参数，能作用到子命令上，所以两种写法都该得到 JSON。
    let spellings: [&[&str]; 2] = [&["--mode", "json", "usage"], &["usage", "--json"]];
    for args in spellings {
        let output = drust(args, dir.path());
        assert!(output.status.success(), "{}", stderr(&output));
        let body = stdout(&output);
        assert!(body.trim_start().starts_with('{'), "{body}");
        assert!(body.contains("\"input_tokens\": 100"), "{body}");
    }
}

// 没有账本时输出全 0，且不创建任何目录。
#[test]
fn usage_on_a_data_directory_without_a_ledger_is_all_zeros() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["--mode", "json", "usage"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"runs\": 0"), "{body}");
    assert!(!dir.path().join("usage").exists(), "nothing created");
}

// 无命中时 stdout 为空，命中统计走 stderr。
#[test]
fn search_says_how_many_hits_it_found() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["search", "needle"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "");
    assert!(
        stderr(&output).contains("0 hit(s) in 0 session(s)"),
        "{}",
        stderr(&output)
    );
}

// 空查询直接失败并给出可读错误。
#[test]
fn search_refuses_an_empty_query() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["search"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("search needs a non-empty query"),
        "{}",
        stderr(&output)
    );
}

// presets 输出内置名字（standard、minimal）。
#[test]
fn presets_lists_the_built_in_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["presets"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("standard"), "{body}");
    assert!(body.contains("minimal"), "{body}");
}

// 未知 preset 的错误信息里带上那个名字。
#[test]
fn an_unknown_preset_is_named_in_the_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    // endpoint 故意不可达：组装 preset 在发请求之前就失败了，因此不需要真的 server。
    let output = Command::new(env!("CARGO_BIN_EXE_drust"))
        .args(["--data-dir", dir.path().to_str().expect("utf8 path")])
        .args(["--preset", "nope", "run", "hi"])
        .env("DRUST_BASE_URL", "http://127.0.0.1:9/v1")
        .env("DRUST_MODEL", "m")
        .env_remove("DRUST_HOME")
        .env_remove("DRUST_API_KEY")
        .env_remove("DRUST_PROVIDER")
        .env_remove("DRUST_PROVIDER")
        .output()
        .expect("run drust");
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(message.contains("unknown preset"), "{message}");
    assert!(message.contains("nope"), "{message}");
}

// 非法会话 id 报 invalid session id。
#[test]
fn a_malformed_session_id_is_reported_as_such() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["run", "--session", "nope", "hello"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("invalid session id"),
        "{}",
        stderr(&output)
    );
}

/// 在临时目录里写 cases.json 与 recordings.jsonl，返回两个路径字符串。
fn write_fixture(dir: &std::path::Path, cases: &str, recordings: &str) -> (String, String) {
    let cases_path = dir.join("cases.json");
    let recordings_path = dir.join("recordings.jsonl");
    std::fs::write(&cases_path, cases).expect("write cases");
    std::fs::write(&recordings_path, recordings).expect("write recordings");
    (
        cases_path.display().to_string(),
        recordings_path.display().to_string(),
    )
}

// 回放一段录制并判定通过：退出码 0，stderr 报 1/1。
#[test]
fn eval_replays_a_recording_and_reports_success() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cases, recordings) = write_fixture(
        dir.path(),
        r#"[{"name":"greets","prompt":"hi","expect":{"must_contain":["hello"],"max_steps":1,"final_status":"completed"}}]"#,
        "{\"text\":\"hello there\",\"finish_reason\":\"stop\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}\n",
    );
    let output = drust(
        &["eval", "--cases", &cases, "--recordings", &recordings],
        dir.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.contains("ok"), "{text}");
    assert!(text.contains("greets"), "{text}");
    assert!(stderr(&output).contains("1/1 case(s) passed"), "{text}");
}

// 期望不满足时套件失败：退出码非 0，JSON 报告带 failed=1 与原因。
#[test]
fn a_failing_expectation_fails_the_suite() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cases, recordings) = write_fixture(
        dir.path(),
        r#"[{"name":"nope","prompt":"hi","expect":{"must_contain":["not in the reply"]}}]"#,
        "{\"text\":\"hello there\",\"finish_reason\":\"stop\"}\n",
    );
    let output = drust(
        &[
            "eval",
            "--cases",
            &cases,
            "--recordings",
            &recordings,
            "--json",
        ],
        dir.path(),
    );
    assert_eq!(output.status.code(), Some(1));
    let report = stdout(&output);
    assert!(report.contains("\"failed\": 1"), "{report}");
    assert!(report.contains("missing text"), "{report}");
}

// 坏录制文件在开始回放之前就被拒。
#[test]
fn a_broken_recording_file_is_rejected_before_replay() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (cases, recordings) = write_fixture(dir.path(), r#"[]"#, "not json\n");
    let output = drust(
        &["eval", "--cases", &cases, "--recordings", &recordings],
        dir.path(),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("bad recordings"),
        "{}",
        stderr(&output)
    );
}

// fork 的 --at 可见；未知与非法会话 id 分别报错。
#[test]
fn fork_is_discoverable_and_names_the_unknown_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["fork", "--help"], dir.path());
    assert!(help.status.success());
    let help = stdout(&help);
    assert!(help.contains("--at"), "{help}");

    let output = drust(
        &["fork", "session-00000000-0000-4000-8000-000000000000"],
        dir.path(),
    );
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no session"),
        "{}",
        stderr(&output)
    );

    let malformed = drust(&["fork", "nope"], dir.path());
    assert_eq!(malformed.status.code(), Some(1));
    assert!(
        stderr(&malformed).contains("invalid session id"),
        "{}",
        stderr(&malformed)
    );
}

// mcp 子命令及其 status/restart 在 help 里可见。
#[test]
fn mcp_is_discoverable_and_lists_both_subcommands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success(), "{}", stderr(&help));
    assert!(stdout(&help).contains("mcp"), "{}", stdout(&help));

    let mcp = drust(&["mcp", "--help"], dir.path());
    assert!(mcp.status.success(), "{}", stderr(&mcp));
    let body = stdout(&mcp);
    assert!(body.contains("status"), "{body}");
    assert!(body.contains("restart"), "{body}");
}

// 没有 mcp.toml 时 status 仍成功，文本与 JSON 都给空结果。
#[test]
fn mcp_status_without_a_config_is_empty_but_ok() {
    let dir = tempfile::tempdir().expect("tempdir");
    let text = drust(&["mcp", "status"], dir.path());
    assert!(text.status.success(), "{}", stderr(&text));
    assert!(stdout(&text).contains("no mcp.toml"), "{}", stdout(&text));

    let json = drust(&["mcp", "status", "--json"], dir.path());
    assert!(json.status.success(), "{}", stderr(&json));
    let body = stdout(&json);
    assert!(body.contains("\"mcp_toml\": false"), "{body}");
}

// 没有配置时 restart 失败并说明找不到 mcp.toml。
#[test]
fn mcp_restart_without_a_config_fails() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["mcp", "restart", "nope"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no mcp.toml"),
        "{}",
        stderr(&output)
    );
}

// server 起不来只体现在行内状态上，命令本身仍成功。
#[test]
fn mcp_status_reports_a_failed_server_without_failing_the_command() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("mcp.toml"),
        "[[servers]]\nname = \"broken\"\ncommand = \"drust-no-such-binary-8f3a\"\n",
    )
    .expect("write mcp.toml");

    let output = drust(&["mcp", "status"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("broken"), "{body}");
    assert!(body.contains("failed"), "{body}");
    assert!(body.contains("tools=0"), "{body}");
}

// 配置了但起不来的 server：restart 重新尝试后仍失败，先打出状态行再报错。
#[test]
fn mcp_restart_of_a_failing_server_reports_the_failure() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("mcp.toml"),
        "startup = \"warn\"\n[[servers]]\nname = \"broken\"\ncommand = \"drust-no-such-binary-8f3a\"\n",
    )
    .expect("write mcp.toml");

    let output = drust(&["mcp", "restart", "broken"], dir.path());
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(stdout(&output).contains("broken"), "{}", stdout(&output));
    assert!(
        stderr(&output).contains("failed to restart"),
        "{}",
        stderr(&output)
    );
}

// mcp.toml 里非法的 startup 取值被拒绝。
#[test]
fn mcp_status_rejects_an_unknown_startup_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("mcp.toml"), "startup = \"yolo\"\n").expect("write mcp.toml");

    let output = drust(&["mcp", "status"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("startup"), "{}", stderr(&output));
}

/// 在临时数据目录里写一个只有 header 的会话日志，返回它的 id。
///
/// 只写 header 就够了：删除与重命名只关心文件是否存在、锁是否空闲。
fn write_session(data_dir: &std::path::Path) -> String {
    let id = "session-11111111-1111-4111-8111-111111111111".to_string();
    let dir = data_dir.join("sessions");
    std::fs::create_dir_all(&dir).expect("mkdir sessions");
    // 用 json! 构造，Windows 路径里的反斜杠由序列化器负责转义。
    let header = serde_json::json!({
        "type": "session",
        "schema": 1,
        "id": id,
        "created_at": 1_764_000_000_000_i64,
        "cwd": data_dir.display().to_string(),
        "preset": "standard",
        "parent_id": null,
        "origin": "user",
        "delegation_depth": 0,
    });
    std::fs::write(dir.join(format!("{id}.jsonl")), format!("{header}\n")).expect("write session");
    id
}

// delete 与 rename 在顶层 help 里可见。
#[test]
fn delete_and_rename_are_discoverable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success(), "{}", stderr(&help));
    let body = stdout(&help);
    assert!(body.contains("delete"), "{body}");
    assert!(body.contains("rename"), "{body}");
}

// 重命名后标题出现在 sessions 列表里，日志文件原地保留。
#[test]
fn rename_updates_the_title_listed_by_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = write_session(dir.path());

    let output = drust(&["rename", id.as_str(), "planned", "work"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        stdout(&output).trim(),
        format!("renamed {id} -> planned work")
    );

    let listed = drust(&["sessions", "--json"], dir.path());
    assert!(listed.status.success(), "{}", stderr(&listed));
    let rows: serde_json::Value = serde_json::from_str(&stdout(&listed)).expect("sessions json");
    let rows = rows.as_array().expect("an array of sessions");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["id"], serde_json::json!(id));
    assert_eq!(rows[0]["title"], serde_json::json!("planned work"));
    assert!(dir
        .path()
        .join("sessions")
        .join(format!("{id}.jsonl"))
        .exists());
}

// rename 支持 --mode json，输出的是截断后的实际标题。
#[test]
fn rename_can_be_asked_for_json_and_truncates_the_title() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = write_session(dir.path());
    let long = "汉".repeat(70);

    let output = drust(
        &["--mode", "json", "rename", id.as_str(), long.as_str()],
        dir.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let payload: serde_json::Value = serde_json::from_str(&stdout(&output)).expect("rename json");
    assert_eq!(payload["session"], serde_json::json!(id));
    assert_eq!(payload["title"], serde_json::json!("汉".repeat(60)));
}

// 删除后文件消失；同一个 id 再删就是未知会话（退出码 1）。
#[test]
fn delete_removes_the_log_and_reports_unknown_on_retry() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = write_session(dir.path());
    let path = dir.path().join("sessions").join(format!("{id}.jsonl"));

    let output = drust(&["delete", id.as_str()], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), format!("deleted {id}"));
    assert!(!path.exists(), "the log is gone");

    let again = drust(&["delete", id.as_str()], dir.path());
    assert_eq!(again.status.code(), Some(1));
    assert!(stderr(&again).contains("no session"), "{}", stderr(&again));
}

// 非法 id、空标题、未知会话三类输入都失败且各报各的错。
#[test]
fn rename_and_delete_reject_bad_input() {
    let dir = tempfile::tempdir().expect("tempdir");
    let id = write_session(dir.path());

    let malformed = drust(&["rename", "nope", "title"], dir.path());
    assert_eq!(malformed.status.code(), Some(1));
    assert!(
        stderr(&malformed).contains("invalid session id"),
        "{}",
        stderr(&malformed)
    );

    let empty = drust(&["rename", id.as_str(), ""], dir.path());
    assert_eq!(empty.status.code(), Some(1));
    assert!(
        stderr(&empty).contains("cannot be empty"),
        "{}",
        stderr(&empty)
    );

    let unknown = "session-00000000-0000-4000-8000-000000000000";
    let output = drust(&["rename", unknown, "title"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no session"),
        "{}",
        stderr(&output)
    );
    let output = drust(&["delete", unknown], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("no session"),
        "{}",
        stderr(&output)
    );

    let malformed = drust(&["delete", "nope"], dir.path());
    assert_eq!(malformed.status.code(), Some(1));
    assert!(
        stderr(&malformed).contains("invalid session id"),
        "{}",
        stderr(&malformed)
    );
}

/// 一段固定的 OpenAI 兼容流式响应：文本增量，然后带 usage 的 stop 帧。
const HELLO_BODY: &str = concat!(
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"hello \"},\"finish_reason\":null}]}\n\n",
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":5,\"completion_tokens\":2}}\n\n",
    "data: [DONE]\n\n"
);

/// 模型请求 `spawn_agent` 的流式回复：让父代理派一个异步子代理。
const SPAWN_AGENT_BODY: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_spawn_1","type":"function","function":{"name":"spawn_agent","arguments":"{\"prompt\":\"say hello\"}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
    "\n\n",
    "data: [DONE]\n\n"
);

/// 模型请求 `wait_agent` 的流式回复：等子代理进入终态再继续，
/// 保证子代理的进度事件在父轮结束前全部到达。
const WAIT_AGENT_BODY: &str = concat!(
    r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","tool_calls":[{"index":0,"id":"call_wait_2","type":"function","function":{"name":"wait_agent","arguments":"{\"names\":[\"agent-1\"],\"timeout_ms\":5000}"}}]},"finish_reason":null}]}"#,
    "\n\n",
    r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
    "\n\n",
    "data: [DONE]\n\n"
);
/// 一个只会回放固定 SSE 的假服务，用来验证 CLI 的流式出口。
///
/// CLI 测试是同步的（逐条起子进程），所以这里用阻塞的 std 监听线程；不访问外网。
struct FakeServer {
    base_url: String,
    addr: std::net::SocketAddr,
    shutdown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl FakeServer {
    fn start(body: &'static str) -> Self {
        Self::start_routing(Vec::new(), body)
    }

    /// 按请求正文里的关键字选择响应。
    ///
    /// 异步委派时子代理请求与父请求会交错到达，顺序无法固定；用关键字路由
    /// （如工具结果里出现的 `spawned agent-1`）才能让两侧都拿到预期响应。
    fn start_routing(routes: Vec<(&'static str, &'static str)>, fallback: &'static str) -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind fake server");
        let addr = listener.local_addr().expect("local addr");
        let shutdown = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = shutdown.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                // 每次 accept 之后检查一次退出标志；drop 时会连一下自己把 accept 叫醒。
                if flag.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
                let Ok(mut stream) = stream else { break };
                // 请求可能带 body，读干净再回；路由需要正文里的关键字。
                let request = read_http_request(&mut stream).unwrap_or_default();
                let body = routes
                    .iter()
                    .find(|(needle, _)| request.contains(needle))
                    .map(|(_, body)| *body)
                    .unwrap_or(fallback);
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            addr,
            shutdown,
            thread: Some(thread),
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.shutdown
            .store(true, std::sync::atomic::Ordering::SeqCst);
        // 连一次自己，把阻塞在 accept 上的线程叫醒，然后等它退出。
        let _ = std::net::TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// 读到空行（headers 结束）再按 Content-Length 读满 body；读失败不影响测试，
// 对端最坏也只是看到连接被关。
fn read_http_request(stream: &mut std::net::TcpStream) -> std::io::Result<String> {
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(String::from_utf8_lossy(&buf).into_owned());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = find_subslice(&buf, b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_ascii_lowercase();
    let length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

// --stream 把一轮事件按 JSONL 打到 stdout：每行都是合法 JSON，从 turn_started 开始、
// 以 turn_finished 与 type=turn 的汇总收尾；--resume 不允许混用（续跑没有模型流）。
#[test]
fn stream_prints_the_turn_as_jsonl_and_refuses_resume() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start(HELLO_BODY);
    let output = drust(
        &[
            "--base-url",
            server.base_url(),
            "--api-key",
            "test-key",
            "run",
            "--stream",
            "say hello",
        ],
        dir.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let output_text = stdout(&output);
    let lines: Vec<&str> = output_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let events: Vec<serde_json::Value> = lines
        .iter()
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|err| panic!("not json: {line}: {err}"))
        })
        .collect();
    assert_eq!(
        events.first().and_then(|event| event["type"].as_str()),
        Some("turn_started"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "text_delta"),
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| event["type"] == "turn_finished"),
        "{events:?}"
    );
    assert_eq!(
        events.last().and_then(|event| event["type"].as_str()),
        Some("turn"),
        "{events:?}"
    );
    assert_eq!(
        events.last().and_then(|event| event["status"].as_str()),
        Some("completed"),
        "{events:?}"
    );
    // 本轮没有失败；流里不能混进 error 事件。
    assert!(
        !events.iter().any(|event| event["type"] == "error"),
        "{events:?}"
    );

    let session = write_session(dir.path());
    let mixed = drust(
        &["run", "--session", session.as_str(), "--resume", "--stream"],
        dir.path(),
    );
    assert_eq!(mixed.status.code(), Some(1));
    assert!(stderr(&mixed).contains("--stream"), "{}", stderr(&mixed));
}

// 异步委派时子代理的实时进度必须出现在 --stream 的 JSONL 里（B6 验收②：
// `drust run --stream | grep subagent_progress`），且进度与滞后都不是 error。
// 假 server 按请求正文路由：父请求 1 派子代理，父请求 2 等子代理，其余回文本。
#[test]
fn stream_reports_subagent_progress_with_async_agents() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = FakeServer::start_routing(
        vec![
            ("agent-1 completed", HELLO_BODY),
            ("spawned agent-1", WAIT_AGENT_BODY),
            ("spawn a helper", SPAWN_AGENT_BODY),
        ],
        HELLO_BODY,
    );
    let output = drust(
        &[
            "--base-url",
            server.base_url(),
            "--api-key",
            "test-key",
            "--async-agents",
            "run",
            "--stream",
            "spawn a helper",
        ],
        dir.path(),
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let output_text = stdout(&output);
    let events: Vec<serde_json::Value> = output_text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            serde_json::from_str(line).unwrap_or_else(|err| panic!("not json: {line}: {err}"))
        })
        .collect();
    let progress: Vec<&serde_json::Value> = events
        .iter()
        .filter(|event| event["type"] == "subagent_progress")
        .collect();
    assert!(!progress.is_empty(), "no subagent progress in: {events:?}");
    assert!(
        progress.iter().all(|event| event["agent"] == "agent-1"),
        "{progress:?}"
    );
    assert!(
        progress.iter().any(|event| event["kind"] == "text_delta"),
        "{progress:?}"
    );
    assert!(
        progress.iter().any(|event| event["kind"] == "finished"),
        "{progress:?}"
    );
    assert!(
        !events.iter().any(|event| event["type"] == "error"),
        "{events:?}"
    );
    assert_eq!(
        events.last().and_then(|event| event["type"].as_str()),
        Some("turn"),
        "{events:?}"
    );
    assert_eq!(
        events.last().and_then(|event| event["status"].as_str()),
        Some("completed"),
        "{events:?}"
    );
}
