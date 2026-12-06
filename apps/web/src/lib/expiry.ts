import type { DropStatus } from "./api-client.ts";

/**
 * Shared non-live invoice countdown label used across Buyer delivery and Seller confirmation views.
 */
export function formatExpiryCountdown(
  status: DropStatus,
  expiresAtUnix: number,
  nowSec: number
): string {
  if (status === "Settled") return "Settled";
  if (status === "Cancelled") return "Cancelled";
  if (status === "Expired") return "Expired";
  if (!Number.isFinite(expiresAtUnix)) return "24h window";

  const deltaSecs = expiresAtUnix - nowSec;
  if (deltaSecs <= 0) {
    return status === "Held" ? "Window elapsed (settling)" : "Expired";
  }
  if (deltaSecs < 60) {
    return "Expires in < 1m";
  }
  const hours = Math.floor(deltaSecs / 3600);
  const mins = Math.floor((deltaSecs % 3600) / 60);
  return `Expires in ${hours}h ${mins}m`;
}
