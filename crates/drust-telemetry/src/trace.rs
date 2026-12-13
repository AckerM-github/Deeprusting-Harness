//! 运行 trace：模型与工具调用的元数据，绝不包含它们的内容。

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// 一次运行中可观测的事件。
///
/// 所有可能携带内容的字段都只存 hash 或计数：prompt、补全与工具参数从不进入 trace，
/// 所以 trace 文件可以对外分享而不泄露会话内容。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TraceEvent {
    /// 一次针对 provider 与 model 的运行开始。
    RunStarted {
        /// provider id，例如 `openai`。
        provider: String,
        /// model id，例如 `gpt-4o-mini`。
        model: String,
    },

    /// 一次模型调用完成。
    ModelCall {
        /// 运行内的步号。
        step: u32,
        /// 该次调用的墙钟耗时（毫秒）。
        duration_ms: u64,
        /// 本次调用计费的 prompt token 数。
        input_tokens: u64,
        /// 本次调用计费的 completion token 数。
        output_tokens: u64,
        /// provider 返回的 finish reason。
        finish_reason: String,
        /// 请求载荷的 `hash_text`。
        request_hash: String,
    },

    /// 一次工具调用完成。
    ToolCall {
        /// 与会话日志中该工具调用记录共享的关联 id。
        call_id: String,
        /// 工具名。
        name: String,
        /// 该次调用的墙钟耗时（毫秒）。
        duration_ms: u64,
        /// 工具是否报告了错误。
        is_error: bool,
        /// 工具参数的 `hash_text`。
        args_hash: String,
    },

    /// 一次运行结束。
    RunFinished {
        /// 终止状态，例如 `completed` 或 `failed`。
        status: String,
        /// 整次运行的总墙钟耗时（毫秒）。
        wall_ms: u64,
    },
}

/// 单个运行 trace 文件的只追加写入器。
pub struct TraceWriter {
    /// trace 文件的追加模式句柄。
    file: File,
    /// trace 文件路径。
    path: PathBuf,
}

impl TraceWriter {
    /// 以追加方式创建或重新打开 `<dir>/<run_id>.jsonl`。
    ///
    /// 目录缺失时自动创建；已存在的文件以追加模式打开，因此重开一个运行不会截断
    /// 它先前的 trace。
    pub fn create(dir: &Path, run_id: &str) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{run_id}.jsonl"));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self { file, path })
    }

    /// 把一个事件作为单行紧凑 JSON 追加，并保证落盘。
    ///
    /// 每行在返回前 flush 并 sync_data，因此 `record` 返回后即使崩溃也不会丢该事件。
    pub fn record(&mut self, event: &TraceEvent) -> Result<()> {
        serde_json::to_writer(&mut self.file, event)?;
        self.file.write_all(b"\n")?;
        self.file.flush()?;
        self.file.sync_data()?;
        Ok(())
    }

    /// 该写入器所追加的 trace 文件路径。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    //! trace 写入、事件序列化与文件落盘语义的测试。
    //!
    //! 覆盖：事件顺序往返、重开不截断、目录自动创建、`kind` 标签与单行紧凑格式。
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

    // ---- 追加写入与重开语义 ----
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

    // ---- 序列化格式（kind 标签、单行紧凑）----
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
