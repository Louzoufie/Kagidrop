use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use tokio_util::io::ReaderStream;

use crate::adapters::blob_keys::validate_preview_content_type;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, StorageBackend};

use super::error::ApiError;
use super::{AppState, load_active_drop};

const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy)]
enum LocalBlobKind {
    Preview,
    Ciphertext,
}

pub(super) async fn get_drop_preview(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    serve_local_blob(state, id, LocalBlobKind::Preview).await
}

pub(super) async fn get_drop_ciphertext(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    serve_local_blob(state, id, LocalBlobKind::Ciphertext).await
}

async fn serve_local_blob(
    state: AppState,
    raw_id: String,
    kind: LocalBlobKind,
) -> Result<Response, ApiError> {
    if state.config.storage_backend != StorageBackend::Local {
        return Err(ApiError::from(DomainError::NotFound(
            "Local blob delivery is disabled when STORAGE_BACKEND != local".to_string(),
        )));
    }

    let (Some(blob_store), Some(drop_repo)) = (&state.blob_store, &state.drop_repo) else {
        return Err(ApiError::from(DomainError::NotFound(
            "Requested drop blob was not found".to_string(),
        )));
    };

    let drop_id = DropId::parse(&raw_id).map_err(|_| {
        ApiError::from(DomainError::NotFound(
            "Requested drop was not found".to_string(),
        ))
    })?;

    let record = load_active_drop(drop_repo, &drop_id, state.config.blob_ttl_secs).await?;

    let blob_stream = match kind {
        LocalBlobKind::Preview => {
            let canonical_ct = validate_preview_content_type(&record.preview_content_type)
                .map_err(|err| ApiError::from(DomainError::Internal(err.to_string())))?;
            blob_store
                .open_preview(&drop_id, &record.preview_object_key, canonical_ct)
                .await
                .map_err(map_persisted_blob_open_err)?
        }
        LocalBlobKind::Ciphertext => blob_store
            .open_ciphertext(&drop_id, &record.ciphertext_object_key)
            .await
            .map_err(map_persisted_blob_open_err)?,
    };

    let content_type_header = HeaderValue::from_str(&blob_stream.content_type).map_err(|err| {
        ApiError::from(DomainError::Internal(format!(
            "invalid persisted content_type '{}': {err}",
            blob_stream.content_type
        )))
    })?;

    let mut headers = HeaderMap::new();
    headers.insert(header::CONTENT_TYPE, content_type_header);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));

    if let Some(len) = blob_stream.content_length
        && let Ok(len_header) = HeaderValue::from_str(&len.to_string())
    {
        headers.insert(header::CONTENT_LENGTH, len_header);
    }

    if matches!(kind, LocalBlobKind::Ciphertext)
        && let Ok(disposition) = HeaderValue::from_str(&format!(
            "attachment; filename=\"{}.enc\"",
            drop_id.as_str()
        ))
    {
        headers.insert(header::CONTENT_DISPOSITION, disposition);
    }

    let stream = ReaderStream::with_capacity(blob_stream.reader, BLOB_STREAM_CHUNK_BYTES);
    Ok((StatusCode::OK, headers, Body::from_stream(stream)).into_response())
}

fn map_persisted_blob_open_err(err: DomainError) -> ApiError {
    match err {
        DomainError::InvalidInput(msg) => ApiError::from(DomainError::Internal(msg)),
        other => ApiError::from(other),
    }
}
