import crypto from "node:crypto";
import fs from "node:fs";
import { expect, test } from "@playwright/test";
import { attachRuntimeErrorGuard } from "./helpers/fixtures";
import { startRealStackHarness } from "./helpers/real-stack-harness";

function crc32(buf: Uint8Array): number {
  let crc = 0xffffffff;
  for (let i = 0; i < buf.length; i += 1) {
    crc ^= buf[i];
    for (let bit = 0; bit < 8; bit += 1) {
      crc = crc & 1 ? (crc >>> 1) ^ 0xedb88320 : crc >>> 1;
    }
  }
  return (crc ^ 0xffffffff) >>> 0;
}

/** Builds a minimal valid PKZIP (Store method 0) archive containing 1 verifiable file. */
function buildValidSingleFileZip(entryName: string, content: Buffer): Buffer {
  const nameBuf = Buffer.from(entryName, "utf8");
  const crc = crc32(content);
  const size = content.length;

  // Local file header (30 bytes + name)
  const localHeader = Buffer.alloc(30 + nameBuf.length);
  localHeader.writeUInt32LE(0x04034b50, 0);
  localHeader.writeUInt16LE(20, 4); // version needed
  localHeader.writeUInt16LE(0x0800, 6); // UTF-8 flag
  localHeader.writeUInt16LE(0, 8); // method 0 = STORE
  localHeader.writeUInt16LE(0, 10); // mod time
  localHeader.writeUInt16LE(0x5421, 12); // mod date
  localHeader.writeUInt32LE(crc, 14);
  localHeader.writeUInt32LE(size, 18);
  localHeader.writeUInt32LE(size, 22);
  localHeader.writeUInt16LE(nameBuf.length, 26);
  localHeader.writeUInt16LE(0, 28); // extra length
  nameBuf.copy(localHeader, 30);

  const cdOffset = localHeader.length + content.length;

  // Central directory header (46 bytes + name)
  const cdHeader = Buffer.alloc(46 + nameBuf.length);
  cdHeader.writeUInt32LE(0x02014b50, 0);
  cdHeader.writeUInt16LE(20, 4); // version made by
  cdHeader.writeUInt16LE(20, 6); // version needed
  cdHeader.writeUInt16LE(0x0800, 8); // UTF-8 flag
  cdHeader.writeUInt16LE(0, 10); // method 0 = STORE
  cdHeader.writeUInt16LE(0, 12); // mod time
  cdHeader.writeUInt16LE(0x5421, 14); // mod date
  cdHeader.writeUInt32LE(crc, 16);
  cdHeader.writeUInt32LE(size, 20);
  cdHeader.writeUInt32LE(size, 24);
  cdHeader.writeUInt16LE(nameBuf.length, 28);
  cdHeader.writeUInt16LE(0, 30); // extra len
  cdHeader.writeUInt16LE(0, 32); // comment len
  cdHeader.writeUInt16LE(0, 34); // disk start
  cdHeader.writeUInt16LE(0, 36); // internal attrs
  cdHeader.writeUInt32LE(0, 38); // external attrs
  cdHeader.writeUInt32LE(0, 42); // local header offset
  nameBuf.copy(cdHeader, 46);

  // End of central directory (22 bytes)
  const eocd = Buffer.alloc(22);
  eocd.writeUInt32LE(0x06054b50, 0);
  eocd.writeUInt16LE(0, 4);
  eocd.writeUInt16LE(0, 6);
  eocd.writeUInt16LE(1, 8);
  eocd.writeUInt16LE(1, 10);
  eocd.writeUInt32LE(cdHeader.length, 12);
  eocd.writeUInt32LE(cdOffset, 16);
  eocd.writeUInt16LE(0, 20);

  return Buffer.concat([localHeader, content, cdHeader, eocd]);
}

test.describe("Timed Real-Stack Judge Flow SM-1 (< 45s) (P0-012)", () => {
  test("executes full Seller upload -> Ed25519 manifest -> 1-click Demo Pay -> SSE Settled + K -> WebCrypto decrypt & SHA-256 verify -> /dashboard fee increment in < 45,000 ms", async ({
    page,
  }, testInfo) => {
    test.skip(
      testInfo.project.name === "chromium-mobile",
      "Real-stack SM-1 Judge showcase runs on desktop browsers"
    );

    test.setTimeout(90_000);
    const guard = await attachRuntimeErrorGuard(page);
    const stack = await startRealStackHarness();

    try {
      const zipPayload = buildValidSingleFileZip(
        "deliverable/readme.txt",
        Buffer.from("KagiDrop real-stack SM-1 verified atomic deliverable 2026!\n", "utf8")
      );
      const expectedZipSha256 = crypto
        .createHash("sha256")
        .update(zipPayload)
        .digest("hex");

      // Navigate to Seller Studio behind same-origin reverse proxy -> kagidrop-web + kagidrop-api.
      await page.goto(`${stack.baseUrl}/`);
      await expect(page.getByTestId("dropzone")).toBeVisible();

      const tFlowStart = performance.now();

      // 1) Upload valid ZIP archive + set 100 UDT net payout price.
      await page.locator('input[type="file"]').setInputFiles({
        name: "judge-showcase.zip",
        mimeType: "application/zip",
        buffer: zipPayload,
      });
      await expect(page.getByTestId("selected-file-chip")).toContainText(
        "judge-showcase.zip"
      );

      await page.getByTestId("net-price-input").fill("100");
      await expect(page.getByTestId("fee-buyer-total")).toHaveText("101.50 UDT");

      await page.getByTestId("create-drop-btn").click();
      await expect(page.getByTestId("delivery-link-box")).toBeVisible({
        timeout: 15_000,
      });

      const buyerRelativeHref = await page
        .getByTestId("open-buyer-preview-link")
        .getAttribute("href");
      expect(buyerRelativeHref).toMatch(/^\/d\/kd_[0-9A-Z]{26}#s=[A-Za-z0-9_-]{22}$/);

      // 2) Open Buyer Delivery Link (#s= preserved client-side only).
      await page.goto(`${stack.baseUrl}${buyerRelativeHref}`);
      await expect(page.getByTestId("trust-badges-row")).toBeVisible({
        timeout: 15_000,
      });
      await expect(page.getByTestId("zip-tree-inspector")).toContainText(
        "deliverable/readme.txt"
      );
      await expect(page.getByTestId("hold-invoice-card")).toContainText(
        "101.50 UDT"
      );

      // 3) 1-click Demo Pay -> SSE Held -> Settled + preimage K -> WebCrypto decrypt + SHA-256 verify (no auto-download).
      const observedDownloads: unknown[] = [];
      const onDownload = (d: unknown) => {
        observedDownloads.push(d);
      };
      page.on("download", onDownload);
      try {
        await page.getByTestId("demo-pay-btn").click();

        await expect(page.getByTestId("download-verified-btn")).toBeVisible({
          timeout: 20_000,
        });
        await expect(page.getByTestId("blender-state-vignette")).toContainText(
          "Vault Unlocked"
        );
        await expect(page.getByTestId("htlc-step-4")).toContainText("Done");
        await page.waitForTimeout(150);
        expect(observedDownloads).toHaveLength(0);

        // Verify explicit click on Download Verified File triggers plaintext download matching original ZIP SHA-256.
        const downloadPromise = page.waitForEvent("download");
        await page.getByTestId("download-verified-btn").click();
        const download = await downloadPromise;
        const downloadedPath = await download.path();
        expect(downloadedPath).not.toBeNull();
        const downloadedBytes = fs.readFileSync(downloadedPath!);
        const actualSha256 = crypto
          .createHash("sha256")
          .update(downloadedBytes)
          .digest("hex");
        expect(actualSha256).toBe(expectedZipSha256);
        expect(observedDownloads).toHaveLength(1);
      } finally {
        page.off("download", onDownload);
      }

      // 4) Navigate to /dashboard & confirm real LSP fee + settled drop telemetry increment.
      await page.goto(`${stack.baseUrl}/dashboard`);
      await expect(page.getByTestId("node-card-buyer")).toContainText("Online", {
        timeout: 15_000,
      });
      await expect(page.getByTestId("kpi-settled-drops")).toContainText("1");
      await expect(page.getByTestId("kpi-lsp-fees")).toContainText("1.50 UDT");
      await expect(page.getByTestId("drops-telemetry-table")).toContainText(
        "judge-showcase.zip"
      );

      const elapsedMs = Math.round(performance.now() - tFlowStart);
      console.log(
        `[SM-1][${testInfo.project.name}] Real-stack Judge flow elapsedMs=${elapsedMs}`
      );
      expect(elapsedMs).toBeLessThan(45_000);

      guard.assertZeroErrors();
    } finally {
      await stack.stop();
    }
  });
});
