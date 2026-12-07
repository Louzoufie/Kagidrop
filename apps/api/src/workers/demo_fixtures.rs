//! Bundled pre-seeded demo drop payloads compiled inside `apps/api/src/workers/` (`AD-1`, `AD-4`, `FR-14`).

use std::io::{Cursor, Write};
use std::sync::OnceLock;

use image::codecs::png::{CompressionType, FilterType, PngEncoder};
use image::{ExtendedColorType, ImageEncoder, RgbaImage};
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

use crate::application::demo_registry::DemoSlot;

pub const HD_IMAGE_DEMO_FILENAME: &str = "Hero_Sculpt_Studio_HD.png";
pub const HD_IMAGE_DEMO_NET_UDT_BASE: u64 = 25_000_000;

pub const ZIP_ARCHIVE_DEMO_FILENAME: &str = "bali-brand-kit-v3.zip";
pub const ZIP_ARCHIVE_DEMO_NET_UDT_BASE: u64 = 45_000_000;

const HD_WIDTH: u32 = 1_920;
const HD_HEIGHT: u32 = 1_080;

static HD_IMAGE_PNG: OnceLock<Vec<u8>> = OnceLock::new();
static ZIP_ARCHIVE_BYTES: OnceLock<Vec<u8>> = OnceLock::new();

pub(crate) struct DemoFixtureSpec {
    pub filename: &'static str,
    pub net_udt_base: u64,
    pub bytes: &'static [u8],
}

pub(crate) fn demo_fixture_spec(slot: DemoSlot) -> DemoFixtureSpec {
    match slot {
        DemoSlot::HdImage => DemoFixtureSpec {
            filename: HD_IMAGE_DEMO_FILENAME,
            net_udt_base: HD_IMAGE_DEMO_NET_UDT_BASE,
            bytes: hd_image_fixture_bytes(),
        },
        DemoSlot::ZipArchive => DemoFixtureSpec {
            filename: ZIP_ARCHIVE_DEMO_FILENAME,
            net_udt_base: ZIP_ARCHIVE_DEMO_NET_UDT_BASE,
            bytes: zip_archive_fixture_bytes(),
        },
    }
}

/// Returns the deterministic `1920x1080` Studio Graphite + Kagi Brass PNG fixture bytes.
#[must_use]
pub fn hd_image_fixture_bytes() -> &'static [u8] {
    HD_IMAGE_PNG
        .get_or_init(build_hd_studio_png)
        .as_slice()
}

/// Returns the deterministic multi-entry ZIP brand kit fixture bytes (`4` regular UTF-8 files).
#[must_use]
pub fn zip_archive_fixture_bytes() -> &'static [u8] {
    ZIP_ARCHIVE_BYTES
        .get_or_init(build_brand_kit_zip)
        .as_slice()
}

fn fill_rect(img: &mut RgbaImage, x0: u32, y0: u32, w: u32, h: u32, rgba: [u8; 4]) {
    let x_end = x0.saturating_add(w).min(img.width());
    let y_end = y0.saturating_add(h).min(img.height());
    for y in y0..y_end {
        for x in x0..x_end {
            img.put_pixel(x, y, image::Rgba(rgba));
        }
    }
}

fn stroke_rect(img: &mut RgbaImage, x0: u32, y0: u32, w: u32, h: u32, thickness: u32, rgba: [u8; 4]) {
    if w == 0 || h == 0 || thickness == 0 {
        return;
    }
    fill_rect(img, x0, y0, w, thickness, rgba);
    fill_rect(img, x0, y0.saturating_add(h).saturating_sub(thickness), w, thickness, rgba);
    fill_rect(img, x0, y0, thickness, h, rgba);
    fill_rect(img, x0.saturating_add(w).saturating_sub(thickness), y0, thickness, h, rgba);
}

fn build_hd_studio_png() -> Vec<u8> {
    let mut img = RgbaImage::from_pixel(HD_WIDTH, HD_HEIGHT, image::Rgba([20, 20, 21, 255]));

    // Subtle Studio Graphite surface band and 48px architectural hairline grid
    fill_rect(&mut img, 120, 96, 1_680, 888, [25, 25, 27, 255]);
    for gx in (120..=1_800).step_by(96) {
        fill_rect(&mut img, gx as u32, 96, 1, 888, [41, 41, 44, 255]);
    }
    for gy in (96..=984).step_by(96) {
        fill_rect(&mut img, 120, gy as u32, 1_680, 1, [41, 41, 44, 255]);
    }

    // Outer machined frame and raised center vault plate
    stroke_rect(&mut img, 120, 96, 1_680, 888, 2, [101, 101, 105, 255]);
    fill_rect(&mut img, 560, 260, 800, 560, [35, 35, 37, 255]);
    stroke_rect(&mut img, 560, 260, 800, 560, 2, [226, 168, 59, 255]);

    // Kagi Brass keyway & precision calibration bars
    stroke_rect(&mut img, 840, 360, 240, 180, 8, [226, 168, 59, 255]);
    fill_rect(&mut img, 800, 500, 320, 220, [226, 168, 59, 255]);
    fill_rect(&mut img, 944, 566, 32, 88, [20, 20, 21, 255]);
    fill_rect(&mut img, 640, 760, 640, 8, [237, 237, 237, 255]);

    let mut out = Vec::with_capacity(64 * 1024);
    PngEncoder::new_with_quality(&mut out, CompressionType::Fast, FilterType::Sub)
        .write_image(&img, HD_WIDTH, HD_HEIGHT, ExtendedColorType::Rgba8)
        .expect("encode bundled HD PNG fixture");
    out
}

fn build_brand_kit_zip() -> Vec<u8> {
    let mut cursor = Cursor::new(Vec::with_capacity(8 * 1024));
    {
        let mut writer = zip::ZipWriter::new(&mut cursor);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

        let files: [(&str, &str); 4] = [
            (
                "assets/README.md",
                "# Bali Brand Kit v3\n\nDeliverable package prepared for atomic delivery via KagiDrop over Nervos Fiber Network.\nContains vector key mark, Studio Graphite palette tokens, and release verification notes.\n",
            ),
            (
                "assets/palette.json",
                "{\n  \"theme\": \"Studio Graphite + Kagi Brass\",\n  \"bgDeep\": \"#0F0F10\",\n  \"bgCanvas\": \"#141415\",\n  \"bgSurface\": \"#19191B\",\n  \"bgRaised\": \"#232325\",\n  \"accentBrass\": \"#E2A83B\",\n  \"statusPositive\": \"#4CC38A\"\n}\n",
            ),
            (
                "assets/kagidrop-mark.svg",
                "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 64 64\" width=\"64\" height=\"64\"><rect width=\"64\" height=\"64\" rx=\"12\" fill=\"#141415\" stroke=\"#29292C\" stroke-width=\"2\"/><rect x=\"18\" y=\"28\" width=\"28\" height=\"20\" rx=\"4\" fill=\"#E2A83B\"/><path d=\"M24 28v-6a8 8 0 0 1 16 0v6\" fill=\"none\" stroke=\"#E2A83B\" stroke-width=\"3\"/></svg>\n",
            ),
            (
                "assets/manifest-notes.txt",
                "KagiDrop Demo Package Verification\nSlot: ZipArchive (bali-brand-kit-v3.zip)\nEncryption: HKDF-SHA256 + AES-256-GCM\nVerify plaintext SHA-256 against the signed RFC 8785 JCS Attestation Manifest after payment.\n",
            ),
        ];

        for (path, body) in files {
            writer
                .start_file(path, opts)
                .expect("start bundled ZIP fixture entry");
            writer
                .write_all(body.as_bytes())
                .expect("write bundled ZIP fixture entry");
        }
        writer.finish().expect("finalize bundled ZIP fixture");
    }
    cursor.into_inner()
}
