import test from "node:test";
import assert from "node:assert/strict";
import type { PublicDropMetadataDto } from "./api-client.ts";
import {
  isMonotonicDropRegression,
  resolveBuyerStatusBannerConfig,
  resolveHoldInvoiceControls,
  resolveHtlcRailState,
} from "./buyer-vault-state.ts";

function makeBaseDrop(
  overrides: Partial<PublicDropMetadataDto> = {}
): PublicDropMetadataDto {
  return {
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    status: "Pending",
    is_demo: true,
    hold_invoice: "fibt1hold_test",
    preview_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/preview",
    ciphertext_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/ciphertext",
    net_udt_base: "10000000",
    fee_base: "150000",
    buyer_total_base: "10150000",
    expires_at: 1_800_000_000,
    can_reissue: false,
    settled_preimage_hex: null,
    manifest: {
      version: "1.0",
      drop_id: "kd_01JE0ABC1234567890XYZ123",
      file_type: "png",
      filename: "asset.png",
      plaintext_size_bytes: 1024,
      plaintext_sha256: "a".repeat(64),
      ciphertext_sha256: "b".repeat(64),
      preview_sha256: "c".repeat(64),
      payment_hash: "d".repeat(64),
      hash_algorithm: "sha256",
      udt_amount: "10000000",
      expiry_unix: 1_800_000_000,
      zip_entries_count: 0,
      zip_entries: [],
      worker_pubkey_ed25519: "e".repeat(64),
      worker_signature: "f".repeat(128),
    },
    ...overrides,
  };
}

test("Cancelled and Expired status banners enforce role='alert' and 100% UDT channel safety copy", () => {
  const cancelledBanner = resolveBuyerStatusBannerConfig({
    status: "Cancelled",
    manifestVerified: true,
    isLocallyExpired: false,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
  });
  assert.ok(cancelledBanner);
  assert.equal(cancelledBanner.kind, "cancelled");
  assert.equal(cancelledBanner.variant, "destructive");
  assert.equal(cancelledBanner.role, "alert");
  assert.match(cancelledBanner.body, /100% of any locked UDT remains safely in the Buyer's channel/);

  const expiredBanner = resolveBuyerStatusBannerConfig({
    status: "Expired",
    manifestVerified: true,
    isLocallyExpired: false,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
  });
  assert.ok(expiredBanner);
  assert.equal(expiredBanner.kind, "expired");
  assert.equal(expiredBanner.variant, "warning");
  assert.equal(expiredBanner.role, "alert");
  assert.match(expiredBanner.body, /100% of any locked UDT remains safely in the Buyer's channel/);

  const locallyExpiredBanner = resolveBuyerStatusBannerConfig({
    status: "Pending",
    manifestVerified: true,
    isLocallyExpired: true,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
  });
  assert.ok(locallyExpiredBanner);
  assert.equal(locallyExpiredBanner.kind, "expired");
  assert.equal(locallyExpiredBanner.role, "alert");
  assert.match(locallyExpiredBanner.body, /100% of any locked UDT remains safely in the Buyer's channel/);

  const heldLocallyExpired = resolveBuyerStatusBannerConfig({
    status: "Held",
    manifestVerified: true,
    isLocallyExpired: true,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
  });
  assert.ok(heldLocallyExpired);
  assert.equal(heldLocallyExpired.kind, "held");
  assert.equal(heldLocallyExpired.role, "status");

  assert.doesNotMatch(expiredBanner.body, /reissue/);
  assert.equal(expiredBanner.showRetrySync, false);
  const reissueExpiredBanner = resolveBuyerStatusBannerConfig({
    status: "Expired",
    manifestVerified: true,
    isLocallyExpired: false,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
    canReissue: true,
  });
  assert.ok(reissueExpiredBanner);
  assert.match(reissueExpiredBanner.body, /recreate or reissue/);
  assert.equal(reissueExpiredBanner.showRetrySync, true);
  assert.equal(reissueExpiredBanner.retryLabel, "Check for reissued invoice");

  const settledMissingSalt = resolveBuyerStatusBannerConfig({
    status: "Settled",
    manifestVerified: true,
    isLocallyExpired: false,
    decryptStatus: "idle",
    effectiveSaltOk: false,
    settledPreimageHex: "a".repeat(64),
  });
  assert.equal(settledMissingSalt?.kind, "settled-missing-salt");

  const settledSyncing = resolveBuyerStatusBannerConfig({
    status: "Settled",
    manifestVerified: true,
    isLocallyExpired: false,
    decryptStatus: "idle",
    effectiveSaltOk: true,
    settledPreimageHex: null,
  });
  assert.equal(settledSyncing?.kind, "settled-syncing");
  assert.equal(settledSyncing?.showRetrySync, true);

  assert.equal(
    resolveBuyerStatusBannerConfig({
      status: "Settled",
      manifestVerified: true,
      isLocallyExpired: false,
      decryptStatus: "decrypted",
      effectiveSaltOk: true,
      settledPreimageHex: "a".repeat(64),
    }),
    null
  );

  assert.equal(
    resolveBuyerStatusBannerConfig({
      status: "Cancelled",
      manifestVerified: false,
      isLocallyExpired: false,
      decryptStatus: "idle",
      effectiveSaltOk: true,
      settledPreimageHex: null,
    }),
    null
  );
});

test("HtlcProgressRail resolves Step 1 vs wasHeld Step 2 Cancelled and Expired states", () => {
  assert.deepEqual(
    resolveHtlcRailState({
      status: "Pending",
      wasHeld: false,
      decryptionState: "idle",
    }),
    {
      steps: ["active", "waiting", "waiting", "waiting"],
      currentStepIndex: 0,
    }
  );

  assert.deepEqual(
    resolveHtlcRailState({
      status: "Held",
      wasHeld: true,
      decryptionState: "idle",
    }),
    {
      steps: ["done", "active", "waiting", "waiting"],
      currentStepIndex: 1,
    }
  );

  // Judge timeout simulation / cutoff refund after Held preserves Step 1 Done + Step 2 Cancelled.
  assert.deepEqual(
    resolveHtlcRailState({
      status: "Cancelled",
      wasHeld: true,
      decryptionState: "idle",
    }),
    {
      steps: ["done", "cancelled", "waiting", "waiting"],
      currentStepIndex: 1,
    }
  );

  // Seller Pending-only cancel shows Step 1 Cancelled.
  assert.deepEqual(
    resolveHtlcRailState({
      status: "Cancelled",
      wasHeld: false,
      decryptionState: "idle",
    }),
    {
      steps: ["cancelled", "waiting", "waiting", "waiting"],
      currentStepIndex: 0,
    }
  );

  // Held -> Expired preserves Step 1 Done + Step 2 Expired; Pending -> Expired shows Step 1 Expired.
  assert.deepEqual(
    resolveHtlcRailState({
      status: "Expired",
      wasHeld: true,
      decryptionState: "idle",
    }),
    {
      steps: ["done", "expired", "waiting", "waiting"],
      currentStepIndex: 1,
    }
  );
  assert.deepEqual(
    resolveHtlcRailState({
      status: "Pending",
      wasHeld: false,
      decryptionState: "idle",
      isLocallyExpired: true,
    }),
    {
      steps: ["expired", "waiting", "waiting", "waiting"],
      currentStepIndex: 0,
    }
  );
});

test("HoldInvoiceControls disables demo-pay-btn, copy-invoice-btn, and clears stale pay messages on Cancelled/Expired", () => {
  const active = resolveHoldInvoiceControls({
    status: "Pending",
    expiresAt: 1_800_000_100,
    nowSec: 1_800_000_000,
    manifestVerified: true,
    saltValid: true,
    isPaying: false,
  });
  assert.equal(active.isClosedDrop, false);
  assert.equal(active.canPay, true);
  assert.equal(active.canCopyInvoice, true);
  assert.equal(active.showPayMessages, true);
  assert.equal(active.payCtaLabel, "Pay with Demo Buyer Wallet");

  for (const status of ["Cancelled", "Expired"] as const) {
    const closed = resolveHoldInvoiceControls({
      status,
      expiresAt: 1_800_000_100,
      nowSec: 1_800_000_000,
      manifestVerified: true,
      saltValid: true,
      isPaying: true,
    });
    assert.equal(closed.isClosedDrop, true);
    assert.equal(closed.canPay, false);
    assert.equal(closed.canCopyInvoice, false);
    assert.equal(closed.showPayMessages, false);
    assert.equal(
      closed.payCtaLabel,
      status === "Cancelled" ? "Drop cancelled" : "Hold Invoice expired"
    );
  }

  const heldPastExpiry = resolveHoldInvoiceControls({
    status: "Held",
    expiresAt: 1_800_000_000,
    nowSec: 1_800_000_010,
    manifestVerified: true,
    saltValid: true,
    isPaying: false,
  });
  assert.equal(heldPastExpiry.isLocallyExpired, false);
  assert.equal(heldPastExpiry.isClosedDrop, false);
  assert.equal(heldPastExpiry.canPay, false);
  assert.equal(heldPastExpiry.canCopyInvoice, true);
  assert.equal(heldPastExpiry.payCtaLabel, "Payment locked in flight");

  const unverifiedControls = resolveHoldInvoiceControls({
    status: "Pending",
    expiresAt: 1_800_000_100,
    nowSec: 1_800_000_000,
    manifestVerified: false,
    saltValid: true,
    isPaying: false,
  });
  assert.equal(unverifiedControls.canPay, false);
  assert.equal(unverifiedControls.canCopyInvoice, false);
  assert.equal(unverifiedControls.showPayMessages, false);

  const missingSaltControls = resolveHoldInvoiceControls({
    status: "Pending",
    expiresAt: 1_800_000_100,
    nowSec: 1_800_000_000,
    manifestVerified: true,
    saltValid: false,
    isPaying: false,
  });
  assert.equal(missingSaltControls.canPay, false);
  assert.equal(missingSaltControls.canCopyInvoice, true);

  const locallyExpired = resolveHoldInvoiceControls({
    status: "Pending",
    expiresAt: 1_800_000_000,
    nowSec: 1_800_000_000,
    manifestVerified: true,
    saltValid: true,
    isPaying: true,
  });
  assert.equal(locallyExpired.isLocallyExpired, true);
  assert.equal(locallyExpired.isClosedDrop, true);
  assert.equal(locallyExpired.canPay, false);
  assert.equal(locallyExpired.canCopyInvoice, false);
  assert.equal(locallyExpired.showPayMessages, false);
  assert.equal(locallyExpired.payCtaLabel, "Hold Invoice expired");
});

test("isMonotonicDropRegression preserves Pending -> Held -> Cancelled/Expired and blocks stale regressions", () => {
  const pending = makeBaseDrop({ status: "Pending" });
  const held = makeBaseDrop({ status: "Held" });
  const cancelled = makeBaseDrop({ status: "Cancelled" });
  const expired = makeBaseDrop({ status: "Expired" });

  assert.equal(isMonotonicDropRegression(null, "Pending"), false);
  assert.equal(isMonotonicDropRegression(pending, "Held"), false);
  assert.equal(isMonotonicDropRegression(held, "Cancelled"), false);
  assert.equal(isMonotonicDropRegression(held, "Expired"), false);
  assert.equal(isMonotonicDropRegression(held, "Pending"), true);
  assert.equal(isMonotonicDropRegression(expired, "Held"), true);
  assert.equal(isMonotonicDropRegression(cancelled, "Held"), true);
  assert.equal(isMonotonicDropRegression(cancelled, "Expired"), true);
  assert.equal(isMonotonicDropRegression(expired, "Pending"), true);
  assert.equal(
    isMonotonicDropRegression(
      expired,
      "Pending",
      makeBaseDrop({ status: "Pending", expires_at: 1_799_999_990 })
    ),
    true
  );
  assert.equal(
    isMonotonicDropRegression(
      expired,
      "Pending",
      makeBaseDrop({ status: "Pending", expires_at: 1_800_086_400 })
    ),
    false
  );
  assert.equal(
    isMonotonicDropRegression(
      expired,
      "Pending",
      makeBaseDrop({ status: "Pending", hold_invoice: "fibt1hold_reissued" })
    ),
    false
  );
});
