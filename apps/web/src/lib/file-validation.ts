/**
 * Client-side magic-byte sniffing, filename sanitization, extension parity, and adaptive byte-cap checks
 * (`FR-1`, `AD-4`). Mirrors `apps/api/src/domain/anti_bomb.rs` & `apps/api/src/domain/attest.rs`.
 */

export type AcceptedFileType = "png" | "jpeg" | "webp" | "zip";

export const DEFAULT_MAX_UPLOAD_BYTES = 262_144_000;
export const MAX_FILENAME_BYTES = 255;
export const ACCEPTED_TYPES_LABEL = "PNG, JPEG, WebP, ZIP";

const PNG_MAGIC = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] as const;
const JPEG_MAGIC = [0xff, 0xd8, 0xff] as const;
const ZIP_LOCAL_HEADER_MAGIC = [0x50, 0x4b, 0x03, 0x04] as const;
const ZIP_EMPTY_ARCHIVE_MAGIC = [0x50, 0x4b, 0x05, 0x06] as const;
const UTF8_ENCODER = new TextEncoder();

export interface FileMetadataInput {
  name: string;
  size: number;
  header: Uint8Array;
  maxUploadBytes: number;
}

export type FileValidationResult =
  | {
      ok: true;
      fileType: AcceptedFileType;
      cleanName: string;
      sizeBytes: number;
    }
  | {
      ok: false;
      reason:
        | "empty"
        | "too-large"
        | "unsupported-type"
        | "extension-mismatch"
        | "invalid-filename"
        | "unreadable";
      message: string;
    };

function startsWithBytes(
  bytes: Uint8Array,
  expected: readonly number[]
): boolean {
  if (bytes.length < expected.length) {
    return false;
  }
  for (let i = 0; i < expected.length; i += 1) {
    if (bytes[i] !== expected[i]) {
      return false;
    }
  }
  return true;
}

function isDisallowedFilenameChar(ch: string): boolean {
  const code = ch.codePointAt(0);
  if (code === undefined) return true;
  // Control characters (C0/DEL/C1) and Unicode bidirectional override markers
  if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
    return true;
  }
  return (
    code === 0x200e ||
    code === 0x200f ||
    (code >= 0x202a && code <= 0x202e) ||
    (code >= 0x2066 && code <= 0x2069)
  );
}

/**
 * Returns `true` when `text` contains C0/DEL/C1 control characters or Unicode bidi overrides.
 */
export function hasDisallowedControlOrBidiChars(text: string): boolean {
  for (const ch of text) {
    if (isDisallowedFilenameChar(ch)) {
      return true;
    }
  }
  return false;
}

/**
 * Validates filename constraints matching `apps/api/src/domain/attest.rs` `validate_and_clean_filename`.
 */
export function validateFilename(rawName: string): string | null {
  const trimmed = rawName.trim();
  if (trimmed.length === 0) {
    return null;
  }
  if (UTF8_ENCODER.encode(trimmed).length > MAX_FILENAME_BYTES) {
    return null;
  }
  if (
    trimmed === "." ||
    trimmed.startsWith(".") ||
    trimmed.endsWith(".") ||
    trimmed.includes("..") ||
    trimmed.includes("/") ||
    trimmed.includes("\\")
  ) {
    return null;
  }
  if (hasDisallowedControlOrBidiChars(trimmed)) {
    return null;
  }
  return trimmed;
}

/**
 * Sniffs the first 12 bytes strictly for `PNG`, `JPEG`, `WebP`, or `ZIP`.
 */
export function sniffMagicFileType(bytes: Uint8Array): AcceptedFileType | null {
  if (startsWithBytes(bytes, PNG_MAGIC)) {
    return "png";
  }
  if (startsWithBytes(bytes, JPEG_MAGIC)) {
    return "jpeg";
  }
  if (
    bytes.length >= 12 &&
    bytes[0] === 0x52 &&
    bytes[1] === 0x49 &&
    bytes[2] === 0x46 &&
    bytes[3] === 0x46 &&
    bytes[8] === 0x57 &&
    bytes[9] === 0x45 &&
    bytes[10] === 0x42 &&
    bytes[11] === 0x50
  ) {
    return "webp";
  }
  if (
    startsWithBytes(bytes, ZIP_LOCAL_HEADER_MAGIC) ||
    startsWithBytes(bytes, ZIP_EMPTY_ARCHIVE_MAGIC)
  ) {
    return "zip";
  }
  return null;
}

/**
 * Extracts normalized file extension type hint when present.
 */
export function validateFileExtensionHint(
  filename: string
): AcceptedFileType | null {
  const dotIdx = filename.lastIndexOf(".");
  if (dotIdx <= 0 || dotIdx === filename.length - 1) {
    return null;
  }
  const ext = filename.slice(dotIdx + 1).toLowerCase();
  if (ext === "png") return "png";
  if (ext === "jpg" || ext === "jpeg") return "jpeg";
  if (ext === "webp") return "webp";
  if (ext === "zip") return "zip";
  return null;
}

/**
 * Formats active byte limit cleanly (`250 MB` nominal, `50 MB` Cut #3, `KB`/`B` below 1 MB).
 */
export function formatByteLimit(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  if (bytes < 1024) {
    return `${Math.round(bytes)} B`;
  }
  if (bytes < 1024 * 1024) {
    const kb = bytes / 1024;
    if (kb >= 1023.95) {
      return "1 MB";
    }
    return `${Math.round(kb)} KB`;
  }
  const mb = bytes / (1024 * 1024);
  return Number.isInteger(mb) ? `${mb} MB` : `${mb.toFixed(1)} MB`;
}

/**
 * Formats file size in human-readable tabular units (`B`, `KB`, `MB`).
 */
export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) {
    return "0 B";
  }
  if (bytes < 1024) {
    return `${Math.round(bytes)} B`;
  }
  const kb = bytes / 1024;
  if (kb < 1023.95) {
    return `${kb.toFixed(1)} KB`;
  }
  const mb = bytes / (1024 * 1024);
  return `${mb.toFixed(1)} MB`;
}

/**
 * Validates filename, size cap, magic bytes, and extension parity prior to upload.
 */
export function validateSelectedFileMetadata(
  input: FileMetadataInput
): FileValidationResult {
  const effectiveMaxBytes =
    Number.isFinite(input.maxUploadBytes) && input.maxUploadBytes > 0
      ? input.maxUploadBytes
      : 0;
  const maxLabel = formatByteLimit(effectiveMaxBytes);

  const rawTrimmed = input.name.trim();
  const cleanName =
    rawTrimmed.length === 0 ? "deliverable" : validateFilename(rawTrimmed);
  if (!cleanName) {
    return {
      ok: false,
      reason: "invalid-filename",
      message: `Filename must be 1–${MAX_FILENAME_BYTES} bytes without path separators, control chars, or bidi markers. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${maxLabel}.`,
    };
  }

  if (effectiveMaxBytes === 0) {
    return {
      ok: false,
      reason: "too-large",
      message: `Upload size limit is unavailable. Accepted types: ${ACCEPTED_TYPES_LABEL}.`,
    };
  }

  if (!Number.isFinite(input.size) || input.size <= 0) {
    return {
      ok: false,
      reason: "empty",
      message: `Selected file is empty. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${maxLabel}.`,
    };
  }

  if (input.size > effectiveMaxBytes) {
    return {
      ok: false,
      reason: "too-large",
      message: `File exceeds the active ${maxLabel} upload limit (${formatFileSize(input.size)}). Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${maxLabel}.`,
    };
  }

  const sniffed = sniffMagicFileType(input.header);
  if (!sniffed) {
    return {
      ok: false,
      reason: "unsupported-type",
      message: `Unsupported file signature. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${maxLabel}.`,
    };
  }

  const dotIdx = cleanName.lastIndexOf(".");
  if (dotIdx > 0 && dotIdx < cleanName.length - 1) {
    const extType = validateFileExtensionHint(cleanName);
    if (extType !== sniffed) {
      return {
        ok: false,
        reason: "extension-mismatch",
        message: `File extension does not match its ${sniffed.toUpperCase()} content. Accepted types: ${ACCEPTED_TYPES_LABEL} up to ${maxLabel}.`,
      };
    }
  }

  return {
    ok: true,
    fileType: sniffed,
    cleanName,
    sizeBytes: input.size,
  };
}

/**
 * Reads only the leading 12 header bytes of a browser `File` for zero-RAM magic sniffing.
 */
export async function validateBrowserFile(
  file: File,
  maxUploadBytes: number
): Promise<FileValidationResult> {
  const effectiveMax =
    Number.isFinite(maxUploadBytes) && maxUploadBytes > 0 ? maxUploadBytes : 0;

  if (
    !Number.isFinite(file.size) ||
    file.size <= 0 ||
    effectiveMax === 0 ||
    file.size > effectiveMax
  ) {
    return validateSelectedFileMetadata({
      name: file.name,
      size: file.size,
      header: new Uint8Array(0),
      maxUploadBytes: effectiveMax,
    });
  }

  try {
    const headerSlice = await file.slice(0, 12).arrayBuffer();
    return validateSelectedFileMetadata({
      name: file.name,
      size: file.size,
      header: new Uint8Array(headerSlice),
      maxUploadBytes: effectiveMax,
    });
  } catch {
    return {
      ok: false,
      reason: "unreadable",
      message: `Unable to read the selected item. Select a single file (${ACCEPTED_TYPES_LABEL} up to ${formatByteLimit(effectiveMax)}) rather than a folder.`,
    };
  }
}
