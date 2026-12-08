"use client";

import { useId, useState } from "react";
import { ChevronDown } from "lucide-react";
import type { AttestationManifest } from "@/lib/api-client";
import type { ManifestVerificationResult } from "@/lib/manifest";

export interface ManifestDrawerProps {
  manifest: AttestationManifest;
  verification: ManifestVerificationResult;
}

/**
 * Collapsed-by-default cryptographic manifest inspector storing raw RFC 8785 JCS JSON
 * and 64/128-character hex hashes off the default viewport (`DESIGN.md`, `EXPERIENCE.md`).
 */
export function ManifestDrawer({
  manifest,
  verification,
}: ManifestDrawerProps) {
  const contentId = useId();
  const [isOpen, setIsOpen] = useState(false);

  const hexFields = [
    { label: "plaintext_sha256", value: manifest.plaintext_sha256 },
    { label: "ciphertext_sha256", value: manifest.ciphertext_sha256 },
    { label: "preview_sha256", value: manifest.preview_sha256 },
    { label: "payment_hash", value: manifest.payment_hash },
    { label: "worker_pubkey_ed25519", value: manifest.worker_pubkey_ed25519 },
    { label: "worker_signature", value: manifest.worker_signature },
  ] as const;

  return (
    <div className="rounded-[8px] border border-border-strong bg-bg-surface">
      <button
        type="button"
        data-testid="manifest-drawer-toggle"
        aria-expanded={isOpen}
        aria-controls={contentId}
        onClick={() => setIsOpen((prev) => !prev)}
        className="flex min-h-[44px] w-full cursor-pointer items-center justify-between gap-3 rounded-[8px] px-4 py-3 text-left text-[13px] transition-colors motion-reduce:transition-none hover:bg-bg-raised"
      >
        <div className="flex min-w-0 flex-1 flex-wrap items-baseline gap-x-2 gap-y-1">
          <span className="font-medium text-text-primary">
            Attestation Manifest
          </span>
          <span className="font-mono text-[12px] text-text-secondary">
            RFC 8785 JCS
          </span>
        </div>

        <div className="flex shrink-0 items-center gap-2">
          <span
            className={`font-mono text-[12px] ${
              verification.ok
                ? "text-status-positive"
                : "text-status-destructive-ink"
            }`}
          >
            {verification.ok ? "Pinned key verified" : "Verification failed"}
          </span>
          <ChevronDown
            size={16}
            strokeWidth={1.5}
            aria-hidden="true"
            className={`text-text-secondary transition-transform duration-200 motion-reduce:transition-none ${
              isOpen ? "rotate-180" : ""
            }`}
          />
        </div>
      </button>

      <div
        id={contentId}
        data-testid="manifest-drawer-content"
        hidden={!isOpen}
        className={
          isOpen
            ? "space-y-4 border-t border-border-hairline p-4"
            : "hidden"
        }
      >
        <div className="flex flex-wrap items-center justify-between gap-2 rounded-[6px] border border-border-hairline bg-bg-deep px-3 py-2 text-[12px]">
          <span className="text-text-secondary">
            {verification.ok
              ? "Ed25519 signature matched build-pinned attestation key"
              : verification.message}
          </span>
          <span
            className={`font-mono ${
              verification.ok
                ? "text-status-positive"
                : "text-status-destructive-ink"
            }`}
          >
            {verification.ok ? "Pass" : "Fail"}
          </span>
        </div>

        <dl className="grid grid-cols-1 gap-3">
          {hexFields.map((field) => (
            <div key={field.label} className="space-y-1">
              <dt className="font-mono text-[12px] text-text-secondary">
                {field.label}
              </dt>
              <dd className="break-all rounded-[6px] border border-border-hairline bg-bg-deep px-3 py-2 font-mono text-[12px] leading-[1.45] text-text-primary">
                {field.value}
              </dd>
            </div>
          ))}
        </dl>

        <div className="space-y-1">
          <p className="font-mono text-[12px] text-text-secondary">
            Canonical RFC 8785 JCS signed payload
          </p>
          <pre
            tabIndex={0}
            role="region"
            aria-label="Canonical RFC 8785 JCS signed payload"
            className="max-h-60 overflow-auto rounded-[6px] border border-border-hairline bg-bg-deep p-3 font-mono text-[12px] leading-[1.45] break-all whitespace-pre-wrap text-text-secondary focus-visible:outline-2 focus-visible:outline-offset-[-2px] focus-visible:outline-focus-ring"
          >
            {verification.canonicalJson ??
              "Canonical payload unavailable due to malformed manifest."}
          </pre>
        </div>
      </div>
    </div>
  );
}
