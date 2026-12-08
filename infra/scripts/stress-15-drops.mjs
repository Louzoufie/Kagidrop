import {
  createDecipheriv,
  createHash,
  createPublicKey,
  hkdfSync,
  randomBytes,
  verify,
} from "node:crypto";
import { pathToFileURL } from "node:url";

import { ceilLspFee, pollUntil } from "./day1-rpc-gate.mjs";

const SPKI_ED25519_PREFIX = Buffer.from("302a300506032b6570032100", "hex");
const HKDF_INFO_BYTES = Buffer.from("kagidrop-aes-256-gcm-v1", "utf8");
const HEX_64_RE = /^[0-9a-f]{64}$/;
const HEX_128_RE = /^[0-9a-f]{128}$/;

const CRC32_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let i = 0; i < 256; i += 1) {
    let c = i;
    for (let j = 0; j < 8; j += 1) {
      c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    }
    table[i] = c >>> 0;
  }
  return table;
})();

function crc32Unsigned(buf) {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i += 1) {
    crc = CRC32_TABLE[(crc ^ buf[i]) & 0xff] ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

export function buildStressStoredZip(entryName, sentinelText) {
  const safeName = String(entryName || "payload.txt").replace(/^\/+|\\+/g, "");
  const nameBuf = Buffer.from(safeName, "utf8");
  const dataBuf = Buffer.from(String(sentinelText), "utf8");
  const crc = crc32Unsigned(dataBuf);

  const localHeader = Buffer.alloc(30 + nameBuf.length);
  localHeader.writeUInt32LE(0x04034b50, 0);
  localHeader.writeUInt16LE(20, 4);
  localHeader.writeUInt16LE(0, 6);
  localHeader.writeUInt16LE(0, 8);
  localHeader.writeUInt16LE(0, 10);
  localHeader.writeUInt16LE(0x5421, 12);
  localHeader.writeUInt32LE(crc, 14);
  localHeader.writeUInt32LE(dataBuf.length, 18);
  localHeader.writeUInt32LE(dataBuf.length, 22);
  localHeader.writeUInt16LE(nameBuf.length, 26);
  localHeader.writeUInt16LE(0, 28);
  nameBuf.copy(localHeader, 30);

  const centralOffset = localHeader.length + dataBuf.length;
  const centralHeader = Buffer.alloc(46 + nameBuf.length);
  centralHeader.writeUInt32LE(0x02014b50, 0);
  centralHeader.writeUInt16LE(20, 4);
  centralHeader.writeUInt16LE(20, 6);
  centralHeader.writeUInt16LE(0, 8);
  centralHeader.writeUInt16LE(0, 10);
  centralHeader.writeUInt16LE(0, 12);
  centralHeader.writeUInt16LE(0x5421, 14);
  centralHeader.writeUInt32LE(crc, 16);
  centralHeader.writeUInt32LE(dataBuf.length, 20);
  centralHeader.writeUInt32LE(dataBuf.length, 24);
  centralHeader.writeUInt16LE(nameBuf.length, 28);
  centralHeader.writeUInt16LE(0, 30);
  centralHeader.writeUInt16LE(0, 32);
  centralHeader.writeUInt16LE(0, 34);
  centralHeader.writeUInt16LE(0, 36);
  centralHeader.writeUInt32LE(0, 38);
  centralHeader.writeUInt32LE(0, 42);
  nameBuf.copy(centralHeader, 46);

  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(centralHeader.length, 12);
  eocd.writeUInt32LE(centralOffset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([localHeader, dataBuf, centralHeader, eocd]);
}

export function canonicalizeJcs(value) {
  if (value === null || typeof value === "boolean" || typeof value === "string") {
    return JSON.stringify(value);
  }
  if (typeof value === "number") {
    if (!Number.isFinite(value)) {
      throw new Error(`JCS cannot serialize non-finite number ${value}`);
    }
    return Object.is(value, -0) ? "0" : JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => (item === undefined ? "null" : canonicalizeJcs(item))).join(",")}]`;
  }
  if (typeof value === "object") {
    const keys = Object.keys(value)
      .filter((k) => value[k] !== undefined)
      .sort();
    const entries = keys.map((k) => `${JSON.stringify(k)}:${canonicalizeJcs(value[k])}`);
    return `{${entries.join(",")}}`;
  }
  throw new Error(`Unsupported JCS type ${typeof value}`);
}

export function verifyManifestEd25519(manifest, dropMeta, pinnedPubkeyHex) {
  const pubkey = String(pinnedPubkeyHex ?? "").trim();
  if (!HEX_64_RE.test(pubkey)) {
    throw new Error("Pinned worker Ed25519 public key must be 64 lowercase hex characters");
  }
  if (!manifest || typeof manifest !== "object") {
    throw new Error("Attestation manifest payload is missing");
  }
  if (manifest.version !== "1.0") {
    throw new Error(`Unsupported manifest version '${manifest.version}'`);
  }
  if (manifest.hash_algorithm !== "sha256") {
    throw new Error(`Unsupported manifest hash_algorithm '${manifest.hash_algorithm}'`);
  }
  if (manifest.worker_pubkey_ed25519 !== pubkey) {
    throw new Error("Manifest worker_pubkey_ed25519 does not match pinned key");
  }
  if (!HEX_128_RE.test(String(manifest.worker_signature ?? ""))) {
    throw new Error("Manifest worker_signature must be 128 lowercase hex characters");
  }
  if (dropMeta) {
    if (
      dropMeta.drop_id !== manifest.drop_id ||
      dropMeta.net_udt_base !== manifest.udt_amount ||
      dropMeta.expires_at !== manifest.expiry_unix
    ) {
      throw new Error("Drop metadata does not match signed Attestation Manifest");
    }
  }

  const sanitizedEntries = Array.isArray(manifest.zip_entries)
    ? manifest.zip_entries.map((e) => ({
        path: e.path,
        size_bytes: e.size_bytes,
        sha256: e.sha256,
      }))
    : [];
  const signingPayload = {
    version: manifest.version,
    drop_id: manifest.drop_id,
    file_type: manifest.file_type,
    filename: manifest.filename,
    plaintext_size_bytes: manifest.plaintext_size_bytes,
    plaintext_sha256: manifest.plaintext_sha256,
    ciphertext_sha256: manifest.ciphertext_sha256,
    preview_sha256: manifest.preview_sha256,
    payment_hash: manifest.payment_hash,
    hash_algorithm: manifest.hash_algorithm,
    udt_amount: manifest.udt_amount,
    expiry_unix: manifest.expiry_unix,
    zip_entries_count: manifest.zip_entries_count,
    zip_entries: sanitizedEntries,
    worker_pubkey_ed25519: manifest.worker_pubkey_ed25519,
  };
  const canonicalJson = canonicalizeJcs(signingPayload);
  const keyObj = createPublicKey({
    key: Buffer.concat([SPKI_ED25519_PREFIX, Buffer.from(pubkey, "hex")]),
    format: "der",
    type: "spki",
  });
  const ok = verify(
    null,
    Buffer.from(canonicalJson, "utf8"),
    keyObj,
    Buffer.from(manifest.worker_signature, "hex"),
  );
  if (!ok) {
    throw new Error(`Ed25519 signature verification failed for drop ${manifest.drop_id}`);
  }
  return canonicalJson;
}

export function decryptAndVerifyPayload({
  ciphertextBytes,
  preimageHex,
  saltB64url,
  expectedPlaintextSha256,
  expectedPlaintextSizeBytes,
  expectedCiphertextSha256,
}) {
  const ctBuf = Buffer.isBuffer(ciphertextBytes) ? ciphertextBytes : Buffer.from(ciphertextBytes);
  if (ctBuf.byteLength < 28) {
    throw new Error(`Ciphertext too short (${ctBuf.byteLength} bytes)`);
  }
  if (expectedCiphertextSha256) {
    const actualCtSha = createHash("sha256").update(ctBuf).digest("hex");
    if (actualCtSha !== expectedCiphertextSha256) {
      throw new Error(`Ciphertext SHA-256 mismatch: ${actualCtSha} != ${expectedCiphertextSha256}`);
    }
  }
  const cleanPreimage = String(preimageHex ?? "").trim().replace(/^0x/i, "");
  if (!HEX_64_RE.test(cleanPreimage.toLowerCase())) {
    throw new Error("Invalid preimageHex");
  }
  const preimageBytes = Buffer.from(cleanPreimage, "hex");
  const saltBytes = Buffer.from(String(saltB64url ?? "").trim(), "base64url");
  if (saltBytes.byteLength !== 16) {
    throw new Error(`Invalid decoded salt length ${saltBytes.byteLength}`);
  }

  const aesKey = Buffer.from(
    hkdfSync("sha256", preimageBytes, saltBytes, HKDF_INFO_BYTES, 32),
  );
  const nonce = ctBuf.subarray(0, 12);
  const tag = ctBuf.subarray(ctBuf.byteLength - 16);
  const ciphertext = ctBuf.subarray(12, ctBuf.byteLength - 16);

  let plaintext;
  try {
    const decipher = createDecipheriv("aes-256-gcm", aesKey, nonce);
    decipher.setAuthTag(tag);
    plaintext = Buffer.concat([decipher.update(ciphertext), decipher.final()]);
  } catch (err) {
    throw new Error(`AES-256-GCM authentication failed: ${err.message}`);
  }

  const actualPlaintextSha = createHash("sha256").update(plaintext).digest("hex");
  if (
    actualPlaintextSha !== expectedPlaintextSha256 ||
    plaintext.byteLength !== expectedPlaintextSizeBytes
  ) {
    throw new Error(
      `Plaintext SHA-256/size mismatch (${actualPlaintextSha}/${plaintext.byteLength} != ${expectedPlaintextSha256}/${expectedPlaintextSizeBytes})`,
    );
  }
  return plaintext;
}

async function openSseStream(url, fetchImpl, timeoutMs) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(new Error(`SSE timed out after ${timeoutMs}ms`)), timeoutMs);
  const res = await fetchImpl(url, {
    method: "GET",
    headers: { accept: "text/event-stream" },
    signal: controller.signal,
  });
  if (!res.ok) {
    clearTimeout(timer);
    throw new Error(`GET ${url} failed with HTTP ${res.status}`);
  }
  const contentType = res.headers.get("content-type") ?? "";
  if (!contentType.includes("text/event-stream")) {
    clearTimeout(timer);
    throw new Error(`SSE ${url} returned unexpected Content-Type '${contentType}'`);
  }
  const contentEncoding = res.headers.get("content-encoding");
  if (contentEncoding) {
    clearTimeout(timer);
    throw new Error(`SSE ${url} must not be compressed, got Content-Encoding '${contentEncoding}'`);
  }
  if (!res.body) {
    clearTimeout(timer);
    throw new Error(`SSE ${url} missing response stream body`);
  }
  const reader = res.body.getReader();
  const decoder = new TextDecoder();
  let buffer = "";

  async function nextFrame() {
    while (true) {
      const normalized = buffer.replace(/\r\n/g, "\n");
      const sep = normalized.indexOf("\n\n");
      if (sep >= 0) {
        const rawBlock = normalized.slice(0, sep);
        buffer = normalized.slice(sep + 2);
        let event = "message";
        const dataLines = [];
        for (const line of rawBlock.split("\n")) {
          if (line.startsWith("event:")) {
            event = line.slice(6).trim();
          } else if (line.startsWith("data:")) {
            dataLines.push(line.slice(5).trimStart());
          }
        }
        if (dataLines.length > 0) {
          return { event, data: dataLines.join("\n") };
        }
        continue;
      }
      const { done, value } = await reader.read();
      if (done) {
        return null;
      }
      buffer += decoder.decode(value, { stream: true });
    }
  }

  function close() {
    clearTimeout(timer);
    controller.abort();
    return reader.cancel().catch(() => {});
  }

  return { nextFrame, close };
}

async function checkHtmlSecurityAndNonces(baseUrl, fetchImpl, expectedR2Origin = null) {
  const nonces = [];
  const csps = [];
  const isHttps = baseUrl.toLowerCase().startsWith("https://");
  for (const path of ["/", "/", "/d/demo-drop", "/dashboard"]) {
    const res = await fetchImpl(`${baseUrl}${path}`);
    if (res.status !== 200) {
      throw new Error(`Expected HTTP 200 on ${path}, got ${res.status}`);
    }
    const csp = res.headers.get("content-security-policy") ?? "";
    const nonceMatch = csp.match(/'nonce-([^']+)'/);
    if (!nonceMatch || nonceMatch[1].length < 16) {
      throw new Error(`HTML ${path} missing >=16-char CSP nonce: '${csp}'`);
    }
    if (csp.includes("'unsafe-eval'")) {
      throw new Error(`HTML ${path} leaked 'unsafe-eval' in CSP`);
    }
    if (expectedR2Origin) {
      assertCspAllowsOrigin(csp, "img-src", expectedR2Origin, path);
      assertCspAllowsOrigin(csp, "connect-src", expectedR2Origin, path);
    }
    if (isHttps) {
      const hsts = res.headers.get("strict-transport-security") ?? "";
      if (!/max-age=\d+/i.test(hsts)) {
        throw new Error(`HTTPS ${path} missing Strict-Transport-Security header`);
      }
      if (res.headers.has("server")) {
        throw new Error(`HTTPS ${path} leaked Server header '${res.headers.get("server")}'`);
      }
    }
    for (const [hdr, expected] of [
      ["x-frame-options", "DENY"],
      ["x-content-type-options", "nosniff"],
      ["referrer-policy", "no-referrer"],
      ["permissions-policy", "camera=(), geolocation=(), microphone=()"],
    ]) {
      if (res.headers.get(hdr) !== expected) {
        throw new Error(`HTML ${path} header ${hdr} expected '${expected}', got '${res.headers.get(hdr)}'`);
      }
    }
    nonces.push(nonceMatch[1]);
    csps.push(csp);
    await res.text();
  }
  if (nonces[0] === nonces[1]) {
    throw new Error("Consecutive / requests returned identical CSP nonce");
  }
  return csps;
}

function assertCspAllowsOrigin(csp, directiveName, origin, contextLabel) {
  const directives = csp
    .split(";")
    .map((d) => d.trim())
    .filter(Boolean);
  const match = directives.find((d) => d.startsWith(`${directiveName} `) || d === directiveName);
  if (!match || !match.split(/\s+/).includes(origin)) {
    throw new Error(
      `HTML ${contextLabel} CSP ${directiveName} must allow cross-origin blob origin '${origin}' (got '${match ?? "missing"}')`,
    );
  }
}

export async function runStress15Drops(options = {}) {
  const baseUrl = String(options.baseUrl ?? process.env.BASE_URL ?? "https://demo.kagidrop.app").replace(
    /\/+$/,
    "",
  );
  const workerPubkeyHex = String(
    options.workerPubkeyHex ?? process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 ?? "",
  ).trim();
  if (!HEX_64_RE.test(workerPubkeyHex)) {
    throw new Error("NEXT_PUBLIC_WORKER_PUBKEY_ED25519 (64 hex) is required for manifest verification");
  }

  const dropCount = Number(options.dropCount ?? process.env.STRESS_DROP_COUNT ?? 15);
  const netUdtBase = BigInt(options.netUdtBase ?? process.env.STRESS_NET_UDT_BASE ?? "95000000000");
  const expectedPerDropFee = ceilLspFee(netUdtBase);
  const settleTimeoutMs = Number(options.settleTimeoutMs ?? 15_000);
  const timeoutRefundSlaMs = Number(options.timeoutRefundSlaMs ?? 3_000);
  const fetchImpl = options.fetchImpl ?? fetch;

  const capturedPublicTexts = [];
  const sensitiveSalts = [];
  const sensitiveSellerTokens = [];
  const sensitiveSentinels = [];
  const settledPreimages = [];

  // 1. Preflight config, HTML security headers/nonces, and baseline telemetry
  const cfgRes = await fetchImpl(`${baseUrl}/api/config`);
  if (!cfgRes.ok) {
    throw new Error(`GET /api/config failed with HTTP ${cfgRes.status}`);
  }
  const cfgText = await cfgRes.text();
  capturedPublicTexts.push(cfgText);
  const cfgJson = JSON.parse(cfgText);
  if (cfgJson.network_currency !== "Fibt") {
    throw new Error(`Refusing stress run: network_currency must be 'Fibt', got '${cfgJson.network_currency}'`);
  }
  const expectedTotalBuyerSpend = BigInt(dropCount) * (netUdtBase + expectedPerDropFee);
  if (expectedTotalBuyerSpend > 1_000_000_000_000n && cfgJson.rebalancer_mode !== "auto") {
    throw new Error(
      `Stress profile requires REBALANCER_MODE=auto when total spend (${expectedTotalBuyerSpend}) exceeds 1,000,000.00 UDT channel`,
    );
  }

  const rawR2Origin = (options.r2PublicOrigin ?? process.env.R2_PUBLIC_ORIGIN ?? "").trim();
  let envR2Origin = null;
  if (rawR2Origin) {
    try {
      envR2Origin = new URL(rawR2Origin).origin;
    } catch {
      throw new Error(`Invalid R2_PUBLIC_ORIGIN '${rawR2Origin}': must be a valid URL`);
    }
  }
  const htmlCsps = await checkHtmlSecurityAndNonces(baseUrl, fetchImpl, envR2Origin);
  const baseOrigin = new URL(baseUrl).origin;

  const baselineTelRes = await fetchImpl(`${baseUrl}/api/dashboard/telemetry`);
  if (!baselineTelRes.ok) {
    throw new Error(`GET /api/dashboard/telemetry failed with HTTP ${baselineTelRes.status}`);
  }
  const baselineTel = await baselineTelRes.json();
  const baselineFees = BigInt(baselineTel.kpis.cumulative_lsp_fees_base);
  const baselineSettled = Number(baselineTel.kpis.settled_drops);
  const baselineRefunds = Number(baselineTel.kpis.auto_refunds_verified);

  // 2. Execute 15 consecutive drops end-to-end
  for (let i = 1; i <= dropCount; i += 1) {
    const sentinel = `KAGIDROP_SM4_SENTINEL_${i}_${randomBytes(6).toString("hex")}`;
    sensitiveSentinels.push(sentinel);
    const filename = `stress-drop-${String(i).padStart(2, "0")}.zip`;
    const zipBytes = buildStressStoredZip("payload.txt", sentinel);

    const form = new FormData();
    form.set("net_udt_base", String(netUdtBase));
    form.set("file", new Blob([zipBytes], { type: "application/zip" }), filename);

    const createRes = await fetchImpl(`${baseUrl}/api/drops`, { method: "POST", body: form });
    if (createRes.status !== 201) {
      const errBody = await createRes.text();
      throw new Error(`POST /api/drops #${i} failed with HTTP ${createRes.status}: ${errBody}`);
    }
    const created = await createRes.json();
    sensitiveSalts.push(created.salt_b64url);
    sensitiveSellerTokens.push(created.seller_token);

    verifyManifestEd25519(created.manifest, null, workerPubkeyHex);

    const metaRes = await fetchImpl(`${baseUrl}/api/drops/${created.drop_id}`);
    if (!metaRes.ok) {
      throw new Error(`GET /api/drops/${created.drop_id} failed with HTTP ${metaRes.status}`);
    }
    const metaText = await metaRes.text();
    capturedPublicTexts.push(metaText);
    const meta = JSON.parse(metaText);
    if (meta.settled_preimage_hex !== null) {
      throw new Error(`Drop #${i} leaked settled_preimage_hex before payment`);
    }
    if (meta.fee_base !== String(expectedPerDropFee)) {
      throw new Error(`Drop #${i} fee_base mismatch: ${meta.fee_base} != ${expectedPerDropFee}`);
    }
    if (meta.buyer_total_base !== String(netUdtBase + expectedPerDropFee)) {
      throw new Error(`Drop #${i} buyer_total_base mismatch`);
    }
    verifyManifestEd25519(meta.manifest, meta, workerPubkeyHex);

    const sse = await openSseStream(
      `${baseUrl}/api/drops/${created.drop_id}/events`,
      fetchImpl,
      settleTimeoutMs,
    );
    let settledPreimageHex = null;
    try {
      const initialFrame = await sse.nextFrame();
      if (!initialFrame || initialFrame.event !== "status") {
        throw new Error(`Drop #${i} SSE closed or omitted initial status frame`);
      }
      const initialParsed = JSON.parse(initialFrame.data);
      if (initialParsed.preimage_hex) {
        throw new Error(`Preimage K leaked in initial SSE snapshot on drop #${i}`);
      }
      capturedPublicTexts.push(initialFrame.data);

      const payRes = await fetchImpl(`${baseUrl}/api/drops/${created.drop_id}/demo-pay`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: "{}",
      });
      if (payRes.status !== 202) {
        const payErr = await payRes.text();
        throw new Error(`POST /api/drops/${created.drop_id}/demo-pay failed with HTTP ${payRes.status}: ${payErr}`);
      }
      await payRes.text();

      while (true) {
        const frame = await sse.nextFrame();
        if (!frame) {
          throw new Error(`Drop #${i} SSE ended before Settled`);
        }
        if (frame.event === "status") {
          const parsed = JSON.parse(frame.data);
          if (parsed.status === "Pending" || parsed.status === "Held") {
            if (parsed.preimage_hex) {
              throw new Error(`Preimage K leaked before Settled on drop #${i}`);
            }
            capturedPublicTexts.push(frame.data);
          } else if (parsed.status === "Settled") {
            settledPreimageHex = parsed.preimage_hex;
            break;
          } else if (parsed.status === "Cancelled" || parsed.status === "Expired") {
            throw new Error(`Drop #${i} unexpectedly transitioned to ${parsed.status}`);
          }
        }
      }
    } finally {
      await sse.close();
    }

    if (!settledPreimageHex) {
      throw new Error(`Drop #${i} Settled frame omitted preimage_hex`);
    }
    settledPreimages.push(settledPreimageHex);

    const ctUrl = meta.ciphertext_url.startsWith("/")
      ? `${baseUrl}${meta.ciphertext_url}`
      : meta.ciphertext_url;
    const ctOrigin = new URL(ctUrl).origin;
    if (ctOrigin !== baseOrigin) {
      for (const csp of htmlCsps) {
        assertCspAllowsOrigin(csp, "img-src", ctOrigin, "cross-origin ciphertext");
        assertCspAllowsOrigin(csp, "connect-src", ctOrigin, "cross-origin ciphertext");
      }
    }
    const ctRes = await fetchImpl(ctUrl, { method: "GET" });
    if (!ctRes.ok) {
      throw new Error(`GET ${ctUrl} failed with HTTP ${ctRes.status}`);
    }
    const ctBytes = Buffer.from(await ctRes.arrayBuffer());
    const plaintext = decryptAndVerifyPayload({
      ciphertextBytes: ctBytes,
      preimageHex: settledPreimageHex,
      saltB64url: created.salt_b64url,
      expectedPlaintextSha256: meta.manifest.plaintext_sha256,
      expectedPlaintextSizeBytes: meta.manifest.plaintext_size_bytes,
      expectedCiphertextSha256: meta.manifest.ciphertext_sha256,
    });
    if (!plaintext.includes(Buffer.from(sentinel, "utf8"))) {
      throw new Error(`Decrypted drop #${i} payload missing expected sentinel`);
    }
  }

  // 3. Verify SM-2 telemetry fee isolation & AutoRebalancer healthy post-stress liquidity
  const postStressTel = await pollUntil(
    async () => {
      const res = await fetchImpl(`${baseUrl}/api/dashboard/telemetry`);
      if (!res.ok) {
        throw new Error(`Post-stress GET /api/dashboard/telemetry failed with HTTP ${res.status}`);
      }
      const text = await res.text();
      const parsed = JSON.parse(text);
      if (expectedTotalBuyerSpend > 1_000_000_000_000n && parsed.buyer_below_threshold === true) {
        return { done: false };
      }
      capturedPublicTexts.push(text);
      return { done: true, value: parsed };
    },
    { timeoutMs: 5_000, intervalMs: 100, label: "post-stress AutoRebalancer healthy telemetry" },
  );
  if (
    !Array.isArray(postStressTel.nodes) ||
    !Array.isArray(postStressTel.channels) ||
    !Array.isArray(postStressTel.recent_drops)
  ) {
    throw new Error("Telemetry response missing nodes, channels, or recent_drops arrays");
  }
  const telLower = JSON.stringify(postStressTel).toLowerCase();
  for (const forbiddenField of ["payment_preimage", "preimage_hex", "seller_token", "salt_b64url", "#s="]) {
    if (telLower.includes(forbiddenField)) {
      throw new Error(`SM-4 leak: telemetry payload unexpectedly contained '${forbiddenField}'`);
    }
  }
  if (/fail|error/i.test(String(postStressTel.rebalancer_status ?? ""))) {
    throw new Error(`AutoRebalancer reported failure status: '${postStressTel.rebalancer_status}'`);
  }
  const feeDelta = BigInt(postStressTel.kpis.cumulative_lsp_fees_base) - baselineFees;
  const expectedTotalFeeDelta = BigInt(dropCount) * expectedPerDropFee;
  if (feeDelta !== expectedTotalFeeDelta) {
    throw new Error(
      `SM-2 cumulative_lsp_fees_base mismatch: got delta ${feeDelta}, expected ${expectedTotalFeeDelta}`,
    );
  }
  const settledDelta = Number(postStressTel.kpis.settled_drops) - baselineSettled;
  if (settledDelta !== dropCount) {
    throw new Error(`SM-2 settled_drops mismatch: got delta ${settledDelta}, expected ${dropCount}`);
  }

  // 4. Verify SM-3 demo-timeout (Held -> Cancelled <= 3s) & auto_refunds_verified +1
  const demoDrop = await pollUntil(
    async () => {
      const res = await fetchImpl(`${baseUrl}/api/demo-drops`);
      if (!res.ok) return { done: false };
      const body = await res.json();
      const pending = Array.isArray(body?.drops)
        ? body.drops.find((d) => d.status === "Pending")
        : null;
      return pending ? { done: true, value: pending } : { done: false };
    },
    { timeoutMs: 5_000, intervalMs: 50, label: "Pending is_demo drop from GET /api/demo-drops" },
  );

  const timeoutSse = await openSseStream(
    `${baseUrl}/api/drops/${demoDrop.drop_id}/events`,
    fetchImpl,
    settleTimeoutMs,
  );
  let timeoutRefundDurationMs = -1;
  try {
    const initialTimeoutFrame = await timeoutSse.nextFrame();
    if (!initialTimeoutFrame || initialTimeoutFrame.event !== "status") {
      throw new Error("demo-timeout SSE closed or omitted initial status frame");
    }
    const initTimeoutEv = JSON.parse(initialTimeoutFrame.data);
    if (initTimeoutEv.preimage_hex) {
      throw new Error("Preimage K leaked in initial demo-timeout SSE frame");
    }
    capturedPublicTexts.push(initialTimeoutFrame.data);

    const timeoutRes = await fetchImpl(`${baseUrl}/api/drops/${demoDrop.drop_id}/demo-timeout`, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: "{}",
    });
    if (timeoutRes.status !== 202) {
      const body = await timeoutRes.text();
      throw new Error(`POST /api/drops/${demoDrop.drop_id}/demo-timeout failed with HTTP ${timeoutRes.status}: ${body}`);
    }
    const timeoutText = await timeoutRes.text();
    let timeoutJson;
    try {
      timeoutJson = JSON.parse(timeoutText);
    } catch {
      throw new Error(
        `POST /api/drops/${demoDrop.drop_id}/demo-timeout returned invalid JSON: ${timeoutText}`,
      );
    }
    if (timeoutJson?.status !== "SimulatingTimeout") {
      throw new Error(
        `POST /api/drops/${demoDrop.drop_id}/demo-timeout expected status 'SimulatingTimeout', got '${timeoutJson?.status}'`,
      );
    }

    let heldAtMs = initTimeoutEv.status === "Held" ? Date.now() : null;
    while (true) {
      const frame = await timeoutSse.nextFrame();
      if (!frame) {
        throw new Error("demo-timeout SSE ended before Cancelled");
      }
      if (frame.event === "status") {
        capturedPublicTexts.push(frame.data);
        const ev = JSON.parse(frame.data);
        if (ev.preimage_hex) {
          throw new Error("Preimage K leaked during demo-timeout SSE");
        }
        if (ev.status === "Held" && heldAtMs === null) {
          heldAtMs = Date.now();
        } else if (ev.status === "Cancelled") {
          if (heldAtMs === null) {
            throw new Error("SM-3 violation: demo-timeout emitted Cancelled without prior Held transition");
          }
          timeoutRefundDurationMs = Date.now() - heldAtMs;
          break;
        } else if (ev.status === "Expired" || ev.status === "Settled") {
          throw new Error(`SM-3 violation: demo-timeout unexpectedly transitioned to ${ev.status}`);
        }
      }
    }
  } finally {
    await timeoutSse.close();
  }

  if (timeoutRefundDurationMs < 0 || timeoutRefundDurationMs > timeoutRefundSlaMs) {
    throw new Error(
      `SM-3 demo-timeout Held -> Cancelled took ${timeoutRefundDurationMs}ms (> ${timeoutRefundSlaMs}ms SLA)`,
    );
  }

  const finalTelRes = await fetchImpl(`${baseUrl}/api/dashboard/telemetry`);
  const finalTelText = await finalTelRes.text();
  capturedPublicTexts.push(finalTelText);
  const finalTel = JSON.parse(finalTelText);
  const autoRefundDelta = Number(finalTel.kpis.auto_refunds_verified) - baselineRefunds;
  if (autoRefundDelta !== 1) {
    throw new Error(`SM-3 auto_refunds_verified expected +1 delta, got ${autoRefundDelta}`);
  }
  const finalFeeDelta = BigInt(finalTel.kpis.cumulative_lsp_fees_base) - baselineFees;
  if (finalFeeDelta !== expectedTotalFeeDelta) {
    throw new Error(
      `SM-2/SM-3 cumulative_lsp_fees_base changed during Cancelled demo-timeout: got ${finalFeeDelta}, expected ${expectedTotalFeeDelta}`,
    );
  }

  // Confirm cancelled demo slot #s was purged from GET /api/demo-drops
  const postTimeoutDemoText = await (await fetchImpl(`${baseUrl}/api/demo-drops`)).text();
  capturedPublicTexts.push(postTimeoutDemoText);
  if (demoDrop.salt_b64url && postTimeoutDemoText.includes(demoDrop.salt_b64url)) {
    throw new Error("SM-4 leak: cancelled demo drop salt remained in GET /api/demo-drops");
  }

  // 5. SM-4 scan over all captured non-201 & pre-settlement HTTP/SSE outputs
  const forbiddenSecrets = [
    ...sensitiveSentinels,
    ...sensitiveSalts,
    ...sensitiveSellerTokens,
    ...settledPreimages,
  ];
  const privKey = process.env.WORKER_ED25519_PRIVKEY?.trim();
  if (privKey && privKey.length >= 32) {
    forbiddenSecrets.push(privKey);
  }
  let sm4LeaksDetected = 0;
  for (const body of capturedPublicTexts) {
    for (const secret of forbiddenSecrets) {
      if (secret && body.includes(secret)) {
        sm4LeaksDetected += 1;
        throw new Error(`SM-4 secret leak detected in HTTP/SSE response`);
      }
    }
  }

  return {
    ok: true,
    baseUrl,
    settledCount: dropCount,
    cumulativeFeeDeltaBase: String(feeDelta),
    autoRefundDelta,
    timeoutRefundDurationMs,
    sm4LeaksDetected,
  };
}

async function main() {
  const result = await runStress15Drops();
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    process.stderr.write(`STRESS_15_DROPS_FAILED: ${err.message}\n`);
    process.exitCode = 1;
  });
}
