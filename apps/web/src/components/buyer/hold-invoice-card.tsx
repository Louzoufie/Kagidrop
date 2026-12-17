"use client";

import { Check, Copy, Lock, ShieldAlert } from "lucide-react";
import { QRCodeSVG } from "qrcode.react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import {
  PrimaryButton,
  SecondaryButton,
  StatusBanner,
} from "@/components/ui/primitives";
import type { DropStatus } from "@/lib/api-client";
import { resolveHoldInvoiceControls } from "@/lib/buyer-vault-state";
import { formatExpiryCountdown } from "@/lib/expiry";
import { formatUdtTwoDecimals } from "@/lib/pricing";
import { useClipboardFeedback } from "@/lib/use-clipboard-feedback";

export interface HoldInvoiceCardProps {
  netUdtBase: string;
  feeBase: string;
  buyerTotalBase: string;
  holdInvoice: string;
  expiresAt: number;
  nowSec: number;
  status: DropStatus;
  manifestVerified: boolean;
  saltValid: boolean;
  isPaying?: boolean;
  onDemoPay: () => void;
  payError?: string | null;
  payNotice?: string | null;
}

export const formatBuyerExpiryLabel = formatExpiryCountdown;

function InvoiceNetworkNote({
  state,
}: {
  state: "pending" | "non-pending" | "closed";
}) {
  return (
    <p
      data-testid="invoice-network-note"
      className="text-[12px] leading-[1.45] text-text-muted"
    >
      Invoices use <code className="font-mono text-text-secondary">fibt</code>{" "}
      format on an isolated private CKB devnet (not public testnet or mainnet{" "}
      <code className="font-mono text-text-secondary">Fibb</code>). Public
      external wallets cannot pay this hosted devnet invoice;{" "}
      {state === "closed" ? (
        <>
          demo payments use{" "}
          <span className="font-medium text-text-secondary">
            Pay with Demo Buyer Wallet
          </span>{" "}
          while a drop is pending (QR and copy are disabled on closed drops).
        </>
      ) : state === "non-pending" ? (
        <>
          demo payments use{" "}
          <span className="font-medium text-text-secondary">
            Pay with Demo Buyer Wallet
          </span>{" "}
          while pending (QR and copy are for inspecting the live Fiber invoice
          or peering on a self-hosted devnet).
        </>
      ) : (
        <>
          use{" "}
          <span className="font-medium text-text-secondary">
            Pay with Demo Buyer Wallet
          </span>{" "}
          below (QR and copy are for inspecting the live Fiber invoice or
          peering on a self-hosted devnet).
        </>
      )}
    </p>
  );
}

/**
 * Buyer settlement panel displaying the 3-cell UDT breakdown, `80x80px` QR code
 * with `#EDEDED` quiet zone (`--color-text-primary` / `--color-bg-canvas`),
 * copyable `fibt1...` Hold Invoice, non-live countdown, and fail-closed Pay CTA.
 */
export function HoldInvoiceCard({
  netUdtBase,
  feeBase,
  buyerTotalBase,
  holdInvoice,
  expiresAt,
  nowSec,
  status,
  manifestVerified,
  saltValid,
  isPaying = false,
  onDemoPay,
  payError,
  payNotice,
}: HoldInvoiceCardProps) {
  const { announce } = useLiveAnnouncer();
  const { copied, copyError, copy, clearCopyError } = useClipboardFeedback();

  const netFormatted = formatUdtTwoDecimals(BigInt(netUdtBase));
  const feeFormatted = formatUdtTwoDecimals(BigInt(feeBase));
  const totalFormatted = formatUdtTwoDecimals(BigInt(buyerTotalBase));

  const {
    isClosedDrop,
    canPay,
    canCopyInvoice,
    showPayMessages,
    payCtaLabel,
  } = resolveHoldInvoiceControls({
    status,
    expiresAt,
    nowSec,
    manifestVerified,
    saltValid,
    isPaying,
  });
  const qrPayloadWithinLimit =
    new TextEncoder().encode(holdInvoice).length <= 2953;
  const expiryLabel = formatExpiryCountdown(status, expiresAt, nowSec);

  async function handleCopyInvoice() {
    if (!canCopyInvoice) {
      clearCopyError();
      return;
    }
    const didCopy = await copy(
      holdInvoice,
      "Clipboard permission was denied. Select and copy the Hold Invoice string manually."
    );
    if (didCopy) {
      announce("Copied Hold Invoice");
    }
  }

  return (
    <section
      data-testid="hold-invoice-card"
      aria-label="Hold Invoice and payment details"
      className="flex flex-col gap-4 rounded-[8px] border border-border-hairline bg-bg-surface p-4"
    >
      <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
        <div className="rounded-[8px] border border-border-hairline bg-bg-canvas px-3 py-2">
          <span className="block text-[12px] text-text-muted">
            Seller net (100%)
          </span>
          <strong className="mt-1 block font-mono text-[14px] font-medium text-text-primary">
            {netFormatted} UDT
          </strong>
        </div>

        <div className="rounded-[8px] border border-border-hairline bg-bg-canvas px-3 py-2">
          <span className="block text-[12px] text-text-muted">
            LSP fee (1.5%)
          </span>
          <strong className="mt-1 block font-mono text-[14px] font-medium text-text-secondary">
            + {feeFormatted} UDT
          </strong>
        </div>

        <div className="rounded-[8px] border border-border-hairline bg-bg-canvas px-3 py-2">
          <span className="block text-[12px] text-text-muted">Buyer total</span>
          <strong className="mt-1 block font-mono text-[14px] font-medium text-accent-brass">
            {totalFormatted} UDT
          </strong>
        </div>
      </div>

      {!manifestVerified ? (
        <div className="flex flex-col gap-3 rounded-[8px] border border-status-destructive bg-status-destructive-subtle p-4">
          <div className="flex items-start gap-2 text-[13px] text-status-destructive-ink">
            <ShieldAlert
              size={18}
              strokeWidth={1.5}
              className="mt-0.5 shrink-0 text-status-destructive"
              aria-hidden="true"
            />
            <p>
              Hold Invoice QR and invoice copy are blocked because Attestation Manifest verification failed
            </p>
          </div>
          <SecondaryButton data-testid="copy-invoice-btn" disabled>
            <Copy size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Copy Hold Invoice</span>
          </SecondaryButton>
        </div>
      ) : isClosedDrop ? (
        <div className="flex flex-col gap-3 rounded-[8px] border border-border-hairline bg-bg-canvas p-4">
          <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
            <span className="font-medium text-text-secondary">
              Fiber Hold Invoice (SHA-256 · 24h)
            </span>
            <span className="font-mono text-text-muted">{expiryLabel}</span>
          </div>
          <p className="text-[13px] leading-[1.45] text-text-secondary">
            Hold Invoice QR and copy action are disabled because this drop is{" "}
            {status === "Cancelled" ? "cancelled" : "expired"}
          </p>
          <InvoiceNetworkNote state="closed" />
          <SecondaryButton data-testid="copy-invoice-btn" disabled>
            <Copy size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Copy Hold Invoice</span>
          </SecondaryButton>
        </div>
      ) : (
        <div className="flex flex-col gap-3 rounded-[8px] border border-border-hairline bg-bg-canvas p-4 sm:flex-row sm:items-center">
          {qrPayloadWithinLimit ? (
            <div className="w-fit shrink-0 overflow-hidden rounded-[6px] border border-border-strong bg-text-primary">
              <QRCodeSVG
                data-testid="hold-invoice-qr"
                value={holdInvoice}
                size={80}
                marginSize={2}
                bgColor="var(--color-text-primary)"
                fgColor="var(--color-bg-canvas)"
                role="img"
                aria-label={`Fiber Hold Invoice QR code for ${totalFormatted} UDT`}
                className="block"
              />
            </div>
          ) : (
            <div
              data-testid="hold-invoice-qr"
              role="img"
              aria-label="Hold Invoice QR unavailable for oversized invoice string"
              className="flex h-[80px] w-[80px] shrink-0 items-center justify-center rounded-[6px] border border-border-strong bg-bg-deep p-2 text-center font-mono text-[12px] leading-[1.35] text-text-muted"
            >
              Invoice too long for QR
            </div>
          )}

          <div className="min-w-0 flex-1 space-y-2">
            <div className="flex flex-wrap items-center justify-between gap-2 text-[12px]">
              <span className="font-medium text-text-secondary">
                Fiber Hold Invoice (SHA-256 · 24h)
              </span>
              <span className="font-mono text-text-muted">{expiryLabel}</span>
            </div>

            <p
              className="truncate font-mono text-[12px] text-text-muted"
              title={holdInvoice}
            >
              {holdInvoice}
            </p>

            <InvoiceNetworkNote
              state={status === "Pending" ? "pending" : "non-pending"}
            />

            <SecondaryButton
              data-testid="copy-invoice-btn"
              onClick={handleCopyInvoice}
              className="w-full sm:w-auto"
            >
              {copied ? (
                <>
                  <Check size={16} strokeWidth={1.5} aria-hidden="true" />
                  <span>Copied Hold Invoice</span>
                </>
              ) : (
                <>
                  <Copy size={16} strokeWidth={1.5} aria-hidden="true" />
                  <span>Copy Hold Invoice</span>
                </>
              )}
            </SecondaryButton>
          </div>
        </div>
      )}

      {copyError && manifestVerified && !isClosedDrop ? (
        <div
          role="alert"
          className="space-y-2 rounded-[6px] border border-status-destructive bg-status-destructive-subtle p-3"
        >
          <p className="text-[12px] leading-[1.4] text-status-destructive-ink">
            {copyError}
          </p>
          <p className="select-all break-all font-mono text-[12px] text-text-primary">
            {holdInvoice}
          </p>
        </div>
      ) : null}

      <PrimaryButton
        data-testid="demo-pay-btn"
        disabled={!canPay}
        aria-busy={isPaying && showPayMessages ? "true" : undefined}
        onClick={onDemoPay}
        className="w-full"
      >
        <Lock size={16} strokeWidth={1.5} aria-hidden="true" />
        <span>{payCtaLabel}</span>
      </PrimaryButton>

      {showPayMessages && payNotice ? (
        <StatusBanner variant="warning" role="status">
          <p className="text-[13px] leading-[1.45]">{payNotice}</p>
        </StatusBanner>
      ) : null}

      {showPayMessages && payError ? (
        <StatusBanner variant="destructive" role="alert">
          <p className="text-[13px] leading-[1.45]">{payError}</p>
        </StatusBanner>
      ) : null}
    </section>
  );
}
