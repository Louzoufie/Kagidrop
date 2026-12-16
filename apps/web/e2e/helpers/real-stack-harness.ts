import { execFileSync, spawn, type ChildProcess } from "node:child_process";
import crypto from "node:crypto";
import fs from "node:fs";
import http from "node:http";
import net from "node:net";
import os from "node:os";
import path from "node:path";
import {
  DEV_WORKER_PRIVKEY_HEX,
  DEV_WORKER_PUBKEY_HEX,
} from "./fixtures";

const REPO_ROOT = path.resolve(import.meta.dirname, "../../../..");
const WEB_ROOT = path.resolve(REPO_ROOT, "apps/web");
const API_MANIFEST = path.resolve(REPO_ROOT, "apps/api/Cargo.toml");

const INITIAL_DIRECTIONAL_UDT_BASE = 1_000_000_000_000n;
const LSP_FEE_PPM = 15_000n;
const PPM_DENOMINATOR = 1_000_000n;
const UDT_TYPE_SCRIPT = {
  code_hash: "0x0000000000000000000000000000000000000000000000000000000000000000",
  hash_type: "type",
  args: "0x",
};

interface MockPendingTlc {
  paymentHash: string;
  amountBase: bigint;
  expiryUnix: number;
}

interface MockChannel {
  channelId: string;
  sideALocal: bigint;
  sideBLocal: bigint;
  pendingTlcs: MockPendingTlc[];
}

interface MockInvoiceRecord {
  paymentHash: string;
  amountBase: bigint;
  status: "Open" | "Received" | "Paid" | "Cancelled" | "Expired";
  tlcExpiryUnix: number | null;
}

interface MockPaymentRecord {
  paymentHash: string;
  status: "Inflight" | "Success" | "Failed";
  feeBase: bigint;
  paymentPreimage: string | null;
}

type TrioRole = "Buyer" | "LSP" | "Seller";

function parseHexBigInt(raw: unknown): bigint {
  if (typeof raw === "number" && Number.isSafeInteger(raw) && raw >= 0) {
    return BigInt(raw);
  }
  if (typeof raw !== "string") {
    throw new Error(`Expected hex string, got ${String(raw)}`);
  }
  const trimmed = raw.trim();
  if (!/^0x[0-9a-fA-F]+$/.test(trimmed)) {
    throw new Error(`Invalid 0x-prefixed hex scalar: ${trimmed}`);
  }
  return BigInt(trimmed);
}

function normalize0xHash32(raw: unknown): string {
  if (typeof raw !== "string") {
    throw new Error("Missing 32-byte hash");
  }
  const stripped = raw.trim().replace(/^0[xX]/, "").toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(stripped)) {
    throw new Error(`Invalid 32-byte hex hash: ${raw}`);
  }
  return stripped;
}

function toHex(val: bigint | number): string {
  return `0x${BigInt(val).toString(16)}`;
}

function expectedFeeBase(netAmount: bigint): bigint {
  return (netAmount * LSP_FEE_PPM + (PPM_DENOMINATOR - 1n)) / PPM_DENOMINATOR;
}

function createMockFiberTrioState() {
  const chBuyerLsp: MockChannel = {
    channelId: `0x${"11".repeat(32)}`,
    sideALocal: INITIAL_DIRECTIONAL_UDT_BASE,
    sideBLocal: INITIAL_DIRECTIONAL_UDT_BASE,
    pendingTlcs: [],
  };
  const chLspSeller: MockChannel = {
    channelId: `0x${"22".repeat(32)}`,
    sideALocal: INITIAL_DIRECTIONAL_UDT_BASE,
    sideBLocal: INITIAL_DIRECTIONAL_UDT_BASE,
    pendingTlcs: [],
  };

  const invoicesByHash = new Map<string, MockInvoiceRecord>();
  const hashByInvoice = new Map<string, string>();
  const paymentsByHash = new Map<string, MockPaymentRecord>();
  const buyerInvoicesByHash = new Map<string, MockInvoiceRecord>();
  const buyerHashByInvoice = new Map<string, string>();
  const buyerPreimageByHash = new Map<string, string>();
  const sellerPaymentsByHash = new Map<string, MockPaymentRecord>();

  function formatChannel(ch: MockChannel, perspectiveIsA: boolean) {
    const local = perspectiveIsA ? ch.sideALocal : ch.sideBLocal;
    const remote = perspectiveIsA ? ch.sideBLocal : ch.sideALocal;
    return {
      channel_id: ch.channelId,
      state: "ChannelReady",
      local_balance: toHex(local),
      remote_balance: toHex(remote),
      pending_tlcs: ch.pendingTlcs.map((t) => ({
        payment_hash: `0x${t.paymentHash}`,
        amount: toHex(t.amountBase),
        expiry: toHex(Math.max(0, t.expiryUnix)),
      })),
      funding_udt_type_script: UDT_TYPE_SCRIPT,
    };
  }

  function handleRpc(role: TrioRole, body: { id?: unknown; method?: string; params?: unknown[] }) {
    const id = body.id ?? 1;
    const method = body.method ?? "";
    const params = (Array.isArray(body.params) ? body.params[0] : {}) as Record<string, unknown>;
    const ok = (result: unknown) => ({ jsonrpc: "2.0", id, result });
    const err = (code: number, message: string) => ({
      jsonrpc: "2.0",
      id,
      error: { code, message },
    });

    if (method === "node_info") {
      return ok({ version: "0.11.0-rc2", currency: "Fibt" });
    }

    if (method === "list_channels") {
      if (role === "Buyer") {
        return ok({ channels: [formatChannel(chBuyerLsp, true)] });
      }
      if (role === "LSP") {
        return ok({
          channels: [
            formatChannel(chBuyerLsp, false),
            formatChannel(chLspSeller, true),
          ],
        });
      }
      return ok({ channels: [formatChannel(chLspSeller, false)] });
    }

    if (role === "Seller" && method === "new_invoice") {
      const amountBase = parseHexBigInt(params.amount);
      const ph = normalize0xHash32(params.payment_hash);
      const invoiceAddress = `fibt1hold_${ph.slice(0, 16)}`;
      hashByInvoice.set(invoiceAddress, ph);
      invoicesByHash.set(ph, {
        paymentHash: ph,
        amountBase,
        status: "Open",
        tlcExpiryUnix: null,
      });
      return ok({
        invoice_address: invoiceAddress,
        invoice: { currency: "Fibt" },
      });
    }

    if (role === "Seller" && method === "get_invoice") {
      const ph = normalize0xHash32(params.payment_hash);
      const inv = invoicesByHash.get(ph);
      if (!inv) return err(-32004, "invoice not found");
      return ok({
        status: inv.status,
        invoice: {
          status: inv.status,
          amount: toHex(inv.amountBase),
          payment_hash: `0x${inv.paymentHash}`,
        },
        ...(inv.tlcExpiryUnix !== null
          ? { tlc_expiry_unix: toHex(inv.tlcExpiryUnix) }
          : {}),
      });
    }

    if (role === "Buyer" && method === "send_payment") {
      const invoiceAddr = String(params.invoice ?? "").trim();
      const ph = hashByInvoice.get(invoiceAddr);
      const inv = ph ? invoicesByHash.get(ph) : undefined;
      if (!ph || !inv) return err(-32004, "unknown invoice");
      if (inv.status !== "Open") return err(-32005, "invoice is no longer Open");

      const feeBase = expectedFeeBase(inv.amountBase);
      const buyerLock = inv.amountBase + feeBase;
      const lspLock = inv.amountBase;
      if (chBuyerLsp.sideALocal < buyerLock) {
        return err(-32010, "insufficient Buyer channel UDT liquidity");
      }
      if (chLspSeller.sideALocal < lspLock) {
        return err(-32010, "insufficient LSP->Seller channel UDT liquidity");
      }

      const tlcExpiryUnix = Math.floor(Date.now() / 1000) + 3_600;
      chBuyerLsp.sideALocal -= buyerLock;
      chBuyerLsp.pendingTlcs.push({
        paymentHash: ph,
        amountBase: buyerLock,
        expiryUnix: tlcExpiryUnix,
      });
      chLspSeller.sideALocal -= lspLock;
      chLspSeller.pendingTlcs.push({
        paymentHash: ph,
        amountBase: lspLock,
        expiryUnix: tlcExpiryUnix,
      });

      inv.status = "Received";
      inv.tlcExpiryUnix = tlcExpiryUnix;
      paymentsByHash.set(ph, {
        paymentHash: ph,
        status: "Inflight",
        feeBase,
        paymentPreimage: null,
      });

      return ok({
        payment_hash: `0x${ph}`,
        status: "Inflight",
        fee: toHex(feeBase),
      });
    }

    if (role === "Buyer" && method === "get_payment") {
      const ph = normalize0xHash32(params.payment_hash);
      const pay = paymentsByHash.get(ph);
      if (!pay) return err(-32004, "payment not found");
      return ok({
        payment_hash: `0x${pay.paymentHash}`,
        status: pay.status,
        fee: toHex(pay.feeBase),
        ...(pay.paymentPreimage ? { payment_preimage: pay.paymentPreimage } : {}),
      });
    }

    if (role === "Seller" && method === "settle_invoice") {
      const ph = normalize0xHash32(params.payment_hash);
      const preHex = normalize0xHash32(params.payment_preimage);
      const sha = crypto
        .createHash("sha256")
        .update(Buffer.from(preHex, "hex"))
        .digest("hex");
      if (sha !== ph) {
        return err(-32602, "payment_preimage SHA-256 mismatch");
      }
      const inv = invoicesByHash.get(ph);
      if (!inv) return err(-32004, "invoice not found");
      if (inv.status !== "Received") {
        return err(-32005, "invoice is not in Received status");
      }
      inv.status = "Paid";

      const idx1 = chBuyerLsp.pendingTlcs.findIndex((t) => t.paymentHash === ph);
      if (idx1 >= 0) {
        const [tlc] = chBuyerLsp.pendingTlcs.splice(idx1, 1);
        chBuyerLsp.sideBLocal += tlc.amountBase;
      }
      const idx2 = chLspSeller.pendingTlcs.findIndex((t) => t.paymentHash === ph);
      if (idx2 >= 0) {
        const [tlc] = chLspSeller.pendingTlcs.splice(idx2, 1);
        chLspSeller.sideBLocal += tlc.amountBase;
      }

      const pay = paymentsByHash.get(ph);
      if (pay) {
        pay.status = "Success";
        pay.paymentPreimage = `0x${preHex}`;
      }
      return ok({});
    }

    if (role === "Seller" && method === "cancel_invoice") {
      const ph = normalize0xHash32(params.payment_hash);
      const inv = invoicesByHash.get(ph);
      if (inv) {
        inv.status = "Cancelled";
      }
      const idx1 = chBuyerLsp.pendingTlcs.findIndex((t) => t.paymentHash === ph);
      if (idx1 >= 0) {
        const [tlc] = chBuyerLsp.pendingTlcs.splice(idx1, 1);
        chBuyerLsp.sideALocal += tlc.amountBase;
      }
      const idx2 = chLspSeller.pendingTlcs.findIndex((t) => t.paymentHash === ph);
      if (idx2 >= 0) {
        const [tlc] = chLspSeller.pendingTlcs.splice(idx2, 1);
        chLspSeller.sideALocal += tlc.amountBase;
      }
      const pay = paymentsByHash.get(ph);
      if (pay) {
        pay.status = "Failed";
      }
      return ok({});
    }

    if (role === "Buyer" && method === "new_invoice") {
      const amountBase = parseHexBigInt(params.amount);
      const ph = normalize0xHash32(params.payment_hash);
      const preHex = normalize0xHash32(params.payment_preimage);
      const addr = `fibt1rev_${ph.slice(0, 16)}`;
      buyerHashByInvoice.set(addr, ph);
      buyerPreimageByHash.set(ph, `0x${preHex}`);
      buyerInvoicesByHash.set(ph, {
        paymentHash: ph,
        amountBase,
        status: "Open",
        tlcExpiryUnix: null,
      });
      return ok({ invoice_address: addr, invoice: { currency: "Fibt" } });
    }

    if (role === "Buyer" && method === "cancel_invoice") {
      const ph = normalize0xHash32(params.payment_hash);
      const inv = buyerInvoicesByHash.get(ph);
      if (inv) inv.status = "Cancelled";
      return ok({});
    }

    if (role === "Seller" && method === "send_payment") {
      const invoiceAddr = String(params.invoice ?? "").trim();
      const ph = buyerHashByInvoice.get(invoiceAddr);
      const inv = ph ? buyerInvoicesByHash.get(ph) : undefined;
      if (!ph || !inv) return err(-32004, "unknown buyer rebalance invoice");
      if (inv.status !== "Open") return err(-32005, "buyer invoice not Open");

      const feeBase = expectedFeeBase(inv.amountBase);
      const sellerDebit = inv.amountBase + feeBase;
      const buyerCredit = inv.amountBase;
      if (chLspSeller.sideBLocal < sellerDebit) {
        return err(-32010, "insufficient Seller channel liquidity");
      }
      if (chBuyerLsp.sideBLocal < buyerCredit) {
        return err(-32010, "insufficient LSP->Buyer channel liquidity");
      }
      chLspSeller.sideBLocal -= sellerDebit;
      chLspSeller.sideALocal += sellerDebit;
      chBuyerLsp.sideBLocal -= buyerCredit;
      chBuyerLsp.sideALocal += buyerCredit;
      inv.status = "Paid";
      const pre = buyerPreimageByHash.get(ph) ?? null;
      sellerPaymentsByHash.set(ph, {
        paymentHash: ph,
        status: "Success",
        feeBase,
        paymentPreimage: pre,
      });
      return ok({
        payment_hash: `0x${ph}`,
        status: "Success",
        fee: toHex(feeBase),
        payment_preimage: pre,
      });
    }

    if (role === "Seller" && method === "get_payment") {
      const ph = normalize0xHash32(params.payment_hash);
      const pay = sellerPaymentsByHash.get(ph);
      if (!pay) return err(-32004, "payment not found");
      return ok({
        payment_hash: `0x${pay.paymentHash}`,
        status: pay.status,
        fee: toHex(pay.feeBase),
        ...(pay.paymentPreimage ? { payment_preimage: pay.paymentPreimage } : {}),
      });
    }

    return err(-32601, `unsupported RPC method '${method}'`);
  }

  return { handleRpc };
}

async function startRpcNode(
  role: TrioRole,
  handler: (role: TrioRole, body: { id?: unknown; method?: string; params?: unknown[] }) => unknown
): Promise<{ url: string; close: () => Promise<void> }> {
  const server = http.createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on("data", (c) => chunks.push(Buffer.from(c)));
    req.on("end", () => {
      try {
        const parsed = JSON.parse(Buffer.concat(chunks).toString("utf8"));
        const resp = handler(role, parsed);
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(JSON.stringify(resp));
      } catch (err) {
        res.writeHead(400, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            jsonrpc: "2.0",
            id: null,
            error: { code: -32700, message: String(err) },
          })
        );
      }
    });
  });

  await new Promise<void>((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error(`Failed binding mock RPC node ${role}`);
  }
  return {
    url: `http://127.0.0.1:${addr.port}`,
    close: async () => {
      server.closeAllConnections?.();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

async function allocateFreePort(): Promise<number> {
  const srv = net.createServer();
  await new Promise<void>((resolve) => {
    srv.listen(0, "127.0.0.1", () => resolve());
  });
  const addr = srv.address();
  if (!addr || typeof addr === "string") {
    srv.close();
    throw new Error("Failed to allocate ephemeral port");
  }
  const { port } = addr;
  await new Promise<void>((resolve) => srv.close(() => resolve()));
  return port;
}

function attachBufferedOutput(proc: ChildProcess, maxBytes = 8192): () => string {
  let buf = "";
  const append = (chunk: Buffer | string) => {
    buf += chunk.toString();
    if (buf.length > maxBytes) {
      buf = buf.slice(buf.length - maxBytes);
    }
  };
  proc.stdout?.on("data", append);
  proc.stderr?.on("data", append);
  return () => buf.trim();
}

function assertStandaloneBuiltWithDevPubkey(): void {
  const chunksDir = path.join(WEB_ROOT, ".next/static/chunks");
  if (!fs.existsSync(chunksDir)) {
    throw new Error(
      `Missing ${chunksDir}. Rebuild apps/web with NEXT_PUBLIC_WORKER_PUBKEY_ED25519=${DEV_WORKER_PUBKEY_HEX}.`
    );
  }
  const stack = [chunksDir];
  while (stack.length > 0) {
    const dir = stack.pop()!;
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const fullPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        stack.push(fullPath);
      } else if (entry.name.endsWith(".js")) {
        const content = fs.readFileSync(fullPath, "utf8");
        if (content.includes(DEV_WORKER_PUBKEY_HEX)) {
          return;
        }
      }
    }
  }
  throw new Error(
    `Standalone Next.js client chunks in ${chunksDir} were not built with DEV_WORKER_PUBKEY_HEX (${DEV_WORKER_PUBKEY_HEX}). Run \`npm --prefix apps/web run build\` using apps/web/.env.example before test:e2e.`
  );
}

async function waitForHttpReady(
  url: string,
  getProcessOutput: () => string,
  timeoutMs = 20_000
): Promise<void> {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.status < 500) {
        await res.arrayBuffer();
        return;
      }
    } catch {
      // Retry until ready.
    }
    await new Promise((r) => setTimeout(r, 150));
  }
  const logs = getProcessOutput();
  throw new Error(
    `Timed out waiting for ${url}${logs ? `\nRecent process output:\n${logs}` : ""}`
  );
}

async function killProcessTree(proc: ChildProcess | null): Promise<void> {
  if (!proc || proc.pid === undefined) {
    return;
  }
  if (proc.exitCode !== null || proc.signalCode !== null) {
    return;
  }
  const exitPromise = new Promise<void>((resolve) => {
    proc.once("exit", () => resolve());
  });
  try {
    proc.kill("SIGTERM");
  } catch {
    // Fallback below.
  }
  const exitedCleanly = await Promise.race([
    exitPromise.then(() => true),
    new Promise<boolean>((resolve) => setTimeout(() => resolve(false), 1_500)),
  ]);
  if (!exitedCleanly) {
    if (process.platform === "win32") {
      try {
        execFileSync("taskkill", ["/PID", String(proc.pid), "/T", "/F"], {
          stdio: "ignore",
        });
      } catch {
        // Process already exited.
      }
    } else {
      try {
        proc.kill("SIGKILL");
      } catch {
        // Process already exited.
      }
    }
    await Promise.race([
      exitPromise,
      new Promise<void>((resolve) => setTimeout(resolve, 1_500)),
    ]);
  }
}

export interface RealStackHarness {
  baseUrl: string;
  apiUrl: string;
  webUrl: string;
  stop: () => Promise<void>;
}

/**
 * Boots the real compiled `kagidrop-api` binary + localhost 3-node Fiber mock trio +
 * real standalone `kagidrop-web` Next.js server behind an unbuffered same-origin Node HTTP proxy.
 */
export async function startRealStackHarness(): Promise<RealStackHarness> {
  const apiTargetBin = path.resolve(
    REPO_ROOT,
    "apps/api/target/debug",
    process.platform === "win32" ? "kagidrop-api.exe" : "kagidrop-api"
  );
  if (process.env.KAGIDROP_SKIP_CARGO_BUILD !== "1") {
    execFileSync(
      "cargo",
      ["build", "--manifest-path", API_MANIFEST, "--bin", "kagidrop-api", "-j", "2"],
      { cwd: REPO_ROOT, stdio: "inherit" }
    );
  }
  if (!fs.existsSync(apiTargetBin)) {
    throw new Error(`Missing compiled kagidrop-api binary at ${apiTargetBin}`);
  }

  const directWebServer = path.join(WEB_ROOT, ".next/standalone/server.js");
  const nestedWebServer = path.join(WEB_ROOT, ".next/standalone/apps/web/server.js");
  const webServerScript = fs.existsSync(directWebServer)
    ? directWebServer
    : fs.existsSync(nestedWebServer)
      ? nestedWebServer
      : null;
  if (!webServerScript) {
    throw new Error(
      "Missing standalone kagidrop-web server. Run `npm --prefix apps/web run build` first."
    );
  }

  assertStandaloneBuiltWithDevPubkey();

  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), "kagidrop-real-stack-"));
  const blobsDir = path.join(tempDir, "blobs");
  const dbPath = path.join(tempDir, "kagidrop.db");
  fs.mkdirSync(blobsDir, { recursive: true });

  const trioState = createMockFiberTrioState();
  let buyerNode: { url: string; close: () => Promise<void> } | null = null;
  let lspNode: { url: string; close: () => Promise<void> } | null = null;
  let sellerNode: { url: string; close: () => Promise<void> } | null = null;
  let apiProc: ChildProcess | null = null;
  let webProc: ChildProcess | null = null;
  let proxyServer: http.Server | null = null;

  const stop = async () => {
    if (proxyServer) {
      proxyServer.closeAllConnections?.();
      await new Promise<void>((resolve) => proxyServer!.close(() => resolve()));
      proxyServer = null;
    }
    await killProcessTree(apiProc);
    apiProc = null;
    await killProcessTree(webProc);
    webProc = null;
    if (buyerNode) {
      await buyerNode.close();
      buyerNode = null;
    }
    if (lspNode) {
      await lspNode.close();
      lspNode = null;
    }
    if (sellerNode) {
      await sellerNode.close();
      sellerNode = null;
    }

    for (let attempt = 0; attempt < 5; attempt += 1) {
      try {
        fs.rmSync(tempDir, { recursive: true, force: true });
        break;
      } catch {
        await new Promise((r) => setTimeout(r, 150));
      }
    }
  };

  try {
    buyerNode = await startRpcNode("Buyer", trioState.handleRpc);
    lspNode = await startRpcNode("LSP", trioState.handleRpc);
    sellerNode = await startRpcNode("Seller", trioState.handleRpc);

    const apiPort = await allocateFreePort();
    const webPort = await allocateFreePort();
    const dbUrl = `sqlite://${dbPath.replace(/\\/g, "/")}?mode=rwc`;
    apiProc = spawn(apiTargetBin, [], {
      cwd: REPO_ROOT,
      env: {
        ...process.env,
        KAGIDROP_ENV: "development",
        BIND_ADDR: `127.0.0.1:${apiPort}`,
        FIBER_NETWORK_CURRENCY: "Fibt",
        FNN_BUYER_RPC_URL: buyerNode.url,
        FNN_LSP_RPC_URL: lspNode.url,
        FNN_SELLER_RPC_URL: sellerNode.url,
        CKB_DEVNET_RPC_URL: lspNode.url,
        UDT_TYPE_SCRIPT_JSON: JSON.stringify(UDT_TYPE_SCRIPT),
        STORAGE_BACKEND: "local",
        REBALANCER_MODE: "auto",
        DATABASE_URL: dbUrl,
        LOCAL_STORAGE_DIR: blobsDir,
        DEMO_BOOTSTRAPPER_ENABLED: "false",
        ENABLE_HOLD_INVOICE_REISSUE: "false",
        RATE_LIMIT_DROPS_PER_MIN: "120",
        RATE_LIMIT_DROPS_BURST: "30",
        RATE_LIMIT_DEMO_PAY_PER_MIN: "120",
        RATE_LIMIT_DEMO_PAY_BURST: "30",
        WORKER_ED25519_PRIVKEY: DEV_WORKER_PRIVKEY_HEX,
        EXPECTED_WORKER_PUBKEY_ED25519: DEV_WORKER_PUBKEY_HEX,
        RUST_LOG: "warn",
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    const getApiOutput = attachBufferedOutput(apiProc);

    webProc = spawn(process.execPath, [webServerScript], {
      cwd: path.dirname(webServerScript),
      env: {
        ...process.env,
        PORT: String(webPort),
        HOSTNAME: "127.0.0.1",
        NODE_ENV: "production",
        KAGIDROP_ENV: "development",
        NEXT_PUBLIC_WORKER_PUBKEY_ED25519: DEV_WORKER_PUBKEY_HEX,
      },
      stdio: ["ignore", "pipe", "pipe"],
    });
    const getWebOutput = attachBufferedOutput(webProc);

    const apiUrl = `http://127.0.0.1:${apiPort}`;
    const webUrl = `http://127.0.0.1:${webPort}`;

    await Promise.all([
      waitForHttpReady(`${apiUrl}/api/config`, getApiOutput),
      waitForHttpReady(`${webUrl}/`, getWebOutput),
    ]);

    proxyServer = http.createServer((req, res) => {
      const reqUrl = req.url ?? "/";
      const isApi = reqUrl === "/api" || reqUrl.startsWith("/api/");
      const targetPort = isApi ? apiPort : webPort;
      res.socket?.setNoDelay?.(true);

      const proxyReq = http.request(
        {
          hostname: "127.0.0.1",
          port: targetPort,
          path: reqUrl,
          method: req.method,
          headers: {
            ...req.headers,
            host: `127.0.0.1:${targetPort}`,
          },
        },
        (proxyRes) => {
          res.writeHead(proxyRes.statusCode ?? 502, proxyRes.headers);
          res.flushHeaders?.();
          proxyRes.on("data", (chunk) => {
            res.write(chunk);
          });
          proxyRes.on("end", () => {
            res.end();
          });
        }
      );

      proxyReq.on("error", () => {
        if (res.headersSent) {
          res.destroy();
          return;
        }
        res.writeHead(502);
        res.end("Bad Gateway");
      });

      res.on("close", () => {
        if (!res.writableEnded && !proxyReq.destroyed) {
          proxyReq.destroy();
        }
      });

      req.pipe(proxyReq);
    });

    await new Promise<void>((resolve) => {
      proxyServer!.listen(0, "127.0.0.1", () => resolve());
    });
    const proxyAddr = proxyServer.address();
    if (!proxyAddr || typeof proxyAddr === "string") {
      throw new Error("Failed to bind reverse proxy");
    }

    return {
      baseUrl: `http://127.0.0.1:${proxyAddr.port}`,
      apiUrl,
      webUrl,
      stop,
    };
  } catch (err) {
    await stop();
    throw err;
  }
}
