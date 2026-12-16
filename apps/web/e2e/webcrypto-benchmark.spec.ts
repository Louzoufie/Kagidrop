import crypto from "node:crypto";
import http from "node:http";
import { expect, test } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  DEV_WORKER_PRIVKEY_HEX,
  encryptDropPayload,
  SAMPLE_PNG_BYTES,
  SAMPLE_SALT_B64URL,
  signManifestFixture,
} from "./helpers/fixtures";

const FIFTY_MB_BYTES = 52_428_800;
const TWO_HUNDRED_MB_BYTES = 209_715_200;

interface BenchmarkServerHandle {
  baseUrl: string;
  dropId: string;
  saltB64url: string;
  expectedFullSha256: string;
  close: () => Promise<void>;
}

function buildBenchmarkPayload(payloadBytes: number) {
  // Build deterministic compressible/patterned payload without committing binary blobs.
  const plaintext = Buffer.allocUnsafe(payloadBytes);
  const pattern = Buffer.from(
    "KagiDrop-NFR8-WebCrypto-2026-Benchmark-Block-0123456789ABCDEF!"
  );
  for (let offset = 0; offset < plaintext.length; offset += pattern.length) {
    pattern.copy(
      plaintext,
      offset,
      0,
      Math.min(pattern.length, plaintext.length - offset)
    );
  }
  const saltB64url = SAMPLE_SALT_B64URL;
  const preimageHex = "77".repeat(32);
  const { ciphertext, paymentHashHex } = encryptDropPayload(
    plaintext,
    preimageHex,
    saltB64url
  );
  const plaintextSha256 = crypto
    .createHash("sha256")
    .update(plaintext)
    .digest("hex");
  return {
    plaintext,
    ciphertext,
    paymentHashHex,
    preimageHex,
    saltB64url,
    plaintextSha256,
  };
}

async function startBenchmarkProxyServer(params: {
  dropId: string;
  payloadBytes: number;
  filename: string;
}): Promise<BenchmarkServerHandle> {
  const upstreamPort = Number.parseInt(
    process.env.PLAYWRIGHT_WEB_PORT ?? "13002",
    10
  );

  let metadataJson = "";
  let sseBody = "";
  let ciphertext: Buffer;
  let saltB64url = SAMPLE_SALT_B64URL;
  let expectedSha256 = "";

  {
    const built = buildBenchmarkPayload(params.payloadBytes);
    ciphertext = built.ciphertext;
    saltB64url = built.saltB64url;
    expectedSha256 = built.plaintextSha256;
    const expiresAt = Math.floor(Date.now() / 1000) + 86_400;

    const manifest = await signManifestFixture({
      drop_id: params.dropId,
      file_type: "zip",
      filename: params.filename,
      plaintext: built.plaintext,
      ciphertext,
      previewBytes: SAMPLE_PNG_BYTES,
      payment_hash: built.paymentHashHex,
      udt_amount: "100000000",
      expiry_unix: expiresAt,
      zip_entries: [
        {
          path: "payload/benchmark.bin",
          size_bytes: params.payloadBytes,
          sha256: built.plaintextSha256,
        },
      ],
      privKeyHex: DEV_WORKER_PRIVKEY_HEX,
    });

    metadataJson = JSON.stringify({
      drop_id: params.dropId,
      status: "Settled",
      is_demo: false,
      hold_invoice: `fibt1hold_${params.dropId.toLowerCase()}`,
      preview_url: `/api/drops/${params.dropId}/preview`,
      ciphertext_url: `/api/drops/${params.dropId}/ciphertext`,
      net_udt_base: "100000000",
      fee_base: "1500000",
      buyer_total_base: "101500000",
      expires_at: expiresAt,
      can_reissue: false,
      settled_preimage_hex: built.preimageHex,
      manifest,
    });

    sseBody = `event: status\ndata: ${JSON.stringify({
      status: "Settled",
      preimage_hex: built.preimageHex,
    })}\n\n`;
  }

  const server = http.createServer((req, res) => {
    const reqUrl = req.url ?? "/";
    if (reqUrl === `/api/drops/${params.dropId}`) {
      res.writeHead(200, {
        "Content-Type": "application/json",
        "Cache-Control": "no-store",
      });
      res.end(metadataJson);
      return;
    }
    if (reqUrl === `/api/drops/${params.dropId}/events`) {
      res.writeHead(200, {
        "Content-Type": "text/event-stream",
        "Cache-Control": "no-cache",
      });
      res.end(sseBody);
      return;
    }
    if (reqUrl === `/api/drops/${params.dropId}/ciphertext`) {
      res.writeHead(200, {
        "Content-Type": "application/octet-stream",
        "Content-Length": String(ciphertext.byteLength),
        "Cache-Control": "no-store",
      });
      res.end(ciphertext);
      return;
    }

    // Proxy all Next.js document & static chunk requests to standalone kagidrop-web.
    const proxyReq = http.request(
      {
        hostname: "127.0.0.1",
        port: upstreamPort,
        path: reqUrl,
        method: req.method,
        headers: {
          ...req.headers,
          host: `127.0.0.1:${upstreamPort}`,
        },
      },
      (proxyRes) => {
        res.writeHead(proxyRes.statusCode ?? 502, proxyRes.headers);
        proxyRes.pipe(res);
      }
    );
    proxyReq.on("error", () => {
      if (!res.headersSent) {
        res.writeHead(502);
      }
      res.end("Upstream error");
    });
    req.pipe(proxyReq);
  });

  await new Promise<void>((resolve) => {
    server.listen(0, "127.0.0.1", () => resolve());
  });
  const addr = server.address();
  if (!addr || typeof addr === "string") {
    throw new Error("Failed to bind benchmark HTTP server");
  }

  return {
    baseUrl: `http://127.0.0.1:${addr.port}`,
    dropId: params.dropId,
    saltB64url,
    expectedFullSha256: expectedSha256,
    close: async () => {
      server.closeAllConnections?.();
      await new Promise<void>((resolve) => server.close(() => resolve()));
    },
  };
}

test.describe("Cross-Browser SubtleCrypto Benchmarks (NFR-8, P0-013)", () => {
  test("decrypts and SHA-256 verifies 50 MB archive in < 5,000 ms", async ({
    page,
  }, testInfo) => {
    test.skip(
      testInfo.project.name === "chromium-mobile",
      "NFR-8 50 MB / 200 MB desktop SubtleCrypto throughput benchmark runs on desktop browser engines"
    );

    const guard = await attachRuntimeErrorGuard(page);
    const srv = await startBenchmarkProxyServer({
      dropId: "kd_01JFKAGIDROP55BENCH50MB1",
      payloadBytes: FIFTY_MB_BYTES,
      filename: "benchmark-50mb.zip",
    });

    try {
      await page.goto(`${srv.baseUrl}/d/${srv.dropId}#s=${srv.saltB64url}`);
      await expect(page.getByTestId("download-verified-btn")).toBeVisible({
        timeout: 20_000,
      });

      const timing = await page.evaluate((dropId) => {
        const resources = performance.getEntriesByType(
          "resource"
        ) as PerformanceResourceTiming[];
        const ctEntry = resources.find((r) =>
          r.name.includes(`/api/drops/${dropId}/ciphertext`)
        );
        const now = performance.now();
        return {
          fetchMs: ctEntry ? ctEntry.responseEnd - ctEntry.startTime : -1,
          cryptoPlusVerifyMs: ctEntry ? now - ctEntry.responseEnd : -1,
          totalFromFetchStartMs: ctEntry ? now - ctEntry.startTime : -1,
        };
      }, srv.dropId);

      console.log(
        `[NFR-8][${testInfo.project.name}] 50 MB WebCrypto timing:`,
        JSON.stringify(timing)
      );
      expect(timing.cryptoPlusVerifyMs).toBeGreaterThan(0);
      expect(timing.cryptoPlusVerifyMs).toBeLessThan(5_000);
      expect(timing.totalFromFetchStartMs).toBeLessThan(5_000);
      await expect(page.getByTestId("blender-state-vignette")).toContainText(
        "Vault Unlocked"
      );
      const shaStatus = page.getByText(/SHA-256:.*\(Match\)/);
      await expect(shaStatus).toHaveAttribute("title", srv.expectedFullSha256);
      await expect(shaStatus).toContainText(
        `${srv.expectedFullSha256.slice(0, 4)}...${srv.expectedFullSha256.slice(-4)} (Match)`
      );
      const downloadPromise = page.waitForEvent("download");
      await page.getByTestId("download-verified-btn").click();
      const download = await downloadPromise;
      expect(download.suggestedFilename()).toBe("benchmark-50mb.zip");
      const dlPath = await download.path();
      expect(dlPath).not.toBeNull();
      const stat = (await import("node:fs")).statSync(dlPath!);
      expect(stat.size).toBe(FIFTY_MB_BYTES);

      guard.assertZeroErrors();
    } finally {
      await srv.close();
    }
  });

  test("decrypts and SHA-256 verifies 200 MB archive in < 15,000 ms", async ({
    page,
  }, testInfo) => {
    test.skip(
      testInfo.project.name === "chromium-mobile",
      "NFR-8 50 MB / 200 MB desktop SubtleCrypto throughput benchmark runs on desktop browser engines"
    );

    test.setTimeout(90_000);
    const guard = await attachRuntimeErrorGuard(page);
    const srv = await startBenchmarkProxyServer({
      dropId: "kd_01JFKAGIDROP55BENCH200M1",
      payloadBytes: TWO_HUNDRED_MB_BYTES,
      filename: "benchmark-200mb.zip",
    });

    try {
      await page.goto(`${srv.baseUrl}/d/${srv.dropId}#s=${srv.saltB64url}`);
      await expect(page.getByTestId("download-verified-btn")).toBeVisible({
        timeout: 45_000,
      });

      const timing = await page.evaluate((dropId) => {
        const resources = performance.getEntriesByType(
          "resource"
        ) as PerformanceResourceTiming[];
        const ctEntry = resources.find((r) =>
          r.name.includes(`/api/drops/${dropId}/ciphertext`)
        );
        const now = performance.now();
        return {
          fetchMs: ctEntry ? ctEntry.responseEnd - ctEntry.startTime : -1,
          cryptoPlusVerifyMs: ctEntry ? now - ctEntry.responseEnd : -1,
          totalFromFetchStartMs: ctEntry ? now - ctEntry.startTime : -1,
        };
      }, srv.dropId);

      console.log(
        `[NFR-8][${testInfo.project.name}] 200 MB WebCrypto timing:`,
        JSON.stringify(timing)
      );
      expect(timing.cryptoPlusVerifyMs).toBeGreaterThan(0);
      expect(timing.cryptoPlusVerifyMs).toBeLessThan(15_000);
      expect(timing.totalFromFetchStartMs).toBeLessThan(15_000);
      await expect(page.getByTestId("blender-state-vignette")).toContainText(
        "Vault Unlocked"
      );
      const shaStatus = page.getByText(/SHA-256:.*\(Match\)/);
      await expect(shaStatus).toHaveAttribute("title", srv.expectedFullSha256);
      await expect(shaStatus).toContainText(
        `${srv.expectedFullSha256.slice(0, 4)}...${srv.expectedFullSha256.slice(-4)} (Match)`
      );
      const downloadPromise = page.waitForEvent("download");
      await page.getByTestId("download-verified-btn").click();
      const download = await downloadPromise;
      expect(download.suggestedFilename()).toBe("benchmark-200mb.zip");
      const dlPath = await download.path();
      expect(dlPath).not.toBeNull();
      const stat = (await import("node:fs")).statSync(dlPath!);
      expect(stat.size).toBe(TWO_HUNDRED_MB_BYTES);

      guard.assertZeroErrors();
    } finally {
      await srv.close();
    }
  });
});
