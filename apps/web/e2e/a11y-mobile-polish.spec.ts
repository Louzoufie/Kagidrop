import AxeBuilder from "@axe-core/playwright";
import { expect, test, type Page } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  buildSignedDropFixture,
  buildTelemetrySnapshot,
  mockBaseSellerRoutes,
  SAMPLE_PNG_BYTES,
} from "./helpers/fixtures";

const WCAG_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];

async function runAxeAudit(page: Page, label: string) {
  const results = await new AxeBuilder({ page }).withTags(WCAG_TAGS).analyze();
  expect(
    results.violations,
    `WCAG 2.2 AA Axe violations on ${label}:\n${JSON.stringify(results.violations, null, 2)}`
  ).toEqual([]);
}

async function assertHeadingOutlineAndSingleH1(page: Page, label: string) {
  const headings = await page.evaluate(() => {
    return Array.from(document.querySelectorAll("h1, h2, h3, h4, h5, h6"))
      .filter((el) => {
        const style = window.getComputedStyle(el);
        return style.display !== "none" && style.visibility !== "hidden";
      })
      .map((el) => ({
        level: Number.parseInt(el.tagName.slice(1), 10),
        text: el.textContent?.trim() ?? "",
      }));
  });

  const h1s = headings.filter((h) => h.level === 1);
  expect(h1s.length, `${label} must render exactly 1 <h1>`).toBe(1);
  for (let i = 1; i < headings.length; i += 1) {
    expect(
      headings[i].level - headings[i - 1].level,
      `${label} skipped heading level from h${headings[i - 1].level} to h${headings[i].level}`
    ).toBeLessThanOrEqual(1);
  }
}

async function assertThemeBWeightAndNoPulse(page: Page, label: string) {
  const findings = await page.evaluate(() => {
    const pulseEls = document.querySelectorAll(".animate-pulse").length;
    const heavyText: string[] = [];
    for (const el of Array.from(document.querySelectorAll("*"))) {
      const style = window.getComputedStyle(el);
      if (style.display === "none" || style.visibility === "hidden") continue;
      const weight = Number.parseInt(style.fontWeight, 10);
      if (!Number.isNaN(weight) && weight >= 600) {
        heavyText.push(`${el.tagName}:${weight}:${(el.textContent ?? "").slice(0, 24)}`);
      }
    }
    return { pulseEls, heavyText };
  });
  expect(findings.pulseEls, `${label} must have 0 animate-pulse`).toBe(0);
  expect(
    findings.heavyText,
    `${label} must keep font-weight <= 500`
  ).toEqual([]);
}

async function assertGeometryAtViewport(
  page: Page,
  viewport: { width: number; height: number },
  label: string
) {
  const report = await page.evaluate(() => {
    const docScrollWidth = document.documentElement.scrollWidth;
    const innerWidth = window.innerWidth;
    const innerHeight = window.innerHeight;

    const badge = document.querySelector('[data-testid="live-devnet-badge"]');
    const badgeRect = badge ? badge.getBoundingClientRect() : null;

    // When a native top-layer <dialog open> is shown, audit controls inside the active modal
    // layer so occluded background controls do not produce false pairwise overlap with modal items.
    const openDialog = document.querySelector("dialog[open]");
    const scopeRoot: ParentNode = openDialog ?? document;

    const interactive = Array.from(
      scopeRoot.querySelectorAll(
        'a[href]:not(.skip-link), button, input:not([type="file"]):not(.visually-hidden), select, textarea'
      )
    )
      .filter((el) => {
        const style = window.getComputedStyle(el);
        const rect = el.getBoundingClientRect();
        return (
          style.display !== "none" &&
          style.visibility !== "hidden" &&
          rect.width > 0 &&
          rect.height > 0
        );
      })
      .map((el) => {
        const rect = el.getBoundingClientRect();
        return {
          tag: el.tagName,
          testId: el.getAttribute("data-testid") ?? "",
          text: (el.textContent ?? "").trim().slice(0, 32),
          left: rect.left,
          right: rect.right,
          top: rect.top,
          bottom: rect.bottom,
          width: rect.width,
          height: rect.height,
        };
      });

    return {
      docScrollWidth,
      innerWidth,
      innerHeight,
      hasOpenDialog: Boolean(openDialog),
      badgeRect: badgeRect
        ? {
            left: badgeRect.left,
            right: badgeRect.right,
            top: badgeRect.top,
            bottom: badgeRect.bottom,
          }
        : null,
      interactive,
    };
  });

  expect(
    report.docScrollWidth,
    `${label} @ ${viewport.width}px horizontal overflow`
  ).toBeLessThanOrEqual(report.innerWidth);

  if (!report.hasOpenDialog) {
    expect(report.badgeRect, `${label} missing LiveDevnetBadge`).not.toBeNull();
    expect(report.badgeRect!.top).toBeGreaterThanOrEqual(0);
    expect(report.badgeRect!.bottom).toBeLessThanOrEqual(report.innerHeight);
    expect(report.badgeRect!.right).toBeLessThanOrEqual(report.innerWidth);
  }

  if (viewport.width < 768) {
    const undersized = report.interactive.filter(
      (r) => r.width < 44 || r.height < 44
    );
    expect(
      undersized,
      `${label} @ ${viewport.width}px has <44x44px interactive targets`
    ).toEqual([]);

    for (let i = 0; i < report.interactive.length; i += 1) {
      for (let j = i + 1; j < report.interactive.length; j += 1) {
        const a = report.interactive[i];
        const b = report.interactive[j];
        const yOverlap = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top);
        const xOverlap = Math.min(a.right, b.right) - Math.max(a.left, b.left);
        if (yOverlap > 2 && xOverlap > 2) {
          throw new Error(
            `${label} @ ${viewport.width}px overlapping controls: ${a.testId || a.text} & ${b.testId || b.text}`
          );
        }
        if (yOverlap > 4) {
          const hGap = Math.max(b.left - a.right, a.left - b.right);
          expect(
            hGap,
            `${label} @ ${viewport.width}px horizontal gap < 8px between ${a.testId || a.text} and ${b.testId || b.text}`
          ).toBeGreaterThanOrEqual(8);
        }
        if (xOverlap > 4) {
          const vGap = Math.max(b.top - a.bottom, a.top - b.bottom);
          expect(
            vGap,
            `${label} @ ${viewport.width}px vertical gap < 8px between ${a.testId || a.text} and ${b.testId || b.text}`
          ).toBeGreaterThanOrEqual(8);
        }
      }
    }
  }
}

async function assertStickyFocusNotObscured(
  page: Page,
  label: string,
  isWebKit: boolean
) {
  // Scroll to bottom first and iterate focusable controls bottom-to-top so upward focus
  // scroll directly verifies `scroll-padding-top` keeps focused items below sticky TopNav / HTLC rail.
  const result = await page.evaluate((webkitMode) => {
    const htmlStyle = window.getComputedStyle(document.documentElement);
    const scrollPaddingTop = Number.parseFloat(htmlStyle.scrollPaddingTop || "0");
    const topNav = document.querySelector('[data-testid="top-nav"]');
    const htlcRail = document.querySelector('[data-testid="htlc-progress-rail"]');
    const stickyBottom = Math.max(
      topNav ? topNav.getBoundingClientRect().bottom : 0,
      htlcRail ? htlcRail.getBoundingClientRect().bottom : 0
    );

    const targets = Array.from(
      document.querySelectorAll(
        'main a[href], main button:not([disabled]), main input:not([disabled]):not(.visually-hidden), main select:not([disabled]), main textarea:not([disabled]), main [tabindex="0"], footer a[href]'
      )
    ) as HTMLElement[];

    window.scrollTo(0, document.documentElement.scrollHeight);

    const obscured: string[] = [];
    for (const el of targets.slice().reverse()) {
      const style = window.getComputedStyle(el);
      const r0 = el.getBoundingClientRect();
      if (style.display === "none" || style.visibility === "hidden" || r0.height === 0) {
        continue;
      }
      el.focus({ preventScroll: false });
      if (webkitMode) {
        el.scrollIntoView({ block: "nearest" });
      }
      const rect = el.getBoundingClientRect();
      if (rect.top < stickyBottom - 1) {
        obscured.push(
          `${el.getAttribute("data-testid") || el.textContent?.trim()}: top=${rect.top.toFixed(1)} < sticky=${stickyBottom.toFixed(1)}`
        );
      }
    }
    return { scrollPaddingTop, stickyBottom, obscured };
  }, isWebKit);

  expect(result.scrollPaddingTop, `${label} scroll-padding-top`).toBeGreaterThanOrEqual(
    result.stickyBottom - 1
  );
  expect(
    result.obscured,
    `${label} obscured focused controls:\n${result.obscured.join("\n")}`
  ).toEqual([]);
}

async function auditFullPage(
  page: Page,
  vp: { width: number; height: number },
  label: string,
  options?: { skipFocus?: boolean; isWebKit?: boolean }
) {
  await runAxeAudit(page, label);
  await assertHeadingOutlineAndSingleH1(page, label);
  await assertThemeBWeightAndNoPulse(page, label);
  await assertGeometryAtViewport(page, vp, label);
  if (!options?.skipFocus) {
    await assertStickyFocusNotObscured(page, label, Boolean(options?.isWebKit));
  }
}

test.describe("WCAG 2.2 AA, Motion-Reduce & 375px Polish Audit (AGENTS.md)", () => {
  test("All primary routes, modals/drawers, and error/terminal states pass WCAG 2.2 AA Axe, 375px geometry, sticky focus, and motion-reduce checks", async ({
    page,
  }, testInfo) => {
    test.setTimeout(120_000);
    const guard = await attachRuntimeErrorGuard(page);

    const pngFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55A11YPNG01",
      fileType: "png",
      filename: "a11y-render.png",
      netUdtBase: 150_000_000n,
      plaintextSizeOverride: 60_000_000, // Exercises > 50 MB mobile OOM banner at 375px
    });
    const settledFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55A11YSET01",
      fileType: "zip",
      filename: "a11y-archive.zip",
      status: "Settled",
      netUdtBase: 50_000_000n,
    });
    const cancelledFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55A11YCAN01",
      fileType: "png",
      filename: "a11y-cancelled.png",
      status: "Cancelled",
    });
    const expiredFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55A11YEXP01",
      fileType: "png",
      filename: "a11y-expired.png",
      status: "Expired",
      expiresAt: Math.floor(Date.now() / 1000) - 60,
    });
    const tamperedFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55A11YTMP01",
      fileType: "png",
      filename: "a11y-tampered.png",
      status: "Pending",
    });
    tamperedFixture.metadata.manifest.worker_signature = "00".repeat(64);

    let telemetryOutage = false;

    await mockBaseSellerRoutes(page);

    for (const fx of [pngFixture, cancelledFixture, expiredFixture, tamperedFixture]) {
      await page.route(`**/api/drops/${fx.dropId}`, async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify(fx.metadata),
        });
      });
      await page.route(`**/api/drops/${fx.dropId}/preview`, async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "image/png",
          body: SAMPLE_PNG_BYTES,
        });
      });
      await page.route(`**/api/drops/${fx.dropId}/events`, async (route) => {
        await route.fulfill({
          status: 200,
          headers: { "Content-Type": "text/event-stream" },
          body: `event: status\ndata: ${JSON.stringify({
            status: fx.metadata.status,
            preimage_hex: null,
          })}\n\n`,
        });
      });
    }

    await page.route(`**/api/drops/${settledFixture.dropId}`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(settledFixture.metadata),
      });
    });
    await page.route(`**/api/drops/${settledFixture.dropId}/events`, async (route) => {
      await route.fulfill({
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
        body: `event: status\ndata: ${JSON.stringify({ status: "Settled", preimage_hex: settledFixture.preimageHex })}\n\n`,
      });
    });
    await page.route(`**/api/drops/${settledFixture.dropId}/ciphertext`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/octet-stream",
        body: settledFixture.ciphertext,
      });
    });

    await page.route("**/api/dashboard/telemetry", async (route) => {
      if (telemetryOutage) {
        await route.fulfill({
          status: 503,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "FIBER_RPC_UNAVAILABLE",
              message: "All 3 Fiber nodes offline in outage drill",
            },
          }),
        });
        return;
      }
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(buildTelemetrySnapshot()),
      });
    });

    const viewports =
      testInfo.project.name === "chromium-mobile"
        ? [{ width: 375, height: 812 }]
        : [
            { width: 1440, height: 900 },
            { width: 1280, height: 720 },
            { width: 375, height: 812 },
          ];

    for (const vp of viewports) {
      if (testInfo.project.name !== "chromium-mobile") {
        await page.setViewportSize(vp);
      }

      const isWebKit = testInfo.project.name === "webkit-desktop";

      // 1) Seller Studio / + inline validation error banner
      await page.goto("/");
      await expect(page.getByTestId("dropzone")).toBeVisible();
      await auditFullPage(page, vp, `/ @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.getByTestId("net-price-input").fill("0");
      await page.getByTestId("net-price-input").blur();
      await runAxeAudit(page, `/ price error @ ${vp.width}x${vp.height}`);
      await assertGeometryAtViewport(page, vp, `/ price error @ ${vp.width}x${vp.height}`);

      // 2) SellerConfirmation /?drop=... (Pending + ExpiredFallbackStrip)
      await page.evaluate((rec) => {
        sessionStorage.setItem(`kagidrop:seller:drop:${rec.drop_id}`, JSON.stringify(rec));
      }, pngFixture.sellerSessionRecord);
      await page.goto(`/?drop=${pngFixture.dropId}`);
      await expect(page.getByTestId("delivery-link-box")).toBeVisible();
      await auditFullPage(page, vp, `/?drop=Pending @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.evaluate((rec) => {
        sessionStorage.setItem(
          `kagidrop:seller:drop:${rec.drop_id}`,
          JSON.stringify({ ...rec, status: "Expired" })
        );
      }, expiredFixture.sellerSessionRecord);
      await page.goto(`/?drop=${expiredFixture.dropId}`);
      await expect(page.getByTestId("expired-fallback-strip")).toBeVisible();
      await auditFullPage(page, vp, `/?drop=Expired @ ${vp.width}x${vp.height}`, { isWebKit });

      // 3) Buyer Delivery Vault /d/[id] (PNG + >50 MB mobile OOM banner + MissingSaltGuard + drawers + HdWatermarkModal)
      await page.goto(`/d/${pngFixture.dropId}`);
      await expect(page.getByTestId("missing-salt-guard")).toBeVisible();
      if (vp.width < 768) {
        await expect(page.getByTestId("mobile-oom-banner")).toBeVisible();
      }
      await auditFullPage(page, vp, `/d/[id] missing #s @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.getByTestId("manifest-drawer-toggle").click();
      await page.getByTestId("manual-decrypt-toggle").click();
      await auditFullPage(
        page,
        vp,
        `/d/[id] drawers open @ ${vp.width}x${vp.height}`,
        { skipFocus: true }
      );

      await page.getByTestId("hd-watermark-trigger").click();
      await expect(page.getByTestId("hd-watermark-modal")).toBeVisible();
      await auditFullPage(
        page,
        vp,
        `/d/[id] HdWatermarkModal @ ${vp.width}x${vp.height}`,
        { skipFocus: true }
      );
      await page.keyboard.press("Escape");

      // 4) Buyer Settled / Decrypted ZIP + Cancelled + Expired + Tampered + 404
      await page.goto(`/d/${settledFixture.dropId}#s=${settledFixture.saltB64url}`);
      await expect(page.getByTestId("download-verified-btn")).toBeVisible();
      await auditFullPage(page, vp, `/d/[id] settled @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.goto(`/d/${cancelledFixture.dropId}`);
      await expect(
        page.locator('[data-testid="status-banner"][role="alert"]')
      ).toContainText("100%");
      await auditFullPage(page, vp, `/d/[id] cancelled @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.goto(`/d/${expiredFixture.dropId}`);
      await expect(
        page.locator('[data-testid="status-banner"][role="alert"]')
      ).toContainText("100%");
      await auditFullPage(page, vp, `/d/[id] expired @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.goto(`/d/${tamperedFixture.dropId}`);
      await expect(page.getByTestId("manifest-drawer-toggle")).toContainText(
        "Verification failed"
      );
      await auditFullPage(page, vp, `/d/[id] tampered @ ${vp.width}x${vp.height}`, { isWebKit });

      guard.setAllowedHttpStatuses([404]);
      await page.goto("/nonexistent-404");
      await auditFullPage(page, vp, `/nonexistent-404 @ ${vp.width}x${vp.height}`, { isWebKit });
      guard.setAllowedHttpStatuses([]);

      // 5) Dashboard /dashboard (Online + LiveDevnetMatrixModal + 503 Offline/Degraded error state)
      telemetryOutage = false;
      await page.goto("/dashboard");
      await expect(page.getByTestId("node-card-buyer")).toBeVisible();
      await auditFullPage(page, vp, `/dashboard @ ${vp.width}x${vp.height}`, { isWebKit });

      await page.getByTestId("live-devnet-badge").click();
      await expect(page.getByTestId("live-devnet-modal")).toBeVisible();
      await auditFullPage(
        page,
        vp,
        `/dashboard LiveDevnetMatrixModal @ ${vp.width}x${vp.height}`,
        { skipFocus: true }
      );
      await page.keyboard.press("Escape");

      telemetryOutage = true;
      guard.setAllowedHttpStatuses([503]);
      await page.goto("/dashboard");
      await expect(page.getByTestId("retry-telemetry-btn")).toBeVisible();
      await auditFullPage(
        page,
        vp,
        `/dashboard outage @ ${vp.width}x${vp.height}`,
        { isWebKit }
      );
      telemetryOutage = false;
      guard.setAllowedHttpStatuses([]);
    }

    // Verify prefers-reduced-motion disables transitions across Seller, Buyer HTLC rail, and ManifestDrawer.
    await page.emulateMedia({ reducedMotion: "reduce" });
    await page.goto("/");
    const createBtnTransition = await page
      .getByTestId("create-drop-btn")
      .evaluate((el) => {
        const s = window.getComputedStyle(el);
        return {
          property: s.transitionProperty,
          duration: s.transitionDuration,
        };
      });
    expect(
      createBtnTransition.property === "none" ||
        createBtnTransition.duration === "0s"
    ).toBe(true);

    await page.goto(`/d/${pngFixture.dropId}`);
    await expect(page.getByTestId("manifest-drawer-toggle")).toBeVisible();
    const buyerReducedMotion = await page.evaluate(() => {
      const htlcStep = document.querySelector('[data-testid="htlc-step-1"]');
      const chevron = document.querySelector(
        '[data-testid="manifest-drawer-toggle"] svg.lucide-chevron-down'
      );
      if (!htlcStep || !chevron) return null;
      const hs = window.getComputedStyle(htlcStep);
      const cs = window.getComputedStyle(chevron);
      return {
        htlcOk: hs.transitionProperty === "none" || hs.transitionDuration === "0s",
        chevronOk: cs.transitionProperty === "none" || cs.transitionDuration === "0s",
      };
    });
    expect(buyerReducedMotion).not.toBeNull();
    expect(buyerReducedMotion!.htlcOk).toBe(true);
    expect(buyerReducedMotion!.chevronOk).toBe(true);

    guard.assertZeroErrors();
  });
});
