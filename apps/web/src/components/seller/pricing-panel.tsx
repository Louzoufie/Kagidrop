"use client";

import { useId } from "react";
import { formatUdtTwoDecimals, type ParsePriceResult } from "@/lib/pricing";

export interface NetPriceInputProps {
  value: string;
  disabled: boolean;
  showError: boolean;
  assertiveError: boolean;
  errorMessage?: string;
  onChange: (nextValue: string) => void;
  onBlur: () => void;
}

/**
 * Native decimal UDT input (`1.00` to `100,000.00 UDT`, up to 6 decimals) with accessible error linking.
 */
export function NetPriceInput({
  value,
  disabled,
  showError,
  assertiveError,
  errorMessage,
  onChange,
  onBlur,
}: NetPriceInputProps) {
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();

  const describedBy = showError && errorMessage ? `${hintId} ${errorId}` : hintId;

  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-baseline justify-between gap-2">
        <label
          htmlFor={inputId}
          className="text-[13px] font-medium text-text-primary"
        >
          Net payout price (UDT)
        </label>
        <span id={hintId} className="font-mono text-[12px] font-normal text-text-muted">
          1.00–100,000.00 UDT · 24h Hold Invoice
        </span>
      </div>

      <div
        className={`flex h-12 items-center justify-between gap-3 rounded-[8px] border bg-bg-surface px-4 transition-colors motion-reduce:transition-none focus-within:outline-2 focus-within:outline-offset-2 focus-within:outline-focus-ring ${
          showError
            ? "border-status-destructive"
            : "border-border-strong"
        } ${disabled ? "opacity-60" : ""}`}
      >
        <input
          id={inputId}
          data-testid="net-price-input"
          type="text"
          inputMode="decimal"
          autoComplete="off"
          spellCheck={false}
          disabled={disabled}
          value={value}
          placeholder="150.00"
          aria-invalid={showError ? "true" : "false"}
          aria-describedby={describedBy}
          onChange={(event) => onChange(event.target.value)}
          onBlur={onBlur}
          className="h-full min-w-0 flex-1 bg-transparent font-mono text-[16px] font-medium text-text-primary placeholder:text-text-muted focus:outline-none disabled:cursor-not-allowed"
        />
        <span className="shrink-0 font-mono text-[13px] font-medium text-accent-brass">
          UDT
        </span>
      </div>

      {showError && errorMessage ? (
        <p
          id={errorId}
          role={assertiveError ? "alert" : undefined}
          className="text-[13px] leading-[1.45] text-status-destructive-ink"
        >
          {errorMessage}
        </p>
      ) : null}
    </div>
  );
}

export interface FeeLedgerProps {
  parsed: ParsePriceResult;
  hasInput: boolean;
}

/**
 * Live 3-row additive fee ledger updating on every keystroke (`100%` net + `ceil(1.5%)` LSP = Buyer total).
 */
export function FeeLedger({ parsed, hasInput }: FeeLedgerProps) {
  const sellerNetText = parsed.ok
    ? `${formatUdtTwoDecimals(parsed.pricing.netUdtBase)} UDT`
    : hasInput
      ? "Invalid amount"
      : "0.00 UDT";

  const lspFeeText = parsed.ok
    ? `+ ${formatUdtTwoDecimals(parsed.pricing.feeBase)} UDT`
    : hasInput
      ? "—"
      : "+ 0.00 UDT";

  const buyerTotalText = parsed.ok
    ? `${formatUdtTwoDecimals(parsed.pricing.buyerTotalBase)} UDT`
    : hasInput
      ? "—"
      : "0.00 UDT";

  const hasSubCentPrecision =
    parsed.ok && parsed.pricing.netUdtBase % 10_000n !== 0n;

  return (
    <div
      data-testid="fee-ledger"
      className="flex flex-col gap-2 rounded-[8px] border border-border-hairline bg-bg-surface px-4 py-3"
    >
      <div className="flex items-center justify-between gap-3 text-[13px] text-text-secondary">
        <span>Seller net payout (100% received)</span>
        <span
          data-testid="fee-seller-net"
          className="shrink-0 font-mono text-text-primary"
        >
          {sellerNetText}
        </span>
      </div>

      <div className="flex items-center justify-between gap-3 text-[13px] text-text-secondary">
        <span>LSP routing fee (1.5% additive, paid by Buyer)</span>
        <span data-testid="fee-lsp" className="shrink-0 font-mono">
          {lspFeeText}
        </span>
      </div>

      <div className="flex items-baseline justify-between gap-3 border-t border-border-hairline pt-2 text-[14px] font-medium text-text-primary">
        <span>Buyer total payable</span>
        <span
          data-testid="fee-buyer-total"
          className="shrink-0 font-mono text-[16px] font-medium text-accent-brass"
        >
          {buyerTotalText}
        </span>
      </div>

      {hasSubCentPrecision ? (
        <p className="text-[12px] leading-[1.35] text-text-muted">
          Displayed to 2 decimals; exact 6-decimal amount is preserved in the Hold Invoice
        </p>
      ) : null}
    </div>
  );
}
