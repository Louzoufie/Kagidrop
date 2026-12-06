//! Domain-level errors mapped deterministically to the canonical HTTP error envelope.

use thiserror::Error;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("invalid UDT price: {0}")]
    InvalidPrice(String),

    #[error("payload exceeds active upload limit: {0}")]
    PayloadTooLarge(String),

    #[error("payload rejected by anti-bomb validation: {0}")]
    AntiBombRejected(String),

    #[error("unauthorized: {0}")]
    Unauthorized(String),

    #[error("forbidden: {0}")]
    Forbidden(String),

    #[error("resource not found: {0}")]
    NotFound(String),

    #[error("state conflict: {0}")]
    Conflict(String),

    #[error("payment already inflight: {0}")]
    AlreadyInflight(String),

    #[error("rate limit exceeded")]
    RateLimited { retry_after_secs: u64 },

    #[error("attestation worker busy")]
    WorkerBusy { retry_after_secs: u64 },

    #[error("operation not implemented or disabled: {0}")]
    NotImplemented(String),

    #[error("upstream Fiber RPC error: {0}")]
    UpstreamRpc(String),

    #[error("blob storage error: {0}")]
    Storage(String),

    #[error("service unavailable: {message}")]
    ServiceUnavailable {
        message: String,
        retry_after_secs: Option<u64>,
    },

    #[error("internal error: {0}")]
    Internal(String),
}
