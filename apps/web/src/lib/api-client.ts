/**
 * Typed HTTP client for KagiDrop Studio & Buyer Delivery (`GET /api/config`, `POST /api/drops`,
 * `GET /api/drops/:id`, `POST /api/drops/:id/demo-pay`, and lifecycle endpoints `/cancel`, `/reissue`).
 */

import {
  ACCEPTED_TYPES_LABEL,
  formatByteLimit,
  type AcceptedFileType,
} from "./file-validation.ts";
import {
  isExactAdditivePricing,
  MAX_NET_UDT_BASE,
  MIN_NET_UDT_BASE,
} from "./pricing.ts";
import { SALT_B64URL_RE } from "./salt.ts";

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

export interface DemoPayResponseDto {
  status: "Inflight";
}

export interface DemoDropItemDto {
  drop_id: string;
  filename: string;
  file_type: AcceptedFileType;
  plaintext_size_bytes: number;
  net_udt_base: string;
  fee_base: string;
  buyer_total_base: string;
  salt_b64url: string;
  status: "Pending";
}

export interface DemoDropsResponseDto {
  drops: DemoDropItemDto[];
}

export interface PublicDropMetadataDto {
  drop_id: string;
  status: DropStatus;
  is_demo: boolean;
  hold_invoice: string;
  preview_url: string;
  ciphertext_url: string;
  net_udt_base: string;
  fee_base: string;
  buyer_total_base: string;
  expires_at: number;
  can_reissue: boolean;
  settled_preimage_hex: string | null;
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
const MAX_ZIP_ENTRIES = 5_000;
const MAX_DEMO_DROPS = 16;
const UNSIGNED_DIGITS_RE = /^\d+$/;
const LOWERCASE_HEX_64_RE = /^[0-9a-f]{64}$/;
const VALID_FILE_TYPES = new Set<AcceptedFileType>([
  "png",
  "jpeg",
  "webp",
  "zip",
]);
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

export function isValidDropStatus(value: unknown): value is DropStatus {
  return typeof value === "string" && VALID_DROP_STATUSES.has(value as DropStatus);
}

export function isSafeDropResourceUrl(raw: string): boolean {
  const trimmed = raw.trim();
  if (trimmed.length === 0) {
    return false;
  }
  if (trimmed.startsWith("/api/drops/")) {
    return !trimmed.startsWith("//");
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === "https:") {
      return true;
    }
    return (
      parsed.protocol === "http:" &&
      (parsed.hostname === "localhost" ||
        parsed.hostname === "127.0.0.1" ||
        parsed.hostname === "[::1]")
    );
  } catch {
    return false;
  }
}

async function parseJsonPayload(
  res: Response,
  fallbackMessage: string
): Promise<unknown> {
  try {
    return await res.json();
  } catch {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", fallbackMessage);
  }
}

function isValidPublicManifestShape(raw: unknown): raw is AttestationManifest {
  if (!raw || typeof raw !== "object") {
    return false;
  }
  const obj = raw as Partial<AttestationManifest>;
  if (
    typeof obj.version !== "string" ||
    typeof obj.drop_id !== "string" ||
    obj.drop_id.trim().length === 0 ||
    typeof obj.file_type !== "string" ||
    !VALID_FILE_TYPES.has(obj.file_type as AcceptedFileType) ||
    typeof obj.filename !== "string" ||
    obj.filename.trim().length === 0 ||
    typeof obj.plaintext_size_bytes !== "number" ||
    !Number.isSafeInteger(obj.plaintext_size_bytes) ||
    obj.plaintext_size_bytes < 0 ||
    typeof obj.plaintext_sha256 !== "string" ||
    typeof obj.ciphertext_sha256 !== "string" ||
    typeof obj.preview_sha256 !== "string" ||
    typeof obj.payment_hash !== "string" ||
    typeof obj.hash_algorithm !== "string" ||
    typeof obj.udt_amount !== "string" ||
    typeof obj.expiry_unix !== "number" ||
    !Number.isSafeInteger(obj.expiry_unix) ||
    obj.expiry_unix <= 0 ||
    typeof obj.zip_entries_count !== "number" ||
    !Number.isSafeInteger(obj.zip_entries_count) ||
    obj.zip_entries_count < 0 ||
    !Array.isArray(obj.zip_entries) ||
    obj.zip_entries_count !== obj.zip_entries.length ||
    obj.zip_entries.length > MAX_ZIP_ENTRIES ||
    (obj.file_type !== "zip" && obj.zip_entries.length > 0) ||
    typeof obj.worker_pubkey_ed25519 !== "string" ||
    typeof obj.worker_signature !== "string"
  ) {
    return false;
  }

  for (const entry of obj.zip_entries) {
    if (
      !entry ||
      typeof entry !== "object" ||
      typeof (entry as Partial<ZipEntryMeta>).path !== "string" ||
      (entry as Partial<ZipEntryMeta>).path!.trim().length === 0 ||
      typeof (entry as Partial<ZipEntryMeta>).size_bytes !== "number" ||
      !Number.isSafeInteger((entry as Partial<ZipEntryMeta>).size_bytes) ||
      (entry as Partial<ZipEntryMeta>).size_bytes! < 0 ||
      typeof (entry as Partial<ZipEntryMeta>).sha256 !== "string"
    ) {
      return false;
    }
  }

  return true;
}

export class KagiDropApiError extends Error {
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
    this.name = "KagiDropApiError";
    this.status = status;
    this.code = code;
    this.retryAfterSecs = retryAfterSecs;
  }
}

interface ParseErrorContext {
  maxUploadBytes?: number;
  surface?: "seller" | "buyer" | "seller-confirmation";
}

async function parseErrorResponse(
  res: Response,
  ctx: ParseErrorContext = {}
): Promise<KagiDropApiError> {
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
    const preserveHint =
      ctx.surface === "buyer"
        ? "Your #s decryption link is preserved — retry shortly."
        : ctx.surface === "seller-confirmation"
          ? "Your #s delivery link and drop state are preserved — retry shortly."
          : "Your selected file and price are preserved — retry shortly.";
    message = `${detail}. ${preserveHint}`;
  }

  return new KagiDropApiError(res.status, code, message, retryAfterSecs);
}

function validatePublicConfigDto(raw: unknown): PublicConfigDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(502, "INVALID_CONFIG", "Invalid configuration payload received from server.");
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
    throw new KagiDropApiError(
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
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Unexpected server response creating drop.");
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
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Drop creation response was incomplete.");
  }
  return obj as CreateDropResponseDto;
}

function validateCancelDropResponse(raw: unknown): CancelDropResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Unexpected server response cancelling drop.");
  }
  const obj = raw as { status?: unknown };
  if (obj.status !== "Cancelled") {
    throw new KagiDropApiError(
      502,
      "INVALID_RESPONSE",
      "Cancellation response did not confirm Cancelled status."
    );
  }
  return { status: "Cancelled" };
}

function validateReissueDropResponse(raw: unknown): ReissueDropResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Unexpected server response reissuing invoice.");
  }
  const obj = raw as Partial<ReissueDropResponseDto>;
  if (
    typeof obj.hold_invoice !== "string" ||
    obj.hold_invoice.trim().length === 0 ||
    typeof obj.expires_at !== "number" ||
    !Number.isSafeInteger(obj.expires_at) ||
    obj.expires_at <= 0 ||
    !isValidPublicManifestShape(obj.manifest) ||
    obj.manifest.expiry_unix !== obj.expires_at
  ) {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Invoice reissue response was incomplete.");
  }
  return {
    hold_invoice: obj.hold_invoice,
    expires_at: obj.expires_at,
    manifest: obj.manifest,
  };
}

function validateDemoPayResponse(raw: unknown): DemoPayResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Unexpected server response starting demo payment.");
  }
  const obj = raw as { status?: unknown };
  if (obj.status !== "Inflight") {
    throw new KagiDropApiError(
      502,
      "INVALID_RESPONSE",
      "Demo payment response did not confirm Inflight status."
    );
  }
  return { status: "Inflight" };
}

export function validateDemoDropsResponse(raw: unknown): DemoDropsResponseDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(
      502,
      "INVALID_RESPONSE",
      "Unexpected server response loading demo drops."
    );
  }
  const obj = raw as { drops?: unknown };
  if (!Array.isArray(obj.drops) || obj.drops.length > MAX_DEMO_DROPS) {
    throw new KagiDropApiError(
      502,
      "INVALID_RESPONSE",
      "Demo drops payload must include a bounded drops array."
    );
  }

  const seenIds = new Set<string>();
  const validated: DemoDropItemDto[] = [];
  for (const item of obj.drops) {
    if (!item || typeof item !== "object") {
      throw new KagiDropApiError(
        502,
        "INVALID_RESPONSE",
        "Demo drops payload failed validation."
      );
    }
    const drop = item as Partial<DemoDropItemDto>;
    if (
      typeof drop.drop_id !== "string" ||
      drop.drop_id !== drop.drop_id.trim() ||
      drop.drop_id.length === 0 ||
      seenIds.has(drop.drop_id) ||
      typeof drop.filename !== "string" ||
      drop.filename.trim().length === 0 ||
      typeof drop.file_type !== "string" ||
      !VALID_FILE_TYPES.has(drop.file_type as AcceptedFileType) ||
      typeof drop.plaintext_size_bytes !== "number" ||
      !Number.isSafeInteger(drop.plaintext_size_bytes) ||
      drop.plaintext_size_bytes < 0 ||
      typeof drop.net_udt_base !== "string" ||
      !UNSIGNED_DIGITS_RE.test(drop.net_udt_base) ||
      typeof drop.fee_base !== "string" ||
      !UNSIGNED_DIGITS_RE.test(drop.fee_base) ||
      typeof drop.buyer_total_base !== "string" ||
      !UNSIGNED_DIGITS_RE.test(drop.buyer_total_base) ||
      typeof drop.salt_b64url !== "string" ||
      !SALT_B64URL_RE.test(drop.salt_b64url) ||
      drop.status !== "Pending"
    ) {
      throw new KagiDropApiError(
        502,
        "INVALID_RESPONSE",
        "Demo drops payload failed validation."
      );
    }

    const netBase = BigInt(drop.net_udt_base);
    const feeBase = BigInt(drop.fee_base);
    const totalBase = BigInt(drop.buyer_total_base);
    if (
      netBase < MIN_NET_UDT_BASE ||
      netBase > MAX_NET_UDT_BASE ||
      !isExactAdditivePricing(netBase, feeBase, totalBase)
    ) {
      throw new KagiDropApiError(
        502,
        "INVALID_RESPONSE",
        "Demo drops payload failed validation."
      );
    }

    seenIds.add(drop.drop_id);
    validated.push({
      drop_id: drop.drop_id,
      filename: drop.filename,
      file_type: drop.file_type as AcceptedFileType,
      plaintext_size_bytes: drop.plaintext_size_bytes,
      net_udt_base: drop.net_udt_base,
      fee_base: drop.fee_base,
      buyer_total_base: drop.buyer_total_base,
      salt_b64url: drop.salt_b64url,
      status: "Pending",
    });
  }

  return { drops: validated };
}

function validatePublicDropMetadataDto(raw: unknown): PublicDropMetadataDto {
  if (!raw || typeof raw !== "object") {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Unexpected server response loading drop metadata.");
  }
  const obj = raw as Partial<PublicDropMetadataDto>;
  if (
    typeof obj.drop_id !== "string" ||
    obj.drop_id.trim().length === 0 ||
    typeof obj.status !== "string" ||
    !VALID_DROP_STATUSES.has(obj.status as DropStatus) ||
    typeof obj.is_demo !== "boolean" ||
    typeof obj.hold_invoice !== "string" ||
    obj.hold_invoice.trim().length === 0 ||
    typeof obj.preview_url !== "string" ||
    !isSafeDropResourceUrl(obj.preview_url) ||
    typeof obj.ciphertext_url !== "string" ||
    !isSafeDropResourceUrl(obj.ciphertext_url) ||
    typeof obj.net_udt_base !== "string" ||
    !UNSIGNED_DIGITS_RE.test(obj.net_udt_base) ||
    typeof obj.fee_base !== "string" ||
    !UNSIGNED_DIGITS_RE.test(obj.fee_base) ||
    typeof obj.buyer_total_base !== "string" ||
    !UNSIGNED_DIGITS_RE.test(obj.buyer_total_base) ||
    !isExactAdditivePricing(
      BigInt(obj.net_udt_base),
      BigInt(obj.fee_base),
      BigInt(obj.buyer_total_base)
    ) ||
    typeof obj.expires_at !== "number" ||
    !Number.isSafeInteger(obj.expires_at) ||
    obj.expires_at <= 0 ||
    typeof obj.can_reissue !== "boolean" ||
    (obj.settled_preimage_hex !== null &&
      (typeof obj.settled_preimage_hex !== "string" ||
        !LOWERCASE_HEX_64_RE.test(obj.settled_preimage_hex))) ||
    !isValidPublicManifestShape(obj.manifest)
  ) {
    throw new KagiDropApiError(502, "INVALID_RESPONSE", "Drop metadata payload failed validation.");
  }

  return obj as PublicDropMetadataDto;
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
    return validatePublicConfigDto(
      await parseJsonPayload(res, "Invalid configuration payload received from server.")
    );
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
    return validateCreateDropResponse(
      await parseJsonPayload(res, "Unexpected server response creating drop.")
    );
  } finally {
    timeout.cleanup();
  }
}

/**
 * Fetches full public non-secret drop metadata and signed Attestation Manifest via `GET /api/drops/:id`.
 */
export async function fetchPublicDrop({
  dropId,
  signal,
  surface = "buyer",
  fetchImpl = fetch,
}: {
  dropId: string;
  signal?: AbortSignal;
  surface?: "seller" | "buyer";
  fetchImpl?: FetchLike;
}): Promise<PublicDropMetadataDto> {
  const timeout = createTimeoutSignal(STATUS_TIMEOUT_MS, signal);
  try {
    const res = await fetchImpl(`/api/drops/${encodeURIComponent(dropId)}`, {
      method: "GET",
      cache: "no-store",
      signal: timeout.signal,
    });
    if (!res.ok) {
      throw await parseErrorResponse(res, { surface });
    }
    return validatePublicDropMetadataDto(
      await parseJsonPayload(res, "Unexpected server response loading drop metadata.")
    );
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
  signal,
  fetchImpl = fetch,
}: {
  dropId: string;
  sellerToken: string;
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
}): Promise<CancelDropResponseDto> {
  const timeout = createTimeoutSignal(ACTION_TIMEOUT_MS, signal);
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
      throw await parseErrorResponse(res, { surface: "seller-confirmation" });
    }
    return validateCancelDropResponse(
      await parseJsonPayload(res, "Unexpected server response cancelling drop.")
    );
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
  signal,
  fetchImpl = fetch,
}: {
  dropId: string;
  sellerToken: string;
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
}): Promise<ReissueDropResponseDto> {
  const timeout = createTimeoutSignal(ACTION_TIMEOUT_MS, signal);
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
      throw await parseErrorResponse(res, { surface: "seller-confirmation" });
    }
    return validateReissueDropResponse(
      await parseJsonPayload(res, "Unexpected server response reissuing invoice.")
    );
  } finally {
    timeout.cleanup();
  }
}

/**
 * Fetches active pre-seeded demo Atomic Drops (`GET /api/demo-drops`) strictly client-side with `no-store`.
 */
export async function fetchDemoDrops({
  signal,
  fetchImpl = fetch,
}: {
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
} = {}): Promise<DemoDropsResponseDto> {
  const timeout = createTimeoutSignal(STATUS_TIMEOUT_MS, signal);
  try {
    const res = await fetchImpl("/api/demo-drops", {
      method: "GET",
      cache: "no-store",
      signal: timeout.signal,
    });
    if (!res.ok) {
      throw await parseErrorResponse(res, { surface: "seller" });
    }
    return validateDemoDropsResponse(
      await parseJsonPayload(res, "Unexpected server response loading demo drops.")
    );
  } finally {
    timeout.cleanup();
  }
}

/**
 * Initiates a Mode B single-flight demo payment via `POST /api/drops/:id/demo-pay`.
 */
export async function triggerDemoPay({
  dropId,
  signal,
  fetchImpl = fetch,
}: {
  dropId: string;
  signal?: AbortSignal;
  fetchImpl?: FetchLike;
}): Promise<DemoPayResponseDto> {
  const timeout = createTimeoutSignal(ACTION_TIMEOUT_MS, signal);
  try {
    const res = await fetchImpl(
      `/api/drops/${encodeURIComponent(dropId)}/demo-pay`,
      {
        method: "POST",
        headers: {
          "Content-Type": "application/json",
        },
        body: "{}",
        cache: "no-store",
        signal: timeout.signal,
      }
    );
    if (!res.ok) {
      throw await parseErrorResponse(res, { surface: "buyer" });
    }
    return validateDemoPayResponse(
      await parseJsonPayload(res, "Unexpected server response starting demo payment.")
    );
  } finally {
    timeout.cleanup();
  }
}
