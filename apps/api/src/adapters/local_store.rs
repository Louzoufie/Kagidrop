//! Emergency Cut #1 local disk `BlobStore` adapter (`STORAGE_BACKEND=local`, `AD-1`, `AD-10`).

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use tokio::io::AsyncWriteExt;

use crate::adapters::blob_keys::{
    ciphertext_object_key, preview_object_key, validate_ciphertext_object_key,
    validate_object_key_for_drop, validate_preview_content_type, validate_preview_object_key,
};
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, StoredBlobRef};
use crate::domain::ports::{BlobStore, BlobStream};

const CIPHERTEXT_CONTENT_TYPE: &str = "application/octet-stream";

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Drop-safe RAII cleanup guard removing temporary staging files if an async write is aborted or cancelled.
struct TmpFileGuard(Option<PathBuf>);

impl TmpFileGuard {
    fn new(path: PathBuf) -> Self {
        Self(Some(path))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for TmpFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Local filesystem `BlobStore` backing Emergency Cut #1 (`STORAGE_BACKEND=local`).
#[derive(Debug, Clone)]
pub struct LocalBlobStore {
    root_dir: PathBuf,
}

impl LocalBlobStore {
    /// Creates a new `LocalBlobStore` rooted at `root_dir`.
    #[must_use]
    pub fn new(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    /// Returns the configured root directory for local blobs.
    #[must_use]
    pub fn root_dir(&self) -> &std::path::Path {
        &self.root_dir
    }

    /// Ensures the local blob storage root directory exists on startup.
    pub async fn ensure_root_dir(&self) -> Result<(), DomainError> {
        tokio::fs::create_dir_all(&self.root_dir)
            .await
            .map_err(|err| {
                DomainError::Storage(format!(
                    "failed to create local storage directory '{}': {err}",
                    self.root_dir.display()
                ))
            })
    }

    fn resolve_validated_path(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<PathBuf, DomainError> {
        let validated = validate_object_key_for_drop(drop_id, object_key)?;
        let mut path = self.root_dir.clone();
        for segment in validated.split('/') {
            path.push(segment);
        }
        Ok(path)
    }

    async fn write_atomic(
        &self,
        drop_id: &DropId,
        object_key: &str,
        bytes: &[u8],
    ) -> Result<(), DomainError> {
        let target_path = self.resolve_validated_path(drop_id, object_key)?;
        let parent_dir = target_path.parent().ok_or_else(|| {
            DomainError::Storage("invalid target path without parent directory".to_string())
        })?;

        tokio::fs::create_dir_all(parent_dir)
            .await
            .map_err(|err| {
                DomainError::Storage(format!(
                    "failed to create drop blob directory '{}': {err}",
                    parent_dir.display()
                ))
            })?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(".tmp-{}-{seq}", std::process::id());
        let tmp_path = parent_dir.join(tmp_name);
        let mut guard = TmpFileGuard::new(tmp_path.clone());

        let mut file = tokio::fs::File::create(&tmp_path).await.map_err(|err| {
            DomainError::Storage(format!("failed to create temp blob file: {err}"))
        })?;
        file.write_all(bytes)
            .await
            .map_err(|err| DomainError::Storage(format!("failed to write blob bytes: {err}")))?;
        file.flush()
            .await
            .map_err(|err| DomainError::Storage(format!("failed to flush blob file: {err}")))?;
        file.sync_data()
            .await
            .map_err(|err| DomainError::Storage(format!("failed to sync blob file: {err}")))?;
        drop(file);

        tokio::fs::rename(&tmp_path, &target_path)
            .await
            .map_err(|err| DomainError::Storage(format!("failed to commit blob file: {err}")))?;
        guard.disarm();
        Ok(())
    }

    async fn open_object(
        &self,
        drop_id: &DropId,
        object_key: &str,
        content_type: String,
    ) -> Result<BlobStream, DomainError> {
        let path = self.resolve_validated_path(drop_id, object_key)?;
        let file = tokio::fs::File::open(&path).await.map_err(|err| {
            if err.kind() == ErrorKind::NotFound {
                DomainError::NotFound(format!("local blob '{object_key}' not found"))
            } else {
                DomainError::Storage(format!("failed to open local blob '{object_key}': {err}"))
            }
        })?;

        let meta = file.metadata().await.map_err(|err| {
            DomainError::Storage(format!(
                "failed to stat local blob '{object_key}': {err}"
            ))
        })?;
        if !meta.is_file() {
            return Err(DomainError::NotFound(format!(
                "local blob '{object_key}' is not a regular file"
            )));
        }

        Ok(BlobStream {
            reader: Box::pin(file),
            content_type,
            content_length: Some(meta.len()),
        })
    }
}

#[async_trait]
impl BlobStore for LocalBlobStore {
    async fn put_ciphertext(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError> {
        let object_key = ciphertext_object_key(drop_id);
        self.write_atomic(drop_id, &object_key, &bytes).await?;
        let public_url = self.public_ciphertext_url(drop_id, &object_key);
        Ok(StoredBlobRef {
            object_key,
            public_url,
            content_type: CIPHERTEXT_CONTENT_TYPE.to_string(),
        })
    }

    async fn put_preview(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<StoredBlobRef, DomainError> {
        let canonical_ct = validate_preview_content_type(content_type)?;
        let object_key = preview_object_key(drop_id, canonical_ct)?;
        self.write_atomic(drop_id, &object_key, &bytes).await?;
        let public_url = self.public_preview_url(drop_id, &object_key);
        Ok(StoredBlobRef {
            object_key,
            public_url,
            content_type: canonical_ct.to_string(),
        })
    }

    async fn open_preview(
        &self,
        drop_id: &DropId,
        object_key: &str,
        content_type: &str,
    ) -> Result<BlobStream, DomainError> {
        let canonical_ct = validate_preview_content_type(content_type)?;
        let validated = validate_preview_object_key(drop_id, object_key, canonical_ct)?;
        self.open_object(drop_id, validated, canonical_ct.to_string())
            .await
    }

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError> {
        let validated = validate_ciphertext_object_key(drop_id, object_key)?;
        self.open_object(drop_id, validated, CIPHERTEXT_CONTENT_TYPE.to_string())
            .await
    }

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError> {
        let dir_path = self.root_dir.join("drops").join(drop_id.as_str());
        match tokio::fs::remove_dir_all(&dir_path).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(()),
            Err(err) => Err(DomainError::Storage(format!(
                "failed to remove local blobs for {drop_id}: {err}"
            ))),
        }
    }

    fn public_preview_url(&self, drop_id: &DropId, _object_key: &str) -> String {
        format!("/api/drops/{}/preview", drop_id.as_str())
    }

    fn public_ciphertext_url(&self, drop_id: &DropId, _object_key: &str) -> String {
        format!("/api/drops/{}/ciphertext", drop_id.as_str())
    }
}
