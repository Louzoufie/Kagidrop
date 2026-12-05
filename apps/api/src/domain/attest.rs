//! Watermarked preview generation, RFC 8785 JCS manifest signing, and RAM attestation orchestration (`FR-3`, `AD-4`, `AD-5`).

use std::fmt;
use std::io::Cursor;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::metadata::Orientation;
use image::{DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageReader, RgbaImage};
use serde::Serialize;
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

use crate::domain::anti_bomb::{
    check_decoder_bounds, image_limits, inspect_zip_streaming, sniff_file_type, to_image_format,
};
use crate::domain::crypto::{encrypt_in_place_with_nonce, generate_drop_secrets, sha256_hex};
use crate::domain::error::DomainError;
use crate::domain::models::{AttestationManifest, DropId, FileType, ZipEntryMeta};
use crate::domain::pricing::{PriceBreakdown, calculate_pricing};

/// Canonical manifest schema version (`AD-5`).
pub const MANIFEST_VERSION: &str = "1.0";

/// Canonical HTLC hash algorithm identifier (`AD-3`, `AD-5`).
pub const MANIFEST_HASH_ALGORITHM: &str = "sha256";

/// Maximum width or height of watermarked image previews (`AD-4`).
pub const MAX_PREVIEW_EDGE_PX: u32 = 1_920;

/// Maximum UTF-8 byte length permitted for manifest `filename`.
pub const MAX_FILENAME_BYTES: usize = 255;

const MAX_JS_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const JPEG_PREVIEW_QUALITY: u8 = 85;
const WATERMARK_STAMP: &str = "KAGIDROP PREVIEW";

/// Input payload consumed by the zero-retention attestation engine.
pub struct AttestInput {
    pub drop_id: DropId,
    pub filename: String,
    pub plaintext_buf: Zeroizing<Vec<u8>>,
    pub net_udt_base: u64,
    pub expiry_unix: i64,
}

impl fmt::Debug for AttestInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttestInput")
            .field("drop_id", &self.drop_id)
            .field("filename", &self.filename)
            .field("plaintext_len", &self.plaintext_buf.len())
            .field("net_udt_base", &self.net_udt_base)
            .field("expiry_unix", &self.expiry_unix)
            .finish()
    }
}

/// Output produced by zero-retention RAM attestation; `plaintext_buf`, `salt`, and `K_aes` are already wiped.
pub struct AttestOutput {
    pub drop_id: DropId,
    pub file_type: FileType,
    pub pricing: PriceBreakdown,
    pub manifest: AttestationManifest,
    pub manifest_json: String,
    pub ciphertext_blob: Vec<u8>,
    pub preview_bytes: Vec<u8>,
    pub preview_content_type: String,
    pub preimage_k: Zeroizing<[u8; 32]>,
    pub salt_b64url: Zeroizing<String>,
    pub seller_token: Zeroizing<String>,
    pub seller_token_hash_hex: String,
}

impl fmt::Debug for AttestOutput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AttestOutput")
            .field("drop_id", &self.drop_id)
            .field("file_type", &self.file_type)
            .field("pricing", &self.pricing)
            .field("manifest_drop_id", &self.manifest.drop_id)
            .field("ciphertext_len", &self.ciphertext_blob.len())
            .field("preview_len", &self.preview_bytes.len())
            .field("preview_content_type", &self.preview_content_type)
            .field("preimage_k", &"[REDACTED]")
            .field("salt_b64url", &"[REDACTED]")
            .field("seller_token", &"[REDACTED]")
            .field("seller_token_hash_hex", &self.seller_token_hash_hex)
            .finish()
    }
}

#[derive(Serialize)]
struct ManifestSigningPayload<'a> {
    version: &'a str,
    drop_id: &'a str,
    file_type: FileType,
    filename: &'a str,
    plaintext_size_bytes: u64,
    plaintext_sha256: &'a str,
    ciphertext_sha256: &'a str,
    preview_sha256: &'a str,
    payment_hash: &'a str,
    hash_algorithm: &'a str,
    udt_amount: &'a str,
    expiry_unix: i64,
    zip_entries_count: u64,
    zip_entries: &'a [ZipEntryMeta],
    worker_pubkey_ed25519: &'a str,
}

fn zeroize_dynamic_image(img: &mut DynamicImage) {
    match img {
        DynamicImage::ImageLuma8(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageLumaA8(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgb8(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgba8(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageLuma16(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageLumaA16(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgb16(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgba16(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgb32F(buf) => buf.as_mut().zeroize(),
        DynamicImage::ImageRgba32F(buf) => buf.as_mut().zeroize(),
        _ => {}
    }
}

struct ZeroizingDynamicImage(Option<DynamicImage>);

impl ZeroizingDynamicImage {
    fn new(img: DynamicImage) -> Self {
        Self(Some(img))
    }

    fn as_mut_inner(&mut self) -> &mut DynamicImage {
        self.0
            .as_mut()
            .expect("ZeroizingDynamicImage accessed after take")
    }

    fn take_inner(&mut self) -> DynamicImage {
        self.0
            .take()
            .expect("ZeroizingDynamicImage taken twice")
    }
}

impl Drop for ZeroizingDynamicImage {
    fn drop(&mut self) {
        if let Some(mut img) = self.0.take() {
            zeroize_dynamic_image(&mut img);
        }
    }
}

struct ZeroizingRgba(Option<RgbaImage>);

impl ZeroizingRgba {
    fn new(img: RgbaImage) -> Self {
        Self(Some(img))
    }

    fn as_mut_inner(&mut self) -> &mut RgbaImage {
        self.0
            .as_mut()
            .expect("ZeroizingRgba accessed after drop")
    }

    fn as_inner(&self) -> &RgbaImage {
        self.0
            .as_ref()
            .expect("ZeroizingRgba accessed after drop")
    }
}

impl Drop for ZeroizingRgba {
    fn drop(&mut self) {
        if let Some(mut img) = self.0.take() {
            img.as_mut().zeroize();
        }
    }
}

/// Validates input bytes within strict `<= 12,000 px`, `<= 100 MP`, and `<= 512 MiB` bounds,
/// downscales with `thumbnail` (avoiding `Rgba32FImage` intermediates), applies EXIF orientation,
/// renders a Porter-Duff diagonal tiled watermark, zeroizes decoded pixel memory, and encodes preview bytes.
pub fn render_watermarked_preview(
    raw_bytes: &[u8],
    file_type: FileType,
) -> Result<(Vec<u8>, &'static str), DomainError> {
    let format = to_image_format(file_type)?;
    let mut limits = image_limits();
    let mut reader = ImageReader::with_format(Cursor::new(raw_bytes), format);
    reader.limits(limits.clone());

    let mut decoder = reader.into_decoder().map_err(|err| {
        DomainError::AntiBombRejected(format!("invalid or oversized image header: {err}"))
    })?;
    check_decoder_bounds(&decoder, &mut limits)?;
    decoder.set_limits(limits).map_err(|err| {
        DomainError::AntiBombRejected(format!("image decoder limits rejected payload: {err}"))
    })?;

    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut decoded = ZeroizingDynamicImage::new(DynamicImage::from_decoder(decoder).map_err(|err| {
        DomainError::AntiBombRejected(format!("failed to decode image payload: {err}"))
    })?);

    let mut rgba = if decoded.as_mut_inner().width() > MAX_PREVIEW_EDGE_PX
        || decoded.as_mut_inner().height() > MAX_PREVIEW_EDGE_PX
    {
        let mut resized = ZeroizingDynamicImage::new(
            decoded
                .as_mut_inner()
                .thumbnail(MAX_PREVIEW_EDGE_PX, MAX_PREVIEW_EDGE_PX),
        );
        drop(decoded);
        if orientation != Orientation::NoTransforms {
            // `apply_orientation` may reallocate; explicit rotate/flip returns a fresh buffer while Drop wipes old one.
            let mut oriented = resized.take_inner();
            let rotated = oriented.clone();
            zeroize_dynamic_image(&mut oriented);
            let mut oriented_guard = ZeroizingDynamicImage::new(rotated);
            oriented_guard.as_mut_inner().apply_orientation(orientation);
            let out_rgba = oriented_guard.as_mut_inner().to_rgba8();
            drop(oriented_guard);
            ZeroizingRgba::new(out_rgba)
        } else {
            let out_rgba = resized.as_mut_inner().to_rgba8();
            drop(resized);
            ZeroizingRgba::new(out_rgba)
        }
    } else {
        if orientation != Orientation::NoTransforms {
            decoded.as_mut_inner().apply_orientation(orientation);
        }
        match decoded.take_inner() {
            DynamicImage::ImageRgba8(buf) => ZeroizingRgba::new(buf),
            other => {
                let mut guard = ZeroizingDynamicImage::new(other);
                let out_rgba = guard.as_mut_inner().to_rgba8();
                drop(guard);
                ZeroizingRgba::new(out_rgba)
            }
        }
    };

    apply_diagonal_tiled_watermark(rgba.as_mut_inner());

    let width = rgba.as_inner().width();
    let height = rgba.as_inner().height();
    let mut out = Vec::new();
    let content_type = match file_type {
        FileType::Png => {
            PngEncoder::new(&mut out)
                .write_image(rgba.as_inner(), width, height, ExtendedColorType::Rgba8)
                .map_err(|err| {
                    DomainError::Internal(format!("failed to encode PNG preview: {err}"))
                })?;
            "image/png"
        }
        FileType::Jpeg => {
            let rgb_len = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(3))
                .ok_or_else(|| DomainError::Internal("JPEG preview buffer size overflow".to_string()))?;
            let mut rgb = Zeroizing::new(Vec::with_capacity(rgb_len));
            for px in rgba.as_inner().pixels() {
                rgb.extend_from_slice(&px.0[..3]);
            }
            drop(rgba);
            JpegEncoder::new_with_quality(&mut out, JPEG_PREVIEW_QUALITY)
                .encode(&rgb, width, height, ExtendedColorType::Rgb8)
                .map_err(|err| {
                    DomainError::Internal(format!("failed to encode JPEG preview: {err}"))
                })?;
            return Ok((out, "image/jpeg"));
        }
        FileType::Webp => {
            WebPEncoder::new_lossless(&mut out)
                .encode(rgba.as_inner(), width, height, ExtendedColorType::Rgba8)
                .map_err(|err| {
                    DomainError::Internal(format!("failed to encode WebP preview: {err}"))
                })?;
            "image/webp"
        }
        FileType::Zip => {
            return Err(DomainError::InvalidInput(
                "ZIP archives do not use raster watermark previews".to_string(),
            ));
        }
    };

    drop(rgba);
    Ok((out, content_type))
}

fn apply_diagonal_tiled_watermark(img: &mut RgbaImage) {
    let width = img.width();
    let height = img.height();
    if width == 0 || height == 0 {
        return;
    }

    // 1. Repeating diagonal dual-contrast bands across every image dimension (including 1x1).
    for y in 0..height {
        for x in 0..width {
            let diag = (x + y) % 140;
            if diag == 0 {
                blend_pixel(img, x, y, [145, 118, 60], 96);
            } else if diag == 1 {
                blend_pixel(img, x, y, [240, 240, 240], 72);
            } else if diag == 2 {
                blend_pixel(img, x, y, [20, 20, 24], 72);
            }
        }
    }

    // 2. Tiled diagonal bitmap text stamps ("KAGIDROP PREVIEW") with shadow + light ink.
    let scale: u32 = if width.max(height) >= 600 { 2 } else { 1 };
    let glyph_step_x = 6 * scale;
    let stamp_len = (WATERMARK_STAMP.len() as u32) * glyph_step_x;
    let tile_dx = stamp_len.saturating_add(48 * scale).max(1);
    let tile_dy = (64 * scale).max(1);
    let max_rise = ((WATERMARK_STAMP.len() as i32) * 3 * (scale as i32)) / 2;

    let mut row_idx = 0u32;
    let mut base_y = max_rise.max(8 * (scale as i32));
    let end_y = (height as i32).saturating_add(max_rise);
    while base_y < end_y {
        let stagger = if row_idx % 2 == 1 {
            (tile_dx / 2) as i32
        } else {
            0
        };
        let mut base_x = -stagger;
        while base_x < width as i32 {
            draw_diagonal_stamp(img, base_x, base_y, scale);
            base_x += tile_dx as i32;
        }
        base_y += tile_dy as i32;
        row_idx = row_idx.wrapping_add(1);
    }
}

fn draw_diagonal_stamp(img: &mut RgbaImage, start_x: i32, start_y: i32, scale: u32) {
    let w = img.width() as i32;
    let h = img.height() as i32;
    let s = scale as i32;

    for (char_idx, ch) in WATERMARK_STAMP.bytes().enumerate() {
        let Some(rows) = glyph_5x7(ch) else {
            continue;
        };
        let char_x = start_x + (char_idx as i32) * 6 * s;
        // Slight diagonal tilt per character (~14 deg slope)
        let char_y = start_y - ((char_idx as i32) * 3 * s) / 2;

        for (gy, bits) in rows.iter().enumerate() {
            for gx in 0..5i32 {
                if (bits >> (4 - gx)) & 1 == 0 {
                    continue;
                }
                for dy in 0..s {
                    for dx in 0..s {
                        let px = char_x + gx * s + dx;
                        let py = char_y + (gy as i32) * s + dy;
                        if px + 1 >= 0 && px + 1 < w && py + 1 >= 0 && py + 1 < h {
                            blend_pixel(img, (px + 1) as u32, (py + 1) as u32, [18, 18, 20], 95);
                        }
                        if px >= 0 && px < w && py >= 0 && py < h {
                            blend_pixel(img, px as u32, py as u32, [242, 224, 184], 115);
                        }
                    }
                }
            }
        }
    }
}

/// Porter-Duff source-over compositing so watermarks remain visible over transparent PNG/WebP regions.
fn blend_pixel(img: &mut RgbaImage, x: u32, y: u32, tint: [u8; 3], alpha: u8) {
    let px = img.get_pixel_mut(x, y);
    let src_a = u32::from(alpha);
    let dst_a = u32::from(px.0[3]);
    let inv_src = 255 - src_a;
    let out_a_255 = src_a * 255 + dst_a * inv_src;
    if out_a_255 == 0 {
        return;
    }

    for (idx, src_ch) in tint.iter().enumerate() {
        let num = u32::from(*src_ch) * src_a * 255 + u32::from(px.0[idx]) * dst_a * inv_src;
        px.0[idx] = ((num + out_a_255 / 2) / out_a_255) as u8;
    }
    px.0[3] = ((out_a_255 + 127) / 255) as u8;
}

const fn glyph_5x7(ch: u8) -> Option<[u8; 7]> {
    match ch {
        b'A' => Some([0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11]),
        b'D' => Some([0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E]),
        b'E' => Some([0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F]),
        b'G' => Some([0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F]),
        b'I' => Some([0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x1F]),
        b'K' => Some([0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11]),
        b'O' => Some([0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E]),
        b'P' => Some([0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10]),
        b'R' => Some([0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11]),
        b'V' => Some([0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04]),
        b'W' => Some([0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11]),
        _ => None,
    }
}

fn is_lowercase_hex(raw: &str, expected_len: usize) -> bool {
    raw.len() == expected_len
        && raw
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(crate) fn is_disallowed_filename_char(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

pub fn validate_and_clean_filename(raw: &str) -> Result<String, DomainError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_FILENAME_BYTES {
        return Err(DomainError::InvalidInput(format!(
            "filename must be 1..={MAX_FILENAME_BYTES} bytes"
        )));
    }
    if trimmed == "."
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.contains("..")
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.chars().any(is_disallowed_filename_char)
    {
        return Err(DomainError::InvalidInput(
            "filename contains disallowed path or control characters".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

/// Enforces extension parity against sniffed `FileType` when a suffix is present
/// (matching frontend `file-validation.ts`), while allowing extensionless fallback names.
pub fn validate_extension_parity(clean_filename: &str, file_type: FileType) -> Result<(), DomainError> {
    if clean_filename.starts_with('.') || clean_filename.ends_with('.') {
        return Err(DomainError::InvalidInput(
            "filename must not start or end with a dot".to_string(),
        ));
    }
    let Some(dot_idx) = clean_filename.rfind('.') else {
        return Ok(());
    };
    let ext = &clean_filename[dot_idx + 1..];
    let matches = match file_type {
        FileType::Png => ext.eq_ignore_ascii_case("png"),
        FileType::Jpeg => ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg"),
        FileType::Webp => ext.eq_ignore_ascii_case("webp"),
        FileType::Zip => ext.eq_ignore_ascii_case("zip"),
    };
    if !matches {
        return Err(DomainError::InvalidInput(format!(
            "filename extension '.{ext}' does not match sniffed {file_type:?} content"
        )));
    }
    Ok(())
}

/// Canonicalizes all manifest fields excluding `worker_signature` using RFC 8785 JCS (`AD-5`).
pub fn canonicalize_manifest_for_signing(
    manifest: &AttestationManifest,
) -> Result<String, DomainError> {
    let payload = ManifestSigningPayload {
        version: &manifest.version,
        drop_id: &manifest.drop_id,
        file_type: manifest.file_type,
        filename: &manifest.filename,
        plaintext_size_bytes: manifest.plaintext_size_bytes,
        plaintext_sha256: &manifest.plaintext_sha256,
        ciphertext_sha256: &manifest.ciphertext_sha256,
        preview_sha256: &manifest.preview_sha256,
        payment_hash: &manifest.payment_hash,
        hash_algorithm: &manifest.hash_algorithm,
        udt_amount: &manifest.udt_amount,
        expiry_unix: manifest.expiry_unix,
        zip_entries_count: manifest.zip_entries_count,
        zip_entries: &manifest.zip_entries,
        worker_pubkey_ed25519: &manifest.worker_pubkey_ed25519,
    };

    serde_jcs::to_string(&payload)
        .map_err(|err| DomainError::Internal(format!("RFC 8785 JCS canonicalization failed: {err}")))
}

/// Signs `manifest` over its RFC 8785 JCS canonical bytes using `signing_key`.
pub fn sign_manifest(
    manifest: &mut AttestationManifest,
    signing_key: &SigningKey,
) -> Result<(), DomainError> {
    manifest.worker_pubkey_ed25519 = hex::encode(signing_key.verifying_key().to_bytes());
    let canonical = canonicalize_manifest_for_signing(manifest)?;
    let signature = signing_key.sign(canonical.as_bytes());
    manifest.worker_signature = hex::encode(signature.to_bytes());
    Ok(())
}

/// Verifies manifest invariants, pinned `expected_pubkey_hex`, lowercase hex encoding,
/// and the Ed25519 signature over RFC 8785 JCS canonical bytes.
pub fn verify_manifest_signature(
    manifest: &AttestationManifest,
    expected_pubkey_hex: &str,
) -> Result<(), DomainError> {
    if manifest.version != MANIFEST_VERSION {
        return Err(DomainError::InvalidInput(format!(
            "unsupported manifest version '{}'",
            manifest.version
        )));
    }
    if manifest.hash_algorithm != MANIFEST_HASH_ALGORITHM {
        return Err(DomainError::InvalidInput(format!(
            "unsupported manifest hash_algorithm '{}'",
            manifest.hash_algorithm
        )));
    }
    if manifest.zip_entries_count != manifest.zip_entries.len() as u64 {
        return Err(DomainError::InvalidInput(
            "manifest zip_entries_count does not match zip_entries length".to_string(),
        ));
    }
    if manifest.file_type != FileType::Zip && !manifest.zip_entries.is_empty() {
        return Err(DomainError::InvalidInput(
            "non-ZIP manifest must have empty zip_entries".to_string(),
        ));
    }
    if !is_lowercase_hex(&manifest.worker_pubkey_ed25519, 64)
        || !is_lowercase_hex(expected_pubkey_hex, 64)
    {
        return Err(DomainError::InvalidInput(
            "worker_pubkey_ed25519 must be 64 lowercase hex characters".to_string(),
        ));
    }
    if !is_lowercase_hex(&manifest.worker_signature, 128) {
        return Err(DomainError::InvalidInput(
            "worker_signature must be 128 lowercase hex characters".to_string(),
        ));
    }

    let pubkey_matches: bool = manifest
        .worker_pubkey_ed25519
        .as_bytes()
        .ct_eq(expected_pubkey_hex.as_bytes())
        .into();
    if !pubkey_matches {
        return Err(DomainError::InvalidInput(
            "manifest worker_pubkey_ed25519 mismatches pinned worker key".to_string(),
        ));
    }

    let mut pubkey_bytes = [0u8; 32];
    hex::decode_to_slice(&manifest.worker_pubkey_ed25519, &mut pubkey_bytes)
        .map_err(|err| DomainError::InvalidInput(format!("invalid worker pubkey hex: {err}")))?;
    let verifying_key = VerifyingKey::from_bytes(&pubkey_bytes)
        .map_err(|err| DomainError::InvalidInput(format!("invalid Ed25519 verifying key: {err}")))?;

    let mut sig_bytes = [0u8; 64];
    hex::decode_to_slice(&manifest.worker_signature, &mut sig_bytes)
        .map_err(|err| DomainError::InvalidInput(format!("invalid worker signature hex: {err}")))?;
    let signature = Signature::from_bytes(&sig_bytes);

    let canonical = canonicalize_manifest_for_signing(manifest)?;
    verifying_key
        .verify_strict(canonical.as_bytes(), &signature)
        .map_err(|err| {
            DomainError::InvalidInput(format!("Ed25519 manifest signature invalid: {err}"))
        })
}

/// Runs the full zero-retention attestation pipeline strictly in volatile RAM:
/// filename/expiry/pricing -> magic/anti-bomb inspection -> preview generation -> CSPRNG secrets ->
/// in-place HKDF+AES-256-GCM encryption -> immediate secret zeroize -> JCS Ed25519 manifest signing.
pub fn attest_and_encrypt(
    mut input: AttestInput,
    signing_key: &SigningKey,
) -> Result<AttestOutput, DomainError> {
    let clean_filename = validate_and_clean_filename(&input.filename)?;
    if input.expiry_unix <= 0 || input.expiry_unix > MAX_JS_SAFE_INTEGER {
        return Err(DomainError::InvalidInput(format!(
            "expiry_unix must be within 1..={MAX_JS_SAFE_INTEGER}, got {}",
            input.expiry_unix
        )));
    }

    let pricing = calculate_pricing(input.net_udt_base)?;
    let file_type = sniff_file_type(&input.plaintext_buf)?;
    validate_extension_parity(&clean_filename, file_type)?;

    let (zip_entries, preview_bytes, preview_content_type) = match file_type {
        FileType::Png | FileType::Jpeg | FileType::Webp => {
            let (bytes, ct) = render_watermarked_preview(&input.plaintext_buf, file_type)?;
            (Vec::new(), bytes, ct)
        }
        FileType::Zip => {
            let (entries, _) = inspect_zip_streaming(&input.plaintext_buf)?;
            let preview_json_bytes = serde_jcs::to_vec(&entries).map_err(|err| {
                DomainError::Internal(format!("failed to serialize JCS ZIP tree preview: {err}"))
            })?;
            (entries, preview_json_bytes, "application/json")
        }
    };

    let plaintext_size_bytes = u64::try_from(input.plaintext_buf.len())
        .map_err(|_| DomainError::Internal("plaintext size exceeds u64".to_string()))?;
    let plaintext_sha256 = sha256_hex(&input.plaintext_buf);
    let preview_sha256 = sha256_hex(&preview_bytes);

    let mut secrets = generate_drop_secrets()?;
    let (ciphertext_blob, ciphertext_sha256) = encrypt_in_place_with_nonce(
        &mut input.plaintext_buf,
        &secrets.preimage_k,
        &secrets.salt,
    )?;

    // Ensure raw plaintext and raw salt byte buffers are explicitly wiped immediately after encryption.
    input.plaintext_buf.zeroize();
    secrets.salt.zeroize();

    let zip_entries_count = zip_entries.len() as u64;
    let mut manifest = AttestationManifest {
        version: MANIFEST_VERSION.to_string(),
        drop_id: input.drop_id.as_str().to_string(),
        file_type,
        filename: clean_filename,
        plaintext_size_bytes,
        plaintext_sha256,
        ciphertext_sha256,
        preview_sha256,
        payment_hash: secrets.payment_hash_hex.clone(),
        hash_algorithm: MANIFEST_HASH_ALGORITHM.to_string(),
        udt_amount: pricing.net_udt_base.to_string(),
        expiry_unix: input.expiry_unix,
        zip_entries_count,
        zip_entries,
        worker_pubkey_ed25519: String::new(),
        worker_signature: String::new(),
    };

    sign_manifest(&mut manifest, signing_key)?;
    let manifest_json = serde_json::to_string(&manifest)
        .map_err(|err| DomainError::Internal(format!("failed to serialize manifest JSON: {err}")))?;

    Ok(AttestOutput {
        drop_id: input.drop_id,
        file_type,
        pricing,
        manifest,
        manifest_json,
        ciphertext_blob,
        preview_bytes,
        preview_content_type: preview_content_type.to_string(),
        preimage_k: secrets.preimage_k,
        salt_b64url: secrets.salt_b64url,
        seller_token: secrets.seller_token,
        seller_token_hash_hex: secrets.seller_token_hash_hex,
    })
}
