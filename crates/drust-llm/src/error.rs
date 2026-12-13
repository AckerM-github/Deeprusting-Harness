use thiserror::Error;

/// Everything a model provider can fail with.
#[derive(Debug, Error)]
pub enum LlmError {
    /// The request could not be built or handed to the transport layer.
    #[error("http error: {0}")]
    Http(String),
    /// The provider answered with a non-success status code.
    #[error("provider returned status {code}: {body}")]
    Status {
        /// HTTP status code.
        code: u16,
        /// Response body, truncated for readability.
        body: String,
    },
    /// A response chunk did not parse into the expected shape.
    #[error("decode error: {0}")]
    Decode(String),
    /// The provider or request configuration violates the wire contract.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// The transport failed below the HTTP status layer (connection, body read).
    #[error("transport error: {0}")]
    Transport(String),
    /// The consumer dropped the event receiver, so streaming stopped.
    #[error("model stream cancelled")]
    Cancelled,
    /// No provider is registered under the requested spec kind.
    #[error("unknown provider kind {kind:?}: known kinds are {}", known.join(", "))]
    UnknownProvider {
        /// The requested kind, exactly as it appeared in the spec.
        kind: String,
        /// Every kind that is registered, sorted.
        known: Vec<String>,
    },
}
