//! Cloudflare R2 `BlobStore` adapter (`aws-sdk-s3 1.161.0`) with `WhenRequired` checksum overrides (`AD-1`, `AD-10`).

use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use aws_sdk_s3::Client;
use aws_sdk_s3::config::timeout::TimeoutConfig;
use aws_sdk_s3::config::{
    BehaviorVersion, Credentials, Region, RequestChecksumCalculation, ResponseChecksumValidation,
    http::HttpResponse,
};
use aws_sdk_s3::error::SdkError;
use aws_sdk_s3::primitives::ByteStream;
use reqwest::Url;
use zeroize::Zeroizing;

use crate::adapters::blob_keys::{
    ciphertext_object_key, drop_prefix, fallback_preview_object_key, preview_object_key,
    validate_ciphertext_object_key, validate_object_key_for_drop, validate_preview_content_type,
    validate_preview_object_key,
};
use crate::application::config::AppConfig;
use crate::domain::error::DomainError;
use crate::domain::models::{DropId, StoredBlobRef};
use crate::domain::ports::{BlobStore, BlobStream};

const DEFAULT_R2_REGION: &str = "auto";
const CIPHERTEXT_CONTENT_TYPE: &str = "application/octet-stream";
const BLOB_CACHE_CONTROL: &str = "no-store";
const R2_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const R2_READ_TIMEOUT: Duration = Duration::from_secs(30);
const R2_OPERATION_TIMEOUT: Duration = Duration::from_secs(120);

/// Configuration required to instantiate `R2BlobStore`.
#[derive(Clone)]
pub struct R2Config {
    pub bucket: String,
    pub endpoint: String,
    pub public_origin: String,
    pub access_key_id: Zeroizing<String>,
    pub secret_access_key: Zeroizing<String>,
    pub region: String,
}

impl R2Config {
    /// Builds `R2Config` from validated fields using `"auto"` as the default R2 region.
    #[must_use]
    pub fn new(
        bucket: impl Into<String>,
        endpoint: impl Into<String>,
        public_origin: impl Into<String>,
        access_key_id: impl Into<String>,
        secret_access_key: impl Into<String>,
    ) -> Self {
        Self {
            bucket: bucket.into(),
            endpoint: endpoint.into(),
            public_origin: public_origin.into(),
            access_key_id: Zeroizing::new(access_key_id.into()),
            secret_access_key: Zeroizing::new(secret_access_key.into()),
            region: DEFAULT_R2_REGION.to_string(),
        }
    }

    fn normalized(self) -> Self {
        let region_trimmed = self.region.trim();
        let region = if region_trimmed.is_empty() {
            DEFAULT_R2_REGION.to_string()
        } else {
            region_trimmed.to_string()
        };
        Self {
            bucket: self.bucket.trim().to_string(),
            endpoint: self.endpoint.trim().trim_end_matches('/').to_string(),
            public_origin: self.public_origin.trim().trim_end_matches('/').to_string(),
            access_key_id: Zeroizing::new(self.access_key_id.trim().to_string()),
            secret_access_key: Zeroizing::new(self.secret_access_key.trim().to_string()),
            region,
        }
    }
}

impl fmt::Debug for R2Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("R2Config")
            .field("bucket", &self.bucket)
            .field("endpoint", &self.endpoint)
            .field("public_origin", &self.public_origin)
            .field("access_key_id", &"[REDACTED]")
            .field("secret_access_key", &"[REDACTED]")
            .field("region", &self.region)
            .finish()
    }
}

/// Cloudflare R2 `BlobStore` implementation backed by `aws-sdk-s3 1.161.0`.
#[derive(Clone)]
pub struct R2BlobStore {
    client: Client,
    s3_config: aws_sdk_s3::Config,
    bucket: String,
    public_origin: String,
}

impl fmt::Debug for R2BlobStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("R2BlobStore")
            .field("bucket", &self.bucket)
            .field("public_origin", &self.public_origin)
            .finish()
    }
}

impl R2BlobStore {
    /// Builds the `aws_sdk_s3::Config` enforcing `WhenRequired` checksum flags and HTTP timeouts for R2 (`AD-10`).
    #[must_use]
    pub fn build_s3_config(cfg: &R2Config) -> aws_sdk_s3::Config {
        let region = if cfg.region.trim().is_empty() {
            DEFAULT_R2_REGION
        } else {
            cfg.region.trim()
        };
        let credentials = Credentials::new(
            cfg.access_key_id.trim(),
            cfg.secret_access_key.trim(),
            None,
            None,
            "kagidrop-r2",
        );
        let timeout_config = TimeoutConfig::builder()
            .connect_timeout(R2_CONNECT_TIMEOUT)
            .read_timeout(R2_READ_TIMEOUT)
            .operation_timeout(R2_OPERATION_TIMEOUT)
            .build();

        aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::v2026_11_17())
            .region(Region::new(region.to_string()))
            .endpoint_url(cfg.endpoint.trim().trim_end_matches('/'))
            .force_path_style(true)
            .credentials_provider(credentials)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .timeout_config(timeout_config)
            .build()
    }

    /// Creates a new `R2BlobStore` client from explicit `R2Config`.
    pub fn new(cfg: R2Config) -> Result<Self, DomainError> {
        let cfg = cfg.normalized();

        if cfg.bucket.is_empty() {
            return Err(DomainError::Storage("R2_BUCKET cannot be empty".to_string()));
        }
        validate_r2_http_url(&cfg.endpoint, "R2_ENDPOINT")?;
        validate_r2_http_url(&cfg.public_origin, "R2_PUBLIC_ORIGIN")?;

        if cfg.access_key_id.is_empty() || cfg.secret_access_key.is_empty() {
            return Err(DomainError::Storage(
                "R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY are required for STORAGE_BACKEND=r2"
                    .to_string(),
            ));
        }

        let s3_config = Self::build_s3_config(&cfg);
        let client = Client::from_conf(s3_config.clone());

        Ok(Self {
            client,
            s3_config,
            bucket: cfg.bucket,
            public_origin: cfg.public_origin,
        })
    }

    /// Creates `R2BlobStore` from validated `AppConfig`.
    pub fn from_app_config(config: &AppConfig) -> Result<Self, DomainError> {
        let bucket = config
            .r2_bucket
            .clone()
            .ok_or_else(|| DomainError::Storage("missing R2_BUCKET configuration".to_string()))?;
        let endpoint = config
            .r2_endpoint
            .clone()
            .ok_or_else(|| DomainError::Storage("missing R2_ENDPOINT configuration".to_string()))?;
        let public_origin = config.r2_public_origin.clone().ok_or_else(|| {
            DomainError::Storage("missing R2_PUBLIC_ORIGIN configuration".to_string())
        })?;
        let access_key_id = config.r2_access_key_id.clone().ok_or_else(|| {
            DomainError::Storage(
                "missing R2_ACCESS_KEY_ID (or AWS_ACCESS_KEY_ID) for STORAGE_BACKEND=r2"
                    .to_string(),
            )
        })?;
        let secret_access_key = config.r2_secret_access_key.clone().ok_or_else(|| {
            DomainError::Storage(
                "missing R2_SECRET_ACCESS_KEY (or AWS_SECRET_ACCESS_KEY) for STORAGE_BACKEND=r2"
                    .to_string(),
            )
        })?;

        Self::new(R2Config {
            bucket,
            endpoint,
            public_origin,
            access_key_id,
            secret_access_key,
            region: DEFAULT_R2_REGION.to_string(),
        })
    }

    /// Returns the underlying `aws_sdk_s3::Config` for startup/integration verification.
    #[must_use]
    pub fn s3_config(&self) -> &aws_sdk_s3::Config {
        &self.s3_config
    }

    async fn put_object_bytes(
        &self,
        object_key: &str,
        bytes: Vec<u8>,
        content_type: &str,
    ) -> Result<(), DomainError> {
        self.client
            .put_object()
            .bucket(&self.bucket)
            .key(object_key)
            .content_type(content_type)
            .cache_control(BLOB_CACHE_CONTROL)
            .body(ByteStream::from(bytes))
            .send()
            .await
            .map_err(|err| DomainError::Storage(format!("R2 put_object failed: {err}")))?;
        Ok(())
    }

    async fn open_validated_object(
        &self,
        key: &str,
        content_type: String,
    ) -> Result<BlobStream, DomainError> {
        let resp = self
            .client
            .get_object()
            .bucket(&self.bucket)
            .key(key)
            .send()
            .await
            .map_err(|err| map_get_object_error(err, key))?;

        let content_length = resp.content_length().and_then(|len| u64::try_from(len).ok());

        Ok(BlobStream {
            reader: Box::pin(resp.body.into_async_read()),
            content_type,
            content_length,
        })
    }

    fn build_public_url(&self, object_key: &str) -> String {
        format!("{}/{}", self.public_origin, object_key.trim_start_matches('/'))
    }
}

#[async_trait]
impl BlobStore for R2BlobStore {
    async fn put_ciphertext(
        &self,
        drop_id: &DropId,
        bytes: Vec<u8>,
    ) -> Result<StoredBlobRef, DomainError> {
        let object_key = ciphertext_object_key(drop_id);
        self.put_object_bytes(&object_key, bytes, CIPHERTEXT_CONTENT_TYPE)
            .await?;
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
        self.put_object_bytes(&object_key, bytes, canonical_ct)
            .await?;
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
        let key = validate_preview_object_key(drop_id, object_key, canonical_ct)?;
        self.open_validated_object(key, canonical_ct.to_string())
            .await
    }

    async fn open_ciphertext(
        &self,
        drop_id: &DropId,
        object_key: &str,
    ) -> Result<BlobStream, DomainError> {
        let key = validate_ciphertext_object_key(drop_id, object_key)?;
        self.open_validated_object(key, CIPHERTEXT_CONTENT_TYPE.to_string())
            .await
    }

    async fn delete_drop_blobs(&self, drop_id: &DropId) -> Result<(), DomainError> {
        let prefix = drop_prefix(drop_id);
        let mut continuation_token: Option<String> = None;

        loop {
            let mut req = self
                .client
                .list_objects_v2()
                .bucket(&self.bucket)
                .prefix(&prefix);
            if let Some(token) = continuation_token.take() {
                req = req.continuation_token(token);
            }
            let page = req.send().await.map_err(|err| {
                DomainError::Storage(format!("R2 list_objects_v2 failed for {drop_id}: {err}"))
            })?;

            // Use individual delete_object calls rather than delete_objects so R2 never requires
            // batch Content-MD5 / CRC32 headers beyond WhenRequired semantics.
            for obj in page.contents() {
                if let Some(key) = obj.key() {
                    self.client
                        .delete_object()
                        .bucket(&self.bucket)
                        .key(key)
                        .send()
                        .await
                        .map_err(|err| {
                            DomainError::Storage(format!(
                                "R2 delete_object failed for '{key}': {err}"
                            ))
                        })?;
                }
            }

            if page.is_truncated().unwrap_or(false) {
                let Some(next) = page.next_continuation_token() else {
                    return Err(DomainError::Storage(format!(
                        "R2 list_objects_v2 truncated without continuation token for {drop_id}"
                    )));
                };
                continuation_token = Some(next.to_string());
            } else {
                break;
            }
        }

        Ok(())
    }

    fn public_preview_url(&self, drop_id: &DropId, object_key: &str) -> String {
        match validate_object_key_for_drop(drop_id, object_key) {
            Ok(valid) => self.build_public_url(valid),
            Err(err) => {
                tracing::warn!(
                    drop_id = %drop_id,
                    error = %err,
                    "invalid preview object_key rejected in public_preview_url; falling back to canonical drop prefix"
                );
                self.build_public_url(&fallback_preview_object_key(drop_id))
            }
        }
    }

    fn public_ciphertext_url(&self, drop_id: &DropId, object_key: &str) -> String {
        match validate_ciphertext_object_key(drop_id, object_key) {
            Ok(valid) => self.build_public_url(valid),
            Err(err) => {
                tracing::warn!(
                    drop_id = %drop_id,
                    error = %err,
                    "invalid ciphertext object_key rejected in public_ciphertext_url; falling back to canonical ciphertext key"
                );
                self.build_public_url(&ciphertext_object_key(drop_id))
            }
        }
    }
}

fn validate_r2_http_url(raw: &str, name: &str) -> Result<(), DomainError> {
    if raw.is_empty() {
        return Err(DomainError::Storage(format!("{name} cannot be empty")));
    }
    let parsed = Url::parse(raw)
        .map_err(|err| DomainError::Storage(format!("invalid {name} URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(DomainError::Storage(format!(
            "{name} must use http:// or https://"
        )));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(DomainError::Storage(format!(
            "{name} must include a hostname"
        )));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DomainError::Storage(format!(
            "{name} must not contain embedded credentials"
        )));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(DomainError::Storage(format!(
            "{name} must not contain query parameters or fragments"
        )));
    }
    Ok(())
}

fn map_get_object_error(
    err: SdkError<aws_sdk_s3::operation::get_object::GetObjectError, HttpResponse>,
    key: &str,
) -> DomainError {
    match &err {
        SdkError::ServiceError(ctx)
            if ctx.err().is_no_such_key() || ctx.raw().status().as_u16() == 404 =>
        {
            DomainError::NotFound(format!("blob '{key}' not found"))
        }
        SdkError::ResponseError(ctx) if ctx.raw().status().as_u16() == 404 => {
            DomainError::NotFound(format!("blob '{key}' not found"))
        }
        _ => DomainError::Storage(format!("R2 get_object failed for '{key}': {err}")),
    }
}
