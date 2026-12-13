//! 本地时区偏移：让系统提示里的时间是人看到的时间，而不是 UTC。
//!
//! Windows 上问 `GetTimeZoneInformation`；其它平台返回 0（UTC），不引入
//! 额外的时区数据库依赖。这段逻辑原先在 `drust-headless` 里，运行时也需要
//! 它渲染默认提示，因此复制过来（headless 依赖 runtime，不能反向引用）。

/// 本地时间相对 UTC 的偏移，单位为分钟（东八区是 `480`）。
pub fn local_offset_minutes() -> i32 {
    #[cfg(windows)]
    {
        windows_offset_minutes()
    }
    #[cfg(not(windows))]
    {
        0
    }
}

#[cfg(windows)]
fn windows_offset_minutes() -> i32 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    /// `TIME_ZONE_ID_DAYLIGHT`: the value `GetTimeZoneInformation` returns while
    /// daylight saving time is in effect. `windows-sys` does not export the
    /// constant, so it is spelled out here.
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    // SAFETY: the struct is plain old data and the call only writes into it.
    unsafe {
        let mut info: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let id = GetTimeZoneInformation(&mut info);
        let bias = if id == TIME_ZONE_ID_DAYLIGHT {
            info.Bias.saturating_add(info.DaylightBias)
        } else {
            info.Bias.saturating_add(info.StandardBias)
        };
        // Windows reports minutes west of UTC, so the sign flips.
        bias.saturating_neg()
    }
}

#[cfg(test)]
mod tests {
    use super::local_offset_minutes;

    #[test]
    fn the_offset_is_within_a_day() {
        let offset = local_offset_minutes();
        assert!(
            (-12 * 60..=14 * 60).contains(&offset),
            "offset {offset} is not a plausible time zone"
        );
    }
}
