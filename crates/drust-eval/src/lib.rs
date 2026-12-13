//! DeepRusting agent 的离线回放评测：不需要网络或模型账号，笔记本、CI、内网都能跑。
//!
//! 本 crate 闭合最小可用的评测环：先录制模型回复，再离线回放，驱动真实 agent loop，
//! 最后对产出做断言。`ReplayProvider` 在 JSONL 夹具上实现 `LlmProvider`（一行 = 一次模型
//! 调用）；`run_case` 在临时目录里写一次性会话、跑一个 prompt 并核对 `Case`/`Expectation`；
//! `manifest_hash` 给夹具集合打指纹，证明录制没被偷偷改过。

mod temp;

pub mod case;
pub mod error;
pub mod manifest;
pub mod replay;

/// 用例执行与汇总：`run_case` 跑单个用例，`run_suite` 跑一批。
pub use case::{run_case, run_suite, Case, CaseOutcome, Expectation, SuiteReport};
/// 夹具加载与解析错误。
pub use error::EvalError;
/// 夹具集合的 sha256 指纹。
pub use manifest::manifest_hash;
/// 录制格式、回放 provider 与请求指纹。
pub use replay::{request_digest, RecordedToolCall, Recording, ReplayProvider, REPLAY_MODEL};
