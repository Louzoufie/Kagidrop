import test from "node:test";
import assert from "node:assert/strict";
import {
  cancelAtomicDrop,
  createAtomicDrop,
  fetchDashboardTelemetry,
  fetchDemoDrops,
  fetchPublicConfig,
  fetchPublicDrop,
  isSafeDropResourceUrl,
  KagiDropApiError,
  reissueAtomicDrop,
  resetDemoChannels,
  triggerDemoPay,
  triggerDemoTimeout,
  validateDemoDropsResponse,
  validateDemoTimeoutResponse,
  validateResetChannelsResponse,
  validateTelemetrySnapshot,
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
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_CONFIG"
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
      err instanceof KagiDropApiError &&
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
          hold_invoice: "fibt1example",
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError &&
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
      err instanceof KagiDropApiError && err.status === 409 && err.code === "STATE_CONFLICT"
  );

  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ error: { code: "FIBER_RPC_ERROR", message: "Seller RPC timeout" } }),
            { status: 502 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "FIBER_RPC_ERROR" &&
      err.message.includes("Your #s delivery link and drop state are preserved")
  );

  let reissueHeader = "";
  const validManifest = {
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
  };
  const reissueRes = await reissueAtomicDrop({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    sellerToken: "tok_abc",
    fetchImpl: async (_url, init) => {
      reissueHeader = new Headers(init?.headers).get("X-Seller-Token") ?? "";
      return new Response(
        JSON.stringify({
          hold_invoice: "fibt1reissued",
          expires_at: 1_800_086_400,
          manifest: validManifest,
        }),
        { status: 200 }
      );
    },
  });
  assert.equal(reissueHeader, "tok_abc");
  assert.equal(reissueRes.hold_invoice, "fibt1reissued");

  for (const [status, code] of [
    [401, "UNAUTHORIZED"],
    [403, "FORBIDDEN"],
    [409, "REISSUE_UNAVAILABLE"],
    [501, "NOT_IMPLEMENTED"],
  ] as const) {
    await assert.rejects(
      () =>
        reissueAtomicDrop({
          dropId: "kd_01JE0ABC1234567890XYZ123",
          sellerToken: "tok_abc",
          fetchImpl: async () =>
            new Response(
              JSON.stringify({ error: { code, message: `Error ${status}` } }),
              { status }
            ),
        }),
      (err: unknown) => err instanceof KagiDropApiError && err.status === status && err.code === code
    );
  }

  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ error: { code: "FIBER_RPC_ERROR", message: "Reissue RPC timeout" } }),
            { status: 502 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "FIBER_RPC_ERROR" &&
      err.message.includes("Your #s delivery link and drop state are preserved")
  );

  for (const badPayload of [
    { hold_invoice: "   ", expires_at: 1_800_086_400, manifest: validManifest },
    { hold_invoice: "fibt1ok", expires_at: 0, manifest: { ...validManifest, expiry_unix: 0 } },
    { hold_invoice: "fibt1ok", expires_at: 1_800_086_400, manifest: { ...validManifest, expiry_unix: 1_800_000_000 } },
  ]) {
    await assert.rejects(
      () =>
        reissueAtomicDrop({
          dropId: "kd_01JE0ABC1234567890XYZ123",
          sellerToken: "tok_abc",
          fetchImpl: async () => new Response(JSON.stringify(badPayload), { status: 200 }),
        }),
      (err: unknown) =>
        err instanceof KagiDropApiError && err.status === 502 && err.code === "INVALID_RESPONSE"
    );
  }
});

test("api-client validates cleanName override, JSON 413 messages, and malformed 201/[AQgw] salt responses", async () => {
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
          hold_invoice: "fibt1example",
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
      err instanceof KagiDropApiError &&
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
              hold_invoice: "fibt1example",
              seller_token: "token123",
              salt_b64url: "short-salt",
              expires_at: 1_800_000_000,
              manifest: { drop_id: "kd_01JE0ABC1234567890XYZ123", filename: "clean-hero.png" },
            }),
            { status: 201 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  // Malformed or non-Cancelled /cancel & /reissue payloads throw INVALID_RESPONSE
  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () => new Response(JSON.stringify({ status: "Bogus" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );
  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () => new Response(JSON.stringify({ status: "Pending" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );
  await assert.rejects(
    () =>
      createAtomicDrop({
        file,
        netUdtBase: 150_000_000n,
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              drop_id: "kd_01JE0ABC1234567890XYZ123",
              hold_invoice: "fibt1example",
              seller_token: "token123",
              salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAB",
              expires_at: 1_800_000_000,
              manifest: { drop_id: "kd_01JE0ABC1234567890XYZ123", filename: "clean-hero.png" },
            }),
            { status: 201 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () => new Response(JSON.stringify({ hold_invoice: "" }), { status: 200 }),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  // /reissue rejects mismatched manifest.expiry_unix !== expires_at or incomplete manifest shape
  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              hold_invoice: "fibt1reissued",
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
                expiry_unix: 1_800_000_000,
                zip_entries_count: 0,
                zip_entries: [],
                worker_pubkey_ed25519: "e".repeat(64),
                worker_signature: "f".repeat(128),
              },
            }),
            { status: 200 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  // cancelAtomicDrop and reissueAtomicDrop propagate 401/403 and forward AbortSignal
  for (const status of [401, 403]) {
    await assert.rejects(
      () =>
        cancelAtomicDrop({
          dropId: "kd_01JE0ABC1234567890XYZ123",
          sellerToken: "tok_bad",
          fetchImpl: async () =>
            new Response(
              JSON.stringify({ error: { code: status === 401 ? "UNAUTHORIZED" : "FORBIDDEN", message: "Denied" } }),
              { status }
            ),
        }),
      (err: unknown) => err instanceof KagiDropApiError && err.status === status
    );
  }

  const cancelAbort = new AbortController();
  cancelAbort.abort();
  await assert.rejects(
    () =>
      cancelAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        signal: cancelAbort.signal,
        fetchImpl: async (_url, init) => {
          assert.equal(init?.signal?.aborted, true);
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );

  const reissueAbort = new AbortController();
  reissueAbort.abort();
  await assert.rejects(
    () =>
      reissueAtomicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        sellerToken: "tok_abc",
        signal: reissueAbort.signal,
        fetchImpl: async (_url, init) => {
          assert.equal(init?.signal?.aborted, true);
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );
});

test("fetchPublicDrop requests GET /api/drops/:id with no-store, validates payload, and preserves 404/503", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const publicDrop = await fetchPublicDrop({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    fetchImpl: async (url, init) => {
      capturedUrl = String(url);
      capturedInit = init;
      return new Response(
        JSON.stringify({
          drop_id: "kd_01JE0ABC1234567890XYZ123",
          status: "Pending",
          is_demo: true,
          hold_invoice: "fibt1q8x7k2example",
          preview_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/preview",
          ciphertext_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/ciphertext",
          net_udt_base: "150000000",
          fee_base: "2250000",
          buyer_total_base: "152250000",
          expires_at: 1_800_000_000,
          can_reissue: false,
          settled_preimage_hex: null,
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
        }),
        { status: 200 }
      );
    },
  });

  assert.equal(capturedUrl, "/api/drops/kd_01JE0ABC1234567890XYZ123");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(publicDrop.status, "Pending");
  assert.equal(publicDrop.is_demo, true);
  assert.equal(publicDrop.buyer_total_base, "152250000");

  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_missing",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: { code: "NOT_FOUND", message: "Drop not found" },
            }),
            { status: 404 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.status === 404 && err.code === "NOT_FOUND"
  );

  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "SERVICE_UNAVAILABLE",
                message: "Database busy",
                retry_after_secs: 5,
              },
            }),
            { status: 503, headers: { "Retry-After": "5" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 503 &&
      err.retryAfterSecs === 5
  );

  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              drop_id: "kd_01JE0ABC1234567890XYZ123",
              status: "Pending",
              net_udt_base: "not-digits",
            }),
            { status: 200 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  // Settled ZIP drop with revealed preimage and populated zip_entries passes strict DTO validation
  const settledZip = await fetchPublicDrop({
    dropId: "kd_01JE0ABC1234567890ZIP999",
    fetchImpl: async () =>
      new Response(
        JSON.stringify({
          drop_id: "kd_01JE0ABC1234567890ZIP999",
          status: "Settled",
          is_demo: false,
          hold_invoice: "fibt1settledinvoice",
          preview_url: "https://cdn.kagidrop.example/previews/kd_01JE0ABC1234567890ZIP999.png",
          ciphertext_url: "/api/drops/kd_01JE0ABC1234567890ZIP999/ciphertext",
          net_udt_base: "150000000",
          fee_base: "2250000",
          buyer_total_base: "152250000",
          expires_at: 1_800_000_000,
          can_reissue: false,
          settled_preimage_hex: "9".repeat(64),
          manifest: {
            version: "1.0",
            drop_id: "kd_01JE0ABC1234567890ZIP999",
            file_type: "zip",
            filename: "kit.zip",
            plaintext_size_bytes: 4096,
            plaintext_sha256: "a".repeat(64),
            ciphertext_sha256: "b".repeat(64),
            preview_sha256: "c".repeat(64),
            payment_hash: "d".repeat(64),
            hash_algorithm: "sha256",
            udt_amount: "150000000",
            expiry_unix: 1_800_000_000,
            zip_entries_count: 1,
            zip_entries: [
              { path: "assets/banner.png", size_bytes: 2048, sha256: "1".repeat(64) },
            ],
            worker_pubkey_ed25519: "e".repeat(64),
            worker_signature: "f".repeat(128),
          },
        }),
        { status: 200 }
      ),
  });
  assert.equal(settledZip.status, "Settled");
  assert.equal(settledZip.settled_preimage_hex, "9".repeat(64));
  assert.equal(settledZip.manifest.zip_entries.length, 1);

  const validBasePayload = {
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    status: "Pending",
    is_demo: true,
    hold_invoice: "fibt1q8x7k2example",
    preview_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/preview",
    ciphertext_url: "/api/drops/kd_01JE0ABC1234567890XYZ123/ciphertext",
    net_udt_base: "150000000",
    fee_base: "2250000",
    buyer_total_base: "152250000",
    expires_at: 1_800_000_000,
    can_reissue: false,
    settled_preimage_hex: null,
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

  // Rejects mismatched additive pricing, unsafe preview_url schemes, and non-JSON HTML 200 responses
  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ ...validBasePayload, fee_base: "999" }),
            { status: 200 }
          ),
      }),
    (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
  );

  // Accepts loopback http://127.0.0.1 for local MinIO devnet and rejects unsafe schemes / remote cleartext http
  const loopbackDrop = await fetchPublicDrop({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    fetchImpl: async () =>
      new Response(
        JSON.stringify({
          ...validBasePayload,
          preview_url: "http://127.0.0.1:9000/bucket/preview.png",
        }),
        { status: 200 }
      ),
  });
  assert.equal(loopbackDrop.preview_url, "http://127.0.0.1:9000/bucket/preview.png");

  for (const badPreviewUrl of [
    "javascript:alert(1)",
    "http://insecure.example/preview.png",
    "data:image/png;base64,AA==",
    "//evil.example/preview.png",
  ]) {
    await assert.rejects(
      () =>
        fetchPublicDrop({
          dropId: "kd_01JE0ABC1234567890XYZ123",
          fetchImpl: async () =>
            new Response(
              JSON.stringify({ ...validBasePayload, preview_url: badPreviewUrl }),
              { status: 200 }
            ),
        }),
      (err: unknown) => err instanceof KagiDropApiError && err.code === "INVALID_RESPONSE"
    );
  }

  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response("<html><body>Bad Gateway</body></html>", { status: 200 }),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError && err.status === 502 && err.code === "INVALID_RESPONSE"
  );

  // HTTP 502 on Buyer fetchPublicDrop preserves #s link guidance rather than Seller form copy
  await assert.rejects(
    () =>
      fetchPublicDrop({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "FIBER_RPC_ERROR",
                message: "Upstream Fiber node error",
              },
            }),
            { status: 502 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.message.includes("#s decryption link is preserved")
  );
});


test("triggerDemoPay posts POST /api/drops/:id/demo-pay, validates 202 Inflight, and maps 404/409/429/502/503 errors", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const okRes = await triggerDemoPay({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    fetchImpl: async (input, init) => {
      capturedUrl = String(input);
      capturedInit = init;
      return new Response(JSON.stringify({ status: "Inflight" }), {
        status: 202,
        headers: { "Content-Type": "application/json" },
      });
    },
  });

  assert.equal(capturedUrl, "/api/drops/kd_01JE0ABC1234567890XYZ123/demo-pay");
  assert.equal(capturedInit?.method, "POST");
  assert.equal(capturedInit?.body, "{}");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(new Headers(capturedInit?.headers).get("Content-Type"), "application/json");
  assert.equal(okRes.status, "Inflight");

  assert.equal(isSafeDropResourceUrl("/api/drops/kd_123/ciphertext"), true);
  assert.equal(isSafeDropResourceUrl("https://cdn.kagidrop.example/drops/1/ciphertext.bin"), true);
  assert.equal(isSafeDropResourceUrl("javascript:alert(1)"), false);

  // 409 ALREADY_INFLIGHT and STATE_CONFLICT
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "ALREADY_INFLIGHT",
                message: "Payment already in flight",
              },
            }),
            { status: 409 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 409 &&
      err.code === "ALREADY_INFLIGHT"
  );

  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "STATE_CONFLICT",
                message: "Drop is already Held",
              },
            }),
            { status: 409 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 409 &&
      err.code === "STATE_CONFLICT"
  );

  // 429 RATE_LIMITED with Retry-After
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "RATE_LIMITED",
                message: "Too many requests; retry after backoff",
                retry_after_secs: 6,
              },
            }),
            { status: 429, headers: { "Retry-After": "6" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 429 &&
      err.code === "RATE_LIMITED" &&
      err.retryAfterSecs === 6 &&
      err.message.includes("Retry after 6 seconds.")
  );

  // 502 FIBER_RPC_ERROR preserves #s guidance for Buyer
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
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
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "FIBER_RPC_ERROR" &&
      err.message.includes("#s")
  );

  // 503 SERVICE_UNAVAILABLE
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "SERVICE_UNAVAILABLE",
                message: "Service temporarily unavailable; retry shortly",
                retry_after_secs: 5,
              },
            }),
            { status: 503, headers: { "Retry-After": "5" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 503 &&
      err.code === "SERVICE_UNAVAILABLE" &&
      err.retryAfterSecs === 5
  );

  // 404 NOT_FOUND
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_missing",
        fetchImpl: async () =>
          new Response(
            JSON.stringify({ error: { code: "NOT_FOUND", message: "Drop not found" } }),
            { status: 404 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError && err.status === 404 && err.code === "NOT_FOUND"
  );

  // Invalid 202 payload throws 502 INVALID_RESPONSE
  await assert.rejects(
    () =>
      triggerDemoPay({
        dropId: "kd_01JE0ABC1234567890XYZ123",
        fetchImpl: async () => new Response(JSON.stringify({ status: "Pending" }), { status: 202 }),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError && err.status === 502 && err.code === "INVALID_RESPONSE"
  );
});

test("fetchDemoDrops requests /api/demo-drops with cache no-store and validates strict item contracts", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const res = await fetchDemoDrops({
    fetchImpl: async (url, init) => {
      capturedUrl = String(url);
      capturedInit = init;
      return new Response(
        JSON.stringify({
          drops: [
            {
              drop_id: "kd_01JE0ABC1234567890IMG001",
              filename: "Hero_Sculpt_Studio_HD.png",
              file_type: "png",
              plaintext_size_bytes: 32_768,
              net_udt_base: "25000000",
              fee_base: "375000",
              buyer_total_base: "25375000",
              salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
              status: "Pending",
            },
            {
              drop_id: "kd_01JE0ABC1234567890ZIP002",
              filename: "bali-brand-kit-v3.zip",
              file_type: "zip",
              plaintext_size_bytes: 4_096,
              net_udt_base: "45000000",
              fee_base: "675000",
              buyer_total_base: "45675000",
              salt_b64url: "m8Q3nW9yR5sU8pC2xA6dAQ",
              status: "Pending",
            },
          ],
        }),
        { status: 200 }
      );
    },
  });

  assert.equal(capturedUrl, "/api/demo-drops");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(res.drops.length, 2);
  assert.equal(res.drops[0].file_type, "png");
  assert.equal(res.drops[1].file_type, "zip");

  const empty = validateDemoDropsResponse({ drops: [] });
  assert.deepEqual(empty, { drops: [] });

  const validItem = res.drops[0];
  const validItem2 = res.drops[1];
  const oversizedDrops = Array.from({ length: 17 }, (_, i) => ({
    ...validItem,
    drop_id: `kd_01JE0ABC1234567890IMG${String(i).padStart(3, "0")}`,
  }));
  for (const badPayload of [
    null,
    { drops: "not-array" },
    { drops: oversizedDrops },
    { drops: [validItem, { ...validItem2, drop_id: validItem.drop_id }] },
    { drops: [{ ...validItem, drop_id: ` ${validItem.drop_id} ` }] },
    { drops: [{ ...validItem, net_udt_base: "0", fee_base: "0", buyer_total_base: "0" }] },
    { drops: [{ ...validItem, net_udt_base: "999999", fee_base: "15000", buyer_total_base: "1014999" }] },
    {
      drops: [
        {
          ...validItem,
          net_udt_base: "100000000001000000",
          fee_base: "1500000000015000",
          buyer_total_base: "101500000001015000",
        },
      ],
    },
    { drops: [{ ...validItem, status: "Held" }] },
    { drops: [{ ...validItem, file_type: "exe" }] },
    { drops: [{ ...validItem, plaintext_size_bytes: -1 }] },
    { drops: [{ ...validItem, plaintext_size_bytes: 12.5 }] },
    { drops: [{ ...validItem, buyer_total_base: "25000000" }] },
    { drops: [{ ...validItem, salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAB" }] },
    { drops: [{ ...validItem, drop_id: "  " }] },
  ]) {
    assert.throws(
      () => validateDemoDropsResponse(badPayload),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === 502 &&
        err.code === "INVALID_RESPONSE"
    );
  }

  await assert.rejects(
    () =>
      fetchDemoDrops({
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "SERVICE_UNAVAILABLE",
                message: "Demo drops service is not configured",
                retry_after_secs: 5,
              },
            }),
            { status: 503, headers: { "Retry-After": "5" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 503 &&
      err.code === "SERVICE_UNAVAILABLE" &&
      err.retryAfterSecs === 5
  );
});

test("fetchDashboardTelemetry requests GET /api/dashboard/telemetry with cache no-store, validates snapshot, and maps 429/502/503", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const validSnapshotPayload = {
    nodes: [
      {
        name: "Buyer",
        online: true,
        status_label: "Online",
        local_balance_base: "1000000000000",
        remote_balance_base: "1000000000000",
        capacity_base: "2000000000000",
        outbound_percent: 50,
        channel_count: 1,
      },
      {
        name: "KagiDrop_LSP",
        online: true,
        status_label: "Online",
        local_balance_base: "2000000000000",
        remote_balance_base: "2000000000000",
        capacity_base: "4000000000000",
        outbound_percent: 50,
        channel_count: 2,
      },
      {
        name: "Seller",
        online: false,
        status_label: "Offline / Degraded",
        local_balance_base: null,
        remote_balance_base: null,
        capacity_base: null,
        outbound_percent: null,
        channel_count: null,
      },
    ],
    channels: [
      {
        node_name: "Buyer",
        channel_id: "0xchan_buyer_lsp",
        online: true,
        local_balance_base: "1000000000000",
        remote_balance_base: "1000000000000",
        capacity_base: "2000000000000",
      },
      {
        node_name: "KagiDrop_LSP",
        channel_id: "0xchan_buyer_lsp",
        online: true,
        local_balance_base: "1000000000000",
        remote_balance_base: "1000000000000",
        capacity_base: "2000000000000",
      },
      {
        node_name: "KagiDrop_LSP",
        channel_id: "0xchan_lsp_seller",
        online: true,
        local_balance_base: "1000000000000",
        remote_balance_base: "1000000000000",
        capacity_base: "2000000000000",
      },
    ],
    kpis: {
      cumulative_lsp_fees_base: "18450000",
      settled_drops: 12,
      auto_refunds_verified: 3,
    },
    rebalancer_mode: "auto",
    rebalancer_status: "Idle (Healthy)",
    last_rebalance_unix: 1_800_000_000,
    buyer_below_threshold: false,
    threshold_percent: 25,
    target_percent: 60,
    recent_drops: [
      {
        drop_id: "kd_01JE0ABC1234567890DEMO1",
        filename: "bali-brand-kit-v3.zip",
        file_type: "zip",
        is_demo: true,
        status: "Pending",
        net_udt_base: "150000000",
        fee_base: "2250000",
        buyer_total_base: "152250000",
        created_at: 1_800_000_010,
        expires_at: 1_800_086_410,
        updated_at: 1_800_000_010,
      },
    ],
  };

  const snapshot = await fetchDashboardTelemetry({
    fetchImpl: async (input, init) => {
      capturedUrl = String(input);
      capturedInit = init;
      return new Response(JSON.stringify(validSnapshotPayload), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    },
  });

  assert.equal(capturedUrl, "/api/dashboard/telemetry");
  assert.equal(capturedInit?.method, "GET");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(snapshot.nodes.length, 3);
  assert.equal(snapshot.nodes[2].online, false);
  assert.equal(snapshot.nodes[2].local_balance_base, null);
  assert.equal(snapshot.channels.length, 3);
  assert.equal(snapshot.recent_drops.length, 1);

  // Empty recent_drops and null last_rebalance_unix validate cleanly
  const emptyDrops = validateTelemetrySnapshot({
    ...validSnapshotPayload,
    last_rebalance_unix: null,
    rebalancer_mode: "manual",
    recent_drops: [],
  });
  assert.equal(emptyDrops.recent_drops.length, 0);
  assert.equal(emptyDrops.last_rebalance_unix, null);
  assert.equal(emptyDrops.rebalancer_mode, "manual");

  // Reject malformed node, channel, pricing, status, or non-null balances alongside online: false
  for (const badPayload of [
    null,
    [],
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[2],
          local_balance_base: "100",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[2],
          outbound_percent: 0,
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[0],
          outbound_percent: 101,
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[0],
          local_balance_base: "-5",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      channels: [
        {
          node_name: "Seller",
          channel_id: "0xchan_lsp_seller",
          online: false,
          local_balance_base: "0",
          remote_balance_base: null,
          capacity_base: null,
        },
      ],
    },
    {
      ...validSnapshotPayload,
      channels: [
        {
          node_name: "Buyer",
          channel_id: "0xchan_buyer_lsp",
          online: true,
          local_balance_base: "100",
          remote_balance_base: "100",
          capacity_base: "200",
        },
        {
          node_name: "Buyer",
          channel_id: "0xchan_buyer_lsp",
          online: true,
          local_balance_base: "100",
          remote_balance_base: "100",
          capacity_base: "200",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      kpis: { ...validSnapshotPayload.kpis, settled_drops: -1 },
    },
    {
      ...validSnapshotPayload,
      rebalancer_mode: "bogus",
    },
    {
      ...validSnapshotPayload,
      threshold_percent: 105,
    },
    {
      ...validSnapshotPayload,
      recent_drops: [
        {
          ...validSnapshotPayload.recent_drops[0],
          status: "UnknownStatus",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      recent_drops: [
        {
          ...validSnapshotPayload.recent_drops[0],
          file_type: "exe",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      recent_drops: [
        {
          ...validSnapshotPayload.recent_drops[0],
          fee_base: "1",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[0],
          status_label: "Offline / Degraded",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[2],
          status_label: "Online",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        {
          ...validSnapshotPayload.nodes[0],
          name: "Buyer ",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      nodes: [
        validSnapshotPayload.nodes[0],
        validSnapshotPayload.nodes[0],
      ],
    },
    {
      ...validSnapshotPayload,
      recent_drops: [
        {
          ...validSnapshotPayload.recent_drops[0],
          drop_id: "../escape",
        },
      ],
    },
    {
      ...validSnapshotPayload,
      recent_drops: [
        validSnapshotPayload.recent_drops[0],
        validSnapshotPayload.recent_drops[0],
      ],
    },
  ]) {
    assert.throws(
      () => validateTelemetrySnapshot(badPayload),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === 502 &&
        err.code === "INVALID_RESPONSE"
    );
  }

  // 429 Retry-After, 503 Retry-After, and 502 dashboard preserve hint
  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "RATE_LIMITED",
                message: "Telemetry concurrency saturated",
                retry_after_secs: 5,
              },
            }),
            { status: 429, headers: { "Retry-After": "5" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 429 &&
      err.code === "RATE_LIMITED" &&
      err.retryAfterSecs === 5 &&
      err.message.includes("Retry after 5 seconds.")
  );

  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "SERVICE_UNAVAILABLE",
                message: "Telemetry service unavailable",
                retry_after_secs: 7,
              },
            }),
            { status: 503, headers: { "Retry-After": "7" } }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 503 &&
      err.code === "SERVICE_UNAVAILABLE" &&
      err.retryAfterSecs === 7
  );

  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              error: {
                code: "FIBER_RPC_ERROR",
                message: "Upstream Fiber node error",
              },
            }),
            { status: 502 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.message.includes("Live Fiber node telemetry and channel state are preserved")
  );

  // Non-string error code/message & non-finite retry_after_secs fall back safely
  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        fetchImpl: async () =>
          new Response(
            '{"error":{"code":{"nested":1},"message":["bad"],"retry_after_secs":1e400}}',
            { status: 503 }
          ),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 503 &&
      err.code === "HTTP_503" &&
      err.message === "Request failed with status 503." &&
      err.retryAfterSecs === undefined
  );

  // Non-JSON 200 response and AbortSignal forwarding on fetchDashboardTelemetry
  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        fetchImpl: async () => new Response("<html>bad gateway</html>", { status: 200 }),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "INVALID_RESPONSE"
  );

  const telemetryAbort = new AbortController();
  telemetryAbort.abort();
  await assert.rejects(
    () =>
      fetchDashboardTelemetry({
        signal: telemetryAbort.signal,
        fetchImpl: async (_url, init) => {
          assert.equal(init?.signal?.aborted, true);
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );
});

test("triggerDemoTimeout posts POST /api/drops/:id/demo-timeout, validates 202, propagates 403/404/409/429/502/503, and forwards AbortSignal", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const res = await triggerDemoTimeout({
    dropId: "kd_01JE0ABC1234567890DEMO1",
    fetchImpl: async (input, init) => {
      capturedUrl = String(input);
      capturedInit = init;
      return new Response(JSON.stringify({ status: "SimulatingTimeout" }), {
        status: 202,
        headers: { "Content-Type": "application/json" },
      });
    },
  });

  assert.equal(
    capturedUrl,
    "/api/drops/kd_01JE0ABC1234567890DEMO1/demo-timeout"
  );
  assert.equal(capturedInit?.method, "POST");
  assert.equal(capturedInit?.body, "{}");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(
    new Headers(capturedInit?.headers).get("Content-Type"),
    "application/json"
  );
  assert.equal(res.status, "SimulatingTimeout");

  assert.throws(
    () => validateDemoTimeoutResponse({ status: "Pending" }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "INVALID_RESPONSE"
  );

  for (const unsafeDropId of ["", "   ", ".", "..", "a/b", "kd_1#s=x", "kd_1?q=1"]) {
    let fetchCalled = false;
    await assert.rejects(
      () =>
        triggerDemoTimeout({
          dropId: unsafeDropId,
          fetchImpl: async () => {
            fetchCalled = true;
            throw new Error("should not be reached");
          },
        }),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === 400 &&
        err.code === "INVALID_DROP_ID"
    );
    assert.equal(fetchCalled, false);
  }

  for (const [status, code] of [
    [403, "FORBIDDEN"],
    [404, "NOT_FOUND"],
    [409, "STATE_CONFLICT"],
    [429, "RATE_LIMITED"],
    [502, "FIBER_RPC_ERROR"],
    [503, "SERVICE_UNAVAILABLE"],
  ] as const) {
    await assert.rejects(
      () =>
        triggerDemoTimeout({
          dropId: "kd_01JE0ABC1234567890DEMO1",
          fetchImpl: async () =>
            new Response(
              JSON.stringify({ error: { code, message: `Err ${status}` } }),
              {
                status,
                headers:
                  status === 429 || status === 503
                    ? { "Retry-After": "5" }
                    : undefined,
              }
            ),
        }),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === status &&
        err.code === code &&
        ((status !== 429 && status !== 503) ||
          (err.retryAfterSecs === 5 &&
            err.message.includes("Retry after 5 seconds."))) &&
        (status !== 502 ||
          err.message.includes("Live Fiber node telemetry and channel state are preserved"))
    );
  }

  const abortController = new AbortController();
  abortController.abort();
  await assert.rejects(
    () =>
      triggerDemoTimeout({
        dropId: "kd_01JE0ABC1234567890DEMO1",
        signal: abortController.signal,
        fetchImpl: async (_url, init) => {
          assert.equal(init?.signal?.aborted, true);
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );
});

test("resetDemoChannels posts POST /api/dashboard/reset-channels, validates 200 zero and positive payloads, and rejects errors", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;

  const positive = await resetDemoChannels({
    fetchImpl: async (input, init) => {
      capturedUrl = String(input);
      capturedInit = init;
      return new Response(
        JSON.stringify({
          rebalanced_base: "700000000000",
          rebalancer_status: "Rebalanced +700000000000 base UDT",
        }),
        { status: 200 }
      );
    },
  });

  assert.equal(capturedUrl, "/api/dashboard/reset-channels");
  assert.equal(capturedInit?.method, "POST");
  assert.equal(capturedInit?.body, "{}");
  assert.equal(capturedInit?.cache, "no-store");
  assert.equal(
    new Headers(capturedInit?.headers).get("Content-Type"),
    "application/json"
  );
  assert.equal(positive.rebalanced_base, "700000000000");

  const skippedZero = validateResetChannelsResponse({
    rebalanced_base: "0",
    rebalancer_status: "Skipped (Healthy >= 60%)",
  });
  assert.equal(skippedZero.rebalanced_base, "0");

  for (const bad of [
    null,
    Object.create({ rebalanced_base: "0", rebalancer_status: "ok" }),
    { rebalanced_base: "-1", rebalancer_status: "ok" },
    { rebalanced_base: "100", rebalancer_status: "   " },
  ]) {
    assert.throws(
      () => validateResetChannelsResponse(bad),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === 502 &&
        err.code === "INVALID_RESPONSE"
    );
  }

  for (const [status, code] of [
    [409, "STATE_CONFLICT"],
    [429, "RATE_LIMITED"],
    [502, "FIBER_RPC_ERROR"],
    [503, "SERVICE_UNAVAILABLE"],
  ] as const) {
    await assert.rejects(
      () =>
        resetDemoChannels({
          fetchImpl: async () =>
            new Response(
              JSON.stringify({ error: { code, message: `Err ${status}` } }),
              {
                status,
                headers:
                  status === 429 || status === 503
                    ? { "Retry-After": "5" }
                    : undefined,
              }
            ),
        }),
      (err: unknown) =>
        err instanceof KagiDropApiError &&
        err.status === status &&
        err.code === code &&
        ((status !== 429 && status !== 503) ||
          (err.retryAfterSecs === 5 &&
            err.message.includes("Retry after 5 seconds."))) &&
        (status !== 502 ||
          err.message.includes("Live Fiber node telemetry and channel state are preserved"))
    );
  }

  await assert.rejects(
    () =>
      resetDemoChannels({
        fetchImpl: async () => new Response("not-json", { status: 200 }),
      }),
    (err: unknown) =>
      err instanceof KagiDropApiError &&
      err.status === 502 &&
      err.code === "INVALID_RESPONSE"
  );

  const resetAbort = new AbortController();
  resetAbort.abort();
  await assert.rejects(
    () =>
      resetDemoChannels({
        signal: resetAbort.signal,
        fetchImpl: async (_url, init) => {
          assert.equal(init?.signal?.aborted, true);
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );
});
