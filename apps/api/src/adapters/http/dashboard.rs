//! Dashboard telemetry and Emergency Cut #2 manual channel reset HTTP handlers
//! (`FR-15`, `FR-16`, `AD-1`, `AD-9`, `AD-12`).

use std::net::SocketAddr;
use std::sync::Arc;

use axum::{
    Extension, Json,
    body::Body,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};

use crate::application::telemetry_service::TelemetryService;
use crate::domain::error::DomainError;

use super::AppState;
use super::error::ApiError;
use super::rate_limit::extract_client_ip;

fn require_telemetry_service(state: &AppState) -> Result<&Arc<TelemetryService>, ApiError> {
    state.telemetry_service.as_ref().ok_or_else(|| {
        ApiError::from(DomainError::ServiceUnavailable {
            message: "Telemetry service is not configured".to_string(),
            retry_after_secs: Some(5),
        })
    })
}

pub(super) async fn get_telemetry(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
) -> Result<Response, ApiError> {
    let telemetry_service = require_telemetry_service(&state)?;
    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.telemetry_rate_limiter.check(client_ip).await?;
    let _permit = state
        .telemetry_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::from(DomainError::RateLimited { retry_after_secs: 5 }))?;

    let snapshot = telemetry_service.snapshot().await?;
    Ok((StatusCode::OK, super::no_store_headers(), Json(snapshot)).into_response())
}

pub(super) async fn reset_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    connect_info: Option<Extension<ConnectInfo<SocketAddr>>>,
    body: Body,
) -> Result<Response, ApiError> {
    let telemetry_service = require_telemetry_service(&state)?;

    let client_ip = extract_client_ip(&headers, connect_info.map(|ext| ext.0.0));
    state.lifecycle_rate_limiter.check(client_ip).await?;

    super::drops::parse_empty_json_object_body(body, "reset-channels").await?;

    let result = telemetry_service.execute_manual_reset_channels().await?;
    Ok((StatusCode::OK, super::no_store_headers(), Json(result)).into_response())
}
