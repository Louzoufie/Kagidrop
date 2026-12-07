import { pathToFileURL } from "node:url";
import {
  CHANNEL_UDT_BASE_UNITS,
  EXPECTED_CURRENCY,
  EXPECTED_FIBER_VERSION,
  LSP_FEE_PROPORTIONAL_PPM,
  callRpc,
  filterReadyUdtChannels,
  isChannelClosedOrClosing,
  isChannelReady,
  listChannels,
  loadRuntimeConfig,
  matchesUdtScript,
  parseHexBigInt,
  pollUntil,
  toHex,
  verifyUniformNodes,
} from "./day1-rpc-gate.mjs";

const UNDIALABLE_PREFIXES = [
  "/ip4/0.0.0.0/",
  "/ip4/127.0.0.1/",
  "/ip4/169.254.",
  "/ip6/::/",
  "/ip6/::1/",
];
const IPV6_LINK_LOCAL_RE = /^\/ip6\/fe[89ab][0-9a-f]:/i;
const IPV4_LITERAL_RE = /^(?:\d{1,3}\.){3}\d{1,3}$/;
const NON_EMPTY_P2P_RE = /\/p2p\/[^/\s]+/;

function isUndialableAddress(addr) {
  const lower = addr.toLowerCase();
  return UNDIALABLE_PREFIXES.some((prefix) => lower.startsWith(prefix)) || IPV6_LINK_LOCAL_RE.test(addr);
}

function channelTotalCapacity(ch) {
  return (
    parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") +
    parseHexBigInt(ch.remote_balance ?? "0x0", "remote_balance")
  );
}

export function extractDialAddress(nodeInfo, fallbackHost) {
  const addresses = Array.isArray(nodeInfo?.addresses) ? nodeInfo.addresses : [];
  for (const addr of addresses) {
    if (typeof addr !== "string") continue;
    if (!NON_EMPTY_P2P_RE.test(addr)) continue;
    if (!isUndialableAddress(addr)) {
      return addr;
    }
  }
  const hostProto = IPV4_LITERAL_RE.test(fallbackHost) ? "ip4" : "dns4";
  for (const addr of addresses) {
    if (typeof addr !== "string") continue;
    const p2pMatch = addr.match(/\/p2p\/[^/\s]+/);
    if (p2pMatch) {
      return `/${hostProto}/${fallbackHost}/tcp/8228${p2pMatch[0]}`;
    }
  }
  throw new Error(`Cannot derive dialable p2p address for ${fallbackHost} from ${JSON.stringify(addresses)}`);
}

async function ensurePeerConnected(sourceName, sourceUrl, targetInfo, fallbackHost, timeoutMs) {
  const peersRes = await callRpc(sourceName, sourceUrl, "list_peers", [], timeoutMs);
  const peers = Array.isArray(peersRes?.peers) ? peersRes.peers : [];
  if (peers.some((p) => p.pubkey === targetInfo.pubkey)) {
    return;
  }
  const address = extractDialAddress(targetInfo, fallbackHost);
  await callRpc(sourceName, sourceUrl, "connect_peer", [{ address }], timeoutMs);
}

function findMatchingExistingChannel(channels, toPubkey, amountBase, udtTypeScript) {
  const readyMatches = channels.filter(
    (ch) =>
      ch.pubkey === toPubkey &&
      isChannelReady(ch) &&
      ch.enabled !== false &&
      matchesUdtScript(ch, udtTypeScript) &&
      channelTotalCapacity(ch) >= amountBase,
  );
  const outboundFunded = readyMatches.find(
    (ch) => parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") >= amountBase,
  );
  if (outboundFunded) {
    return outboundFunded;
  }
  // If both directional channels already exist (>= 2 ready channels with sufficient capacity),
  // reuse the channel with the highest local_balance rather than opening duplicate channels after payments.
  if (readyMatches.length >= 2) {
    return [...readyMatches].sort((a, b) => {
      const la = parseHexBigInt(a.local_balance ?? "0x0", "local_balance");
      const lb = parseHexBigInt(b.local_balance ?? "0x0", "local_balance");
      if (la === lb) return String(a.channel_id).localeCompare(String(b.channel_id));
      return lb > la ? 1 : -1;
    })[0];
  }
  return null;
}

async function openDirectionalChannelIfNeeded(
  fromName,
  fromUrl,
  toPubkey,
  amountBase,
  udtTypeScript,
  config,
) {
  const existing = await listChannels(fromName, fromUrl, config.rpcTimeoutMs);
  const match = findMatchingExistingChannel(existing, toPubkey, amountBase, udtTypeScript);
  if (match) {
    return { readyChannelId: match.channel_id, openedChannelId: null };
  }

  const pending = existing.find(
    (ch) =>
      ch.pubkey === toPubkey &&
      !isChannelReady(ch) &&
      !isChannelClosedOrClosing(ch) &&
      ch.enabled !== false &&
      matchesUdtScript(ch, udtTypeScript) &&
      parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") >= amountBase,
  );
  let openedChannelId = pending?.channel_id ?? null;
  if (!pending) {
    const opened = await callRpc(
      fromName,
      fromUrl,
      "open_channel",
      [
        {
          pubkey: toPubkey,
          funding_amount: toHex(amountBase),
          public: true,
          funding_udt_type_script: udtTypeScript,
        },
      ],
      config.rpcTimeoutMs,
    );
    openedChannelId = opened?.channel_id ?? opened?.temporary_channel_id ?? null;
  }
  return { readyChannelId: null, openedChannelId };
}

async function waitForDirectionalChannelReady(
  fromName,
  fromUrl,
  toPubkey,
  amountBase,
  udtTypeScript,
  state,
  config,
) {
  if (state.readyChannelId) {
    return state.readyChannelId;
  }

  const readyChannel = await pollUntil(
    async () => {
      const channels = await listChannels(fromName, fromUrl, config.rpcTimeoutMs);
      const found =
        (state.openedChannelId
          ? channels.find(
              (ch) =>
                ch.channel_id === state.openedChannelId &&
                isChannelReady(ch) &&
                ch.enabled !== false &&
                matchesUdtScript(ch, udtTypeScript),
            )
          : null) ??
        channels.find(
          (ch) =>
            ch.pubkey === toPubkey &&
            isChannelReady(ch) &&
            ch.enabled !== false &&
            matchesUdtScript(ch, udtTypeScript) &&
            parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") >= amountBase,
        );
      return found ? { done: true, value: found } : { done: false };
    },
    {
      timeoutMs: config.pollTimeoutMs,
      intervalMs: config.pollIntervalMs,
      label: `${fromName} -> ${toPubkey} ChannelReady`,
    },
  );
  return readyChannel.channel_id;
}

export async function bootstrapFiberTrio(env = process.env) {
  const config = loadRuntimeConfig(env);
  const channelAmountBase =
    env.BOOTSTRAP_CHANNEL_UDT_BASE && env.BOOTSTRAP_CHANNEL_UDT_BASE.trim()
      ? parseHexBigInt(env.BOOTSTRAP_CHANNEL_UDT_BASE, "BOOTSTRAP_CHANNEL_UDT_BASE")
      : CHANNEL_UDT_BASE_UNITS;
  if (channelAmountBase <= 0n) {
    throw new Error(`Invalid BOOTSTRAP_CHANNEL_UDT_BASE: must be > 0, got ${channelAmountBase}`);
  }

  const nodeInfos = await verifyUniformNodes(config);
  const buyerInfo = nodeInfos["fnn-buyer"];
  const lspInfo = nodeInfos["fnn-lsp"];
  const sellerInfo = nodeInfos["fnn-seller"];

  await ensurePeerConnected("fnn-buyer", config.buyerRpcUrl, lspInfo, "fnn-lsp", config.rpcTimeoutMs);
  await ensurePeerConnected("fnn-lsp", config.lspRpcUrl, sellerInfo, "fnn-seller", config.rpcTimeoutMs);

  // Open channels sequentially to avoid UTXO live-cell contention on fnn-lsp, then await ChannelReady in parallel.
  const specs = [
    ["buyerToLsp", "fnn-buyer", config.buyerRpcUrl, lspInfo.pubkey],
    ["lspToBuyer", "fnn-lsp", config.lspRpcUrl, buyerInfo.pubkey],
    ["lspToSeller", "fnn-lsp", config.lspRpcUrl, sellerInfo.pubkey],
    ["sellerToLsp", "fnn-seller", config.sellerRpcUrl, lspInfo.pubkey],
  ];
  const openedStates = [];
  for (const [key, fromName, fromUrl, toPubkey] of specs) {
    const state = await openDirectionalChannelIfNeeded(
      fromName,
      fromUrl,
      toPubkey,
      channelAmountBase,
      config.udtTypeScript,
      config,
    );
    openedStates.push([key, fromName, fromUrl, toPubkey, state]);
  }
  const readyEntries = await Promise.all(
    openedStates.map(async ([key, fromName, fromUrl, toPubkey, state]) => [
      key,
      await waitForDirectionalChannelReady(
        fromName,
        fromUrl,
        toPubkey,
        channelAmountBase,
        config.udtTypeScript,
        state,
        config,
      ),
    ]),
  );
  const channelIds = Object.fromEntries(readyEntries);
  const expectedChannelIds = [...new Set(Object.values(channelIds))];

  // Wait until fnn-lsp sees all directional channels in ChannelReady before applying update_channel
  const readyLspChannels = await pollUntil(
    async () => {
      const raw = await listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs);
      const readyUdt = filterReadyUdtChannels(raw, config.udtTypeScript);
      const readyIds = new Set(readyUdt.map((ch) => ch.channel_id));
      return expectedChannelIds.every((id) => readyIds.has(id))
        ? { done: true, value: readyUdt }
        : { done: false };
    },
    {
      timeoutMs: config.pollTimeoutMs,
      intervalMs: config.pollIntervalMs,
      label: "fnn-lsp all 4 channels ChannelReady",
    },
  );

  // Decision 2A: proportional-only tlc_fee_proportional_millionths: "0x3a98" without tlc_fee_flat
  const feePpmHex = toHex(LSP_FEE_PROPORTIONAL_PPM);
  const targetUpdateIds = [...new Set([...expectedChannelIds, ...readyLspChannels.map((c) => c.channel_id)])];
  const updatedChannelIds = [];

  for (const channelId of targetUpdateIds) {
    const updateParams = {
      channel_id: channelId,
      enabled: true,
      tlc_fee_proportional_millionths: feePpmHex,
    };
    await callRpc("fnn-lsp", config.lspRpcUrl, "update_channel", [updateParams], config.rpcTimeoutMs);
    updatedChannelIds.push(channelId);
  }

  const verifiedLspChannels = await listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs);
  const byId = new Map(verifiedLspChannels.map((ch) => [ch.channel_id, ch]));
  for (const channelId of targetUpdateIds) {
    const ch = byId.get(channelId);
    if (!ch || !isChannelReady(ch)) {
      throw new Error(`[fnn-lsp] expected channel ${channelId} to be ChannelReady after update_channel`);
    }
    if (ch.enabled === false) {
      throw new Error(`[fnn-lsp] channel ${channelId} reported enabled === false after update_channel`);
    }
    if (ch.tlc_fee_proportional_millionths == null) {
      throw new Error(`[fnn-lsp] channel ${channelId} missing tlc_fee_proportional_millionths`);
    }
    const ppm = parseHexBigInt(
      ch.tlc_fee_proportional_millionths,
      `channel ${channelId} tlc_fee_proportional_millionths`,
    );
    if (ppm !== LSP_FEE_PROPORTIONAL_PPM) {
      throw new Error(
        `[fnn-lsp] channel ${channelId} failed fee update: expected ${LSP_FEE_PROPORTIONAL_PPM}, got ${ppm}`,
      );
    }
    if (
      ch.tlc_fee_flat != null &&
      parseHexBigInt(ch.tlc_fee_flat, `channel ${channelId} tlc_fee_flat`) !== 0n
    ) {
      throw new Error(
        `[fnn-lsp] channel ${channelId} expected zero flat fee, got ${ch.tlc_fee_flat}`,
      );
    }
  }

  return {
    ok: true,
    version: EXPECTED_FIBER_VERSION,
    currency: EXPECTED_CURRENCY,
    channelAmountBaseHex: toHex(channelAmountBase),
    lspFeeProportionalHex: feePpmHex,
    channelIds,
    updatedChannelIds,
  };
}

async function main() {
  const result = await bootstrapFiberTrio(process.env);
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    process.stderr.write(`BOOTSTRAP_FIBER_TRIO_FAILED: ${err.message}\n`);
    process.exitCode = 1;
  });
}
