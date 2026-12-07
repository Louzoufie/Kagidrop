"use client";

import {
  Ban,
  Check,
  Copy,
  ExternalLink,
  RefreshCw,
  RotateCcw,
} from "lucide-react";
import {
  DestructiveOutlineButton,
  PrimaryButton,
  SECONDARY_BUTTON_CLASSES,
  SecondaryButton,
  StatusBanner,
} from "@/components/ui/primitives";
import { formatExpiryCountdown } from "@/lib/expiry";
import { formatUdtTwoDecimals } from "@/lib/pricing";
import {
  getSellerHeaderTitle,
  resolveSellerStepState,
} from "@/lib/seller-confirmation";
import { type SellerDropSessionRecord } from "@/lib/seller-session";
import { BlenderStateVignette } from "./blender-assets";
import { useSellerConfirmationSession } from "./use-seller-confirmation-session";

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
  const {
    nowSec,
    copied,
    copyError,
    activeAction,
    actionBusy,
    actionError,
    sseDisconnected,
    shouldStream,
    notFoundNotice,
    wasHeld,
    deliveryLink,
    previewLink,
    hasSellerToken,
    canCancel,
    canReissue,
    showReissueAction,
    isTerminalClosed,
    cancelNoticeText,
    handleCopyDeliveryLink,
    handleCancelDrop,
    handleReissueInvoice,
  } = useSellerConfirmationSession({
    record,
    canReissueEnabled,
    onRecordUpdated,
  });

  const netUdtFormatted = formatUdtTwoDecimals(BigInt(record.net_udt_base));

  return (
    <div className="grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
      {/* Left Column: Delivery Link & Actions */}
      <div className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
        <div className="min-w-0 space-y-1">
          <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
            {getSellerHeaderTitle(record.status)}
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
            aria-busy={activeAction === "cancel" ? "true" : undefined}
            aria-describedby={
              cancelNoticeText ? "seller-cancel-notice" : undefined
            }
            onClick={handleCancelDrop}
            className="w-full sm:w-auto"
          >
            <Ban size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>
              {activeAction === "cancel" ? "Cancelling drop..." : "Cancel Drop"}
            </span>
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
            className="flex flex-col gap-3 rounded-[8px] border border-border-hairline bg-bg-surface px-4 py-3 sm:flex-row sm:items-center sm:justify-between"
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
                aria-busy={activeAction === "reissue" ? "true" : undefined}
                onClick={handleReissueInvoice}
                className="w-full shrink-0 sm:w-auto"
              >
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>
                  {activeAction === "reissue"
                    ? "Regenerating Hold Invoice..."
                    : "Regenerate Hold Invoice"}
                </span>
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
              const state = resolveSellerStepState({
                status: record.status,
                stepStatus: step.status,
                wasHeld,
              });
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
