use std::time::{SystemTime, UNIX_EPOCH};

/// 当前 UTC 墙上时钟，epoch 毫秒。
///
/// 本 crate 里唯一读取时钟的地方：要求确定性的调用方（fold、replay、planning）
/// 应把时间戳作为参数传入，而不是调用这里。日志要求毫秒 i64 且非负。
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(delta) => delta.as_millis() as i64,
        // unix epoch 之前的时钟无法用日志的非负毫秒域表示；这里饱和为 0
        // 而不是 panic，因为时间戳异常不该让整个会话崩溃。
        Err(_) => 0,
    }
}
