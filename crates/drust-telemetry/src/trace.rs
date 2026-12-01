//! Run traces: metadata about model and tool calls, never their content.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// One observable event of a run.
///
/// Every content-bearing field is a hash or a count. Prompts, completions, and
/// tool arguments are never part of a trace, so a trace file can be shared
/// without leaking session content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceEvent {
    /// A run started against a provider and model.
    RunStarted {
        /// Provider id, for example `openai`.
        provider: String,
        /// Model id, for example `gpt-4o-mini`.
        model: String,
    },

    /// One model call completed.
    ModelCall {
        /// Step number inside the run.
        step: u32,
        /// Wall-clock duration of the call in milliseconds.
        duration_ms: u64,
        /// Prompt tokens billed for the call.
        input_tokens: u64,
        /// Completion tokens billed for the call.
        output_tokens: u64,
        /// Provider-reported finish reason.
        finish_reason: String,
        /// `hash_text` of the request payload.
        request_hash: String,
    },

    /// One tool call completed.
    ToolCall {
        /// Correlation id shared with the session log's tool call record.
        call_id: String,
        /// Tool name.
        name: String,
        /// Wall-clock duration of the call in milliseconds.
        duration_ms: u64,
        /// Whether the tool reported an error.
        is_error: bool,
        /// `hash_text` of the tool arguments.
        args_hash: String,
    },

    /// A run finished.
    RunFinished {
        /// Terminal status, for example `completed` or `failed`.
        status: String,
        /// Total wall-clock duration of the run in milliseconds.
        wall_ms: u64,
    },
}

/// Append-only writer for one run's trace file.
pub struct TraceWriter {
    /// Append-mode handle to the trace file.
    file: File,
    /// Path of the trace file.
    path: PathBuf,
}

impl TraceWriter {
    /// Create or reopen `<dir>/<run_id>.jsonl` for appending.
    ///
    /// The directory is created when missing. An existing file is opened in
    /// append mode, so reopening a run never truncates its earlier trace.
    pub fn create(dir: &Path, run_id: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{run_id}.jsonl"));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { file, path })
    }

    /// Append one event as a single compact JSON line and make it durable.
    ///
    /// Each line is flushed and synced before returning, so a crash after
    /// `record` returns cannot lose the event.
    pub fn record(&mut self, event: &TraceEvent) -> Result<()> {
        serde_json::to_writer(&mut self.file, event)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        self.file.sync_data()?;
        Ok(())
    }

    /// Path of the trace file this writer appends to.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_events() -> Vec<TraceEvent> {
        vec![
            TraceEvent::RunStarted {
                provider: "openai".to_string(),
                model: "gpt-4o-mini".to_string(),
            },
            TraceEvent::ModelCall {
                step: 1,
                duration_ms: 812,
                input_tokens: 1200,
                output_tokens: 64,
                finish_reason: "tool_calls".to_string(),
                request_hash: "9f2c".to_string(),
            },
            TraceEvent::ToolCall {
                call_id: "call-1".to_string(),
                name: "read_file".to_string(),
                duration_ms: 7,
                is_error: false,
                args_hash: "41ab".to_string(),
            },
            TraceEvent::RunFinished {
                status: "completed".to_string(),
                wall_ms: 2400,
            },
        ]
    }

    fn read_lines(path: &Path) -> Vec<TraceEvent> {
        let text = std::fs::read_to_string(path).expect("read trace file");
        assert!(text.ends_with('\n'), "trace file must end with a newline");
        text.lines()
            .map(|line| serde_json::from_str(line).expect("parse trace line"))
            .collect()
    }

    #[test]
    fn events_round_trip_in_order() {
        let dir = tempfile::tempdir().expect("temp dir");
        let expected_path = dir.path().join("run-1.jsonl");
        let mut writer = TraceWriter::create(dir.path(), "run-1").expect("create writer");
        assert_eq!(writer.path(), expected_path.as_path());

        let events = sample_events();
        for event in &events {
            writer.record(event).expect("record event");
        }
        drop(writer);

        assert_eq!(read_lines(&expected_path), events);
    }

    #[test]
    fn create_is_idempotent_and_appends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("run-2.jsonl");

        {
            let mut writer = TraceWriter::create(dir.path(), "run-2").expect("first create");
            writer
                .record(&TraceEvent::RunStarted {
                    provider: "openai".to_string(),
                    model: "gpt-4o-mini".to_string(),
                })
                .expect("record first");
        }
        {
            let mut writer = TraceWriter::create(dir.path(), "run-2").expect("second create");
            writer
                .record(&TraceEvent::RunFinished {
                    status: "completed".to_string(),
                    wall_ms: 10,
                })
                .expect("record second");
        }

        let lines = read_lines(&path);
        assert_eq!(lines.len(), 2, "second create must append, not truncate");
        assert!(matches!(lines[0], TraceEvent::RunStarted { .. }));
        assert!(matches!(lines[1], TraceEvent::RunFinished { .. }));
    }

    #[test]
    fn create_makes_missing_directories() {
        let dir = tempfile::tempdir().expect("temp dir");
        let nested = dir.path().join("a").join("b");
        let writer = TraceWriter::create(&nested, "run-3").expect("create nested writer");
        assert_eq!(writer.path(), nested.join("run-3.jsonl").as_path());
        assert!(writer.path().exists());
    }

    #[test]
    fn serialized_kind_is_snake_case_string() {
        let events = vec![
            (
                TraceEvent::RunStarted {
                    provider: "p".to_string(),
                    model: "m".to_string(),
                },
                "run_started",
            ),
            (
                TraceEvent::ModelCall {
                    step: 1,
                    duration_ms: 1,
                    input_tokens: 2,
                    output_tokens: 3,
                    finish_reason: "stop".to_string(),
                    request_hash: "h".to_string(),
                },
                "model_call",
            ),
            (
                TraceEvent::ToolCall {
                    call_id: "c".to_string(),
                    name: "n".to_string(),
                    duration_ms: 1,
                    is_error: true,
                    args_hash: "h".to_string(),
                },
                "tool_call",
            ),
            (
                TraceEvent::RunFinished {
                    status: "failed".to_string(),
                    wall_ms: 9,
                },
                "run_finished",
            ),
        ];

        for (event, kind) in events {
            let value = serde_json::to_value(&event).expect("serialize event");
            assert_eq!(value["kind"], kind);
            assert!(value["kind"].is_string());
        }
    }

    #[test]
    fn event_json_is_compact_single_line() {
        let event = TraceEvent::RunFinished {
            status: "completed".to_string(),
            wall_ms: 2400,
        };
        let line = serde_json::to_string(&event).expect("serialize event");
        assert!(!line.contains('\n'));
        assert!(line.starts_with("{\"kind\":\"run_finished\""));
    }
}
