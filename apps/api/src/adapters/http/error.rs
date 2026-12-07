//! Canonical HTTP error envelope (`AD-12`):
//! `{"error": {"code": "<SCREAMING_SNAKE>", "message": "...", "retry_after_secs": <optional>}}`.

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

use crate::adapters::logging::redact_sensitive_text;
use crate::domain::error::DomainError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorBody {
    pub code: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_after_secs: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ErrorEnvelope {
    pub error: ErrorBody,
}

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub body: ErrorBody,
}

impl ApiError {
    #[must_use]
    pub fn new(
        status: StatusCode,
        code: impl Into<String>,
        message: impl Into<String>,
        retry_after_secs: Option<u64>,
    ) -> Self {
        Self {
            status,
            body: ErrorBody {
                code: code.into(),
                message: message.into(),
                retry_after_secs,
            },
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(err: DomainError) -> Self {
        match err {
            DomainError::InvalidInput(msg) => {
                Self::new(StatusCode::BAD_REQUEST, "INVALID_INPUT", msg, None)
            }
            DomainError::InvalidPrice(msg) => {
                Self::new(StatusCode::BAD_REQUEST, "INVALID_UDT_PRICE", msg, None)
            }
            DomainError::PayloadTooLarge(msg) => {
                Self::new(StatusCode::PAYLOAD_TOO_LARGE, "PAYLOAD_TOO_LARGE", msg, None)
            }
            DomainError::AntiBombRejected(msg) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "ANTI_BOMB_REJECTED",
                msg,
                None,
            ),
            DomainError::Unauthorized(msg) => {
                Self::new(StatusCode::UNAUTHORIZED, "UNAUTHORIZED", msg, None)
            }
            DomainError::Forbidden(msg) => {
                Self::new(StatusCode::FORBIDDEN, "FORBIDDEN", msg, None)
            }
            DomainError::NotFound(msg) => {
                Self::new(StatusCode::NOT_FOUND, "NOT_FOUND", msg, None)
            }
            DomainError::Conflict(msg) => {
                Self::new(StatusCode::CONFLICT, "STATE_CONFLICT", msg, None)
            }
            DomainError::AlreadyInflight(msg) => {
                Self::new(StatusCode::CONFLICT, "ALREADY_INFLIGHT", msg, None)
            }
            DomainError::RateLimited { retry_after_secs } => Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "RATE_LIMITED",
                "Too many requests; retry after backoff",
                Some(retry_after_secs),
            ),
            DomainError::WorkerBusy { retry_after_secs } => Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "WORKER_BUSY",
                "Attestation worker slot is busy; retry shortly",
                Some(retry_after_secs),
            ),
            DomainError::NotImplemented(msg) => {
                Self::new(StatusCode::NOT_IMPLEMENTED, "NOT_IMPLEMENTED", msg, None)
            }
            DomainError::UpstreamRpc(msg) => {
                tracing::error!(
                    error_detail = %redact_sensitive_text(&msg),
                    "upstream Fiber node RPC error"
                );
                Self::new(
                    StatusCode::BAD_GATEWAY,
                    "FIBER_RPC_ERROR",
                    "Upstream Fiber node RPC error",
                    None,
                )
            }
            DomainError::Storage(msg) => {
                tracing::error!(
                    error_detail = %redact_sensitive_text(&msg),
                    "blob storage backend error"
                );
                Self::new(
                    StatusCode::BAD_GATEWAY,
                    "STORAGE_ERROR",
                    "Blob storage backend error",
                    None,
                )
            }
            DomainError::ServiceUnavailable {
                message,
                retry_after_secs,
            } => {
                tracing::error!(
                    error_detail = %redact_sensitive_text(&message),
                    retry_after_secs = ?retry_after_secs,
                    "service unavailable"
                );
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "SERVICE_UNAVAILABLE",
                    "Service temporarily unavailable; retry shortly",
                    retry_after_secs,
                )
            }
            DomainError::Internal(msg) => {
                tracing::error!(
                    error_detail = %redact_sensitive_text(&msg),
                    "internal server error"
                );
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "INTERNAL_ERROR",
                    "Internal server error",
                    None,
                )
            }
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let retry_after = self.body.retry_after_secs;
        let mut resp = (
            self.status,
            super::no_store_headers(),
            Json(ErrorEnvelope { error: self.body }),
        )
            .into_response();
        if let Some(secs) = retry_after
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp
    }
}
