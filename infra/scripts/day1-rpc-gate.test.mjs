import test from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import http from "node:http";
import { dirname, resolve } from "node:path";
import { execFile } from "node:child_process";
import { promisify } from "node:util";
import { fileURLToPath } from "node:url";

import { bootstrapFiberTrio, extractDialAddress } from "./bootstrap-fiber-trio.mjs";
import {
  CHANNEL_UDT_BASE_UNITS,
  DEFAULT_UDT_TYPE_SCRIPT,
  EXPECTED_FIBER_IMAGE_DIGEST,
  EXPECTED_FIBER_VERSION,
  FINAL_EXPIRY_DELTA_MS_HEX,
  LSP_FEE_PROPORTIONAL_PPM,
  callRpc,
  ceilLspFee,
  filterReadyUdtChannels,
  loadRuntimeConfig,
  matchesUdtScript,
  parseHexBigInt,
  pollUntil,
  runDay1RpcGate,
  sumAvailableLocalBalance,
  sumLocalBalance,
  toHex,
} from "./day1-rpc-gate.mjs";

const execFileAsync = promisify(execFile);
const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "../..");

function sha256Hex(hexWithPrefix) {
  const buf = Buffer.from(hexWithPrefix.slice(2), "hex");
  return `0x${createHash("sha256").update(buf).digest("hex")}`;
}

function startHttpRpcServer(handler, rawOverride) {
  return new Promise((resolveServer) => {
    const server = http.createServer((req, res) => {
      if (req.method !== "POST") {
        res.statusCode = 405;
        res.end();
        return;
      }
      let raw = "";
      req.on("data", (chunk) => {
        raw += chunk;
      });
      req.on("end", () => {
        if (rawOverride) {
          res.setHeader("content-type", "application/json");
          res.end(rawOverride());
          return;
        }
        let reqBody;
        try {
          reqBody = JSON.parse(raw);
        } catch {
          res.statusCode = 400;
          res.end(JSON.stringify({ jsonrpc: "2.0", id: null, error: { code: -32700, message: "Parse error" } }));
          return;
        }
        Promise.resolve()
          .then(() => handler(reqBody.method, reqBody.params ?? []))
          .then((result) => {
            res.setHeader("content-type", "application/json");
            res.end(JSON.stringify({ jsonrpc: "2.0", id: reqBody.id ?? 1, result }));
          })
          .catch((err) => {
            res.setHeader("content-type", "application/json");
            res.end(
              JSON.stringify({
                jsonrpc: "2.0",
                id: reqBody.id ?? 1,
                error: { code: err.code ?? -32000, message: err.message },
              }),
            );
          });
      });
    });
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      resolveServer({
        url: `http://127.0.0.1:${addr.port}`,
        close: () => new Promise((done) => server.close(() => done())),
      });
    });
  });
}

function rpcErr(message, code = -32602) {
  const err = new Error(message);
  err.code = code;
  return err;
}

async function createMockFiberTrio(options = {}) {
  const defaultChainHash = "0x" + "aa".repeat(32);
  const udtScript = options.udtTypeScript ?? DEFAULT_UDT_TYPE_SCRIPT;
  const state = {
    nodes: {
      buyer: {
        pubkey: "02" + "11".repeat(32),
        peerId: "QmBuyerPeer111111111111111111111111111111111",
        version: options.buyerVersion ?? EXPECTED_FIBER_VERSION,
        imageDigest: options.buyerImageDigest ?? EXPECTED_FIBER_IMAGE_DIGEST,
        currency: options.buyerCurrency ?? "Fibt",
        chainHash: options.buyerChainHash ?? defaultChainHash,
        addresses: options.buyerAddresses,
        peers: new Set(),
        channels: [],
      },
      lsp: {
        pubkey: "02" + "22".repeat(32),
        peerId: "QmLspPeer22222222222222222222222222222222222",
        version: options.lspVersion ?? EXPECTED_FIBER_VERSION,
        imageDigest: options.lspImageDigest ?? EXPECTED_FIBER_IMAGE_DIGEST,
        currency: options.lspCurrency ?? "Fibt",
        chainHash: options.lspChainHash ?? defaultChainHash,
        addresses: options.lspAddresses,
        peers: new Set(),
        channels: [],
      },
      seller: {
        pubkey: "02" + "33".repeat(32),
        peerId: "QmSellerPeer33333333333333333333333333333333",
        version: options.sellerVersion ?? EXPECTED_FIBER_VERSION,
        imageDigest: options.sellerImageDigest ?? EXPECTED_FIBER_IMAGE_DIGEST,
        currency: options.sellerCurrency ?? "Fibt",
        chainHash: options.sellerChainHash ?? defaultChainHash,
        addresses: options.sellerAddresses,
        peers: new Set(),
        channels: [],
      },
    },
    invoices: new Map(),
    invoiceByAddress: new Map(),
    payments: new Map(),
    channelSeq: 1,
    connectPeerPayloads: [],
    openChannelPayloads: [],
    updateChannelPayloads: [],
    newInvoicePayloads: [],
    sendPaymentPayloads: [],
    cancelInvoicePayloads: [],
  };

  function nodeByPubkey(pubkey) {
    return Object.entries(state.nodes).find(([, n]) => n.pubkey === pubkey);
  }

  function refreshExpiredInvoices() {
    const now = Date.now();
    for (const inv of state.invoices.values()) {
      if (inv.status === "Open" && now >= inv.expiresAtMs) {
        inv.status = "Expired";
      }
    }
  }

  function refreshReadyChannels() {
    const now = Date.now();
    for (const node of Object.values(state.nodes)) {
      for (const ch of node.channels) {
        if (ch.readyAtMs && now >= ch.readyAtMs && ch.state?.state_name === "AwaitingTxConfirmations") {
          ch.state = { state_name: "ChannelReady" };
        }
      }
    }
  }

  function createPrebootstrappedChannels() {
    const capHex = toHex(CHANNEL_UDT_BASE_UNITS);
    const pairs = [
      ["buyer", "lsp"],
      ["lsp", "buyer"],
      ["lsp", "seller"],
      ["seller", "lsp"],
    ];
    for (const [fromName, toName] of pairs) {
      const chId = `0x${String(state.channelSeq++).padStart(64, "0")}`;
      const fromNode = state.nodes[fromName];
      const toNode = state.nodes[toName];
      const isDisabledLsp = options.disableLspChannel && fromName === "lsp";
      const isDisabledBuyer = options.disableBuyerChannel && fromName === "buyer";
      fromNode.channels.push({
        channel_id: chId,
        pubkey: toNode.pubkey,
        is_public: true,
        enabled: !(isDisabledLsp || isDisabledBuyer),
        state: { state_name: "ChannelReady" },
        funding_udt_type_script: udtScript,
        local_balance: capHex,
        remote_balance: "0x0",
        pending_tlcs: [],
        tlc_fee_proportional_millionths: fromName === "lsp" ? toHex(LSP_FEE_PROPORTIONAL_PPM) : "0x0",
        tlc_fee_flat: options.nullFeeFlat ? null : "0x0",
      });
      toNode.channels.push({
        channel_id: chId,
        pubkey: fromNode.pubkey,
        is_public: true,
        enabled: true,
        state: { state_name: "ChannelReady" },
        funding_udt_type_script: udtScript,
        local_balance: "0x0",
        remote_balance: capHex,
        pending_tlcs: [],
        tlc_fee_proportional_millionths: toName === "lsp" ? toHex(LSP_FEE_PROPORTIONAL_PPM) : "0x0",
        tlc_fee_flat: options.nullFeeFlat ? null : "0x0",
      });
    }

    if (options.injectNonUdtChannels) {
      const foreignUdt = {
        code_hash: "0x" + "77".repeat(32),
        hash_type: "type",
        args: "0xdead",
      };
      state.nodes.buyer.channels.push({
        channel_id: "0x" + "c1".repeat(32),
        pubkey: state.nodes.lsp.pubkey,
        is_public: true,
        enabled: true,
        state: { state_name: "ChannelReady" },
        funding_udt_type_script: null,
        local_balance: capHex,
        remote_balance: "0x0",
        pending_tlcs: [],
        tlc_fee_proportional_millionths: "0x0",
      });
      state.nodes.lsp.channels.push({
        channel_id: "0x" + "c2".repeat(32),
        pubkey: state.nodes.seller.pubkey,
        is_public: true,
        enabled: true,
        state: { state_name: "ChannelReady" },
        funding_udt_type_script: foreignUdt,
        local_balance: capHex,
        remote_balance: "0x0",
        pending_tlcs: [],
        tlc_fee_proportional_millionths: "0x0",
      });
    }
  }

  if (options.prebootstrapped !== false) {
    createPrebootstrappedChannels();
  }

  const servers = {};

  function makeNodeHandler(nodeName) {
    return (method, params) => {
      const node = state.nodes[nodeName];
      const p0 = params[0] ?? {};

      switch (method) {
        case "node_info":
          return {
            version: node.version,
            image_digest: node.imageDigest,
            currency: node.currency,
            pubkey: node.pubkey,
            node_id: node.pubkey,
            addresses: node.addresses ?? [`/ip4/127.0.0.1/tcp/8228/p2p/${node.peerId}`],
            chain_hash: node.chainHash,
          };

        case "list_peers":
          return {
            peers: [...node.peers].map((pubkey) => ({ pubkey })),
          };

        case "connect_peer": {
          state.connectPeerPayloads.push({ from: nodeName, address: p0.address });
          const addr = p0.address ?? "";
          const found = Object.entries(state.nodes).find(([, n]) => addr.includes(n.peerId));
          if (!found) throw rpcErr(`unknown peer address ${addr}`);
          const [, match] = found;
          node.peers.add(match.pubkey);
          match.peers.add(node.pubkey);
          return {};
        }

        case "list_channels":
          refreshReadyChannels();
          return { channels: node.channels };

        case "open_channel": {
          state.openChannelPayloads.push({ from: nodeName, ...p0 });
          const found = nodeByPubkey(p0.pubkey);
          if (!found) throw rpcErr(`unknown pubkey ${p0.pubkey}`);
          const [peerName, peerNode] = found;
          const channelId = `0x${String(state.channelSeq++).padStart(64, "0")}`;
          const amountHex = p0.funding_amount;
          const delayMs = options.channelReadyDelayMs ?? 0;
          const initialState =
            delayMs > 0 ? { state_name: "AwaitingTxConfirmations" } : { state_name: "ChannelReady" };
          const readyAtMs = delayMs > 0 ? Date.now() + delayMs : 0;
          const tlcFeeFlat = options.nullFeeFlat ? null : "0x0";

          node.channels.push({
            channel_id: channelId,
            pubkey: peerNode.pubkey,
            is_public: p0.public !== false,
            enabled: true,
            state: initialState,
            readyAtMs,
            funding_udt_type_script: p0.funding_udt_type_script,
            local_balance: amountHex,
            remote_balance: "0x0",
            pending_tlcs: [],
            tlc_fee_proportional_millionths: "0x0",
            tlc_fee_flat: tlcFeeFlat,
          });
          peerNode.channels.push({
            channel_id: channelId,
            pubkey: node.pubkey,
            is_public: p0.public !== false,
            enabled: true,
            state: initialState,
            readyAtMs,
            funding_udt_type_script: p0.funding_udt_type_script,
            local_balance: "0x0",
            remote_balance: amountHex,
            pending_tlcs: [],
            tlc_fee_proportional_millionths: "0x0",
            tlc_fee_flat: tlcFeeFlat,
          });
          return { temporary_channel_id: channelId, peer: peerName };
        }

        case "update_channel": {
          state.updateChannelPayloads.push(p0);
          if ("tlc_fee_flat" in p0) {
            throw rpcErr("update_channel v0.11.0 does not accept tlc_fee_flat");
          }
          const ch = node.channels.find((c) => c.channel_id === p0.channel_id);
          if (!ch) throw rpcErr(`channel ${p0.channel_id} not found`);
          if (p0.tlc_fee_proportional_millionths !== undefined) {
            ch.tlc_fee_proportional_millionths = p0.tlc_fee_proportional_millionths;
          }
          if (options.forceDisabledAfterUpdate) {
            ch.enabled = false;
          } else if (p0.enabled !== undefined) {
            ch.enabled = p0.enabled;
          }
          return {};
        }

        case "new_invoice": {
          refreshExpiredInvoices();
          state.newInvoicePayloads.push(p0);
          if ("payment_preimage" in p0) {
            throw rpcErr("Hold Invoice MUST omit payment_preimage");
          }
          if (p0.currency !== "Fibt") {
            throw rpcErr(`expected currency Fibt, got ${p0.currency}`);
          }
          if (p0.hash_algorithm !== "sha256") {
            throw rpcErr(`expected hash_algorithm sha256, got ${p0.hash_algorithm}`);
          }
          if (p0.final_expiry_delta !== FINAL_EXPIRY_DELTA_MS_HEX) {
            throw rpcErr(`expected final_expiry_delta ${FINAL_EXPIRY_DELTA_MS_HEX}, got ${p0.final_expiry_delta}`);
          }
          if (!/^0x[0-9a-f]{64}$/.test(p0.payment_hash ?? "")) {
            throw rpcErr(`invalid payment_hash ${p0.payment_hash}`);
          }
          if (state.invoices.has(p0.payment_hash)) {
            if (options.reissueRpcError) {
              throw rpcErr(options.reissueRpcError);
            }
            if (!options.allowReissue) {
              throw rpcErr(`invoice already retained for payment_hash ${p0.payment_hash}`);
            }
          }

          const amountBase = parseHexBigInt(p0.amount, "new_invoice.amount");
          const expirySecs = Number(parseHexBigInt(p0.expiry ?? "0x15180", "new_invoice.expiry"));
          const immediateExpired =
            options.immediateExpireShortInvoice && expirySecs <= 2 ? 0 : expirySecs * 1000;
          const invoiceAddress = `fibt1_${p0.payment_hash.slice(2, 18)}_${Date.now()}`;
          const record = {
            payment_hash: p0.payment_hash,
            amountBase,
            status: immediateExpired === 0 ? "Expired" : "Open",
            invoice_address: invoiceAddress,
            udt_type_script: p0.udt_type_script,
            expiresAtMs: Date.now() + immediateExpired,
            tlcExpirySecs: null,
          };
          state.invoices.set(p0.payment_hash, record);
          state.invoiceByAddress.set(invoiceAddress, record);
          return {
            invoice_address: invoiceAddress,
            invoice: {
              currency: p0.currency,
              amount: p0.amount,
              data: {
                payment_hash: p0.payment_hash,
                attrs: options.primitiveAttrs
                  ? ["primitive-attr"]
                  : options.hostedLspNoRouteHints
                    ? [{ description: p0.description ?? "" }]
                    : [{ description: p0.description ?? "" }],
              },
            },
          };
        }

        case "get_invoice": {
          refreshExpiredInvoices();
          const inv = state.invoices.get(p0.payment_hash);
          if (!inv) throw rpcErr(`invoice not found: ${p0.payment_hash}`);
          const res = {
            status: inv.status,
            invoice_address: inv.invoice_address,
            invoice: {
              currency: "Fibt",
              amount: toHex(inv.amountBase),
              data: { payment_hash: inv.payment_hash },
            },
          };
          if (inv.tlcExpirySecs !== null && !options.omitTlcExpiry) {
            res.tlc_expiry_unix = toHex(BigInt(inv.tlcExpirySecs));
          }
          return res;
        }

        case "send_payment": {
          state.sendPaymentPayloads.push(p0);
          if (options.rejectFeeCeiling) {
            throw rpcErr("Fee ceiling rejected by router");
          }
          const inv = state.invoiceByAddress.get(p0.invoice);
          if (!inv) throw rpcErr(`unknown invoice ${p0.invoice}`);
          const maxFeeRate = parseHexBigInt(p0.max_fee_rate ?? "0x0", "max_fee_rate");
          if (maxFeeRate < 0x10n) {
            throw rpcErr(`max_fee_rate too low: ${p0.max_fee_rate}`);
          }
          const feeBase = ceilLspFee(inv.amountBase);
          const maxFeeAmount = parseHexBigInt(p0.max_fee_amount ?? "0x0", "max_fee_amount");
          if (maxFeeAmount < feeBase) {
            throw rpcErr(`max_fee_amount ${maxFeeAmount} < fee ${feeBase}`);
          }

          if (options.autoSettleInvoice) {
            inv.status = "Paid";
            state.payments.set(inv.payment_hash, {
              payment_hash: inv.payment_hash,
              status: "Success",
              amountBase: inv.amountBase,
              feeBase,
              payment_preimage: "0x" + "00".repeat(32),
            });
            return { payment_hash: inv.payment_hash, status: "Success" };
          }

          const buyerCh = state.nodes.buyer.channels.find(
            (c) =>
              c.pubkey === state.nodes.lsp.pubkey &&
              c.state?.state_name === "ChannelReady" &&
              matchesUdtScript(c, inv.udt_type_script) &&
              parseHexBigInt(c.local_balance) >= inv.amountBase + feeBase,
          );
          if (!buyerCh) throw rpcErr("Buyer insufficient UDT balance");
          if (!options.skipDebit) {
            if (options.useOfferedTlcBalance) {
              buyerCh.offered_tlc_balance = toHex(
                parseHexBigInt(buyerCh.offered_tlc_balance ?? "0x0") + inv.amountBase + feeBase,
              );
            } else {
              buyerCh.local_balance = toHex(parseHexBigInt(buyerCh.local_balance) - (inv.amountBase + feeBase));
            }
          }

          const tlcOffset = options.tlcExpiryOffsetSecs ?? 3600;
          const tlcExpirySecs = Math.floor(Date.now() / 1000) + tlcOffset;
          inv.tlcExpirySecs = tlcExpirySecs;
          buyerCh.pending_tlcs.push({
            payment_hash: inv.payment_hash,
            amount: toHex(inv.amountBase + feeBase),
            ...(options.omitTlcExpiry ? {} : { expiry: toHex(BigInt(Math.max(0, tlcExpirySecs))) }),
          });

          inv.status = "Received";
          state.payments.set(inv.payment_hash, {
            payment_hash: inv.payment_hash,
            status: "Inflight",
            amountBase: inv.amountBase,
            feeBase,
            buyerChannelId: buyerCh.channel_id,
            payment_preimage: null,
          });
          return { payment_hash: inv.payment_hash, status: "Inflight" };
        }

        case "get_payment": {
          const pay = state.payments.get(p0.payment_hash);
          if (!pay) throw rpcErr(`payment not found: ${p0.payment_hash}`);
          return {
            payment_hash: pay.payment_hash,
            status: pay.status,
            fee: toHex(pay.feeBase),
            ...(pay.payment_preimage ? { payment_preimage: pay.payment_preimage } : {}),
          };
        }

        case "settle_invoice": {
          const inv = state.invoices.get(p0.payment_hash);
          if (!inv) throw rpcErr(`invoice not found: ${p0.payment_hash}`);
          if (inv.status !== "Received") throw rpcErr(`invoice not in Received state: ${inv.status}`);
          if (sha256Hex(p0.payment_preimage) !== p0.payment_hash) {
            throw rpcErr("preimage hash mismatch");
          }

          const pay = state.payments.get(p0.payment_hash);
          inv.status = "Paid";
          pay.status = "Success";
          pay.payment_preimage = options.corruptPreimage
            ? "0x" + "ff".repeat(32)
            : p0.payment_preimage;
          if (options.corruptFee) {
            pay.feeBase = pay.feeBase + 123n;
          }

          const lspFromBuyer = state.nodes.lsp.channels.find((c) => c.channel_id === pay.buyerChannelId);
          const buyerCh = state.nodes.buyer.channels.find((c) => c.channel_id === pay.buyerChannelId);
          const lspToSeller = state.nodes.lsp.channels.find(
            (c) =>
              c.pubkey === state.nodes.seller.pubkey &&
              matchesUdtScript(c, inv.udt_type_script) &&
              parseHexBigInt(c.local_balance) >= inv.amountBase,
          );
          const sellerCh = state.nodes.seller.channels.find((c) => c.channel_id === lspToSeller.channel_id);

          buyerCh.pending_tlcs = buyerCh.pending_tlcs.filter((t) => t.payment_hash !== inv.payment_hash);
          if (options.useOfferedTlcBalance) {
            buyerCh.offered_tlc_balance = toHex(
              parseHexBigInt(buyerCh.offered_tlc_balance ?? "0x0") - (inv.amountBase + pay.feeBase),
            );
            buyerCh.local_balance = toHex(
              parseHexBigInt(buyerCh.local_balance) - (inv.amountBase + pay.feeBase),
            );
          }
          const extra = options.corruptLspFeeDelta ? 500n : 0n;
          buyerCh.remote_balance = toHex(parseHexBigInt(buyerCh.remote_balance) + inv.amountBase + pay.feeBase);
          lspFromBuyer.local_balance = toHex(
            parseHexBigInt(lspFromBuyer.local_balance) + inv.amountBase + pay.feeBase + extra,
          );
          lspFromBuyer.remote_balance = buyerCh.local_balance;

          lspToSeller.local_balance = toHex(parseHexBigInt(lspToSeller.local_balance) - inv.amountBase);
          lspToSeller.remote_balance = toHex(parseHexBigInt(lspToSeller.remote_balance) + inv.amountBase);
          sellerCh.local_balance = toHex(parseHexBigInt(sellerCh.local_balance) + inv.amountBase);
          sellerCh.remote_balance = lspToSeller.local_balance;

          if (options.zeroLspFeeAfterSettle) {
            for (const ch of state.nodes.lsp.channels) {
              ch.tlc_fee_proportional_millionths = "0x0";
            }
          }
          return {};
        }

        case "cancel_invoice": {
          state.cancelInvoicePayloads.push(p0);
          const inv = state.invoices.get(p0.payment_hash);
          if (!inv) throw rpcErr(`invoice not found: ${p0.payment_hash}`);
          if (inv.status !== "Received" && !(inv.status === "Expired" && !options.rejectCancelOnExpired)) {
            throw rpcErr(`cannot cancel invoice in state ${inv.status}`);
          }
          const wasReceived = inv.status === "Received";
          inv.status = "Cancelled";
          if (wasReceived) {
            const pay = state.payments.get(p0.payment_hash);
            if (pay) {
              pay.status = "Failed";
              const buyerCh = state.nodes.buyer.channels.find((c) => c.channel_id === pay.buyerChannelId);
              if (buyerCh) {
                buyerCh.pending_tlcs = buyerCh.pending_tlcs.filter((t) => t.payment_hash !== inv.payment_hash);
                if (!options.skipRefund) {
                  if (options.useOfferedTlcBalance) {
                    buyerCh.offered_tlc_balance = toHex(
                      parseHexBigInt(buyerCh.offered_tlc_balance ?? "0x0") - (pay.amountBase + pay.feeBase),
                    );
                  } else {
                    buyerCh.local_balance = toHex(
                      parseHexBigInt(buyerCh.local_balance) + pay.amountBase + pay.feeBase,
                    );
                  }
                }
              }
            }
          }
          return {};
        }

        default:
          throw rpcErr(`unsupported method ${method}`, -32601);
      }
    };
  }

  function ckbHandler(method, params) {
    const tipBlock = options.ckbTipBlock ?? 20n;
    const blockIntervalMs = options.ckbBlockIntervalMs ?? 5000n;
    switch (method) {
      case "get_tip_block_number":
        return toHex(tipBlock);
      case "get_header_by_number": {
        const num = parseHexBigInt(params[0], "block_number");
        const baseTsMs = 1_765_000_000_000n;
        return {
          number: toHex(num),
          timestamp: toHex(baseTsMs + num * blockIntervalMs),
        };
      }
      default:
        throw rpcErr(`unsupported ckb method ${method}`, -32601);
    }
  }

  servers.buyer = await startHttpRpcServer(makeNodeHandler("buyer"));
  servers.lsp = await startHttpRpcServer(makeNodeHandler("lsp"));
  servers.seller = await startHttpRpcServer(makeNodeHandler("seller"));
  servers.ckb = await startHttpRpcServer(ckbHandler);

  return {
    state,
    env: {
      FIBER_NETWORK_CURRENCY: "Fibt",
      FNN_BUYER_RPC_URL: servers.buyer.url,
      FNN_LSP_RPC_URL: servers.lsp.url,
      FNN_SELLER_RPC_URL: servers.seller.url,
      CKB_DEVNET_RPC_URL: servers.ckb.url,
      GATE_SHORT_EXPIRY_SECS: "1",
      GATE_POLL_INTERVAL_MS: "20",
      GATE_POLL_TIMEOUT_MS: "3000",
    },
    servers,
    async close() {
      await Promise.all([
        servers.buyer.close(),
        servers.lsp.close(),
        servers.seller.close(),
        servers.ckb.close(),
      ]);
    },
  };
}

test("extractDialAddress skips 0.0.0.0, 127.0.0.1, 169.254., ::, ::1, fe80/10 link-local, empty /p2p/, and picks /dns4/ vs /ip4/", () => {
  const peerSuffix = "/p2p/QmTestPeer123";
  assert.equal(
    extractDialAddress({ addresses: [`/ip4/0.0.0.0/tcp/8228${peerSuffix}`] }, "fnn-lsp"),
    `/dns4/fnn-lsp/tcp/8228${peerSuffix}`,
  );
  assert.equal(
    extractDialAddress({ addresses: [`/ip4/127.0.0.1/tcp/8228${peerSuffix}`] }, "172.18.0.9"),
    `/ip4/172.18.0.9/tcp/8228${peerSuffix}`,
  );
  assert.equal(
    extractDialAddress({ addresses: [`/ip6/::/tcp/8228${peerSuffix}`] }, "fnn-seller"),
    `/dns4/fnn-seller/tcp/8228${peerSuffix}`,
  );
  assert.equal(
    extractDialAddress(
      {
        addresses: [
          `/ip6/fe80::1/tcp/8228${peerSuffix}`,
          `/ip6/fe9a::2/tcp/8228${peerSuffix}`,
          `/ip4/169.254.1.2/tcp/8228${peerSuffix}`,
          `/ip4/172.18.0.5/tcp/8228${peerSuffix}`,
        ],
      },
      "fnn-lsp",
    ),
    `/ip4/172.18.0.5/tcp/8228${peerSuffix}`,
  );
  assert.equal(
    extractDialAddress(
      { addresses: [`/ip6/FE80::abcd/tcp/8228${peerSuffix}`] },
      "fnn-lsp",
    ),
    `/dns4/fnn-lsp/tcp/8228${peerSuffix}`,
  );
  assert.equal(
    extractDialAddress(
      { addresses: ["/ip4/10.0.0.12/tcp/8228", `/ip4/10.0.0.12/tcp/8228${peerSuffix}`] },
      "fnn-lsp",
    ),
    `/ip4/10.0.0.12/tcp/8228${peerSuffix}`,
  );
  assert.throws(
    () => extractDialAddress({ addresses: ["/ip4/10.0.0.12/tcp/8228"] }, "fnn-lsp"),
    /Cannot derive dialable p2p address/,
  );
  assert.throws(
    () => extractDialAddress({ addresses: ["/ip4/10.0.0.12/tcp/8228/p2p/"] }, "fnn-lsp"),
    /Cannot derive dialable p2p address/,
  );
});

test("matchesUdtScript excludes null (plain CKB) and foreign UDT channels", () => {
  const targetUdt = DEFAULT_UDT_TYPE_SCRIPT;
  const foreignUdt = { code_hash: "0x" + "77".repeat(32), hash_type: "type", args: "0xdead" };
  assert.equal(matchesUdtScript({ funding_udt_type_script: null }, targetUdt), false);
  assert.equal(matchesUdtScript({ udt_type_script: undefined }, targetUdt), false);
  assert.equal(matchesUdtScript({ funding_udt_type_script: foreignUdt }, targetUdt), false);
  assert.equal(matchesUdtScript({ funding_udt_type_script: targetUdt }, targetUdt), true);

  const channels = [
    { channel_id: "0x1", state: "ChannelReady", funding_udt_type_script: null, local_balance: "0x9999" },
    { channel_id: "0x2", state: "ChannelReady", funding_udt_type_script: foreignUdt, local_balance: "0x9999" },
    { channel_id: "0x3", state: "ChannelReady", funding_udt_type_script: targetUdt, local_balance: "0x100" },
  ];
  assert.equal(filterReadyUdtChannels(channels, targetUdt).length, 1);
  assert.equal(sumLocalBalance(channels, targetUdt), 0x100n);
  assert.equal(
    sumAvailableLocalBalance(
      [{ ...channels[2], offered_tlc_balance: "0x40" }],
      targetUdt,
    ),
    0xc0n,
  );
});

test("bootstrapFiberTrio handles delayed ChannelReady, post-spend total capacity reuse, CKB-only isolation, and enabled check", async (t) => {
  const udtScript = {
    code_hash: "0x" + "55".repeat(32),
    hash_type: "data1",
    args: "0xabcd",
  };
  const trio = await createMockFiberTrio({
    prebootstrapped: false,
    channelReadyDelayMs: 60,
    nullFeeFlat: true,
    udtTypeScript: udtScript,
  });
  t.after(() => trio.close());

  // Add ShuttingDown channel + plain CKB channel (script: null) so neither blocks opening real UDT channels
  trio.state.nodes.buyer.channels.push(
    {
      channel_id: "0x" + "99".repeat(32),
      pubkey: trio.state.nodes.lsp.pubkey,
      state: { state_name: "ShuttingDown" },
      funding_udt_type_script: udtScript,
      local_balance: toHex(CHANNEL_UDT_BASE_UNITS),
      remote_balance: "0x0",
    },
    {
      channel_id: "0x" + "c0".repeat(32),
      pubkey: trio.state.nodes.lsp.pubkey,
      state: { state_name: "ChannelReady" },
      funding_udt_type_script: null,
      local_balance: toHex(CHANNEL_UDT_BASE_UNITS),
      remote_balance: "0x0",
    },
  );

  const envWithUdt = { ...trio.env, UDT_TYPE_SCRIPT_JSON: JSON.stringify(udtScript) };
  const res1 = await bootstrapFiberTrio(envWithUdt);
  assert.equal(res1.ok, true);
  assert.equal(res1.version, "0.11.0");
  assert.equal(res1.currency, "Fibt");
  assert.equal(res1.channelAmountBaseHex, toHex(CHANNEL_UDT_BASE_UNITS));
  assert.equal(res1.lspFeeProportionalHex, "0x3a98");
  assert.equal(res1.updatedChannelIds.length, 4);
  assert.equal(trio.state.openChannelPayloads.length, 4);
  for (const openPayload of trio.state.openChannelPayloads) {
    assert.deepEqual(openPayload.funding_udt_type_script, udtScript);
  }
  assert.equal(trio.state.connectPeerPayloads.length, 2);
  for (const cp of trio.state.connectPeerPayloads) {
    assert.doesNotMatch(cp.address, /127\.0\.0\.1|0\.0\.0\.0|fe80:/i);
  }
  for (const payload of trio.state.updateChannelPayloads) {
    assert.equal("tlc_fee_flat" in payload, false, "Decision 2A: update_channel must omit tlc_fee_flat");
    assert.equal(payload.tlc_fee_proportional_millionths, "0x3a98");
  }

  // Simulate post-spend shift where local_balance < amountBase but local_balance + remote_balance == amountBase
  const buyerUdtCh = trio.state.nodes.buyer.channels.find(
    (c) => c.channel_id === res1.channelIds.buyerToLsp,
  );
  buyerUdtCh.local_balance = toHex(400_000_000_000n);
  buyerUdtCh.remote_balance = toHex(600_000_000_000n);

  // Idempotent second run reuses post-spend channel via total capacity and opens zero duplicate channels
  const res2 = await bootstrapFiberTrio(envWithUdt);
  assert.deepEqual(res2.channelIds, res1.channelIds);
  assert.equal(trio.state.openChannelPayloads.length, 4);

  const gateRes = await runDay1RpcGate(envWithUdt);
  assert.equal(gateRes.ok, true);
  for (const invPayload of trio.state.newInvoicePayloads) {
    assert.deepEqual(invPayload.udt_type_script, udtScript);
  }

  // Verify bootstrapFiberTrio rejects disabled channel after update_channel
  const trioDisabled = await createMockFiberTrio({ prebootstrapped: false, forceDisabledAfterUpdate: true });
  t.after(() => trioDisabled.close());
  await assert.rejects(() => bootstrapFiberTrio(trioDisabled.env), /enabled === false|disabled/);
});

test("bootstrap-fiber-trio.mjs CLI invocation succeeds and exits 0", async (t) => {
  const trio = await createMockFiberTrio({ prebootstrapped: false });
  t.after(() => trio.close());

  const { stdout } = await execFileAsync(
    process.execPath,
    [resolve(__dirname, "bootstrap-fiber-trio.mjs")],
    { env: { ...process.env, ...trio.env } },
  );
  const parsed = JSON.parse(stdout);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.version, "0.11.0");
  assert.equal(parsed.updatedChannelIds.length, 4);
});

test("day1-rpc-gate passes all 8 checks on v0.11.0 (with CKB-only/foreign-UDT isolation and Hosted LSP mode)", async (t) => {
  const trio = await createMockFiberTrio({
    buyerVersion: "0.11.0-rc1",
    lspVersion: "0.11.0-rc2",
    sellerVersion: "0.11.0-rc2",
    allowReissue: false,
    nullFeeFlat: true,
    primitiveAttrs: true,
    injectNonUdtChannels: true,
    hostedLspNoRouteHints: true,
  });
  t.after(() => trio.close());

  const res = await runDay1RpcGate(trio.env);
  assert.equal(res.ok, true);
  assert.equal(res.checks.check1_uniform_version_parity.passed, true);
  assert.equal(res.checks.check1_uniform_version_parity.version, "0.11.0");
  assert.equal(res.checks.check2_hold_invoice_lock.seller_status, "Received");
  assert.equal(res.checks.check2_hold_invoice_lock.buyer_status, "Inflight");
  assert.equal(res.checks.check2_hold_invoice_lock.final_expiry_delta, FINAL_EXPIRY_DELTA_MS_HEX);
  assert.equal(res.checks.check3_settle_preimage_reveal.payment_preimage_matched, true);
  assert.equal(res.checks.check4_fee_ceiling_and_route_hints.max_fee_rate, "0x10");
  assert.equal(res.checks.check4_fee_ceiling_and_route_hints.verified_channels, 4);
  assert.equal(res.checks.check4_fee_ceiling_and_route_hints.invoice_route_hints_count, 0);
  assert.equal(res.checks.check4_fee_ceiling_and_route_hints.hosted_lsp_trampoline_mode, true);
  assert.equal(res.checks.check5_lsp_channel_fee_delta.net_delta_base, "150000");
  assert.equal(res.checks.check6_cancel_auto_refund.refunded_pct, 100);
  assert.equal(res.checks.check6_cancel_auto_refund.inflight_debited_base, "10150000");
  assert.equal(res.checks.check7_expiry_margin_calibration.observed_block_interval_secs, 5);
  assert.equal(res.checks.check7_expiry_margin_calibration.min_margin_40_blocks_secs, 200);
  assert.equal(res.checks.check7_expiry_margin_calibration.inspected_invoice_status, "Received");
  assert.equal(res.checks.check8_expired_hash_reissue.enable_hold_invoice_reissue, false);
  assert.ok(trio.state.cancelInvoicePayloads.length >= 3, "Check #6, #7, and #8 must all invoke cancel_invoice");
  assert.deepEqual(res.envLines, [
    "SETTLE_SAFETY_MARGIN_SECS=300",
    "ENABLE_HOLD_INVOICE_REISSUE=false",
  ]);
});

test("day1-rpc-gate Check #8 handles immediate Expired state, active cancel_invoice, and error regexes", async (t) => {
  const trioImmediate = await createMockFiberTrio({
    immediateExpireShortInvoice: true,
    reissueRpcError: "PaymentHash conflict: retained in store",
  });
  t.after(() => trioImmediate.close());
  const resImmediate = await runDay1RpcGate(trioImmediate.env);
  assert.equal(resImmediate.ok, true);
  assert.equal(resImmediate.checks.check8_expired_hash_reissue.enable_hold_invoice_reissue, false);

  const trioAllow = await createMockFiberTrio({ allowReissue: true });
  t.after(() => trioAllow.close());
  const resAllow = await runDay1RpcGate(trioAllow.env);
  assert.equal(resAllow.ok, true);
  assert.equal(resAllow.checks.check8_expired_hash_reissue.enable_hold_invoice_reissue, true);

  const trioNonDup = await createMockFiberTrio({ reissueRpcError: "internal database corruption" });
  t.after(() => trioNonDup.close());
  await assert.rejects(() => runDay1RpcGate(trioNonDup.env), /internal database corruption/);
});

test("Check #1 aborts on legacy 0.9.x / 0.10.x versions, image digest mismatch, and chain_hash mismatch", async (t) => {
  const trio09 = await createMockFiberTrio({ sellerVersion: "0.9.0-rc7" });
  t.after(() => trio09.close());
  await assert.rejects(() => runDay1RpcGate(trio09.env), /fnn-seller.*version mismatch.*0\.9\.0-rc7/);

  const trio010 = await createMockFiberTrio({ buyerVersion: "0.10.1" });
  t.after(() => trio010.close());
  await assert.rejects(() => runDay1RpcGate(trio010.env), /fnn-buyer.*version mismatch.*0\.10\.1/);

  const trioDigest = await createMockFiberTrio({ lspImageDigest: "sha256:" + "00".repeat(32) });
  t.after(() => trioDigest.close());
  await assert.rejects(() => runDay1RpcGate(trioDigest.env), /image_digest mismatch/);

  const trioChainMismatch = await createMockFiberTrio({ sellerChainHash: "0x" + "bb".repeat(32) });
  t.after(() => trioChainMismatch.close());
  await assert.rejects(() => runDay1RpcGate(trioChainMismatch.env), /mismatched chain_hash/);
});

test("Check #2 aborts if Hold Invoice auto-settles to Paid instead of Received", async (t) => {
  const trio = await createMockFiberTrio({ autoSettleInvoice: true });
  t.after(() => trio.close());

  await assert.rejects(() => runDay1RpcGate(trio.env), /forbidden status 'Paid'/);
});

test("Check #3 aborts on payment_preimage or fee mismatch", async (t) => {
  const trioPreimage = await createMockFiberTrio({ corruptPreimage: true });
  t.after(() => trioPreimage.close());
  await assert.rejects(() => runDay1RpcGate(trioPreimage.env), /Check #3 failed: expected payment_preimage/);

  const trioFee = await createMockFiberTrio({ corruptFee: true });
  t.after(() => trioFee.close());
  await assert.rejects(() => runDay1RpcGate(trioFee.env), /Check #3 failed: expected fee/);
});

test("Check #4 aborts if send_payment fee ceiling rejected, LSP reports 0x0 fee, or channel enabled === false", async (t) => {
  const trioReject = await createMockFiberTrio({ rejectFeeCeiling: true });
  t.after(() => trioReject.close());
  await assert.rejects(() => runDay1RpcGate(trioReject.env), /Fee ceiling rejected/);

  const trioZeroFee = await createMockFiberTrio({ zeroLspFeeAfterSettle: true });
  t.after(() => trioZeroFee.close());
  await assert.rejects(
    () => runDay1RpcGate(trioZeroFee.env),
    /Check #4 failed: fnn-lsp channel .* tlc_fee_proportional_millionths 0 != 15000/,
  );

  const trioDisabledLsp = await createMockFiberTrio({ disableLspChannel: true });
  t.after(() => trioDisabledLsp.close());
  await assert.rejects(() => runDay1RpcGate(trioDisabledLsp.env), /Check #4 failed:.*disabled/);

  const trioDisabledBuyer = await createMockFiberTrio({ disableBuyerChannel: true });
  t.after(() => trioDisabledBuyer.close());
  await assert.rejects(() => runDay1RpcGate(trioDisabledBuyer.env), /Check #4 failed:.*fnn-buyer.*disabled/);
});

test("Check #5 aborts with diagnostic diff when LSP channel fee delta mismatches", async (t) => {
  const trio = await createMockFiberTrio({ corruptLspFeeDelta: true });
  t.after(() => trio.close());

  await assert.rejects(
    () => runDay1RpcGate({ ...trio.env, GATE_POLL_TIMEOUT_MS: "1500" }),
    /Check #5 failed: LSP net local_balance delta.*diff=/,
  );
});

test("Check #6 aborts if Buyer fails to debit while Inflight OR fails to 100% restore on cancel", async (t) => {
  const trioNoDebit = await createMockFiberTrio({ skipDebit: true });
  t.after(() => trioNoDebit.close());
  await assert.rejects(
    () => runDay1RpcGate({ ...trioNoDebit.env, GATE_POLL_TIMEOUT_MS: "1200" }),
    /Check #6 failed: Buyer local_balance did not debit/,
  );

  const trioNoRefund = await createMockFiberTrio({ skipRefund: true });
  t.after(() => trioNoRefund.close());
  await assert.rejects(
    () => runDay1RpcGate({ ...trioNoRefund.env, GATE_POLL_TIMEOUT_MS: "1500" }),
    /Check #6 failed: Buyer local_balance not 100% restored/,
  );
});

test("Check #6 passes under Fiber 0.11 offered_tlc_balance semantics while local_balance stays constant", async (t) => {
  const trioOffered = await createMockFiberTrio({ useOfferedTlcBalance: true });
  t.after(() => trioOffered.close());

  const report = await runDay1RpcGate(trioOffered.env);
  assert.equal(report.ok, true);
  assert.equal(report.checks.check6_cancel_auto_refund.passed, true);
  assert.equal(report.checks.check6_cancel_auto_refund.inflight_debited_base, "10150000");
  assert.equal(report.checks.check6_cancel_auto_refund.refunded_pct, 100);
});

test("Check #7 aborts on tip < 2, margin < 40-block window, expired TLC, or invalid block rate", async (t) => {
  const trioTip0 = await createMockFiberTrio({ ckbTipBlock: 0n });
  t.after(() => trioTip0.close());
  await assert.rejects(() => runDay1RpcGate(trioTip0.env), /tip block number must be >= 2/);

  const trioTip1 = await createMockFiberTrio({ ckbTipBlock: 1n });
  t.after(() => trioTip1.close());
  await assert.rejects(() => runDay1RpcGate(trioTip1.env), /tip block number must be >= 2/);

  const trioMargin = await createMockFiberTrio({ ckbBlockIntervalMs: 5000n });
  t.after(() => trioMargin.close());
  await assert.rejects(
    () => runDay1RpcGate({ ...trioMargin.env, SETTLE_SAFETY_MARGIN_SECS: "-10" }),
    /Invalid SETTLE_SAFETY_MARGIN_SECS/,
  );
  // 150s > 3-block (15s), but < 40-block window (200s) -> must fail Check #7!
  await assert.rejects(
    () => runDay1RpcGate({ ...trioMargin.env, SETTLE_SAFETY_MARGIN_SECS: "150" }),
    /below minimum 40-block safety window/,
  );

  const trioSlowBlocks = await createMockFiberTrio({ ckbBlockIntervalMs: 8000n });
  t.after(() => trioSlowBlocks.close());
  await assert.rejects(
    () => runDay1RpcGate({ ...trioSlowBlocks.env, SETTLE_SAFETY_MARGIN_SECS: "300" }),
    /below minimum 40-block safety window \(320s\)/,
  );

  const trioShortTlc = await createMockFiberTrio({ tlcExpiryOffsetSecs: 10 });
  t.after(() => trioShortTlc.close());
  await assert.rejects(
    () => runDay1RpcGate(trioShortTlc.env),
    /Check #7 failed:.*TLC expiry.*safety margin/,
  );

  const zeroIntervalTrio = await createMockFiberTrio({ ckbBlockIntervalMs: 0n });
  t.after(() => zeroIntervalTrio.close());
  await assert.rejects(
    () => runDay1RpcGate(zeroIntervalTrio.env),
    /Check #7 failed: invalid observed ckb-devnet block interval/,
  );

  const missingTlcTrio = await createMockFiberTrio({ omitTlcExpiry: true });
  t.after(() => missingTlcTrio.close());
  await assert.rejects(
    () => runDay1RpcGate(missingTlcTrio.env),
    /Check #7 failed: missing active TLC expiry telemetry/,
  );
});

test("Fail-closed FIBER_NETWORK_CURRENCY, digest validation, parseHexBigInt, callRpc guards, and pollUntil reset", async (t) => {
  assert.throws(() => loadRuntimeConfig({}), /FIBER_NETWORK_CURRENCY must be 'Fibt'/);
  assert.throws(() => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "" }), /FIBER_NETWORK_CURRENCY must be 'Fibt'/);
  assert.throws(() => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibb" }), /FIBER_NETWORK_CURRENCY must be 'Fibt'/);
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", EXPECTED_FIBER_IMAGE_DIGEST: "bad" }),
    /Invalid EXPECTED_FIBER_IMAGE_DIGEST/,
  );

  assert.throws(() => parseHexBigInt(-1n), /negative bigint/);
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", GATE_MAX_FEE_RATE_HEX: "0x0" }),
    /must be >= 0x10/,
  );
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", GATE_MAX_FEE_RATE_HEX: "not-hex" }),
    /Invalid GATE_MAX_FEE_RATE_HEX/,
  );
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", GATE_TEST_AMOUNT_BASE: "0" }),
    /Invalid GATE_TEST_AMOUNT_BASE/,
  );
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", UDT_TYPE_SCRIPT_JSON: "{bad" }),
    /Invalid UDT_TYPE_SCRIPT_JSON/,
  );
  assert.throws(
    () =>
      loadRuntimeConfig({
        FIBER_NETWORK_CURRENCY: "Fibt",
        UDT_TYPE_SCRIPT_JSON: JSON.stringify({ code_hash: "0x12", hash_type: "type", args: "0x" }),
      }),
    /Invalid UDT_TYPE_SCRIPT_JSON/,
  );
  assert.throws(
    () =>
      loadRuntimeConfig({
        FIBER_NETWORK_CURRENCY: "Fibt",
        GATE_SHORT_EXPIRY_SECS: "3",
        GATE_POLL_TIMEOUT_MS: "3000",
      }),
    /must be < poll timeout/,
  );
  assert.throws(
    () => loadRuntimeConfig({ FIBER_NETWORK_CURRENCY: "Fibt", GATE_POLL_TIMEOUT_MS: "2147483648" }),
    /must be within 1\.\.=2147483647/,
  );

  const cfg = loadRuntimeConfig({
    FIBER_NETWORK_CURRENCY: "Fibt",
    FNN_BUYER_RPC_URL: "   ",
    GATE_MAX_FEE_RATE_HEX: "   ",
  });
  assert.equal(cfg.buyerRpcUrl, "http://fnn-buyer:8227");
  assert.equal(cfg.maxFeeRateHex, "0x10");

  const nullSrv = await startHttpRpcServer(null, () => "null");
  t.after(() => nullSrv.close());
  await assert.rejects(() => callRpc("null-node", nullSrv.url, "node_info"), /invalid JSON-RPC object response/);

  const arrSrv = await startHttpRpcServer(null, () => "[]");
  t.after(() => arrSrv.close());
  await assert.rejects(() => callRpc("arr-node", arrSrv.url, "node_info"), /invalid JSON-RPC object response/);

  let callCount = 0;
  await assert.rejects(
    () =>
      pollUntil(
        async () => {
          callCount += 1;
          if (callCount === 1) throw new Error("transient error");
          return { done: false };
        },
        { timeoutMs: 80, intervalMs: 20, label: "reset-stale-error" },
      ),
    /Timed out after 80ms waiting for reset-stale-error/,
  );
});

test("Unreachable RPC and wrong node currency (Fibb) abort immediately with diagnostic message", async (t) => {
  const trio = await createMockFiberTrio();
  t.after(() => trio.close());

  await assert.rejects(
    () => runDay1RpcGate({ ...trio.env, FIBER_NETWORK_CURRENCY: "Fibb" }),
    /FIBER_NETWORK_CURRENCY must be 'Fibt'.*got 'Fibb'/,
  );

  const wrongNodeCurrency = await createMockFiberTrio({ lspCurrency: "Fibb" });
  t.after(() => wrongNodeCurrency.close());
  await assert.rejects(
    () => runDay1RpcGate(wrongNodeCurrency.env),
    /\[fnn-lsp\] currency mismatch: expected 'Fibt', got 'Fibb'/,
  );

  await trio.servers.seller.close();
  await assert.rejects(
    () => runDay1RpcGate(trio.env),
    /\[fnn-seller\] RPC unreachable on node_info/,
  );
});

test("day1-rpc-gate.mjs CLI supports default, --json, and --env flags", async (t) => {
  const trio = await createMockFiberTrio({ allowReissue: false });
  t.after(() => trio.close());

  const cliPath = resolve(__dirname, "day1-rpc-gate.mjs");
  const { stdout: defaultOut } = await execFileAsync(process.execPath, [cliPath], {
    env: { ...process.env, ...trio.env },
  });
  assert.match(defaultOut, /SETTLE_SAFETY_MARGIN_SECS=300/);
  assert.match(defaultOut, /ENABLE_HOLD_INVOICE_REISSUE=false/);

  const { stdout: jsonOut } = await execFileAsync(process.execPath, [cliPath, "--json"], {
    env: { ...process.env, ...trio.env },
  });
  const parsedJson = JSON.parse(jsonOut);
  assert.equal(parsedJson.ok, true);

  const { stdout: envOut } = await execFileAsync(process.execPath, [cliPath, "--env"], {
    env: { ...process.env, ...trio.env },
  });
  assert.equal(
    envOut.trim(),
    "SETTLE_SAFETY_MARGIN_SECS=300\nENABLE_HOLD_INVOICE_REISSUE=false",
  );
});

test("Static infra contracts enforce v0.11.0-rc2 pins, RAM/swap caps, Fibt-only, fnn-cli healthcheck, and no host fnn ports", () => {
  const compose = readFileSync(resolve(REPO_ROOT, "infra/docker-compose.fiber.yml"), "utf8");
  const composeNoComments = compose
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith("#"))
    .join("\n");
  assert.match(composeNoComments, /nervos\/ckb:v0\.201\.0@sha256:b995cd8b5f35571283d066f011317ef88b6d8e42f10c8b63c4c9ecf7b5cb647e/);
  assert.match(
    composeNoComments,
    /nervos\/fiber:0\.11\.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec/,
  );
  assert.match(composeNoComments, /FIBER_CHAIN:\s*testnet/);
  assert.match(composeNoComments, /RPC_LISTENING_ADDR:\s*fnn-buyer:8227/);
  assert.match(composeNoComments, /RPC_LISTENING_ADDR:\s*fnn-lsp:8227/);
  assert.match(composeNoComments, /RPC_LISTENING_ADDR:\s*fnn-seller:8227/);
  assert.match(composeNoComments, /CKB_NODE_RPC_URL:\s*http:\/\/ckb-devnet:8114/);
  assert.doesNotMatch(composeNoComments, /FIBER_BOOTNODE_ADDRS:\s*""/);
  assert.match(composeNoComments, /fnn-cli.*RPC_LISTENING_ADDR.*info/);
  assert.match(composeNoComments, /mem_limit:\s*1200m/);
  assert.match(composeNoComments, /memswap_limit:\s*1536m/);
  assert.match(composeNoComments, /mem_limit:\s*384m/);
  assert.match(composeNoComments, /memswap_limit:\s*512m/);
  assert.doesNotMatch(composeNoComments, /ckb miner/);
  assert.match(composeNoComments, /generate_block/);
  assert.match(composeNoComments, /fi\r?\n\s*grep -q 'IntegrationTest'/);
  assert.match(composeNoComments, /driver:\s*json-file/);
  assert.match(composeNoComments, /max-size:\s*"20m"/);
  assert.match(composeNoComments, /max-file:\s*"3"/);
  assert.match(composeNoComments, /kagidrop_fiber_internal:\s*\r?\n\s*external:\s*true/);
  assert.doesNotMatch(composeNoComments, /0\.9\.|0\.10\./);
  assert.doesNotMatch(composeNoComments, /Fibb/);
  assert.doesNotMatch(composeNoComments, /^\s*ports:\s*$/m, "fnn RPCs must not bind host ports");

  const forgeYaml = readFileSync(resolve(REPO_ROOT, "infra/fiber-forge.yaml"), "utf8");
  assert.match(forgeYaml, /^name:\s*kagidrop-trio/m);
  assert.match(forgeYaml, /-\s*name:\s*buyer/);
  assert.match(forgeYaml, /-\s*name:\s*lsp/);
  assert.match(forgeYaml, /-\s*name:\s*seller/);
  assert.match(forgeYaml, /per_node_ckb:\s*100000/);

  const systemdUnit = readFileSync(resolve(REPO_ROOT, "infra/systemd/fiber-forge.service"), "utf8");
  assert.match(systemdUnit, /docker network inspect kagidrop_net/);
  assert.match(systemdUnit, /docker network inspect kagidrop_fiber_internal/);
  assert.match(systemdUnit, /ExecStartPost=.*docker update .*--memory=1200m --memory-swap=1536m ckb-devnet/);
  assert.match(systemdUnit, /ExecStartPost=.*docker update .*--memory=384m --memory-swap=512m fnn-buyer fnn-lsp fnn-seller/);
  assert.match(systemdUnit, /FIBER_NETWORK_CURRENCY.*Fibt/);

  const envExample = readFileSync(resolve(REPO_ROOT, ".env.example"), "utf8");
  assert.match(envExample, /^FIBER_NETWORK_CURRENCY=Fibt/m);
  assert.match(envExample, /^CKB_DEVNET_RPC_URL=/m);
  assert.match(
    envExample,
    /^FIBER_IMAGE=nervos\/fiber:0\.11\.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec/m,
  );
  assert.match(envExample, /^EXPECTED_FIBER_VERSION=0\.11\.0/m);
  assert.match(envExample, /^WORKER_ED25519_PRIVKEY=/m);

  const gateSh = readFileSync(resolve(REPO_ROOT, "infra/scripts/day1-rpc-gate.sh"), "utf8");
  assert.match(gateSh, /exec node "\$\{SCRIPT_DIR\}\/day1-rpc-gate\.mjs"/);
  const bootSh = readFileSync(resolve(REPO_ROOT, "infra/scripts/bootstrap-fiber-trio.sh"), "utf8");
  assert.match(bootSh, /exec node "\$\{SCRIPT_DIR\}\/bootstrap-fiber-trio\.mjs"/);

  const stressSh = readFileSync(resolve(REPO_ROOT, "infra/scripts/stress-15-drops.sh"), "utf8");
  assert.match(stressSh, /exec node "\$\{SCRIPT_DIR\}\/stress-15-drops\.mjs"/);

  const infraReadme = readFileSync(resolve(REPO_ROOT, "infra/README.md"), "utf8");
  assert.match(infraReadme, /bootstrap-fiber-trio\.sh/);
  assert.match(infraReadme, /day1-rpc-gate\.sh/);
  assert.match(infraReadme, /stress-15-drops\.sh/);
});
