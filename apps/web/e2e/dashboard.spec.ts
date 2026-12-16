import { expect, test } from "@playwright/test";
import {
  attachRuntimeErrorGuard,
  buildTelemetrySnapshot,
} from "./helpers/fixtures";

test.describe("LSP Telemetry & Demo Ops Dashboard /dashboard (epic-4-retro-item-28)", () => {
  test("TopologyStrip, numbers-only KPI cards, 5s timestamp outside aria-live, demo-timeout refund, and Reset Demo Channels", async ({
    page,
  }) => {
    const guard = await attachRuntimeErrorGuard(page);
    let snapshot = buildTelemetrySnapshot();
    const now = Math.floor(Date.now() / 1000);
    const secondDemoPending = {
      ...snapshot.recent_drops[0],
      drop_id: "kd_01JFKAGIDROPDEMOZIP000009",
      filename: "second-demo-kit.zip",
      file_type: "zip" as const,
      is_demo: true,
      status: "Pending" as const,
      created_at: now - 240,
      updated_at: now - 240,
    };
    snapshot = buildTelemetrySnapshot({
      recent_drops: [
        snapshot.recent_drops[0],
        secondDemoPending,
        {
          ...snapshot.recent_drops[0],
          drop_id: "kd_01JFKAGIDROPNONDEMOPEND01",
          filename: "private-client-pack.zip",
          is_demo: false,
          status: "Pending",
          created_at: now - 180,
          updated_at: now - 180,
        },
        {
          ...snapshot.recent_drops[0],
          drop_id: "kd_01JFKAGIDROPDEMOHELD00001",
          filename: "inflight-demo.png",
          is_demo: true,
          status: "Held",
          created_at: now - 120,
          updated_at: now - 120,
        },
        snapshot.recent_drops[1],
      ],
    });

    await page.route("**/api/dashboard/telemetry", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify(snapshot),
      });
    });

    let timeoutMode: "ok" | "502" = "ok";
    await page.route("**/api/drops/*/demo-timeout", async (route) => {
      if (timeoutMode === "502") {
        await route.fulfill({
          status: 502,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "UPSTREAM_FIBER_ERROR",
              message: "Simulated fnn-seller timeout RPC fault",
            },
          }),
        });
        return;
      }
      const targetId = snapshot.recent_drops[0].drop_id;
      snapshot = buildTelemetrySnapshot({
        kpis: {
          cumulative_lsp_fees_base: "1125000",
          settled_drops: 3,
          auto_refunds_verified: 2,
        },
        recent_drops: [
          {
            ...snapshot.recent_drops[0],
            status: "Cancelled",
          },
          ...snapshot.recent_drops.slice(1),
        ],
      });
      expect(route.request().url()).toContain(targetId);
      await route.fulfill({
        status: 202,
        contentType: "application/json",
        body: JSON.stringify({ status: "SimulatingTimeout" }),
      });
    });

    let resetCount = 0;
    let resetMode: "rebalanced" | "skipped" | "409" = "rebalanced";
    await page.route("**/api/dashboard/reset-channels", async (route) => {
      if (resetMode === "409") {
        await route.fulfill({
          status: 409,
          contentType: "application/json",
          body: JSON.stringify({
            error: {
              code: "STATE_CONFLICT",
              message: "Channel liquidity rebalance lock is busy",
            },
          }),
        });
        return;
      }
      resetCount += 1;
      if (resetMode === "skipped" || resetCount > 1) {
        snapshot = buildTelemetrySnapshot({
          kpis: snapshot.kpis,
          recent_drops: snapshot.recent_drops,
          rebalancer_status: "Skipped (Healthy >= 60%)",
        });
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            rebalanced_base: "0",
            rebalancer_status: "Skipped (Healthy >= 60%)",
          }),
        });
        return;
      }
      snapshot = buildTelemetrySnapshot({
        kpis: snapshot.kpis,
        recent_drops: snapshot.recent_drops,
        rebalancer_status: "Rebalanced +300000000000 base UDT",
      });
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          rebalanced_base: "300000000000",
          rebalancer_status: "Rebalanced +300000000000 base UDT",
        }),
      });
    });

    await page.goto("/dashboard");

    await expect(
      page.getByText(
        "3-node private CKB devnet (fibt) Fiber topology, cumulative LSP fee accounting, and demo channel controls"
      )
    ).toBeVisible();
    await expect(page.getByTestId("topology-strip")).toHaveAttribute(
      "aria-label",
      "3-node private CKB devnet (fibt) Fiber topology"
    );

    // TopologyStrip renders all 3 nodes with progressbars.
    await expect(page.getByTestId("topology-strip")).toBeVisible();
    await expect(page.getByTestId("node-card-buyer")).toContainText("80% outbound");
    await expect(page.getByTestId("node-card-lsp")).toContainText("50% outbound");
    await expect(page.getByTestId("node-card-seller")).toContainText("20% outbound");
    await expect(
      page.getByRole("progressbar", { name: /Buyer.*outbound UDT liquidity/i })
    ).toHaveAttribute("aria-valuenow", "80");

    // KpiStatCard: numbers-only (zero sparkline SVGs inside KPI cards) + 5s sync timestamp outside aria-live.
    for (const kpiId of ["kpi-lsp-fees", "kpi-settled-drops", "kpi-auto-refunds"]) {
      const card = page.getByTestId(kpiId);
      await expect(card).toBeVisible();
      await expect(card.locator("svg, canvas")).toHaveCount(0);
    }
    await expect(
      page.getByText(/Refreshes ≤ 5s · Last synced/)
    ).toBeVisible();
    const syncTimestampInLiveRegion = await page.evaluate(() => {
      const live = document.querySelector('[data-testid="live-announcer"]');
      return live?.textContent?.includes("Last synced") ?? false;
    });
    expect(syncTimestampInLiveRegion).toBe(false);

    // DropsTelemetryTable: demo-timeout button appears strictly on is_demo && Pending rows,
    // with unique accessible names per filename + short drop ID.
    const table = page.getByTestId("drops-telemetry-table");
    const demoTimeoutBtn = page.getByTestId(
      `demo-timeout-btn-${snapshot.recent_drops[0].drop_id}`
    );
    await expect(demoTimeoutBtn).toBeVisible();
    await expect(
      page.getByRole("button", {
        name: /Simulate Seller Timeout \/ Cancel Refund for bali-villa-archviz\.png/i,
      })
    ).toBeVisible();
    await expect(
      page.getByRole("button", {
        name: /Simulate Seller Timeout \/ Cancel Refund for second-demo-kit\.zip/i,
      })
    ).toBeVisible();
    await expect(
      page.getByTestId(`demo-timeout-btn-${snapshot.recent_drops[2].drop_id}`)
    ).toHaveCount(0);
    await expect(
      page.getByTestId(`demo-timeout-btn-${snapshot.recent_drops[3].drop_id}`)
    ).toHaveCount(0);
    await expect(
      page.getByTestId(`demo-timeout-btn-${snapshot.recent_drops[4].drop_id}`)
    ).toHaveCount(0);

    await demoTimeoutBtn.click();
    await expect(page.getByTestId("dashboard-action-banner")).toContainText(
      "Cancelled and returned 100% of locked UDT to Buyer"
    );
    await expect(page.getByTestId("live-announcer")).toContainText(
      "Cancelled and returned 100% of locked UDT to Buyer"
    );
    await expect(table).toContainText("100% Refunded");
    await expect(page.getByTestId("kpi-auto-refunds")).toContainText("2");

    // Reset Demo Channels updates banner, RebalancerCard formatted UDT badge, and handles rebalanced_base === "0" skip.
    const rebalancerCard = page.getByTestId("rebalancer-card");
    await page.getByTestId("reset-channels-btn").click();
    await expect(page.getByTestId("dashboard-action-banner")).toContainText(
      "Channels reset: rebalanced +300,000.00 UDT to Buyer"
    );
    await expect(rebalancerCard).toContainText("Rebalanced +300,000.00 UDT");
    await expect(page.getByTestId("live-announcer")).toContainText(
      "Channels reset: rebalanced"
    );

    resetMode = "skipped";
    await page.getByTestId("reset-channels-btn").click();
    await expect(page.getByTestId("dashboard-action-banner")).toContainText(
      "Channel reset check complete (Skipped (Healthy >= 60%))"
    );
    await expect(rebalancerCard).toContainText("Skipped (Healthy >= 60%)");

    // 409 Conflict on reset-channels and 502 Bad Gateway on demo-timeout surface role="alert" banners cleanly.
    resetMode = "409";
    guard.setAllowedHttpStatuses([409]);
    await page.getByTestId("reset-channels-btn").click();
    await expect(page.locator('[data-testid="status-banner"][role="alert"]')).toContainText(
      "Channel liquidity rebalance lock is busy"
    );
    await page.getByRole("button", { name: "Dismiss" }).click();

    timeoutMode = "502";
    guard.setAllowedHttpStatuses([502]);
    await page.getByTestId(`demo-timeout-btn-${secondDemoPending.drop_id}`).click();
    await expect(page.locator('[data-testid="status-banner"][role="alert"]')).toContainText(
      "Simulated fnn-seller timeout RPC fault"
    );
    await page.getByRole("button", { name: "Dismiss" }).click();
    guard.setAllowedHttpStatuses([]);

    // Offline / Degraded node state hides stale balances.
    snapshot = buildTelemetrySnapshot({
      nodes: [
        {
          name: "Buyer",
          online: false,
          status_label: "Offline / Degraded",
          local_balance_base: null,
          remote_balance_base: null,
          capacity_base: null,
          outbound_percent: null,
          channel_count: null,
        },
        ...snapshot.nodes.slice(1),
      ],
    });
    await page.evaluate(() => {
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect(page.getByTestId("node-card-buyer")).toContainText(
      "Offline / Degraded"
    );

    guard.assertZeroErrors();
  });
});
