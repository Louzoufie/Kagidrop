use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    extract::{Path, State},
    http::{HeaderName, HeaderValue, header},
    response::{
        IntoResponse, Response,
        sse::{Event, Sse},
    },
};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::MissedTickBehavior;
use tokio_stream::wrappers::ReceiverStream;

use crate::adapters::logging::redact_sensitive_text;
use crate::application::state_coordinator::{
    DropStatusEvent, current_unix_secs, is_ttl_expired,
};
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, DropStatus};

use super::error::ApiError;
use super::{AppState, load_active_drop};

const SSE_CLIENT_SEND_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) async fn get_drop_events(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let (Some(drop_repo), Some(coordinator)) = (&state.drop_repo, &state.state_coordinator) else {
        return Err(ApiError::from(DomainError::ServiceUnavailable {
            message: "Drop events stream is not configured".to_string(),
            retry_after_secs: Some(5),
        }));
    };

    let sse_permit = state
        .sse_connection_semaphore
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError::from(DomainError::RateLimited { retry_after_secs: 5 }))?;

    let drop_id = DropId::parse(&id).map_err(|_| {
        ApiError::from(DomainError::NotFound(
            "Requested drop was not found".to_string(),
        ))
    })?;

    // Subscribe BEFORE querying SQLite snapshot so connect-window transitions are never lost (`AD-7`),
    // and capture the sequence cursor right before the read to discard pre-snapshot multi-transition history.
    let (mut broadcast_rx, _) = coordinator.subscribe_sequenced(&drop_id).await;
    let mut min_seq = coordinator.current_seq(&drop_id).await;

    let record = load_active_drop(drop_repo, &drop_id, state.config.blob_ttl_secs).await?;

    let initial_event = DropStatusEvent::from_record(&record).map_err(ApiError::from)?;
    let initial_json = serde_json::to_string(&initial_event).map_err(|err| {
        ApiError::from(DomainError::Internal(format!(
            "failed to serialize initial SSE status event: {err}"
        )))
    })?;

    let (mpsc_tx, mpsc_rx) = mpsc::channel::<Result<Event, Infallible>>(32);
    if mpsc_tx
        .try_send(Ok(Event::default().event("status").data(initial_json)))
        .is_err()
    {
        return Err(ApiError::from(DomainError::Internal(
            "failed to enqueue initial SSE status snapshot".to_string(),
        )));
    }

    if is_terminal_status(initial_event.status) {
        drop(broadcast_rx);
        drop(mpsc_tx);
        drop(sse_permit);
        return Ok(build_sse_response(mpsc_rx));
    }

    let drop_repo = Arc::clone(drop_repo);
    let coordinator = Arc::clone(coordinator);
    let blob_ttl_secs = state.config.blob_ttl_secs;
    let heartbeat_interval = coordinator.sse_heartbeat_interval();
    let created_at = record.created_at;
    let mut shutdown_rx = state.shutdown_rx.clone();

    if shutdown_rx.as_ref().is_some_and(|rx| *rx.borrow()) {
        drop(broadcast_rx);
        drop(mpsc_tx);
        drop(sse_permit);
        return Ok(build_sse_response(mpsc_rx));
    }

    tokio::spawn(async move {
        let _sse_permit = sse_permit;
        let mut last_sent = initial_event;
        let mut heartbeat = tokio::time::interval(heartbeat_interval);
        heartbeat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        heartbeat.tick().await;

        let ttl_sleep = tokio::time::sleep(ttl_remaining_duration(created_at, blob_ttl_secs));
        tokio::pin!(ttl_sleep);

        loop {
            tokio::select! {
                biased;
                () = mpsc_tx.closed() => {
                    break;
                }
                () = wait_for_shutdown(&mut shutdown_rx) => {
                    break;
                }
                _ = &mut ttl_sleep => {
                    if is_ttl_expired(created_at, blob_ttl_secs, current_unix_secs()) {
                        break;
                    }
                    let next = ttl_remaining_duration(created_at, blob_ttl_secs)
                        .max(Duration::from_millis(50));
                    ttl_sleep.as_mut().reset(tokio::time::Instant::now() + next);
                }
                recv_res = broadcast_rx.recv() => {
                    match recv_res {
                        Ok((seq, ev)) => {
                            if seq <= min_seq
                                || !should_emit_transition(&last_sent, &ev)
                            {
                                continue;
                            }
                            let Ok(json) = serde_json::to_string(&ev) else {
                                tracing::error!(drop_id = %drop_id, "failed to serialize live SSE status event");
                                break;
                            };
                            last_sent = ev;
                            if !send_sse_event_bounded(
                                &mpsc_tx,
                                Event::default().event("status").data(json),
                            )
                            .await
                            {
                                break;
                            }
                            if is_terminal_status(last_sent.status) {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(
                                drop_id = %drop_id,
                                skipped,
                                "SSE broadcast receiver lagged; resyncing from SQLite"
                            );
                            // Re-subscribe BEFORE querying SQLite so stale ring-buffer history is dropped
                            // while any transitions concurrent with the resync read are captured.
                            let (new_rx, resync_seq) = coordinator.subscribe_sequenced(&drop_id).await;
                            broadcast_rx = new_rx;
                            min_seq = resync_seq;

                            match drop_repo.get_drop(&drop_id).await {
                                Ok(Some(fresh)) => {
                                    if is_ttl_expired(fresh.created_at, blob_ttl_secs, current_unix_secs()) {
                                        break;
                                    }
                                    let resync_ev = match DropStatusEvent::from_record(&fresh) {
                                        Ok(ev) => ev,
                                        Err(err) => {
                                            let detail = redact_sensitive_text(&err.to_string());
                                            tracing::error!(
                                                drop_id = %drop_id,
                                                error = %detail,
                                                "SSE resync encountered corrupt drop record"
                                            );
                                            break;
                                        }
                                    };
                                    if should_emit_transition(&last_sent, &resync_ev) {
                                        let Ok(json) = serde_json::to_string(&resync_ev) else {
                                            tracing::error!(drop_id = %drop_id, "failed to serialize resynced SSE status event");
                                            break;
                                        };
                                        last_sent = resync_ev;
                                        if !send_sse_event_bounded(
                                            &mpsc_tx,
                                            Event::default().event("status").data(json),
                                        )
                                        .await
                                        {
                                            break;
                                        }
                                        if is_terminal_status(last_sent.status) {
                                            break;
                                        }
                                    }
                                }
                                Ok(None) => {
                                    break;
                                }
                                Err(err) => {
                                    let detail = redact_sensitive_text(&err.to_string());
                                    tracing::warn!(
                                        drop_id = %drop_id,
                                        error = %detail,
                                        "SSE resync SQLite query failed"
                                    );
                                    break;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
                _ = heartbeat.tick() => {
                    if is_ttl_expired(created_at, blob_ttl_secs, current_unix_secs()) {
                        break;
                    }
                    match mpsc_tx.try_send(Ok(Event::default().event("heartbeat").data("{}"))) {
                        Ok(()) | Err(mpsc::error::TrySendError::Full(_)) => {}
                        Err(mpsc::error::TrySendError::Closed(_)) => break,
                    }
                }
            }
        }
    });

    Ok(build_sse_response(mpsc_rx))
}

fn build_sse_response(mpsc_rx: mpsc::Receiver<Result<Event, Infallible>>) -> Response {
    let mut resp = Sse::new(ReceiverStream::new(mpsc_rx)).into_response();
    let headers = resp.headers_mut();
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-store"),
    );
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

async fn wait_for_shutdown(shutdown_rx: &mut Option<watch::Receiver<bool>>) {
    match shutdown_rx.as_mut() {
        Some(rx) => {
            if *rx.borrow() {
                return;
            }
            loop {
                if rx.changed().await.is_err() || *rx.borrow() {
                    return;
                }
            }
        }
        None => std::future::pending().await,
    }
}

fn is_terminal_status(status: DropStatus) -> bool {
    matches!(status, DropStatus::Settled | DropStatus::Cancelled)
}

fn should_emit_transition(last_sent: &DropStatusEvent, next: &DropStatusEvent) -> bool {
    if is_terminal_status(last_sent.status) || next == last_sent {
        return false;
    }
    // Suppress stale in-flight Held frame arriving after Expired has already been sent
    // (valid Epic 4 reissue only transitions Expired -> Pending, never Expired -> Held).
    if last_sent.status == DropStatus::Expired && next.status == DropStatus::Held {
        return false;
    }
    true
}

async fn send_sse_event_bounded(tx: &mpsc::Sender<Result<Event, Infallible>>, ev: Event) -> bool {
    matches!(
        tokio::time::timeout(SSE_CLIENT_SEND_TIMEOUT, tx.send(Ok(ev))).await,
        Ok(Ok(()))
    )
}

fn ttl_remaining_duration(created_at: i64, blob_ttl_secs: u64) -> Duration {
    const MAX_SLEEP_SECS: u64 = 86_400 * 365;
    let ttl_secs = i64::try_from(blob_ttl_secs).unwrap_or(i64::MAX);
    let expires_at = created_at.saturating_add(ttl_secs);
    let remaining_secs = expires_at.saturating_sub(current_unix_secs());
    if remaining_secs <= 0 {
        Duration::ZERO
    } else {
        Duration::from_secs(
            u64::try_from(remaining_secs)
                .unwrap_or(MAX_SLEEP_SECS)
                .min(MAX_SLEEP_SECS),
        )
    }
}
