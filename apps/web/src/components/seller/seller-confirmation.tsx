"use client";

import { useEffect, useMemo, useRef, useState } from "react";
import {
  Ban,
  Check,
  Copy,
  ExternalLink,
  RefreshCw,
  RotateCcw,
} from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  DestructiveOutlineButton,
  PrimaryButton,
  SECONDARY_BUTTON_CLASSES,
  SecondaryButton,
  StatusBanner,
} from "@/components/ui/primitives";
import {
  cancelAtomicDrop,
  fetchDropStatus,
  reissueAtomicDrop,
  SellerApiError,
  type DropStatus,
} from "@/lib/api-client";
import { formatUdtTwoDecimals } from "@/lib/pricing";
import {
  buildDeliveryLink,
  isValidDropStatus,
  saveSellerDropSession,
  type SellerDropSessionRecord,
} from "@/lib/seller-session";
import { BlenderStateVignette } from "./blender-assets";

export interface SellerConfirmationProps {
  record: SellerDropSessionRecord;
  canReissueEnabled: boolean;
  onRecordUpdated: (nextRecord: SellerDropSessionRecord) => void;
  onRecreateDrop: () => void;
}

const SELLER_STEPS: ReadonlyArray<{
  status: "Pending" | "Held" | "Settled";
  label: string;
  detail: string;
}> = [
  { status: "Pending", label: "Pending", detail: "Invoice issued" },
  { status: "Held", label: "Held", detail: "TLC locked" },
  { status: "Settled", label: "Settled", detail: "Net UDT claimed" },
];

function formatExpiryLabel(
  status: DropStatus,
  expiresAtUnix: number,
  nowSec: number
): string {
  if (status === "Settled") return "Settled";
  if (status === "Cancelled") return "Cancelled";
  if (status === "Expired") return "Expired";
  if (!Number.isFinite(expiresAtUnix)) return "24h window";

  const deltaSecs = Math.max(0, expiresAtUnix - nowSec);
  if (deltaSecs === 0) {
    return "Expiring soon";
  }
  const hours = Math.floor(deltaSecs / 3600);
  const mins = Math.floor((deltaSecs % 3600) / 60);
  return `Expires ${hours}h ${mins}m`;
}

function getHeaderTitle(status: DropStatus): string {
  if (status === "Settled") return "Atomic Drop settled";
  if (status === "Cancelled") return "Atomic Drop cancelled";
  if (status === "Expired") return "Hold Invoice expired";
  if (status === "Held") return "Payment locked in flight";
  return "Atomic Drop ready to share";
}

/**
 * Confirmation view displaying `#s` zero-knowledge banner, shareable `/d/[id]#s=...` link,
 * `sessionStorage`-backed Seller Cancel / Reissue controls, and live SSE `SellerStatusRail`.
 */
export function SellerConfirmation({
  record,
  canReissueEnabled,
  onRecordUpdated,
  onRecreateDrop,
}: SellerConfirmationProps) {
  const { announce } = useLiveAnnouncer();
  const [origin, setOrigin] = useState("");
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));
  const [copied, setCopied] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [sseDisconnected, setSseDisconnected] = useState(false);
  const [lastHeldDropId, setLastHeldDropId] = useState<string | null>(
    record.status === "Held" || record.status === "Settled"
      ? record.drop_id
      : null
  );

  const mountedRef = useRef(true);
  const latestRecordRef = useRef(record);
  latestRecordRef.current = record;

  useEffect(() => {
    if (record.status === "Held" || record.status === "Settled") {
      setLastHeldDropId(record.drop_id);
    } else if (record.status === "Pending") {
      setLastHeldDropId((prev) => (prev === record.drop_id ? null : prev));
    }
  }, [record.drop_id, record.status]);

  const wasHeld =
    record.status === "Held" ||
    record.status === "Settled" ||
    lastHeldDropId === record.drop_id;

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  useEffect(() => {
    if (typeof window !== "undefined" && window.location?.origin) {
      setOrigin(window.location.origin);
    }
  }, []);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 2500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  const shouldStream = record.status === "Pending" || record.status === "Held";

  useEffect(() => {
    if (!shouldStream) {
      setSseDisconnected(false);
      return;
    }
    setNowSec(Math.floor(Date.now() / 1000));
    const timer = window.setInterval(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, 30_000);
    return () => window.clearInterval(timer);
  }, [shouldStream]);

  // Resilient SSE subscription wired to Story 3.1 `GET /api/drops/:id/events`.
  // Does not tear down on Pending -> Held transitions and keeps bounded exponential backoff.
  useEffect(() => {
    if (
      typeof window === "undefined" ||
      typeof EventSource === "undefined" ||
      !shouldStream
    ) {
      setSseDisconnected(false);
      return;
    }

    let closed = false;
    let source: EventSource | null = null;
    let retryTimer: number | null = null;
    let pollAbort: AbortController | null = null;
    let attempts = 0;

    const scheduleReconnect = () => {
      if (closed) return;
      attempts += 1;
      if (attempts >= 2) {
        setSseDisconnected(true);
      }
      const backoffMs = Math.min(15_000, 1000 * 2 ** Math.min(attempts, 4));
      retryTimer = window.setTimeout(connect, backoffMs);
    };

    const reconcileOnStreamError = async () => {
      pollAbort?.abort();
      const controller = new AbortController();
      pollAbort = controller;

      try {
        const res = await fetchDropStatus({
          dropId: record.drop_id,
          signal: controller.signal,
        });
        if (closed || controller.signal.aborted) return;

        const current = latestRecordRef.current;
        if (res.status !== current.status) {
          const updated: SellerDropSessionRecord = {
            ...current,
            status: res.status,
          };
          saveSellerDropSession(updated);
          onRecordUpdated(updated);
          announce(`Atomic Drop status updated to ${res.status}`);
        }

        if (
          res.status === "Settled" ||
          res.status === "Cancelled" ||
          res.status === "Expired"
        ) {
          closed = true;
          setSseDisconnected(false);
          return;
        }
        scheduleReconnect();
      } catch (err) {
        if (closed || controller.signal.aborted) return;
        if (err instanceof SellerApiError && err.status === 404) {
          closed = true;
          setSseDisconnected(false);
          return;
        }
        scheduleReconnect();
      }
    };

    const connect = () => {
      if (closed) return;
      source = new EventSource(
        `/api/drops/${encodeURIComponent(record.drop_id)}/events`
      );

      source.onopen = () => {
        attempts = 0;
        if (!closed) {
          setSseDisconnected(false);
        }
      };

      source.addEventListener("status", (event) => {
        attempts = 0;
        setSseDisconnected(false);
        try {
          const payload = JSON.parse((event as MessageEvent).data) as {
            status?: unknown;
          };
          const current = latestRecordRef.current;
          if (
            isValidDropStatus(payload.status) &&
            payload.status !== current.status
          ) {
            const updated: SellerDropSessionRecord = {
              ...current,
              status: payload.status,
            };
            saveSellerDropSession(updated);
            onRecordUpdated(updated);
            announce(`Atomic Drop status updated to ${payload.status}`);
          }
        } catch {
          // Ignore malformed SSE payload frames.
        }
      });

      source.onerror = () => {
        source?.close();
        source = null;
        if (closed) return;
        void reconcileOnStreamError();
      };
    };

    connect();

    return () => {
      closed = true;
      pollAbort?.abort();
      pollAbort = null;
      if (retryTimer !== null) {
        window.clearTimeout(retryTimer);
      }
      source?.close();
    };
  }, [record.drop_id, shouldStream, onRecordUpdated, announce]);

  const deliveryLink = useMemo(
    () => buildDeliveryLink(origin, record.drop_id, record.salt_b64url),
    [origin, record.drop_id, record.salt_b64url]
  );

  const previewLink = useMemo(
    () => buildDeliveryLink("", record.drop_id, record.salt_b64url),
    [record.drop_id, record.salt_b64url]
  );

  const hasSellerToken = record.seller_token.trim().length > 0;
  const canCancel = record.status === "Pending" && hasSellerToken && !actionBusy;
  const netUdtFormatted = formatUdtTwoDecimals(BigInt(record.net_udt_base));
  const isTerminalClosed =
    record.status === "Cancelled" || record.status === "Expired";

  async function handleCopyDeliveryLink() {
    const urlToCopy =
      origin || typeof window === "undefined"
        ? deliveryLink.fullUrl
        : buildDeliveryLink(
            window.location.origin,
            record.drop_id,
            record.salt_b64url
          ).fullUrl;

    try {
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(urlToCopy);
        setActionError(null);
        setCopied(true);
        announce("Copied delivery link");
        return;
      }
    } catch {
      // Fall back to temporary textarea copy below when async Clipboard API is unavailable/denied.
    }

    if (typeof document !== "undefined") {
      const textarea = document.createElement("textarea");
      textarea.value = urlToCopy;
      textarea.setAttribute("readonly", "");
      textarea.style.position = "fixed";
      textarea.style.left = "-9999px";
      textarea.style.opacity = "0";
      document.body.appendChild(textarea);
      textarea.select();
      textarea.setSelectionRange(0, urlToCopy.length);
      try {
        if (document.execCommand("copy")) {
          setActionError(null);
          setCopied(true);
          announce("Copied delivery link");
          return;
        }
      } catch {
        // Ignore execCommand failure and fall through to manual copy guidance.
      } finally {
        document.body.removeChild(textarea);
      }
    }

    setActionError(
      "Browser clipboard permission was denied. Copy the link text manually from the box above."
    );
  }

  async function handleCancelDrop() {
    if (!canCancel) return;
    const targetDropId = record.drop_id;
    setActionBusy(true);
    setActionError(null);
    try {
      const res = await cancelAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
      });
      if (!mountedRef.current || latestRecordRef.current.drop_id !== targetDropId) {
        return;
      }
      const nextStatus = isValidDropStatus(res.status) ? res.status : "Cancelled";
      const updated: SellerDropSessionRecord = {
        ...latestRecordRef.current,
        status: nextStatus,
      };
      saveSellerDropSession(updated);
      onRecordUpdated(updated);
      announce("Atomic Drop cancelled");
    } catch (err) {
      if (!mountedRef.current || latestRecordRef.current.drop_id !== targetDropId) {
        return;
      }
      if (err instanceof SellerApiError) {
        if (err.status === 409) {
          setActionError(
            "Drop state changed before cancel could run. Check the live status rail."
          );
        } else {
          setActionError(err.message);
        }
      } else {
        setActionError("Unable to cancel Atomic Drop right now");
      }
    } finally {
      if (mountedRef.current) {
        setActionBusy(false);
      }
    }
  }

  async function handleReissueInvoice() {
    if (!hasSellerToken || actionBusy) return;
    const targetDropId = record.drop_id;
    setActionBusy(true);
    setActionError(null);
    try {
      const res = await reissueAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
      });
      if (!mountedRef.current || latestRecordRef.current.drop_id !== targetDropId) {
        return;
      }
      const updated: SellerDropSessionRecord = {
        ...latestRecordRef.current,
        hold_invoice: res.hold_invoice,
        expires_at: res.expires_at,
        manifest: res.manifest,
        status: "Pending",
      };
      saveSellerDropSession(updated);
      onRecordUpdated(updated);
      announce("Hold Invoice regenerated");
    } catch (err) {
      if (!mountedRef.current || latestRecordRef.current.drop_id !== targetDropId) {
        return;
      }
      if (err instanceof SellerApiError) {
        setActionError(err.message);
      } else {
        setActionError("Unable to regenerate Hold Invoice right now");
      }
    } finally {
      if (mountedRef.current) {
        setActionBusy(false);
      }
    }
  }

  function resolveStepState(
    stepStatus: "Pending" | "Held" | "Settled"
  ): "done" | "active" | "closed" | "waiting" {
    if (record.status === "Settled") {
      return "done";
    }
    if (record.status === "Cancelled" || record.status === "Expired") {
      if (wasHeld) {
        if (stepStatus === "Pending") return "done";
        if (stepStatus === "Held") return "closed";
        return "waiting";
      }
      return stepStatus === "Pending" ? "closed" : "waiting";
    }
    if (record.status === "Held") {
      if (stepStatus === "Pending") return "done";
      if (stepStatus === "Held") return "active";
      return "waiting";
    }
    return stepStatus === "Pending" ? "active" : "waiting";
  }

  return (
    <div className="grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
      {/* Left Column: Delivery Link & Actions */}
      <div className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
        <div className="min-w-0 space-y-1">
          <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
            {getHeaderTitle(record.status)}
          </h2>
          <p className="break-words font-mono text-[13px] text-text-secondary">
            {record.drop_id} · {record.manifest.filename} · {netUdtFormatted} UDT net
          </p>
        </div>

        <StatusBanner
          variant="warning"
          role="status"
          data-testid="zero-knowledge-banner"
          title="Zero-knowledge salt warning"
        >
          <p className="text-[13px] leading-[1.45] text-text-primary">
            KagiDrop never stores <span className="font-mono">#s</span> on the server. Copy the full link before closing this tab.
          </p>
        </StatusBanner>

        <div
          data-testid="delivery-link-box"
          className="flex flex-col gap-2 rounded-[8px] border border-border-strong bg-bg-deep px-4 py-3"
        >
          <div className="flex items-center justify-between gap-2 text-[12px] text-text-muted">
            <span>Zero-knowledge delivery link</span>
            <span className="font-mono">One-time link</span>
          </div>
          <p className="min-w-0 break-all font-mono text-[13px] leading-[1.45] text-text-primary">
            <span>{deliveryLink.basePath}</span>
            <span className="font-medium text-accent-brass">
              {deliveryLink.fragment}
            </span>
          </p>
        </div>

        {actionError ? (
          <StatusBanner variant="destructive" role="alert">
            <p className="text-[13px]">{actionError}</p>
          </StatusBanner>
        ) : null}

        <div className="flex flex-wrap items-center gap-3">
          <PrimaryButton
            data-testid="copy-delivery-link-btn"
            disabled={isTerminalClosed}
            onClick={handleCopyDeliveryLink}
            className="w-full sm:w-auto sm:flex-1"
          >
            {copied ? (
              <>
                <Check size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Copied delivery link</span>
              </>
            ) : (
              <>
                <Copy size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Copy Delivery Link</span>
              </>
            )}
          </PrimaryButton>

          <a
            data-testid="open-buyer-preview-link"
            href={previewLink.fullUrl}
            target="_blank"
            rel="noopener noreferrer"
            className={`${SECONDARY_BUTTON_CLASSES} w-full sm:w-auto`}
          >
            <ExternalLink size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Open Buyer Preview</span>
          </a>

          <DestructiveOutlineButton
            data-testid="cancel-drop-btn"
            disabled={!canCancel}
            onClick={handleCancelDrop}
            className="w-full sm:w-auto"
          >
            <Ban size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Cancel Drop</span>
          </DestructiveOutlineButton>
        </div>

        {!hasSellerToken ? (
          <p className="text-[12px] text-text-muted">
            Cancel requires the original Seller browser session
          </p>
        ) : record.status === "Held" ? (
          <p className="text-[12px] text-text-muted">
            Cancel is locked while Buyer TLC settlement is in flight
          </p>
        ) : null}

        {record.status === "Expired" ? (
          <div
            data-testid="expired-fallback-strip"
            className="flex flex-col gap-3 rounded-[8px] border border-dashed border-border-strong bg-bg-surface px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
          >
            <div className="space-y-1">
              <p className="text-[13px] font-medium text-text-primary">
                Hold Invoice expired
              </p>
              <p className="text-[12px] text-text-secondary">
                {canReissueEnabled && hasSellerToken
                  ? "Generate a fresh 24-hour Hold Invoice for this encrypted package."
                  : "Re-upload your deliverable to generate a fresh Atomic Drop."}
              </p>
            </div>
            {canReissueEnabled && hasSellerToken ? (
              <SecondaryButton
                data-testid="reissue-invoice-btn"
                disabled={actionBusy}
                onClick={handleReissueInvoice}
              >
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Regenerate Hold Invoice</span>
              </SecondaryButton>
            ) : (
              <SecondaryButton
                data-testid="recreate-drop-btn"
                disabled={actionBusy}
                onClick={onRecreateDrop}
              >
                <RotateCcw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Recreate Drop (re-upload)</span>
              </SecondaryButton>
            )}
          </div>
        ) : null}

        <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-hairline pt-4">
          <span className="text-[12px] text-text-muted">
            Package another milestone deliverable
          </span>
          <SecondaryButton disabled={actionBusy} onClick={onRecreateDrop}>
            <RotateCcw size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Create another drop</span>
          </SecondaryButton>
        </div>
      </div>

      {/* Right Column: State Vignette & Live SSE Rail */}
      <aside
        aria-label="Live Seller drop status"
        className="flex flex-col gap-5 bg-bg-deep p-5 sm:p-6"
      >
        <BlenderStateVignette status={record.status} />

        <div className="flex flex-col gap-3">
          <div className="flex items-center justify-between gap-2 text-[13px] font-medium text-text-primary">
            <span>Live drop status</span>
            <span className="font-mono text-[12px] font-normal text-text-muted">
              {formatExpiryLabel(record.status, record.expires_at, nowSec)}
            </span>
          </div>

          {record.status === "Cancelled" ? (
            <StatusBanner variant="destructive" role="alert">
              <p className="text-[13px]">
                Drop cancelled. Hold Invoice closed cleanly with 0 UDT settled
              </p>
            </StatusBanner>
          ) : null}

          {record.status === "Expired" ? (
            <StatusBanner variant="warning" role="status">
              <p className="text-[13px]">
                Hold Invoice expired before settlement
              </p>
            </StatusBanner>
          ) : null}

          <ol
            data-testid="seller-status-rail"
            className="grid grid-cols-1 gap-2 sm:grid-cols-3"
          >
            {SELLER_STEPS.map((step) => {
              const state = resolveStepState(step.status);
              const isCurrent = state === "active";
              const isDone = state === "done";
              const isClosed = state === "closed";

              const badgeText = isDone
                ? "Done"
                : isCurrent
                  ? "Active"
                  : isClosed
                    ? record.status
                    : "Waiting";

              const stepClasses = isDone
                ? "border-status-positive text-text-primary"
                : isCurrent
                  ? "border-accent-brass text-text-primary"
                  : isClosed
                    ? "border-border-strong text-text-secondary"
                    : "border-border-hairline text-text-muted";

              const tagClasses = isDone
                ? "text-status-positive"
                : isCurrent
                  ? "text-accent-brass"
                  : "text-text-muted";

              return (
                <li
                  key={step.status}
                  aria-current={isCurrent || isClosed ? "step" : undefined}
                  className={`rounded-[8px] border bg-bg-surface px-3 py-3 text-[12px] ${stepClasses}`}
                >
                  <div className="flex items-center justify-between gap-2 font-medium">
                    <span>{step.label}</span>
                    <span className={`font-mono text-[12px] ${tagClasses}`}>
                      {badgeText}
                    </span>
                  </div>
                  <p className="mt-1 text-[12px] text-text-secondary">
                    {step.status === "Settled"
                      ? `${netUdtFormatted} UDT`
                      : step.detail}
                  </p>
                </li>
              );
            })}
          </ol>

          {sseDisconnected && shouldStream ? (
            <StatusBanner variant="warning" role="status">
              <p className="text-[12px]">
                Live stream paused — reconnecting...
              </p>
            </StatusBanner>
          ) : null}
        </div>

        <div className="flex flex-col gap-2 rounded-[8px] border border-border-hairline bg-bg-surface px-4 py-3 text-[12px]">
          <div className="flex items-center justify-between gap-2 text-text-secondary">
            <span>Seller Management Token</span>
            <span className="font-mono text-text-primary">
              {hasSellerToken ? "Stored in sessionStorage" : "Not present"}
            </span>
          </div>
          <div className="flex items-center justify-between gap-2 text-text-secondary">
            <span>Plaintext &amp; #s RAM wipe</span>
            <span className="font-mono text-status-positive">Zeroized</span>
          </div>
        </div>
      </aside>
    </div>
  );
}
