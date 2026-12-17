import fs from "node:fs";
import { expect, test, type Download } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  buildSignedDropFixture,
  buildZipEntries,
  SAMPLE_PNG_BYTES,
  SAMPLE_ZIP_BYTES,
} from "./helpers/fixtures";

test.describe("Buyer Delivery Vault /d/[id]#s=... (P0-007, P0-008, P1-007, P1-008, UX-DR7)", () => {
  test("MissingSaltGuard blocks payment on missing or malformed URL #s, rejects [AQgw] manual salt, unlocks on canonical salt retaining focus, and verifies HD watermark modal + ManifestDrawer", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page);
    const fixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55BUYER00001",
      fileType: "png",
      filename: "bali-villa-render.png",
      netUdtBase: 150_000_000n,
    });

    await page.route(`**/api/drops/${fixture.dropId}`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(fixture.metadata),
      });
    });
    await page.route(`**/api/drops/${fixture.dropId}/preview`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "image/png",
        body: fixture.previewBytes,
      });
    });
    await page.route(`**/api/drops/${fixture.dropId}/events`, async (route) => {
      await route.fulfill({
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
        body: `event: status\ndata: ${JSON.stringify({ status: "Pending", preimage_hex: null })}\n\n`,
      });
    });

    // 1) Open with malformed non-canonical [AQgw] URL #s fragment -> hashReason === "invalid".
    await page.goto(`/d/${fixture.dropId}#s=k9P2mV8xQ4rT7nB1wZ5cAB`);
    await expect(page.getByTestId("missing-salt-guard")).toContainText(
      "Invalid decryption salt (#s)"
    );
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();

    // 2) Open WITHOUT #s fragment -> MissingSaltGuard blocks Pay CTA.
    await page.goto(`/d/${fixture.dropId}`);
    await expect(page.getByTestId("trust-badges-row")).toBeVisible();
    await expect(page.getByTestId("missing-salt-guard")).toBeVisible();
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();

    // Non-canonical [AQgw] trailing-bit salt in manual input keeps payment blocked and preserves focus.
    const saltInput = page.getByTestId("manual-salt-input");
    await saltInput.focus();
    await saltInput.fill("k9P2mV8xQ4rT7nB1wZ5cAB");
    await expect(page.getByTestId("missing-salt-guard")).toContainText(
      "Invalid decryption salt (#s)"
    );
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();
    await expect(saltInput).toBeFocused();

    // Canonical [AQgw] salt unlocks Pay CTA AND retains input focus.
    await saltInput.fill(fixture.saltB64url);
    await expect(page.getByTestId("missing-salt-guard")).toContainText(
      "Decryption salt verified locally"
    );
    await expect(page.getByTestId("demo-pay-btn")).toBeEnabled();
    await expect(saltInput).toBeFocused();

    // HdWatermarkModal: open, Zoom 100%, Esc closes and restores focus to trigger.
    const previewTrigger = page.getByTestId("hd-watermark-trigger");
    await previewTrigger.click();
    const hdModal = page.getByTestId("hd-watermark-modal");
    await expect(hdModal).toBeVisible();
    const zoomBtn = hdModal.getByRole("button", { name: "Zoom 100%" });
    await zoomBtn.click();
    await expect(hdModal.getByRole("button", { name: "Fit frame" })).toHaveAttribute(
      "aria-pressed",
      "true"
    );
    await page.keyboard.press("Escape");
    await expect(hdModal).toBeHidden();
    await expect(previewTrigger).toBeFocused();

    // ManifestDrawer expands RFC 8785 JCS JSON + raw hex fields on click.
    const manifestToggle = page.getByTestId("manifest-drawer-toggle");
    await expect(manifestToggle).toHaveAttribute("aria-expanded", "false");
    await manifestToggle.click();
    await expect(manifestToggle).toHaveAttribute("aria-expanded", "true");
    await expect(page.getByTestId("manifest-drawer-content")).toContainText(
      fixture.metadata.manifest.plaintext_sha256
    );

    guard.assertZeroErrors();
  });

  test("ZipTreeInspector filters 5,000 entries < 100ms, mobile > 50 MB OOM banner renders at 375x812, SSE reconnects after >= 2 errors, and Hold Invoice transitions Held -> Settled -> Retry local decrypt + ManualOfflineDecryptDrawer", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page, {
      allowHttpErrorStatuses: [503],
    });
    const entries = buildZipEntries(5_000);
    const fixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55ZIP500001",
      fileType: "zip",
      filename: "massive-assets.zip",
      plaintext: SAMPLE_ZIP_BYTES,
      plaintextSizeOverride: 60_000_000,
      zipEntries: entries,
    });

    const decryptFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55DECRYPT01",
      fileType: "zip",
      filename: "deliverable.zip",
      plaintext: Buffer.from("PK\x05\x06" + "0".repeat(18) + "kagidrop-verified-zip", "utf8"),
      zipEntries: entries,
    });

    // 1) Verify 5,000-entry ZipTreeInspector + > 50 MB mobile OOM banner at 375x812.
    await page.setViewportSize({ width: 375, height: 812 });
    await page.route(`**/api/drops/${fixture.dropId}`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(fixture.metadata),
      });
    });
    await page.route(`**/api/drops/${fixture.dropId}/events`, async (route) => {
      await route.fulfill({
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
        body: `event: status\ndata: ${JSON.stringify({ status: "Pending", preimage_hex: null })}\n\n`,
      });
    });

    await page.goto(`/d/${fixture.dropId}#s=${fixture.saltB64url}`);
    await expect(page.getByTestId("mobile-oom-banner")).toBeVisible();
    await expect(page.getByTestId("demo-pay-btn")).toBeEnabled();

    // Filter for entry #4995 (outside initial MAX_VISIBLE_ZIP_ROWS = 200) and wait inside DOM for exact commit before timing.
    const filterInput = page.getByTestId("zip-filter-input");
    await expect(filterInput).toBeVisible();
    const filterElapsedMs = await page.evaluate(async () => {
      const input = document.querySelector(
        '[data-testid="zip-filter-input"]'
      ) as HTMLInputElement;
      const container = document.querySelector(
        '[data-testid="zip-tree-inspector"]'
      ) as HTMLElement;
      const t0 = performance.now();
      const setter = Object.getOwnPropertyDescriptor(
        HTMLInputElement.prototype,
        "value"
      )!.set!;
      setter.call(input, "shaders/asset-4995");
      input.dispatchEvent(new Event("input", { bubbles: true }));
      while (
        !container.textContent?.includes("shaders/asset-4995.dat") ||
        !container.textContent?.includes("1 / 5000 matching")
      ) {
        await new Promise((r) => requestAnimationFrame(r));
      }
      return performance.now() - t0;
    });
    expect(filterElapsedMs).toBeLessThan(100);
    await expect(page.getByTestId("zip-tree-inspector")).toContainText(
      "shaders/asset-4995.dat"
    );
    await expect(page.getByTestId("zip-tree-inspector")).not.toContainText(
      "shaders/asset-0005.dat"
    );

    // 2) Verify demo-pay -> Held -> >= 2 SSE failures ("Live stream paused") -> Settled -> integrity failure -> Retry local decrypt -> ManualOfflineDecryptDrawer.
    let status: "Pending" | "Held" | "Settled" = "Pending";
    let forceSseOutage = false;
    let ciphertextAttempts = 0;

    await page.route(`**/api/drops/${decryptFixture.dropId}`, async (route) => {
      if (forceSseOutage) {
        await route.fulfill({
          status: 503,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "FIBER_RPC_UNAVAILABLE",
              message: "Temporary status outage",
            },
          }),
        });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          ...decryptFixture.metadata,
          status,
          settled_preimage_hex:
            status === "Settled" ? decryptFixture.preimageHex : null,
        }),
      });
    });
    await page.route(
      `**/api/drops/${decryptFixture.dropId}/events`,
      async (route) => {
        if (forceSseOutage) {
          await route.fulfill({
            status: 503,
            contentType: "text/plain",
            body: "stream paused",
          });
          return;
        }
        await route.fulfill({
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
          body: `event: status\ndata: ${JSON.stringify({
            status,
            preimage_hex:
              status === "Settled" ? decryptFixture.preimageHex : null,
          })}\n\n`,
        });
      }
    );
    await page.route(
      `**/api/drops/${decryptFixture.dropId}/demo-pay`,
      async (route) => {
        status = "Held";
        await route.fulfill({
          status: 202,
          contentType: "application/json",
          body: JSON.stringify({ status: "Inflight" }),
        });
      }
    );
    await page.route(
      `**/api/drops/${decryptFixture.dropId}/ciphertext`,
      async (route) => {
        ciphertextAttempts += 1;
        if (ciphertextAttempts === 1) {
          const corrupted = Buffer.from(decryptFixture.ciphertext);
          corrupted[corrupted.length - 1] ^= 0xff;
          await route.fulfill({
            status: 200,
            contentType: "application/octet-stream",
            body: corrupted,
          });
          return;
        }
        await route.fulfill({
          status: 200,
          contentType: "application/octet-stream",
          body: decryptFixture.ciphertext,
        });
      }
    );

    const downloads: Download[] = [];
    page.on("download", (d) => downloads.push(d));

    await page.goto(`/d/${decryptFixture.dropId}#s=${decryptFixture.saltB64url}`);
    await page.getByTestId("demo-pay-btn").click();
    await expect(page.getByTestId("htlc-step-2")).toHaveAttribute(
      "aria-current",
      "step"
    );

    // Induce >= 2 SSE failures and verify non-blocking reconnect banner, then heal into Settled.
    forceSseOutage = true;
    await expect(page.getByText("Live stream paused — reconnecting...")).toBeVisible({
      timeout: 10_000,
    });
    forceSseOutage = false;
    status = "Settled";

    await expect(
      page.getByRole("button", { name: "Retry local decrypt" })
    ).toBeVisible({ timeout: 10_000 });
    await expect(page.getByTestId("blender-state-vignette")).toContainText(
      "Verification failed"
    );

    // Retry local decrypt succeeds cleanly on 2nd fetch and unlocks vault WITHOUT firing an automatic download.
    await page.getByRole("button", { name: "Retry local decrypt" }).click();
    await expect(page.getByTestId("download-verified-btn")).toBeVisible();
    await expect(page.getByTestId("blender-state-vignette")).toContainText(
      "Vault Unlocked"
    );
    await expect(page.getByTestId("htlc-step-4")).toContainText("Done");
    await expect(
      page.locator('[data-testid="status-banner"][role="status"]').filter({
        hasText: "Vault Unlocked · SHA-256 Verified",
      })
    ).toContainText(
      "Decrypted and verified locally; use Download Verified File below to save."
    );
    await page.waitForTimeout(150);
    expect(downloads).toHaveLength(0);

    // Clicking Download Verified File triggers the verified plaintext download.
    const verifiedClickDownloadPromise = page.waitForEvent("download");
    await page.getByTestId("download-verified-btn").click();
    const verifiedClickDownload = await verifiedClickDownloadPromise;
    expect(verifiedClickDownload.suggestedFilename()).toBe("deliverable.zip");
    const verifiedClickPath = await verifiedClickDownload.path();
    expect(verifiedClickPath).not.toBeNull();
    expect(fs.readFileSync(verifiedClickPath!)).toEqual(
      decryptFixture.plaintext
    );
    expect(downloads).toHaveLength(1);

    // ManualOfflineDecryptDrawer: updated private-devnet copy, wrong K fails, valid K + #s succeeds with no auto-download.
    const manualToggle = page.getByTestId("manual-decrypt-toggle");
    await expect(manualToggle).toContainText(
      "Recover or re-verify locally with Preimage (K) + #s (or after settling on a self-hosted deployment)"
    );
    await expect(manualToggle).not.toContainText(
      "Paid from an external Fiber wallet"
    );
    await manualToggle.click();
    await page.getByTestId("manual-preimage-input").fill("99".repeat(32));
    await page
      .getByTestId("manual-decrypt-salt-input")
      .fill(decryptFixture.saltB64url);
    await page.getByTestId("manual-decrypt-submit-btn").click();
    await expect(page.getByTestId("manual-decrypt-error")).toBeVisible();

    await page
      .getByTestId("manual-preimage-input")
      .fill(decryptFixture.preimageHex);
    await page.getByTestId("manual-decrypt-submit-btn").click();
    await expect(page.getByTestId("manual-decrypt-success")).toContainText(
      "Decryption complete · SHA-256 verified"
    );
    await expect(page.getByTestId("manual-decrypt-success")).toContainText(
      "File decrypted and SHA-256 verified locally. Click Download Verified File above to save it."
    );
    await page.waitForTimeout(150);
    expect(downloads).toHaveLength(1);

    const manualClickDownloadPromise = page.waitForEvent("download");
    await page.getByTestId("download-verified-btn").click();
    const manualClickDownload = await manualClickDownloadPromise;
    expect(manualClickDownload.suggestedFilename()).toBe("deliverable.zip");
    const manualClickPath = await manualClickDownload.path();
    expect(manualClickPath).not.toBeNull();
    expect(fs.readFileSync(manualClickPath!)).toEqual(decryptFixture.plaintext);
    expect(downloads).toHaveLength(2);

    guard.assertZeroErrors();
  });

  test("Cancelled and Expired states (including Held -> Expired wasHeld) render role=alert 100% UDT safety copy, clear stale payError, suppress QR, and keep MissingSaltGuard hidden", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page, {
      allowHttpErrorStatuses: [500],
    });
    const cancelledFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55CANCEL0001",
      fileType: "png",
      status: "Pending",
    });

    let currentStatus: "Pending" | "Held" | "Cancelled" | "Expired" = "Pending";

    await page.route(
      `**/api/drops/${cancelledFixture.dropId}`,
      async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            ...cancelledFixture.metadata,
            status: currentStatus,
          }),
        });
      }
    );
    await page.route(
      `**/api/drops/${cancelledFixture.dropId}/preview`,
      async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "image/png",
          body: SAMPLE_PNG_BYTES,
        });
      }
    );
    await page.route(
      `**/api/drops/${cancelledFixture.dropId}/events`,
      async (route) => {
        await route.fulfill({
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
          body: `event: status\ndata: ${JSON.stringify({
            status: currentStatus,
            preimage_hex: null,
          })}\n\n`,
        });
      }
    );
    await page.route(
      `**/api/drops/${cancelledFixture.dropId}/demo-pay`,
      async (route) => {
        await route.fulfill({
          status: 500,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "INTERNAL_ERROR",
              message: "Simulated RPC failure before refund",
            },
          }),
        });
      }
    );

    // 1) Open Pending WITH #s, trigger payError, transition Pending -> Held -> Cancelled.
    await page.goto(`/d/${cancelledFixture.dropId}#s=${cancelledFixture.saltB64url}`);
    await page.getByTestId("demo-pay-btn").click();
    await expect(page.getByTestId("hold-invoice-card")).toContainText(
      "Simulated RPC failure before refund"
    );

    currentStatus = "Held";
    await expect(page.getByTestId("htlc-step-2")).toHaveAttribute(
      "aria-current",
      "step"
    );

    currentStatus = "Cancelled";
    await expect(
      page.locator('[data-testid="status-banner"][role="alert"]')
    ).toContainText("100% of any locked UDT remains safely in the Buyer's channel");
    await expect(page.getByTestId("htlc-step-2")).toContainText("Cancelled");
    await expect(page.getByTestId("hold-invoice-card")).not.toContainText(
      "Simulated RPC failure before refund"
    );
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();
    await expect(page.getByTestId("copy-invoice-btn")).toBeDisabled();
    await expect(page.getByTestId("hold-invoice-qr")).toHaveCount(0);
    await expect(page.getByTestId("missing-salt-guard")).toHaveCount(0);

    // 2) Held -> Expired preserves wasHeld Step 2 Expired badge and clears stale payError + QR + MissingSaltGuard.
    const heldExpiredFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55EXPIRED01",
      fileType: "png",
      status: "Pending",
    });
    let expStatus: "Pending" | "Held" | "Expired" = "Pending";
    await page.route(`**/api/drops/${heldExpiredFixture.dropId}`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          ...heldExpiredFixture.metadata,
          status: expStatus,
        }),
      });
    });
    await page.route(
      `**/api/drops/${heldExpiredFixture.dropId}/preview`,
      async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "image/png",
          body: SAMPLE_PNG_BYTES,
        });
      }
    );
    await page.route(
      `**/api/drops/${heldExpiredFixture.dropId}/events`,
      async (route) => {
        await route.fulfill({
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
          body: `event: status\ndata: ${JSON.stringify({
            status: expStatus,
            preimage_hex: null,
          })}\n\n`,
        });
      }
    );
    await page.route(
      `**/api/drops/${heldExpiredFixture.dropId}/demo-pay`,
      async (route) => {
        await route.fulfill({
          status: 500,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "INTERNAL_ERROR",
              message: "Stale payError before expiry",
            },
          }),
        });
      }
    );

    await page.goto(
      `/d/${heldExpiredFixture.dropId}#s=${heldExpiredFixture.saltB64url}`
    );
    await page.getByTestId("demo-pay-btn").click();
    await expect(page.getByTestId("hold-invoice-card")).toContainText(
      "Stale payError before expiry"
    );

    expStatus = "Held";
    await expect(page.getByTestId("htlc-step-2")).toHaveAttribute(
      "aria-current",
      "step"
    );

    expStatus = "Expired";
    await expect(
      page.locator('[data-testid="status-banner"][role="alert"]')
    ).toContainText("100%");
    await expect(page.getByTestId("htlc-step-2")).toContainText("Expired");
    await expect(page.getByTestId("hold-invoice-card")).not.toContainText(
      "Stale payError before expiry"
    );
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();
    await expect(page.getByTestId("copy-invoice-btn")).toBeDisabled();
    await expect(page.getByTestId("hold-invoice-qr")).toHaveCount(0);
    await expect(page.getByTestId("missing-salt-guard")).toHaveCount(0);

    guard.assertZeroErrors();
  });
});
