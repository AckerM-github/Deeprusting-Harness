//! `drust` 命令行契约的集成测试：每一例都真的起一次二进制。
//!
//! 覆盖退出码、stdout/stderr 的分工、help 里可发现的开关，以及坏输入与坏配置的
//! 报错；模型本身的行为不在这里验证（那部分靠录制回放）。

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
