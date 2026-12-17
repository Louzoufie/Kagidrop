import { expect, test } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  buildSignedDropFixture,
  buildTelemetrySnapshot,
  mockBaseSellerRoutes,
  SAMPLE_PNG_BYTES,
} from "./helpers/fixtures";

test.describe("Global Shell, TopNav & Compliance Regression (P1-018, NFR-10)", () => {
  test("TopNav sets aria-current=page cleanly, keeps LiveDevnetBadge visible above fold without overlapping CTAs across /, /d/[id], and /dashboard at 1280x720 and 375x812", async ({
    page,
  }, testInfo) => {
    const guard = await attachRuntimeErrorGuard(page);
    const buyerFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55SHELL00001",
      fileType: "png",
      filename: "shell-check.png",
    });

    await mockBaseSellerRoutes(page);
    await page.route(`**/api/drops/${buyerFixture.dropId}`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(buyerFixture.metadata),
      });
    });
    await page.route(`**/api/drops/${buyerFixture.dropId}/preview`, async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "image/png",
        body: SAMPLE_PNG_BYTES,
      });
    });
    await page.route(`**/api/drops/${buyerFixture.dropId}/events`, async (route) => {
      await route.fulfill({
        status: 200,
        headers: { "Content-Type": "text/event-stream" },
        body: `event: status\ndata: ${JSON.stringify({ status: "Pending", preimage_hex: null })}\n\n`,
      });
    });
    await page.route("**/api/dashboard/telemetry", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(buildTelemetrySnapshot()),
      });
    });

    const isMobileProject = testInfo.project.name === "chromium-mobile";

    const assertShellAndBadgeNonOverlap = async (
      routeLabel: string,
      expectedWidth: number,
      expectedHeight: number,
      ctaSelectors: string[]
    ) => {
      const geo = await page.evaluate((selectors) => {
        const badge = document.querySelector('[data-testid="live-devnet-badge"]');
        const navLinks = Array.from(
          document.querySelectorAll('[data-testid="top-nav"] a, [data-testid="top-nav"] button')
        );
        if (!badge) return null;
        const badgeRect = badge.getBoundingClientRect();
        const rects = navLinks.map((el) => {
          const r = el.getBoundingClientRect();
          return {
            tag: el.tagName,
            left: r.left,
            right: r.right,
            top: r.top,
            bottom: r.bottom,
            width: r.width,
            height: r.height,
          };
        });
        const ctaOverlaps: string[] = [];
        for (const sel of selectors) {
          for (const el of Array.from(document.querySelectorAll(sel))) {
            const r = el.getBoundingClientRect();
            if (r.width === 0 || r.height === 0) continue;
            const xOverlap = Math.min(badgeRect.right, r.right) - Math.max(badgeRect.left, r.left);
            const yOverlap = Math.min(badgeRect.bottom, r.bottom) - Math.max(badgeRect.top, r.top);
            if (xOverlap > 0 && yOverlap > 0) {
              ctaOverlaps.push(`${sel} overlaps LiveDevnetBadge (${xOverlap.toFixed(1)}x${yOverlap.toFixed(1)})`);
            }
          }
        }
        return {
          scrollWidth: document.documentElement.scrollWidth,
          innerWidth: window.innerWidth,
          innerHeight: window.innerHeight,
          badgeRect: {
            left: badgeRect.left,
            right: badgeRect.right,
            top: badgeRect.top,
            bottom: badgeRect.bottom,
            width: badgeRect.width,
            height: badgeRect.height,
          },
          rects,
          ctaOverlaps,
        };
      }, ctaSelectors);

      expect(geo, `${routeLabel} missing TopNav/LiveDevnetBadge`).not.toBeNull();
      expect(geo!.innerWidth).toBe(expectedWidth);
      expect(geo!.innerHeight).toBe(expectedHeight);
      expect(geo!.scrollWidth, `${routeLabel} horizontal overflow`).toBeLessThanOrEqual(
        geo!.innerWidth
      );
      expect(geo!.badgeRect.top).toBeGreaterThanOrEqual(0);
      expect(geo!.badgeRect.bottom).toBeLessThanOrEqual(expectedHeight);
      expect(geo!.badgeRect.right).toBeLessThanOrEqual(expectedWidth);
      expect(geo!.ctaOverlaps, `${routeLabel} badge CTA overlap`).toEqual([]);

      const sorted = [...geo!.rects].sort((a, b) => a.left - b.left);
      for (let i = 0; i < sorted.length - 1; i += 1) {
        const cur = sorted[i];
        const next = sorted[i + 1];
        expect(
          next.left - cur.right,
          `${routeLabel} TopNav control gap`
        ).toBeGreaterThanOrEqual(8);
      }
      if (expectedWidth < 768) {
        for (const r of sorted) {
          expect(r.width).toBeGreaterThanOrEqual(44);
          expect(r.height).toBeGreaterThanOrEqual(44);
        }
      }
    };

    const viewports = isMobileProject
      ? [{ width: 375, height: 812 }]
      : [
          { width: 1280, height: 720 },
          { width: 640, height: 800 },
          { width: 375, height: 812 },
        ];

    for (const vp of viewports) {
      if (!isMobileProject) {
        await page.setViewportSize(vp);
      }

      // 1) Seller Studio /
      await page.goto("/");
      await expect(page.getByTestId("dropzone")).toBeVisible();
      await expect(page.getByTestId("export-compliance-notice")).toContainText(
        /OJK POJK 27\/2024.*Bank Indonesia/
      );
      await expect(page.getByTestId("footer-network-label")).toBeVisible();
      await expect(page.getByTestId("footer-network-label")).toContainText(
        "Mode B · Private CKB Devnet (fibt)"
      );
      const badgeLabels = await page
        .getByTestId("live-devnet-badge")
        .evaluate((btn) => {
          const isVisible = (el: Element) => {
            const s = window.getComputedStyle(el);
            const r = el.getBoundingClientRect();
            return (
              s.display !== "none" &&
              s.visibility !== "hidden" &&
              !(s.position === "absolute" && r.width <= 1 && r.height <= 1) &&
              r.width > 0 &&
              r.height > 0
            );
          };
          const spans = Array.from(btn.querySelectorAll("span"));
          const visibleText = spans
            .filter((el) => el.children.length === 0 && isVisible(el))
            .map((el) => (el.textContent ?? "").trim())
            .join(" ")
            .trim();
          const accessibleText = spans
            .filter(
              (el) =>
                el.children.length === 0 &&
                el.getAttribute("aria-hidden") !== "true" &&
                window.getComputedStyle(el).display !== "none"
            )
            .map((el) => (el.textContent ?? "").trim())
            .join(" ")
            .trim();
          return { visibleText, accessibleText };
        });
      const expectedVisibleBadge =
        vp.width >= 768
          ? "Live fnn · Private Devnet (fibt)"
          : vp.width >= 640
            ? "Private Devnet (fibt)"
            : "Devnet";
      expect(badgeLabels.visibleText).toBe(expectedVisibleBadge);
      expect(badgeLabels.accessibleText).toBe("Live fnn · Private Devnet (fibt)");
      expect(badgeLabels.accessibleText.toLowerCase()).toContain(
        badgeLabels.visibleText.toLowerCase()
      );
      const studioNav = page
        .getByTestId("top-nav")
        .locator('nav[aria-label="Primary navigation"] a[href="/"]');
      const dashboardNav = page
        .getByTestId("top-nav")
        .locator('nav[aria-label="Primary navigation"] a[href="/dashboard"]');
      await expect(studioNav).toHaveAttribute("aria-current", "page");
      await expect(dashboardNav).not.toHaveAttribute("aria-current", "page");

      await assertShellAndBadgeNonOverlap(`/ @ ${vp.width}x${vp.height}`, vp.width, vp.height, [
        '[data-testid="create-drop-btn"]',
        '[data-testid="open-demo-drop-btn"]',
      ]);
      await page.waitForLoadState("networkidle");

      // 2) Buyer Delivery Vault /d/[id]#s=...
      await page.goto(`/d/${buyerFixture.dropId}#s=${buyerFixture.saltB64url}`);
      await expect(page.getByTestId("demo-pay-btn")).toBeVisible();
      await expect(page.getByTestId("hold-invoice-card")).toContainText(
        "fibt1hold_"
      );
      await expect(page.getByTestId("invoice-network-note")).toBeVisible();
      await expect(page.getByTestId("invoice-network-note")).toContainText(
        "Invoices use fibt format on an isolated private CKB devnet (not public testnet or mainnet Fibb)"
      );
      await expect(page.getByTestId("invoice-network-note")).toContainText(
        "Public external wallets cannot pay this hosted devnet invoice; use Pay with Demo Buyer Wallet below (QR and copy are for inspecting the live Fiber invoice or peering on a self-hosted devnet)."
      );
      await assertShellAndBadgeNonOverlap(
        `/d/[id] @ ${vp.width}x${vp.height}`,
        vp.width,
        vp.height,
        ['[data-testid="htlc-progress-rail"]', '[data-testid="demo-pay-btn"]']
      );
      await page.waitForLoadState("networkidle");

      // 3) Dashboard /dashboard
      await page.goto("/dashboard");
      await expect(page.getByTestId("reset-channels-btn")).toBeVisible();
      await expect(dashboardNav).toHaveAttribute("aria-current", "page");
      await expect(studioNav).not.toHaveAttribute("aria-current", "page");
      await assertShellAndBadgeNonOverlap(
        `/dashboard @ ${vp.width}x${vp.height}`,
        vp.width,
        vp.height,
        ['[data-testid="reset-channels-btn"]']
      );
      await page.waitForLoadState("networkidle");
    }

    guard.assertZeroErrors();
  });

  test("LiveDevnetMatrixModal opens, retains focus inside modal across Tab and Shift+Tab, closes via Escape and backdrop click, and returns focus to badge", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page);
    await mockBaseSellerRoutes(page);
    await page.goto("/");

    const badge = page.getByTestId("live-devnet-badge");
    await badge.focus();
    await badge.click();

    const modal = page.getByTestId("live-devnet-modal");
    await expect(modal).toBeVisible();
    await expect(badge).toHaveAttribute("aria-expanded", "true");
    await expect(modal).toContainText("Live vs. Devnet Component Disclosure");
    await expect(modal).toContainText("Private CKB Devnet");
    await expect(modal).toContainText(
      "Isolated private ckb-devnet (no bootnodes; not public CKB testnet or mainnet Fibb)"
    );
    await expect(page.getByTestId("modal-network-currency")).toBeVisible();
    await expect(page.getByTestId("modal-network-currency")).toContainText(
      "Network currency: Fibt (fibt... invoices on isolated private ckb-devnet; not public testnet or mainnet Fibb)"
    );
    const modalOverflow = await page.evaluate(() => {
      const dialog = document.querySelector(
        '[data-testid="live-devnet-modal"]'
      ) as HTMLElement | null;
      const currency = document.querySelector(
        '[data-testid="modal-network-currency"]'
      ) as HTMLElement | null;
      if (!dialog || !currency) return null;
      const dRect = dialog.getBoundingClientRect();
      const cRect = currency.getBoundingClientRect();
      return {
        docOverflow: document.documentElement.scrollWidth > window.innerWidth,
        dialogOverflow: dialog.scrollWidth > dialog.clientWidth,
        currencyClipped: cRect.right > dRect.right + 1,
      };
    });
    expect(modalOverflow).not.toBeNull();
    expect(modalOverflow!.docOverflow).toBe(false);
    expect(modalOverflow!.dialogOverflow).toBe(false);
    expect(modalOverflow!.currencyClipped).toBe(false);

    const assertActiveInsideModal = async () => {
      const inside = await page.evaluate(() => {
        const dialog = document.querySelector('[data-testid="live-devnet-modal"]');
        return Boolean(dialog && dialog.contains(document.activeElement));
      });
      expect(inside).toBe(true);
    };

    await assertActiveInsideModal();
    for (let i = 0; i < 4; i += 1) {
      await page.keyboard.press("Tab");
      await assertActiveInsideModal();
    }
    for (let i = 0; i < 4; i += 1) {
      await page.keyboard.press("Shift+Tab");
      await assertActiveInsideModal();
    }

    await page.keyboard.press("Escape");
    await expect(modal).toBeHidden();
    await expect(badge).toHaveAttribute("aria-expanded", "false");
    await expect(badge).toBeFocused();

    // Re-open via keyboard Enter and dismiss by clicking outside modal content on backdrop.
    await page.keyboard.press("Enter");
    await expect(modal).toBeVisible();
    await page.mouse.click(4, 4);
    await expect(modal).toBeHidden();
    await expect(badge).toBeFocused();

    guard.assertZeroErrors();
  });

  test("Closed HoldInvoiceCard (Cancelled & Expired) keeps fibt private devnet explanation visible and tampered manifest suppresses it", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page);
    const cancelledFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55SHELLCAN1",
      fileType: "png",
      filename: "closed-shell-check.png",
      status: "Cancelled",
    });
    const expiredFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55SHELLEXP1",
      fileType: "png",
      filename: "expired-shell-check.png",
      status: "Expired",
      expiresAt: Math.floor(Date.now() / 1000) - 60,
    });
    const tamperedFixture = await buildSignedDropFixture({
      dropId: "kd_01JFKAGIDROP55SHELLTMP1",
      fileType: "png",
      filename: "tampered-shell-check.png",
      status: "Pending",
      tamperSignature: true,
    });

    for (const fx of [cancelledFixture, expiredFixture, tamperedFixture]) {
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
          body: `event: status\ndata: ${JSON.stringify({ status: fx.metadata.status, preimage_hex: null })}\n\n`,
        });
      });
    }

    for (const fx of [cancelledFixture, expiredFixture]) {
      await page.goto(`/d/${fx.dropId}#s=${fx.saltB64url}`);
      await expect(page.getByTestId("invoice-network-note")).toBeVisible();
      await expect(page.getByTestId("invoice-network-note")).toContainText(
        "Invoices use fibt format on an isolated private CKB devnet (not public testnet or mainnet Fibb)"
      );
      await expect(page.getByTestId("invoice-network-note")).toContainText(
        "Public external wallets cannot pay this hosted devnet invoice; demo payments use Pay with Demo Buyer Wallet while a drop is pending (QR and copy are disabled on closed drops)."
      );
      await expect(page.getByTestId("hold-invoice-qr")).toHaveCount(0);
      await expect(page.getByTestId("copy-invoice-btn")).toBeDisabled();
      await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();
    }

    await page.goto(
      `/d/${tamperedFixture.dropId}#s=${tamperedFixture.saltB64url}`
    );
    await expect(page.getByTestId("manifest-drawer-toggle")).toContainText(
      "Verification failed"
    );
    await expect(page.getByTestId("invoice-network-note")).toHaveCount(0);
    await expect(page.getByTestId("hold-invoice-qr")).toHaveCount(0);
    await expect(page.getByTestId("copy-invoice-btn")).toBeDisabled();
    await expect(page.getByTestId("demo-pay-btn")).toBeDisabled();

    guard.assertZeroErrors();
  });
});
