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
  fetchPublicDrop,
  KagiDropApiError,
  reissueAtomicDrop,
  type DropStatus,
} from "@/lib/api-client";
import { formatExpiryCountdown } from "@/lib/expiry";
import { formatUdtTwoDecimals } from "@/lib/pricing";
import {
  applyPublicDropToSellerSession,
  applyReissueToSellerSession,
  canSellerCancelDrop,
  canSellerReissueDrop,
  isAbortError,
  mapCancelDropError,
  mapReissueDropError,
} from "@/lib/seller-confirmation";
import {
  buildDeliveryLink,
  isValidDropStatus,
  saveSellerDropSession,
  type SellerDropSessionRecord,
} from "@/lib/seller-session";
import { subscribeDropEvents } from "@/lib/sse";
import { useClipboardFeedback } from "@/lib/use-clipboard-feedback";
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
  const { copied, copyError, copy, clearCopyError } = useClipboardFeedback();
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  const [sseDisconnected, setSseDisconnected] = useState(false);
  const [notFoundNotice, setNotFoundNotice] = useState(false);
  const [perDropCanReissue, setPerDropCanReissue] = useState<boolean | null>(
    null
  );
  const [expiredSyncing, setExpiredSyncing] = useState(
    record.status === "Expired"
  );
  const [lastHeldDropId, setLastHeldDropId] = useState<string | null>(
    record.status === "Held" || record.status === "Settled"
      ? record.drop_id
      : null
  );

  const mountedRef = useRef(true);
  const latestRecordRef = useRef(record);
  latestRecordRef.current = record;
  const actionAbortRef = useRef<AbortController | null>(null);

  const dropCanReissue =
    perDropCanReissue !== null ? perDropCanReissue : canReissueEnabled;

  useEffect(() => {
    setPerDropCanReissue(null);
    setActionBusy(false);
  }, [record.drop_id]);

  useEffect(() => {
    return () => {
      actionAbortRef.current?.abort();
      actionAbortRef.current = null;
    };
  }, [record.drop_id]);

  useEffect(() => {
    setNotFoundNotice(false);
    setActionError(null);
    clearCopyError();
    if (record.status === "Held" || record.status === "Settled") {
      setLastHeldDropId(record.drop_id);
    } else if (record.status === "Pending") {
      setLastHeldDropId((prev) => (prev === record.drop_id ? null : prev));
    }
  }, [record.drop_id, record.status, clearCopyError]);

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

  const shouldStream =
    !notFoundNotice &&
    (record.status === "Pending" || record.status === "Held");

  useEffect(() => {
    if (!shouldStream) {
      setSseDisconnected(false);
      return;
    }
    const currentSec = Math.floor(Date.now() / 1000);
    setNowSec(currentSec);
    if (
      !Number.isFinite(record.expires_at) ||
      currentSec >= record.expires_at
    ) {
      return;
    }
    const remainingMs = (record.expires_at - currentSec) * 1000;
    const delayMs =
      remainingMs <= 30_000 ? Math.max(250, remainingMs + 250) : 30_000;
    const timer = window.setTimeout(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, delayMs);
    return () => window.clearTimeout(timer);
  }, [shouldStream, record.expires_at, nowSec]);

  // Reconcile per-drop `can_reissue` and server state when `Expired` (initial mount or SSE transition),
  // because SSE terminal frames omit `can_reissue` and volatile RAM `K` may have been cleared on restart.
  useEffect(() => {
    if (record.status !== "Expired") {
      setPerDropCanReissue(null);
      setExpiredSyncing(false);
      return;
    }

    setExpiredSyncing(true);
    const controller = new AbortController();
    const targetDropId = record.drop_id;

    async function syncExpiredMetadata() {
      try {
        const dto = await fetchPublicDrop({
          dropId: targetDropId,
          signal: controller.signal,
          surface: "seller",
        });
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          latestRecordRef.current.drop_id !== targetDropId
        ) {
          return;
        }
        setPerDropCanReissue(dto.can_reissue);
        const current = latestRecordRef.current;
        if (
          dto.status !== current.status ||
          dto.hold_invoice !== current.hold_invoice ||
          dto.expires_at !== current.expires_at
        ) {
          const updated = applyPublicDropToSellerSession(current, dto);
          saveSellerDropSession(updated);
          onRecordUpdated(updated);
          if (dto.status !== current.status) {
            announce(`Atomic Drop status updated to ${dto.status}`);
          }
        }
      } catch (err) {
        if (
          !mountedRef.current ||
          controller.signal.aborted ||
          isAbortError(err) ||
          latestRecordRef.current.drop_id !== targetDropId
        ) {
          return;
        }
        if (err instanceof KagiDropApiError && err.status === 404) {
          setPerDropCanReissue(false);
          setNotFoundNotice(true);
          setActionError(null);
        }
      } finally {
        if (
          mountedRef.current &&
          !controller.signal.aborted &&
          latestRecordRef.current.drop_id === targetDropId
        ) {
          setExpiredSyncing(false);
        }
      }
    }

    void syncExpiredMetadata();

    return () => {
      controller.abort();
    };
  }, [record.drop_id, record.status, onRecordUpdated, announce]);

  // Resilient SSE subscription wired via shared `lib/sse.ts` (`GET /api/drops/:id/events`).
  // Does not tear down on Pending -> Held transitions and re-arms automatically on Expired -> Pending reissue.
  useEffect(() => {
    if (!shouldStream) {
      setSseDisconnected(false);
      return;
    }

    return subscribeDropEvents({
      dropId: record.drop_id,
      initialStatus: latestRecordRef.current.status,
      requireSettledPreimage: false,
      onStatus: ({ status: nextStatus, drop }) => {
        if (drop && typeof drop.can_reissue === "boolean") {
          setPerDropCanReissue(drop.can_reissue);
        }
        const current = latestRecordRef.current;
        if (nextStatus !== current.status) {
          setActionError(null);
          clearCopyError();
          const updated = drop
            ? applyPublicDropToSellerSession(current, drop)
            : {
                ...current,
                status: nextStatus,
              };
          saveSellerDropSession(updated);
          onRecordUpdated(updated);
          announce(`Atomic Drop status updated to ${nextStatus}`);
        }
      },
      onConnectionChange: ({ paused }) => {
        setSseDisconnected(paused);
      },
      onNotFound: () => {
        setSseDisconnected(false);
        setActionError(null);
        clearCopyError();
        setPerDropCanReissue(false);
        setNotFoundNotice(true);
      },
    });
  }, [record.drop_id, shouldStream, onRecordUpdated, announce, clearCopyError]);

  const deliveryLink = useMemo(
    () => buildDeliveryLink(origin, record.drop_id, record.salt_b64url),
    [origin, record.drop_id, record.salt_b64url]
  );

  const previewLink = useMemo(
    () => buildDeliveryLink("", record.drop_id, record.salt_b64url),
    [record.drop_id, record.salt_b64url]
  );

  const hasSellerToken = record.seller_token.trim().length > 0;
  const canCancel = canSellerCancelDrop({
    status: record.status,
    sellerToken: record.seller_token,
    actionBusy,
    notFoundNotice,
  });
  const canReissue = canSellerReissueDrop({
    status: record.status,
    sellerToken: record.seller_token,
    canReissue: dropCanReissue,
    actionBusy: actionBusy || expiredSyncing,
    notFoundNotice,
  });
  const showReissueAction =
    record.status === "Expired" && dropCanReissue && hasSellerToken;
  const netUdtFormatted = formatUdtTwoDecimals(BigInt(record.net_udt_base));
  const isTerminalClosed =
    notFoundNotice ||
    record.status === "Cancelled" ||
    record.status === "Expired";
  const cancelNoticeText = notFoundNotice
    ? null
    : record.status === "Held"
      ? "Cancel is locked while Buyer TLC settlement is in flight"
      : record.status === "Pending" && !hasSellerToken
        ? "Cancel requires the original Seller browser session"
        : null;

  async function handleCopyDeliveryLink() {
    if (isTerminalClosed) {
      return;
    }
    const urlToCopy =
      origin || typeof window === "undefined"
        ? deliveryLink.fullUrl
        : buildDeliveryLink(
            window.location.origin,
            record.drop_id,
            record.salt_b64url
          ).fullUrl;

    const didCopy = await copy(
      urlToCopy,
      "Browser clipboard permission was denied. Copy the link text manually from the box above."
    );
    if (didCopy) {
      setActionError(null);
      announce("Copied delivery link");
    }
  }

  async function handleCancelDrop() {
    if (!canCancel) return;
    const targetDropId = record.drop_id;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;

    setActionBusy(true);
    setActionError(null);
    try {
      const res = await cancelAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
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
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        isAbortError(err) ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }

      const outcome = mapCancelDropError(err);
      if (outcome.notFound) {
        setPerDropCanReissue(false);
        setNotFoundNotice(true);
        setActionError(null);
        return;
      }

      if (outcome.shouldReconcile) {
        try {
          const dto = await fetchPublicDrop({
            dropId: targetDropId,
            signal: controller.signal,
            surface: "seller",
          });
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            latestRecordRef.current.drop_id !== targetDropId
          ) {
            return;
          }
          setPerDropCanReissue(dto.can_reissue);
          const updated = applyPublicDropToSellerSession(
            latestRecordRef.current,
            dto
          );
          saveSellerDropSession(updated);
          onRecordUpdated(updated);
          if (dto.status !== "Pending") {
            setActionError(null);
            announce(`Atomic Drop status updated to ${dto.status}`);
            return;
          }
        } catch (syncErr) {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            isAbortError(syncErr) ||
            latestRecordRef.current.drop_id !== targetDropId
          ) {
            return;
          }
          if (syncErr instanceof KagiDropApiError && syncErr.status === 404) {
            setPerDropCanReissue(false);
            setNotFoundNotice(true);
            setActionError(null);
            return;
          }
        }
      }

      setActionError(outcome.message);
    } finally {
      if (actionAbortRef.current === controller) {
        actionAbortRef.current = null;
        if (mountedRef.current) {
          setActionBusy(false);
        }
      }
    }
  }

  async function handleReissueInvoice() {
    if (!canReissue) return;
    const targetDropId = record.drop_id;
    actionAbortRef.current?.abort();
    const controller = new AbortController();
    actionAbortRef.current = controller;

    setActionBusy(true);
    setActionError(null);
    try {
      const res = await reissueAtomicDrop({
        dropId: targetDropId,
        sellerToken: record.seller_token,
        signal: controller.signal,
      });
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }
      setPerDropCanReissue(null);
      const updated = applyReissueToSellerSession(latestRecordRef.current, res);
      saveSellerDropSession(updated);
      onRecordUpdated(updated);
      announce("Hold Invoice regenerated");
    } catch (err) {
      if (
        !mountedRef.current ||
        controller.signal.aborted ||
        isAbortError(err) ||
        latestRecordRef.current.drop_id !== targetDropId
      ) {
        return;
      }

      const outcome = mapReissueDropError(err);
      if (outcome.disableReissue) {
        setPerDropCanReissue(false);
      }
      if (outcome.notFound) {
        setNotFoundNotice(true);
        setActionError(null);
        return;
      }

      if (outcome.shouldReconcile) {
        try {
          const dto = await fetchPublicDrop({
            dropId: targetDropId,
            signal: controller.signal,
            surface: "seller",
          });
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            latestRecordRef.current.drop_id !== targetDropId
          ) {
            return;
          }
          setPerDropCanReissue(dto.can_reissue);
          const updated = applyPublicDropToSellerSession(
            latestRecordRef.current,
            dto
          );
          saveSellerDropSession(updated);
          onRecordUpdated(updated);
          if (dto.status !== "Expired") {
            setActionError(null);
            announce(`Atomic Drop status updated to ${dto.status}`);
            return;
          }
        } catch (syncErr) {
          if (
            !mountedRef.current ||
            controller.signal.aborted ||
            isAbortError(syncErr) ||
            latestRecordRef.current.drop_id !== targetDropId
          ) {
            return;
          }
          if (syncErr instanceof KagiDropApiError && syncErr.status === 404) {
            setPerDropCanReissue(false);
            setNotFoundNotice(true);
            setActionError(null);
            return;
          }
        }
      }

      setActionError(outcome.message);
    } finally {
      if (actionAbortRef.current === controller) {
        actionAbortRef.current = null;
        if (mountedRef.current) {
          setActionBusy(false);
        }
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
          <p className="wrap-anywhere font-mono text-[13px] text-text-secondary">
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

        {actionError ?? copyError ? (
          <StatusBanner variant="destructive" role="alert">
            <p className="text-[13px]">{actionError ?? copyError}</p>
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
            aria-describedby={cancelNoticeText ? "seller-cancel-notice" : undefined}
            onClick={handleCancelDrop}
            className="w-full sm:w-auto"
          >
            <Ban size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Cancel Drop</span>
          </DestructiveOutlineButton>
        </div>

        {cancelNoticeText ? (
          <p
            id="seller-cancel-notice"
            role="status"
            data-testid="seller-cancel-notice"
            className="text-[12px] text-text-muted"
          >
            {cancelNoticeText}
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
                {showReissueAction
                  ? "Generate a fresh 24-hour Hold Invoice for this encrypted package"
                  : "Re-upload your deliverable to generate a fresh Atomic Drop"}
              </p>
            </div>
            {showReissueAction ? (
              <SecondaryButton
                data-testid="reissue-invoice-btn"
                disabled={!canReissue}
                onClick={handleReissueInvoice}
                className="w-full shrink-0 sm:w-auto"
              >
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Regenerate Hold Invoice</span>
              </SecondaryButton>
            ) : (
              <SecondaryButton
                data-testid="recreate-drop-btn"
                disabled={actionBusy}
                onClick={onRecreateDrop}
                className="w-full shrink-0 sm:w-auto"
              >
                <RotateCcw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Recreate Drop (re-upload)</span>
              </SecondaryButton>
            )}
          </div>
        ) : null}

        {record.status !== "Expired" || showReissueAction ? (
          <div className="flex flex-wrap items-center justify-between gap-3 border-t border-border-hairline pt-4">
            <span className="text-[12px] text-text-muted">
              Package another milestone deliverable
            </span>
            <SecondaryButton
              disabled={actionBusy}
              onClick={onRecreateDrop}
              className="w-full sm:w-auto"
            >
              <RotateCcw size={16} strokeWidth={1.5} aria-hidden="true" />
              <span>Create another drop</span>
            </SecondaryButton>
          </div>
        ) : null}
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
              {formatExpiryCountdown(record.status, record.expires_at, nowSec)}
            </span>
          </div>

          {record.status === "Cancelled" ? (
            <StatusBanner variant="destructive" role="alert">
              <p className="text-[13px]">
                Drop cancelled. Hold Invoice closed cleanly with 0 UDT settled.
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

          {notFoundNotice ? (
            <StatusBanner variant="warning" role="status">
              <p className="text-[12px]">
                Drop metadata is no longer available on the server (expired retention TTL or purged)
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
