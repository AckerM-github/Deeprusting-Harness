//! 不引入 chrono 的时间换算：Unix 毫秒 -> 本地公历时间。
//!
//! `civil_from_days` 复制自同 workspace 的 `crates/drust-telemetry/src/summary.rs`
//! （Howard Hinnant 的 `civil_from_days` 算法）。系统提示只需要「年月日时分 +
//! 星期」这一种换算，为此新增一个第三方依赖不值得。

use std::fmt;

/// 1970-01-01 为星期四；星期索引以周一为 0。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Weekday {
    /// 周一。
    Monday,
    /// 周二。
    Tuesday,
    /// 周三。
    Wednesday,
    /// 周四。
    Thursday,
    /// 周五。
    Friday,
    /// 周六。
    Saturday,
    /// 周日。
    Sunday,
}

impl Weekday {
    /// 由「距 1970-01-01 的天数」求星期（1970-01-01 是周四）。
    #[must_use]
    pub fn from_days_since_epoch(days: i64) -> Self {
        match (days + 3).rem_euclid(7) {
            0 => Self::Monday,
            1 => Self::Tuesday,
            2 => Self::Wednesday,
            3 => Self::Thursday,
            4 => Self::Friday,
            5 => Self::Saturday,
            _ => Self::Sunday,
        }
    }

    /// 中文星期名，如 `周三`。
    #[must_use]
    pub fn as_chinese(self) -> &'static str {
        match self {
            Self::Monday => "周一",
            Self::Tuesday => "周二",
            Self::Wednesday => "周三",
            Self::Thursday => "周四",
            Self::Friday => "周五",
            Self::Saturday => "周六",
            Self::Sunday => "周日",
        }
    }
}

impl fmt::Display for Weekday {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_chinese())
    }
}

/// 本地时区下的公历时间分解（到分钟）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimeParts {
    /// 公历年。
    pub year: i32,
    /// 公历月（1-12）。
    pub month: u32,
    /// 公历日（1-31）。
    pub day: u32,
    /// 时（0-23）。
    pub hour: u32,
    /// 分（0-59）。
    pub minute: u32,
    /// 星期。
    pub weekday: Weekday,
}

impl TimeParts {
    /// 把 Unix 毫秒加上时区偏移后换算成本地公历时间。
    ///
    /// `tz_offset_minutes` 为相对 UTC 的分钟偏移（东八区是 `480`）。负时间与
    /// 负偏移都用欧几里得除法处理，跨年、闰日不需要特殊判断。
    #[must_use]
    pub fn from_unix_ms(now_ms: i64, tz_offset_minutes: i32) -> Self {
        let offset_ms = i64::from(tz_offset_minutes) * 60_000;
        let local_ms = now_ms.saturating_add(offset_ms);
        let days = local_ms.div_euclid(86_400_000);
        let ms_of_day = local_ms.rem_euclid(86_400_000);

        let (year, month, day) = civil_from_days(days);
        Self {
            year: year as i32,
            month,
            day,
            hour: (ms_of_day / 3_600_000) as u32,
            minute: ((ms_of_day / 60_000) % 60) as u32,
            weekday: Weekday::from_days_since_epoch(days),
        }
    }
}

impl fmt::Display for TimeParts {
    /// 渲染为 `2026-12-02 22:30（周三）`。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}（{}）",
            self.year,
            self.month,
            self.day,
            self.hour,
            self.minute,
            self.weekday.as_chinese()
        )
    }
}

/// 把「距 1970-01-01 的天数」转成前推格里高利历的 `(年, 月, 日)`。
///
/// 算法来自 Howard Hinnant 的 `civil_from_days`，与
/// `crates/drust-telemetry/src/summary.rs` 中的同名函数一致。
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
