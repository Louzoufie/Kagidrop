/**
 * Strict client-only `#s` URL fragment salt parser (`FR-8`, `AD-11`).
 * Never uses `URLSearchParams` (which converts `+` into spaces and hides malformed inputs).
 */

export const SALT_B64URL_RE = /^[A-Za-z0-9_-]{21}[AQgw]$/;
export const SALT_BYTE_LENGTH = 16;

export type SaltParseResult =
  | {
      ok: true;
      saltB64url: string;
      bytes: Uint8Array;
    }
  | {
      ok: false;
      reason: "missing" | "invalid";
      message: string;
    };

function decodeBase64UrlTo16Bytes(raw: string): Uint8Array | null {
  if (!SALT_B64URL_RE.test(raw)) {
    return null;
  }

  const standardBase64 = `${raw.replace(/-/g, "+").replace(/_/g, "/")}==`;
  try {
    const binary = atob(standardBase64);
    if (binary.length !== SALT_BYTE_LENGTH) {
      return null;
    }
    const bytes = new Uint8Array(SALT_BYTE_LENGTH);
    for (let i = 0; i < SALT_BYTE_LENGTH; i += 1) {
      bytes[i] = binary.charCodeAt(i);
    }
    return bytes;
  } catch {
    return null;
  }
}

/**
 * Validates and decodes a strict 22-character unpadded base64url salt (`16` bytes).
 */
export function parseSaltBase64Url(raw: string): SaltParseResult {
  if (raw.length === 0) {
    return {
      ok: false,
      reason: "missing",
      message: "Missing decryption salt (#s) in the URL fragment.",
    };
  }

  const bytes = decodeBase64UrlTo16Bytes(raw);
  if (!bytes) {
    return {
      ok: false,
      reason: "invalid",
      message:
        "Decryption salt (#s) must be exactly 22 canonical unpadded base64url characters (16 bytes).",
    };
  }

  return {
    ok: true,
    saltB64url: raw,
    bytes,
  };
}

/**
 * Extracts and validates `#s=...` strictly from `window.location.hash`.
 */
export function extractSaltFromHash(hash: string): SaltParseResult {
  const fragment = hash.startsWith("#") ? hash.slice(1) : hash;
  if (fragment.length === 0) {
    return {
      ok: false,
      reason: "missing",
      message: "Missing decryption salt (#s) in the URL fragment.",
    };
  }

  const segments = fragment.split("&");
  const saltValues: string[] = [];

  for (const segment of segments) {
    if (segment === "s") {
      saltValues.push("");
    } else if (segment.startsWith("s=")) {
      saltValues.push(segment.slice(2));
    }
  }

  if (saltValues.length === 0) {
    return {
      ok: false,
      reason: "missing",
      message: "Missing decryption salt (#s) in the URL fragment.",
    };
  }

  if (saltValues.length > 1) {
    return {
      ok: false,
      reason: "invalid",
      message:
        "Duplicate #s parameters found in the URL fragment. Paste a single 22-character salt.",
    };
  }

  return parseSaltBase64Url(saltValues[0]);
}

/**
 * Extracts and validates `#s` from manual buyer input accepting a bare 22-char base64url salt,
 * a `#s=...` / `s=...` fragment, or a full pasted `/d/[id]#s=...` URL.
 */
export function extractSaltFromManualInput(raw: string): SaltParseResult {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return parseSaltBase64Url("");
  }

  const hashIdx = trimmed.indexOf("#");
  if (hashIdx >= 0) {
    return extractSaltFromHash(trimmed.slice(hashIdx));
  }

  if (trimmed === "s" || trimmed.startsWith("s=")) {
    return extractSaltFromHash(`#${trimmed}`);
  }

  return parseSaltBase64Url(trimmed);
}

/**
 * Builds a plain-language request message for the Buyer to ask the Seller for the full link.
 */
export function buildAskSellerMessage({
  dropId,
  filename,
}: {
  dropId: string;
  filename?: string;
}): string {
  const descriptor = filename ? `${filename} (${dropId})` : dropId;
  return `Hi, my chat client stripped the #s decryption fragment from the KagiDrop link for ${descriptor}. Could you resend the full /d/${dropId}#s=... link so I can verify and unlock the file.`;
}
