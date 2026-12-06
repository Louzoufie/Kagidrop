"use client";

import { useEffect, useId, useState } from "react";
import { Check, Copy } from "lucide-react";
import { useLiveAnnouncer } from "@/components/providers/app-providers";
import { SecondaryButton, StatusBanner } from "@/components/ui/primitives";
import { type DropStatus } from "@/lib/api-client";
import { copyTextToClipboard } from "@/lib/clipboard";
import { buildAskSellerMessage, type SaltParseResult } from "@/lib/salt";

export interface MissingSaltGuardProps {
  dropId: string;
  filename?: string;
  dropStatus?: DropStatus;
  hashReason: "missing" | "invalid";
  manualSaltValue: string;
  manualSaltResult: SaltParseResult;
  onManualSaltChange: (nextValue: string) => void;
}

/**
 * Hard-block guard shown when `#s` is absent or invalid in `window.location.hash`.
 * Stays mounted once triggered so manual `#s` entry keeps focus while immediately
 * transitioning to a positive status and re-enabling Pay (`AC #4`, `NFR-6 / SM-C2`).
 */
export function MissingSaltGuard({
  dropId,
  filename,
  dropStatus,
  hashReason,
  manualSaltValue,
  manualSaltResult,
  onManualSaltChange,
}: MissingSaltGuardProps) {
  const { announce } = useLiveAnnouncer();
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();
  const [copied, setCopied] = useState(false);
  const [copyError, setCopyError] = useState<string | null>(null);

  useEffect(() => {
    if (!copied) {
      return;
    }
    const timer = window.setTimeout(() => setCopied(false), 2500);
    return () => window.clearTimeout(timer);
  }, [copied]);

  async function handleCopySellerMessage() {
    const message = buildAskSellerMessage({ dropId, filename });
    const didCopy = await copyTextToClipboard(message);
    if (didCopy) {
      setCopyError(null);
      setCopied(true);
      announce("Copied message to ask Seller");
      return;
    }
    setCopyError(
      `Clipboard access was denied. Ask the Seller for the full /d/${dropId}#s=... link.`
    );
  }

  const isSaltValid = manualSaltResult.ok;
  const trimmedManual = manualSaltValue.trim();

  const validationErrorMessage =
    trimmedManual.length > 0
      ? !manualSaltResult.ok
        ? manualSaltResult.message
        : ""
      : hashReason === "invalid"
        ? "The #s fragment in the URL is malformed. Paste the 22-character base64url salt."
        : "Enter a 22-character unpadded base64url #s salt to unlock payment.";

  const bannerTitle = isSaltValid
    ? "Decryption salt verified locally"
    : trimmedManual.length > 0 || hashReason === "invalid"
      ? "Invalid decryption salt (#s)"
      : "Missing decryption salt (#s)";

  const askSellerMessage = buildAskSellerMessage({ dropId, filename });
  const unlockedCopy =
    dropStatus === "Held" || dropStatus === "Settled"
      ? "Your 16-byte #s fragment is loaded in browser memory only. Client-side decryption key is ready once settlement completes."
      : "Your 16-byte #s fragment is loaded in browser memory only. Payment is now unlocked.";

  return (
    <section
      data-testid="missing-salt-guard"
      aria-label="Decryption salt guard"
      className="flex flex-col gap-3 rounded-[8px] border border-border-hairline bg-bg-surface p-4"
    >
      <StatusBanner
        variant={isSaltValid ? "positive" : "destructive"}
        role={isSaltValid ? "status" : "alert"}
        title={bannerTitle}
      >
        <p className="text-[13px] leading-[1.45]">
          {isSaltValid
            ? unlockedCopy
            : "Payment is blocked so you cannot pay for an undecryptable file. Ask the Seller for the full link or paste the 22-character #s salt below."}
        </p>
      </StatusBanner>

      {!isSaltValid ? (
        <SecondaryButton
          data-testid="copy-ask-seller-btn"
          onClick={handleCopySellerMessage}
          className="w-full"
        >
          {copied ? (
            <>
              <Check size={16} strokeWidth={1.5} aria-hidden="true" />
              <span>Copied Seller request</span>
            </>
          ) : (
            <>
              <Copy size={16} strokeWidth={1.5} aria-hidden="true" />
              <span>Copy message to ask Seller for full link</span>
            </>
          )}
        </SecondaryButton>
      ) : null}

      {copyError ? (
        <div
          role="alert"
          className="space-y-1.5 rounded-[6px] border border-status-destructive bg-status-destructive-subtle p-3"
        >
          <p className="text-[12px] leading-[1.4] text-status-destructive-ink">
            {copyError}
          </p>
          <p className="select-all break-all font-mono text-[12px] text-text-primary">
            {askSellerMessage}
          </p>
        </div>
      ) : null}

      <div className="flex flex-col gap-2">
        <label
          htmlFor={inputId}
          className="text-[13px] font-medium text-text-primary"
        >
          Paste #s salt (16-byte base64url)
        </label>
        <p id={hintId} className="text-[12px] leading-[1.35] text-text-muted">
          22 characters without padding, never sent to the server
        </p>
        <input
          id={inputId}
          data-testid="manual-salt-input"
          type="text"
          autoComplete="off"
          spellCheck={false}
          value={manualSaltValue}
          placeholder="k9P2mV8xQ4rT7nB1wZ5cAA"
          aria-invalid={isSaltValid ? "false" : "true"}
          aria-describedby={isSaltValid ? hintId : `${hintId} ${errorId}`}
          onChange={(event) => onManualSaltChange(event.target.value)}
          className={`min-h-[44px] w-full rounded-[8px] border bg-bg-deep px-3 py-2 font-mono text-[16px] text-text-primary placeholder:text-text-muted md:min-h-[40px] md:text-[13px] ${
            isSaltValid ? "border-status-positive" : "border-border-strong"
          }`}
        />
        {!isSaltValid ? (
          <p
            id={errorId}
            className="text-[12px] leading-[1.4] text-status-destructive-ink"
          >
            {validationErrorMessage}
          </p>
        ) : null}
      </div>
    </section>
  );
}
