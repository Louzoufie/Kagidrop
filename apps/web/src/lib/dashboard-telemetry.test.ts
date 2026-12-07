import test from "node:test";
import assert from "node:assert/strict";
import type {
  DropStatus,
  TelemetryChannelViewDto,
  TelemetryDropSummaryDto,
  TelemetryNodeViewDto,
} from "./api-client.ts";
import {
  CANONICAL_DASHBOARD_NODES,
  canTriggerDemoTimeout,
  computeOutboundPercentBigInt,
  DASHBOARD_ERROR_POLL_MS,
  DASHBOARD_SIM_POLL_MS,
  DASHBOARD_STEADY_POLL_MS,
  formatRebalancerStatusLabel,
  formatShortTelemetryId,
  formatUdtAmount,
  formatUdtValue,
  formatUtcTimeOfDay,
  formatUtcTimestamp,
  getChannelKey,
  getDashboardNonActionLabel,
  getDashboardPollDelayMs,
  getDropStatusBadge,
  getNodeStatusBadge,
  getRebalancerStatusBadge,
  isDemoTimeoutRow,
  projectDashboardTopology,
} from "./dashboard-telemetry.ts";

test("CANONICAL_DASHBOARD_NODES and getChannelKey preserve canonical order and composite keying", () => {
  assert.deepEqual(
    CANONICAL_DASHBOARD_NODES.map((n) => [n.name, n.displayName, n.testId, n.isLsp]),
    [
      ["Buyer", "Buyer fnn", "node-card-buyer", false],
      ["KagiDrop_LSP", "KagiDrop_LSP fnn", "node-card-lsp", true],
      ["Seller", "Seller fnn", "node-card-seller", false],
    ]
  );

  assert.equal(
    getChannelKey({ node_name: "Buyer", channel_id: "0xabc123" }),
    "Buyer:0xabc123"
  );
  assert.equal(
    getChannelKey({ node_name: "KagiDrop_LSP", channel_id: "0xabc123" }),
    "KagiDrop_LSP:0xabc123"
  );
  assert.notEqual(
    getChannelKey({ node_name: "Buyer", channel_id: "0xshared" }),
    getChannelKey({ node_name: "KagiDrop_LSP", channel_id: "0xshared" })
  );
});

test("projectDashboardTopology normalizes missing/offline nodes, disambiguates duplicate channel_ids, handles 0 capacity, and clears stale state", () => {
  const sharedBuyerLspChan = "0x1111222233334444555566667777888899990000aaaabbbbccccddddeeeeffff";
  const sharedLspSellerChan = "0x9999888877776666555544443333222211110000ffffeeeeddddccccbbbbaaaa";

  // Provide nodes out of order with Seller omitted and Buyer at 0 capacity
  const nodes: TelemetryNodeViewDto[] = [
    {
      name: "KagiDrop_LSP",
      online: true,
      status_label: "Online",
      local_balance_base: "1500000000000",
      remote_balance_base: "2500000000000",
      capacity_base: "4000000000000",
      outbound_percent: 37,
      channel_count: 2,
    },
    {
      name: "Buyer",
      online: true,
      status_label: "Online",
      local_balance_base: "0",
      remote_balance_base: "0",
      capacity_base: "0",
      outbound_percent: 0,
      channel_count: 1,
    },
  ];

  const channels: TelemetryChannelViewDto[] = [
    {
      node_name: "Buyer",
      channel_id: sharedBuyerLspChan,
      online: true,
      local_balance_base: "0",
      remote_balance_base: "0",
      capacity_base: "0",
    },
    {
      node_name: "KagiDrop_LSP",
      channel_id: sharedBuyerLspChan,
      online: true,
      local_balance_base: "1000000000000",
      remote_balance_base: "1000000000000",
      capacity_base: "2000000000000",
    },
    {
      node_name: "KagiDrop_LSP",
      channel_id: sharedLspSellerChan,
      online: true,
      local_balance_base: "500000000000",
      remote_balance_base: "1500000000000",
      capacity_base: "2000000000000",
    },
    // Offline Seller might still have a stale channel row in a custom fixture — must be forced offline/null
    {
      node_name: "Seller",
      channel_id: sharedLspSellerChan,
      online: true,
      local_balance_base: "999",
      remote_balance_base: "999",
      capacity_base: "1998",
    },
  ];

  const projected = projectDashboardTopology(nodes, channels);
  assert.deepEqual(
    projected.map((n) => n.name),
    ["Buyer", "KagiDrop_LSP", "Seller"]
  );

  // Buyer online with 0 capacity -> 0% without NaN
  assert.equal(projected[0].online, true);
  assert.equal(projected[0].outboundPercent, 0);
  assert.equal(projected[0].channels.length, 1);
  assert.equal(projected[0].channels[0].key, `Buyer:${sharedBuyerLspChan}`);
  assert.equal(projected[0].channels[0].outboundPercent, 0);

  // LSP has BOTH channels with distinct composite keys
  assert.equal(projected[1].online, true);
  assert.equal(projected[1].channels.length, 2);
  assert.deepEqual(
    projected[1].channels.map((c) => c.key),
    [`KagiDrop_LSP:${sharedBuyerLspChan}`, `KagiDrop_LSP:${sharedLspSellerChan}`]
  );
  assert.equal(projected[1].channels[0].outboundPercent, 50);
  assert.equal(projected[1].channels[1].outboundPercent, 25);

  // Missing Seller synthesized as honest Offline / Degraded with null balances
  assert.equal(projected[2].online, false);
  assert.equal(projected[2].statusLabel, "Offline / Degraded");
  assert.equal(projected[2].localBalanceBase, null);
  assert.equal(projected[2].remoteBalanceBase, null);
  assert.equal(projected[2].capacityBase, null);
  assert.equal(projected[2].outboundPercent, null);
  assert.equal(projected[2].channels.length, 1);
  assert.equal(projected[2].channels[0].online, false);
  assert.equal(projected[2].channels[0].localBalanceBase, null);

  // Real RPC offline node omitting channels[] derives offline state from nodes[]
  const realOffline = projectDashboardTopology(
    [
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
    ],
    []
  );
  assert.equal(realOffline[0].online, false);
  assert.equal(realOffline[0].statusLabel, "Offline / Degraded");
  assert.equal(realOffline[0].channels.length, 0);

  // Online node with outbound_percent: null falls back to BigInt calculation, and ch.online: false channel stays offline
  const mixedNodeChannel = projectDashboardTopology(
    [
      {
        name: "Buyer",
        online: true,
        status_label: "Online",
        local_balance_base: "750000000",
        remote_balance_base: "250000000",
        capacity_base: "1000000000",
        outbound_percent: null,
        channel_count: 1,
      },
    ],
    [
      {
        node_name: "Buyer",
        channel_id: sharedBuyerLspChan,
        online: false,
        local_balance_base: null,
        remote_balance_base: null,
        capacity_base: null,
      },
    ]
  );
  assert.equal(mixedNodeChannel[0].online, true);
  assert.equal(mixedNodeChannel[0].outboundPercent, 75);
  assert.equal(mixedNodeChannel[0].channels[0].online, false);
  assert.equal(mixedNodeChannel[0].channels[0].localBalanceBase, null);

  // When stale: true (active poll failed), previously fetched Online nodes become Offline / Degraded with null balances
  const staleProjection = projectDashboardTopology(nodes, channels, { stale: true });
  for (const node of staleProjection) {
    assert.equal(node.online, false);
    assert.equal(node.statusLabel, "Offline / Degraded");
    assert.equal(node.localBalanceBase, null);
    assert.equal(node.outboundPercent, null);
    for (const ch of node.channels) {
      assert.equal(ch.online, false);
      assert.equal(ch.localBalanceBase, null);
    }
  }
});

test("canTriggerDemoTimeout, isDemoTimeoutRow, and getDashboardNonActionLabel enforce strict demo Pending gating", () => {
  const statuses: DropStatus[] = ["Pending", "Held", "Settled", "Cancelled", "Expired"];
  for (const isDemo of [true, false]) {
    for (const status of statuses) {
      const drop = { is_demo: isDemo, status } as Pick<
        TelemetryDropSummaryDto,
        "is_demo" | "status"
      >;
      assert.equal(isDemoTimeoutRow(drop), isDemo && status === "Pending");
      assert.equal(
        canTriggerDemoTimeout(drop, null),
        isDemo && status === "Pending"
      );
      assert.equal(canTriggerDemoTimeout(drop, "kd_other"), false);
    }
  }

  assert.equal(
    getDashboardNonActionLabel({ is_demo: true, status: "Pending" }, true),
    "Simulating timeout..."
  );
  assert.equal(
    getDashboardNonActionLabel({ is_demo: true, status: "Held" }, false),
    "Locked in flight"
  );
  assert.equal(
    getDashboardNonActionLabel({ is_demo: true, status: "Cancelled" }, false),
    "100% Refunded"
  );
  assert.equal(
    getDashboardNonActionLabel({ is_demo: true, status: "Expired" }, false),
    "Expired"
  );
  assert.equal(
    getDashboardNonActionLabel({ is_demo: false, status: "Settled" }, false),
    "Terminal"
  );
  assert.equal(
    getDashboardNonActionLabel({ is_demo: false, status: "Pending" }, false),
    "Seller token req."
  );
});

test("getDashboardPollDelayMs enforces <= 5s steady cadence, sim follow-up, and Retry-After bounds", () => {
  assert.equal(DASHBOARD_STEADY_POLL_MS <= 5_000, true);
  assert.equal(
    getDashboardPollDelayMs({
      hadError: false,
      hasActiveTimeoutSim: false,
    }),
    DASHBOARD_STEADY_POLL_MS
  );
  assert.equal(
    getDashboardPollDelayMs({
      hadError: false,
      hasActiveTimeoutSim: true,
    }),
    DASHBOARD_SIM_POLL_MS
  );
  assert.equal(
    getDashboardPollDelayMs({
      hadError: true,
      hasActiveTimeoutSim: true,
    }),
    DASHBOARD_ERROR_POLL_MS
  );
  assert.equal(
    getDashboardPollDelayMs({
      hadError: true,
      retryAfterSecs: 12,
      hasActiveTimeoutSim: false,
    }),
    12_000
  );
  assert.equal(
    getDashboardPollDelayMs({
      hadError: true,
      retryAfterSecs: 2,
      hasActiveTimeoutSim: false,
    }),
    DASHBOARD_ERROR_POLL_MS
  );
});

test("BigInt formatting, percent math, UTC timestamps, and badge descriptors stay deterministic", () => {
  assert.equal(computeOutboundPercentBigInt(0n, 0n), 0);
  assert.equal(computeOutboundPercentBigInt(500_000n, 2_000_000n), 25);
  assert.equal(computeOutboundPercentBigInt(2_500_000n, 2_000_000n), 100);

  assert.equal(formatUdtValue("18450000"), "18.45");
  assert.equal(formatUdtAmount("1000000000000"), "1,000,000.00 UDT");
  assert.equal(
    formatUdtAmount(1_000_000_000_000_000_000n),
    "1,000,000,000,000.00 UDT"
  );

  assert.equal(formatUtcTimestamp(null), "Never");
  assert.equal(formatUtcTimestamp(Number.MAX_SAFE_INTEGER), "Never");
  assert.equal(formatUtcTimestamp(1_700_000_000), "2023-11-14 22:13:20 UTC");
  assert.equal(formatUtcTimeOfDay(1_700_000_000_000), "22:13:20 UTC");
  assert.equal(
    formatShortTelemetryId("0x11112222333344445555666677778888"),
    "0x11...8888"
  );

  assert.deepEqual(getNodeStatusBadge(true), {
    label: "Online",
    tone: "positive",
  });
  assert.deepEqual(getNodeStatusBadge(false), {
    label: "Offline / Degraded",
    tone: "destructive",
  });
  assert.equal(getDropStatusBadge("Pending").tone, "neutral");
  assert.equal(getDropStatusBadge("Expired").tone, "warning");
  assert.equal(getDropStatusBadge("Settled").tone, "positive");
  assert.equal(getDropStatusBadge("Held").tone, "warning");
  assert.equal(getDropStatusBadge("Cancelled").tone, "destructive");
  assert.equal(
    getRebalancerStatusBadge("Pending Rebalance (< 25%)", "auto").tone,
    "warning"
  );
  assert.equal(getRebalancerStatusBadge("Running", "auto").tone, "warning");
  assert.equal(
    getRebalancerStatusBadge("Failed: Upstream Fiber RPC error", "auto").tone,
    "destructive"
  );
  assert.equal(
    getRebalancerStatusBadge("Idle (Buyer Offline)", "auto").tone,
    "destructive"
  );
  assert.equal(
    getRebalancerStatusBadge("Idle (No Active Buyer UDT Capacity)", "auto")
      .tone,
    "destructive"
  );
  assert.equal(
    getRebalancerStatusBadge("Manual (Idle)", "manual").tone,
    "neutral"
  );
  assert.equal(
    getRebalancerStatusBadge("Unexpected Status", "auto").tone,
    "neutral"
  );
  assert.equal(
    getRebalancerStatusBadge("Skipped (Healthy >= 60%)", "manual").tone,
    "positive"
  );
  assert.equal(
    getRebalancerStatusBadge("Idle (Healthy)", "auto").tone,
    "positive"
  );
  assert.equal(
    formatRebalancerStatusLabel("Rebalanced +420000000000 base UDT"),
    "Rebalanced +420,000.00 UDT"
  );
  assert.deepEqual(
    getRebalancerStatusBadge("Rebalanced +420000000000 base UDT", "manual"),
    { label: "Rebalanced +420,000.00 UDT", tone: "positive" }
  );
});
