import test from "node:test";
import assert from "node:assert/strict";
import { KagiDropApiError, type PublicDropMetadataDto } from "./api-client.ts";
import {
  applyPublicDropToSellerSession,
  applyReissueToSellerSession,
  canSellerCancelDrop,
  canSellerReissueDrop,
  getSellerHeaderTitle,
  isAbortError,
  mapCancelDropError,
  mapReissueDropError,
  resolveSellerCanReissue,
  resolveSellerStepState,
  shouldApplySellerSseUpdate,
} from "./seller-confirmation.ts";
import type { SellerDropSessionRecord } from "./seller-session.ts";

const BASE_RECORD: SellerDropSessionRecord = {
  drop_id: "kd_01JE0ABC1234567890XYZ123",
  hold_invoice: "fibt1oldholdinvoice",
  seller_token: "seller-secret-token-32bytes",
  salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
  expires_at: 1_800_000_000,
  status: "Pending",
  net_udt_base: "150000000",
  fee_base: "2250000",
  buyer_total_base: "152250000",
  manifest: {
    version: "1.0",
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    file_type: "png",
    filename: "hero.png",
    plaintext_size_bytes: 1024,
    plaintext_sha256: "a".repeat(64),
    ciphertext_sha256: "b".repeat(64),
    preview_sha256: "c".repeat(64),
    payment_hash: "d".repeat(64),
    hash_algorithm: "sha256",
    udt_amount: "150000000",
    expiry_unix: 1_800_000_000,
    zip_entries_count: 0,
    zip_entries: [],
    worker_pubkey_ed25519: "e".repeat(64),
    worker_signature: "f".repeat(128),
  },
};

test("canSellerCancelDrop and canSellerReissueDrop enforce status, token, busy, and 404 guards", () => {
  assert.equal(
    canSellerCancelDrop({
      status: "Pending",
      sellerToken: "tok_123",
      actionBusy: false,
      notFoundNotice: false,
    }),
    true
  );

  for (const status of ["Held", "Settled", "Cancelled", "Expired"] as const) {
    assert.equal(
      canSellerCancelDrop({
        status,
        sellerToken: "tok_123",
        actionBusy: false,
        notFoundNotice: false,
      }),
      false
    );
  }

  assert.equal(
    canSellerCancelDrop({
      status: "Pending",
      sellerToken: "   ",
      actionBusy: false,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerCancelDrop({
      status: "Pending",
      sellerToken: "tok_123",
      actionBusy: true,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerCancelDrop({
      status: "Pending",
      sellerToken: "tok_123",
      actionBusy: false,
      notFoundNotice: true,
    }),
    false
  );

  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "tok_123",
      canReissue: true,
      actionBusy: false,
      notFoundNotice: false,
    }),
    true
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "tok_123",
      canReissue: false,
      actionBusy: false,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "",
      canReissue: true,
      actionBusy: false,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Pending",
      sellerToken: "tok_123",
      canReissue: true,
      actionBusy: false,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "   ",
      canReissue: true,
      actionBusy: false,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "tok_123",
      canReissue: true,
      actionBusy: true,
      notFoundNotice: false,
    }),
    false
  );
  assert.equal(
    canSellerReissueDrop({
      status: "Expired",
      sellerToken: "tok_123",
      canReissue: true,
      actionBusy: false,
      notFoundNotice: true,
    }),
    false
  );
});

test("applyPublicDropToSellerSession and applyReissueToSellerSession preserve #s and seller_token", () => {
  const publicDto: PublicDropMetadataDto = {
    drop_id: BASE_RECORD.drop_id,
    status: "Held",
    is_demo: false,
    hold_invoice: "fibt1synced",
    preview_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/preview",
    ciphertext_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/ciphertext",
    net_udt_base: BASE_RECORD.net_udt_base,
    fee_base: BASE_RECORD.fee_base,
    buyer_total_base: BASE_RECORD.buyer_total_base,
    expires_at: 1_800_000_500,
    can_reissue: false,
    settled_preimage_hex: null,
    manifest: { ...BASE_RECORD.manifest, expiry_unix: 1_800_000_500 },
  };

  const synced = applyPublicDropToSellerSession(BASE_RECORD, publicDto);
  assert.equal(synced.status, "Held");
  assert.equal(synced.hold_invoice, "fibt1synced");
  assert.equal(synced.expires_at, 1_800_000_500);
  assert.equal(synced.seller_token, BASE_RECORD.seller_token);
  assert.equal(synced.salt_b64url, BASE_RECORD.salt_b64url);

  const reissued = applyReissueToSellerSession(
    { ...BASE_RECORD, status: "Expired" },
    {
      hold_invoice: "fibt1reissued",
      expires_at: 1_800_086_400,
      manifest: { ...BASE_RECORD.manifest, expiry_unix: 1_800_086_400 },
    }
  );
  assert.equal(reissued.status, "Pending");
  assert.equal(reissued.hold_invoice, "fibt1reissued");
  assert.equal(reissued.expires_at, 1_800_086_400);
  assert.equal(reissued.manifest.expiry_unix, 1_800_086_400);
  assert.equal(reissued.seller_token, BASE_RECORD.seller_token);
  assert.equal(reissued.salt_b64url, BASE_RECORD.salt_b64url);
});

test("mapCancelDropError and mapReissueDropError handle 401/403/404/409/501 and AbortError", () => {
  assert.deepEqual(
    mapCancelDropError(new KagiDropApiError(409, "STATE_CONFLICT", "Drop is Held")),
    {
      kind: "conflict",
      shouldReconcile: true,
      notFound: false,
      message: "Drop state changed before cancel could run. Check the live status rail.",
    }
  );
  assert.deepEqual(
    mapCancelDropError(new KagiDropApiError(403, "FORBIDDEN", "Token mismatch")),
    {
      kind: "auth",
      shouldReconcile: false,
      notFound: false,
      message: "Token mismatch",
    }
  );
  assert.deepEqual(
    mapCancelDropError(new KagiDropApiError(401, "UNAUTHORIZED", "Missing token")),
    {
      kind: "auth",
      shouldReconcile: false,
      notFound: false,
      message: "Missing token",
    }
  );
  assert.deepEqual(
    mapCancelDropError(new KagiDropApiError(404, "NOT_FOUND", "Purged")),
    {
      kind: "not_found",
      shouldReconcile: false,
      notFound: true,
      message: null,
    }
  );

  assert.deepEqual(
    mapReissueDropError(new KagiDropApiError(501, "NOT_IMPLEMENTED", "Disabled")),
    {
      kind: "fallback_recreate",
      shouldReconcile: false,
      disableReissue: true,
      notFound: false,
      message: "Disabled",
    }
  );
  assert.deepEqual(
    mapReissueDropError(new KagiDropApiError(409, "STATE_CONFLICT", "Missing K")),
    {
      kind: "fallback_recreate",
      shouldReconcile: true,
      disableReissue: true,
      notFound: false,
      message: "Missing K",
    }
  );
  assert.deepEqual(
    mapReissueDropError(new KagiDropApiError(404, "NOT_FOUND", "Purged")),
    {
      kind: "not_found",
      shouldReconcile: false,
      disableReissue: true,
      notFound: true,
      message: null,
    }
  );

  assert.equal(isAbortError(new DOMException("Aborted", "AbortError")), true);
  assert.equal(isAbortError(new Error("Other")), false);

  assert.deepEqual(
    mapCancelDropError(
      new KagiDropApiError(
        502,
        "FIBER_RPC_ERROR",
        "Upstream error. Your #s delivery link and drop state are preserved — retry shortly."
      )
    ),
    {
      kind: "error",
      shouldReconcile: false,
      notFound: false,
      message: "Upstream error. Your #s delivery link and drop state are preserved — retry shortly.",
    }
  );
  assert.deepEqual(mapCancelDropError(new Error("Network down")), {
    kind: "error",
    shouldReconcile: false,
    notFound: false,
    message: "Unable to cancel Atomic Drop right now",
  });
  assert.deepEqual(
    mapReissueDropError(
      new KagiDropApiError(
        502,
        "FIBER_RPC_ERROR",
        "Upstream error. Your #s delivery link and drop state are preserved — retry shortly."
      )
    ),
    {
      kind: "error",
      shouldReconcile: false,
      disableReissue: false,
      notFound: false,
      message: "Upstream error. Your #s delivery link and drop state are preserved — retry shortly.",
    }
  );
  assert.deepEqual(mapReissueDropError(new Error("Network down")), {
    kind: "error",
    shouldReconcile: false,
    disableReissue: false,
    notFound: false,
    message: "Unable to regenerate Hold Invoice right now",
  });
});

test("canSellerCancelDrop locks when locally expired, and Seller helpers fail closed & guard SSE monotonicity", () => {
  assert.equal(
    canSellerCancelDrop({
      status: "Pending",
      sellerToken: "tok_123",
      actionBusy: false,
      notFoundNotice: false,
      isLocallyExpired: true,
    }),
    false
  );

  // Fail closed when status is Expired until perDropCanReissue confirms true.
  assert.equal(resolveSellerCanReissue("Expired", null, true), false);
  assert.equal(resolveSellerCanReissue("Expired", false, true), false);
  assert.equal(resolveSellerCanReissue("Expired", true, false), true);
  assert.equal(resolveSellerCanReissue("Pending", null, true), true);

  assert.equal(getSellerHeaderTitle("Pending"), "Atomic Drop ready to share");
  assert.equal(getSellerHeaderTitle("Held"), "Payment locked in flight");
  assert.equal(getSellerHeaderTitle("Settled"), "Atomic Drop settled");
  assert.equal(getSellerHeaderTitle("Cancelled"), "Atomic Drop cancelled");
  assert.equal(getSellerHeaderTitle("Expired"), "Hold Invoice expired");

  assert.equal(
    resolveSellerStepState({ status: "Cancelled", stepStatus: "Pending", wasHeld: true }),
    "done"
  );
  assert.equal(
    resolveSellerStepState({ status: "Cancelled", stepStatus: "Held", wasHeld: true }),
    "closed"
  );
  assert.equal(
    resolveSellerStepState({ status: "Expired", stepStatus: "Pending", wasHeld: false }),
    "closed"
  );

  const pendingRec = { ...BASE_RECORD, status: "Pending" as const };
  const heldRec = { ...BASE_RECORD, status: "Held" as const };
  const settledRec = { ...BASE_RECORD, status: "Settled" as const };
  const expiredRec = { ...BASE_RECORD, status: "Expired" as const };

  const baseDto: PublicDropMetadataDto = {
    drop_id: BASE_RECORD.drop_id,
    status: "Pending",
    is_demo: false,
    hold_invoice: BASE_RECORD.hold_invoice,
    preview_url: "/api/drops/x/preview",
    ciphertext_url: "/api/drops/x/ciphertext",
    net_udt_base: BASE_RECORD.net_udt_base,
    fee_base: BASE_RECORD.fee_base,
    buyer_total_base: BASE_RECORD.buyer_total_base,
    expires_at: BASE_RECORD.expires_at,
    can_reissue: true,
    settled_preimage_hex: null,
    manifest: BASE_RECORD.manifest,
  };

  assert.equal(shouldApplySellerSseUpdate(settledRec, "Cancelled"), false);
  assert.equal(shouldApplySellerSseUpdate(heldRec, "Pending"), false);
  assert.equal(shouldApplySellerSseUpdate(pendingRec, "Held"), true);
  assert.equal(shouldApplySellerSseUpdate(expiredRec, "Pending"), false);
  assert.equal(
    shouldApplySellerSseUpdate(expiredRec, "Pending", {
      ...baseDto,
      expires_at: BASE_RECORD.expires_at - 10,
    }),
    false
  );
  assert.equal(
    shouldApplySellerSseUpdate(expiredRec, "Pending", {
      ...baseDto,
      expires_at: BASE_RECORD.expires_at + 86_400,
      hold_invoice: "fibt1reissued",
    }),
    true
  );
});
