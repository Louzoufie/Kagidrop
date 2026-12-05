import test from "node:test";
import assert from "node:assert/strict";
import {
  cancelAtomicDrop,
  createAtomicDrop,
  fetchDropStatus,
  fetchPublicConfig,
  reissueAtomicDrop,
  SellerApiError,
} from "./api-client.ts";

test("fetchPublicConfig requests /api/config with cache no-store and validates payload", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const cfg = await fetchPublicConfig(async (input, init) => {
    capturedUrl = String(input);
    capturedInit = init;
    return new Response(
      JSON.stringify({
        max_upload_bytes: 52_428_800,
        rebalancer_mode: "manual",
        can_reissue_enabled: false,
        network_currency: "Fibt",
      }),
      { status: 200, headers: { "Content-Type": "application/json" } }
    );
  });

  assert.equal(capturedUrl, "/api/config");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(cfg.max_upload_bytes, 52_428_800);
  assert.equal(cfg.rebalancer_mode, "manual");
  assert.equal(cfg.can_reissue_enabled, false);
  assert.equal(cfg.network_currency, "Fibt");

  // Reject malformed config JSON missing finite positive max_upload_bytes
  await assert.rejects(
    () =>
      fetchPublicConfig(async () =>
        new Response(JSON.stringify({ max_upload_bytes: 0 }), { status: 200 })
      ),
    (err: unknown) => err instanceof SellerApiError && err.code === "INVALID_CONFIG"
  );

  assert.equal(
    (await assert.rejects(() =>
      fetchPublicConfig(async () =>
        new Response(
          JSON.stringify({
            max_upload_bytes: 52_428_800.5,
            rebalancer_mode: "auto",
            can_reissue_enabled: false,
            network_currency: "Fibt",
          }),
          { status: 200 }
        )
      )
    )) ?? undefined,
    undefined
  );

  await assert.rejects(
    () => fetchPublicConfig(async () => new Response("Service Down", { status: 503, headers: { "Retry-After": "4" } })),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 503 &&
      err.retryAfterSecs === 4 &&
      err.message.includes("Retry after 4 seconds.")
  );
});

test("createAtomicDrop posts multipart form data and maps 400/413/422/429/502/503 errors cleanly", async () => {
  const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "hero.png", {
    type: "image/png",
  });

  let capturedForm: FormData | undefined;
  const created = await createAtomicDrop({
    file,
    netUdtBase: 150_000_000n,
    maxUploadBytes: 52_428_800,
    fetchImpl: async (_url, init) => {
      capturedForm = init?.body as FormData;
      return new Response(
        JSON.stringify({
          drop_id: "kd_01JE0ABC1234567890XYZ123",
          hold_invoice: "fib1example",
          seller_token: "token123",
          salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
          expires_at: 1_800_000_000,
          manifest: {
            version: "1.0",
            drop_id: "kd_01JE0ABC1234567890XYZ123",
            file_type: "png",
            filename: "hero.png",
            plaintext_size_bytes: 4,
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
        }),
        { status: 201 }
      );
    },
  });

  assert.equal(capturedForm?.get("net_udt_base"), "150000000");
  assert.equal((capturedForm?.get("file") as File | null)?.name, "hero.png");
  assert.equal(created.drop_id, "kd_01JE0ABC1234567890XYZ123");

  // 413 non-JSON reverse-proxy response still cites accepted types & active byte cap
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        maxUploadBytes: 52_428_800,
        fetchImpl: async () => new Response("Request Entity Too Large", { status: 413 }),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 413 &&
      err.message.includes("50 MB") &&
      err.message.includes("PNG, JPEG, WebP, ZIP")
  );

  // 429 Retry-After mapping and message text
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "WORKER_BUSY",
                message: "Attestation worker slot is busy; retry shortly",
                retry_after_secs: 5,
              },
            }),
            { status: 429, headers: { "Retry-After": "5" } }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 429 &&
      err.code === "WORKER_BUSY" &&
      err.retryAfterSecs === 5 &&
      err.message.includes("Retry after 5 seconds.")
  );

  // 503 header-only Retry-After
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response("Service Unavailable", {
            status: 503,
            headers: { "Retry-After": "7" },
          }),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 503 &&
      err.retryAfterSecs === 7 &&
      err.message.includes("Retry after 7 seconds.")
  );

  // 502 preserves upstream error identity without blaming form input
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "FIBER_RPC_ERROR",
                message: "Upstream Fiber node RPC error",
              },
            }),
            { status: 502 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 502 &&
      err.code === "FIBER_RPC_ERROR" &&
      err.message.includes("FIBER_RPC_ERROR") &&
      !err.message.includes("Check your form inputs")
  );

  // 422 Anti-bomb mapping
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "ANTI_BOMB_REJECTED",
                message: "ZIP archive exceeds 500 MB uncompressed limit",
              },
            }),
            { status: 422 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 422 &&
      err.code === "ANTI_BOMB_REJECTED" &&
      err.message.includes("500 MB")
  );

  // 400 invalid price
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "INVALID_UDT_PRICE",
                message: "Price out of bounds",
              },
            }),
            { status: 400 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 400 &&
      err.code === "INVALID_UDT_PRICE"
  );
});

test("cancelAtomicDrop and reissueAtomicDrop attach X-Seller-Token header and propagate API errors", async () => {
  let cancelHeader = "";
  const cancelRes = await cancelAtomicDrop({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    sellerToken: "tok_abc",
    fetchImpl: async (_url, init) => {
      cancelHeader = new Headers(init?.headers).get("X-Seller-Token") ?? "";
      return new Response(JSON.stringify({ status: "Cancelled" }), { status: 200 });
    },
  });
  assert.equal(cancelHeader, "tok_abc");
  assert.equal(cancelRes.status, "Cancelled");

  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ error: { code: "STATE_CONFLICT", message: "Drop is already Held" } }),
            { status: 409 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError && err.status === 409 && err.code === "STATE_CONFLICT"
  );

  let reissueHeader = "";
  const reissueRes = await reissueAtomicDrop({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    sellerToken: "tok_abc",
    fetchImpl: async (_url, init) => {
      reissueHeader = new Headers(init?.headers).get("X-Seller-Token") ?? "";
      return new Response(
        JSON.stringify({
          hold_invoice: "fib1reissued",
          expires_at: 1_800_086_400,
          manifest: {
            version: "1.0",
            drop_id: "kd_01JE0ABC1234567890XYZ123",
            file_type: "png",
            filename: "hero.png",
            plaintext_size_bytes: 4,
            plaintext_sha256: "a".repeat(64),
            ciphertext_sha256: "b".repeat(64),
            preview_sha256: "c".repeat(64),
            payment_hash: "d".repeat(64),
            hash_algorithm: "sha256",
            udt_amount: "150000000",
            expiry_unix: 1_800_086_400,
            zip_entries_count: 0,
            zip_entries: [],
            worker_pubkey_ed25519: "e".repeat(64),
            worker_signature: "f".repeat(128),
          },
        }),
        { status: 200 }
      );
    },
  });
  assert.equal(reissueHeader, "tok_abc");
  assert.equal(reissueRes.hold_invoice, "fib1reissued");

  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ error: { code: "NOT_IMPLEMENTED", message: "Reissue disabled" } }),
            { status: 501 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError && err.status === 501 && err.code === "NOT_IMPLEMENTED"
  );
});

test("api-client validates cleanName override, JSON 413 messages, malformed responses, and fetchDropStatus", async () => {
  const file = new File([new Uint8Array([0x89, 0x50, 0x4e, 0x47])], "raw..weird.png", {
    type: "image/png",
  });

  let capturedForm: FormData | undefined;
  let receivedSignal: AbortSignal | undefined;
  await createAtomicDrop({
    file,
    cleanName: "clean-hero.png",
    netUdtBase: 150_000_000n,
    fetchImpl: async (_url, init) => {
      capturedForm = init?.body as FormData;
      receivedSignal = init?.signal ?? undefined;
      return new Response(
        JSON.stringify({
          drop_id: "kd_01JE0ABC1234567890XYZ123",
          hold_invoice: "fib1example",
          seller_token: "token123",
          salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
          expires_at: 1_800_000_000,
          manifest: {
            drop_id: "kd_01JE0ABC1234567890XYZ123",
            filename: "clean-hero.png",
          },
        }),
        { status: 201 }
      );
    },
  });
  assert.equal((capturedForm?.get("file") as File | null)?.name, "clean-hero.png");
  assert.ok(receivedSignal instanceof AbortSignal);

  // JSON 413 from backend preserves backend error.message
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        maxUploadBytes: 52_428_800,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "PAYLOAD_TOO_LARGE",
                message: "Uploaded file exceeds server 250 MB cap",
              },
            }),
            { status: 413 }
          ),
      }),
    (err: unknown) =>
      err instanceof SellerApiError &&
      err.status === 413 &&
      err.message === "Uploaded file exceeds server 250 MB cap"
  );

  // Malformed 201 (bad salt_b64url) throws INVALID_RESPONSE
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              drop_id: "kd_01JE0ABC1234567890XYZ123",
              hold_invoice: "fib1example",
              seller_token: "token123",
              salt_b64url: "short-salt",
              expires_at: 1_800_000_000,
              manifest: { drop_id: "kd_01JE0ABC1234567890XYZ123", filename: "clean-hero.png" },
            }),
            { status: 201 }
          ),
      }),
    (err: unknown) => err instanceof SellerApiError && err.code === "INVALID_RESPONSE"
  );

  // Malformed /cancel & /reissue payloads throw INVALID_RESPONSE
  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () => new Response(JSON.stringify({ status: "Bogus" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof SellerApiError && err.code === "INVALID_RESPONSE"
  );
  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () => new Response(JSON.stringify({ hold_invoice: "" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof SellerApiError && err.code === "INVALID_RESPONSE"
  );

  // fetchDropStatus validates status and propagates 404
  const st = await fetchDropStatus({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    fetchImpl: async (url) => {
      assert.equal(url, "/api/drops/kd_01JE0ABC1234567890XYZ123/status");
      return new Response(JSON.stringify({ status: "Held" }), { status: 200 });
    },
  });
  assert.equal(st.status, "Held");

  await assert.rejects(
    () =>
      fetchDropStatus({
        dropId: "kd_missing",
        fetchImpl: async () =>
          new Response(JSON.stringify({ error: { code: "NOT_FOUND", message: "Drop not found" } }), {
            status: 404,
          }),
      }),
    (err: unknown) => err instanceof SellerApiError && err.status === 404 && err.code === "NOT_FOUND"
  );

  await assert.rejects(
    () =>
      fetchDropStatus({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () => new Response(JSON.stringify({ status: "BadState" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof SellerApiError && err.code === "INVALID_RESPONSE"
  );
});
