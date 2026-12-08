"use client";

import { useId } from "react";
import {
  AlertTriangle,
  Ban,
  CheckCircle2,
  Clock,
  Loader2,
  Lock,
} from "lucide-react";
import { DestructiveOutlineButton, Skeleton } from "@/components/ui/primitives";
import type { DropStatus, TelemetryDropSummaryDto } from "@/lib/api-client";
import {
  canTriggerDemoTimeout,
  formatShortTelemetryId,
  formatUdtValue,
  getDashboardNonActionLabel,
  getDropStatusBadge,
  isDemoTimeoutRow,
} from "@/lib/dashboard-telemetry";

export interface DropsTelemetryTableProps {
  drops: readonly TelemetryDropSummaryDto[];
  loading: boolean;
  telemetryStale: boolean;
  activeSimulatingId: string | null;
  isResetting?: boolean;
  onTriggerDemoTimeout: (dropId: string) => void;
}

function renderStatusIcon(status: DropStatus) {
  switch (status) {
    case "Held":
      return <Lock size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "Settled":
      return <CheckCircle2 size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "Cancelled":
      return <Ban size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "Expired":
      return <AlertTriangle size={14} strokeWidth={1.5} aria-hidden="true" />;
    case "Pending":
    default:
      return <Clock size={14} strokeWidth={1.5} aria-hidden="true" />;
  }
}

const STATUS_PILL_CLASSES: Record<
  "positive" | "warning" | "destructive" | "neutral",
  string
> = {
  positive: "bg-status-positive-subtle text-status-positive",
  warning: "bg-accent-brass-subtle text-accent-brass",
  destructive: "bg-status-destructive-subtle text-status-destructive-ink",
  neutral: "bg-bg-raised text-text-secondary",
};

/**
 * Semantic telemetry table of recent Atomic Drops with isolated `Simulate Seller Timeout / Cancel Refund`
 * actions gated strictly to `is_demo === true && status === "Pending"` (`FR-15`, `P1-011`).
 */
export function DropsTelemetryTable({
  drops,
  loading,
  telemetryStale,
  activeSimulatingId,
  isResetting = false,
  onTriggerDemoTimeout,
}: DropsTelemetryTableProps) {
  const headingId = useId();
  const captionId = useId();
  const showInitialSkeleton = loading && drops.length === 0;

  return (
    <section
      aria-labelledby={headingId}
      className="flex flex-col gap-4 rounded-[12px] border border-border-hairline bg-bg-surface p-4 md:p-5"
    >
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h2
          id={headingId}
          className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary"
        >
          Recent Atomic Drops
        </h2>
        <span className="font-mono text-[12px] leading-[1.35] text-text-secondary">
          {showInitialSkeleton
            ? "Loading recent drops"
            : `${drops.length} ${drops.length === 1 ? "drop" : "drops"}`}
        </span>
      </div>

      <div
        tabIndex={0}
        role="region"
        aria-labelledby={captionId}
        className="overflow-x-auto rounded-[8px] border border-border-hairline bg-bg-deep focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-focus-ring"
      >
        <table
          data-testid="drops-telemetry-table"
          className="w-full border-separate border-spacing-0 text-left text-[13px]"
        >
          <caption id={captionId} className="visually-hidden">
            Recent Atomic Drops with UDT payouts, 1.5% LSP fees, status, and demo refund triggers
          </caption>
          <thead>
            <tr className="bg-bg-surface text-[12px] font-medium text-text-secondary">
              <th
                scope="col"
                className="border-b border-border-hairline px-3 py-3 font-medium whitespace-nowrap"
              >
                Drop ID
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-3 py-3 font-medium whitespace-nowrap"
              >
                File
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-3 py-3 font-medium whitespace-nowrap"
              >
                Net + Fee
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-3 py-3 font-medium whitespace-nowrap"
              >
                Status
              </th>
              <th
                scope="col"
                className="border-b border-border-hairline px-3 py-3 text-right font-medium whitespace-nowrap"
              >
                Judge Ops
              </th>
            </tr>
          </thead>

          <tbody>
            {showInitialSkeleton ? (
              <>
                <tr>
                  <td
                    colSpan={5}
                    className="border-b border-border-hairline px-4 py-3"
                  >
                    <Skeleton className="h-9 w-full rounded-[6px]" />
                  </td>
                </tr>
                <tr>
                  <td colSpan={5} className="px-4 py-3">
                    <Skeleton className="h-9 w-full rounded-[6px]" />
                  </td>
                </tr>
              </>
            ) : drops.length === 0 ? (
              <tr>
                <td
                  colSpan={5}
                  className="px-4 py-8 text-center text-[13px] text-text-secondary"
                >
                  No Atomic Drops recorded yet
                </td>
              </tr>
            ) : (
              drops.map((drop, index) => {
                const badge = getDropStatusBadge(drop.status);
                const showTimeoutButton = isDemoTimeoutRow(drop);
                const isSimulatingThisRow = activeSimulatingId === drop.drop_id;
                const buttonEnabled =
                  canTriggerDemoTimeout(drop, activeSimulatingId) &&
                  !telemetryStale &&
                  !isResetting;
                const rowLabelId = `${headingId}-${drop.drop_id}-label`;
                const isLast = index === drops.length - 1;
                const cellBorderClass = isLast
                  ? ""
                  : "border-b border-border-hairline";

                return (
                  <tr
                    key={drop.drop_id}
                    className="transition-colors motion-reduce:transition-none hover:bg-bg-surface"
                  >
                    <td
                      className={`${cellBorderClass} px-3 py-3 font-mono text-[12px] whitespace-nowrap text-text-primary`}
                    >
                      <span title={drop.drop_id}>
                        {formatShortTelemetryId(drop.drop_id)}
                      </span>
                      {drop.is_demo ? (
                        <span className="ml-2 inline-flex items-center rounded-[4px] border border-status-warning-border bg-accent-brass-subtle px-2 py-1 font-mono text-[12px] leading-none text-accent-brass">
                          Demo
                        </span>
                      ) : null}
                    </td>

                    <td className={`${cellBorderClass} px-3 py-3`}>
                      <div className="flex items-center gap-2">
                        <span className="inline-flex shrink-0 items-center rounded-[4px] border border-border-hairline bg-bg-surface px-2 py-1 font-mono text-[12px] leading-none text-text-secondary">
                          {drop.file_type.toUpperCase()}
                        </span>
                        <span
                          id={rowLabelId}
                          className="min-w-[112px] max-w-[168px] wrap-anywhere text-[13px] leading-[1.35] text-text-primary"
                        >
                          {drop.filename}
                        </span>
                      </div>
                    </td>

                    <td
                      className={`${cellBorderClass} px-3 py-3 font-mono text-[12px] whitespace-nowrap text-text-primary`}
                    >
                      {formatUdtValue(drop.net_udt_base)} +{" "}
                      {formatUdtValue(drop.fee_base)} UDT
                    </td>

                    <td
                      className={`${cellBorderClass} px-3 py-3 whitespace-nowrap`}
                    >
                      <span
                        className={`inline-flex items-center gap-2 rounded-[4px] px-2 py-1 font-mono text-[12px] font-medium leading-none ${STATUS_PILL_CLASSES[badge.tone]}`}
                      >
                        {renderStatusIcon(drop.status)}
                        <span>{badge.label}</span>
                      </span>
                    </td>

                    <td
                      className={`${cellBorderClass} px-3 py-3 text-right`}
                    >
                      {showTimeoutButton ? (
                        <DestructiveOutlineButton
                          data-testid={`demo-timeout-btn-${drop.drop_id}`}
                          aria-describedby={rowLabelId}
                          disabled={!buttonEnabled}
                          aria-busy={isSimulatingThisRow ? true : undefined}
                          onClick={() => onTriggerDemoTimeout(drop.drop_id)}
                          className="relative max-w-[172px] whitespace-normal text-center leading-[1.25] md:min-h-[36px] md:px-3 md:py-2 md:text-[12px]"
                        >
                          {isSimulatingThisRow ? (
                            <>
                              <Loader2
                                size={14}
                                strokeWidth={1.5}
                                className="animate-spin motion-reduce:animate-none"
                                aria-hidden="true"
                              />
                              <span>Simulating timeout...</span>
                              <span className="sr-only">
                                {" "}
                                for {drop.filename} ({formatShortTelemetryId(drop.drop_id)})
                              </span>
                            </>
                          ) : (
                            <>
                              <span>Simulate Seller Timeout / Cancel Refund</span>
                              <span className="sr-only">
                                {" "}
                                for {drop.filename} ({formatShortTelemetryId(drop.drop_id)})
                              </span>
                            </>
                          )}
                        </DestructiveOutlineButton>
                      ) : (
                        <span
                          className={`font-mono text-[12px] ${
                            drop.status === "Cancelled"
                              ? "text-status-positive"
                              : "text-text-muted"
                          }`}
                        >
                          {getDashboardNonActionLabel(drop, false)}
                        </span>
                      )}
                    </td>
                  </tr>
                );
              })
            )}
          </tbody>
        </table>
      </div>
    </section>
  );
}
