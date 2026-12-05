//! Axum HTTP router and canonical routes (`AD-1`, `AD-12`).

pub mod error;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, Request, StatusCode, header},
    response::IntoResponse,
    routing::get,
};
use tower_http::trace::TraceLayer;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::config::AppConfig;
use error::ApiError;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
}

/// Builds the Axum router with `GET /api/config`, scrubbed HTTP tracing, and canonical JSON fallbacks.
pub fn build_router(config: Arc<AppConfig>) -> Router {
    let state = AppState { config };
    let trace_layer = TraceLayer::new_for_http().make_span_with(|req: &Request<_>| {
        let scrubbed_uri = redact_sensitive_text(&req.uri().to_string());
        tracing::info_span!(
            "http_request",
            method = %req.method(),
            uri = %scrubbed_uri,
            version = ?req.version(),
        )
    });

    Router::new()
        .route("/api/config", get(get_config))
        .fallback(not_found)
        .method_not_allowed_fallback(method_not_allowed)
        .layer(trace_layer)
        .with_state(state)
}

async fn get_config(State(state): State<AppState>) -> impl IntoResponse {
    let dto = state.config.to_public_dto();
    (
        [(
            header::CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        )],
        Json(dto),
    )
}

async fn not_found() -> ApiError {
    ApiError::new(
        StatusCode::NOT_FOUND,
        "NOT_FOUND",
        "Requested API route was not found",
        None,
    )
}

async fn method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "METHOD_NOT_ALLOWED",
        "HTTP method not allowed",
        None,
    )
}
