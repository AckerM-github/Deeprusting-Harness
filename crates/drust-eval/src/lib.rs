//! Offline replay evaluation for the DeepRusting agent.
//!
//! The crate closes the smallest useful evaluation loop: record model replies
//! once, replay them without a network, drive the real agent loop, and assert on
//! what came out.
//!
//! Three pieces fit together:
//!
//! - ReplayProvider implements drust_llm::LlmProvider on top of a JSONL
//!   fixture; one line is one model call.
//! - run_case writes a throwaway session under the system temp directory,
//!   runs one prompt through drust_agent::AgentLoop, and checks a Case and its
//!   Expectation.
//! - manifest_hash fingerprints a fixture set so a suite can prove the
//!   recordings were not edited behind its back.
//!
//! Nothing here needs a network or a model account, so the same suite runs on a
//! laptop, in CI, and behind a firewall.

mod temp;

pub mod case;
pub mod error;
pub mod manifest;
pub mod replay;

pub use case::{run_case, run_suite, Case, CaseOutcome, Expectation, SuiteReport};
pub use error::EvalError;
pub use manifest::manifest_hash;
pub use replay::{request_digest, RecordedToolCall, Recording, ReplayProvider, REPLAY_MODEL};
