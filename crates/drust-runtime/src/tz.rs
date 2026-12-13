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

    /// `TIME_ZONE_ID_DAYLIGHT`：`GetTimeZoneInformation` 在夏令时生效期间返回的
    /// 值；`windows-sys` 没有导出这个常量，只能在这里写死。
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;

    // SAFETY: 结构体是纯数据，调用只会往里写值，不会越界或持有引用。
    unsafe {
        let mut info: TIME_ZONE_INFORMATION = std::mem::zeroed();
        let id = GetTimeZoneInformation(&mut info);
        let bias = if id == TIME_ZONE_ID_DAYLIGHT {
            info.Bias.saturating_add(info.DaylightBias)
        } else {
            info.Bias.saturating_add(info.StandardBias)
        };
        // Windows 报的是「UTC 以西的分钟数」，方向与本地偏移相反，故取负。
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
