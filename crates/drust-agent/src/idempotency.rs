//! Stable deduplication keys for tool calls.
//!
//! A resumed run may have to re-execute a call whose side effect already
//! landed: the process died after the executor returned but before the result
//! was committed, so the log cannot tell the two cases apart. The key is what
//! lets a host that honours it treat the retry as the same call, while a call
//! whose result did land keeps the recorded result and is never re-run.

use sha2::{Digest, Sha256};

/// Domain separation prefix, so a key is recognisable on the wire.
const PREFIX: &str = "idem:";

/// Deduplication key for one tool call: `idem:` plus 64 lowercase hex digits.
///
/// The key is `sha256(session_id "\n" call_id "\n" sha256_hex(arguments))`.
/// `arguments` is hashed exactly as the model produced it — the raw JSON
/// string, never re-serialised — so the whitespace or key order the model chose
/// is part of the call's identity and the same call always yields the same key.
/// The components are separated by newlines so a shifted boundary cannot make
/// two different calls collide.
///
/// The whole 64-digit digest is kept rather than a prefix: a caller compares
/// keys for equality, and a shortened digest would only trade collisions for
/// nothing.
///
/// ```
/// # use drust_agent::idempotency_key;
/// let first = idempotency_key("ses_1", "call_1", "{\"text\":\"pong\"}");
/// let again = idempotency_key("ses_1", "call_1", "{\"text\":\"pong\"}");
/// assert_eq!(first, again);
/// assert_eq!(first.len(), "idem:".len() + 64);
/// ```
pub fn idempotency_key(session_id: &str, call_id: &str, arguments: &str) -> String {
    let arguments_digest = hex::encode(Sha256::digest(arguments.as_bytes()));
    let mut hasher = Sha256::new();
    hasher.update(session_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(call_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(arguments_digest.as_bytes());
    format!("{PREFIX}{}", hex::encode(hasher.finalize()))
}
