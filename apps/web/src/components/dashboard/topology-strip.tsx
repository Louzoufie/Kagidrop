"use client";

import { AlertTriangle, ArrowRight, CheckCircle2 } from "lucide-react";
import { Skeleton } from "@/components/ui/primitives";
import { SpotlightCard } from "@/components/ui/spotlight-card";
import {
  formatUdtAmount,
  formatUdtValue,
  type ProjectedNodeView,
} from "@/lib/dashboard-telemetry";

export interface TopologyStripProps {
  nodes: readonly ProjectedNodeView[];
  loading: boolean;
  telemetryStale: boolean;
}

function renderConnector(label: "TLC" | "HTLC") {
  return (
    <div
      aria-hidden="true"
      className="hidden flex-col items-center justify-center gap-1 text-text-muted lg:flex"
    >
      <ArrowRight size={18} strokeWidth={1.5} aria-hidden="true" />
      <span className="font-mono text-[12px] leading-none">{label}</span>
    </div>
  );
}

/**
 * Live 3-node private CKB devnet (fibt) Fiber topology strip (`Buyer fnn -> KagiDrop_LSP fnn -> Seller fnn`)
 * keyed strictly by `(node_name, channel_id)` with `role="progressbar"` tracks and `25%` Buyer tick.
 */
export function TopologyStrip({
  nodes,
  loading,
  telemetryStale,
}: TopologyStripProps) {
  return (
    <section
      aria-label="3-node private CKB devnet (fibt) Fiber topology"
      data-testid="topology-strip"
      className="grid grid-cols-1 gap-3 lg:grid-cols-[minmax(0,1fr)_48px_minmax(0,1.15fr)_48px_minmax(0,1fr)] lg:items-stretch"
    >
      {nodes.map((node, index) => {
        const showInitialSkeleton = loading && !telemetryStale;
        const clampedPercent =
          node.online && node.outboundPercent !== null
            ? Math.max(0, Math.min(100, node.outboundPercent))
            : 0;
        const fillColorClass =
          node.isLsp || (node.name === "Buyer" && clampedPercent < 25)
            ? "bg-accent-brass"
            : "bg-status-positive";

        return (
          <div key={node.name} className="contents">
            <SpotlightCard
              data-testid={node.testId}
              surfaceVariant="surface"
              borderVariant={node.isLsp ? "brass" : "hairline"}
              radiusClassName="rounded-[12px]"
              className="h-full p-4"
            >
              <div className="flex h-full flex-col gap-3">
                <div className="flex flex-wrap items-start justify-between gap-2">
                  <div className="min-w-0">
                    <h2 className="wrap-anywhere text-[14px] font-medium leading-[1.35] text-text-primary">
                      {node.displayName}
                    </h2>
                    <p className="text-[12px] leading-[1.35] text-text-secondary">
                      {node.roleSummary}
                    </p>
                  </div>

                  {showInitialSkeleton ? (
                    <Skeleton className="h-6 w-20 shrink-0 rounded-[4px]" />
                  ) : node.online ? (
                    <span className="inline-flex shrink-0 items-center gap-2 rounded-[4px] bg-status-positive-subtle px-2 py-1 font-mono text-[12px] font-medium leading-none text-status-positive">
                      <CheckCircle2
                        size={14}
                        strokeWidth={1.5}
                        aria-hidden="true"
                      />
                      <span>Online</span>
                    </span>
                  ) : (
                    <span className="inline-flex shrink-0 items-center gap-2 rounded-[4px] bg-status-destructive-subtle px-2 py-1 font-mono text-[12px] font-medium leading-none text-status-destructive-ink">
                      <AlertTriangle
                        size={14}
                        strokeWidth={1.5}
                        aria-hidden="true"
                      />
                      <span>Offline / Degraded</span>
                    </span>
                  )}
                </div>

                {showInitialSkeleton ? (
                  <Skeleton className="h-2 w-full rounded-[4px]" />
                ) : (
                  <div
                    role="progressbar"
                    aria-label={`${node.displayName} outbound UDT liquidity`}
                    aria-valuemin={0}
                    aria-valuemax={100}
                    aria-valuenow={
                      node.online && node.outboundPercent !== null
                        ? node.outboundPercent
                        : undefined
                    }
                    aria-valuetext={
                      node.online && node.outboundPercent !== null
                        ? `${node.outboundPercent}% outbound`
                        : "Offline / Degraded — live balance unavailable"
                    }
                    className="relative h-2 w-full overflow-hidden rounded-[4px] border border-border-strong bg-bg-deep"
                  >
                    {node.online && node.outboundPercent !== null ? (
                      <div
                        className={`h-full ${fillColorClass}`}
                        style={{ width: `${clampedPercent}%` }}
                      />
                    ) : null}
                    {node.name === "Buyer" ? (
                      <span
                        aria-hidden="true"
                        title="25% auto-rebalance threshold"
                        className="pointer-events-none absolute inset-y-0 left-[25%] w-[2px] bg-text-primary"
                      />
                    ) : null}
                  </div>
                )}

                {showInitialSkeleton ? (
                  <div className="space-y-2">
                    <Skeleton className="h-4 w-full rounded-[4px]" />
                    <Skeleton className="h-4 w-3/4 rounded-[4px]" />
                  </div>
                ) : node.online &&
                  node.localBalanceBase !== null &&
                  node.remoteBalanceBase !== null &&
                  node.capacityBase !== null ? (
                  <>
                    <div className="flex flex-wrap items-center justify-between gap-2 font-mono text-[12px] leading-[1.35]">
                      <span className="text-text-primary">
                        {node.outboundPercent}% outbound
                      </span>
                      <span className="text-text-secondary">
                        {node.name === "Buyer"
                          ? "25% threshold"
                          : `${node.channelCount ?? node.channels.length} ${
                              (node.channelCount ?? node.channels.length) === 1
                                ? "channel"
                                : "channels"
                            }`}
                      </span>
                    </div>

                    <dl className="flex flex-col gap-1 text-[12px] leading-[1.35]">
                      <div className="flex items-center justify-between gap-2">
                        <dt className="text-text-secondary">Outbound</dt>
                        <dd className="font-mono text-text-primary">
                          {formatUdtAmount(node.localBalanceBase)}
                        </dd>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <dt className="text-text-secondary">Inbound</dt>
                        <dd className="font-mono text-text-secondary">
                          {formatUdtAmount(node.remoteBalanceBase)}
                        </dd>
                      </div>
                      <div className="flex items-center justify-between gap-2">
                        <dt className="text-text-secondary">Capacity</dt>
                        <dd className="font-mono text-text-secondary">
                          {formatUdtAmount(node.capacityBase)}
                        </dd>
                      </div>
                    </dl>
                  </>
                ) : (
                  <div className="space-y-1">
                    <p className="text-[13px] font-medium leading-[1.4] text-status-destructive-ink">
                      Live balance unavailable
                    </p>
                    <p className="font-mono text-[12px] leading-[1.35] text-text-muted">
                      {node.name === "Buyer"
                        ? "25% threshold tracking paused until node reconnects"
                        : "Live RPC telemetry unavailable"}
                    </p>
                  </div>
                )}

                <div className="mt-auto border-t border-border-hairline pt-2">
                  {showInitialSkeleton ? (
                    <Skeleton className="h-5 w-full rounded-[4px]" />
                  ) : node.online ? (
                    node.channels.length > 0 ? (
                      <ul className="flex flex-col gap-2">
                        {node.channels.map((ch) => (
                          <li
                            key={ch.key}
                            className="flex flex-wrap items-center justify-between gap-2 font-mono text-[12px] leading-[1.35]"
                          >
                            <span
                              className="min-w-0 truncate text-text-secondary"
                              title={ch.channelId}
                            >
                              {ch.shortChannelId}
                            </span>
                            {ch.online &&
                            ch.localBalanceBase !== null &&
                            ch.capacityBase !== null ? (
                              <span className="shrink-0 text-text-primary">
                                {formatUdtValue(ch.localBalanceBase)} /{" "}
                                {formatUdtAmount(ch.capacityBase)}
                              </span>
                            ) : (
                              <span className="shrink-0 text-status-destructive-ink">
                                Live balance unavailable
                              </span>
                            )}
                          </li>
                        ))}
                      </ul>
                    ) : (
                      <p className="font-mono text-[12px] text-text-muted">
                        No active UDT channels
                      </p>
                    )
                  ) : node.channels.length > 0 ? (
                    <ul className="flex flex-col gap-2">
                      {node.channels.map((ch) => (
                        <li
                          key={ch.key}
                          className="flex flex-wrap items-center justify-between gap-2 font-mono text-[12px] leading-[1.35]"
                        >
                          <span
                            className="min-w-0 truncate text-text-secondary"
                            title={ch.channelId}
                          >
                            {ch.shortChannelId}
                          </span>
                          <span className="shrink-0 text-status-destructive-ink">
                            Offline / Degraded
                          </span>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <p className="font-mono text-[12px] text-text-muted">
                      Channel state: Offline / Degraded
                    </p>
                  )}
                </div>
              </div>
            </SpotlightCard>

            {index === 0 ? renderConnector("TLC") : null}
            {index === 1 ? renderConnector("HTLC") : null}
          </div>
        );
      })}
    </section>
  );
}
