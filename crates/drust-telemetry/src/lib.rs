//! 会话事实日志之外的旁路遥测：trace 与 usage。
//!
//! 会话正文写入 `sessions/*.jsonl`，那是唯一的事实来源，可以完整回放；因此它
//! 同时也是最容易顺手写下原始 prompt 与回复的地方。本 crate 的 trace 与 usage
//! 必须与正文**物理分离**，trace 里只允许出现 hash、计数、时延和 id，绝不落正文。
//!
//! 这样约束的理由：
//!
//! 1. **生命周期不同**：正文是长期事实，需要长期保留并可回放；trace 和 usage
//!    只是观测与计费数据，可以按保留策略丢弃、轮转或聚合。
//! 2. **可分享性不同**：trace 和 usage 常被导出、上传到观测平台、贴进 issue 或
//!    用于跨会话统计。一旦带上正文，就等于把用户数据复制到了事实日志之外。
//! 3. **隐私边界清晰**：正文只存在于会话文件一处，删除或加密会话即可覆盖全部
//!    敏感内容；旁路文件只含不可逆的 hash，泄露也不暴露内容。
//! 4. **体积与成本不同**：逐调用时延、token 计数与 hash 的写入频率和体量远高于
//!    正文；混写会拖慢正文的回放与检索。
//!
//! 本 crate 只负责写入这两类旁路文件，不依赖 provider、工具或异步运行时。
//!
//! The usage ledger written by [`append_usage`] is the billing source of
//! truth. [`summarize`] only reads that ledger (a pure projection of it) and
//! never writes to it or creates any file.

mod error;
mod hash;
mod price;
mod summary;
mod trace;
mod usage;

pub use error::{Result, TelemetryError};
pub use hash::hash_text;
pub use price::{builtin, Price, PriceTable};
pub use summary::{summarize, DayUsage, ModelUsage, SessionUsage, UsageSummary, UsageTotals};
pub use trace::{TraceEvent, TraceWriter};
pub use usage::{append_usage, UsageRecord};
