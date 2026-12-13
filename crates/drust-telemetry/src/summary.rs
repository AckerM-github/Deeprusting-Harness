//! 对只追加的 usage 账本做只读聚合。
//!
//! [`summarize`] 把 `<dir>/usage.jsonl` 折叠成按会话、UTC 日期与模型分组的汇总。
//! 它从不写入账本：账本是计费的事实来源，汇总只是它的纯投影。

use std::collections::BTreeMap;
use std::path::Path;

use serde::Serialize;

use crate::error::Result;
use crate::usage::UsageRecord;

/// 一份账本中所有有效记录的合计用量。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageTotals {
    /// 有效 usage 记录条数。
    pub runs: u64,
    /// 计费的 prompt token 总数。
    pub input_tokens: u64,
    /// 计费的 completion token 总数。
    pub output_tokens: u64,
    /// 估算成本总计，单位美元。
    pub cost_usd: f64,
    /// 价格未知（`priced == false`）的记录条数。
    ///
    /// 这些运行因没有价格而对 `cost_usd` 贡献 0，该计数用来区分“未出账”与“免费”。
    pub unpriced_runs: u64,
}

/// 单个会话的用量汇总。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SessionUsage {
    /// 该组内所有记录共有的 session id。
    pub session_id: String,
    /// 该会话的记录条数。
    pub runs: u64,
    /// 计费的 prompt token 总数。
    pub input_tokens: u64,
    /// 计费的 completion token 总数。
    pub output_tokens: u64,
    /// 估算成本总计，单位美元。
    pub cost_usd: f64,
    /// 该组内最早的记录时间戳（Unix 毫秒）。
    pub first_ts: i64,
    /// 该组内最晚的记录时间戳（Unix 毫秒）。
    pub last_ts: i64,
}

/// 单个 UTC 日的用量汇总。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DayUsage {
    /// UTC 日期，格式 `YYYY-MM-DD`。
    pub date: String,
    /// 该日记录条数。
    pub runs: u64,
    /// 计费的 prompt token 总数。
    pub input_tokens: u64,
    /// 计费的 completion token 总数。
    pub output_tokens: u64,
    /// 估算成本总计，单位美元。
    pub cost_usd: f64,
}

/// 单个 provider/model 组合的用量汇总。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ModelUsage {
    /// 该组内所有记录共有的 provider id。
    pub provider: String,
    /// 该组内所有记录共有的 model id。
    pub model: String,
    /// 该组合的记录条数。
    pub runs: u64,
    /// 计费的 prompt token 总数。
    pub input_tokens: u64,
    /// 计费的 completion token 总数。
    pub output_tokens: u64,
    /// 估算成本总计，单位美元。
    pub cost_usd: f64,
}

/// 一份 usage 账本的完整只读汇总。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UsageSummary {
    /// 所有有效记录的合计。
    pub totals: UsageTotals,
    /// 按会话的汇总，按 `last_ts` 降序。
    pub by_session: Vec<SessionUsage>,
    /// 按日的汇总，按日期升序。
    pub by_day: Vec<DayUsage>,
    /// 按模型的汇总，按总 token 数降序。
    pub by_model: Vec<ModelUsage>,
    /// 既非空行、也无法解析为 usage 记录的行数。
    pub skipped_lines: u64,
}

impl UsageSummary {
    /// 账本不存在时返回的全零汇总。
    fn empty() -> Self {
        Self {
            totals: UsageTotals {
                runs: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                unpriced_runs: 0,
            },
            by_session: Vec::new(),
            by_day: Vec::new(),
            by_model: Vec::new(),
            skipped_lines: 0,
        }
    }
}

/// 读取 usage 账本并折叠为聚合总计。
///
/// 账本位于 `<dir>/usage.jsonl`。调用方通常传入账本目录本身，或包含它的数据目录，
/// 因此也接受 `<dir>/usage/usage.jsonl`。
///
/// 目录或文件缺失时返回空向量的全零汇总，不在磁盘上创建任何东西。空行会被忽略；
/// 不是有效记录的行计入 [`UsageSummary::skipped_lines`] 后跳过。
pub fn summarize(dir: &Path) -> Result<UsageSummary> {
    let direct = dir.join("usage.jsonl");
    let nested = dir.join("usage").join("usage.jsonl");
    let path = if direct.exists() {
        direct
    } else if nested.exists() {
        nested
    } else {
        return Ok(UsageSummary::empty());
    };
    let text = std::fs::read_to_string(&path)?;
    Ok(summarize_text(&text))
}

/// 把账本文本折叠成汇总。
fn summarize_text(text: &str) -> UsageSummary {
    let mut totals = UsageTotals {
        runs: 0,
        input_tokens: 0,
        output_tokens: 0,
        cost_usd: 0.0,
        unpriced_runs: 0,
    };
    let mut sessions: BTreeMap<String, SessionUsage> = BTreeMap::new();
    let mut days: BTreeMap<i64, DayUsage> = BTreeMap::new();
    let mut models: BTreeMap<(String, String), ModelUsage> = BTreeMap::new();
    let mut skipped_lines = 0_u64;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let record: UsageRecord = match serde_json::from_str(line) {
            Ok(record) => record,
            Err(_) => {
                skipped_lines += 1;
                continue;
            }
        };

        totals.runs += 1;
        totals.input_tokens += record.input_tokens;
        totals.output_tokens += record.output_tokens;
        totals.cost_usd += record.cost_usd;
        if !record.priced {
            totals.unpriced_runs += 1;
        }

        let session = sessions
            .entry(record.session_id.clone())
            .or_insert_with(|| SessionUsage {
                session_id: record.session_id.clone(),
                runs: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                first_ts: record.ts,
                last_ts: record.ts,
            });
        session.runs += 1;
        session.input_tokens += record.input_tokens;
        session.output_tokens += record.output_tokens;
        session.cost_usd += record.cost_usd;
        session.first_ts = session.first_ts.min(record.ts);
        session.last_ts = session.last_ts.max(record.ts);

        let day = record.ts.div_euclid(86_400_000);
        let day_usage = days.entry(day).or_insert_with(|| DayUsage {
            date: String::new(),
            runs: 0,
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: 0.0,
        });
        day_usage.runs += 1;
        day_usage.input_tokens += record.input_tokens;
        day_usage.output_tokens += record.output_tokens;
        day_usage.cost_usd += record.cost_usd;

        let model_usage = models
            .entry((record.provider.clone(), record.model.clone()))
            .or_insert_with(|| ModelUsage {
                provider: record.provider.clone(),
                model: record.model.clone(),
                runs: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
            });
        model_usage.runs += 1;
        model_usage.input_tokens += record.input_tokens;
        model_usage.output_tokens += record.output_tokens;
        model_usage.cost_usd += record.cost_usd;
    }

    let by_day: Vec<DayUsage> = days
        .into_iter()
        .map(|(day, usage)| {
            let (year, month, day_of_month) = civil_from_days(day);
            DayUsage {
                date: format!("{year:04}-{month:02}-{day_of_month:02}"),
                ..usage
            }
        })
        .collect();

    let mut by_session: Vec<SessionUsage> = sessions.into_values().collect();
    by_session.sort_by(|a, b| {
        b.last_ts
            .cmp(&a.last_ts)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    let mut by_model: Vec<ModelUsage> = models.into_values().collect();
    by_model.sort_by(|a, b| {
        let a_tokens = a.input_tokens + a.output_tokens;
        let b_tokens = b.input_tokens + b.output_tokens;
        b_tokens
            .cmp(&a_tokens)
            .then_with(|| a.model.cmp(&b.model))
            .then_with(|| a.provider.cmp(&b.provider))
    });

    UsageSummary {
        totals,
        by_session,
        by_day,
        by_model,
        skipped_lines,
    }
}

/// 把 1970-01-01 起的天数转换为前推格里历的 `(年, 月, 日)`。
///
/// 这是 Howard Hinnant 的 `civil_from_days` 算法。汇总只需要这一次日期换算，
/// 所以就地实现，避免为它依赖 `chrono`。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month as u32, day as u32)
}

#[cfg(test)]
mod tests {
    //! 账本聚合的测试。
    //!
    //! 覆盖：日期换算、缺失账本、嵌套目录、各维度分组与排序、坏行/空行处理、费用累加。
    use std::io::Write;
    use std::path::Path;

    use super::*;
    use crate::usage::append_usage;

    fn record(
        session_id: &str,
        provider: &str,
        model: &str,
        ts: i64,
        input_tokens: u64,
        output_tokens: u64,
        cost_usd: f64,
    ) -> UsageRecord {
        UsageRecord {
            run_id: format!("run-{session_id}-{ts}"),
            session_id: session_id.to_string(),
            ts,
            provider: provider.to_string(),
            model: model.to_string(),
            input_tokens,
            output_tokens,
            cost_usd,
            priced: true,
            parent_session_id: None,
        }
    }

    fn append_raw(dir: &Path, text: &str) {
        let path = dir.join("usage.jsonl");
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .expect("open usage file");
        file.write_all(text.as_bytes()).expect("append raw text");
    }

    fn assert_close(actual: f64, expected: f64) {
        assert!(
            (actual - expected).abs() < 1e-9,
            "expected {expected}, got {actual}"
        );
    }

    // ---- 日期换算与账本定位 ----
    #[test]
    fn civil_from_days_matches_known_dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(
            civil_from_days(1_700_000_000_000_i64.div_euclid(86_400_000)),
            (2023, 11, 14)
        );
        assert_eq!(
            civil_from_days(951_782_400_000_i64.div_euclid(86_400_000)),
            (2000, 2, 29)
        );
    }

    #[test]
    fn missing_ledger_yields_empty_summary() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("missing");
        let summary = summarize(&missing).expect("summarize missing ledger");

        assert_eq!(
            summary.totals,
            UsageTotals {
                runs: 0,
                input_tokens: 0,
                output_tokens: 0,
                cost_usd: 0.0,
                unpriced_runs: 0,
            }
        );
        assert!(summary.by_session.is_empty());
        assert!(summary.by_day.is_empty());
        assert!(summary.by_model.is_empty());
        assert_eq!(summary.skipped_lines, 0);
        assert!(!missing.exists(), "summarize must not create the directory");
    }

    #[test]
    fn a_nested_ledger_directory_is_found_from_the_data_directory() {
        let dir = tempfile::tempdir().expect("temp dir");
        let usage_dir = dir.path().join("usage");
        std::fs::create_dir_all(&usage_dir).expect("create usage dir");
        append_usage(
            &usage_dir,
            &record("s1", "openai", "gpt-4o-mini", 1_700_000_000_000, 10, 2, 0.5),
        )
        .expect("append usage");

        let from_data_dir = summarize(dir.path()).expect("summarize data dir");
        let from_ledger_dir = summarize(&usage_dir).expect("summarize ledger dir");
        assert_eq!(from_data_dir.totals.runs, 1);
        assert_eq!(from_data_dir.totals, from_ledger_dir.totals);
        assert_close(from_data_dir.totals.cost_usd, 0.5);
    }

    #[test]
    // ---- 单条记录与合计 ----
    fn single_record_fills_totals() {
        let dir = tempfile::tempdir().expect("temp dir");
        append_usage(
            dir.path(),
            &record(
                "s1",
                "openai",
                "gpt-4o-mini",
                1_700_000_000_000,
                1200,
                64,
                0.25,
            ),
        )
        .expect("append usage");

        let summary = summarize(dir.path()).expect("summarize ledger");
        assert_eq!(
            summary.totals,
            UsageTotals {
                runs: 1,
                input_tokens: 1200,
                output_tokens: 64,
                cost_usd: 0.25,
                unpriced_runs: 0,
            }
        );
        assert_eq!(summary.by_session.len(), 1);
        assert_eq!(summary.by_session[0].session_id, "s1");
        assert_eq!(summary.by_session[0].first_ts, 1_700_000_000_000);
        assert_eq!(summary.by_session[0].last_ts, 1_700_000_000_000);
        assert_eq!(summary.by_day.len(), 1);
        assert_eq!(summary.by_day[0].date, "2023-11-14");
        assert_eq!(summary.by_model.len(), 1);
        assert_eq!(summary.by_model[0].model, "gpt-4o-mini");
        assert_eq!(summary.skipped_lines, 0);
    }

    // ---- 分组维度：会话 / UTC 日 / 模型 ----
    #[test]
    fn sessions_are_grouped_and_sorted_by_last_ts() {
        let dir = tempfile::tempdir().expect("temp dir");
        let records = [
            record("alpha", "openai", "m", 1_000, 10, 1, 0.01),
            record("beta", "openai", "m", 2_000, 20, 2, 0.02),
            record("alpha", "openai", "m", 3_000, 30, 3, 0.03),
        ];
        for item in &records {
            append_usage(dir.path(), item).expect("append usage");
        }

        let summary = summarize(dir.path()).expect("summarize ledger");
        let sessions: Vec<&str> = summary
            .by_session
            .iter()
            .map(|usage| usage.session_id.as_str())
            .collect();
        assert_eq!(sessions, ["alpha", "beta"]);
        assert_eq!(summary.by_session[0].runs, 2);
        assert_eq!(summary.by_session[0].first_ts, 1_000);
        assert_eq!(summary.by_session[0].last_ts, 3_000);
        assert_eq!(summary.by_session[0].input_tokens, 40);
        assert_eq!(summary.by_session[0].output_tokens, 4);
        assert_close(summary.by_session[0].cost_usd, 0.04);
        assert_eq!(summary.by_session[1].runs, 1);
        assert_eq!(summary.by_session[1].first_ts, 2_000);
        assert_eq!(summary.by_session[1].last_ts, 2_000);
    }

    #[test]
    fn records_are_grouped_by_utc_day() {
        let dir = tempfile::tempdir().expect("temp dir");
        let records = [
            record("s", "openai", "m", 0, 1, 1, 0.0),
            record("s", "openai", "m", 86_399_999, 2, 2, 0.0),
            record("s", "openai", "m", 86_400_000, 3, 3, 0.0),
        ];
        for item in &records {
            append_usage(dir.path(), item).expect("append usage");
        }

        let summary = summarize(dir.path()).expect("summarize ledger");
        let days: Vec<(&str, u64, u64)> = summary
            .by_day
            .iter()
            .map(|usage| (usage.date.as_str(), usage.runs, usage.input_tokens))
            .collect();
        assert_eq!(days, [("1970-01-01", 2, 3), ("1970-01-02", 1, 3)]);
    }

    #[test]
    fn models_are_sorted_by_total_tokens() {
        let dir = tempfile::tempdir().expect("temp dir");
        let records = [
            record("s", "openai", "alpha", 1, 10, 5, 0.0),
            record("s", "openai", "gamma", 2, 30, 0, 0.0),
            record("s", "openai", "beta", 3, 20, 10, 0.0),
        ];
        for item in &records {
            append_usage(dir.path(), item).expect("append usage");
        }

        let summary = summarize(dir.path()).expect("summarize ledger");
        let models: Vec<&str> = summary
            .by_model
            .iter()
            .map(|usage| usage.model.as_str())
            .collect();
        assert_eq!(models, ["beta", "gamma", "alpha"]);
        assert_eq!(summary.by_model[0].input_tokens, 20);
        assert_eq!(summary.by_model[0].output_tokens, 10);
        assert_eq!(summary.by_model[2].input_tokens, 10);
    }

    // ---- 坏行、空行与浮点累加 ----
    #[test]
    fn malformed_lines_are_skipped_but_valid_records_aggregate() {
        let dir = tempfile::tempdir().expect("temp dir");
        append_usage(dir.path(), &record("s1", "openai", "m", 1_000, 10, 1, 0.01))
            .expect("append usage");
        append_raw(dir.path(), "not json\n{\"run_id\":\"broken\"}\n");
        append_usage(dir.path(), &record("s1", "openai", "m", 2_000, 20, 2, 0.02))
            .expect("append usage");

        let summary = summarize(dir.path()).expect("summarize ledger");
        assert_eq!(summary.skipped_lines, 2);
        assert_eq!(summary.totals.runs, 2);
        assert_eq!(summary.totals.input_tokens, 30);
        assert_eq!(summary.totals.output_tokens, 3);
        assert_close(summary.totals.cost_usd, 0.03);
    }

    #[test]
    fn blank_lines_are_ignored_not_skipped() {
        let dir = tempfile::tempdir().expect("temp dir");
        append_usage(dir.path(), &record("s1", "openai", "m", 1_000, 10, 1, 0.01))
            .expect("append usage");
        append_raw(dir.path(), "\n\n   \n\t\n");

        let summary = summarize(dir.path()).expect("summarize ledger");
        assert_eq!(summary.skipped_lines, 0);
        assert_eq!(summary.totals.runs, 1);
        assert_eq!(summary.totals.input_tokens, 10);
    }

    #[test]
    fn costs_accumulate_within_tolerance() {
        let dir = tempfile::tempdir().expect("temp dir");
        for cost in [0.1, 0.2, 0.3] {
            append_usage(dir.path(), &record("s1", "openai", "m", 1_000, 1, 1, cost))
                .expect("append usage");
        }

        let summary = summarize(dir.path()).expect("summarize ledger");
        assert_close(summary.totals.cost_usd, 0.6);
        assert_close(summary.by_session[0].cost_usd, 0.6);
        assert_close(summary.by_day[0].cost_usd, 0.6);
        assert_close(summary.by_model[0].cost_usd, 0.6);
    }

    // ---- 未定价记录的计数 ----
    #[test]
    fn unpriced_runs_are_counted_in_totals() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut unpriced_a = record("s1", "local", "local-model", 1_000, 10, 1, 0.0);
        unpriced_a.priced = false;
        let mut unpriced_b = record("s2", "local", "local-model", 2_000, 20, 2, 0.0);
        unpriced_b.priced = false;
        let priced = record("s3", "openai", "gpt-4o-mini", 3_000, 30, 3, 0.5);

        for item in [&unpriced_a, &unpriced_b, &priced] {
            append_usage(dir.path(), item).expect("append usage");
        }

        let summary = summarize(dir.path()).expect("summarize ledger");
        assert_eq!(summary.totals.runs, 3);
        assert_eq!(summary.totals.unpriced_runs, 2);
        assert_close(summary.totals.cost_usd, 0.5);
    }
}
