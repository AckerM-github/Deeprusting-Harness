//! What the `drust` binary promises at the command line.

use std::process::{Command, Output};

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

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn an_empty_data_directory_lists_no_sessions() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["sessions"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(stdout(&output).trim(), "");
}

#[test]
fn help_names_both_subcommands() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["--help"], dir.path());
    assert!(output.status.success());
    let help = stdout(&output);
    assert!(help.contains("run"), "{help}");
    assert!(help.contains("sessions"), "{help}");
}

#[test]
fn compaction_budgets_are_discoverable_and_can_be_disabled() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["run", "--help"], dir.path());
    assert!(help.status.success());
    let help = stdout(&help);
    assert!(help.contains("--compact-threshold"), "{help}");
    assert!(help.contains("--compact-keep-recent"), "{help}");
    assert!(help.contains("--compact-min-messages"), "{help}");

    // Zero disables compaction, and the run still fails on the missing endpoint
    // rather than on the flag.
    let output = drust(&["--compact-threshold", "0", "run", "hello"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(
        stderr(&output).contains("missing API key"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn plan_goal_and_price_flags_are_discoverable() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success());
    let help = stdout(&help);
    for flag in ["--plan", "--goal-rounds", "--price-in", "--price-out"] {
        assert!(help.contains(flag), "{flag} missing from:\n{help}");
    }
}

#[test]
fn resume_without_a_session_is_a_usage_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["run", "--resume"], dir.path());
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).contains("--session"), "{}", stderr(&output));
}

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

#[test]
fn run_without_an_endpoint_says_what_is_missing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["run", "hello"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    let message = stderr(&output);
    assert!(message.contains("missing API key"), "{message}");
    assert!(!dir.path().join("sessions").exists(), "nothing written");
}

#[test]
fn the_provider_flag_is_discoverable_and_unknown_kinds_list_the_known_ones() {
    let dir = tempfile::tempdir().expect("tempdir");
    let help = drust(&["--help"], dir.path());
    assert!(help.status.success(), "{}", stderr(&help));
    assert!(stdout(&help).contains("--provider"), "{}", stdout(&help));

    // Both credentials are given, so the kind is what fails -- before any
    // session file is written.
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

    // The global mode flag reaches the subcommand, so both spellings work.
    let spellings: [&[&str]; 2] = [&["--mode", "json", "usage"], &["usage", "--json"]];
    for args in spellings {
        let output = drust(args, dir.path());
        assert!(output.status.success(), "{}", stderr(&output));
        let body = stdout(&output);
        assert!(body.trim_start().starts_with('{'), "{body}");
        assert!(body.contains("\"input_tokens\": 100"), "{body}");
    }
}

#[test]
fn usage_on_a_data_directory_without_a_ledger_is_all_zeros() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["--mode", "json", "usage"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("\"runs\": 0"), "{body}");
    assert!(!dir.path().join("usage").exists(), "nothing created");
}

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

#[test]
fn presets_lists_the_built_in_names() {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = drust(&["presets"], dir.path());
    assert!(output.status.success(), "{}", stderr(&output));
    let body = stdout(&output);
    assert!(body.contains("standard"), "{body}");
    assert!(body.contains("minimal"), "{body}");
}

#[test]
fn an_unknown_preset_is_named_in_the_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    // The endpoint is deliberately unreachable: assembling the preset fails
    // before any request is made, so no server is needed.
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

#[test]
fn mcp_status_rejects_an_unknown_startup_policy() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("mcp.toml"), "startup = \"yolo\"\n").expect("write mcp.toml");

    let output = drust(&["mcp", "status"], dir.path());
    assert_eq!(output.status.code(), Some(1));
    assert!(stderr(&output).contains("startup"), "{}", stderr(&output));
}
