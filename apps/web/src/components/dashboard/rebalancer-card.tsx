"use client";

import { useId } from "react";
import {
  Activity,
  AlertTriangle,
  CheckCircle2,
  Loader2,
  RefreshCw,
  SlidersHorizontal,
} from "lucide-react";
import { SecondaryButton, Skeleton } from "@/components/ui/primitives";
import type { TelemetrySnapshotDto } from "@/lib/api-client";
import {
  formatUtcTimestamp,
  getRebalancerStatusBadge,
  type DashboardBadgeTone,
} from "@/lib/dashboard-telemetry";

export interface RebalancerCardProps {
  snapshot: TelemetrySnapshotDto | null;
  loading: boolean;
  telemetryStale: boolean;
  isResetting: boolean;
  isSimulatingTimeout?: boolean;
  onResetChannels: () => void;
}

const BADGE_CLASSES: Record<DashboardBadgeTone, string> = {
  positive: "bg-status-positive-subtle text-status-positive",
  warning: "bg-accent-brass-subtle text-accent-brass",
  destructive: "bg-status-destructive-subtle text-status-destructive-ink",
  neutral: "bg-bg-raised text-text-secondary",
};

function renderBadgeIcon(tone: DashboardBadgeTone) {
  switch (tone) {
    case "positive":
      return <CheckCircle2 size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "warning":
      return <Activity size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "destructive":
      return <AlertTriangle size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "neutral":
    default:
      return (
        <SlidersHorizontal size={14} strokeWidth={1.5} aria-hidden="true" />
      );
  }
}

/**
 * Circular Auto-Rebalancer status panel and Emergency Cut #2 `Reset Demo Channels` action card
 * (`FR-16`, `P1-013`). Active and clickable in both `"manual"` and `"auto"` modes.
 */
export function RebalancerCard({
  snapshot,
  loading,
  telemetryStale,
  isResetting,
  isSimulatingTimeout = false,
  onResetChannels,
}: RebalancerCardProps) {
  const headingId = useId();
  const showInitialSkeleton = loading && snapshot === null;

  const thresholdPercent = snapshot?.threshold_percent ?? 25;
  const targetPercent = snapshot?.target_percent ?? 60;
  const buyerOnline =
    snapshot !== null &&
    !telemetryStale &&
    snapshot.nodes.some((n) => n.name === "Buyer" && n.online);

  const badge =
    snapshot !== null && !telemetryStale
      ? getRebalancerStatusBadge(
          snapshot.rebalancer_status,
          snapshot.rebalancer_mode
        )
      : {
          label: telemetryStale ? "Telemetry unavailable" : "Unavailable",
          tone: "destructive" as const,
        };

  return (
    <section
      data-testid="rebalancer-card"
      aria-labelledby={headingId}
      className="flex flex-col gap-4 rounded-[12px] border border-border-hairline bg-bg-surface p-4 md:p-5"
    >
      <div className="flex flex-wrap items-start justify-between gap-2">
        <h2
          id={headingId}
          className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary"
        >
          Circular Auto-Rebalancer
        </h2>

        {showInitialSkeleton ? (
          <Skeleton className="h-6 w-28 rounded-[4px]" />
        ) : (
          <span
            className={`inline-flex max-w-full items-center gap-2 rounded-[4px] px-2 py-1 font-mono text-[12px] font-medium leading-[1.35] ${BADGE_CLASSES[badge.tone]}`}
          >
            {renderBadgeIcon(badge.tone)}
            <span className="min-w-0 wrap-anywhere">{badge.label}</span>
          </span>
        )}
      </div>

      <p className="text-[13px] leading-[1.45] text-text-secondary">
        Triggers circular Seller to Buyer liquidity rebalance when Buyer outbound
        UDT drops below <span className="font-mono">{thresholdPercent}%</span>{" "}
        and restores to <span className="font-mono">{targetPercent}%</span>
      </p>

      {showInitialSkeleton ? (
        <Skeleton className="h-28 w-full rounded-[8px]" />
      ) : (
        <dl className="divide-y divide-border-hairline rounded-[8px] border border-border-hairline bg-bg-deep text-[12px] leading-[1.35]">
          <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
            <dt className="text-text-secondary">Mode</dt>
            <dd className="font-mono text-text-primary">
              {snapshot === null || telemetryStale
                ? "Unavailable"
                : snapshot.rebalancer_mode === "manual"
                  ? "Manual (Emergency Cut #2)"
                  : "Auto (< 25% trigger)"}
            </dd>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
            <dt className="text-text-secondary">Buyer outbound</dt>
            <dd
              className={`font-mono ${
                snapshot === null || !buyerOnline
                  ? "text-status-destructive-ink"
                  : snapshot.buyer_below_threshold
                    ? "text-accent-brass"
                    : "text-status-positive"
              }`}
            >
              {snapshot === null || !buyerOnline
                ? "Live balance unavailable"
                : snapshot.buyer_below_threshold
                  ? `Below ${thresholdPercent}% threshold`
                  : `Healthy (>= ${thresholdPercent}%)`}
            </dd>
          </div>
          <div className="flex flex-wrap items-center justify-between gap-2 px-3 py-2">
            <dt className="text-text-secondary">Last rebalance</dt>
            <dd className="font-mono text-text-muted">
              {snapshot === null
                ? "Unavailable"
                : formatUtcTimestamp(snapshot.last_rebalance_unix)}
            </dd>
          </div>
        </dl>
      )}

      <SecondaryButton
        data-testid="reset-channels-btn"
        disabled={isResetting || isSimulatingTimeout}
        aria-busy={isResetting ? true : undefined}
        onClick={onResetChannels}
        className="w-full"
      >
        {isResetting ? (
          <>
            <Loader2
              size={16}
              strokeWidth={1.5}
              className="animate-spin motion-reduce:animate-none"
              aria-hidden="true"
            />
            <span>Resetting channels...</span>
          </>
        ) : (
          <>
            <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Reset Demo Channels</span>
          </>
        )}
      </SecondaryButton>
    </section>
  );
}
