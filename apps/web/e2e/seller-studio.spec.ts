import { expect, test } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  buildDemoDropItems,
  buildSignedDropFixture,
  DEFAULT_PUBLIC_CONFIG,
  mockBaseSellerRoutes,
  SAMPLE_PNG_BYTES,
} from "./helpers/fixtures";

test.describe("Seller Studio / & SellerConfirmation (P1-003, P1-014, P1-019, Story 5.1)", () => {
  test("DemoDropCards sit above 1280x720 fold and support SpotlightCard pointer sweep, Tab :focus-visible static hairline, and prefers-reduced-motion", async ({
    page,
  }, testInfo) => {
    test.skip(
      testInfo.project.name === "chromium-mobile",
      "Desktop 1280x720 fold & hover spotlight check runs on desktop engines"
    );

    const guard = await attachRuntimeErrorGuard(page);
    await page.setViewportSize({ width: 1280, height: 720 });
    const twoDrops = buildDemoDropItems();
    await mockBaseSellerRoutes(page, { demoDrops: twoDrops });

    await page.goto("/");

    const demoSection = page.getByTestId("demo-drop-cards");
    await expect(demoSection).toBeVisible();
    const firstCard = page.getByTestId(`demo-drop-card-${twoDrops[0].drop_id}`);
    const secondCard = page.getByTestId(`demo-drop-card-${twoDrops[1].drop_id}`);
    await expect(firstCard).toBeVisible();
    await expect(secondCard).toBeVisible();
    await expect(page.getByTestId("open-demo-drop-btn").first()).toBeVisible();

    // Full DemoDropCards container (including both demo cards) stays above the 1280x720 fold.
    const sectionBox = await demoSection.boundingBox();
    const secondCardBox = await secondCard.boundingBox();
    expect(sectionBox).not.toBeNull();
    expect(secondCardBox).not.toBeNull();
    expect(sectionBox!.y + sectionBox!.height).toBeLessThanOrEqual(720);
    expect(secondCardBox!.y + secondCardBox!.height).toBeLessThanOrEqual(720);

    // SpotlightCard pointer sweep sets --spotlight-x/--spotlight-y when motion is allowed.
    await firstCard.hover({ position: { x: 40, y: 24 } });
    const spotlightX = await firstCard.evaluate((el) =>
      el.style.getPropertyValue("--spotlight-x")
    );
    expect(spotlightX).toMatch(/^\d+px$/);

    // Move pointer away (hovered = false), reach Open Demo Drop via keyboard focus,
    // and assert SpotlightCard's static hairline transitions cleanly to opacity 0.12.
    await page.mouse.move(0, 0);
    await firstCard.dispatchEvent("pointerleave");
    await page.locator('[data-testid="live-devnet-badge"]').focus();
    const firstDemoBtn = page.getByTestId("open-demo-drop-btn").first();
    if (testInfo.project.name === "webkit-desktop") {
      await page.keyboard.press("Tab");
      await firstDemoBtn.focus();
      expect(
        await firstDemoBtn.evaluate((el) => el.matches(":focus-visible"))
      ).toBe(true);
    } else {
      for (let step = 0; step < 15; step += 1) {
        await page.keyboard.press("Tab");
        const reached = await firstDemoBtn.evaluate(
          (el) => document.activeElement === el
        );
        if (reached) {
          break;
        }
      }
    }
    await expect(firstDemoBtn).toBeFocused();
    await expect(
      firstCard.locator('> span[aria-hidden="true"]').first()
    ).toHaveCSS("opacity", "0.12");

    // prefers-reduced-motion: reduce disables SpotlightCard pointer sweep.
    await page.waitForLoadState("networkidle");
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const reducedCard = page.getByTestId(`demo-drop-card-${twoDrops[0].drop_id}`);
    await expect(reducedCard).toBeVisible();
    await reducedCard.hover({ position: { x: 40, y: 24 } });
    const reducedSpotlight = await reducedCard.evaluate((el) =>
      el.style.getPropertyValue("--spotlight-x")
    );
    expect(reducedSpotlight).toBe("");

    guard.assertZeroErrors();
  });

  test("DemoDropCards pause polling across a full 12s visibilitychange hidden window, resume on visible, and suppress error empty/slot cards", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page, {
      allowHttpErrorStatuses: [503],
    });
    const twoDrops = buildDemoDropItems();
    let demoPollCount = 0;
    let demoMode: "two" | "one" | "empty" | "error" = "two";

    await page.clock.install();
    await page.route("**/api/config", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(DEFAULT_PUBLIC_CONFIG),
      });
    });
    await page.route("**/api/demo-drops", async (route) => {
      demoPollCount += 1;
      if (demoMode === "error") {
        await route.fulfill({
          status: 503,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "FIBER_RPC_UNAVAILABLE",
              message: "Demo drops offline",
            },
          }),
        });
        return;
      }
      const drops =
        demoMode === "empty"
          ? []
          : demoMode === "one"
            ? [twoDrops[0]]
            : twoDrops;
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ drops }),
      });
    });

    await page.goto("/");
    const demoSection = page.getByTestId("demo-drop-cards");
    await expect(
      page.getByTestId(`demo-drop-card-${twoDrops[0].drop_id}`)
    ).toBeVisible();

    // Hide tab and advance clock 12,000ms (> STEADY_POLL_MS = 10,000ms): zero polls allowed while hidden.
    demoMode = "one";
    const countBeforeHide = demoPollCount;
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "hidden",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await page.clock.runFor(12_000);
    expect(demoPollCount).toBe(countBeforeHide);

    // Restore tab visibility -> immediate /api/demo-drops poll showing 1-card replenishing slot.
    const resumePollPromise = page.waitForResponse("**/api/demo-drops");
    await page.evaluate(() => {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        get: () => "visible",
      });
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await resumePollPromise;
    await expect(page.getByTestId("demo-drops-replenishing-slot")).toContainText(
      "Replenishing demo drops..."
    );

    // Error immediately after 1-drop state suppresses demo-drops-replenishing-slot and demo-drops-empty.
    demoMode = "error";
    const errPoll1 = page.waitForResponse("**/api/demo-drops");
    await page.clock.runFor(4_500);
    await errPoll1;
    await expect(demoSection).toContainText("File upload remains ready");
    await expect(page.getByTestId("demo-drops-replenishing-slot")).toHaveCount(0);
    await expect(page.getByTestId("demo-drops-empty")).toHaveCount(0);
    await expect(page.getByTestId("dropzone")).toBeVisible();

    // Empty state renders Replenishing demo drops..., followed by error suppressing empty box too.
    demoMode = "empty";
    const emptyPoll = page.waitForResponse("**/api/demo-drops");
    await page.clock.runFor(10_500);
    await emptyPoll;
    await expect(page.getByTestId("demo-drops-empty")).toContainText(
      "Replenishing demo drops..."
    );

    demoMode = "error";
    const errPoll2 = page.waitForResponse("**/api/demo-drops");
    await page.clock.runFor(4_500);
    await errPoll2;
    await expect(demoSection).toContainText("File upload remains ready");
    await expect(page.getByTestId("demo-drops-empty")).toHaveCount(0);

    guard.assertZeroErrors();
  });

  test("Cut #3 50 MB cap, fee ledger, 413/422/429 error envelopes, ?drop= sessionStorage recovery, zero /api/demo-drops on restored session", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page, {
      allowHttpErrorStatuses: [413, 422, 429],
    });
    const fixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55SELLER00001",
      fileType: "png",
      filename: "studio-master.png",
      netUdtBase: 150_000_000n,
    });

    let uploadAttempt = 0;
    let demoDropsRequests = 0;

    await page.route("**/api/config", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          ...DEFAULT_PUBLIC_CONFIG,
          max_upload_bytes: 52_428_800,
        }),
      });
    });

    await page.route("**/api/demo-drops", async (route) => {
      demoDropsRequests += 1;
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ drops: buildDemoDropItems() }),
      });
    });

    await page.route("**/api/drops", async (route) => {
      if (route.request().method() !== "POST") {
        await route.continue();
        return;
      }
      uploadAttempt += 1;
      if (uploadAttempt === 1) {
        await route.fulfill({
          status: 413,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "PAYLOAD_TOO_LARGE",
              message: "Upload exceeds active 50 MB Cut #3 limit.",
            },
          }),
        });
        return;
      }
      if (uploadAttempt === 2) {
        await route.fulfill({
          status: 422,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "ANTI_BOMB_REJECTED",
              message: "Image failed decompression safety cap.",
            },
          }),
        });
        return;
      }
      if (uploadAttempt === 3) {
        await route.fulfill({
          status: 429,
          headers: { "Retry-After": "3" },
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "WORKER_BUSY",
              message: "Worker attestation slot busy; retry shortly.",
              retry_after_secs: 3,
            },
          }),
        });
        return;
      }
      await route.fulfill({
        status: 201,
        contentType: "application/json",
        body: JSON.stringify(fixture.createResponse),
      });
    });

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

    await page.goto("/");

    // Cut #3 50 MB ceiling rendered after /api/config loads.
    await expect(page.getByTestId("dropzone")).toContainText("50 MB");

    const fileInput = page.locator('input[type="file"]');
    await fileInput.setInputFiles({
      name: "studio-master.png",
      mimeType: "image/png",
      buffer: SAMPLE_PNG_BYTES,
    });
    await expect(page.getByTestId("selected-file-chip")).toContainText(
      "studio-master.png"
    );

    await page.getByTestId("net-price-input").fill("150");
    await expect(page.getByTestId("fee-seller-net")).toHaveText("150.00 UDT");
    await expect(page.getByTestId("fee-lsp")).toHaveText("+ 2.25 UDT");
    await expect(page.getByTestId("fee-buyer-total")).toHaveText("152.25 UDT");

    const createBtn = page.getByTestId("create-drop-btn");
    await expect(createBtn).toBeEnabled();

    // 413, 422, 429 error envelopes preserve form state and surface role="alert".
    const alertBanner = page.locator('[data-testid="status-banner"][role="alert"]');
    await createBtn.click();
    await expect(alertBanner).toContainText("50 MB");
    await createBtn.click();
    await expect(alertBanner).toContainText("decompression safety cap");
    await createBtn.click();
    await expect(alertBanner).toContainText("Worker attestation");

    // Attempt 4 succeeds -> SellerConfirmation + ?drop= query param without #s.
    await createBtn.click();
    await expect(page).toHaveURL(new RegExp(`\\?drop=${fixture.dropId}$`));
    await expect(page.getByTestId("zero-knowledge-banner")).toBeVisible();
    await expect(page.getByTestId("delivery-link-box")).toContainText(
      `/d/${fixture.dropId}#s=${fixture.saltB64url}`
    );

    // Reloading /?drop=<id> restores confirmation from sessionStorage WITHOUT fetching /api/demo-drops.
    const countBeforeRestore = demoDropsRequests;
    await page.reload();
    await expect(page.getByTestId("delivery-link-box")).toBeVisible();
    expect(demoDropsRequests).toBe(countBeforeRestore);
    await page.waitForLoadState("networkidle");

    // Navigating to unknown ?drop= without sessionStorage surfaces fallback notice cleanly.
    await page.goto("/?drop=kd_01JFKAGIDROP55MISSING0001");
    await expect(page.getByTestId("status-banner")).toContainText(
      "Session backup for kd_01JFKAGIDROP55MISSING0001 is not present"
    );

    guard.assertZeroErrors();
  });

  test("SellerConfirmation handles SSE Held -> Settled rail badges, reconnect banner after >=2 failures, Pending Cancel, 409 reconcile, missing seller_token, and ExpiredFallbackStrip", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page, {
      allowHttpErrorStatuses: [409, 503],
    });
    const fixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55CONFIRM001",
      fileType: "png",
      filename: "invoice-pack.png",
      netUdtBase: 100_000_000n,
    });

    await mockBaseSellerRoutes(page);

    let currentMeta = { ...fixture.metadata };
    let cancelMode: "ok" | "conflict_held" = "ok";
    let forceSseOutage = false;

    await page.route(`**/api/drops/${fixture.dropId}`, async (route) => {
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
        body: JSON.stringify(currentMeta),
      });
    });

    await page.route(`**/api/drops/${fixture.dropId}/events`, async (route) => {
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
          status: currentMeta.status,
          preimage_hex: currentMeta.settled_preimage_hex,
        })}\n\n`,
      });
    });

    await page.route(`**/api/drops/${fixture.dropId}/cancel`, async (route) => {
      if (cancelMode === "conflict_held") {
        currentMeta = { ...currentMeta, status: "Held" };
        await route.fulfill({
          status: 409,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "DROP_NOT_PENDING",
              message: "Cannot cancel while payment is Held.",
            },
          }),
        });
        return;
      }
      currentMeta = { ...currentMeta, status: "Cancelled" };
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ status: "Cancelled" }),
      });
    });

    await page.route(`**/api/drops/${fixture.dropId}/reissue`, async (route) => {
      const nextExpiry = Math.floor(Date.now() / 1000) + 86_400;
      const reissuedManifest = {
        ...currentMeta.manifest,
        expiry_unix: nextExpiry,
      };
      currentMeta = {
        ...currentMeta,
        status: "Pending",
        expires_at: nextExpiry,
        hold_invoice: "fibt1hold_reissued_999",
        manifest: reissuedManifest,
      };
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          hold_invoice: "fibt1hold_reissued_999",
          expires_at: nextExpiry,
          manifest: reissuedManifest,
        }),
      });
    });

    // Seed sessionStorage directly using exact seller-session.ts keys and open /?drop=<id>.
    await page.goto("/");
    await page.evaluate((rec) => {
      sessionStorage.setItem(`kagidrop:seller:drop:${rec.drop_id}`, JSON.stringify(rec));
      sessionStorage.setItem("kagidrop:seller:active_drop_id", rec.drop_id);
    }, fixture.sellerSessionRecord);

    // 1) Pending Cancel -> Cancelled & SellerStatusRail assertions.
    await page.goto(`/?drop=${fixture.dropId}`);
    const rail = page.getByTestId("seller-status-rail");
    await expect(rail.locator("li").nth(0)).toContainText("Active");
    const cancelBtn = page.getByTestId("cancel-drop-btn");
    await expect(cancelBtn).toBeEnabled();
    await cancelBtn.click();
    await expect(
      page.locator('[data-testid="status-banner"][role="alert"]')
    ).toContainText("Drop cancelled. Hold Invoice closed cleanly with 0 UDT settled.");
    await expect(cancelBtn).toBeDisabled();
    await expect(page.getByTestId("copy-delivery-link-btn")).toBeDisabled();

    // 2) 409 conflict on cancel reconciles Held lock notice + SellerStatusRail Held state.
    currentMeta = { ...fixture.metadata, status: "Pending" };
    cancelMode = "conflict_held";
    await page.evaluate((rec) => {
      sessionStorage.setItem(`kagidrop:seller:drop:${rec.drop_id}`, JSON.stringify(rec));
    }, fixture.sellerSessionRecord);
    await page.goto(`/?drop=${fixture.dropId}`);
    await page.getByTestId("cancel-drop-btn").click();
    await expect(page.getByTestId("seller-cancel-notice")).toContainText(
      "Cancel is locked while Buyer TLC settlement is in flight"
    );
    await expect(page.getByTestId("cancel-drop-btn")).toBeDisabled();
    await expect(rail.locator("li").nth(0)).toContainText("Done");
    await expect(rail.locator("li").nth(1)).toContainText("Active");

    // 3) >= 2 SSE failures surface "Live stream paused — reconnecting...", then recovery advances to Settled.
    forceSseOutage = true;
    await expect(page.getByText("Live stream paused — reconnecting...")).toBeVisible({
      timeout: 10_000,
    });
    forceSseOutage = false;
    currentMeta = {
      ...fixture.metadata,
      status: "Settled",
      settled_preimage_hex: fixture.preimageHex,
    };
    await expect(page.getByTestId("blender-state-vignette")).toContainText(
      "Vault Unlocked",
      { timeout: 10_000 }
    );
    await expect(rail.locator("li").nth(2)).toContainText("Done");

    // 4) Absent seller_token disables Cancel Drop and shows read-only session notice.
    currentMeta = { ...fixture.metadata, status: "Pending" };
    await page.evaluate((rec) => {
      sessionStorage.setItem(
        `kagidrop:seller:drop:${rec.drop_id}`,
        JSON.stringify({ ...rec, seller_token: "" })
      );
    }, fixture.sellerSessionRecord);
    await page.goto(`/?drop=${fixture.dropId}`);
    await expect(page.getByTestId("cancel-drop-btn")).toBeDisabled();
    await expect(page.getByTestId("seller-cancel-notice")).toContainText(
      "Cancel requires the original Seller browser session"
    );

    // 5) ExpiredFallbackStrip: can_reissue: false -> recreate-drop-btn navigates back to / & resumes /api/demo-drops polling.
    currentMeta = {
      ...fixture.metadata,
      status: "Expired",
      can_reissue: false,
    };
    await page.evaluate((rec) => {
      sessionStorage.setItem(
        `kagidrop:seller:drop:${rec.drop_id}`,
        JSON.stringify({ ...rec, status: "Expired" })
      );
    }, fixture.sellerSessionRecord);
    await page.goto(`/?drop=${fixture.dropId}`);
    await expect(page.getByTestId("expired-fallback-strip")).toBeVisible();
    const recreateBtn = page.getByTestId("recreate-drop-btn");
    await expect(recreateBtn).toBeVisible();
    const demoDropsResPromise = page.waitForResponse(
      (res) => res.url().includes("/api/demo-drops") && res.status() === 200
    );
    await recreateBtn.click();
    await expect(page).toHaveURL(/\/(?:\?.*)?$/);
    expect(page.url()).not.toContain(`?drop=${fixture.dropId}`);
    await expect(page.getByTestId("dropzone")).toBeVisible();
    await demoDropsResPromise;
    await expect(page.getByTestId("demo-drop-cards")).toBeVisible();

    // 6) ExpiredFallbackStrip: can_reissue: true -> reissue-invoice-btn regenerates invoice.
    currentMeta = {
      ...fixture.metadata,
      status: "Expired",
      can_reissue: true,
    };
    await page.goto(`/?drop=${fixture.dropId}`);
    const reissueBtn = page.getByTestId("reissue-invoice-btn");
    await expect(reissueBtn).toBeVisible();
    await reissueBtn.click();
    await expect(page.getByTestId("blender-state-vignette")).toContainText(
      "Vault Locked · Awaiting Buyer payment"
    );

    guard.assertZeroErrors();
  });
});
