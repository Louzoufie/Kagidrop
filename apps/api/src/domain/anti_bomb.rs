//! Magic-byte sniffing and streaming anti-bomb validation (`FR-1`, `AD-4`, `NFR-7`).

use std::io::{Cursor, Read};

use image::{ImageDecoder, ImageFormat, ImageReader, Limits};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
use zip::{ZipArchive, ZipReadOptions};

use crate::domain::attest::is_disallowed_filename_char;
use crate::domain::error::DomainError;
use crate::domain::models::{FileType, ZipEntryMeta};

/// Maximum total pixel count permitted for image uploads (`100 MP`).
pub const MAX_IMAGE_PIXELS: u64 = 100_000_000;

/// Maximum pixel width or height permitted for image uploads (`12,000 px`).
pub const MAX_IMAGE_DIMENSION: u32 = 12_000;

/// Maximum memory allocation allowed during single-image decoding (`512 MiB`).
pub const MAX_IMAGE_DECODE_ALLOC_BYTES: u64 = 512 * 1024 * 1024;

/// Maximum cumulative uncompressed ZIP payload size (`500 MiB`).
pub const MAX_ZIP_UNCOMPRESSED_BYTES: u64 = 500 * 1024 * 1024;

/// Maximum number of regular file entries permitted inside a ZIP archive.
pub const MAX_ZIP_REGULAR_ENTRIES: usize = 5_000;

/// Hard ceiling on total archive records (including directories) to prevent directory-only CPU DoS.
pub const MAX_ZIP_TOTAL_ARCHIVE_ENTRIES: usize = 20_000;

/// Maximum permitted uncompressed-to-compressed ratio (`100:1`).
pub const MAX_ZIP_COMPRESSION_RATIO: u64 = 100;

/// Streaming read buffer size for ZIP entry inspection (`64 KiB`).
pub const ZIP_STREAM_CHUNK_BYTES: usize = 64 * 1024;

const PNG_MAGIC: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
const JPEG_MAGIC: [u8; 3] = [0xFF, 0xD8, 0xFF];
const ZIP_LOCAL_HEADER_MAGIC: [u8; 4] = [b'P', b'K', 0x03, 0x04];
const ZIP_EMPTY_ARCHIVE_MAGIC: [u8; 4] = [b'P', b'K', 0x05, 0x06];

/// Result of inspecting an uploaded payload prior to preview generation and encryption.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectedPayload {
    Image {
        file_type: FileType,
        width: u32,
        height: u32,
    },
    Zip {
        entries: Vec<ZipEntryMeta>,
        total_uncompressed_bytes: u64,
    },
}

/// Sniffs magic bytes strictly for `PNG`, `JPEG`, `WebP`, or `ZIP`.
pub fn sniff_file_type(bytes: &[u8]) -> Result<FileType, DomainError> {
    if bytes.starts_with(&PNG_MAGIC) {
        return Ok(FileType::Png);
    }
    if bytes.starts_with(&JPEG_MAGIC) {
        return Ok(FileType::Jpeg);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Ok(FileType::Webp);
    }
    if bytes.starts_with(&ZIP_LOCAL_HEADER_MAGIC) || bytes.starts_with(&ZIP_EMPTY_ARCHIVE_MAGIC) {
        return Ok(FileType::Zip);
    }

    Err(DomainError::AntiBombRejected(
        "unsupported file format; expected PNG, JPEG, WebP, or ZIP".to_string(),
    ))
}

/// Returns strict `image::Limits` shared between pre-decode header checks and preview decoding.
#[must_use]
pub fn image_limits() -> Limits {
    let mut limits = Limits::no_limits();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_IMAGE_DECODE_ALLOC_BYTES);
    limits
}

/// Maps `FileType` (excluding `Zip`) to `image::ImageFormat`.
pub(crate) fn to_image_format(file_type: FileType) -> Result<ImageFormat, DomainError> {
    match file_type {
        FileType::Png => Ok(ImageFormat::Png),
        FileType::Jpeg => Ok(ImageFormat::Jpeg),
        FileType::Webp => Ok(ImageFormat::WebP),
        FileType::Zip => Err(DomainError::AntiBombRejected(
            "expected image payload, got ZIP".to_string(),
        )),
    }
}

/// Enforces dimension, `100 MP` pixel count, and `512 MiB` decode allocation bounds on an initialized decoder.
pub(crate) fn check_decoder_bounds<D: ImageDecoder>(
    decoder: &D,
    limits: &mut Limits,
) -> Result<(u32, u32), DomainError> {
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 {
        return Err(DomainError::AntiBombRejected(
            "image dimensions must be non-zero".to_string(),
        ));
    }
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return Err(DomainError::AntiBombRejected(format!(
            "image dimensions {width}x{height} exceed {MAX_IMAGE_DIMENSION}x{MAX_IMAGE_DIMENSION} maximum"
        )));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > MAX_IMAGE_PIXELS {
        return Err(DomainError::AntiBombRejected(format!(
            "image pixel count {pixels} exceeds {MAX_IMAGE_PIXELS} (100 MP) maximum"
        )));
    }
    let total_bytes = decoder.total_bytes();
    limits.reserve(total_bytes).map_err(|err| {
        DomainError::AntiBombRejected(format!(
            "image decoded allocation ({total_bytes} bytes) exceeds {MAX_IMAGE_DECODE_ALLOC_BYTES} byte limit: {err}"
        ))
    })?;

    Ok((width, height))
}

/// Inspects image header dimensions and decode memory ceiling before allocating any RGBA pixel buffer.
pub fn validate_image_bounds(bytes: &[u8], file_type: FileType) -> Result<(u32, u32), DomainError> {
    let format = to_image_format(file_type)?;
    let mut limits = image_limits();
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits.clone());

    let decoder = reader.into_decoder().map_err(|err| {
        DomainError::AntiBombRejected(format!("invalid or oversized image header: {err}"))
    })?;

    check_decoder_bounds(&decoder, &mut limits)
}

fn exceeds_compression_ratio(uncompressed: u64, compressed: u64) -> bool {
    let ceiling = u128::from(MAX_ZIP_COMPRESSION_RATIO) * u128::from(compressed.max(1));
    u128::from(uncompressed) > ceiling
}

/// Streams regular ZIP entries through a reusable zeroized 64 KiB buffer, computing SHA-256 hashes
/// and enforcing header consistency, overlap, path safety, and anti-bomb bounds.
pub fn inspect_zip_streaming(bytes: &[u8]) -> Result<(Vec<ZipEntryMeta>, u64), DomainError> {
    let archive_len_bytes = u64::try_from(bytes.len())
        .map_err(|_| DomainError::AntiBombRejected("ZIP archive size overflow".to_string()))?;

    let mut archive = ZipArchive::new(Cursor::new(bytes))
        .map_err(|err| DomainError::AntiBombRejected(format!("corrupt or invalid ZIP archive: {err}")))?;

    if archive.offset() != 0 {
        return Err(DomainError::AntiBombRejected(
            "ZIP archive contains non-zero leading offset (prepended bytes rejected)".to_string(),
        ));
    }

    let archive_len = archive.len();
    if archive_len > MAX_ZIP_TOTAL_ARCHIVE_ENTRIES {
        return Err(DomainError::AntiBombRejected(format!(
            "ZIP archive contains {archive_len} records, exceeding safety limit {MAX_ZIP_TOTAL_ARCHIVE_ENTRIES}"
        )));
    }

    // Reject duplicate central-directory names, local-vs-central mismatches, and overlapping entries.
    archive.validate_header_consistency().map_err(|err| {
        DomainError::AntiBombRejected(format!("inconsistent or overlapping ZIP headers: {err}"))
    })?;

    let mut chunk = Zeroizing::new(vec![0u8; ZIP_STREAM_CHUNK_BYTES]);
    let mut entries = Vec::new();
    let mut total_uncompressed: u64 = 0;
    let mut total_compressed: u64 = 0;

    for idx in 0..archive_len {
        let (path, declared_uncompressed, compressed_size) = {
            let raw = archive.by_index_raw(idx).map_err(|err| {
                DomainError::AntiBombRejected(format!("corrupt ZIP entry metadata at index {idx}: {err}"))
            })?;

            if raw.encrypted() {
                return Err(DomainError::AntiBombRejected(
                    "encrypted ZIP entries are not supported".to_string(),
                ));
            }
            if raw.is_symlink() {
                return Err(DomainError::AntiBombRejected(
                    "symlink ZIP entries are not supported".to_string(),
                ));
            }

            let name = raw
                .name()
                .map_err(|err| {
                    DomainError::AntiBombRejected(format!(
                        "corrupt ZIP entry path at index {idx}: {err}"
                    ))
                })?
                .into_owned();

            if name.contains('\\') || name.chars().any(is_disallowed_filename_char) {
                return Err(DomainError::AntiBombRejected(format!(
                    "ZIP entry at index {idx} contains disallowed path, control, or bidi characters"
                )));
            }

            let is_dir = raw.is_dir() || name.ends_with('/');
            if raw.enclosed_name().is_none() {
                return Err(DomainError::AntiBombRejected(format!(
                    "ZIP entry '{name}' contains unsafe traversal or absolute path"
                )));
            }

            if is_dir {
                if raw.size() > 0 || raw.compressed_size() > 0 {
                    return Err(DomainError::AntiBombRejected(format!(
                        "ZIP directory entry '{name}' carries unexpected payload"
                    )));
                }
                continue;
            }
            if name.trim().is_empty() {
                return Err(DomainError::AntiBombRejected(format!(
                    "ZIP entry at index {idx} has empty path"
                )));
            }

            (name, raw.size(), raw.compressed_size())
        };

        if entries.len() >= MAX_ZIP_REGULAR_ENTRIES {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP exceeds maximum of {MAX_ZIP_REGULAR_ENTRIES} regular file entries"
            )));
        }

        if compressed_size > archive_len_bytes {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP entry '{path}' compressed size ({compressed_size}) exceeds archive size ({archive_len_bytes})"
            )));
        }

        if exceeds_compression_ratio(declared_uncompressed, compressed_size) {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP entry '{path}' compression ratio exceeds {MAX_ZIP_COMPRESSION_RATIO}:1"
            )));
        }

        let projected_total = total_uncompressed
            .checked_add(declared_uncompressed)
            .ok_or_else(|| DomainError::AntiBombRejected("ZIP total size overflow".to_string()))?;
        if projected_total > MAX_ZIP_UNCOMPRESSED_BYTES {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP uncompressed size exceeds {MAX_ZIP_UNCOMPRESSED_BYTES} bytes"
            )));
        }

        let mut file = archive
            .by_index_with_options(idx, ZipReadOptions::new().enforce_header_consistency(true))
            .map_err(|err| {
                DomainError::AntiBombRejected(format!("failed to open ZIP entry '{path}': {err}"))
            })?;
        let mut hasher = Sha256::new();
        let mut entry_actual: u64 = 0;

        loop {
            let n = file.read(&mut chunk).map_err(|err| {
                DomainError::AntiBombRejected(format!(
                    "corrupt or unreadable ZIP stream in '{path}': {err}"
                ))
            })?;
            if n == 0 {
                break;
            }

            entry_actual = entry_actual
                .checked_add(n as u64)
                .ok_or_else(|| DomainError::AntiBombRejected("ZIP entry size overflow".to_string()))?;

            if exceeds_compression_ratio(entry_actual, compressed_size) {
                return Err(DomainError::AntiBombRejected(format!(
                    "ZIP entry '{path}' decompressed ratio exceeds {MAX_ZIP_COMPRESSION_RATIO}:1"
                )));
            }

            let running_total = total_uncompressed
                .checked_add(entry_actual)
                .ok_or_else(|| DomainError::AntiBombRejected("ZIP cumulative size overflow".to_string()))?;
            if running_total > MAX_ZIP_UNCOMPRESSED_BYTES {
                return Err(DomainError::AntiBombRejected(format!(
                    "ZIP cumulative uncompressed size exceeds {MAX_ZIP_UNCOMPRESSED_BYTES} bytes"
                )));
            }

            hasher.update(&chunk[..n]);
        }

        if entry_actual != declared_uncompressed {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP entry '{path}' header size ({declared_uncompressed}) mismatches stream ({entry_actual})"
            )));
        }

        total_uncompressed = total_uncompressed
            .checked_add(entry_actual)
            .ok_or_else(|| DomainError::AntiBombRejected("ZIP cumulative size overflow".to_string()))?;
        total_compressed = total_compressed
            .checked_add(compressed_size)
            .ok_or_else(|| DomainError::AntiBombRejected("ZIP compressed size overflow".to_string()))?;

        if total_compressed > archive_len_bytes {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP cumulative compressed size ({total_compressed}) exceeds archive size ({archive_len_bytes})"
            )));
        }

        if exceeds_compression_ratio(total_uncompressed, total_compressed)
            || exceeds_compression_ratio(total_uncompressed, archive_len_bytes)
        {
            return Err(DomainError::AntiBombRejected(format!(
                "ZIP cumulative compression ratio exceeds {MAX_ZIP_COMPRESSION_RATIO}:1"
            )));
        }

        entries.push(ZipEntryMeta {
            path,
            size_bytes: entry_actual,
            sha256: hex::encode(hasher.finalize()),
        });
    }

    Ok((entries, total_uncompressed))
}

/// Sniffs magic bytes and validates all format-specific anti-bomb constraints.
pub fn inspect_payload(bytes: &[u8]) -> Result<InspectedPayload, DomainError> {
    let file_type = sniff_file_type(bytes)?;
    match file_type {
        FileType::Png | FileType::Jpeg | FileType::Webp => {
            let (width, height) = validate_image_bounds(bytes, file_type)?;
            Ok(InspectedPayload::Image {
                file_type,
                width,
                height,
            })
        }
        FileType::Zip => {
            let (entries, total_uncompressed_bytes) = inspect_zip_streaming(bytes)?;
            Ok(InspectedPayload::Zip {
                entries,
                total_uncompressed_bytes,
            })
        }
    }
}
