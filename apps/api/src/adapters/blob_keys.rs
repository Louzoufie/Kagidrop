//! Shared canonical object-key formatting, MIME allowlist, and traversal guards for `BlobStore` adapters.

use crate::domain::error::DomainError;
use crate::domain::models::DropId;

/// Explicitly supported preview `(content_type, file_extension)` mappings (`AD-10`).
const ALLOWED_PREVIEW_TYPES: [(&str, &str); 4] = [
    ("image/webp", "webp"),
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("application/json", "json"),
];

const CANONICAL_CIPHERTEXT_FILENAME: &str = "ciphertext.bin";

fn lookup_preview_type(content_type: &str) -> Result<(&'static str, &'static str), DomainError> {
    let normalized = content_type.trim();
    ALLOWED_PREVIEW_TYPES
        .iter()
        .copied()
        .find(|(ct, _)| *ct == normalized)
        .ok_or_else(|| {
            DomainError::InvalidInput(format!("unsupported preview content type '{normalized}'"))
        })
}

/// Validates and canonicalizes a persisted preview `Content-Type`.
pub fn validate_preview_content_type(content_type: &str) -> Result<&'static str, DomainError> {
    lookup_preview_type(content_type).map(|(ct, _)| ct)
}

/// Canonical object key prefix for all blobs owned by `drop_id`.
#[must_use]
pub fn drop_prefix(drop_id: &DropId) -> String {
    format!("drops/{}/", drop_id.as_str())
}

/// Canonical object key for a drop's encrypted ciphertext blob.
#[must_use]
pub fn ciphertext_object_key(drop_id: &DropId) -> String {
    format!("drops/{}/{CANONICAL_CIPHERTEXT_FILENAME}", drop_id.as_str())
}

/// Canonical object key for a drop's preview blob (`preview.{webp,png,jpg,json}`).
pub fn preview_object_key(drop_id: &DropId, content_type: &str) -> Result<String, DomainError> {
    let (_, ext) = lookup_preview_type(content_type)?;
    Ok(format!("drops/{}/preview.{ext}", drop_id.as_str()))
}

/// Canonical fallback preview object key stem used only when failing closed in URL builders.
#[must_use]
pub fn fallback_preview_object_key(drop_id: &DropId) -> String {
    format!("drops/{}/preview", drop_id.as_str())
}

/// Validates that `object_key` strictly resides under `drops/<drop_id>/<canonical_filename>`
/// without path traversal, drive prefixes (`:`), backslashes, nested slashes, or temp/control names.
pub fn validate_object_key_for_drop<'a>(
    drop_id: &DropId,
    object_key: &'a str,
) -> Result<&'a str, DomainError> {
    let prefix = drop_prefix(drop_id);
    let Some(filename) = object_key.strip_prefix(&prefix) else {
        return Err(DomainError::InvalidInput(format!(
            "object key does not match drop prefix '{prefix}'"
        )));
    };
    if filename.contains(':')
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
        || filename.chars().any(char::is_control)
    {
        return Err(DomainError::InvalidInput(
            "invalid blob object key filename".to_string(),
        ));
    }

    let is_canonical = filename == CANONICAL_CIPHERTEXT_FILENAME
        || ALLOWED_PREVIEW_TYPES
            .iter()
            .any(|(_, ext)| filename.strip_prefix("preview.") == Some(*ext));
    if !is_canonical {
        return Err(DomainError::InvalidInput(format!(
            "non-canonical blob object key filename '{filename}'"
        )));
    }
    Ok(object_key)
}

/// Validates that `object_key` equals the exact canonical key expected for `content_type`.
pub fn validate_preview_object_key<'a>(
    drop_id: &DropId,
    object_key: &'a str,
    content_type: &str,
) -> Result<&'a str, DomainError> {
    validate_object_key_for_drop(drop_id, object_key)?;
    let expected = preview_object_key(drop_id, content_type)?;
    if object_key != expected {
        return Err(DomainError::InvalidInput(format!(
            "preview object key '{object_key}' does not match expected '{expected}'"
        )));
    }
    Ok(object_key)
}

/// Validates that `object_key` equals the exact canonical ciphertext key for `drop_id`.
pub fn validate_ciphertext_object_key<'a>(
    drop_id: &DropId,
    object_key: &'a str,
) -> Result<&'a str, DomainError> {
    validate_object_key_for_drop(drop_id, object_key)?;
    let expected = ciphertext_object_key(drop_id);
    if object_key != expected {
        return Err(DomainError::InvalidInput(format!(
            "ciphertext object key '{object_key}' does not match expected '{expected}'"
        )));
    }
    Ok(object_key)
}
