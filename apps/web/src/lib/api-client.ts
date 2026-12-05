/**
 * Typed HTTP client for KagiDrop Seller Drop Studio (`GET /api/config`, `POST /api/drops`,
 * and lifecycle endpoints `/cancel`, `/reissue`).
 */

import {
  ACCEPTED_TYPES_LABEL,
  formatByteLimit,
  type AcceptedFileType,
} from "./file-validation.ts";

export type DropStatus =
  | "Pending"
  | "Held"
  | "Settled"
  | "Cancelled"
  | "Expired";

export interface PublicConfigDto {
  max_upload_bytes: number;
  rebalancer_mode: "auto" | "manual";
  can_reissue_enabled: boolean;
  network_currency: string;
}

export interface ZipEntryMeta {
  path: string;
  size_bytes: number;
  sha256: string;
}

export interface AttestationManifest {
  version: string;
  drop_id: string;
  file_type: AcceptedFileType;
  filename: string;
  plaintext_size_bytes: number;
  plaintext_sha256: string;
  ciphertext_sha256: string;
  preview_sha256: string;
  payment_hash: string;
  hash_algorithm: string;
  udt_amount: string;
  expiry_unix: number;
  zip_entries_count: number;
  zip_entries: ZipEntryMeta[];
  worker_pubkey_ed25519: string;
  worker_signature: string;
}

export interface CreateDropResponseDto {
  drop_id: string;
  hold_invoice: string;
  seller_token: string;
  salt_b64url: string;
  expires_at: number;
  manifest: AttestationManifest;
}

export interface CancelDropResponseDto {
  status: DropStatus;
}

export interface ReissueDropResponseDto {
  hold_invoice: string;
  expires_at: number;
  manifest: AttestationManifest;
}

export interface ApiErrorEnvelope {
  error?: {
    code?: string;
    message?: string;
    retry_after_secs?: number;
  };
}

export type FetchLike = (
  input: RequestInfo | URL,
  init?: RequestInit
) => Promise<Response>;

const CONFIG_TIMEOUT_MS = 8_000;
const UPLOAD_TIMEOUT_MS = 120_000;
const ACTION_TIMEOUT_MS = 15_000;
const STATUS_TIMEOUT_MS = 10_000;
const SALT_B64URL_RE = /^[A-Za-z0-9_-]{22}$/;
const VALID_DROP_STATUSES = new Set<DropStatus>([
  "Pending",
  "Held",
  "Settled",
  "Cancelled",
  "Expired",
]);

function createTimeoutSignal(
  timeoutMs: number,
  externalSignal?: AbortSignal
): { signal: AbortSignal; cleanup: () => void } {
  const controller = new AbortController();
  const timer = setTimeout(() => {
    controller.abort();
  }, timeoutMs);

  const onExternalAbort = () => {
    controller.abort();
  };

  if (externalSignal) {
    if (externalSignal.aborted) {
      controller.abort();
    } else {
      externalSignal.addEventListener("abort", onExternalAbort, { once: true });
    }
  }

  return {
    signal: controller.signal,
    cleanup: () => {
      clearTimeout(timer);
      externalSignal?.removeEventListener("abort", onExternalAbort);
    },
  };
}

function isValidManifestSummary(raw: unknown): raw is AttestationManifest {
  if (!raw || typeof raw !== "object") {
    return false;
  }
  const obj = raw as Partial<AttestationManifest>;
  return (
    typeof obj.drop_id === "string" &&
    obj.drop_id.trim().length > 0 &&
    typeof obj.filename === "string" &&
    obj.filename.trim().length > 0
  );
}

export class SellerApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly retryAfterSecs?: number;

  constructor(
    status: number,
    code: string,
    message: string,
    retryAfterSecs?: number
  ) {
    super(message);
    this.name = "SellerApiError";
    this.status = status;
    this.code = code;
    this.retryAfterSecs = retryAfterSecs;
  }
}

interface ParseErrorContext {
  maxUploadBytes?: number;
}

async function parseErrorResponse(
  res: Response,
  ctx: ParseErrorContext = {}
): Promise<SellerApiError> {
  let code = `HTTP_${res.status}`;
  let message = `Request failed with status ${res.status}.`;
  let hasServerMessage = false;
  let retryAfterSecs: number | undefined;

  const headerRetry = res.headers.get("retry-after");
  if (headerRetry) {
    const parsedHeader = Number.parseInt(headerRetry, 10);
    if (Number.isFinite(parsedHeader) && parsedHeader > 0) {
      retryAfterSecs = parsedHeader;
    }
  }

  try {
    const body = (await res.json()) as ApiErrorEnvelope;
    if (body.error?.code) {
      code = body.error.code;
    }
    if (body.error?.message) {
      message = body.error.message;
      hasServerMessage = true;
    }
    if (
      typeof body.error?.retry_after_secs === "number" &&
      body.error.retry_after_secs > 0
    ) {
      retryAfterSecs = body.error.retry_after_secs;
    }
  } catch {
    // Non-JSON proxy/gateway response falls back to HTTP status handling below.
  }

  if (res.status === 413) {
    if (!hasServerMessage) {
      const capNote =
        typeof ctx.maxUploadBytes === "number" &&
        Number.isFinite(ctx.maxUploadBytes) &&
        ctx.maxUploadBytes > 0
          ? ` up to ${formatByteLimit(ctx.maxUploadBytes)}`
          : "";
      message = `Payload exceeds the active upload limit${capNote}. Accepted types: ${ACCEPTED_TYPES_LABEL}${capNote}.`;
    }
  } else if ((res.status === 429 || res.status === 503) && retryAfterSecs) {
    message = `${message} Retry after ${retryAfterSecs} seconds.`;
  } else if (res.status === 502) {
    const detail = hasServerMessage ? `${message} (${code})` : "Upstream Fiber node or blob storage error";
    message = `${detail}. Your selected file and price are preserved — retry shortly.`;
  }

  return new SellerApiError(res.status, code, message, retryAfterSecs);
}

function validatePublicConfigDto(raw: unknown): PublicConfigDto {
  if (!raw || typeof raw !== "object") {
    throw new SellerApiError(502, "INVALID_CONFIG", "Invalid configuration payload received from server.");
  }
  const obj = raw as Partial<PublicConfigDto>;
  if (
    typeof obj.max_upload_bytes !== "number" ||
    !Number.isSafeInteger(obj.max_upload_bytes) ||
    obj.max_upload_bytes <= 0 ||
    (obj.rebalancer_mode !== "auto" && obj.rebalancer_mode !== "manual") ||
    typeof obj.can_reissue_enabled !== "boolean" ||
    typeof obj.network_currency !== "string" ||
    obj.network_currency.trim().length === 0
  ) {
    throw new SellerApiError(
      502,
      "INVALID_CONFIG",
      "Runtime configuration payload failed validation."
    );
  }
  return {
    max_upload_bytes: obj.max_upload_bytes,
    rebalancer_mode: obj.rebalancer_mode,
    can_reissue_enabled: obj.can_reissue_enabled,
    network_currency: obj.network_currency,
  };
}

function validateCreateDropResponse(raw: unknown): CreateDropResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Unexpected server response creating drop.");
  }
  const obj = raw as Partial<CreateDropResponseDto>;
  if (
    typeof obj.drop_id !== "string" ||
    obj.drop_id.trim().length === 0 ||
    typeof obj.hold_invoice !== "string" ||
    obj.hold_invoice.trim().length === 0 ||
    typeof obj.seller_token !== "string" ||
    obj.seller_token.trim().length === 0 ||
    typeof obj.salt_b64url !== "string" ||
    !SALT_B64URL_RE.test(obj.salt_b64url) ||
    typeof obj.expires_at !== "number" ||
    !Number.isFinite(obj.expires_at) ||
    !isValidManifestSummary(obj.manifest)
  ) {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Drop creation response was incomplete.");
  }
  return obj as CreateDropResponseDto;
}

function validateCancelDropResponse(raw: unknown): CancelDropResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Unexpected server response cancelling drop.");
  }
  const obj = raw as Partial<CancelDropResponseDto>;
  if (typeof obj.status !== "string" || !VALID_DROP_STATUSES.has(obj.status)) {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Cancellation response returned an invalid status.");
  }
  return { status: obj.status };
}

function validateReissueDropResponse(raw: unknown): ReissueDropResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Unexpected server response reissuing invoice.");
  }
  const obj = raw as Partial<ReissueDropResponseDto>;
  if (
    typeof obj.hold_invoice !== "string" ||
    obj.hold_invoice.trim().length === 0 ||
    typeof obj.expires_at !== "number" ||
    !Number.isFinite(obj.expires_at) ||
    !isValidManifestSummary(obj.manifest)
  ) {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Invoice reissue response was incomplete.");
  }
  return obj as ReissueDropResponseDto;
}

function validateDropStatusResponse(raw: unknown): { status: DropStatus } {
  if (!raw || typeof raw !== "object") {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Unexpected server response checking drop status.");
  }
  const obj = raw as { status?: unknown };
  if (typeof obj.status !== "string" || !VALID_DROP_STATUSES.has(obj.status as DropStatus)) {
    throw new SellerApiError(502, "INVALID_RESPONSE", "Drop status response returned an invalid status.");
  }
  return { status: obj.status as DropStatus };
}

/**
 * Fetches active runtime caps (`max_upload_bytes`, `can_reissue_enabled`) with `no-store` and bounded timeout.
 */
export async function fetchPublicConfig(
  fetchImpl: FetchLike = fetch
): Promise<PublicConfigDto> {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), CONFIG_TIMEOUT_MS);

  try {
    const res = await fetchImpl("/api/config", {
      method: "GET",
      cache: "no-store",
      signal: controller.signal,
    });
    if (!res.ok) {
      throw await parseErrorResponse(res);
    }
    return validatePublicConfigDto(await res.json());
  } finally {
    clearTimeout(timer);
  }
}

/**
 * Uploads `file` and `net_udt_base` to `POST /api/drops` (`multipart/form-data`).
 */
export async function createAtomicDrop({
  file,
  cleanName,
  netUdtBase,
  maxUploadBytes,
  signal,
  fetchImpl = fetch,
}: {
  file: File;
  cleanName?: string;
  netUdtBase: bigint;
  maxUploadBytes?: number;
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
}): Promise<CreateDropResponseDto> {
  const formData = new FormData();
  formData.append("net_udt_base", netUdtBase.toString());
  formData.append("file", file, cleanName ?? file.name);

  const timeout = createTimeoutSignal(UPLOAD_TIMEOUT_MS, signal);
  try {
    const res = await fetchImpl("/api/drops", {
      method: "POST",
      body: formData,
      cache: "no-store",
      signal: timeout.signal,
    });

    if (!res.ok) {
      throw await parseErrorResponse(res, { maxUploadBytes });
    }
    return validateCreateDropResponse(await res.json());
  } finally {
    timeout.cleanup();
  }
}

/**
 * Fetches current non-secret lifecycle status via `GET /api/drops/:id/status`.
 */
export async function fetchDropStatus({
  dropId,
  signal,
  fetchImpl = fetch,
}: {
  dropId: string;
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
}): Promise<{ status: DropStatus }> {
  const timeout = createTimeoutSignal(STATUS_TIMEOUT_MS, signal);
  try {
    const res = await fetchImpl(`/api/drops/${encodeURIComponent(dropId)}/status`, {
      method: "GET",
      cache: "no-store",
      signal: timeout.signal,
    });
    if (!res.ok) {
      throw await parseErrorResponse(res);
    }
    return validateDropStatusResponse(await res.json());
  } finally {
    timeout.cleanup();
  }
}

/**
 * Requests `Pending`-only Seller cancellation via `POST /api/drops/:id/cancel`.
 */
export async function cancelAtomicDrop({
  dropId,
  sellerToken,
  fetchImpl = fetch,
}: {
  dropId: string;
  sellerToken: string;
  fetchImpl?: FetchLike;
}): Promise<CancelDropResponseDto> {
  const timeout = createTimeoutSignal(ACTION_TIMEOUT_MS);
  try {
    const res = await fetchImpl(
      `/api/drops/${encodeURIComponent(dropId)}/cancel`,
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Seller-Token": sellerToken,
        },
        body: "{}",
        cache: "no-store",
        signal: timeout.signal,
      }
    );
    if (!res.ok) {
      throw await parseErrorResponse(res);
    }
    return validateCancelDropResponse(await res.json());
  } finally {
    timeout.cleanup();
  }
}

/**
 * Requests conditional `Expired` Hold Invoice reissue via `POST /api/drops/:id/reissue`.
 */
export async function reissueAtomicDrop({
  dropId,
  sellerToken,
  fetchImpl = fetch,
}: {
  dropId: string;
  sellerToken: string;
  fetchImpl?: FetchLike;
}): Promise<ReissueDropResponseDto> {
  const timeout = createTimeoutSignal(ACTION_TIMEOUT_MS);
  try {
    const res = await fetchImpl(
      `/api/drops/${encodeURIComponent(dropId)}/reissue`,
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
          "X-Seller-Token": sellerToken,
        },
        body: "{}",
        cache: "no-store",
        signal: timeout.signal,
      }
    );
    if (!res.ok) {
      throw await parseErrorResponse(res);
    }
    return validateReissueDropResponse(await res.json());
  } finally {
    timeout.cleanup();
  }
}
