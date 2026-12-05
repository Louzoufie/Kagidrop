import { pathToFileURL } from "node:url";
import {
  CHANNEL_UDT_BASE_UNITS,
  EXPECTED_CURRENCY,
  EXPECTED_FIBER_VERSION,
  LSP_FEE_PROPORTIONAL_PPM,
  callRpc,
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

const LOOPBACK_OR_WILDCARD_PREFIXES = ["/ip4/0.0.0.0/", "/ip4/127.0.0.1/", "/ip6/::/", "/ip6/::1/"];

export function extractDialAddress(nodeInfo, fallbackHost) {
  const addresses = Array.isArray(nodeInfo?.addresses) ? nodeInfo.addresses : [];
  for (const addr of addresses) {
    if (typeof addr !== "string") continue;
    if (!LOOPBACK_OR_WILDCARD_PREFIXES.some((prefix) => addr.startsWith(prefix))) {
      return addr;
    }
  }
  for (const addr of addresses) {
    if (typeof addr !== "string") continue;
    const p2pIdx = addr.indexOf("/p2p/");
    if (p2pIdx >= 0) {
      return `/ip4/${fallbackHost}/tcp/8228${addr.slice(p2pIdx)}`;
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

async function ensureDirectionalChannel(
  fromName,
  fromUrl,
  toPubkey,
  amountBase,
  udtTypeScript,
  config,
) {
  const existing = await listChannels(fromName, fromUrl, config.rpcTimeoutMs);
  const match = existing.find(
    (ch) =>
      ch.pubkey === toPubkey &&
      isChannelReady(ch) &&
      matchesUdtScript(ch, udtTypeScript) &&
      parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") >= amountBase,
  );
  if (match) {
    return match.channel_id;
  }

  const pending = existing.find(
    (ch) =>
      ch.pubkey === toPubkey &&
      !isChannelReady(ch) &&
      !isChannelClosedOrClosing(ch) &&
      matchesUdtScript(ch, udtTypeScript) &&
      parseHexBigInt(ch.local_balance ?? "0x0", "local_balance") >= amountBase,
  );
  if (!pending) {
    await callRpc(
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
  }

  const readyChannel = await pollUntil(
    async () => {
      const channels = await listChannels(fromName, fromUrl, config.rpcTimeoutMs);
      const found = channels.find(
        (ch) =>
          ch.pubkey === toPubkey &&
          isChannelReady(ch) &&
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

  const channelIds = {
    buyerToLsp: await ensureDirectionalChannel(
      "fnn-buyer",
      config.buyerRpcUrl,
      lspInfo.pubkey,
      channelAmountBase,
      config.udtTypeScript,
      config,
    ),
    lspToBuyer: await ensureDirectionalChannel(
      "fnn-lsp",
      config.lspRpcUrl,
      buyerInfo.pubkey,
      channelAmountBase,
      config.udtTypeScript,
      config,
    ),
    lspToSeller: await ensureDirectionalChannel(
      "fnn-lsp",
      config.lspRpcUrl,
      sellerInfo.pubkey,
      channelAmountBase,
      config.udtTypeScript,
      config,
    ),
    sellerToLsp: await ensureDirectionalChannel(
      "fnn-seller",
      config.sellerRpcUrl,
      lspInfo.pubkey,
      channelAmountBase,
      config.udtTypeScript,
      config,
    ),
  };

  const expectedChannelIds = Object.values(channelIds);

  // Wait until fnn-lsp sees all 4 channels in ChannelReady before applying update_channel
  await pollUntil(
    async () => {
      const channels = await listChannels("fnn-lsp", config.lspRpcUrl, config.rpcTimeoutMs);
      const readyIds = new Set(channels.filter((ch) => isChannelReady(ch)).map((ch) => ch.channel_id));
      return expectedChannelIds.every((id) => readyIds.has(id))
        ? { done: true, value: true }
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
  const updatedChannelIds = [];

  for (const channelId of expectedChannelIds) {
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
  for (const channelId of expectedChannelIds) {
    const ch = byId.get(channelId);
    if (!ch || !isChannelReady(ch)) {
      throw new Error(`[fnn-lsp] expected channel ${channelId} to be ChannelReady after update_channel`);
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
