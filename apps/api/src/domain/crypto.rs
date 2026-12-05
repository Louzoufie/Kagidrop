//! Cryptographic key separation, in-place AES-256-GCM encryption, and constant-time token verification (`FR-3`, `AD-5`, `AD-6`).

use std::fmt;

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::domain::error::DomainError;

/// Canonical HKDF-SHA256 `info` label shared with browser WebCrypto (`AD-5`, `AD-11`).
pub const HKDF_INFO_AES_256_GCM_V1: &[u8] = b"kagidrop-aes-256-gcm-v1";

/// AES-256-GCM nonce length in bytes (`96` bits).
pub const AES_GCM_NONCE_LEN: usize = 12;

/// AES-256-GCM authentication tag length in bytes (`128` bits).
pub const AES_GCM_TAG_LEN: usize = 16;

/// Combined per-ciphertext framing overhead (`12 B` nonce + `16 B` tag).
pub const AES_GCM_OVERHEAD_BYTES: usize = AES_GCM_NONCE_LEN + AES_GCM_TAG_LEN;

/// Preimage `K` length in bytes (`256` bits).
pub const PREIMAGE_LEN: usize = 32;

/// URL-fragment salt `#s` length in bytes (`128` bits -> `22` unpadded base64url chars).
pub const SALT_LEN: usize = 16;

/// Unpadded base64url character length of a 16-byte `#s` salt.
pub const SALT_B64URL_LEN: usize = 22;

/// Raw Seller management token length in bytes (`256` bits).
pub const SELLER_TOKEN_BYTES: usize = 32;

/// Per-drop cryptographic secrets generated in volatile RAM.
pub struct DropSecrets {
    pub preimage_k: Zeroizing<[u8; PREIMAGE_LEN]>,
    pub payment_hash_hex: String,
    pub salt: Zeroizing<[u8; SALT_LEN]>,
    pub salt_b64url: Zeroizing<String>,
    pub seller_token: Zeroizing<String>,
    pub seller_token_hash_hex: String,
}

impl fmt::Debug for DropSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DropSecrets")
            .field("preimage_k", &"[REDACTED]")
            .field("payment_hash_hex", &self.payment_hash_hex)
            .field("salt", &"[REDACTED]")
            .field("salt_b64url", &"[REDACTED]")
            .field("seller_token", &"[REDACTED]")
            .field("seller_token_hash_hex", &self.seller_token_hash_hex)
            .finish()
    }
}

/// Computes lowercase 64-char hex `SHA-256(bytes)`.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Fills a fixed-size `Zeroizing<[u8; N]>` buffer directly from the OS CSPRNG.
pub fn generate_random_bytes<const N: usize>() -> Result<Zeroizing<[u8; N]>, DomainError> {
    let mut buf = Zeroizing::new([0u8; N]);
    aes_gcm::aead::common::getrandom::fill(&mut *buf)
        .map_err(|err| DomainError::Internal(format!("OS CSPRNG failure: {err}")))?;
    Ok(buf)
}

/// Encodes a 16-byte `#s` salt into a 22-character unpadded base64url string.
#[must_use]
pub fn encode_salt_b64url(salt: &[u8; SALT_LEN]) -> Zeroizing<String> {
    Zeroizing::new(URL_SAFE_NO_PAD.encode(salt))
}

/// Decodes and strictly validates a 22-character unpadded base64url `#s` salt (`16` bytes).
pub fn decode_salt_b64url(raw: &str) -> Result<Zeroizing<[u8; SALT_LEN]>, DomainError> {
    if raw.len() != SALT_B64URL_LEN {
        return Err(DomainError::InvalidInput(format!(
            "salt_b64url must be {SALT_B64URL_LEN} unpadded base64url characters, got {}",
            raw.len()
        )));
    }
    let decoded = Zeroizing::new(
        URL_SAFE_NO_PAD
            .decode(raw.as_bytes())
            .map_err(|err| DomainError::InvalidInput(format!("invalid base64url salt: {err}")))?,
    );
    if decoded.len() != SALT_LEN {
        return Err(DomainError::InvalidInput(format!(
            "decoded salt must be {SALT_LEN} bytes, got {}",
            decoded.len()
        )));
    }
    let mut out = Zeroizing::new([0u8; SALT_LEN]);
    out.copy_from_slice(&decoded);
    Ok(out)
}

/// Generates fresh CSPRNG `K`, `s`, `seller_token`, and their deterministic hashes.
pub fn generate_drop_secrets() -> Result<DropSecrets, DomainError> {
    let preimage_k = generate_random_bytes::<PREIMAGE_LEN>()?;
    let payment_hash_hex = sha256_hex(&*preimage_k);

    let salt = generate_random_bytes::<SALT_LEN>()?;
    let salt_b64url = encode_salt_b64url(&salt);

    let raw_token = generate_random_bytes::<SELLER_TOKEN_BYTES>()?;
    let seller_token = Zeroizing::new(URL_SAFE_NO_PAD.encode(*raw_token));
    let seller_token_hash_hex = sha256_hex(seller_token.as_bytes());

    Ok(DropSecrets {
        preimage_k,
        payment_hash_hex,
        salt,
        salt_b64url,
        seller_token,
        seller_token_hash_hex,
    })
}

/// Derives the `AES-256-GCM` symmetric key via `HKDF-SHA256(ikm = K, salt = s, info = "kagidrop-aes-256-gcm-v1")`.
pub fn derive_aes_key(
    preimage_k: &[u8; PREIMAGE_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<Zeroizing<[u8; 32]>, DomainError> {
    let hk = Hkdf::<Sha256>::new(Some(salt.as_slice()), preimage_k.as_slice());
    let mut k_aes = Zeroizing::new([0u8; 32]);
    hk.expand(HKDF_INFO_AES_256_GCM_V1, k_aes.as_mut())
        .map_err(|err| DomainError::Internal(format!("HKDF-SHA256 key expansion failed: {err}")))?;
    Ok(k_aes)
}

/// Encrypts `plaintext_buf` in-place via `AeadInOut::encrypt_in_place` with empty AAD `b""`,
/// prepending a fresh 12-byte random nonce and wiping `plaintext_buf` + derived `K_aes` before returning
/// `(nonce || ciphertext || tag, ciphertext_sha256_hex)`.
pub fn encrypt_in_place_with_nonce(
    plaintext_buf: &mut Zeroizing<Vec<u8>>,
    preimage_k: &[u8; PREIMAGE_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<(Vec<u8>, String), DomainError> {
    let k_aes = derive_aes_key(preimage_k, salt)?;
    let nonce_bytes = generate_random_bytes::<AES_GCM_NONCE_LEN>()?;
    let nonce = Nonce::try_from(nonce_bytes.as_slice())
        .map_err(|err| DomainError::Internal(format!("invalid AES-GCM nonce length: {err}")))?;

    let cipher = Aes256Gcm::new_from_slice(k_aes.as_slice())
        .map_err(|err| DomainError::Internal(format!("AES-256-GCM initialization failed: {err}")))?;

    let plaintext_len = plaintext_buf.len();
    let required_cap = plaintext_len
        .checked_add(AES_GCM_OVERHEAD_BYTES)
        .ok_or_else(|| DomainError::Internal("ciphertext allocation size overflow".to_string()))?;

    // If caller did not pre-reserve nonce+tag headroom, relocate into a new Zeroizing buffer via
    // fallible reservation and explicitly zeroize the previous allocation before freeing it.
    if plaintext_buf.capacity() < required_cap {
        let mut raw_vec = Vec::new();
        raw_vec.try_reserve_exact(required_cap).map_err(|err| {
            DomainError::Internal(format!(
                "insufficient memory for AES-256-GCM ciphertext buffer: {err}"
            ))
        })?;
        let mut sized = Zeroizing::new(raw_vec);
        sized.extend_from_slice(&*plaintext_buf);
        plaintext_buf.zeroize();
        *plaintext_buf = sized;
    }

    cipher
        .encrypt_in_place(&nonce, b"", &mut **plaintext_buf)
        .map_err(|err| DomainError::Internal(format!("AES-256-GCM encryption failed: {err}")))?;

    let ct_and_tag_len = plaintext_buf.len();
    plaintext_buf.resize(ct_and_tag_len + AES_GCM_NONCE_LEN, 0);
    plaintext_buf.copy_within(..ct_and_tag_len, AES_GCM_NONCE_LEN);
    plaintext_buf[..AES_GCM_NONCE_LEN].copy_from_slice(&*nonce_bytes);

    let ciphertext_blob = std::mem::take(&mut **plaintext_buf);
    let ciphertext_sha256_hex = sha256_hex(&ciphertext_blob);

    drop(cipher);
    drop(k_aes);

    Ok((ciphertext_blob, ciphertext_sha256_hex))
}

/// Decrypts a `(nonce || ciphertext || tag)` blob using `HKDF-SHA256(K, s)` and empty AAD `b""`.
pub fn decrypt_blob_for_verification(
    ciphertext_blob: &[u8],
    preimage_k: &[u8; PREIMAGE_LEN],
    salt: &[u8; SALT_LEN],
) -> Result<Zeroizing<Vec<u8>>, DomainError> {
    let min_len = AES_GCM_NONCE_LEN + AES_GCM_TAG_LEN;
    if ciphertext_blob.len() < min_len {
        return Err(DomainError::InvalidInput(format!(
            "ciphertext blob shorter than {min_len} bytes"
        )));
    }

    let k_aes = derive_aes_key(preimage_k, salt)?;
    let cipher = Aes256Gcm::new_from_slice(k_aes.as_slice())
        .map_err(|err| DomainError::Internal(format!("AES-256-GCM initialization failed: {err}")))?;

    let (nonce_slice, ct_and_tag) = ciphertext_blob.split_at(AES_GCM_NONCE_LEN);
    let nonce = Nonce::try_from(nonce_slice)
        .map_err(|err| DomainError::InvalidInput(format!("invalid AES-GCM nonce: {err}")))?;

    let mut out = Zeroizing::new(ct_and_tag.to_vec());
    cipher
        .decrypt_in_place(&nonce, b"", &mut *out)
        .map_err(|_| DomainError::InvalidInput("AES-GCM authentication failed".to_string()))?;

    drop(cipher);
    drop(k_aes);
    Ok(out)
}

/// Verifies a plaintext `X-Seller-Token` against its persisted lowercase `SHA-256` hex digest in constant time.
#[must_use]
pub fn verify_seller_token(provided_token: &str, expected_hash_hex: &str) -> bool {
    if provided_token.is_empty() || expected_hash_hex.len() != 64 {
        return false;
    }
    let computed_hash = sha256_hex(provided_token.as_bytes());
    computed_hash
        .as_bytes()
        .ct_eq(expected_hash_hex.as_bytes())
        .into()
}
