/**
 * Pure 3-node topology normalization, `(node_name, channel_id)` composite keying,
 * demo-timeout row gating, bounded `<= 5s` polling cadence math, and tabular formatters
 * (`FR-15`, `FR-16`, `UX-DR6`–`UX-DR12`).
 */

import type {
  DropStatus,
  TelemetryChannelViewDto,
  TelemetryDropSummaryDto,
  TelemetryNodeViewDto,
} from "./api-client.ts";
import { formatUdtTwoDecimals } from "./pricing.ts";
import { formatShortHash } from "./zip-filter.ts";

export type CanonicalNodeName = "Buyer" | "KagiDrop_LSP" | "Seller";
export type DashboardBadgeTone = "positive" | "warning" | "destructive" | "neutral";

export interface CanonicalDashboardNodeMeta {
  name: CanonicalNodeName;
  displayName: string;
  testId: "node-card-buyer" | "node-card-lsp" | "node-card-seller";
  roleSummary: string;
  isLsp: boolean;
}

export interface ProjectedChannelView {
  key: string;
  nodeName: CanonicalNodeName;
  channelId: string;
  shortChannelId: string;
  online: boolean;
  localBalanceBase: bigint | null;
  remoteBalanceBase: bigint | null;
  capacityBase: bigint | null;
  outboundPercent: number | null;
}

export interface ProjectedNodeView extends CanonicalDashboardNodeMeta {
  online: boolean;
  statusLabel: "Online" | "Offline / Degraded";
  localBalanceBase: bigint | null;
  remoteBalanceBase: bigint | null;
  capacityBase: bigint | null;
  outboundPercent: number | null;
  channelCount: number | null;
  channels: ProjectedChannelView[];
}

export interface DashboardStatusBadge {
  label: string;
  tone: DashboardBadgeTone;
}

export const DASHBOARD_STEADY_POLL_MS = 4_000;
export const DASHBOARD_SIM_POLL_MS = 1_500;
export const DASHBOARD_ERROR_POLL_MS = 5_000;

export const CANONICAL_DASHBOARD_NODES: readonly CanonicalDashboardNodeMeta[] = [
  {
    name: "Buyer",
    displayName: "Buyer fnn",
    testId: "node-card-buyer",
    roleSummary: "Pays UDT Hold Invoices",
    isLsp: false,
  },
  {
    name: "KagiDrop_LSP",
    displayName: "KagiDrop_LSP fnn",
    testId: "node-card-lsp",
    roleSummary: "1.5% routing hop (15,000 ppm)",
    isLsp: true,
  },
  {
    name: "Seller",
    displayName: "Seller fnn",
    testId: "node-card-seller",
    roleSummary: "Issues Hold Invoices",
    isLsp: false,
  },
] as const;

/**
 * Returns the unique composite channel key `(node_name, channel_id)` (`KagiDrop_LSP` exposes
 * two channels sharing `channel_id`s with `Buyer` and `Seller`).
 */
export function getChannelKey(
  channel: Pick<TelemetryChannelViewDto, "node_name" | "channel_id">
): string {
  return `${channel.node_name}:${channel.channel_id}`;
}

/**
 * Computes integer outbound percentage (`0..=100`) using pure `BigInt` arithmetic without `NaN`.
 */
export function computeOutboundPercentBigInt(
  localBase: bigint,
  capacityBase: bigint
): number {
  if (capacityBase <= 0n || localBase <= 0n) {
    return 0;
  }
  if (localBase >= capacityBase) {
    return 100;
  }
  const pct = (localBase * 100n) / capacityBase;
  return Number(pct > 100n ? 100n : pct);
}

function parseOptionalBigInt(raw: string | null): bigint | null {
  if (raw === null) {
    return null;
  }
  return BigInt(raw);
}

/**
 * Normalizes telemetry nodes into canonical `["Buyer", "KagiDrop_LSP", "Seller"]` order,
 * pairs channels strictly by `(node_name, channel_id)`, and derives offline state from `nodes[]`
 * (or marks everything unavailable when `stale: true`).
 */
export function projectDashboardTopology(
  nodes: readonly TelemetryNodeViewDto[],
  channels: readonly TelemetryChannelViewDto[],
  options: { stale?: boolean } = {}
): ProjectedNodeView[] {
  const forceOffline = options.stale === true;
  const nodeByName = new Map<string, TelemetryNodeViewDto>();
  for (const node of nodes) {
    if (!nodeByName.has(node.name)) {
      nodeByName.set(node.name, node);
    }
  }

  const channelsByNode = new Map<string, TelemetryChannelViewDto[]>();
  const seenKeys = new Set<string>();
  for (const ch of channels) {
    const key = getChannelKey(ch);
    if (seenKeys.has(key)) {
      continue;
    }
    seenKeys.add(key);
    const list = channelsByNode.get(ch.node_name);
    if (list) {
      list.push(ch);
    } else {
      channelsByNode.set(ch.node_name, [ch]);
    }
  }

  return CANONICAL_DASHBOARD_NODES.map((meta) => {
    const rawNode = nodeByName.get(meta.name);
    const nodeOnline = !forceOffline && rawNode !== undefined && rawNode.online;
    const rawChannels = channelsByNode.get(meta.name) ?? [];

    const projectedChannels: ProjectedChannelView[] = rawChannels.map((ch) => {
      const chOnline = nodeOnline && ch.online;
      if (
        !chOnline ||
        ch.local_balance_base === null ||
        ch.remote_balance_base === null ||
        ch.capacity_base === null
      ) {
        return {
          key: getChannelKey(ch),
          nodeName: meta.name,
          channelId: ch.channel_id,
          shortChannelId: formatShortHash(ch.channel_id),
          online: false,
          localBalanceBase: null,
          remoteBalanceBase: null,
          capacityBase: null,
          outboundPercent: null,
        };
      }

      const localBase = BigInt(ch.local_balance_base);
      const remoteBase = BigInt(ch.remote_balance_base);
      const capacityBase = BigInt(ch.capacity_base);

      return {
        key: getChannelKey(ch),
        nodeName: meta.name,
        channelId: ch.channel_id,
        shortChannelId: formatShortHash(ch.channel_id),
        online: true,
        localBalanceBase: localBase,
        remoteBalanceBase: remoteBase,
        capacityBase,
        outboundPercent: computeOutboundPercentBigInt(localBase, capacityBase),
      };
    });

    if (!nodeOnline || !rawNode) {
      return {
        ...meta,
        online: false,
        statusLabel: "Offline / Degraded",
        localBalanceBase: null,
        remoteBalanceBase: null,
        capacityBase: null,
        outboundPercent: null,
        channelCount: null,
        channels: projectedChannels,
      };
    }

    const localBalanceBase = parseOptionalBigInt(rawNode.local_balance_base);
    const remoteBalanceBase = parseOptionalBigInt(rawNode.remote_balance_base);
    const capacityBase = parseOptionalBigInt(rawNode.capacity_base);
    const outboundPercent =
      rawNode.outbound_percent !== null
        ? rawNode.outbound_percent
        : localBalanceBase !== null && capacityBase !== null
          ? computeOutboundPercentBigInt(localBalanceBase, capacityBase)
          : 0;

    return {
      ...meta,
      online: true,
      statusLabel: "Online",
      localBalanceBase,
      remoteBalanceBase,
      capacityBase,
      outboundPercent,
      channelCount: rawNode.channel_count ?? projectedChannels.length,
      channels: projectedChannels,
    };
  });
}

/**
 * Returns `true` strictly for demo drops in `"Pending"` state that expose the timeout button (`P1-011`).
 */
export function isDemoTimeoutRow(
  drop: Pick<TelemetryDropSummaryDto, "is_demo" | "status">
): boolean {
  return drop.is_demo === true && drop.status === "Pending";
}

/**
 * Returns `true` strictly when a row may trigger `POST /api/drops/:id/demo-timeout` (`P1-011`).
 */
export function canTriggerDemoTimeout(
  drop: Pick<TelemetryDropSummaryDto, "is_demo" | "status">,
  activeSimulatingId: string | null
): boolean {
  return isDemoTimeoutRow(drop) && activeSimulatingId === null;
}

/**
 * Maps non-eligible or in-flight rows to quiet non-interactive state copy.
 */
export function getDashboardNonActionLabel(
  drop: Pick<TelemetryDropSummaryDto, "is_demo" | "status">,
  isSimulatingThisRow: boolean
): string {
  if (isSimulatingThisRow) {
    return "Simulating timeout...";
  }
  if (drop.status === "Held") {
    return "Locked in flight";
  }
  if (drop.status === "Cancelled") {
    return "100% Refunded";
  }
  if (drop.status === "Expired") {
    return "Expired";
  }
  if (drop.status === "Settled") {
    return "Terminal";
  }
  if (!drop.is_demo) {
    return "Seller token req.";
  }
  return "Simulation active";
}

/**
 * Computes bounded `<= 5s` polling cadence honoring `Retry-After` on `429` / `503`.
 */
export function getDashboardPollDelayMs({
  hadError,
  retryAfterSecs,
  hasActiveTimeoutSim,
}: {
  hadError: boolean;
  retryAfterSecs?: number | null;
  hasActiveTimeoutSim: boolean;
}): number {
  const baseDelay = hadError
    ? DASHBOARD_ERROR_POLL_MS
    : hasActiveTimeoutSim
      ? DASHBOARD_SIM_POLL_MS
      : DASHBOARD_STEADY_POLL_MS;

  if (
    typeof retryAfterSecs === "number" &&
    Number.isFinite(retryAfterSecs) &&
    retryAfterSecs > 0
  ) {
    return Math.max(baseDelay, Math.ceil(retryAfterSecs) * 1_000);
  }
  return baseDelay;
}

/**
 * Formats base-unit UDT string or BigInt into 2-decimal tabular figure (`"1,000,000.00"`).
 */
export function formatUdtValue(base: string | bigint): string {
  const value = typeof base === "bigint" ? base : BigInt(base);
  return formatUdtTwoDecimals(value);
}

/**
 * Formats base-unit UDT string or BigInt with explicit `"UDT"` suffix (`"1,000,000.00 UDT"`).
 */
export function formatUdtAmount(base: string | bigint): string {
  return `${formatUdtValue(base)} UDT`;
}

/**
 * Abbreviates long `drop_id` or `channel_id` strings for compact tabular cells.
 */
export function formatShortTelemetryId(id: string): string {
  return formatShortHash(id);
}

function padTwo(value: number): string {
  return String(value).padStart(2, "0");
}

/**
 * Formats Unix seconds into a deterministic UTC timestamp (`YYYY-MM-DD HH:MM:SS UTC` or `"Never"`).
 */
export function formatUtcTimestamp(unixSec: number | null): string {
  if (unixSec === null || !Number.isFinite(unixSec) || unixSec < 0) {
    return "Never";
  }
  const date = new Date(unixSec * 1_000);
  if (Number.isNaN(date.getTime())) {
    return "Never";
  }
  const year = date.getUTCFullYear();
  const month = padTwo(date.getUTCMonth() + 1);
  const day = padTwo(date.getUTCDate());
  const hours = padTwo(date.getUTCHours());
  const minutes = padTwo(date.getUTCMinutes());
  const seconds = padTwo(date.getUTCSeconds());
  return `${year}-${month}-${day} ${hours}:${minutes}:${seconds} UTC`;
}

/**
 * Formats millisecond epoch time into `HH:MM:SS UTC` for non-live sync timestamps.
 */
export function formatUtcTimeOfDay(timestampMs: number): string {
  const date = new Date(timestampMs);
  const hours = padTwo(date.getUTCHours());
  const minutes = padTwo(date.getUTCMinutes());
  const seconds = padTwo(date.getUTCSeconds());
  return `${hours}:${minutes}:${seconds} UTC`;
}

/**
 * Returns deterministic badge copy and semantic tone for node online state.
 */
export function getNodeStatusBadge(online: boolean): DashboardStatusBadge {
  return online
    ? { label: "Online", tone: "positive" }
    : { label: "Offline / Degraded", tone: "destructive" };
}

/**
 * Returns deterministic badge copy and semantic tone for Atomic Drop lifecycle status.
 */
export function getDropStatusBadge(status: DropStatus): DashboardStatusBadge {
  switch (status) {
    case "Held":
      return { label: "Held", tone: "warning" };
    case "Settled":
      return { label: "Settled", tone: "positive" };
    case "Cancelled":
      return { label: "Cancelled", tone: "destructive" };
    case "Expired":
      return { label: "Expired", tone: "warning" };
    case "Pending":
    default:
      return { label: "Pending", tone: "neutral" };
  }
}

const REBALANCED_BASE_UDT_RE = /^Rebalanced \+(\d+) base UDT$/;

/**
 * Formats backend `rebalancer_status` strings containing raw base units into readable UDT amounts.
 */
export function formatRebalancerStatusLabel(rebalancerStatus: string): string {
  const match = REBALANCED_BASE_UDT_RE.exec(rebalancerStatus.trim());
  if (match) {
    return `Rebalanced +${formatUdtAmount(match[1])}`;
  }
  return rebalancerStatus;
}

/**
 * Maps backend `rebalancer_status` + `rebalancer_mode` into a semantic badge descriptor.
 */
export function getRebalancerStatusBadge(
  rebalancerStatus: string,
  rebalancerMode: "auto" | "manual"
): DashboardStatusBadge {
  const formattedStatus = formatRebalancerStatusLabel(rebalancerStatus);
  if (
    formattedStatus.startsWith("Failed") ||
    formattedStatus.includes("Error") ||
    formattedStatus.includes("Interrupted") ||
    formattedStatus.includes("Offline") ||
    formattedStatus.includes("No Active") ||
    formattedStatus.includes("Degraded")
  ) {
    return { label: formattedStatus, tone: "destructive" };
  }
  if (
    formattedStatus === "Running" ||
    formattedStatus.startsWith("Pending Rebalance")
  ) {
    return { label: formattedStatus, tone: "warning" };
  }
  if (
    formattedStatus === "Idle (Healthy)" ||
    formattedStatus.startsWith("Skipped (") ||
    formattedStatus.startsWith("Rebalanced +")
  ) {
    return { label: formattedStatus, tone: "positive" };
  }
  if (rebalancerMode === "manual" && formattedStatus === "Manual (Idle)") {
    return { label: formattedStatus, tone: "neutral" };
  }
  return { label: formattedStatus, tone: "neutral" };
}
