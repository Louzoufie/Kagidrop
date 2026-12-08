import test from "node:test";
import assert from "node:assert/strict";
import {
  createCipheriv,
  createHash,
  createPrivateKey,
  createPublicKey,
  generateKeyPairSync,
  hkdfSync,
  randomBytes,
  sign,
} from "node:crypto";
import { execFile } from "node:child_process";
import http from "node:http";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { promisify } from "node:util";

import { ceilLspFee } from "./day1-rpc-gate.mjs";
import {
  buildStressStoredZip,
  canonicalizeJcs,
  decryptAndVerifyPayload,
  runStress15Drops,
  verifyManifestEd25519,
} from "./stress-15-drops.mjs";
import { REQUIRED_R2_CORS_POLICY, verifyR2Cors } from "./verify-r2-cors.mjs";

const execFileAsync = promisify(execFile);
const __dirname = dirname(fileURLToPath(import.meta.url));

function generateEd25519HexPair() {
  const { publicKey, privateKey } = generateKeyPairSync("ed25519");
  const spki = publicKey.export({ format: "der", type: "spki" });
  const rawPub = spki.subarray(spki.length - 32).toString("hex");
  return { publicKey, privateKey, pubHex: rawPub };
}

function sha256Hex(buf) {
  return createHash("sha256").update(buf).digest("hex");
}

function encryptLikeBackend(plaintextBuf, preimageBuf, saltB64url) {
  const saltBuf = Buffer.from(saltB64url, "base64url");
  const aesKey = hkdfSync("sha256", preimageBuf, saltBuf, Buffer.from("kagidrop-aes-256-gcm-v1"), 32);
  const nonce = randomBytes(12);
  const cipher = createCipheriv("aes-256-gcm", Buffer.from(aesKey), nonce);
  const ct = Buffer.concat([cipher.update(plaintextBuf), cipher.final()]);
  const tag = cipher.getAuthTag();
  return Buffer.concat([nonce, ct, tag]);
}

function signManifest(manifestWithoutSig, privateKey) {
  const canonical = canonicalizeJcs(manifestWithoutSig);
  const sig = sign(null, Buffer.from(canonical, "utf8"), privateKey).toString("hex");
  return { ...manifestWithoutSig, worker_signature: sig };
}

function createMockStressServer(options = {}) {
  const { publicKey, privateKey, pubHex } = generateEd25519HexPair();
  const drops = new Map();
  const demoDrops = new Map();
  const sseSubscribers = new Map();
  let dropSeq = 1;
  let cumulativeFees = 0n;
  let settledDrops = 0;
  let autoRefunds = 0;
  let nonceCounter = 1;
  const r2OriginBase = { url: "" };

  function nextDropId() {
    const num = String(dropSeq++).padStart(26, "0");
    return `kd_${num}`;
  }

  function makeSignedDrop(filename, plaintextBuf, netUdtBase, isDemo) {
    const dropId = nextDropId();
    const preimage = randomBytes(32);
    const paymentHash = sha256Hex(preimage);
    const saltB64url = randomBytes(16).toString("base64url");
    const sellerToken = randomBytes(32).toString("base64url");
    const feeBase = ceilLspFee(BigInt(netUdtBase));
    const buyerTotal = BigInt(netUdtBase) + feeBase;
    const ciphertext = encryptLikeBackend(plaintextBuf, preimage, saltB64url);
    const expiresAt = Math.floor(Date.now() / 1000) + 86_400;
    const previewBytes = Buffer.from("preview");

    const unsignedManifest = {
      version: "1.0",
      drop_id: dropId,
      file_type: "zip",
      filename,
      plaintext_size_bytes: plaintextBuf.byteLength,
      plaintext_sha256: sha256Hex(plaintextBuf),
      ciphertext_sha256: sha256Hex(ciphertext),
      preview_sha256: sha256Hex(previewBytes),
      payment_hash: paymentHash,
      hash_algorithm: "sha256",
      udt_amount: String(netUdtBase),
      expiry_unix: expiresAt,
      zip_entries_count: 1,
      zip_entries: [
        {
          path: "payload.txt",
          size_bytes: plaintextBuf.byteLength,
          sha256: sha256Hex(plaintextBuf),
        },
      ],
      worker_pubkey_ed25519: pubHex,
    };
    const manifest = signManifest(unsignedManifest, privateKey);
    if (options.tamperManifest) {
      manifest.plaintext_size_bytes += 1;
    }

    const rec = {
      drop_id: dropId,
      is_demo: isDemo,
      status: "Pending",
      hold_invoice: `fibt1_hold_${dropId}`,
      net_udt_base: String(netUdtBase),
      fee_base: String(feeBase),
      buyer_total_base: String(buyerTotal),
      expires_at: expiresAt,
      can_reissue: false,
      settled_preimage_hex: null,
      manifest,
      preimageHex: preimage.toString("hex"),
      salt_b64url: saltB64url,
      seller_token: sellerToken,
      ciphertext,
    };
    drops.set(dropId, rec);
    if (isDemo) {
      demoDrops.set(dropId, rec);
    }
    return rec;
  }

  function emitSse(dropId, rec) {
    const subs = sseSubscribers.get(dropId) ?? [];
    const payload = {
      status: rec.status,
      preimage_hex: rec.settled_preimage_hex,
    };
    for (const res of subs) {
      res.write(`event: status\ndata: ${JSON.stringify(payload)}\n\n`);
      if (rec.status === "Settled" || rec.status === "Cancelled") {
        res.end();
      }
    }
  }

  // Seed 2 demo drops
  const seeded = makeSignedDrop("demo-kit.zip", buildStressStoredZip("demo-kit.zip", "DEMO_SEED_1"), 45_000_000n, true);

  const server = http.createServer(async (req, res) => {
    const reqUrl = new URL(req.url, "http://127.0.0.1");
    const path = reqUrl.pathname;

    if (req.method === "GET" && (path === "/" || path === "/d/demo-drop" || path === "/dashboard")) {
      const nonce = Buffer.from(`nonce-${nonceCounter++}-1234567890`).toString("base64");
      const r2Directive = options.r2CspOrigin ? ` ${options.r2CspOrigin}` : "";
      res.writeHead(200, {
        "content-type": "text/html; charset=utf-8",
        "content-security-policy": `default-src 'self'; script-src 'self' 'nonce-${nonce}'; img-src 'self'${r2Directive}; connect-src 'self'${r2Directive}; object-src 'none'; frame-ancestors 'none'`,
        "x-frame-options": "DENY",
        "x-content-type-options": "nosniff",
        "referrer-policy": "no-referrer",
        "permissions-policy": "camera=(), geolocation=(), microphone=()",
      });
      res.end(`<html><body><script nonce="${nonce}"></script></body></html>`);
      return;
    }

    if (req.method === "GET" && path === "/api/config") {
      res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(
        JSON.stringify({
          max_upload_bytes: 262_144_000,
          rebalancer_mode: options.manualRebalancerMode ? "manual" : "auto",
          can_reissue_enabled: false,
          network_currency: "Fibt",
        }),
      );
      return;
    }

    if (req.method === "GET" && path === "/api/dashboard/telemetry") {
      res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
      const extraFee =
        (options.corruptFeeDelta && settledDrops > 0) || (options.corruptFeeAfterTimeout && autoRefunds > 0)
          ? 999n
          : 0n;
      res.end(
        JSON.stringify({
          kpis: {
            cumulative_lsp_fees_base: String(cumulativeFees + extraFee),
            settled_drops: settledDrops,
            auto_refunds_verified: autoRefunds,
          },
          rebalancer_mode: options.manualRebalancerMode ? "manual" : "auto",
          rebalancer_status: "Rebalanced +778550000000 base UDT",
          buyer_below_threshold: false,
          nodes: options.omitTelemetryArrays
            ? null
            : [
                { role: "Buyer", alias: "KagiDrop-Buyer", online: true },
                { role: "LSP", alias: "KagiDrop_LSP", online: true },
                { role: "Seller", alias: "KagiDrop-Seller", online: true },
              ],
          channels: options.omitTelemetryArrays
            ? null
            : [
                {
                  channel_id: "0x" + "11".repeat(32),
                  node_name: "Buyer",
                  local_balance_base: "800000000000",
                  remote_balance_base: "200000000000",
                  outbound_ratio_pct: 80,
                },
              ],
          recent_drops: options.leakFieldInTelemetry
            ? [{ drop_id: seeded.drop_id, status: "Settled", payment_preimage: "00".repeat(32) }]
            : [{ drop_id: seeded.drop_id, status: seeded.status }],
        }),
      );
      return;
    }

    if (req.method === "GET" && path === "/api/demo-drops") {
      res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
      const active = [...demoDrops.values()]
        .filter((d) => d.status === "Pending")
        .map((d) => ({
          drop_id: d.drop_id,
          filename: d.manifest.filename,
          file_type: d.manifest.file_type,
          plaintext_size_bytes: d.manifest.plaintext_size_bytes,
          net_udt_base: d.net_udt_base,
          fee_base: d.fee_base,
          buyer_total_base: d.buyer_total_base,
          salt_b64url: d.salt_b64url,
          status: d.status,
        }));
      res.end(JSON.stringify({ drops: active }));
      return;
    }

    if (req.method === "POST" && path === "/api/drops") {
      if (options.rejectDropsWith429) {
        res.writeHead(429, { "content-type": "application/json", "retry-after": "5" });
        res.end(JSON.stringify({ error: { code: "RATE_LIMITED", message: "too many requests" } }));
        return;
      }
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const raw = Buffer.concat(chunks);
      const ctHeader = req.headers["content-type"] ?? "";
      const boundaryMatch = ctHeader.match(/boundary=([^\s;]+)/);
      const boundary = boundaryMatch ? boundaryMatch[1] : "";
      const parts = raw.toString("latin1").split(`--${boundary}`);
      let netUdtBase = "95000000000";
      let fileBuf = Buffer.alloc(0);
      let filename = "stress.zip";
      for (const part of parts) {
        if (part.includes('name="net_udt_base"')) {
          netUdtBase = part.split("\r\n\r\n")[1]?.trim().replace(/\r\n$/, "") ?? netUdtBase;
        } else if (part.includes('name="file"')) {
          const fnMatch = part.match(/filename="([^"]+)"/);
          if (fnMatch) filename = fnMatch[1];
          const bodyStart = part.indexOf("\r\n\r\n");
          if (bodyStart >= 0) {
            const bodyLatin1 = part.slice(bodyStart + 4).replace(/\r\n--?$/, "").replace(/\r\n$/, "");
            fileBuf = Buffer.from(bodyLatin1, "latin1");
          }
        }
      }
      const created = makeSignedDrop(filename, fileBuf, netUdtBase, false);
      res.writeHead(201, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(
        JSON.stringify({
          drop_id: created.drop_id,
          hold_invoice: created.hold_invoice,
          seller_token: created.seller_token,
          salt_b64url: created.salt_b64url,
          expires_at: created.expires_at,
          manifest: created.manifest,
        }),
      );
      return;
    }

    const metaMatch = path.match(/^\/api\/drops\/(kd_[0-9A-Za-z]{26})$/);
    if (req.method === "GET" && metaMatch) {
      const rec = drops.get(metaMatch[1]);
      if (!rec) {
        res.writeHead(404);
        res.end();
        return;
      }
      res.writeHead(200, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(
        JSON.stringify({
          drop_id: rec.drop_id,
          status: rec.status,
          is_demo: rec.is_demo,
          hold_invoice: rec.hold_invoice,
          preview_url: `/api/drops/${rec.drop_id}/preview`,
          ciphertext_url: options.crossOriginR2WithoutCsp
        ? `https://blobs.example.test/api/drops/${rec.drop_id}/ciphertext`
        : `/api/drops/${rec.drop_id}/ciphertext`,
          net_udt_base: rec.net_udt_base,
          fee_base: rec.fee_base,
          buyer_total_base: rec.buyer_total_base,
          expires_at: rec.expires_at,
          can_reissue: rec.can_reissue,
          settled_preimage_hex: rec.settled_preimage_hex,
          manifest: rec.manifest,
        }),
      );
      return;
    }

    const sseMatch = path.match(/^\/api\/drops\/(kd_[0-9A-Za-z]{26})\/events$/);
    if (req.method === "GET" && sseMatch) {
      const rec = drops.get(sseMatch[1]);
      if (!rec) {
        res.writeHead(404);
        res.end();
        return;
      }
      const headers = {
        "content-type": "text/event-stream",
        "cache-control": "no-cache, no-store",
      };
      if (options.gzipSse) {
        headers["content-encoding"] = "gzip";
      }
      res.writeHead(200, headers);
      const list = sseSubscribers.get(rec.drop_id) ?? [];
      list.push(res);
      sseSubscribers.set(rec.drop_id, list);
      res.write(
        `event: status\ndata: ${JSON.stringify({
          status: rec.status,
          preimage_hex: options.leakPreimageOnInitSse ? rec.preimageHex : rec.settled_preimage_hex,
        })}\n\n`,
      );
      req.on("close", () => {
        const cur = sseSubscribers.get(rec.drop_id) ?? [];
        sseSubscribers.set(
          rec.drop_id,
          cur.filter((r) => r !== res),
        );
      });
      return;
    }

    const payMatch = path.match(/^\/api\/drops\/(kd_[0-9A-Za-z]{26})\/demo-pay$/);
    if (req.method === "POST" && payMatch) {
      const rec = drops.get(payMatch[1]);
      res.writeHead(202, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(JSON.stringify({ status: "Inflight" }));
      setTimeout(() => {
        rec.status = "Held";
        emitSse(rec.drop_id, rec);
        setTimeout(() => {
          rec.status = "Settled";
          rec.settled_preimage_hex = rec.preimageHex;
          cumulativeFees += BigInt(rec.fee_base);
          settledDrops += 1;
          emitSse(rec.drop_id, rec);
        }, 15);
      }, 15);
      return;
    }

    const timeoutMatch = path.match(/^\/api\/drops\/(kd_[0-9A-Za-z]{26})\/demo-timeout$/);
    if (req.method === "POST" && timeoutMatch) {
      const rec = drops.get(timeoutMatch[1]);
      res.writeHead(202, { "content-type": "application/json", "cache-control": "no-store" });
      res.end(
        JSON.stringify({
          status: options.wrongTimeoutStatus ?? "SimulatingTimeout",
        }),
      );
      setTimeout(() => {
        if (!options.skipTimeoutHeld) {
          rec.status = "Held";
          emitSse(rec.drop_id, rec);
        }
        setTimeout(() => {
          rec.status = "Cancelled";
          autoRefunds += 1;
          emitSse(rec.drop_id, rec);
        }, 40);
      }, 15);
      return;
    }

    const ctMatch = path.match(/^\/api\/drops\/(kd_[0-9A-Za-z]{26})\/ciphertext$/);
    if (req.method === "GET" && ctMatch) {
      const rec = drops.get(ctMatch[1]);
      if (!rec) {
        res.writeHead(404);
        res.end();
        return;
      }
      res.writeHead(200, {
        "content-type": "application/octet-stream",
        "content-length": String(rec.ciphertext.byteLength),
      });
      res.end(rec.ciphertext);
      return;
    }

    if (path === "/r2-test/object.bin") {
      if (options.missingR2Cors) {
        res.writeHead(200, { "content-type": "application/octet-stream", "content-length": "4" });
        res.end(req.method === "HEAD" ? undefined : "test");
        return;
      }
      if (req.method === "OPTIONS") {
        res.writeHead(204, {
          "access-control-allow-origin": options.wrongR2Origin ? "https://evil.example" : "https://demo.kagidrop.app",
          "access-control-allow-methods": options.disallowGet ? "POST" : "GET, HEAD",
          "access-control-max-age": "3600",
        });
        res.end();
        return;
      }
      if (req.method === "GET") {
        res.writeHead(200, {
          "content-type": "application/octet-stream",
          "content-length": "4",
          "access-control-allow-origin": options.wrongR2Origin ? "https://evil.example" : "https://demo.kagidrop.app",
          ...(options.missingR2ExposeLength ? {} : { "access-control-expose-headers": "Content-Length, ETag" }),
        });
        res.end("test");
        return;
      }
    }

    res.writeHead(404);
    res.end();
  });

  return new Promise((resolveReady) => {
    server.listen(0, "127.0.0.1", () => {
      const { port } = server.address();
      const baseUrl = `http://127.0.0.1:${port}`;
      r2OriginBase.url = baseUrl;
      resolveReady({
        baseUrl,
        pubHex,
        publicKey,
        seededDemoId: seeded.drop_id,
        close: () => new Promise((done) => server.close(() => done())),
      });
    });
  });
}

test("stress-15-drops passes full 15/15 drop cycle, Ed25519 JCS verify, AES-GCM decrypt, SM-2 KPI, SM-3 timeout, and SM-4 leak scan", async (t) => {
  const srv = await createMockStressServer();
  t.after(() => srv.close());

  const result = await runStress15Drops({
    baseUrl: srv.baseUrl,
    workerPubkeyHex: srv.pubHex,
    dropCount: 15,
    netUdtBase: "95000000000",
    settleTimeoutMs: 5_000,
    timeoutRefundSlaMs: 3_000,
  });

  assert.equal(result.ok, true);
  assert.equal(result.settledCount, 15);
  assert.equal(result.cumulativeFeeDeltaBase, String(15n * ceilLspFee(95_000_000_000n)));
  assert.equal(result.autoRefundDelta, 1);
  assert.ok(result.timeoutRefundDurationMs <= 3000);
  assert.equal(result.sm4LeaksDetected, 0);
});

test("stress-15-drops rejects HTTP 429 rate limiting, tampered manifest signature, fee mismatch, and gzip SSE", async (t) => {
  const srv429 = await createMockStressServer({ rejectDropsWith429: true });
  t.after(() => srv429.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srv429.baseUrl, workerPubkeyHex: srv429.pubHex, dropCount: 1 }),
    /429/,
  );

  const srvTamper = await createMockStressServer({ tamperManifest: true });
  t.after(() => srvTamper.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvTamper.baseUrl, workerPubkeyHex: srvTamper.pubHex, dropCount: 1 }),
    /Ed25519 signature verification failed/,
  );

  const srvFee = await createMockStressServer({ corruptFeeDelta: true });
  t.after(() => srvFee.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvFee.baseUrl, workerPubkeyHex: srvFee.pubHex, dropCount: 1 }),
    /SM-2.*cumulative_lsp_fees_base mismatch/,
  );

  const srvGzip = await createMockStressServer({ gzipSse: true });
  t.after(() => srvGzip.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvGzip.baseUrl, workerPubkeyHex: srvGzip.pubHex, dropCount: 1 }),
    /SSE.*must not be compressed/,
  );

  const srvInitLeak = await createMockStressServer({ leakPreimageOnInitSse: true });
  t.after(() => srvInitLeak.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvInitLeak.baseUrl, workerPubkeyHex: srvInitLeak.pubHex, dropCount: 1 }),
    /Preimage K leaked in initial SSE snapshot/,
  );

  const srvSkipHeld = await createMockStressServer({ skipTimeoutHeld: true });
  t.after(() => srvSkipHeld.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvSkipHeld.baseUrl, workerPubkeyHex: srvSkipHeld.pubHex, dropCount: 1 }),
    /Cancelled without prior Held transition/,
  );

  const srvFeeAfterTimeout = await createMockStressServer({ corruptFeeAfterTimeout: true });
  t.after(() => srvFeeAfterTimeout.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvFeeAfterTimeout.baseUrl, workerPubkeyHex: srvFeeAfterTimeout.pubHex, dropCount: 1 }),
    /cumulative_lsp_fees_base changed during Cancelled demo-timeout/,
  );

  const srvManualMode = await createMockStressServer({ manualRebalancerMode: true });
  t.after(() => srvManualMode.close());
  await assert.rejects(
    () =>
      runStress15Drops({
        baseUrl: srvManualMode.baseUrl,
        workerPubkeyHex: srvManualMode.pubHex,
        dropCount: 15,
        netUdtBase: "95000000000",
      }),
    /REBALANCER_MODE=auto/,
  );

  const srvCrossOriginCsp = await createMockStressServer({ crossOriginR2WithoutCsp: true });
  t.after(() => srvCrossOriginCsp.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvCrossOriginCsp.baseUrl, workerPubkeyHex: srvCrossOriginCsp.pubHex, dropCount: 1 }),
    /CSP img-src must allow cross-origin blob origin/,
  );

  const srvTrailingSlashR2 = await createMockStressServer({ r2CspOrigin: "https://cdn.example.com" });
  t.after(() => srvTrailingSlashR2.close());
  const normalizedRes = await runStress15Drops({
    baseUrl: srvTrailingSlashR2.baseUrl,
    workerPubkeyHex: srvTrailingSlashR2.pubHex,
    dropCount: 1,
    r2PublicOrigin: "https://cdn.example.com/",
  });
  assert.equal(normalizedRes.ok, true);

  const srvWrongTimeoutStatus = await createMockStressServer({ wrongTimeoutStatus: "Inflight" });
  t.after(() => srvWrongTimeoutStatus.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvWrongTimeoutStatus.baseUrl, workerPubkeyHex: srvWrongTimeoutStatus.pubHex, dropCount: 1 }),
    /expected status 'SimulatingTimeout'/,
  );

  const srvLeakTel = await createMockStressServer({ leakFieldInTelemetry: true });
  t.after(() => srvLeakTel.close());
  await assert.rejects(
    () => runStress15Drops({ baseUrl: srvLeakTel.baseUrl, workerPubkeyHex: srvLeakTel.pubHex, dropCount: 1 }),
    /SM-4 leak: telemetry payload unexpectedly contained 'payment_preimage'/,
  );
});

test("verifyR2Cors validates P1-016 GET/OPTIONS CORS headers and rejects missing/mismatched headers", async (t) => {
  const srvOk = await createMockStressServer();
  t.after(() => srvOk.close());
  const okRes = await verifyR2Cors({
    origin: "https://demo.kagidrop.app",
    testObjectUrl: `${srvOk.baseUrl}/r2-test/object.bin`,
  });
  assert.equal(okRes.ok, true);
  assert.equal(REQUIRED_R2_CORS_POLICY[0].AllowedMethods.includes("GET"), true);

  const srvMissing = await createMockStressServer({ missingR2Cors: true });
  t.after(() => srvMissing.close());
  await assert.rejects(
    () => verifyR2Cors({ origin: "https://demo.kagidrop.app", testObjectUrl: `${srvMissing.baseUrl}/r2-test/object.bin` }),
    /Access-Control-Allow-Origin/,
  );

  const srvWrong = await createMockStressServer({ wrongR2Origin: true });
  t.after(() => srvWrong.close());
  await assert.rejects(
    () => verifyR2Cors({ origin: "https://demo.kagidrop.app", testObjectUrl: `${srvWrong.baseUrl}/r2-test/object.bin` }),
    /Access-Control-Allow-Origin/,
  );

  const srvNoGet = await createMockStressServer({ disallowGet: true });
  t.after(() => srvNoGet.close());
  await assert.rejects(
    () => verifyR2Cors({ origin: "https://demo.kagidrop.app", testObjectUrl: `${srvNoGet.baseUrl}/r2-test/object.bin` }),
    /Access-Control-Allow-Methods.*GET/,
  );

  const srvNoExpose = await createMockStressServer({ missingR2ExposeLength: true });
  t.after(() => srvNoExpose.close());
  await assert.rejects(
    () => verifyR2Cors({ origin: "https://demo.kagidrop.app", testObjectUrl: `${srvNoExpose.baseUrl}/r2-test/object.bin` }),
    /Access-Control-Expose-Headers must include Content-Length/,
  );

  const { stdout } = await execFileAsync(process.execPath, [
    resolve(__dirname, "verify-r2-cors.mjs"),
    "--print-policy",
  ]);
  const policy = JSON.parse(stdout);
  assert.deepEqual(policy, REQUIRED_R2_CORS_POLICY);
});

test("crypto helpers validate JCS, Ed25519, and AES-GCM decryption failures cleanly", () => {
  const { pubHex, privateKey } = generateEd25519HexPair();
  const payload = { b: 2, a: "one", nested: [{ z: 9, a: 1 }] };
  assert.equal(canonicalizeJcs(payload), '{"a":"one","b":2,"nested":[{"a":1,"z":9}]}');

  const buf = buildStressStoredZip("test.zip", "HELLO_SENTINEL");
  assert.ok(buf.includes(Buffer.from("HELLO_SENTINEL", "utf8")));
  const wrongKey = createPublicKey({
    key: Buffer.concat([Buffer.from("302a300506032b6570032100", "hex"), Buffer.from(pubHex, "hex")]),
    format: "der",
    type: "spki",
  });
  assert.ok(wrongKey);
  assert.throws(() => verifyManifestEd25519({ version: "2.0" }, null, pubHex), /Unsupported manifest version/);

  const preimage = randomBytes(32);
  const saltB64url = randomBytes(16).toString("base64url");
  const pt = Buffer.from("secret-bytes");
  const ct = encryptLikeBackend(pt, preimage, saltB64url);
  assert.throws(
    () =>
      decryptAndVerifyPayload({
        ciphertextBytes: ct,
        preimageHex: "ff".repeat(32),
        saltB64url,
        expectedPlaintextSha256: sha256Hex(pt),
        expectedPlaintextSizeBytes: pt.byteLength,
        expectedCiphertextSha256: sha256Hex(ct),
      }),
    /AES-256-GCM authentication failed/,
  );
  // keep privateKey referenced cleanly
  assert.ok(createPrivateKey(privateKey.export({ format: "pem", type: "pkcs8" })));
});
