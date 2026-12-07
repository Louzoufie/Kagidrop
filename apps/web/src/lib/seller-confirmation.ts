/**
 * Pure Seller confirmation guard and lifecycle state transition helpers (`FR-5`, `UX-DR4`, `UX-DR7`).
 */

import {
  KagiDropApiError,
  type DropStatus,
  type PublicDropMetadataDto,
  type ReissueDropResponseDto,
} from "./api-client.ts";
import type { SellerDropSessionRecord } from "./seller-session.ts";

export interface SellerCancelGuardInput {
  status: DropStatus;
  sellerToken: string;
  actionBusy: boolean;
  notFoundNotice: boolean;
  isLocallyExpired?: boolean;
}

export type SellerStepState = "done" | "active" | "closed" | "waiting";

export interface SellerReissueGuardInput {
  status: DropStatus;
  sellerToken: string;
  canReissue: boolean;
  actionBusy: boolean;
  notFoundNotice: boolean;
}

export interface CancelDropErrorOutcome {
  kind: "conflict" | "auth" | "not_found" | "error";
  shouldReconcile: boolean;
  notFound: boolean;
  message: string | null;
}

export interface ReissueDropErrorOutcome {
  kind: "fallback_recreate" | "not_found" | "error";
  shouldReconcile: boolean;
  disableReissue: boolean;
  notFound: boolean;
  message: string | null;
}

/**
 * Returns `true` strictly when the Seller confirmation UI may invoke `POST /api/drops/:id/cancel`.
 */
export function canSellerCancelDrop({
  status,
  sellerToken,
  actionBusy,
  notFoundNotice,
  isLocallyExpired = false,
}: SellerCancelGuardInput): boolean {
  return (
    status === "Pending" &&
    !isLocallyExpired &&
    sellerToken.trim().length > 0 &&
    !actionBusy &&
    !notFoundNotice
  );
}

/**
 * Resolves per-drop Hold Invoice reissue eligibility, failing closed while `"Expired"` metadata is unverified.
 */
export function resolveSellerCanReissue(
  status: DropStatus,
  perDropCanReissue: boolean | null,
  canReissueEnabled: boolean
): boolean {
  if (status === "Expired") {
    return perDropCanReissue === true;
  }
  return perDropCanReissue !== null ? perDropCanReissue : canReissueEnabled;
}

const TERMINAL_SELLER_STATUSES = new Set<DropStatus>(["Settled", "Cancelled"]);

/**
 * Monotonic guard preventing stale SSE frames from regressing terminal or Held Seller state.
 */
export function shouldApplySellerSseUpdate(
  current: SellerDropSessionRecord,
  nextStatus: DropStatus,
  drop?: PublicDropMetadataDto
): boolean {
  if (TERMINAL_SELLER_STATUSES.has(current.status)) {
    return false;
  }
  if (current.status === "Held" && nextStatus === "Pending") {
    return false;
  }
  if (current.status === "Expired" && nextStatus === "Pending") {
    return Boolean(
      drop &&
        (drop.expires_at > current.expires_at ||
          drop.hold_invoice !== current.hold_invoice)
    );
  }
  if (nextStatus !== current.status) {
    return true;
  }
  return Boolean(
    drop &&
      (drop.expires_at > current.expires_at ||
        drop.hold_invoice !== current.hold_invoice)
  );
}

/**
 * Maps Drop status to the Seller confirmation header title.
 */
export function getSellerHeaderTitle(status: DropStatus): string {
  if (status === "Settled") return "Atomic Drop settled";
  if (status === "Cancelled") return "Atomic Drop cancelled";
  if (status === "Expired") return "Hold Invoice expired";
  if (status === "Held") return "Payment locked in flight";
  return "Atomic Drop ready to share";
}

/**
 * Resolves visual rail state (`done`, `active`, `closed`, `waiting`) for a `SellerStatusRail` step.
 */
export function resolveSellerStepState({
  status,
  stepStatus,
  wasHeld,
}: {
  status: DropStatus;
  stepStatus: "Pending" | "Held" | "Settled";
  wasHeld: boolean;
}): SellerStepState {
  if (status === "Settled") {
    return "done";
  }
  if (status === "Cancelled" || status === "Expired") {
    if (wasHeld) {
      if (stepStatus === "Pending") return "done";
      if (stepStatus === "Held") return "closed";
      return "waiting";
    }
    return stepStatus === "Pending" ? "closed" : "waiting";
  }
  if (status === "Held") {
    if (stepStatus === "Pending") return "done";
    if (stepStatus === "Held") return "active";
    return "waiting";
  }
  return stepStatus === "Pending" ? "active" : "waiting";
}

/**
 * Returns `true` strictly when the Seller confirmation UI may offer `Regenerate Hold Invoice`.
 */
export function canSellerReissueDrop({
  status,
  sellerToken,
  canReissue,
  actionBusy,
  notFoundNotice,
}: SellerReissueGuardInput): boolean {
  return (
    status === "Expired" &&
    sellerToken.trim().length > 0 &&
    canReissue &&
    !actionBusy &&
    !notFoundNotice
  );
}

/**
 * Projects reconciled `GET /api/drops/:id` metadata onto an existing `SellerDropSessionRecord`,
 * preserving client-only `#s` and `seller_token` while syncing server status, invoice, expiry, and manifest.
 */
export function applyPublicDropToSellerSession(
  record: SellerDropSessionRecord,
  dto: PublicDropMetadataDto
): SellerDropSessionRecord {
  return {
    ...record,
    hold_invoice: dto.hold_invoice,
    expires_at: dto.expires_at,
    manifest: dto.manifest,
    status: dto.status,
  };
}

/**
 * Projects a successful `POST /api/drops/:id/reissue` response onto `SellerDropSessionRecord`,
 * resetting `status` to `"Pending"` so live SSE streaming re-arms cleanly.
 */
export function applyReissueToSellerSession(
  record: SellerDropSessionRecord,
  reissued: ReissueDropResponseDto
): SellerDropSessionRecord {
  return {
    ...record,
    hold_invoice: reissued.hold_invoice,
    expires_at: reissued.expires_at,
    manifest: reissued.manifest,
    status: "Pending",
  };
}

/**
 * Maps `POST /api/drops/:id/cancel` errors into deterministic Seller UI state updates.
 */
export function mapCancelDropError(err: unknown): CancelDropErrorOutcome {
  if (err instanceof KagiDropApiError) {
    if (err.status === 409) {
      return {
        kind: "conflict",
        shouldReconcile: true,
        notFound: false,
        message: "Drop state changed before cancel could run. Check the live status rail.",
      };
    }
    if (err.status === 401 || err.status === 403) {
      return {
        kind: "auth",
        shouldReconcile: false,
        notFound: false,
        message: err.message,
      };
    }
    if (err.status === 404) {
      return {
        kind: "not_found",
        shouldReconcile: false,
        notFound: true,
        message: null,
      };
    }
    return {
      kind: "error",
      shouldReconcile: false,
      notFound: false,
      message: err.message,
    };
  }

  return {
    kind: "error",
    shouldReconcile: false,
    notFound: false,
    message: "Unable to cancel Atomic Drop right now",
  };
}

/**
 * Maps `POST /api/drops/:id/reissue` errors into deterministic fallback transitions.
 */
export function mapReissueDropError(err: unknown): ReissueDropErrorOutcome {
  if (err instanceof KagiDropApiError) {
    if (err.status === 409 || err.status === 501) {
      return {
        kind: "fallback_recreate",
        shouldReconcile: err.status === 409,
        disableReissue: true,
        notFound: false,
        message: err.message,
      };
    }
    if (err.status === 404) {
      return {
        kind: "not_found",
        shouldReconcile: false,
        disableReissue: true,
        notFound: true,
        message: null,
      };
    }
    return {
      kind: "error",
      shouldReconcile: false,
      disableReissue: false,
      notFound: false,
      message: err.message,
    };
  }

  return {
    kind: "error",
    shouldReconcile: false,
    disableReissue: false,
    notFound: false,
    message: "Unable to regenerate Hold Invoice right now",
  };
}

/**
 * Returns `true` when an async error represents an expected `AbortController` cancellation.
 */
export function isAbortError(err: unknown): boolean {
  if (typeof DOMException !== "undefined" && err instanceof DOMException) {
    return err.name === "AbortError";
  }
  return err instanceof Error && err.name === "AbortError";
}
