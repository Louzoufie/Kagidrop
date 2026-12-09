import { createHash, randomBytes } from "node:crypto";
import { pathToFileURL } from "node:url";

export const EXPECTED_FIBER_VERSION = "0.11.0";
export const EXPECTED_FIBER_IMAGE_DIGEST =
  "sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec";
export const EXPECTED_CURRENCY = "Fibt";
export const CHANNEL_UDT_BASE_UNITS = 1_000_000_000_000n; // 1,000,000.00 UDT (6 decimals)
export const LSP_FEE_PROPORTIONAL_PPM = 15_000n; // 0x3a98 (1.5%)
export const FINAL_EXPIRY_DELTA_MS_HEX = "0x36ee800"; // 57,600,000 ms (16h >= ~160m release MIN_TLC_EXPIRY_DELTA)
export const RELEASE_MIN_TLC_EXPIRY_DELTA_MS = 9_600_000n; // ~160 min (2/3 of 4h CKB epoch)
export const SAFETY_BLOCK_WINDOW = 40;
export const DEFAULT_MAX_FEE_RATE_HEX = "0x10";
export const DEFAULT_GATE_TEST_AMOUNT_BASE = 10_000_000n; // 10.00 UDT
export const DEFAULT_INVOICE_EXPIRY_SECS = 86_400;
export const DEFAULT_SETTLE_SAFETY_MARGIN_SECS = 300;
export const MAX_TIMEOUT_INT32 = 2_147_483_647;
export const DEFAULT_UDT_TYPE_SCRIPT = Object.freeze({
  code_hash: "0x0000000000000000000000000000000000000000000000000000000000000000",
  hash_type: "type",
  args: "0x",
});

export class RpcError extends Error {
  constructor(nodeName, method, rpcError) {
    super(`[${nodeName}] JSON-RPC error on ${method}: ${JSON.stringify(rpcError)}`);
    this.name = "RpcError";
    this.nodeName = nodeName;
    this.method = method;
    this.rpcError = rpcError;
  }
}

export class UnreachableRpcError extends Error {
  constructor(nodeName, url, method, cause) {
    super(`[${nodeName}] RPC unreachable on ${method} (${url}): ${cause}`);
    this.name = "UnreachableRpcError";
    this.nodeName = nodeName;
    this.url = url;
    this.method = method;
  }
}

export function toHex(value) {
  const n = typeof value === "bigint" ? value : BigInt(value);
  if (n < 0n) {
    throw new RangeError(`toHex requires non-negative integer, got ${n}`);
  }
  return `0x${n.toString(16).toLowerCase()}`;
}

export function assertLowerHex(value, label) {
  if (typeof value !== "string" || !/^0x[0-9a-f]+$/.test(value)) {
    throw new Error(`Invalid ${label}: expected 0x-prefixed lowercase hex, got ${JSON.stringify(value)}`);
  }
  return value;
}

export function assertLowerHex64(value, label) {
  if (typeof value !== "string" || !/^0x[0-9a-f]{64}$/.test(value)) {
    throw new Error(`Invalid ${label}: expected 64-char 0x-prefixed lowercase hex, got ${JSON.stringify(value)}`);
  }
  return value;
}

export function parseHexBigInt(value, label = "hex value") {
  if (typeof value === "bigint") {
    if (value < 0n) {
      throw new Error(`Invalid ${label}: negative bigint ${value} is not allowed`);
    }
    return value;
  }
  if (typeof value === "number" && Number.isInteger(value) && value >= 0) {
    return BigInt(value);
  }
  if (typeof value === "string") {
    const trimmed = value.trim();
    if (/^0x[0-9a-fA-F]+$/.test(trimmed)) {
      return BigInt(trimmed);
    }
    if (/^\d+$/.test(trimmed)) {
      return BigInt(trimmed);
    }
  }
  throw new Error(`Invalid ${label}: cannot parse integer from ${JSON.stringify(value)}`);
}

export function ceilLspFee(amountBase) {
  const amount = typeof amountBase === "bigint" ? amountBase : BigInt(amountBase);
  if (amount <= 0n) {
    throw new RangeError(`amountBase must be > 0, got ${amount}`);
  }
  return (amount * LSP_FEE_PROPORTIONAL_PPM + 999_999n) / 1_000_000n;
}

export function normalizeFiberVersion(rawVersion) {
  if (typeof rawVersion !== "string" || !rawVersion.trim()) {
    return "";
  }
  const match = rawVersion.trim().match(/^v?(\d+\.\d+\.\d+)(?:[-+\s].*)?$/);
  return match ? match[1] : rawVersion.trim();
}

function nonEmptyEnv(raw, fallback) {
  if (raw === undefined || raw.trim() === "") return fallback;
  return raw.trim();
}

function parsePositiveInt(raw, fallback, name, max = Number.MAX_SAFE_INTEGER) {
  if (raw === undefined || raw.trim() === "") return fallback;
  if (!/^\d+$/.test(raw.trim())) {
    throw new Error(`Invalid ${name}: expected positive integer, got '${raw}'`);
  }
  const value = Number.parseInt(raw.trim(), 10);
  if (!Number.isSafeInteger(value) || value <= 0 || value > max) {
    throw new Error(`Invalid ${name}: must be within 1..=${max}, got ${raw}`);
  }
  return value;
}

export function loadRuntimeConfig(env = process.env) {
  const currency = typeof env.FIBER_NETWORK_CURRENCY === "string" ? env.FIBER_NETWORK_CURRENCY.trim() : "";
  if (currency !== EXPECTED_CURRENCY) {
    throw new Error(
      `Refusing execution: FIBER_NETWORK_CURRENCY must be '${EXPECTED_CURRENCY}' (devnet), got '${currency}'`,
    );
  }

  const expectedFiberImageDigest = nonEmptyEnv(
    env.EXPECTED_FIBER_IMAGE_DIGEST,
    EXPECTED_FIBER_IMAGE_DIGEST,
  ).toLowerCase();
  if (!/^sha256:[0-9a-f]{64}$/.test(expectedFiberImageDigest)) {
    throw new Error(
      `Invalid EXPECTED_FIBER_IMAGE_DIGEST: expected 'sha256:<64 hex>', got '${expectedFiberImageDigest}'`,
    );
  }

  let udtTypeScript = DEFAULT_UDT_TYPE_SCRIPT;
  if (env.UDT_TYPE_SCRIPT_JSON && env.UDT_TYPE_SCRIPT_JSON.trim()) {
    try {
      const parsed = JSON.parse(env.UDT_TYPE_SCRIPT_JSON);
      if (
        !parsed ||
        typeof parsed !== "object" ||
        Array.isArray(parsed) ||
        typeof parsed.code_hash !== "string" ||
        !/^0x[0-9a-fA-F]{64}$/.test(parsed.code_hash) ||
        typeof parsed.hash_type !== "string" ||
        !parsed.hash_type.trim() ||
        typeof parsed.args !== "string" ||
        !/^0x[0-9a-fA-F]*$/.test(parsed.args)
      ) {
        throw new Error("expected object with 0x-hex code_hash (32 bytes), hash_type, and 0x-hex args");
      }
      udtTypeScript = parsed;
    } catch (err) {
      throw new Error(`Invalid UDT_TYPE_SCRIPT_JSON: ${err.message}`);
    }
  }

  const defaultInvoiceExpirySecs = parsePositiveInt(
    env.DEFAULT_INVOICE_EXPIRY_SECS,
    DEFAULT_INVOICE_EXPIRY_SECS,
    "DEFAULT_INVOICE_EXPIRY_SECS",
  );

  const rawMargin = env.SETTLE_SAFETY_MARGIN_SECS;
  let settleSafetyMarginSecs = DEFAULT_SETTLE_SAFETY_MARGIN_SECS;
  if (rawMargin !== undefined && rawMargin.trim() !== "") {
    if (!/^-?\d+$/.test(rawMargin.trim())) {
      throw new Error(`Invalid SETTLE_SAFETY_MARGIN_SECS: expected integer, got '${rawMargin}'`);
    }
    settleSafetyMarginSecs = Number.parseInt(rawMargin.trim(), 10);
  }
  if (!Number.isInteger(settleSafetyMarginSecs) || settleSafetyMarginSecs <= 0) {
    throw new Error(
      `Invalid SETTLE_SAFETY_MARGIN_SECS: must be > 0, got ${settleSafetyMarginSecs}`,
    );
  }
  if (settleSafetyMarginSecs >= defaultInvoiceExpirySecs) {
    throw new Error(
      `Invalid SETTLE_SAFETY_MARGIN_SECS: ${settleSafetyMarginSecs} must be < DEFAULT_INVOICE_EXPIRY_SECS (${defaultInvoiceExpirySecs})`,
    );
  }

  const maxFeeRateHex = nonEmptyEnv(env.GATE_MAX_FEE_RATE_HEX, DEFAULT_MAX_FEE_RATE_HEX).toLowerCase();
  assertLowerHex(maxFeeRateHex, "GATE_MAX_FEE_RATE_HEX");
  if (parseHexBigInt(maxFeeRateHex, "GATE_MAX_FEE_RATE_HEX") < 0x10n) {
    throw new Error(`GATE_MAX_FEE_RATE_HEX must be >= 0x10, got ${maxFeeRateHex}`);
  }

  const testAmountBase =
    env.GATE_TEST_AMOUNT_BASE && env.GATE_TEST_AMOUNT_BASE.trim()
      ? parseHexBigInt(env.GATE_TEST_AMOUNT_BASE, "GATE_TEST_AMOUNT_BASE")
      : DEFAULT_GATE_TEST_AMOUNT_BASE;
  if (testAmountBase <= 0n) {
    throw new Error(`Invalid GATE_TEST_AMOUNT_BASE: must be > 0, got ${testAmountBase}`);
  }

  const shortInvoiceExpirySecs = parsePositiveInt(
    env.GATE_SHORT_EXPIRY_SECS,
    1,
    "GATE_SHORT_EXPIRY_SECS",
    Math.floor(MAX_TIMEOUT_INT32 / 1000),
  );
  const rpcTimeoutMs = parsePositiveInt(
    env.GATE_RPC_TIMEOUT_MS,
    5_000,
    "GATE_RPC_TIMEOUT_MS",
    MAX_TIMEOUT_INT32,
  );
  const pollTimeoutMs = parsePositiveInt(
    env.GATE_POLL_TIMEOUT_MS,
    15_000,
    "GATE_POLL_TIMEOUT_MS",
    MAX_TIMEOUT_INT32,
  );
  const pollIntervalMs = parsePositiveInt(
    env.GATE_POLL_INTERVAL_MS,
    50,
    "GATE_POLL_INTERVAL_MS",
    MAX_TIMEOUT_INT32,
  );

  if (shortInvoiceExpirySecs * 1000 >= pollTimeoutMs) {
    throw new Error(
      `Invalid GATE_SHORT_EXPIRY_SECS/GATE_POLL_TIMEOUT_MS: short expiry (${shortInvoiceExpirySecs * 1000}ms) must be < poll timeout (${pollTimeoutMs}ms)`,
    );
  }

  return {
    currency,
    expectedFiberImageDigest,
    buyerRpcUrl: nonEmptyEnv(env.FNN_BUYER_RPC_URL, "http://fnn-buyer:8227"),
    lspRpcUrl: nonEmptyEnv(env.FNN_LSP_RPC_URL, "http://fnn-lsp:8227"),
    sellerRpcUrl: nonEmptyEnv(env.FNN_SELLER_RPC_URL, "http://fnn-seller:8227"),
    ckbRpcUrl: nonEmptyEnv(env.CKB_DEVNET_RPC_URL, "http://ckb-devnet:8114"),
    udtTypeScript,
    defaultInvoiceExpirySecs,
    settleSafetyMarginSecs,
    shortInvoiceExpirySecs,
    maxFeeRateHex,
    testAmountBase,
    rpcTimeoutMs,
    pollTimeoutMs,
    pollIntervalMs,
  };
}

export async function callRpc(nodeName, url, method, params = [], timeoutMs = 5_000) {
  let response;
  try {
    response = await fetch(url, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ id: 1, jsonrpc: "2.0", method, params }),
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (err) {
    throw new UnreachableRpcError(nodeName, url, method, err.message);
  }

  if (!response.ok) {
    throw new UnreachableRpcError(nodeName, url, method, `HTTP ${response.status}`);
  }

  let body;
  try {
    body = await response.json();
  } catch (err) {
    throw new UnreachableRpcError(nodeName, url, method, `invalid JSON: ${err.message}`);
  }

  if (!body || typeof body !== "object" || Array.isArray(body)) {
    throw new UnreachableRpcError(nodeName, url, method, "invalid JSON-RPC object response");
  }

  if (body.error !== undefined && body.error !== null) {
    throw new RpcError(nodeName, method, body.error);
  }
  return body.result;
}

export async function verifyUniformNodes(config) {
  const targets = [
    ["fnn-buyer", config.buyerRpcUrl],
    ["fnn-lsp", config.lspRpcUrl],
    ["fnn-seller", config.sellerRpcUrl],
  ];

  const expectedDigest = config.expectedFiberImageDigest || EXPECTED_FIBER_IMAGE_DIGEST;
  const infos = {};
  const versions = new Set();
  const chainHashes = new Set();

  for (const [nodeName, url] of targets) {
    const info = await callRpc(nodeName, url, "node_info", [], config.rpcTimeoutMs);
    if (!info || typeof info !== "object" || Array.isArray(info)) {
      throw new Error(`[${nodeName}] node_info returned invalid payload`);
    }

    if (info.currency !== undefined && info.currency !== EXPECTED_CURRENCY) {
      throw new Error(
        `[${nodeName}] currency mismatch: expected '${EXPECTED_CURRENCY}', got '${info.currency}'`,
      );
    }

    const rawVersion = info.version ?? "";
    const normalized = normalizeFiberVersion(rawVersion);
    if (!normalized) {
      throw new Error(`[${nodeName}] node_info missing 'version' field`);
    }
    if (
      normalized.startsWith("0.9.") ||
      normalized.startsWith("0.10.") ||
      normalized !== EXPECTED_FIBER_VERSION
    ) {
      throw new Error(
        `[${nodeName}] Fiber version mismatch: expected '${EXPECTED_FIBER_VERSION}', got '${rawVersion}'`,
      );
    }
    if (info.image_digest !== undefined && String(info.image_digest).toLowerCase() !== expectedDigest) {
      throw new Error(
        `[${nodeName}] image_digest mismatch: expected '${expectedDigest}', got '${info.image_digest}'`,
      );
    }

    if (typeof info.chain_hash !== "string" || !info.chain_hash.trim()) {
      throw new Error(`[${nodeName}] node_info missing 'chain_hash' field`);
    }
    chainHashes.add(info.chain_hash.trim().toLowerCase());

    const pubkey = info.pubkey ?? info.node_id;
    if (typeof pubkey !== "string" || !pubkey) {
      throw new Error(`[${nodeName}] node_info missing pubkey/node_id`);
    }

    versions.add(normalized);
    infos[nodeName] = { ...info, pubkey, normalizedVersion: normalized };
  }

  if (versions.size !== 1) {
    throw new Error(`Fiber nodes reported mismatched versions: ${[...versions].join(", ")}`);
  }
  if (chainHashes.size !== 1) {
    throw new Error(`Fiber nodes reported mismatched chain_hash values: ${[...chainHashes].join(", ")}`);
  }

  return infos;
}

export function channelStateName(channel) {
  if (!channel || typeof channel !== "object") return "";
  return typeof channel.state === "string" ? channel.state : (channel.state?.state_name ?? "");
}

export function isChannelReady(channel) {
  const stateName = channelStateName(channel);
  return stateName === "ChannelReady" || stateName === "CHANNEL_READY";
}

export function isChannelClosedOrClosing(channel) {
  const stateName = channelStateName(channel).toUpperCase();
  return stateName.includes("CLOSED") || stateName.includes("SHUTTINGDOWN") || stateName.includes("SHUTTING_DOWN");
}

export function matchesUdtScript(channel, udtTypeScript) {
  if (!udtTypeScript) return true;
  const script = channel?.funding_udt_type_script ?? channel?.udt_type_script;
  if (script == null) return false;
  if (typeof script !== "object") return false;
  return (
    String(script.code_hash ?? "").toLowerCase() === udtTypeScript.code_hash.toLowerCase() &&
    String(script.hash_type ?? "").toLowerCase() === udtTypeScript.hash_type.toLowerCase() &&
    String(script.args ?? "").toLowerCase() === udtTypeScript.args.toLowerCase()
  );
}

export async function listChannels(nodeName, url, timeoutMs = 5_000) {
  const res = await callRpc(nodeName, url, "list_channels", [{}], timeoutMs);
  return Array.isArray(res?.channels) ? res.channels : [];
}

export function filterReadyUdtChannels(channels, udtTypeScript) {
  return channels.filter((ch) => {
    if (!isChannelReady(ch)) {
      return false;
    }
    return matchesUdtScript(ch, udtTypeScript);
  });
}

export function sumLocalBalance(channels, udtTypeScript = null) {
  let total = 0n;
  for (const ch of filterReadyUdtChannels(channels, udtTypeScript)) {
    total += parseHexBigInt(ch.local_balance ?? "0x0", `channel ${ch.channel_id} local_balance`);
  }
  return total;
}

export function sumAvailableLocalBalance(channels, udtTypeScript = null) {
  let total = 0n;
  for (const ch of filterReadyUdtChannels(channels, udtTypeScript)) {
    const local = parseHexBigInt(ch.local_balance ?? "0x0", `channel ${ch.channel_id} local_balance`);
    const offeredTlc = parseHexBigInt(
      ch.offered_tlc_balance ?? "0x0",
      `channel ${ch.channel_id} offered_tlc_balance`,
    );
    total += local - offeredTlc;
  }
  return total;
}

export async function pollUntil(checkFn, { timeoutMs, intervalMs, label }) {
  const deadline = Date.now() + timeoutMs;
  let lastError = null;
  while (Date.now() <= deadline) {
    try {
      const result = await checkFn();
      lastError = null;
      if (result.done) {
        return result.value;
      }
    } catch (err) {
      if (err instanceof UnreachableRpcError || err.fatal) {
        throw err;
      }
      lastError = err;
    }
    await new Promise((resolve) => setTimeout(resolve, intervalMs));
  }
  if (lastError) {
    throw lastError;
  }
  throw new Error(`Timed out after ${timeoutMs}ms waiting for ${label}`);
}

function makeFatalError(message) {
  const err = new Error(message);
  err.fatal = true;
  return err;
}

function generateSecretPair() {
  const preimage = randomBytes(32);
  const hash = createHash("sha256").update(preimage).digest();
  return {
    preimageHex: `0x${preimage.toString("hex")}`,
    paymentHashHex: `0x${hash.toString("hex")}`,
  };
}

function extractInvoiceStatus(res) {
  return res?.status ?? res?.invoice?.status ?? "";
}

function formatChannelSnapshotDiff(before, after) {
  const afterById = new Map(after.map((c) => [c.channel_id, c]));
  return before.map((ch) => {
    const post = afterById.get(ch.channel_id);
    return {
      channel_id: ch.channel_id,
      before_local: ch.local_balance ?? "0x0",
      after_local: post?.local_balance ?? "missing",
    };
  });
}

async function waitForInvoiceStatus(nodeName, url, paymentHashHex, targetStatuses, config, rejectStatuses = []) {
  return pollUntil(
    async () => {
      const res = await callRpc(
        nodeName,
        url,
        "get_invoice",
        [{ payment_hash: paymentHashHex }],
        config.rpcTimeoutMs,
      );
      const status = extractInvoiceStatus(res);
      if (rejectStatuses.includes(status)) {
        throw makeFatalError(
          `[${nodeName}] invoice ${paymentHashHex} entered forbidden status '${status}'`,
        );
      }
      if (targetStatuses.includes(status)) {
        return { done: true, value: res };
      }
      return { done: false };
    },
    {
      timeoutMs: config.pollTimeoutMs,
      intervalMs: config.pollIntervalMs,
      label: `${nodeName} get_invoice(${paymentHashHex}) in [${targetStatuses.join(", ")}]`,
    },
  );
}

async function waitForPaymentStatus(nodeName, url, paymentHashHex, targetStatuses, config, rejectStatuses = []) {
  return pollUntil(
    async () => {
      const res = await callRpc(
        nodeName,
        url,
        "get_payment",
        [{ payment_hash: paymentHashHex }],
        config.rpcTimeoutMs,
      );
      const status = res?.status ?? "";
      if (rejectStatuses.includes(status)) {
        throw makeFatalError(
          `[${nodeName}] payment ${paymentHashHex} entered unexpected status '${status}'`,
        );
      }
      if (targetStatuses.includes(status)) {
        return { done: true, value: res };
      }
      return { done: false };
    },
    {
      timeoutMs: config.pollTimeoutMs,
      intervalMs: config.pollIntervalMs,
      label: `${nodeName} get_payment(${paymentHashHex}) in [${targetStatuses.join(", ")}]`,
    },
  );
}

function buildHoldInvoiceParams(paymentHashHex, amountHex, expirySecs, config, description) {
  const params = {
    amount: amountHex,
    currency: EXPECTED_CURRENCY,
    description,
    payment_hash: paymentHashHex,
    hash_algorithm: "sha256",
    expiry: toHex(expirySecs),
    final_expiry_delta: FINAL_EXPIRY_DELTA_MS_HEX,
    udt_type_script: config.udtTypeScript,
  };
  if ("payment_preimage" in params) {
    throw new Error("Hold Invoice params MUST omit payment_preimage");
  }
  return params;
}

function normalizeTimestampSecs(rawBigInt) {
  if (rawBigInt <= 0n) return null;
  const secs = rawBigInt >= 10_000_000_000n ? rawBigInt / 1000n : rawBigInt;
  return secs > 0n ? Number(secs) : null;
}

function extractMatchingPendingTlcs(channels, paymentHashHex) {
  const target = paymentHashHex.toLowerCase();
  const matched = [];
  for (const ch of channels) {
    const tlcs = Array.isArray(ch?.pending_tlcs) ? ch.pending_tlcs : [];
    for (const tlc of tlcs) {
      const ph = String(tlc?.payment_hash ?? "").toLowerCase();
      if (ph === target) {
        matched.push({ channel_id: ch.channel_id, ...tlc });
      }
    }
  }
  return matched;
}

export async function runDay1RpcGate(env = process.env) {
  const config = loadRuntimeConfig(env);
  const checks = {};

  // Check #1: Uniform v0.11.0 version parity & currency/connectivity guard
  const nodeInfos = await verifyUniformNodes(config);
  checks.check1_uniform_version_parity = {
    passed: true,
    version: EXPECTED_FIBER_VERSION,
    currency: EXPECTED_CURRENCY,
    chain_hash: nodeInfos["fnn-buyer"].chain_hash,
    nodes: {
      buyer: nodeInfos["fnn-buyer"].pubkey,
      lsp: nodeInfos["fnn-lsp"].pubkey,
      seller: nodeInfos["fnn-seller"].pubkey,
    },
  };

  // Capture ready UDT LSP baseline channels before Hold Invoice payment (for Check #5)
  const rawLspChannelsBefore = await listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs);
  const lspChannelsBefore = filterReadyUdtChannels(rawLspChannelsBefore, config.udtTypeScript);
  if (lspChannelsBefore.length === 0) {
    throw new Error("[fnn-lsp] no ChannelReady UDT channels found; run bootstrap-fiber-trio first");
  }

  // Check #2: Hold Invoice lock (new_invoice omitting payment_preimage + send_payment -> Received / Inflight)
  const amountHex = toHex(config.testAmountBase);
  const expectedFeeBase = ceilLspFee(config.testAmountBase);
  const maxFeeAmountBase = expectedFeeBase + 1_000n;
  const maxFeeAmountHex = toHex(maxFeeAmountBase);

  const secret1 = generateSecretPair();
  const inv1Params = buildHoldInvoiceParams(
    secret1.paymentHashHex,
    amountHex,
    config.defaultInvoiceExpirySecs,
    config,
    "KagiDrop Day-1 RPC Gate Hold Invoice #1",
  );
  const inv1 = await callRpc("fnn-seller", config.sellerRpcUrl, "new_invoice", [inv1Params], config.rpcTimeoutMs);
  if (!inv1?.invoice_address) {
    throw new Error("[fnn-seller] new_invoice did not return invoice_address");
  }

  await callRpc(
    "fnn-buyer",
    config.buyerRpcUrl,
    "send_payment",
    [
      {
        invoice: inv1.invoice_address,
        max_fee_amount: maxFeeAmountHex,
        max_fee_rate: config.maxFeeRateHex,
      },
    ],
    config.rpcTimeoutMs,
  );

  const sellerInv1Received = await waitForInvoiceStatus(
    "fnn-seller",
    config.sellerRpcUrl,
    secret1.paymentHashHex,
    ["Received"],
    config,
    ["Paid", "Cancelled", "Expired", "Failed"],
  );
  const buyerPay1Inflight = await waitForPaymentStatus(
    "fnn-buyer",
    config.buyerRpcUrl,
    secret1.paymentHashHex,
    ["Inflight"],
    config,
    ["Success", "Failed"],
  );
  checks.check2_hold_invoice_lock = {
    passed: true,
    payment_hash: secret1.paymentHashHex,
    seller_status: extractInvoiceStatus(sellerInv1Received),
    buyer_status: buyerPay1Inflight.status,
    final_expiry_delta: FINAL_EXPIRY_DELTA_MS_HEX,
  };

  // Check #3: Settle & preimage reveal
  await callRpc(
    "fnn-seller",
    config.sellerRpcUrl,
    "settle_invoice",
    [{ payment_hash: secret1.paymentHashHex, payment_preimage: secret1.preimageHex }],
    config.rpcTimeoutMs,
  );

  const buyerPay1Settled = await waitForPaymentStatus(
    "fnn-buyer",
    config.buyerRpcUrl,
    secret1.paymentHashHex,
    ["Success"],
    config,
    ["Failed"],
  );
  const revealedPreimage = String(buyerPay1Settled.payment_preimage ?? "").toLowerCase();
  if (revealedPreimage !== secret1.preimageHex) {
    throw new Error(
      `Check #3 failed: expected payment_preimage '${secret1.preimageHex}', got '${buyerPay1Settled.payment_preimage}'`,
    );
  }
  const observedFeeBase = parseHexBigInt(buyerPay1Settled.fee, "get_payment.fee");
  if (observedFeeBase !== expectedFeeBase) {
    throw new Error(
      `Check #3 failed: expected fee ${expectedFeeBase} (${toHex(expectedFeeBase)}), got ${observedFeeBase} (${buyerPay1Settled.fee})`,
    );
  }
  await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secret1.paymentHashHex, ["Paid"], config);
  checks.check3_settle_preimage_reveal = {
    passed: true,
    payment_preimage_matched: true,
    fee_base: observedFeeBase.toString(),
    fee_hex: toHex(observedFeeBase),
  };

  // Check #4: Fee ceiling, channel enabled state & v0.11.0 Hosted LSP route hint behavior
  const [rawLspChannelsForFee, rawBuyerChannelsForFee] = await Promise.all([
    listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs),
    listChannels("fnn-buyer", config.buyerRpcUrl, config.rpcTimeoutMs),
  ]);
  const lspChannelsForFee = filterReadyUdtChannels(rawLspChannelsForFee, config.udtTypeScript);
  const buyerChannelsForFee = filterReadyUdtChannels(rawBuyerChannelsForFee, config.udtTypeScript);
  if (lspChannelsForFee.length === 0) {
    throw new Error("Check #4 failed: no ChannelReady UDT channels reported on fnn-lsp");
  }
  if (buyerChannelsForFee.length === 0) {
    throw new Error("Check #4 failed: no ChannelReady UDT channels reported on fnn-buyer");
  }
  for (const ch of buyerChannelsForFee) {
    if (ch.enabled === false) {
      throw new Error(`Check #4 failed: fnn-buyer channel ${ch.channel_id} is disabled (enabled === false)`);
    }
  }
  for (const ch of lspChannelsForFee) {
    if (ch.enabled === false) {
      throw new Error(`Check #4 failed: fnn-lsp channel ${ch.channel_id} is disabled (enabled === false)`);
    }
    if (ch.tlc_fee_proportional_millionths == null) {
      throw new Error(
        `Check #4 failed: fnn-lsp channel ${ch.channel_id} missing tlc_fee_proportional_millionths`,
      );
    }
    const ppm = parseHexBigInt(
      ch.tlc_fee_proportional_millionths,
      `channel ${ch.channel_id} tlc_fee_proportional_millionths`,
    );
    if (ppm !== LSP_FEE_PROPORTIONAL_PPM) {
      throw new Error(
        `Check #4 failed: fnn-lsp channel ${ch.channel_id} tlc_fee_proportional_millionths ${ppm} != ${LSP_FEE_PROPORTIONAL_PPM}`,
      );
    }
    if (ch.tlc_fee_flat != null) {
      const flat = parseHexBigInt(ch.tlc_fee_flat, `channel ${ch.channel_id} tlc_fee_flat`);
      if (flat !== 0n) {
        throw new Error(
          `Check #4 failed: fnn-lsp channel ${ch.channel_id} tlc_fee_flat ${flat} != 0`,
        );
      }
    }
  }
  const publicChannelCount = lspChannelsForFee.filter((ch) => ch.is_public !== false).length;
  const privateChannelCount = lspChannelsForFee.length - publicChannelCount;
  const rawAttrs = Array.isArray(inv1?.invoice?.data?.attrs) ? inv1.invoice.data.attrs : [];
  const routeHints = rawAttrs.filter(
    (a) => a !== null && typeof a === "object" && ("route_hints" in a || "routing_info" in a),
  );
  checks.check4_fee_ceiling_and_route_hints = {
    passed: true,
    max_fee_rate: config.maxFeeRateHex,
    max_fee_amount: maxFeeAmountHex,
    lsp_fee_ppm: LSP_FEE_PROPORTIONAL_PPM.toString(),
    verified_channels: lspChannelsForFee.length,
    buyer_verified_channels: buyerChannelsForFee.length,
    public_channels: publicChannelCount,
    private_channels: privateChannelCount,
    invoice_route_hints_count: routeHints.length,
    hosted_lsp_trampoline_mode: routeHints.length === 0,
  };

  // Check #5: LSP channel fee delta (poll until channel balances reflect settled fee)
  const lspBeforeTotal = sumLocalBalance(lspChannelsBefore, config.udtTypeScript);
  let lastLspChannelsAfter = lspChannelsBefore;
  let lspAfterTotal = lspBeforeTotal;
  let lspNetDelta = 0n;
  try {
    const settledDelta = await pollUntil(
      async () => {
        const rawAfter = await listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs);
        lastLspChannelsAfter = filterReadyUdtChannels(rawAfter, config.udtTypeScript);
        lspAfterTotal = sumLocalBalance(lastLspChannelsAfter, config.udtTypeScript);
        lspNetDelta = lspAfterTotal - lspBeforeTotal;
        if (lspNetDelta === expectedFeeBase) {
          return { done: true, value: lspNetDelta };
        }
        return { done: false };
      },
      {
        timeoutMs: config.pollTimeoutMs,
        intervalMs: config.pollIntervalMs,
        label: `fnn-lsp channel fee delta == ${expectedFeeBase}`,
      },
    );
    lspNetDelta = settledDelta;
  } catch (err) {
    if (err instanceof UnreachableRpcError) {
      throw err;
    }
    const diff = formatChannelSnapshotDiff(lspChannelsBefore, lastLspChannelsAfter);
    throw new Error(
      `Check #5 failed: LSP net local_balance delta ${lspNetDelta} != expected fee ${expectedFeeBase}; diff=${JSON.stringify(diff)}`,
    );
  }
  checks.check5_lsp_channel_fee_delta = {
    passed: true,
    lsp_before_total_base: lspBeforeTotal.toString(),
    lsp_after_total_base: lspAfterTotal.toString(),
    net_delta_base: lspNetDelta.toString(),
    expected_fee_base: expectedFeeBase.toString(),
  };

  // Check #6: Cancel auto-refund (verify debit while Inflight/Received BEFORE cancel, then 100% restoration)
  const rawBuyerChannelsBefore = await listChannels("fnn-buyer", config.buyerRpcUrl, config.rpcTimeoutMs);
  const buyerChannelsBefore = filterReadyUdtChannels(rawBuyerChannelsBefore, config.udtTypeScript);
  const buyerBeforeTotal = sumAvailableLocalBalance(buyerChannelsBefore, config.udtTypeScript);
  const expectedDebitBase = config.testAmountBase + expectedFeeBase;

  const secret2 = generateSecretPair();
  const inv2Params = buildHoldInvoiceParams(
    secret2.paymentHashHex,
    amountHex,
    config.defaultInvoiceExpirySecs,
    config,
    "KagiDrop Day-1 RPC Gate Hold Invoice #2 (Cancel Refund)",
  );
  const inv2 = await callRpc("fnn-seller", config.sellerRpcUrl, "new_invoice", [inv2Params], config.rpcTimeoutMs);
  if (!inv2?.invoice_address) {
    throw new Error("[fnn-seller] new_invoice #2 did not return invoice_address");
  }
  await callRpc(
    "fnn-buyer",
    config.buyerRpcUrl,
    "send_payment",
    [
      {
        invoice: inv2.invoice_address,
        max_fee_amount: maxFeeAmountHex,
        max_fee_rate: config.maxFeeRateHex,
      },
    ],
    config.rpcTimeoutMs,
  );
  await waitForInvoiceStatus(
    "fnn-seller",
    config.sellerRpcUrl,
    secret2.paymentHashHex,
    ["Received"],
    config,
    ["Paid", "Cancelled", "Expired"],
  );
  await waitForPaymentStatus(
    "fnn-buyer",
    config.buyerRpcUrl,
    secret2.paymentHashHex,
    ["Inflight"],
    config,
    ["Success", "Failed"],
  );

  let buyerInflightTotal = buyerBeforeTotal;
  let lastBuyerChannelsInflight = buyerChannelsBefore;
  try {
    await pollUntil(
      async () => {
        const rawInflight = await listChannels("fnn-buyer", config.buyerRpcUrl, config.rpcTimeoutMs);
        lastBuyerChannelsInflight = filterReadyUdtChannels(rawInflight, config.udtTypeScript);
        buyerInflightTotal = sumAvailableLocalBalance(lastBuyerChannelsInflight, config.udtTypeScript);
        return buyerInflightTotal === buyerBeforeTotal - expectedDebitBase
          ? { done: true, value: true }
          : { done: false };
      },
      {
        timeoutMs: config.pollTimeoutMs,
        intervalMs: config.pollIntervalMs,
        label: `fnn-buyer Inflight debit by ${expectedDebitBase}`,
      },
    );
  } catch (err) {
    await callRpc(
      "fnn-seller",
      config.sellerRpcUrl,
      "cancel_invoice",
      [{ payment_hash: secret2.paymentHashHex }],
      config.rpcTimeoutMs,
    ).catch(() => {});
    if (err instanceof UnreachableRpcError) {
      throw err;
    }
    const diff = formatChannelSnapshotDiff(buyerChannelsBefore, lastBuyerChannelsInflight);
    throw new Error(
      `Check #6 failed: Buyer local_balance did not debit by ${expectedDebitBase} while Inflight (${buyerInflightTotal} vs expected ${buyerBeforeTotal - expectedDebitBase}); diff=${JSON.stringify(diff)}`,
    );
  }

  await callRpc(
    "fnn-seller",
    config.sellerRpcUrl,
    "cancel_invoice",
    [{ payment_hash: secret2.paymentHashHex }],
    config.rpcTimeoutMs,
  );
  await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secret2.paymentHashHex, ["Cancelled"], config);
  await waitForPaymentStatus("fnn-buyer", config.buyerRpcUrl, secret2.paymentHashHex, ["Failed"], config, ["Success"]);

  let lastBuyerChannelsAfter = buyerChannelsBefore;
  let buyerAfterTotal = buyerBeforeTotal;
  try {
    await pollUntil(
      async () => {
        const rawAfter = await listChannels("fnn-buyer", config.buyerRpcUrl, config.rpcTimeoutMs);
        lastBuyerChannelsAfter = filterReadyUdtChannels(rawAfter, config.udtTypeScript);
        buyerAfterTotal = sumAvailableLocalBalance(lastBuyerChannelsAfter, config.udtTypeScript);
        return buyerAfterTotal === buyerBeforeTotal ? { done: true, value: true } : { done: false };
      },
      {
        timeoutMs: config.pollTimeoutMs,
        intervalMs: config.pollIntervalMs,
        label: "fnn-buyer 100% cancel refund restoration",
      },
    );
  } catch (err) {
    if (err instanceof UnreachableRpcError) {
      throw err;
    }
    const diff = formatChannelSnapshotDiff(buyerChannelsBefore, lastBuyerChannelsAfter);
    throw new Error(
      `Check #6 failed: Buyer local_balance not 100% restored (${buyerAfterTotal} != ${buyerBeforeTotal}); diff=${JSON.stringify(diff)}`,
    );
  }
  checks.check6_cancel_auto_refund = {
    passed: true,
    buyer_before_total_base: buyerBeforeTotal.toString(),
    inflight_debited_base: (buyerBeforeTotal - buyerInflightTotal).toString(),
    buyer_after_total_base: buyerAfterTotal.toString(),
    refunded_pct: 100,
  };

  // Check #7: Expiry margin calibration via ckb-devnet block rate (40-block window) + live Received TLC inspection
  const tipHex = await callRpc("ckb-devnet", config.ckbRpcUrl, "get_tip_block_number", [], config.rpcTimeoutMs);
  const tipNum = parseHexBigInt(tipHex, "get_tip_block_number");
  if (tipNum < 2n) {
    throw new Error(`Check #7 failed: ckb-devnet tip block number must be >= 2, got ${tipNum}`);
  }
  const prevNum = tipNum > 10n ? tipNum - 10n : 1n;
  const [tipHeader, prevHeader] = await Promise.all([
    callRpc("ckb-devnet", config.ckbRpcUrl, "get_header_by_number", [toHex(tipNum)], config.rpcTimeoutMs),
    callRpc("ckb-devnet", config.ckbRpcUrl, "get_header_by_number", [toHex(prevNum)], config.rpcTimeoutMs),
  ]);
  const tipTsMs = parseHexBigInt(tipHeader?.timestamp, "tipHeader.timestamp");
  const prevTsMs = parseHexBigInt(prevHeader?.timestamp, "prevHeader.timestamp");
  const blockSpan = Number(tipNum - prevNum);
  const observedBlockIntervalSecs =
    blockSpan > 0 ? Number(tipTsMs - prevTsMs) / 1000 / blockSpan : 0;
  if (!Number.isFinite(observedBlockIntervalSecs) || observedBlockIntervalSecs <= 0) {
    throw new Error(
      `Check #7 failed: invalid observed ckb-devnet block interval (${observedBlockIntervalSecs}s)`,
    );
  }

  const finalExpiryDeltaMs = parseHexBigInt(FINAL_EXPIRY_DELTA_MS_HEX, "FINAL_EXPIRY_DELTA_MS_HEX");
  if (finalExpiryDeltaMs < RELEASE_MIN_TLC_EXPIRY_DELTA_MS) {
    throw new Error(
      `Check #7 failed: FINAL_EXPIRY_DELTA_MS (${finalExpiryDeltaMs}ms) is below release MIN_TLC_EXPIRY_DELTA (${RELEASE_MIN_TLC_EXPIRY_DELTA_MS}ms)`,
    );
  }
  const minMarginForBlocks = Math.ceil(observedBlockIntervalSecs * SAFETY_BLOCK_WINDOW);
  if (config.settleSafetyMarginSecs < minMarginForBlocks) {
    throw new Error(
      `Check #7 failed: SETTLE_SAFETY_MARGIN_SECS (${config.settleSafetyMarginSecs}s) is below minimum ${SAFETY_BLOCK_WINDOW}-block safety window (${minMarginForBlocks}s)`,
    );
  }

  // Create a live Received Hold Invoice with active TLCs to inspect real TLC expiry exposure, then cancel cleanly.
  const secretTlc = generateSecretPair();
  const invTlcParams = buildHoldInvoiceParams(
    secretTlc.paymentHashHex,
    amountHex,
    config.defaultInvoiceExpirySecs,
    config,
    "KagiDrop Day-1 RPC Gate Hold Invoice #TLC (Expiry Inspection)",
  );
  const invTlc = await callRpc("fnn-seller", config.sellerRpcUrl, "new_invoice", [invTlcParams], config.rpcTimeoutMs);
  if (!invTlc?.invoice_address) {
    throw new Error("[fnn-seller] new_invoice #TLC did not return invoice_address");
  }
  await callRpc(
    "fnn-buyer",
    config.buyerRpcUrl,
    "send_payment",
    [
      {
        invoice: invTlc.invoice_address,
        max_fee_amount: maxFeeAmountHex,
        max_fee_rate: config.maxFeeRateHex,
      },
    ],
    config.rpcTimeoutMs,
  );
  const inspectedInv = await waitForInvoiceStatus(
    "fnn-seller",
    config.sellerRpcUrl,
    secretTlc.paymentHashHex,
    ["Received"],
    config,
    ["Paid", "Cancelled", "Expired"],
  );
  await waitForPaymentStatus(
    "fnn-buyer",
    config.buyerRpcUrl,
    secretTlc.paymentHashHex,
    ["Inflight"],
    config,
    ["Success", "Failed"],
  );

  const [buyerChannelsTlc, lspChannelsTlc, sellerChannelsTlc] = await Promise.all([
    listChannels("fnn-buyer", config.buyerRpcUrl, config.rpcTimeoutMs),
    listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs),
    listChannels("fnn-seller", config.sellerRpcUrl, config.rpcTimeoutMs),
  ]);
  const activePendingTlcs = [
    ...extractMatchingPendingTlcs(filterReadyUdtChannels(buyerChannelsTlc, config.udtTypeScript), secretTlc.paymentHashHex),
    ...extractMatchingPendingTlcs(filterReadyUdtChannels(lspChannelsTlc, config.udtTypeScript), secretTlc.paymentHashHex),
    ...extractMatchingPendingTlcs(filterReadyUdtChannels(sellerChannelsTlc, config.udtTypeScript), secretTlc.paymentHashHex),
  ];

  const nowSecs = Math.floor(Date.now() / 1000);
  const observedTlcExpiryCandidates = [];
  if (inspectedInv?.tlc_expiry_unix !== undefined) {
    const secs = normalizeTimestampSecs(parseHexBigInt(inspectedInv.tlc_expiry_unix, "tlc_expiry_unix"));
    if (secs !== null) observedTlcExpiryCandidates.push(secs);
  }
  if (inspectedInv?.tlc_expiry !== undefined) {
    const secs = normalizeTimestampSecs(parseHexBigInt(inspectedInv.tlc_expiry, "tlc_expiry"));
    if (secs !== null) observedTlcExpiryCandidates.push(secs);
  }
  for (const tlc of activePendingTlcs) {
    if (tlc.expiry !== undefined) {
      const secs = normalizeTimestampSecs(parseHexBigInt(tlc.expiry, "pending_tlc.expiry"));
      if (secs !== null) observedTlcExpiryCandidates.push(secs);
    }
  }
  const minObservedTlcExpirySecs =
    observedTlcExpiryCandidates.length > 0 ? Math.min(...observedTlcExpiryCandidates) : null;
  if (minObservedTlcExpirySecs === null) {
    await callRpc(
      "fnn-seller",
      config.sellerRpcUrl,
      "cancel_invoice",
      [{ payment_hash: secretTlc.paymentHashHex }],
      config.rpcTimeoutMs,
    ).catch(() => {});
    throw new Error(
      "Check #7 failed: missing active TLC expiry telemetry on Received Hold Invoice and pending_tlcs",
    );
  }
  if (minObservedTlcExpirySecs - nowSecs <= config.settleSafetyMarginSecs) {
    await callRpc(
      "fnn-seller",
      config.sellerRpcUrl,
      "cancel_invoice",
      [{ payment_hash: secretTlc.paymentHashHex }],
      config.rpcTimeoutMs,
    ).catch(() => {});
    throw new Error(
      `Check #7 failed: active TLC expiry (${minObservedTlcExpirySecs}s, remaining=${minObservedTlcExpirySecs - nowSecs}s) is within safety margin (${config.settleSafetyMarginSecs}s)`,
    );
  }

  await callRpc(
    "fnn-seller",
    config.sellerRpcUrl,
    "cancel_invoice",
    [{ payment_hash: secretTlc.paymentHashHex }],
    config.rpcTimeoutMs,
  );
  await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secretTlc.paymentHashHex, ["Cancelled"], config);
  await waitForPaymentStatus("fnn-buyer", config.buyerRpcUrl, secretTlc.paymentHashHex, ["Failed"], config, ["Success"]);

  checks.check7_expiry_margin_calibration = {
    passed: true,
    tip_block: tipNum.toString(),
    prev_block: prevNum.toString(),
    observed_block_interval_secs: Number(observedBlockIntervalSecs.toFixed(3)),
    min_margin_40_blocks_secs: minMarginForBlocks,
    inspected_invoice_status: extractInvoiceStatus(inspectedInv),
    active_pending_tlcs_count: activePendingTlcs.length,
    min_observed_tlc_expiry_unix: minObservedTlcExpirySecs,
    final_expiry_delta_ms: finalExpiryDeltaMs.toString(),
    settle_safety_margin_secs: config.settleSafetyMarginSecs,
  };

  // Check #8: Expired hash reissue check (poll ["Open","Expired"] -> ["Expired"] -> explicit cancel_invoice -> reissue probe)
  const secret3 = generateSecretPair();
  const inv3ShortParams = buildHoldInvoiceParams(
    secret3.paymentHashHex,
    amountHex,
    config.shortInvoiceExpirySecs,
    config,
    "KagiDrop Day-1 RPC Gate Hold Invoice #3 (Short Expiry)",
  );
  await callRpc("fnn-seller", config.sellerRpcUrl, "new_invoice", [inv3ShortParams], config.rpcTimeoutMs);
  await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secret3.paymentHashHex, ["Open", "Expired"], config, [
    "Paid",
    "Cancelled",
  ]);
  await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secret3.paymentHashHex, ["Expired"], config, [
    "Paid",
    "Cancelled",
  ]);

  // Fiber v0.11.0 retains expired invoices until explicitly cleaned up via cancel_invoice.
  let expiredCancelStatus = "cancelled";
  try {
    await callRpc(
      "fnn-seller",
      config.sellerRpcUrl,
      "cancel_invoice",
      [{ payment_hash: secret3.paymentHashHex }],
      config.rpcTimeoutMs,
    );
  } catch (err) {
    if (err instanceof RpcError && /expired|cancelled|canceled|not.?found|cannot cancel/i.test(err.message)) {
      expiredCancelStatus = `benign:${err.message}`;
    } else {
      throw err;
    }
  }

  let enableHoldInvoiceReissue = false;
  let reissueDiagnostic = "reissue_supported";
  const reissueParams = buildHoldInvoiceParams(
    secret3.paymentHashHex,
    amountHex,
    config.defaultInvoiceExpirySecs,
    config,
    "KagiDrop Day-1 RPC Gate Hold Invoice #3 (Reissue Attempt)",
  );
  try {
    const reissued = await callRpc(
      "fnn-seller",
      config.sellerRpcUrl,
      "new_invoice",
      [reissueParams],
      config.rpcTimeoutMs,
    );
    if (!reissued?.invoice_address) {
      throw new Error("[fnn-seller] reissued new_invoice omitted invoice_address");
    }
    await waitForInvoiceStatus("fnn-seller", config.sellerRpcUrl, secret3.paymentHashHex, ["Open"], config, [
      "Expired",
      "Paid",
      "Cancelled",
    ]);
    enableHoldInvoiceReissue = true;
  } catch (err) {
    if (err instanceof RpcError && /already|exist|duplicate|conflict|retained|in.?use/i.test(err.message)) {
      enableHoldInvoiceReissue = false;
      reissueDiagnostic = err.message;
    } else {
      throw err;
    }
  }
  checks.check8_expired_hash_reissue = {
    passed: true,
    expired_cancel_status: expiredCancelStatus,
    enable_hold_invoice_reissue: enableHoldInvoiceReissue,
    diagnostic: reissueDiagnostic,
  };

  const envLines = [
    `SETTLE_SAFETY_MARGIN_SECS=${config.settleSafetyMarginSecs}`,
    `ENABLE_HOLD_INVOICE_REISSUE=${enableHoldInvoiceReissue}`,
  ];

  return {
    ok: true,
    checks,
    env: {
      SETTLE_SAFETY_MARGIN_SECS: String(config.settleSafetyMarginSecs),
      ENABLE_HOLD_INVOICE_REISSUE: String(enableHoldInvoiceReissue),
    },
    envLines,
  };
}

async function main() {
  const args = new Set(process.argv.slice(2));
  const result = await runDay1RpcGate(process.env);
  if (args.has("--json") && !args.has("--env")) {
    process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
    return;
  }
  if (args.has("--env") && !args.has("--json")) {
    for (const line of result.envLines) {
      process.stdout.write(`${line}\n`);
    }
    return;
  }
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
  for (const line of result.envLines) {
    process.stdout.write(`${line}\n`);
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    process.stderr.write(`DAY1_RPC_GATE_FAILED: ${err.message}\n`);
    process.exitCode = 1;
  });
}
