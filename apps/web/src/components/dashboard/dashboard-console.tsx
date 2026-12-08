"use client";

import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { RefreshCw } from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import { SecondaryButton, StatusBanner } from "@/components/ui/primitives";
import {
  fetchDashboardTelemetry,
  KagiDropApiError,
  resetDemoChannels,
  triggerDemoTimeout,
  type TelemetrySnapshotDto,
} from "@/lib/api-client";
import {
  formatRebalancerStatusLabel,
  formatShortTelemetryId,
  formatUdtAmount,
  formatUtcTimeOfDay,
  getDashboardPollDelayMs,
  projectDashboardTopology,
} from "@/lib/dashboard-telemetry";
import { isAbortError } from "@/lib/seller-confirmation";
import { DropsTelemetryTable } from "./drops-telemetry-table";
import { KpiStatCards } from "./kpi-stat-cards";
import { RebalancerCard } from "./rebalancer-card";
import { TopologyStrip } from "./topology-strip";

const MAX_TIMEOUT_SIM_POLL_WINDOW_MS = 25_000;

function formatDashboardError(err: unknown, fallback: string): string {
  if (err instanceof KagiDropApiError) {
    return err.message;
  }
  if (isAbortError(err)) {
    return "Dashboard request timed out. Retry shortly.";
  }
  if (err instanceof Error && err.message.trim().length > 0) {
    return err.message;
  }
  return fallback;
}

/**
 * Interactive `/dashboard` telemetry and demo ops orchestrator:
 * - Polls `GET /api/dashboard/telemetry` (`<= 5s` steady cadence, `1.5s` during active timeout sim,
 *   honoring `Retry-After` on `429`/`503`).
 * - Enforces single in-flight poll with `AbortController` + request sequence guard, pauses while
 *   tab is hidden, and refreshes immediately on visibility restoration.
 * - Keeps periodic sync timestamps strictly outside `aria-live`, invoking `useLiveAnnouncer()`
 *   solely on explicit user-initiated actions.
 */
export function DashboardConsole() {
  const { announce } = useLiveAnnouncer();

  const [snapshot, setSnapshot] = useState<TelemetrySnapshotDto | null>(null);
  const [loading, setLoading] = useState(true);
  const [telemetryStale, setTelemetryStale] = useState(false);
  const [pollError, setPollError] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [actionNotice, setActionNotice] = useState<string | null>(null);
  const [lastSyncedAtMs, setLastSyncedAtMs] = useState<number | null>(null);
  const [isTabHidden, setIsTabHidden] = useState(false);

  const [simulatingDropId, setSimulatingDropId] = useState<string | null>(null);
  const [pendingTimeoutDropId, setPendingTimeoutDropId] = useState<
    string | null
  >(null);
  const [isResetting, setIsResetting] = useState(false);

  const mountedRef = useRef(true);
  const pollSeqRef = useRef(0);
  const pollControllerRef = useRef<AbortController | null>(null);
  const pollInFlightRef = useRef(false);
  const pollTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const timeoutAbortRef = useRef<AbortController | null>(null);
  const resetAbortRef = useRef<AbortController | null>(null);
  const pendingTimeoutSimRef = useRef<{
    dropId: string;
    startedAtMs: number;
  } | null>(null);
  const simulatingRef = useRef<string | null>(null);
  const resettingRef = useRef(false);

  const clearPollTimer = useCallback(() => {
    if (pollTimerRef.current !== null) {
      clearTimeout(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  const runPoll = useCallback(
    async (
      reason: "mount" | "timer" | "visibility" | "manual" | "post-action"
    ) => {
      if (!mountedRef.current) {
        return;
      }
      if (reason === "timer" && pollInFlightRef.current) {
        return;
      }

      clearPollTimer();
      pollControllerRef.current?.abort();

      const controller = new AbortController();
      pollControllerRef.current = controller;
      pollInFlightRef.current = true;
      const seq = (pollSeqRef.current += 1);

      let hadError = false;
      let retryAfterSecs: number | undefined;

      try {
        const nextSnapshot = await fetchDashboardTelemetry({
          signal: controller.signal,
        });
        if (!mountedRef.current || seq !== pollSeqRef.current) {
          return;
        }

        const pendingSim = pendingTimeoutSimRef.current;
        if (pendingSim) {
          const trackedDrop = nextSnapshot.recent_drops.find(
            (d) => d.drop_id === pendingSim.dropId
          );
          const timedOutWait =
            Date.now() - pendingSim.startedAtMs > MAX_TIMEOUT_SIM_POLL_WINDOW_MS;
          if (
            timedOutWait ||
            !trackedDrop ||
            trackedDrop.status === "Cancelled" ||
            trackedDrop.status === "Settled" ||
            trackedDrop.status === "Expired"
          ) {
            pendingTimeoutSimRef.current = null;
            setPendingTimeoutDropId(null);
            const shortId = formatShortTelemetryId(pendingSim.dropId);
            if (trackedDrop?.status === "Cancelled") {
              const completeMsg = `Timeout simulation complete for ${shortId}. Cancelled and returned 100% of locked UDT to Buyer.`;
              setActionNotice(completeMsg);
              announce(completeMsg);
            } else if (
              trackedDrop?.status === "Settled" ||
              trackedDrop?.status === "Expired"
            ) {
              const terminalMsg = `Drop ${shortId} reached terminal status ${trackedDrop.status}.`;
              setActionNotice(terminalMsg);
              announce(terminalMsg);
            } else {
              setActionNotice(null);
            }
          }
        }

        setSnapshot(nextSnapshot);
        setLastSyncedAtMs(Date.now());
        setPollError(null);
        setTelemetryStale(false);
        setLoading(false);
      } catch (err) {
        if (
          !mountedRef.current ||
          seq !== pollSeqRef.current ||
          (isAbortError(err) && controller.signal.aborted)
        ) {
          return;
        }
        hadError = true;
        if (err instanceof KagiDropApiError) {
          retryAfterSecs = err.retryAfterSecs;
        }
        setPollError(
          formatDashboardError(
            err,
            "Unable to fetch live 3-node Fiber telemetry"
          )
        );
        setTelemetryStale(true);
        setLoading(false);
      } finally {
        if (pollControllerRef.current === controller) {
          pollControllerRef.current = null;
          pollInFlightRef.current = false;
        }

        if (
          mountedRef.current &&
          seq === pollSeqRef.current &&
          (typeof document === "undefined" ||
            document.visibilityState !== "hidden")
        ) {
          const delayMs = getDashboardPollDelayMs({
            hadError,
            retryAfterSecs,
            hasActiveTimeoutSim: pendingTimeoutSimRef.current !== null,
          });
          clearPollTimer();
          pollTimerRef.current = setTimeout(() => {
            void runPoll("timer");
          }, delayMs);
        }
      }
    },
    [announce, clearPollTimer]
  );

  useEffect(() => {
    mountedRef.current = true;
    pollInFlightRef.current = false;
    simulatingRef.current = null;
    resettingRef.current = false;
    pendingTimeoutSimRef.current = null;
    setSimulatingDropId(null);
    setPendingTimeoutDropId(null);
    setIsResetting(false);

    const handleVisibilityChange = () => {
      if (typeof document === "undefined" || !mountedRef.current) {
        return;
      }
      if (document.visibilityState === "hidden") {
        setIsTabHidden(true);
        clearPollTimer();
        return;
      }
      if (document.visibilityState === "visible") {
        setIsTabHidden(false);
        void runPoll("visibility");
      }
    };

    if (
      typeof document !== "undefined" &&
      document.visibilityState === "hidden"
    ) {
      setIsTabHidden(true);
    } else {
      void runPoll("mount");
    }

    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", handleVisibilityChange);
    }

    return () => {
      mountedRef.current = false;
      clearPollTimer();
      pollControllerRef.current?.abort();
      pollControllerRef.current = null;
      pollInFlightRef.current = false;
      timeoutAbortRef.current?.abort();
      timeoutAbortRef.current = null;
      resetAbortRef.current?.abort();
      resetAbortRef.current = null;
      simulatingRef.current = null;
      resettingRef.current = false;
      pendingTimeoutSimRef.current = null;
      if (typeof document !== "undefined") {
        document.removeEventListener(
          "visibilitychange",
          handleVisibilityChange
        );
      }
    };
  }, [clearPollTimer, runPoll]);

  const handleTriggerDemoTimeout = useCallback(
    async (dropId: string) => {
      if (
        simulatingRef.current !== null ||
        pendingTimeoutSimRef.current !== null ||
        resettingRef.current
      ) {
        return;
      }
      simulatingRef.current = dropId;
      setSimulatingDropId(dropId);
      setActionError(null);
      setActionNotice(null);

      const controller = new AbortController();
      timeoutAbortRef.current = controller;

      try {
        await triggerDemoTimeout({ dropId, signal: controller.signal });
        if (!mountedRef.current) {
          return;
        }
        pendingTimeoutSimRef.current = {
          dropId,
          startedAtMs: Date.now(),
        };
        setPendingTimeoutDropId(dropId);
        const shortId = formatShortTelemetryId(dropId);
        const msg = `Timeout simulation started for ${shortId}. Locking demo payment before cancel_invoice auto-refund.`;
        setActionNotice(msg);
        announce(msg);
        await runPoll("post-action");
      } catch (err) {
        if (
          !mountedRef.current ||
          (isAbortError(err) && controller.signal.aborted)
        ) {
          return;
        }
        setActionError(
          formatDashboardError(
            err,
            "Unable to trigger Seller timeout simulation"
          )
        );
        if (err instanceof KagiDropApiError && err.status === 409) {
          await runPoll("post-action");
        }
      } finally {
        if (timeoutAbortRef.current === controller) {
          timeoutAbortRef.current = null;
          simulatingRef.current = null;
        }
        if (mountedRef.current) {
          setSimulatingDropId(null);
        }
      }
    },
    [announce, runPoll]
  );

  const handleResetChannels = useCallback(async () => {
    if (
      resettingRef.current ||
      simulatingRef.current !== null ||
      pendingTimeoutSimRef.current !== null
    ) {
      return;
    }
    resettingRef.current = true;
    setIsResetting(true);
    setActionError(null);
    setActionNotice(null);

    const controller = new AbortController();
    resetAbortRef.current = controller;

    try {
      const result = await resetDemoChannels({ signal: controller.signal });
      if (!mountedRef.current) {
        return;
      }
      const formattedStatus = formatRebalancerStatusLabel(
        result.rebalancer_status
      );
      const msg =
        result.rebalanced_base === "0"
          ? `Channel reset check complete (${formattedStatus}). Buyer outbound liquidity is already at or above target.`
          : `Channels reset: rebalanced +${formatUdtAmount(
              result.rebalanced_base
            )} to Buyer (${formattedStatus})`;
      setActionNotice(msg);
      announce(msg);
      await runPoll("post-action");
    } catch (err) {
      if (
        !mountedRef.current ||
        (isAbortError(err) && controller.signal.aborted)
      ) {
        return;
      }
      setActionError(
        formatDashboardError(err, "Unable to reset demo channels right now")
      );
    } finally {
      if (resetAbortRef.current === controller) {
        resetAbortRef.current = null;
        resettingRef.current = false;
      }
      if (mountedRef.current) {
        setIsResetting(false);
      }
    }
  }, [announce, runPoll]);

  const projectedNodes = useMemo(
    () =>
      projectDashboardTopology(
        snapshot?.nodes ?? [],
        snapshot?.channels ?? [],
        { stale: telemetryStale || snapshot === null }
      ),
    [snapshot, telemetryStale]
  );

  const syncLabel = isTabHidden
    ? "Refreshes ≤ 5s · Paused while tab hidden"
    : lastSyncedAtMs !== null
      ? `Refreshes ≤ 5s · Last synced ${formatUtcTimeOfDay(lastSyncedAtMs)}`
      : loading
        ? "Refreshes ≤ 5s · Syncing live nodes"
        : "Refreshes ≤ 5s · Sync unavailable";

  const hasAlert = pollError !== null || actionError !== null;
  const activeSimulatingId = simulatingDropId ?? pendingTimeoutDropId;

  return (
    <div className="mt-6 flex flex-col gap-6">
      <div className="flex flex-wrap items-center justify-between gap-2 text-[12px] leading-[1.35] text-text-secondary">
        <span className="font-mono">{syncLabel}</span>
        <span className="font-mono text-text-muted">
          Buyer threshold {snapshot?.threshold_percent ?? 25}% · Target{" "}
          {snapshot?.target_percent ?? 60}%
        </span>
      </div>

      {hasAlert ? (
        <StatusBanner
          variant="destructive"
          role="alert"
          title={
            pollError && actionError
              ? "Telemetry and operation errors"
              : pollError
                ? "Live telemetry refresh failed"
                : "Dashboard operation failed"
          }
        >
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <div className="space-y-1 text-[13px] leading-[1.45] text-status-destructive-ink">
              {pollError ? <p>{pollError}</p> : null}
              {actionError ? <p>{actionError}</p> : null}
            </div>
            <div className="flex shrink-0 flex-wrap items-center gap-2">
              {pollError ? (
                <SecondaryButton
                  data-testid="retry-telemetry-btn"
                  onClick={() => void runPoll("manual")}
                  className="bg-bg-deep"
                >
                  <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                  <span>Retry telemetry</span>
                </SecondaryButton>
              ) : null}
              {actionError ? (
                <SecondaryButton
                  onClick={() => setActionError(null)}
                  className="bg-bg-deep"
                >
                  <span>Dismiss</span>
                </SecondaryButton>
              ) : null}
            </div>
          </div>
        </StatusBanner>
      ) : null}

      {!hasAlert && actionNotice ? (
        <StatusBanner
          variant="positive"
          role="status"
          aria-live="off"
          data-testid="dashboard-action-banner"
          title="Operation status"
        >
          <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
            <p className="text-[13px] leading-[1.45] text-text-primary">
              {actionNotice}
            </p>
            <SecondaryButton
              onClick={() => setActionNotice(null)}
              className="shrink-0"
            >
              <span>Dismiss</span>
            </SecondaryButton>
          </div>
        </StatusBanner>
      ) : null}

      <TopologyStrip
        nodes={projectedNodes}
        loading={loading}
        telemetryStale={telemetryStale}
      />

      <KpiStatCards
        kpis={snapshot?.kpis ?? null}
        loading={loading}
        telemetryStale={telemetryStale}
      />

      <div className="grid grid-cols-1 gap-6 xl:grid-cols-[minmax(0,1fr)_360px] xl:items-start">
        <DropsTelemetryTable
          drops={snapshot?.recent_drops ?? []}
          loading={loading}
          telemetryStale={telemetryStale}
          activeSimulatingId={activeSimulatingId}
          isResetting={isResetting}
          onTriggerDemoTimeout={(dropId) =>
            void handleTriggerDemoTimeout(dropId)
          }
        />

        <RebalancerCard
          snapshot={snapshot}
          loading={loading}
          telemetryStale={telemetryStale}
          isResetting={isResetting}
          isSimulatingTimeout={activeSimulatingId !== null}
          onResetChannels={() => void handleResetChannels()}
        />
      </div>
    </div>
  );
}
