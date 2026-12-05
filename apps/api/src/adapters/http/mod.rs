//! Axum HTTP router and canonical routes (`AD-1`, `AD-12`).

pub mod error;

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderValue, header},
    response::IntoResponse,
    routing::get,
};

use crate::application::config::AppConfig;
use error::ApiError;

#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
}

/// Builds the Axum router with `GET /api/config` and canonical JSON error fallback.
pub fn build_router(config: Arc<AppConfig>) -> Router {
    let state = AppState { config };
    Router::new()
        .route("/api/config", get(get_config))
        .fallback(not_found)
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
        axum::http::StatusCode::NOT_FOUND,
        "NOT_FOUND",
        "Requested API route was not found",
        None,
    )
}
