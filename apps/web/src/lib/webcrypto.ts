/**
 * Client-side WebCrypto decryption & SHA-256 integrity gate (`FR-11`, `AD-10`, `AD-11`, `NFR-8`).
 * Matches `apps/api/src/domain/crypto.rs` (`HKDF-SHA256`, `AES-256-GCM` `nonce[12] || ct || tag[16]`, empty AAD).
 */

import { isSafeDropResourceUrl, type FetchLike } from "./api-client.ts";
import type { AcceptedFileType } from "./file-validation.ts";
import { parseSaltBase64Url } from "./salt.ts";

export const HKDF_INFO_AES_256_GCM_V1 = "kagidrop-aes-256-gcm-v1";
export const AES_GCM_NONCE_BYTES = 12;
export const AES_GCM_TAG_BYTES = 16;
export const AES_GCM_MIN_CIPHERTEXT_BYTES =
  AES_GCM_NONCE_BYTES + AES_GCM_TAG_BYTES;
export const DOWNLOAD_REVOKE_DELAY_MS = 10_000;

const HEX_64_RE = /^[0-9a-fA-F]{64}$/;
const LOWERCASE_HEX_64_RE = /^[0-9a-f]{64}$/;
const HKDF_INFO_BYTES = new TextEncoder().encode(HKDF_INFO_AES_256_GCM_V1);

const CANONICAL_MIME_BY_TYPE: Record<AcceptedFileType, string> = {
  png: "image/png",
  jpeg: "image/jpeg",
  webp: "image/webp",
  zip: "application/zip",
};

export type WebCryptoErrorCode =
  | "invalid-preimage"
  | "invalid-salt"
  | "fetch-failed"
  | "ciphertext-corrupt"
  | "decrypt-auth-failed"
  | "hash-mismatch";

export class WebCryptoError extends Error {
  readonly code: WebCryptoErrorCode;

  constructor(code: WebCryptoErrorCode, message: string) {
    super(message);
    this.name = "WebCryptoError";
    this.code = code;
  }
}

/**
 * Copies bytes into a fresh `Uint8Array<ArrayBuffer>` for strict TS `7.0.2` `BufferSource` compatibility.
 */
export function toArrayBufferBytes(src: Uint8Array): Uint8Array<ArrayBuffer> {
  const copy = new Uint8Array(new ArrayBuffer(src.byteLength));
  copy.set(src);
  return copy;
}

/**
 * Returns a `Uint8Array<ArrayBuffer>` view without cloning large payloads when already backed by an `ArrayBuffer`.
 */
function asBufferSourceBytes(src: Uint8Array): Uint8Array<ArrayBuffer> {
  if (src.buffer instanceof ArrayBuffer) {
    return new Uint8Array(src.buffer, src.byteOffset, src.byteLength);
  }
  return toArrayBufferBytes(src);
}

function bytesToLowerHex(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 1) {
    out += bytes[i].toString(16).padStart(2, "0");
  }
  return out;
}

function getSubtleCrypto(): SubtleCrypto {
  const subtle = globalThis?.crypto?.subtle;
  if (!subtle) {
    throw new WebCryptoError(
      "decrypt-auth-failed",
      "Browser WebCrypto (SubtleCrypto) is unavailable in this context. Open KagiDrop over HTTPS or localhost."
    );
  }
  return subtle;
}

/**
 * Trims whitespace and optional `0x` / `0X` prefix, enforcing exact 32-byte (`64` hex chars) Preimage `K`.
 */
export function normalizePreimageHex(raw: string): Uint8Array<ArrayBuffer> {
  const trimmed = raw.trim();
  const withoutPrefix =
    trimmed.startsWith("0x") || trimmed.startsWith("0X")
      ? trimmed.slice(2)
      : trimmed;
  const compact = withoutPrefix.replace(/\s+/g, "");

  if (!HEX_64_RE.test(compact)) {
    throw new WebCryptoError(
      "invalid-preimage",
      "Preimage (K) must be exactly 64 hexadecimal characters (32 bytes), with an optional 0x prefix."
    );
  }

  const out = new Uint8Array(new ArrayBuffer(32));
  for (let i = 0; i < 32; i += 1) {
    out[i] = Number.parseInt(compact.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

/**
 * Formats a normalized 32-byte preimage into canonical 64-character lowercase hex.
 */
export function normalizePreimageToLowerHex(raw: string): string {
  return bytesToLowerHex(normalizePreimageHex(raw));
}

/**
 * Fetches encrypted ciphertext bytes via a zero-custom-header `GET` (`AD-10` R2 CORS zero-preflight guarantee),
 * enforcing optional signed-manifest exact byte bounds before buffering full payloads into RAM.
 */
export async function fetchCiphertextBytes({
  ciphertextUrl,
  signal,
  expectedByteLength,
  fetchImpl = fetch,
}: {
  ciphertextUrl: string;
  signal?: AbortSignal;
  expectedByteLength?: number;
  fetchImpl?: FetchLike;
}): Promise<Uint8Array<ArrayBuffer>> {
  if (!isSafeDropResourceUrl(ciphertextUrl)) {
    throw new WebCryptoError(
      "fetch-failed",
      "Ciphertext URL failed origin and scheme safety validation."
    );
  }

  let res: Response;
  try {
    res = await fetchImpl(
      ciphertextUrl,
      signal ? { method: "GET", signal } : { method: "GET" }
    );
  } catch (err) {
    if (err instanceof DOMException && err.name === "AbortError") {
      throw err;
    }
    throw new WebCryptoError(
      "fetch-failed",
      "Unable to download encrypted payload from storage. Check your connection and retry."
    );
  }

  if (!res.ok) {
    throw new WebCryptoError(
      "fetch-failed",
      `Encrypted payload download failed with HTTP ${res.status}.`
    );
  }

  const enforceExactLength =
    expectedByteLength !== undefined &&
    Number.isSafeInteger(expectedByteLength) &&
    expectedByteLength >= 0;

  if (enforceExactLength) {
    const contentLengthHeader = res.headers?.get("content-length");
    if (contentLengthHeader !== null && contentLengthHeader !== undefined) {
      const trimmedLen = contentLengthHeader.trim();
      if (/^\d+$/.test(trimmedLen)) {
        const declaredLen = Number(trimmedLen);
        if (
          !Number.isSafeInteger(declaredLen) ||
          declaredLen !== expectedByteLength
        ) {
          void res.body?.cancel().catch(() => {});
          throw new WebCryptoError(
            "ciphertext-corrupt",
            `Encrypted payload size (${trimmedLen} bytes) does not match signed manifest (${expectedByteLength} bytes).`
          );
        }
      }
    }
  }

  try {
    if (
      enforceExactLength &&
      res.body &&
      typeof res.body.getReader === "function"
    ) {
      const reader = res.body.getReader();
      const out = new Uint8Array(new ArrayBuffer(expectedByteLength));
      let offset = 0;

      while (true) {
        const { done, value } = await reader.read();
        if (done) {
          break;
        }
        if (!value || value.byteLength === 0) {
          continue;
        }
        if (offset + value.byteLength > expectedByteLength) {
          void reader.cancel().catch(() => {});
          throw new WebCryptoError(
            "ciphertext-corrupt",
            `Encrypted payload exceeds signed manifest length (${expectedByteLength} bytes).`
          );
        }
        out.set(value, offset);
        offset += value.byteLength;
      }

      if (offset !== expectedByteLength) {
        throw new WebCryptoError(
          "ciphertext-corrupt",
          `Encrypted payload is truncated (expected ${expectedByteLength} bytes, received ${offset}).`
        );
      }
      return out;
    }

    const buffer = await res.arrayBuffer();
    const bytes = new Uint8Array(buffer);
    if (enforceExactLength && bytes.byteLength !== expectedByteLength) {
      throw new WebCryptoError(
        "ciphertext-corrupt",
        `Encrypted payload length (${bytes.byteLength} bytes) does not match signed manifest (${expectedByteLength} bytes).`
      );
    }
    return bytes;
  } catch (err) {
    if (err instanceof WebCryptoError) {
      throw err;
    }
    if (err instanceof DOMException && err.name === "AbortError") {
      throw err;
    }
    throw new WebCryptoError(
      "fetch-failed",
      "Encrypted payload download was interrupted mid-transfer. Check your connection and retry."
    );
  }
}

export interface DecryptAndVerifyParams {
  ciphertextBytes: Uint8Array;
  preimageHex: string;
  saltB64url: string;
  expectedPlaintextSha256: string;
  expectedPlaintextSizeBytes: number;
  expectedCiphertextSha256?: string;
}

export interface DecryptAndVerifyResult {
  plaintextBytes: Uint8Array<ArrayBuffer>;
  plaintextSha256: string;
}

/**
 * Derives the `AES-256-GCM` key via `HKDF-SHA256(ikm = K, salt = s, info = "kagidrop-aes-256-gcm-v1")`,
 * decrypts `(nonce[0..12] || ct_and_tag[12..])` with empty AAD, and verifies `SHA-256` & byte size parity.
 */
export async function decryptAndVerifyCiphertext({
  ciphertextBytes,
  preimageHex,
  saltB64url,
  expectedPlaintextSha256,
  expectedPlaintextSizeBytes,
  expectedCiphertextSha256,
}: DecryptAndVerifyParams): Promise<DecryptAndVerifyResult> {
  const kBytes = normalizePreimageHex(preimageHex);
  const saltParsed = parseSaltBase64Url(saltB64url.trim());
  if (!saltParsed.ok) {
    throw new WebCryptoError("invalid-salt", saltParsed.message);
  }
  const sBytes = toArrayBufferBytes(saltParsed.bytes);

  if (ciphertextBytes.byteLength < AES_GCM_MIN_CIPHERTEXT_BYTES) {
    throw new WebCryptoError(
      "ciphertext-corrupt",
      `Encrypted payload is corrupt or truncated (expected at least ${AES_GCM_MIN_CIPHERTEXT_BYTES} bytes, received ${ciphertextBytes.byteLength}).`
    );
  }

  const subtle = getSubtleCrypto();

  if (expectedCiphertextSha256 !== undefined) {
    const normalizedExpectedCt = expectedCiphertextSha256.trim().toLowerCase();
    if (!LOWERCASE_HEX_64_RE.test(normalizedExpectedCt)) {
      throw new WebCryptoError(
        "ciphertext-corrupt",
        "Expected ciphertext SHA-256 digest in manifest is malformed."
      );
    }
    const ctDigestBuffer = await subtle.digest(
      "SHA-256",
      asBufferSourceBytes(ciphertextBytes)
    );
    const actualCtSha = bytesToLowerHex(new Uint8Array(ctDigestBuffer));
    if (actualCtSha !== normalizedExpectedCt) {
      throw new WebCryptoError(
        "ciphertext-corrupt",
        "Encrypted payload SHA-256 does not match the signed Attestation Manifest."
      );
    }
  }

  const hkdfKey = await subtle.importKey("raw", kBytes, "HKDF", false, [
    "deriveKey",
  ]);
  const aesKey = await subtle.deriveKey(
    {
      name: "HKDF",
      hash: "SHA-256",
      salt: sBytes,
      info: toArrayBufferBytes(HKDF_INFO_BYTES),
    },
    hkdfKey,
    { name: "AES-GCM", length: 256 },
    false,
    ["decrypt"]
  );

  const iv = asBufferSourceBytes(
    ciphertextBytes.subarray(0, AES_GCM_NONCE_BYTES)
  );
  const ctAndTag = asBufferSourceBytes(
    ciphertextBytes.subarray(AES_GCM_NONCE_BYTES)
  );

  let plaintextBuffer: ArrayBuffer;
  try {
    plaintextBuffer = await subtle.decrypt(
      {
        name: "AES-GCM",
        iv,
        tagLength: 128,
      },
      aesKey,
      ctAndTag
    );
  } catch {
    throw new WebCryptoError(
      "decrypt-auth-failed",
      "AES-256-GCM authentication failed. Confirm that Preimage (K) and the #s salt match this drop."
    );
  }

  const plaintextBytes = new Uint8Array(plaintextBuffer);
  const digestBuffer = await subtle.digest("SHA-256", plaintextBytes);
  const actualSha256 = bytesToLowerHex(new Uint8Array(digestBuffer));
  const normalizedExpectedSha = expectedPlaintextSha256.trim().toLowerCase();

  if (
    !LOWERCASE_HEX_64_RE.test(normalizedExpectedSha) ||
    actualSha256 !== normalizedExpectedSha ||
    plaintextBytes.byteLength !== expectedPlaintextSizeBytes
  ) {
    throw new WebCryptoError(
      "hash-mismatch",
      "Plaintext SHA-256 or byte size mismatch against the signed manifest. Download aborted."
    );
  }

  return {
    plaintextBytes,
    plaintextSha256: actualSha256,
  };
}

export interface VerifiedDownloadResult {
  blob: Blob;
  objectUrl: string;
  cancelRevoke: () => void;
}

export interface DownloadUrlApi {
  createObjectURL: (blob: Blob) => string;
  revokeObjectURL: (url: string) => void;
}

export interface DownloadDocumentLike {
  createElement: (tagName: "a") => {
    href: string;
    download: string;
    style: { display: string };
    click: () => void;
    remove: () => void;
  };
  body: {
    appendChild: (node: unknown) => void;
  };
}

/**
 * Triggers a local file download from verified plaintext bytes with `10_000 ms` deferred `URL.revokeObjectURL`.
 */
export function triggerVerifiedDownload({
  plaintextBytes,
  filename,
  fileType,
  setTimeoutFn = (cb, ms) => setTimeout(cb, ms),
  clearTimeoutFn = (id) => clearTimeout(id),
  urlApi = globalThis.URL,
  documentObj = typeof document !== "undefined"
    ? (document as unknown as DownloadDocumentLike)
    : undefined,
}: {
  plaintextBytes: Uint8Array<ArrayBuffer>;
  filename: string;
  fileType: AcceptedFileType;
  setTimeoutFn?: (
    callback: () => void,
    ms: number
  ) => ReturnType<typeof setTimeout>;
  clearTimeoutFn?: (id: ReturnType<typeof setTimeout>) => void;
  urlApi?: DownloadUrlApi;
  documentObj?: DownloadDocumentLike;
}): VerifiedDownloadResult {
  const mimeType = CANONICAL_MIME_BY_TYPE[fileType] ?? "application/octet-stream";
  const blob = new Blob([plaintextBytes], { type: mimeType });
  const objectUrl = urlApi.createObjectURL(blob);

  if (documentObj) {
    const anchor = documentObj.createElement("a");
    anchor.href = objectUrl;
    anchor.download = filename;
    anchor.style.display = "none";
    documentObj.body.appendChild(anchor);
    anchor.click();
    anchor.remove();
  }

  const timerId = setTimeoutFn(() => {
    urlApi.revokeObjectURL(objectUrl);
  }, DOWNLOAD_REVOKE_DELAY_MS);

  return {
    blob,
    objectUrl,
    cancelRevoke: () => clearTimeoutFn(timerId),
  };
}
