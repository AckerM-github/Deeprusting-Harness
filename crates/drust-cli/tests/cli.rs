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
