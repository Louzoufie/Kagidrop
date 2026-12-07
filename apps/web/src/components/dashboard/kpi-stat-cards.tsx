"use client";

import { Skeleton } from "@/components/ui/primitives";
import type { TelemetryKpisDto } from "@/lib/api-client";
import { formatUdtAmount } from "@/lib/dashboard-telemetry";

export interface KpiStatCardsProps {
  kpis: TelemetryKpisDto | null;
  loading: boolean;
  telemetryStale: boolean;
}

/**
 * Three numbers-only LSP telemetry KPI summary cards (`UX-DR6`), strictly free of sparklines.
 */
export function KpiStatCards({
  kpis,
  loading,
  telemetryStale,
}: KpiStatCardsProps) {
  const showInitialSkeleton = loading && kpis === null;

  return (
    <section
      aria-label="LSP settlement and refund KPIs"
      className="grid grid-cols-1 gap-4 md:grid-cols-3"
    >
      <div
        data-testid="kpi-lsp-fees"
        className="rounded-[12px] border border-border-hairline bg-bg-surface p-4"
      >
        <p className="text-[12px] font-medium leading-[1.35] text-text-secondary">
          Cumulative 1.5% LSP Fees Earned
        </p>
        {showInitialSkeleton ? (
          <Skeleton className="mt-2 h-8 w-44 rounded-[6px]" />
        ) : kpis === null ? (
          <p className="mt-2 font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-status-destructive-ink">
            Unavailable
          </p>
        ) : (
          <p className="mt-2 wrap-anywhere font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-accent-brass">
            {formatUdtAmount(kpis.cumulative_lsp_fees_base)}
          </p>
        )}
        <p className="mt-2 text-[12px] leading-[1.35] text-text-muted">
          {telemetryStale
            ? "Stale snapshot — telemetry refresh failed"
            : "Accumulated across settled 15,000 ppm Fiber routes"}
        </p>
      </div>

      <div
        data-testid="kpi-settled-drops"
        className="rounded-[12px] border border-border-hairline bg-bg-surface p-4"
      >
        <p className="text-[12px] font-medium leading-[1.35] text-text-secondary">
          Settled Atomic Drops
        </p>
        {showInitialSkeleton ? (
          <Skeleton className="mt-2 h-8 w-24 rounded-[6px]" />
        ) : kpis === null ? (
          <p className="mt-2 font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-status-destructive-ink">
            Unavailable
          </p>
        ) : (
          <p className="mt-2 font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-text-primary">
            {kpis.settled_drops.toLocaleString("en-US")}
          </p>
        )}
        <p className="mt-2 text-[12px] leading-[1.35] text-text-muted">
          {telemetryStale
            ? "Stale snapshot — telemetry refresh failed"
            : "Completed SHA-256 verified deliveries"}
        </p>
      </div>

      <div
        data-testid="kpi-auto-refunds"
        className="rounded-[12px] border border-border-hairline bg-bg-surface p-4"
      >
        <p className="text-[12px] font-medium leading-[1.35] text-text-secondary">
          Auto-Refunds Verified
        </p>
        {showInitialSkeleton ? (
          <Skeleton className="mt-2 h-8 w-24 rounded-[6px]" />
        ) : kpis === null ? (
          <p className="mt-2 font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-status-destructive-ink">
            Unavailable
          </p>
        ) : (
          <p className="mt-2 font-mono text-[28px] font-medium leading-[1.1] tracking-[-0.01em] text-status-positive">
            {kpis.auto_refunds_verified.toLocaleString("en-US")}
          </p>
        )}
        <p className="mt-2 text-[12px] leading-[1.35] text-text-muted">
          {telemetryStale
            ? "Stale snapshot — telemetry refresh failed"
            : "Cancelled or expired with 100% UDT returned"}
        </p>
      </div>
    </section>
  );
}
