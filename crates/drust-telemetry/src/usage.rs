//! Per-call usage records, stored apart from both sessions and traces.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// One billed model call.
///
/// Usage lives in its own append-only file because it is aggregated and
/// reported independently of both session content and run traces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    /// Run that incurred the usage.
    pub run_id: String,
    /// Session that incurred the usage.
    pub session_id: String,
    /// Unix timestamp in milliseconds.
    pub ts: i64,
    /// Provider id.
    pub provider: String,
    /// Model id.
    pub model: String,
    /// Prompt tokens billed.
    pub input_tokens: u64,
    /// Completion tokens billed.
    pub output_tokens: u64,
    /// Estimated cost in US dollars.
    pub cost_usd: f64,
    /// Whether this run was priced against a price table.
    ///
    /// `false` means the price is unknown, so `cost_usd == 0.0` reads as
    /// "not billed yet" rather than "free". Ledgers written before this field
    /// existed deserialize with the default `false`.
    #[serde(default)]
    pub priced: bool,
    /// Session id of the parent run when this run is a subagent.
    ///
    /// Teams roll their consumption up under the parent session while the
    /// subagent still has its own `session_id`. Absent for top-level runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

/// Append one usage record to `<dir>/usage.jsonl`.
///
/// The directory and file are created when missing. The line is flushed and
/// synced before returning, so a crash after the call cannot lose it.
pub fn append_usage(dir: &Path, record: &UsageRecord) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("usage.jsonl");
    let mut file = OpenOptions::new().create(true).append(true).open(&path)?;
    serde_json::to_writer(&mut file, record)?;
    file.write_all(b"\n")?;
    file.flush()?;
    file.sync_data()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(ts: i64, cost_usd: f64) -> UsageRecord {
        UsageRecord {
            run_id: "run-1".to_string(),
            session_id: "session-1".to_string(),
            ts,
            provider: "openai".to_string(),
            model: "gpt-4o-mini".to_string(),
            input_tokens: 1200,
            output_tokens: 64,
            cost_usd,
            priced: true,
            parent_session_id: None,
        }
    }

    fn read_records(path: &Path) -> Vec<UsageRecord> {
        let text = std::fs::read_to_string(path).expect("read usage file");
        assert!(text.ends_with('\n'), "usage file must end with a newline");
        text.lines()
            .map(|line| serde_json::from_str(line).expect("parse usage line"))
            .collect()
    }

    #[test]
    fn append_writes_one_line_per_record() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("usage.jsonl");

        let first = record(1_700_000_000_000, 0.001_234_5);
        let second = record(1_700_000_001_000, 0.0);
        append_usage(dir.path(), &first).expect("append first");
        append_usage(dir.path(), &second).expect("append second");

        let records = read_records(&path);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0], first);
        assert_eq!(records[1], second);
        assert_eq!(records[0].cost_usd, 0.001_234_5);
    }

    #[test]
    fn append_creates_missing_directories() {
        let dir = tempfile::tempdir().expect("temp dir");
        let nested = dir.path().join("usage").join("nested");
        append_usage(&nested, &record(1, 0.5)).expect("append into nested dir");
        assert!(nested.join("usage.jsonl").exists());
        assert_eq!(read_records(&nested.join("usage.jsonl")).len(), 1);
    }

    #[test]
    fn record_round_trips_through_value() {
        let original = record(1_700_000_000_000, 0.123_456_789);
        let value = serde_json::to_value(&original).expect("serialize usage");
        let parsed: UsageRecord = serde_json::from_value(value).expect("deserialize usage");
        assert_eq!(parsed, original);
        assert_eq!(parsed.ts, 1_700_000_000_000);
    }

    #[test]
    fn legacy_records_default_the_new_fields() {
        let legacy = r#"{"run_id":"run-1","session_id":"s1","ts":1,"provider":"local","model":"local-model","input_tokens":10,"output_tokens":2,"cost_usd":0.0}"#;
        let record: UsageRecord = serde_json::from_str(legacy).expect("parse legacy usage");

        assert!(!record.priced);
        assert_eq!(record.parent_session_id, None);

        let json = serde_json::to_string(&record).expect("serialize usage");
        assert!(!json.contains("parent_session_id"));
    }
}
