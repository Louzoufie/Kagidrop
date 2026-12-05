const NONCE_BYTE_LENGTH = 16;
const SAFE_NONCE_RE = /^[A-Za-z0-9+/_-]+={0,2}$/;
const DISALLOWED_ORIGIN_CHARS_RE = /[\s;"'\\,]/;

const warnedInvalidOrigins = new Set<string>();

export interface BuildCspOptions {
  nonce: string;
  nodeEnv?: string;
  r2PublicOrigin?: string;
}

export const SECURITY_HEADERS = {
  "X-Frame-Options": "DENY",
  "X-Content-Type-Options": "nosniff",
  "Referrer-Policy": "no-referrer",
  "Permissions-Policy": "camera=(), geolocation=(), microphone=()",
} as const;

/**
 * Generates a fresh 128-bit cryptographic nonce encoded as standard base64.
 */
export function generateCspNonce(): string {
  const bytes = new Uint8Array(NONCE_BYTE_LENGTH);
  crypto.getRandomValues(bytes);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCharCode(byte);
  }
  return btoa(binary);
}

function warnInvalidOriginOnce(rawValue: string, reason: string): void {
  if (warnedInvalidOrigins.has(rawValue)) {
    return;
  }
  warnedInvalidOrigins.add(rawValue);
  console.warn(
    `[csp] Ignoring invalid R2_PUBLIC_ORIGIN (${reason}): ${JSON.stringify(rawValue)}`
  );
}

/**
 * Validates and normalizes `R2_PUBLIC_ORIGIN` to `scheme://host[:port]`.
 * Returns `null` when unset/whitespace or when validation fails.
 */
export function sanitizeR2PublicOrigin(raw?: string): string | null {
  if (raw === undefined) {
    return null;
  }
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return null;
  }

  if (DISALLOWED_ORIGIN_CHARS_RE.test(trimmed)) {
    warnInvalidOriginOnce(trimmed, "contains disallowed whitespace or delimiter");
    return null;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    warnInvalidOriginOnce(trimmed, "unparseable URL");
    return null;
  }

  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    warnInvalidOriginOnce(trimmed, `unsupported protocol ${parsed.protocol}`);
    return null;
  }

  if (parsed.username !== "" || parsed.password !== "") {
    warnInvalidOriginOnce(trimmed, "credentials are not allowed in origin");
    return null;
  }

  if (
    parsed.hostname.length === 0 ||
    parsed.hostname.includes("*") ||
    parsed.origin === "null"
  ) {
    warnInvalidOriginOnce(trimmed, "missing or wildcard host");
    return null;
  }

  return parsed.origin;
}

/**
 * Builds the strict per-request Content-Security-Policy header value.
 */
export function buildContentSecurityPolicy(
  options: BuildCspOptions
): string {
  const { nonce } = options;
  const nodeEnv =
    "nodeEnv" in options ? options.nodeEnv : process.env.NODE_ENV;
  const r2PublicOrigin =
    "r2PublicOrigin" in options
      ? options.r2PublicOrigin
      : process.env.R2_PUBLIC_ORIGIN;

  if (!nonce || !SAFE_NONCE_RE.test(nonce)) {
    throw new Error("CSP nonce must be a non-empty safe token");
  }

  const isDevelopment = nodeEnv === "development";
  const normalizedR2Origin = sanitizeR2PublicOrigin(r2PublicOrigin);

  const scriptSrc = isDevelopment
    ? `'self' 'nonce-${nonce}' 'unsafe-eval'`
    : `'self' 'nonce-${nonce}'`;

  const imgSrc = normalizedR2Origin
    ? `'self' blob: data: ${normalizedR2Origin}`
    : "'self' blob: data:";

  const connectSrc = normalizedR2Origin
    ? `'self' ${normalizedR2Origin}`
    : "'self'";

  return [
    "default-src 'self'",
    `script-src ${scriptSrc}`,
    "style-src 'self' 'unsafe-inline'",
    "font-src 'self'",
    `img-src ${imgSrc}`,
    `connect-src ${connectSrc}`,
    "object-src 'none'",
    "base-uri 'self'",
    "form-action 'self'",
    "frame-ancestors 'none'",
  ].join("; ");
}

/**
 * Resets the deduplicated warning cache. Intended for unit tests only.
 */
export function _resetR2OriginWarningCacheForTest(): void {
  warnedInvalidOrigins.clear();
}
