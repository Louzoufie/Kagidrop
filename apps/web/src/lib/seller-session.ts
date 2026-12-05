/**
 * Strictly volatile `sessionStorage` backup for Seller confirmation state (`FR-4`, `UJ-1`).
 * Never writes `#s` or `seller_token` to `localStorage`, cookies, query strings, or analytics.
 */

import type { AttestationManifest, DropStatus } from "./api-client.ts";

const ACTIVE_DROP_KEY = "kagidrop:seller:active_drop_id";
const DROP_RECORD_PREFIX = "kagidrop:seller:drop:";
const VALID_DROP_STATUSES = new Set<DropStatus>([
  "Pending",
  "Held",
  "Settled",
  "Cancelled",
  "Expired",
]);
const UNSIGNED_DIGITS_RE = /^\d+$/;
const SALT_B64URL_RE = /^[A-Za-z0-9_-]{22}$/;

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

export interface SellerDropSessionRecord {
  drop_id: string;
  hold_invoice: string;
  seller_token: string;
  salt_b64url: string;
  expires_at: number;
  status: DropStatus;
  net_udt_base: string;
  fee_base: string;
  buyer_total_base: string;
  manifest: AttestationManifest;
}

function getBrowserSessionStorage(): StorageLike | null {
  if (typeof window === "undefined") {
    return null;
  }
  try {
    return window.sessionStorage;
  } catch {
    return null;
  }
}

function dropRecordKey(dropId: string): string {
  return `${DROP_RECORD_PREFIX}${dropId}`;
}

export function isValidDropStatus(value: unknown): value is DropStatus {
  return typeof value === "string" && VALID_DROP_STATUSES.has(value as DropStatus);
}

function isValidSellerDropSessionRecord(
  value: unknown
): value is SellerDropSessionRecord {
  if (!value || typeof value !== "object") {
    return false;
  }
  const rec = value as Partial<SellerDropSessionRecord>;
  return (
    typeof rec.drop_id === "string" &&
    rec.drop_id.trim().length > 0 &&
    typeof rec.hold_invoice === "string" &&
    rec.hold_invoice.trim().length > 0 &&
    typeof rec.seller_token === "string" &&
    typeof rec.salt_b64url === "string" &&
    SALT_B64URL_RE.test(rec.salt_b64url) &&
    typeof rec.expires_at === "number" &&
    Number.isFinite(rec.expires_at) &&
    isValidDropStatus(rec.status) &&
    typeof rec.net_udt_base === "string" &&
    UNSIGNED_DIGITS_RE.test(rec.net_udt_base) &&
    typeof rec.fee_base === "string" &&
    UNSIGNED_DIGITS_RE.test(rec.fee_base) &&
    typeof rec.buyer_total_base === "string" &&
    UNSIGNED_DIGITS_RE.test(rec.buyer_total_base) &&
    Boolean(rec.manifest) &&
    typeof rec.manifest?.filename === "string" &&
    rec.manifest.filename.trim().length > 0
  );
}

export function saveSellerDropSession(
  record: SellerDropSessionRecord,
  storage: StorageLike | null = getBrowserSessionStorage()
): boolean {
  if (!storage || !isValidSellerDropSessionRecord(record)) {
    return false;
  }
  try {
    storage.setItem(dropRecordKey(record.drop_id), JSON.stringify(record));
    storage.setItem(ACTIVE_DROP_KEY, record.drop_id);
    return true;
  } catch {
    return false;
  }
}

export function loadSellerDropSession(
  dropId: string,
  storage: StorageLike | null = getBrowserSessionStorage()
): SellerDropSessionRecord | null {
  if (!storage || !dropId) {
    return null;
  }
  try {
    const raw = storage.getItem(dropRecordKey(dropId));
    if (!raw) {
      return null;
    }
    const parsed: unknown = JSON.parse(raw);
    if (!isValidSellerDropSessionRecord(parsed)) {
      return null;
    }
    return parsed;
  } catch {
    return null;
  }
}

export function loadActiveSellerDropSession(
  storage: StorageLike | null = getBrowserSessionStorage()
): SellerDropSessionRecord | null {
  if (!storage) {
    return null;
  }
  try {
    const activeDropId = storage.getItem(ACTIVE_DROP_KEY);
    if (!activeDropId) {
      return null;
    }
    return loadSellerDropSession(activeDropId, storage);
  } catch {
    return null;
  }
}

export function updateSellerDropSessionStatus(
  dropId: string,
  status: DropStatus,
  storage: StorageLike | null = getBrowserSessionStorage()
): SellerDropSessionRecord | null {
  const existing = loadSellerDropSession(dropId, storage);
  if (!existing) {
    return null;
  }
  const next: SellerDropSessionRecord = {
    ...existing,
    status,
  };
  saveSellerDropSession(next, storage);
  return next;
}

export function clearActiveSellerDropPointer(
  storage: StorageLike | null = getBrowserSessionStorage()
): void {
  if (!storage) {
    return;
  }
  try {
    storage.removeItem(ACTIVE_DROP_KEY);
  } catch {
    // Ignore storage access errors in locked contexts.
  }
}

export function buildDeliveryLink(
  origin: string,
  dropId: string,
  saltB64url: string
): { fullUrl: string; basePath: string; fragment: string } {
  if (!dropId.trim() || !saltB64url.trim()) {
    throw new Error("dropId and saltB64url must be non-empty");
  }
  const cleanOrigin = origin.replace(/\/+$/, "");
  const basePath = `${cleanOrigin}/d/${encodeURIComponent(dropId)}`;
  const fragment = `#s=${saltB64url}`;
  return {
    fullUrl: `${basePath}${fragment}`,
    basePath,
    fragment,
  };
}
