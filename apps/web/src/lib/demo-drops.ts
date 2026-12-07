/**
 * Pure URL-fragment link builder, metadata formatters, and bounded polling helpers for landing-page
 * `DemoDropCards` (`FR-14`, `AD-9`, `AD-11`).
 */

import type { DemoDropItemDto } from "./api-client.ts";
import { formatFileSize } from "./file-validation.ts";
import { formatUdtTwoDecimals } from "./pricing.ts";
import { SALT_B64URL_RE } from "./salt.ts";

export interface FormattedDemoDropMeta {
  fileTypeBadge: string;
  sizeLabel: string;
  netLabel: string;
  feeLabel: string;
  totalLabel: string;
  summaryLabel: string;
}

const REPLENISHING_POLL_MS = 2_000;
const STEADY_POLL_MS = 10_000;
const ERROR_RETRY_POLL_MS = 5_000;

/**
 * Builds `/d/<drop_id>#s=<salt_b64url>` strictly client-side after validating non-empty ID and
 * canonical 16-byte unpadded base64url salt (`#s` never leaves client memory).
 */
export function buildDemoDropHref(dropId: string, saltB64url: string): string {
  const trimmedId = dropId.trim();
  if (trimmedId.length === 0) {
    throw new Error("Demo drop_id must be non-empty");
  }
  if (!SALT_B64URL_RE.test(saltB64url)) {
    throw new Error("Demo salt_b64url must be 22 canonical base64url characters");
  }
  return `/d/${encodeURIComponent(trimmedId)}#s=${saltB64url}`;
}

/**
 * Formats byte size and 2-decimal tabular UDT pricing for a pre-seeded demo drop card.
 */
export function formatDemoDropMeta(
  drop: Pick<
    DemoDropItemDto,
    "file_type" | "plaintext_size_bytes" | "net_udt_base" | "fee_base" | "buyer_total_base"
  >
): FormattedDemoDropMeta {
  const fileTypeBadge = drop.file_type.toUpperCase();
  const sizeLabel = formatFileSize(drop.plaintext_size_bytes);
  const netLabel = `${formatUdtTwoDecimals(BigInt(drop.net_udt_base))} UDT`;
  const feeLabel = `${formatUdtTwoDecimals(BigInt(drop.fee_base))} UDT`;
  const totalLabel = `${formatUdtTwoDecimals(BigInt(drop.buyer_total_base))} UDT`;

  return {
    fileTypeBadge,
    sizeLabel,
    netLabel,
    feeLabel,
    totalLabel,
    summaryLabel: `${sizeLabel} · ${totalLabel} total`,
  };
}

/**
 * Computes the next bounded poll delay for `GET /api/demo-drops`.
 */
export function getDemoDropsPollDelayMs(
  dropsCount: number,
  hadError: boolean,
  retryAfterSecs?: number | null
): number {
  const baseDelay = hadError
    ? ERROR_RETRY_POLL_MS
    : dropsCount < 2
      ? REPLENISHING_POLL_MS
      : STEADY_POLL_MS;
  if (
    typeof retryAfterSecs === "number" &&
    Number.isFinite(retryAfterSecs) &&
    retryAfterSecs > 0
  ) {
    return Math.max(baseDelay, Math.ceil(retryAfterSecs) * 1_000);
  }
  return baseDelay;
}
