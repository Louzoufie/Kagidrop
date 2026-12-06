use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use aes_gcm::aead::AeadInOut;
use aes_gcm::{Aes256Gcm, KeyInit, Nonce};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use ed25519_dalek::SigningKey;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::codecs::webp::WebPEncoder;
use image::{ColorType, ExtendedColorType, ImageEncoder, ImageReader, Rgba, RgbaImage};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

use kagidrop_api::adapters::http::error::ApiError;
use kagidrop_api::domain::anti_bomb::{
    InspectedPayload, MAX_IMAGE_DIMENSION, MAX_ZIP_REGULAR_ENTRIES, MAX_ZIP_TOTAL_ARCHIVE_ENTRIES,
    MAX_ZIP_UNCOMPRESSED_BYTES, inspect_payload, inspect_zip_streaming, sniff_file_type,
    validate_image_bounds,
};
use kagidrop_api::domain::attest::{
    AttestInput, MANIFEST_HASH_ALGORITHM, MANIFEST_VERSION, MAX_PREVIEW_EDGE_PX,
    attest_and_encrypt, canonicalize_manifest_for_signing, render_watermarked_preview,
    verify_manifest_signature,
};
use kagidrop_api::domain::crypto::{
    AES_GCM_NONCE_LEN, AES_GCM_OVERHEAD_BYTES, AES_GCM_TAG_LEN, HKDF_INFO_AES_256_GCM_V1,
    decode_salt_b64url, decrypt_blob_for_verification, derive_aes_key, encrypt_in_place_with_nonce,
    generate_drop_secrets, sha256_hex, verify_seller_token,
};
use kagidrop_api::domain::error::DomainError;
use kagidrop_api::domain::models::{AttestationManifest, DropId, FileType};
use kagidrop_api::domain::pricing::{
    MAX_NET_UDT_BASE, MIN_NET_UDT_BASE, PriceBreakdown, calculate_pricing,
    parse_and_calculate_pricing,
};

fn test_signing_key() -> SigningKey {
    SigningKey::from_bytes(&[0x42u8; 32])
}

fn encode_png(width: u32, height: u32, fill: [u8; 4]) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for pixel in img.pixels_mut() {
        *pixel = Rgba(fill);
    }
    let mut out = Vec::new();
    PngEncoder::new(&mut out)
        .write_image(&img, width, height, ExtendedColorType::Rgba8)
        .expect("encode png");
    out
}

fn encode_jpeg(width: u32, height: u32, fill: [u8; 3]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width as usize) * (height as usize) * 3);
    for _ in 0..(width as usize * height as usize) {
        raw.extend_from_slice(&fill);
    }
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, 90)
        .encode(&raw, width, height, ColorType::Rgb8.into())
        .expect("encode jpeg");
    out
}

/// Inserts a minimal EXIF APP1 segment with an Orientation tag right after JPEG SOI (`FF D8`).
fn inject_jpeg_exif_orientation(jpeg: &[u8], orientation: u16) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let mut app1 = Vec::new();
    app1.extend_from_slice(&[0xFF, 0xE1]);
    // TIFF little-endian header + IFD0 with 1 entry (Tag 0x0112 = Orientation)
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"Exif\0\0");
    tiff.extend_from_slice(b"II"); // Little endian
    tiff.extend_from_slice(&42u16.to_le_bytes());
    tiff.extend_from_slice(&8u32.to_le_bytes()); // IFD0 offset
    tiff.extend_from_slice(&1u16.to_le_bytes()); // 1 IFD entry
    tiff.extend_from_slice(&0x0112u16.to_le_bytes()); // Orientation tag
    tiff.extend_from_slice(&3u16.to_le_bytes()); // SHORT
    tiff.extend_from_slice(&1u32.to_le_bytes()); // count = 1
    tiff.extend_from_slice(&orientation.to_le_bytes());
    tiff.extend_from_slice(&0u16.to_le_bytes()); // padding
    tiff.extend_from_slice(&0u32.to_le_bytes()); // next IFD = 0

    let seg_len = u16::try_from(tiff.len() + 2).unwrap();
    app1.extend_from_slice(&seg_len.to_be_bytes());
    app1.extend_from_slice(&tiff);

    let mut out = Vec::with_capacity(jpeg.len() + app1.len());
    out.extend_from_slice(&jpeg[..2]);
    out.extend_from_slice(&app1);
    out.extend_from_slice(&jpeg[2..]);
    out
}

fn encode_webp(width: u32, height: u32, fill: [u8; 4]) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for pixel in img.pixels_mut() {
        *pixel = Rgba(fill);
    }
    let mut out = Vec::new();
    WebPEncoder::new_lossless(&mut out)
        .encode(&img, width, height, ExtendedColorType::Rgba8)
        .expect("encode webp");
    out
}

fn build_zip(entries: &[(&str, &[u8], CompressionMethod)]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = zip::ZipWriter::new(&mut buf);
        for (name, content, method) in entries {
            let options = SimpleFileOptions::default().compression_method(*method);
            if name.ends_with('/') {
                writer.add_directory(*name, options).expect("add dir");
            } else {
                writer.start_file(*name, options).expect("start file");
                writer.write_all(content).expect("write file");
            }
        }
        writer.finish().expect("finish zip");
    }
    buf.into_inner()
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Crafts a minimal valid PNG header with real IHDR CRC-32 and arbitrary dimensions/color without allocating full pixels.
fn craft_png_header_with_depth(
    width: u32,
    height: u32,
    bit_depth: u8,
    color_type: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(57);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    out.extend_from_slice(&13u32.to_be_bytes());
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(bit_depth);
    ihdr.push(color_type);
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&crc32_ieee(&ihdr).to_be_bytes());

    let idat = b"IDAT";
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(idat);
    out.extend_from_slice(&crc32_ieee(idat).to_be_bytes());

    let iend = b"IEND";
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(iend);
    out.extend_from_slice(&crc32_ieee(iend).to_be_bytes());
    out
}

fn craft_png_header(width: u32, height: u32) -> Vec<u8> {
    craft_png_header_with_depth(width, height, 8, 6)
}

/// Independent RFC 2104 HMAC-SHA256 for verifying RFC 5869 HKDF-SHA256 without sharing crate code.
fn independent_hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5Cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn independent_hkdf_sha256_32(ikm: &[u8; 32], salt: &[u8; 16], info: &[u8]) -> [u8; 32] {
    let prk = independent_hmac_sha256(salt, ikm);
    let mut t1_input = Vec::with_capacity(info.len() + 1);
    t1_input.extend_from_slice(info);
    t1_input.push(1u8);
    independent_hmac_sha256(&prk, &t1_input)
}

/// Recursively sorts JSON object keys lexicographically to independently verify RFC 8785 JCS output.
fn sort_json_keys(val: serde_json::Value) -> serde_json::Value {
    match val {
        serde_json::Value::Object(map) => {
            let mut sorted = BTreeMap::new();
            for (k, v) in map {
                sorted.insert(k, sort_json_keys(v));
            }
            serde_json::Value::Object(sorted.into_iter().collect())
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.into_iter().map(sort_json_keys).collect())
        }
        other => other,
    }
}

#[test]
fn pricing_validates_bounds_and_computes_exact_additive_fee() {
    assert_eq!(MIN_NET_UDT_BASE, 1_000_000);
    assert_eq!(MAX_NET_UDT_BASE, 100_000_000_000);

    let min = calculate_pricing(MIN_NET_UDT_BASE).unwrap();
    assert_eq!(
        min,
        PriceBreakdown {
            net_udt_base: 1_000_000,
            fee_base: 15_000,
            buyer_total_base: 1_015_000,
        }
    );

    let rounded = calculate_pricing(1_000_001).unwrap();
    assert_eq!(rounded.fee_base, 15_001);
    assert_eq!(rounded.buyer_total_base, 1_015_002);

    let max = calculate_pricing(MAX_NET_UDT_BASE).unwrap();
    assert_eq!(max.fee_base, 1_500_000_000);
    assert_eq!(max.buyer_total_base, 101_500_000_000);

    for invalid in [0, 999_999, MAX_NET_UDT_BASE + 1, u64::MAX] {
        let err = calculate_pricing(invalid).unwrap_err();
        assert!(matches!(err, DomainError::InvalidPrice(_)));
        let api_resp = ApiError::from(err).into_response();
        assert_eq!(api_resp.status(), StatusCode::BAD_REQUEST);
    }

    assert_eq!(
        parse_and_calculate_pricing("150000000").unwrap().fee_base,
        2_250_000
    );
    assert_eq!(
        parse_and_calculate_pricing("100000000000").unwrap(),
        max
    );
    for invalid_str in [
        "",
        " 1000000",
        "+1000000",
        "-1000000",
        "1.00",
        "abc",
        "999999",
        "18446744073709551616",
    ] {
        assert!(matches!(
            parse_and_calculate_pricing(invalid_str),
            Err(DomainError::InvalidPrice(_))
        ));
    }
}

#[test]
fn anti_bomb_sniffs_supported_formats_and_rejects_invalid_magic_and_image_bombs() {
    let png = encode_png(16, 16, [20, 40, 60, 255]);
    assert_eq!(sniff_file_type(&png).unwrap(), FileType::Png);

    let jpg = encode_jpeg(16, 16, [200, 100, 50]);
    assert_eq!(sniff_file_type(&jpg).unwrap(), FileType::Jpeg);
    assert_eq!(validate_image_bounds(&jpg, FileType::Jpeg).unwrap(), (16, 16));

    let webp = encode_webp(16, 16, [10, 200, 30, 255]);
    assert_eq!(sniff_file_type(&webp).unwrap(), FileType::Webp);
    assert_eq!(
        validate_image_bounds(&webp, FileType::Webp).unwrap(),
        (16, 16)
    );

    let zip_bytes = build_zip(&[("a.txt", b"hello", CompressionMethod::Stored)]);
    assert_eq!(sniff_file_type(&zip_bytes).unwrap(), FileType::Zip);

    for bad in [
        b"".as_slice(),
        b"%PDF-1.7\n",
        b"GIF89a\x01\x00\x01\x00",
        b"\x7fELF\x02\x01\x01\x00",
        b"RIFF\x00\x00\x00\x00WAVE",
    ] {
        let err = sniff_file_type(bad).unwrap_err();
        assert!(matches!(err, DomainError::AntiBombRejected(_)));
        let resp = ApiError::from(err).into_response();
        assert_eq!(resp.status(), StatusCode::UNPROCESSABLE_ENTITY);
    }

    // Horizontal and vertical > 12,000 px rejected pre-decode without allocating RGBA
    let over_width = craft_png_header(MAX_IMAGE_DIMENSION + 1, 100);
    let err_w = validate_image_bounds(&over_width, FileType::Png).unwrap_err();
    assert!(matches!(err_w, DomainError::AntiBombRejected(ref msg) if !msg.contains("CRC")));

    let over_height = craft_png_header(100, MAX_IMAGE_DIMENSION + 1);
    let err_h = validate_image_bounds(&over_height, FileType::Png).unwrap_err();
    assert!(matches!(err_h, DomainError::AntiBombRejected(ref msg) if !msg.contains("CRC")));

    // > 100 MP (10_001 x 10_000) rejected even though each edge <= 12_000
    let over_mp = craft_png_header(10_001, 10_000);
    let err_mp = validate_image_bounds(&over_mp, FileType::Png).unwrap_err();
    assert!(matches!(err_mp, DomainError::AntiBombRejected(ref msg) if msg.contains("100 MP")));

    // 16-bit RGBA 100 MP PNG (800 MB > 512 MiB alloc cap) rejected inside validate_image_bounds
    let over_alloc_16bit = craft_png_header_with_depth(10_000, 10_000, 16, 6);
    assert!(matches!(
        validate_image_bounds(&over_alloc_16bit, FileType::Png),
        Err(DomainError::AntiBombRejected(ref msg)) if msg.contains("536870912")
    ));

    // Direct render_watermarked_preview call on 12_000 x 12_000 grayscale (144 MP) rejected by 100 MP cap
    let direct_144mp_l8 = craft_png_header_with_depth(12_000, 12_000, 8, 0);
    assert!(matches!(
        render_watermarked_preview(&direct_144mp_l8, FileType::Png),
        Err(DomainError::AntiBombRejected(ref msg)) if msg.contains("100 MP")
    ));

    // 10_000 x 10_000 8-bit RGBA (exact 100 MP, 400 MB <= 512 MiB) header bounds pass
    let exact_100mp = craft_png_header(10_000, 10_000);
    assert_eq!(
        validate_image_bounds(&exact_100mp, FileType::Png).unwrap(),
        (10_000, 10_000)
    );

    let zero_dim = craft_png_header(0, 100);
    assert!(matches!(
        validate_image_bounds(&zero_dim, FileType::Png),
        Err(DomainError::AntiBombRejected(_))
    ));
}

#[test]
fn anti_bomb_zip_validates_bounds_headers_overlap_symlinks_and_rejects_bombs() {
    // Directories excluded from regular count; 0-byte stored entry allowed
    let valid_zip = build_zip(&[
        ("empty_dir/", b"", CompressionMethod::Stored),
        ("nested/dir/", b"", CompressionMethod::Stored),
        ("nested/empty.txt", b"", CompressionMethod::Stored),
        (
            "nested/hello.txt",
            b"hello kagidrop",
            CompressionMethod::Deflated,
        ),
    ]);
    let (entries, total_uncompressed) = inspect_zip_streaming(&valid_zip).unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].path, "nested/empty.txt");
    assert_eq!(entries[0].size_bytes, 0);
    assert_eq!(entries[0].sha256, sha256_hex(b""));
    assert_eq!(entries[1].path, "nested/hello.txt");
    assert_eq!(entries[1].size_bytes, 14);
    assert_eq!(entries[1].sha256, sha256_hex(b"hello kagidrop"));
    assert_eq!(total_uncompressed, 14);

    // 5,000 regular entries + directory passes; 5,001 regular entries fails
    let file_names: Vec<String> = (0..=MAX_ZIP_REGULAR_ENTRIES)
        .map(|i| format!("top/f_{i:04}.txt"))
        .collect();
    let mut five_k_specs: Vec<(&str, &[u8], CompressionMethod)> =
        vec![("top/", b"", CompressionMethod::Stored)];
    for name in &file_names[..MAX_ZIP_REGULAR_ENTRIES] {
        five_k_specs.push((name.as_str(), b"", CompressionMethod::Stored));
    }
    let ok_5000 = build_zip(&five_k_specs);
    assert_eq!(
        inspect_zip_streaming(&ok_5000).unwrap().0.len(),
        MAX_ZIP_REGULAR_ENTRIES
    );

    five_k_specs.push((
        file_names[MAX_ZIP_REGULAR_ENTRIES].as_str(),
        b"",
        CompressionMethod::Stored,
    ));
    let over_5000 = build_zip(&five_k_specs);
    assert!(matches!(
        inspect_zip_streaming(&over_5000),
        Err(DomainError::AntiBombRejected(_))
    ));

    // > 20,000 total archive records (directory-only CPU DoS) rejected
    let dir_names: Vec<String> = (0..=MAX_ZIP_TOTAL_ARCHIVE_ENTRIES)
        .map(|i| format!("d_{i:05}/"))
        .collect();
    let dir_specs: Vec<(&str, &[u8], CompressionMethod)> = dir_names
        .iter()
        .map(|d| (d.as_str(), b"".as_slice(), CompressionMethod::Stored))
        .collect();
    let over_20k_dirs = build_zip(&dir_specs);
    assert!(matches!(
        inspect_zip_streaming(&over_20k_dirs),
        Err(DomainError::AntiBombRejected(_))
    ));

    // > 500 MiB declared uncompressed size even with <= 100:1 compression ratio & valid archive_len
    let mut pseudo_random = vec![0u8; 5_300_000];
    let mut lcg: u64 = 0x1234_5678_9ABC_DEF0;
    for b in &mut pseudo_random {
        lcg = lcg.wrapping_mul(6364136223846793005).wrapping_add(1);
        *b = (lcg >> 32) as u8;
    }
    let mut large_zip = build_zip(&[("blob.bin", &pseudo_random, CompressionMethod::Stored)]);
    let orig_len_le = (pseudo_random.len() as u32).to_le_bytes();
    let over_500m_le = ((MAX_ZIP_UNCOMPRESSED_BYTES + 1) as u32).to_le_bytes();
    // Patch ONLY uncompressed_size in local header (+22) and central dir (+24), leaving compressed_size = 5.3 MB
    let cd_pos = large_zip.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    assert_eq!(&large_zip[22..26], &orig_len_le);
    assert_eq!(&large_zip[cd_pos + 24..cd_pos + 28], &orig_len_le);
    large_zip[22..26].copy_from_slice(&over_500m_le);
    large_zip[cd_pos + 24..cd_pos + 28].copy_from_slice(&over_500m_le);
    assert!(matches!(
        inspect_zip_streaming(&large_zip),
        Err(DomainError::AntiBombRejected(ref msg)) if msg.contains("524288000")
    ));

    // > 100:1 single-entry compression ratio rejected
    let compressible = vec![0u8; 256 * 1024];
    let ratio_bomb = build_zip(&[("zeros.bin", &compressible, CompressionMethod::Deflated)]);
    assert!(matches!(
        inspect_zip_streaming(&ratio_bomb),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Multi-entry cumulative > 100:1 ratio (10 entries each ~60 KB deflated, overall ratio > 100:1)
    let multi_chunk = vec![0x5Au8; 60_000];
    let multi_bomb = build_zip(&[
        ("a.bin", &multi_chunk, CompressionMethod::Deflated),
        ("b.bin", &multi_chunk, CompressionMethod::Deflated),
        ("c.bin", &multi_chunk, CompressionMethod::Deflated),
        ("d.bin", &multi_chunk, CompressionMethod::Deflated),
    ]);
    assert!(matches!(
        inspect_zip_streaming(&multi_bomb),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Inflated compressed_size exceeding archive.len() rejected
    let mut inflated_comp = build_zip(&[("small.txt", b"hello world!", CompressionMethod::Deflated)]);
    let cd_infl = inflated_comp.windows(4).position(|w| w == b"PK\x01\x02").unwrap();
    let bogus_comp = 9_999_999u32.to_le_bytes();
    inflated_comp[18..22].copy_from_slice(&bogus_comp);
    inflated_comp[cd_infl + 20..cd_infl + 24].copy_from_slice(&bogus_comp);
    assert!(matches!(
        inspect_zip_streaming(&inflated_comp),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Duplicate filename in Central Directory rejected by validate_header_consistency
    let dup_zip = build_zip(&[
        ("dup.txt", b"first", CompressionMethod::Stored),
        ("sec.txt", b"second", CompressionMethod::Stored),
    ]);
    let mut dup_patched = dup_zip.clone();
    let sec_cd = dup_patched
        .windows(7)
        .rposition(|w| w == b"sec.txt")
        .unwrap();
    dup_patched[sec_cd..sec_cd + 7].copy_from_slice(b"dup.txt");
    let sec_lh = dup_patched
        .windows(7)
        .position(|w| w == b"sec.txt")
        .unwrap();
    dup_patched[sec_lh..sec_lh + 7].copy_from_slice(b"dup.txt");
    assert!(matches!(
        inspect_zip_streaming(&dup_patched),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Prepended junk (non-zero archive offset) rejected
    let mut prepended = b"JUNK".to_vec();
    prepended.extend_from_slice(&valid_zip);
    // Sniff rejects non-PK magic, and calling inspect_zip_streaming directly rejects non-zero offset
    assert!(matches!(
        inspect_zip_streaming(&prepended),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Traversal, backslash, symlink, and non-empty directory entries rejected
    let traversal_zip = build_zip(&[("../evil.txt", b"x", CompressionMethod::Stored)]);
    assert!(matches!(
        inspect_zip_streaming(&traversal_zip),
        Err(DomainError::AntiBombRejected(_))
    ));

    let backslash_zip = build_zip(&[(r"dir\file.txt", b"x", CompressionMethod::Stored)]);
    assert!(matches!(
        inspect_zip_streaming(&backslash_zip),
        Err(DomainError::AntiBombRejected(_))
    ));

    let mut symlink_zip = Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut symlink_zip);
        w.add_symlink("link.txt", "target.txt", SimpleFileOptions::default())
            .unwrap();
        w.finish().unwrap();
    }
    assert!(matches!(
        inspect_zip_streaming(&symlink_zip.into_inner()),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Non-empty directory record ('dir/' claiming payload) rejected
    let mut dirty_dir_zip = build_zip(&[("dir/placeholder.txt", b"payload", CompressionMethod::Stored)]);
    if let Some(local_pos) = dirty_dir_zip.windows(19).position(|w| w == b"dir/placeholder.txt") {
        dirty_dir_zip[local_pos..local_pos + 19].copy_from_slice(b"dir/\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00");
    }
    // Use zip::ZipWriter raw directory name with non-zero uncompressed size in headers:
    let mut non_empty_dir_zip = build_zip(&[("dir/", b"", CompressionMethod::Stored)]);
    for sig in [b"PK\x03\x04", b"PK\x01\x02"] {
        if let Some(pos) = non_empty_dir_zip.windows(4).position(|w| w == sig) {
            let size_offset = if sig == b"PK\x03\x04" { pos + 22 } else { pos + 24 };
            non_empty_dir_zip[size_offset..size_offset + 4].copy_from_slice(&5u32.to_le_bytes());
        }
    }
    assert!(matches!(
        inspect_zip_streaming(&non_empty_dir_zip),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Control and Unicode bidi characters in ZIP entry names rejected
    for bad_entry in ["ctrl\x07.txt", "bidi\u{202E}txt.exe"] {
        let bad_char_zip = build_zip(&[(bad_entry, b"x", CompressionMethod::Stored)]);
        assert!(
            matches!(inspect_zip_streaming(&bad_char_zip), Err(DomainError::AntiBombRejected(_))),
            "expected ZIP entry '{bad_entry}' to be rejected"
        );
    }

    // Spoofed local & central header uncompressed size claiming 10 bytes for a 10 KB stream
    let payload = vec![b'A'; 10_000];
    let mut spoof_zip = build_zip(&[("spoof.txt", &payload, CompressionMethod::Deflated)]);
    let actual_len_le = (payload.len() as u32).to_le_bytes();
    for idx in 0..spoof_zip.len().saturating_sub(4) {
        if spoof_zip[idx..idx + 4] == actual_len_le {
            spoof_zip[idx..idx + 4].copy_from_slice(&10u32.to_le_bytes());
        }
    }
    assert!(matches!(
        inspect_zip_streaming(&spoof_zip),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Encrypted entry rejected
    let mut encrypted_zip = build_zip(&[("secret.txt", b"secret", CompressionMethod::Stored)]);
    encrypted_zip[6] |= 0x01;
    if let Some(cd_pos) = encrypted_zip.windows(4).position(|w| w == b"PK\x01\x02") {
        encrypted_zip[cd_pos + 8] |= 0x01;
    }
    assert!(matches!(
        inspect_zip_streaming(&encrypted_zip),
        Err(DomainError::AntiBombRejected(_))
    ));

    // Corrupt / truncated ZIP rejected
    let truncated = &valid_zip[..valid_zip.len() / 2];
    assert!(matches!(
        inspect_zip_streaming(truncated),
        Err(DomainError::AntiBombRejected(_))
    ));
}

#[test]
fn watermark_resizes_landscape_and_portrait_handles_exif_and_blends_alpha() {
    // 1. Landscape resize (2400x1200 -> 1920x960) + pixel modification
    let big_png = encode_png(2400, 1200, [240, 240, 240, 255]);
    let (preview_png, ct_png) = render_watermarked_preview(&big_png, FileType::Png).unwrap();
    assert_eq!(ct_png, "image/png");
    let decoded_png = ImageReader::new(Cursor::new(&preview_png))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(
        (decoded_png.width(), decoded_png.height()),
        (MAX_PREVIEW_EDGE_PX, 960)
    );
    assert!(
        decoded_png
            .into_rgba8()
            .pixels()
            .any(|p| p.0 != [240, 240, 240, 255])
    );

    // 2. Portrait resize (1200x2400 -> 960x1920)
    let tall_png = encode_png(1200, 2400, [20, 40, 80, 255]);
    let (preview_tall, _) = render_watermarked_preview(&tall_png, FileType::Png).unwrap();
    let decoded_tall = ImageReader::new(Cursor::new(&preview_tall))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!(
        (decoded_tall.width(), decoded_tall.height()),
        (960, MAX_PREVIEW_EDGE_PX)
    );

    // 3. Transparent PNG (alpha = 0) gets non-zero alpha watermark
    let transparent_png = encode_png(300, 200, [0, 0, 0, 0]);
    let (preview_trans_png, _) =
        render_watermarked_preview(&transparent_png, FileType::Png).unwrap();
    let decoded_trans_png = ImageReader::new(Cursor::new(&preview_trans_png))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap()
        .into_rgba8();
    assert!(
        decoded_trans_png.pixels().any(|p| p.0[3] > 0),
        "watermark must set non-zero alpha over transparent PNG regions"
    );

    // 4. Transparent WebP (alpha = 0) gets non-zero alpha watermark
    let transparent_webp = encode_webp(300, 200, [0, 0, 0, 0]);
    let (preview_trans_webp, ct_webp) =
        render_watermarked_preview(&transparent_webp, FileType::Webp).unwrap();
    assert_eq!(ct_webp, "image/webp");
    let decoded_trans_webp = ImageReader::new(Cursor::new(&preview_trans_webp))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap()
        .into_rgba8();
    assert!(
        decoded_trans_webp.pixels().any(|p| p.0[3] > 0),
        "watermark must set non-zero alpha over transparent WebP regions"
    );

    // 5. JPEG preview pixel alteration + EXIF orientation (Orientation 6: 320x160 -> 160x320)
    let raw_jpg = encode_jpeg(320, 160, [30, 30, 30]);
    let oriented_jpg = inject_jpeg_exif_orientation(&raw_jpg, 6);
    let (preview_jpg, ct_jpg) = render_watermarked_preview(&oriented_jpg, FileType::Jpeg).unwrap();
    assert_eq!(ct_jpg, "image/jpeg");
    let decoded_jpg = ImageReader::new(Cursor::new(&preview_jpg))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap();
    assert_eq!((decoded_jpg.width(), decoded_jpg.height()), (160, 320));
    let rgba_jpg = decoded_jpg.into_rgba8();
    assert!(
        rgba_jpg
            .pixels()
            .any(|p| p.0[0].abs_diff(30) > 20 || p.0[1].abs_diff(30) > 20),
        "watermarked JPEG preview must visibly modify pixels"
    );

    // 6. Tiny 1x1 edge case must not panic and modifies the pixel
    let tiny = encode_png(1, 1, [255, 255, 255, 255]);
    let (tiny_preview, _) = render_watermarked_preview(&tiny, FileType::Png).unwrap();
    let decoded_tiny = ImageReader::new(Cursor::new(&tiny_preview))
        .with_guessed_format()
        .unwrap()
        .decode()
        .unwrap()
        .into_rgba8();
    assert_ne!(decoded_tiny.get_pixel(0, 0).0, [255, 255, 255, 255]);
}

#[test]
fn crypto_hkdf_known_vector_aes_gcm_direct_decrypt_and_seller_token() {
    assert_eq!(HKDF_INFO_AES_256_GCM_V1, b"kagidrop-aes-256-gcm-v1");

    // Independent RFC 5869 HKDF-SHA256 verification
    let fixed_k = [0x11u8; 32];
    let fixed_s = [0x22u8; 16];
    let expected_okm = independent_hkdf_sha256_32(&fixed_k, &fixed_s, HKDF_INFO_AES_256_GCM_V1);
    assert_eq!(
        &*derive_aes_key(&fixed_k, &fixed_s).unwrap(),
        &expected_okm
    );

    let secrets = generate_drop_secrets().unwrap();
    assert_eq!(secrets.salt_b64url.len(), 22);
    let decoded_salt = decode_salt_b64url(&secrets.salt_b64url).unwrap();
    assert_eq!(&*decoded_salt, &*secrets.salt);
    assert_eq!(secrets.payment_hash_hex, sha256_hex(&*secrets.preimage_k));
    assert_eq!(
        secrets.seller_token_hash_hex,
        sha256_hex(secrets.seller_token.as_bytes())
    );
    assert!(verify_seller_token(
        &secrets.seller_token,
        &secrets.seller_token_hash_hex
    ));
    assert!(!verify_seller_token(
        "wrong-token",
        &secrets.seller_token_hash_hex
    ));
    assert!(!verify_seller_token("", &secrets.seller_token_hash_hex));

    for bad_salt in [
        "",
        "too_short",
        "too_long_salt_1234567890",
        "AbCdEfGhIjKlMnOpQrSt==",
        "AbCdEfGhIjKlMnOpQrSt!@",
    ] {
        assert!(decode_salt_b64url(bad_salt).is_err());
    }

    let dbg = format!("{secrets:?}");
    assert!(!dbg.contains(&*secrets.salt_b64url));
    assert!(!dbg.contains(&*secrets.seller_token));
    assert!(!dbg.contains(&hex::encode(*secrets.preimage_k)));
    assert!(dbg.contains("[REDACTED]"));

    // 1. Tight Vec encryption + independent Aes256Gcm wire-layout decryption
    let original = b"kagidrop zero-retention atomic payload 12345".to_vec();
    let mut tight_buf = Zeroizing::new(original.clone());
    let (blob, ct_sha) =
        encrypt_in_place_with_nonce(&mut tight_buf, &secrets.preimage_k, &secrets.salt).unwrap();
    assert!(tight_buf.is_empty());
    assert_eq!(
        blob.len(),
        original.len() + AES_GCM_NONCE_LEN + AES_GCM_TAG_LEN
    );
    assert_eq!(ct_sha, sha256_hex(&blob));

    // Decrypt directly using independent Aes256Gcm + RFC 5869 key + explicit nonce[..12] + empty AAD b""
    let indep_key =
        independent_hkdf_sha256_32(&secrets.preimage_k, &secrets.salt, HKDF_INFO_AES_256_GCM_V1);
    let cipher = Aes256Gcm::new_from_slice(&indep_key).unwrap();
    let nonce = Nonce::try_from(&blob[..12]).unwrap();
    let mut direct_pt = blob[12..].to_vec();
    cipher.decrypt_in_place(&nonce, b"", &mut direct_pt).unwrap();
    assert_eq!(direct_pt, original);

    // 2. Pre-reserved Vec (headroom = AES_GCM_OVERHEAD_BYTES) encrypts strictly in-place without realloc
    let mut prereserved = Zeroizing::new(Vec::with_capacity(original.len() + AES_GCM_OVERHEAD_BYTES));
    prereserved.extend_from_slice(&original);
    let initial_ptr = prereserved.as_ptr() as usize;
    let (blob_in_place, _) =
        encrypt_in_place_with_nonce(&mut prereserved, &secrets.preimage_k, &secrets.salt).unwrap();
    assert_eq!(blob_in_place.as_ptr() as usize, initial_ptr);
    assert!(prereserved.is_empty());
    assert_eq!(
        &*decrypt_blob_for_verification(&blob_in_place, &secrets.preimage_k, &secrets.salt)
            .unwrap(),
        &original
    );

    // Tamper ciphertext, wrong salt, wrong preimage -> auth failure
    let mut tampered = blob.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF;
    assert!(decrypt_blob_for_verification(&tampered, &secrets.preimage_k, &secrets.salt).is_err());

    let mut wrong_salt = *secrets.salt;
    wrong_salt[0] ^= 0x01;
    assert!(decrypt_blob_for_verification(&blob, &secrets.preimage_k, &wrong_salt).is_err());

    let mut wrong_k = *secrets.preimage_k;
    wrong_k[0] ^= 0x01;
    assert!(decrypt_blob_for_verification(&blob, &wrong_k, &secrets.salt).is_err());
}

#[test]
fn end_to_end_attest_and_encrypt_jcs_vector_and_validation_guards() {
    let key = test_signing_key();
    let expected_pubkey_hex = hex::encode(key.verifying_key().to_bytes());

    // 1. Image end-to-end (with trimmable filename)
    let img_bytes = encode_png(320, 240, [45, 90, 180, 255]);
    let img_sha = sha256_hex(&img_bytes);
    let img_len = img_bytes.len() as u64;
    let img_drop_id = DropId::new();
    let expiry = 1_800_000_000i64;

    let attest_input = AttestInput {
        drop_id: img_drop_id.clone(),
        filename: "  concept-art.png  ".to_string(),
        plaintext_buf: Zeroizing::new(img_bytes),
        net_udt_base: 150_000_000,
        expiry_unix: expiry,
    };
    let in_dbg = format!("{attest_input:?}");
    assert!(in_dbg.contains(img_drop_id.as_str()));
    assert!(in_dbg.contains("plaintext_len"));

    let img_out = attest_and_encrypt(attest_input, &key).unwrap();
    let out_dbg = format!("{img_out:?}");
    assert!(!out_dbg.contains(&*img_out.salt_b64url));
    assert!(!out_dbg.contains(&*img_out.seller_token));
    assert!(out_dbg.contains("[REDACTED]"));

    assert_eq!(img_out.file_type, FileType::Png);
    assert_eq!(img_out.pricing.net_udt_base, 150_000_000);
    assert_eq!(img_out.pricing.fee_base, 2_250_000);
    assert_eq!(img_out.pricing.buyer_total_base, 152_250_000);
    assert_eq!(img_out.preview_content_type, "image/png");
    assert_eq!(img_out.manifest.version, MANIFEST_VERSION);
    assert_eq!(img_out.manifest.hash_algorithm, MANIFEST_HASH_ALGORITHM);
    assert_eq!(img_out.manifest.drop_id, img_drop_id.as_str());
    assert_eq!(img_out.manifest.file_type, FileType::Png);
    assert_eq!(img_out.manifest.filename, "concept-art.png");
    assert_eq!(img_out.manifest.expiry_unix, expiry);
    assert_eq!(img_out.manifest.plaintext_size_bytes, img_len);
    assert_eq!(img_out.manifest.plaintext_sha256, img_sha);
    assert_eq!(
        img_out.manifest.payment_hash,
        sha256_hex(&*img_out.preimage_k)
    );
    assert_eq!(
        img_out.seller_token_hash_hex,
        sha256_hex(img_out.seller_token.as_bytes())
    );
    assert_eq!(
        img_out.manifest.ciphertext_sha256,
        sha256_hex(&img_out.ciphertext_blob)
    );
    assert_eq!(
        img_out.manifest.preview_sha256,
        sha256_hex(&img_out.preview_bytes)
    );
    assert_eq!(img_out.manifest.zip_entries_count, 0);
    assert!(img_out.manifest.zip_entries.is_empty());
    assert_eq!(img_out.manifest.udt_amount, "150000000");
    assert_eq!(img_out.manifest.worker_pubkey_ed25519, expected_pubkey_hex);
    assert_eq!(img_out.manifest.worker_signature.len(), 128);

    // Independent RFC 8785 JCS check: parse manifest_json, strip worker_signature, sort keys lexicographically
    let mut parsed_obj: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&img_out.manifest_json).unwrap();
    assert_eq!(parsed_obj["zip_entries"], serde_json::json!([]));
    parsed_obj.remove("worker_signature");
    let indep_jcs =
        serde_json::to_string(&sort_json_keys(serde_json::Value::Object(parsed_obj))).unwrap();
    let canonical = canonicalize_manifest_for_signing(&img_out.manifest).unwrap();
    assert_eq!(canonical, indep_jcs);
    assert!(canonical.starts_with("{\"ciphertext_sha256\":"));
    assert!(!canonical.contains("worker_signature"));

    verify_manifest_signature(&img_out.manifest, &expected_pubkey_hex).unwrap();

    // Reject uppercase worker_signature, tampered amount, wrong version/algo/count, wrong pubkey
    let mut upper_sig = img_out.manifest.clone();
    upper_sig.worker_signature = upper_sig.worker_signature.to_ascii_uppercase();
    assert!(verify_manifest_signature(&upper_sig, &expected_pubkey_hex).is_err());

    let mut bad_manifest = img_out.manifest.clone();
    bad_manifest.udt_amount = "150000001".to_string();
    assert!(verify_manifest_signature(&bad_manifest, &expected_pubkey_hex).is_err());

    let mut bad_ver = img_out.manifest.clone();
    bad_ver.version = "2.0".to_string();
    assert!(verify_manifest_signature(&bad_ver, &expected_pubkey_hex).is_err());

    let mut bad_algo = img_out.manifest.clone();
    bad_algo.hash_algorithm = "ckb_hash".to_string();
    assert!(verify_manifest_signature(&bad_algo, &expected_pubkey_hex).is_err());

    let mut bad_count = img_out.manifest.clone();
    bad_count.zip_entries_count = 1;
    assert!(verify_manifest_signature(&bad_count, &expected_pubkey_hex).is_err());

    assert!(verify_manifest_signature(&img_out.manifest, &"00".repeat(32)).is_err());

    // Decrypt roundtrip matches plaintext SHA-256 100%
    let decoded_salt = decode_salt_b64url(&img_out.salt_b64url).unwrap();
    let decrypted_img = decrypt_blob_for_verification(
        &img_out.ciphertext_blob,
        &img_out.preimage_k,
        &decoded_salt,
    )
    .unwrap();
    assert_eq!(sha256_hex(&decrypted_img), img_out.manifest.plaintext_sha256);

    // Filename and expiry validation checks on attest_and_encrypt
    let long_name = "a".repeat(256);
    for bad_filename in [
        "",
        "   ",
        ".",
        "..",
        "../secret.png",
        "dir/file.png",
        r"dir\file.png",
        "bad\0.png",
        "line\nbreak.png",
        "bidi\u{202E}png.exe",
        ".png",
        "file.png.",
        "payload.html",
        "drop.exe",
        "photo.jpg",
        long_name.as_str(),
    ] {
        let res = attest_and_encrypt(
            AttestInput {
                drop_id: DropId::new(),
                filename: bad_filename.to_string(),
                plaintext_buf: Zeroizing::new(encode_png(4, 4, [1, 2, 3, 255])),
                net_udt_base: MIN_NET_UDT_BASE,
                expiry_unix: expiry,
            },
            &key,
        );
        assert!(
            matches!(res, Err(DomainError::InvalidInput(_))),
            "expected filename '{bad_filename}' to be rejected"
        );
    }

    // Extensionless fallback name ("deliverable") remains accepted for valid sniffed bytes
    let extensionless = attest_and_encrypt(
        AttestInput {
            drop_id: DropId::new(),
            filename: "deliverable".to_string(),
            plaintext_buf: Zeroizing::new(encode_png(4, 4, [1, 2, 3, 255])),
            net_udt_base: MIN_NET_UDT_BASE,
            expiry_unix: expiry,
        },
        &key,
    )
    .unwrap();
    assert_eq!(extensionless.manifest.filename, "deliverable");

    for bad_expiry in [0, -100, 9_007_199_254_740_992] {
        let res = attest_and_encrypt(
            AttestInput {
                drop_id: DropId::new(),
                filename: "ok.png".to_string(),
                plaintext_buf: Zeroizing::new(encode_png(4, 4, [1, 2, 3, 255])),
                net_udt_base: MIN_NET_UDT_BASE,
                expiry_unix: bad_expiry,
            },
            &key,
        );
        assert!(matches!(res, Err(DomainError::InvalidInput(_))));
    }

    // 2. ZIP end-to-end
    let zip_bytes = build_zip(&[
        ("assets/", b"", CompressionMethod::Stored),
        ("assets/logo.svg", b"<svg></svg>", CompressionMethod::Deflated),
        ("assets/readme.txt", b"kagidrop", CompressionMethod::Stored),
    ]);
    let zip_sha = sha256_hex(&zip_bytes);
    let zip_out = attest_and_encrypt(
        AttestInput {
            drop_id: DropId::new(),
            filename: "bundle.zip".to_string(),
            plaintext_buf: Zeroizing::new(zip_bytes),
            net_udt_base: 10_000_000,
            expiry_unix: expiry,
        },
        &key,
    )
    .unwrap();

    assert_eq!(zip_out.file_type, FileType::Zip);
    assert_eq!(zip_out.preview_content_type, "application/json");
    assert_eq!(zip_out.manifest.zip_entries_count, 2);
    assert_eq!(zip_out.manifest.zip_entries.len(), 2);
    assert_eq!(
        zip_out.manifest.payment_hash,
        sha256_hex(&*zip_out.preimage_k)
    );
    assert_eq!(
        zip_out.manifest.preview_sha256,
        sha256_hex(&zip_out.preview_bytes)
    );
    let expected_jcs_entries = serde_jcs::to_vec(&zip_out.manifest.zip_entries).unwrap();
    assert_eq!(zip_out.preview_bytes, expected_jcs_entries);
    verify_manifest_signature(&zip_out.manifest, &expected_pubkey_hex).unwrap();

    let zip_salt = decode_salt_b64url(&zip_out.salt_b64url).unwrap();
    let decrypted_zip =
        decrypt_blob_for_verification(&zip_out.ciphertext_blob, &zip_out.preimage_k, &zip_salt)
            .unwrap();
    assert_eq!(sha256_hex(&decrypted_zip), zip_sha);

    assert!(matches!(
        inspect_payload(&encode_png(10, 10, [1, 2, 3, 255])).unwrap(),
        InspectedPayload::Image { .. }
    ));

    let mut decrypted_archive = zip::ZipArchive::new(Cursor::new(&*decrypted_zip)).unwrap();
    let mut f = decrypted_archive.by_name("assets/logo.svg").unwrap();
    let mut content = String::new();
    f.read_to_string(&mut content).unwrap();
    assert_eq!(content, "<svg></svg>");
}

#[test]
fn verifies_shared_rust_typescript_golden_crypto_interop_fixture() {
    let fixture_raw = include_str!("../../../fixtures/crypto-interop-golden-v1.json");
    let fixture: serde_json::Value = serde_json::from_str(fixture_raw).expect("parse golden fixture JSON");

    let pubkey_hex = fixture["pubkey_hex"].as_str().unwrap();
    let expected_canonical = fixture["canonical_json"].as_str().unwrap();
    let expected_sig = fixture["signature_ed25519"].as_str().unwrap();
    let plaintext_utf8 = fixture["plaintext_utf8"].as_str().unwrap();
    let expected_plaintext_sha = fixture["sha256_plaintext"].as_str().unwrap();
    let salt_b64url = fixture["salt_b64url"].as_str().unwrap();
    let preimage_k_hex = fixture["preimage_k_hex"].as_str().unwrap();
    let nonce_hex = fixture["nonce_hex"].as_str().unwrap();
    let ciphertext_hex = fixture["ciphertext_hex"].as_str().unwrap();

    let manifest: AttestationManifest =
        serde_json::from_value(fixture["manifest"].clone()).expect("deserialize golden manifest");
    assert_eq!(manifest.drop_id, "kd_01JE0ABC1234567890RUST01");
    assert_eq!(manifest.worker_pubkey_ed25519, pubkey_hex);
    assert_eq!(manifest.worker_signature, expected_sig);

    let rust_canonical =
        canonicalize_manifest_for_signing(&manifest).expect("canonicalize manifest via JCS");
    assert_eq!(
        rust_canonical, expected_canonical,
        "Rust RFC 8785 JCS must match TypeScript canonicalize() byte-for-byte"
    );

    verify_manifest_signature(&manifest, pubkey_hex)
        .expect("Rust strict Ed25519 verification must accept shared golden fixture");

    // Reconstruct deterministic AES-256-GCM encryption from K, salt, and fixed nonce
    let k_vec = hex::decode(preimage_k_hex).unwrap();
    let k_arr: [u8; 32] = k_vec.as_slice().try_into().unwrap();
    let salt_arr = decode_salt_b64url(salt_b64url).unwrap();
    let k_aes = derive_aes_key(&k_arr, &salt_arr).unwrap();
    let cipher = Aes256Gcm::new_from_slice(k_aes.as_slice()).unwrap();
    let nonce_vec = hex::decode(nonce_hex).unwrap();
    let nonce = Nonce::try_from(nonce_vec.as_slice()).unwrap();
    let mut pt_buf = plaintext_utf8.as_bytes().to_vec();
    cipher.encrypt_in_place(&nonce, b"", &mut pt_buf).unwrap();
    let mut expected_blob = nonce_vec;
    expected_blob.extend_from_slice(&pt_buf);
    assert_eq!(
        hex::encode(&expected_blob),
        ciphertext_hex,
        "Rust HKDF-SHA256 + AES-256-GCM output must match shared golden fixture"
    );

    let ciphertext_bytes = hex::decode(ciphertext_hex).unwrap();
    let decrypted = decrypt_blob_for_verification(&ciphertext_bytes, &k_arr, &salt_arr)
        .expect("decrypt shared golden fixture ciphertext");
    assert_eq!(&*decrypted, plaintext_utf8.as_bytes());
    assert_eq!(sha256_hex(&decrypted), expected_plaintext_sha);
    assert_eq!(sha256_hex(&k_arr), manifest.payment_hash);
}
