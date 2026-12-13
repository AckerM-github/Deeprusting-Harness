//! 逐调用的 usage 记录：与会话正文、运行 trace 分开存放的独立追加账本。

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::Result;

/// 一次计费的模型调用。
///
/// usage 单独放一个只追加的文件：它按运行聚合与出账，既不属于会话正文，也不属于
/// 运行 trace。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRecord {
    /// 产生该笔用量的运行 id。
    pub run_id: String,
    /// 产生该笔用量的会话 id。
    pub session_id: String,
    /// Unix 毫秒时间戳。
    pub ts: i64,
    /// provider id。
    pub provider: String,
    /// model id。
    pub model: String,
    /// 计费的 prompt token 数。
    pub input_tokens: u64,
    /// 计费的 completion token 数。
    pub output_tokens: u64,
    /// 估算成本，单位美元。
    pub cost_usd: f64,
    /// 本次运行是否按价目表计过价。
    ///
    /// `false` 表示价格未知，因此 `cost_usd == 0.0` 应理解为“尚未出账”而不是“免费”。
    /// 该字段出现之前写下的账本会以默认值 `false` 反序列化。
    #[serde(default)]
    pub priced: bool,
    /// 当本次运行由子 agent 发起时，记录其父运行的 session id。
    ///
    /// 团队把子 agent 的消耗归总到父会话下，而子 agent 仍保留自己的 `session_id`。
    /// 顶层运行没有该字段。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<String>,
}

/// 向 `<dir>/usage.jsonl` 追加一条 usage 记录。
///
/// 目录或文件缺失时自动创建；返回前已 flush 并 sync_data，因此调用返回后即使崩溃也
/// 不会丢这条记录。写入是纯追加，不会改写或截断既有账本。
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
    //! usage 账本追加写入与记录序列化的测试。
    //!
    //! 覆盖：每行一条记录、缺失目录自动创建、JSON 往返、旧账本缺字段时的默认值。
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

    // ---- 每行一条记录与落盘语义 ----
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

    // ---- JSON 往返与旧账本兼容 ----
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
