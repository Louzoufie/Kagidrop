/**
 * Pure state-resolution helpers for `/d/[id]#s=...` Buyer Delivery Vault (`FR-9`, `FR-13`, `UX-DR7`).
 * Kept framework-free so both React components and Node unit tests share one source of truth.
 */

import type { DropStatus, PublicDropMetadataDto } from "./api-client.ts";

export type BuyerDecryptPhase = "idle" | "decrypting" | "decrypted" | "failed";

export type StepVisualState =
  | "done"
  | "active"
  | "cancelled"
  | "expired"
  | "failed"
  | "waiting";

export const BUYER_STATUS_RANK: Record<DropStatus, number> = {
  Pending: 0,
  Held: 1,
  Expired: 2,
  Settled: 3,
  Cancelled: 3,
};

export interface BuyerStatusBannerSpec {
  kind:
    | "cancelled"
    | "expired"
    | "held"
    | "settled-missing-salt"
    | "settled-syncing";
  variant: "destructive" | "warning" | "positive";
  role: "alert" | "status";
  title: string;
  body: string;
  showRetrySync: boolean;
  retryLabel?: string;
}

export interface ResolveBuyerStatusBannerInput {
  status: DropStatus;
  manifestVerified: boolean;
  isLocallyExpired: boolean;
  decryptStatus: BuyerDecryptPhase;
  effectiveSaltOk: boolean;
  settledPreimageHex: string | null;
  canReissue?: boolean;
}

/**
 * Resolves the primary lifecycle `StatusBanner` for `/d/[id]#s=...`.
 * Both `Cancelled` and `Expired` emit `role="alert"` and explicitly confirm `100%` of locked UDT
 * remains safely in the Buyer's channel (`FR-13`, `UX-DR7`, `AC #4`).
 */
export function resolveBuyerStatusBannerConfig({
  status,
  manifestVerified,
  isLocallyExpired,
  decryptStatus,
  effectiveSaltOk,
  settledPreimageHex,
  canReissue = false,
}: ResolveBuyerStatusBannerInput): BuyerStatusBannerSpec | null {
  if (!manifestVerified) {
    return null;
  }

  if (status === "Cancelled") {
    return {
      kind: "cancelled",
      variant: "destructive",
      role: "alert",
      title: "Atomic Drop cancelled",
      body: "This Hold Invoice was cancelled and 100% of any locked UDT remains safely in the Buyer's channel.",
      showRetrySync: false,
    };
  }

  if (
    (status === "Expired" || (status === "Pending" && isLocallyExpired)) &&
    decryptStatus !== "decrypted"
  ) {
    const recoveryPrompt = canReissue
      ? "Ask the Seller to recreate or reissue the drop."
      : "Ask the Seller to recreate the drop.";
    return {
      kind: "expired",
      variant: "warning",
      role: "alert",
      title: "Hold Invoice expired",
      body: `The 24-hour invoice window elapsed before settlement, and 100% of any locked UDT remains safely in the Buyer's channel. ${recoveryPrompt}`,
      showRetrySync: canReissue,
      ...(canReissue ? { retryLabel: "Check for reissued invoice" } : {}),
    };
  }

  if (status === "Held" && decryptStatus !== "decrypted") {
    return {
      kind: "held",
      variant: "warning",
      role: "status",
      title: "Payment locked in flight",
      body: "A Fiber TLC is currently held for this invoice while settlement finalizes.",
      showRetrySync: false,
    };
  }

  if (status === "Settled" && !effectiveSaltOk && decryptStatus === "idle") {
    return {
      kind: "settled-missing-salt",
      variant: "positive",
      role: "status",
      title: "Hold Invoice settled",
      body: "Preimage revealed. Paste the #s salt below or expand Manual Offline Decrypt to verify and save the file.",
      showRetrySync: false,
    };
  }

  if (
    status === "Settled" &&
    !settledPreimageHex &&
    effectiveSaltOk &&
    decryptStatus === "idle"
  ) {
    return {
      kind: "settled-syncing",
      variant: "warning",
      role: "status",
      title: "Hold Invoice settled — awaiting preimage sync",
      body: "Settlement succeeded, but the revealed preimage is still syncing. Retry shortly or paste Preimage (K) inside Manual Offline Decrypt.",
      showRetrySync: true,
    };
  }

  return null;
}

export interface ResolveHtlcRailInput {
  status: DropStatus | null;
  wasHeld: boolean;
  decryptionState: BuyerDecryptPhase;
  isLocallyExpired?: boolean;
}

/**
 * Computes the 4-step `HtlcProgressRail` step states and `aria-current="step"` index.
 */
export function resolveHtlcRailState({
  status,
  wasHeld,
  decryptionState,
  isLocallyExpired,
}: ResolveHtlcRailInput): {
  steps: [StepVisualState, StepVisualState, StepVisualState, StepVisualState];
  currentStepIndex: number;
} {
  const effectiveStatus =
    status === "Pending" && isLocallyExpired ? "Expired" : status;

  if (effectiveStatus === null || effectiveStatus === "Pending") {
    return {
      steps: ["active", "waiting", "waiting", "waiting"],
      currentStepIndex: 0,
    };
  }

  if (effectiveStatus === "Held") {
    return {
      steps: ["done", "active", "waiting", "waiting"],
      currentStepIndex: 1,
    };
  }

  if (effectiveStatus === "Settled") {
    if (decryptionState === "decrypted") {
      return {
        steps: ["done", "done", "done", "done"],
        currentStepIndex: 3,
      };
    }
    if (decryptionState === "failed") {
      return {
        steps: ["done", "done", "done", "failed"],
        currentStepIndex: 3,
      };
    }
    return {
      steps: ["done", "done", "done", "active"],
      currentStepIndex: 3,
    };
  }

  const closedState: StepVisualState =
    effectiveStatus === "Cancelled" ? "cancelled" : "expired";

  if (wasHeld) {
    return {
      steps: ["done", closedState, "waiting", "waiting"],
      currentStepIndex: 1,
    };
  }

  return {
    steps: [closedState, "waiting", "waiting", "waiting"],
    currentStepIndex: 0,
  };
}

export interface ResolveHoldInvoiceControlsInput {
  status: DropStatus;
  expiresAt: number;
  nowSec: number;
  manifestVerified: boolean;
  saltValid: boolean;
  isPaying: boolean;
}

export interface HoldInvoiceControlsState {
  isLocallyExpired: boolean;
  isClosedDrop: boolean;
  canPay: boolean;
  canCopyInvoice: boolean;
  showPayMessages: boolean;
  payCtaLabel: string;
}

/**
 * Computes fail-closed Pay/Copy CTA enablement and labels for `HoldInvoiceCard`.
 */
export function resolveHoldInvoiceControls({
  status,
  expiresAt,
  nowSec,
  manifestVerified,
  saltValid,
  isPaying,
}: ResolveHoldInvoiceControlsInput): HoldInvoiceControlsState {
  const isLocallyExpired =
    status === "Pending" && Number.isFinite(expiresAt) && expiresAt <= nowSec;
  const isClosedDrop =
    status === "Cancelled" || status === "Expired" || isLocallyExpired;
  const canPay =
    manifestVerified &&
    saltValid &&
    status === "Pending" &&
    !isLocallyExpired &&
    !isPaying;
  const canCopyInvoice = manifestVerified && !isClosedDrop;
  const showPayMessages = manifestVerified && !isClosedDrop;

  let payCtaLabel = "Pay with Demo Buyer Wallet";
  if (isPaying && status === "Pending" && !isLocallyExpired) {
    payCtaLabel = "Submitting payment...";
  } else if (status === "Held") {
    payCtaLabel = "Payment locked in flight";
  } else if (status === "Settled") {
    payCtaLabel = "Invoice settled";
  } else if (status === "Cancelled") {
    payCtaLabel = "Drop cancelled";
  } else if (status === "Expired" || isLocallyExpired) {
    payCtaLabel = "Hold Invoice expired";
  }

  return {
    isLocallyExpired,
    isClosedDrop,
    canPay,
    canCopyInvoice,
    showPayMessages,
    payCtaLabel,
  };
}

/**
 * Prevents out-of-order SSE or fetch frames from regressing monotonic drop lifecycle state.
 */
export function isMonotonicDropRegression(
  prev: PublicDropMetadataDto | null,
  nextStatus: DropStatus,
  reconciledDrop?: PublicDropMetadataDto
): boolean {
  if (!prev) {
    return false;
  }
  const prevRank = BUYER_STATUS_RANK[prev.status];
  const nextRank = BUYER_STATUS_RANK[nextStatus];

  if (prev.status === "Settled" || prev.status === "Cancelled") {
    return nextStatus !== prev.status;
  }

  if (prev.status === "Expired" && nextStatus === "Pending") {
    const isGenuineReissue =
      Boolean(reconciledDrop) &&
      (reconciledDrop!.expires_at > prev.expires_at ||
        reconciledDrop!.hold_invoice !== prev.hold_invoice);
    return !isGenuineReissue;
  }

  return nextRank < prevRank;
}
