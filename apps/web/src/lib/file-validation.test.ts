import test from "node:test";
import assert from "node:assert/strict";
import {
  DEFAULT_MAX_UPLOAD_BYTES,
  formatByteLimit,
  formatFileSize,
  sniffMagicFileType,
  validateBrowserFile,
  validateFilename,
  validateSelectedFileMetadata,
} from "./file-validation.ts";

test("sniffMagicFileType detects PNG, JPEG, WebP, and ZIP and rejects unknown bytes", () => {
  assert.equal(
    sniffMagicFileType(new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00])),
    "png"
  );
  assert.equal(sniffMagicFileType(new Uint8Array([0xff, 0xd8, 0xff, 0xe0])), "jpeg");
  assert.equal(
    sniffMagicFileType(
      new Uint8Array([
        0x52, 0x49, 0x46, 0x46, 0x24, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50,
      ])
    ),
    "webp"
  );
  assert.equal(sniffMagicFileType(new Uint8Array([0x50, 0x4b, 0x03, 0x04])), "zip");
  assert.equal(sniffMagicFileType(new Uint8Array([0x50, 0x4b, 0x05, 0x06])), "zip");
  assert.equal(sniffMagicFileType(new Uint8Array([0x25, 0x50, 0x44, 0x46])), null);
  assert.equal(sniffMagicFileType(new Uint8Array([0x89, 0x50])), null);
});

test("validateFilename enforces 255-byte limit and rejects traversal, control, and bidi characters", () => {
  assert.equal(validateFilename("bali-kit.zip"), "bali-kit.zip");
  assert.equal(validateFilename(".."), null);
  assert.equal(validateFilename(".png"), null);
  assert.equal(validateFilename(".env"), null);
  assert.equal(validateFilename("file.png."), null);
  assert.equal(validateFilename("dir/file.png"), null);
  assert.equal(validateFilename("dir\\file.png"), null);
  assert.equal(validateFilename("bad\u0000name.png"), null);
  assert.equal(validateFilename("spoof\u202Egnp.zip"), null);
  assert.equal(validateFilename(`${"a".repeat(252)}.zip`), null); // 256 bytes
  assert.equal(validateFilename(`a${"é".repeat(125)}.zip`), `a${"é".repeat(125)}.zip`); // 1 + 250 + 4 = 255 UTF-8 bytes
  assert.equal(validateFilename(`${"é".repeat(126)}.zip`), null); // 252 + 4 = 256 UTF-8 bytes
});

test("validateSelectedFileMetadata enforces magic bytes, extension parity, filename safety, and fail-closed cap", () => {
  const pngHeader = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
  const zipHeader = new Uint8Array([0x50, 0x4b, 0x03, 0x04, 0x14, 0x00]);
  const pdfHeader = new Uint8Array([0x25, 0x50, 0x44, 0x46, 0x2d, 0x31, 0x2e, 0x37]);

  const valid = validateSelectedFileMetadata({
    name: "render-final.png",
    size: 1024 * 1024,
    header: pngHeader,
    maxUploadBytes: DEFAULT_MAX_UPLOAD_BYTES,
  });
  assert.deepEqual(valid, {
    ok: true,
    fileType: "png",
    cleanName: "render-final.png",
    sizeBytes: 1024 * 1024,
  });

  const overCut3 = validateSelectedFileMetadata({
    name: "archive.zip",
    size: 52_428_801,
    header: zipHeader,
    maxUploadBytes: 52_428_800,
  });
  assert.equal(overCut3.ok, false);
  if (!overCut3.ok) {
    assert.match(overCut3.message, /50 MB/);
    assert.match(overCut3.message, /PNG, JPEG, WebP, ZIP/);
  }

  // Invalid / NaN maxUploadBytes fails closed
  const nanCap = validateSelectedFileMetadata({
    name: "render-final.png",
    size: 1024,
    header: pngHeader,
    maxUploadBytes: Number.NaN,
  });
  assert.equal(nanCap.ok, false);

  const badName = validateSelectedFileMetadata({
    name: "../secret.zip",
    size: 1024,
    header: zipHeader,
    maxUploadBytes: DEFAULT_MAX_UPLOAD_BYTES,
  });
  assert.equal(badName.ok, false);
  if (!badName.ok) {
    assert.equal(badName.reason, "invalid-filename");
  }

  const spoofed = validateSelectedFileMetadata({
    name: "contract.png",
    size: 4096,
    header: pdfHeader,
    maxUploadBytes: DEFAULT_MAX_UPLOAD_BYTES,
  });
  assert.equal(spoofed.ok, false);
  if (!spoofed.ok) {
    assert.match(spoofed.message, /PNG, JPEG, WebP, ZIP/);
  }

  const mismatchedExt = validateSelectedFileMetadata({
    name: "payload.jpg",
    size: 4096,
    header: zipHeader,
    maxUploadBytes: DEFAULT_MAX_UPLOAD_BYTES,
  });
  assert.equal(mismatchedExt.ok, false);
});

test("validateBrowserFile validates real File instances including 12-byte WebP, boundaries, and unreadable reads", async () => {
  const webpBytes = new Uint8Array([
    0x52, 0x49, 0x46, 0x46, 0x24, 0x00, 0x00, 0x00, 0x57, 0x45, 0x42, 0x50,
    0x56, 0x50, 0x38, 0x20,
  ]);
  const webpFile = new File([webpBytes], "capsule.webp", { type: "image/webp" });
  const webpRes = await validateBrowserFile(webpFile, webpBytes.length);
  assert.deepEqual(webpRes, {
    ok: true,
    fileType: "webp",
    cleanName: "capsule.webp",
    sizeBytes: webpBytes.length,
  });

  const oversizedRes = await validateBrowserFile(webpFile, webpBytes.length - 1);
  assert.equal(oversizedRes.ok, false);
  if (!oversizedRes.ok) {
    assert.equal(oversizedRes.reason, "too-large");
  }

  const emptyFile = new File([], "empty.zip");
  const emptyRes = await validateBrowserFile(emptyFile, DEFAULT_MAX_UPLOAD_BYTES);
  assert.equal(emptyRes.ok, false);
  if (!emptyRes.ok) {
    assert.equal(emptyRes.reason, "empty");
  }

  const unreadableFileLike = {
    name: "dropped-folder",
    size: 4096,
    slice() {
      return {
        arrayBuffer() {
          return Promise.reject(new Error("NotReadableError"));
        },
      };
    },
  } as unknown as File;
  const unreadableRes = await validateBrowserFile(
    unreadableFileLike,
    DEFAULT_MAX_UPLOAD_BYTES
  );
  assert.equal(unreadableRes.ok, false);
  if (!unreadableRes.ok) {
    assert.equal(unreadableRes.reason, "unreadable");
  }
});

test("formatByteLimit and formatFileSize format B, KB, and MB cleanly without 1024.0 KB artifacts", () => {
  assert.equal(formatByteLimit(262_144_000), "250 MB");
  assert.equal(formatByteLimit(52_428_800), "50 MB");
  assert.equal(formatByteLimit(1024), "1 KB");
  assert.equal(formatByteLimit(512), "512 B");
  assert.equal(formatFileSize(512), "512 B");
  assert.equal(formatFileSize(14_336), "14.0 KB");
  assert.equal(formatFileSize(1_048_560), "1.0 MB");
  assert.equal(formatFileSize(189_163_110), "180.4 MB");
});
