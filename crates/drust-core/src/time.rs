use std::time::{SystemTime, UNIX_EPOCH};

/// Current wall clock in UTC epoch milliseconds.
///
/// The only place in the crate that reads the clock: callers that must be
/// deterministic (folding, replay, planning) take a timestamp as an argument
/// instead of calling this.
pub fn now_ms() -> i64 {
    match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(delta) => delta.as_millis() as i64,
        // A clock before the unix epoch is not representable in the log's
        // non-negative millisecond domain; saturate instead of panicking.
        Err(_) => 0,
    }
}
