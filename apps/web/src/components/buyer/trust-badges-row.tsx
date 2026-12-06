"use client";

import { Check } from "lucide-react";

const TRUST_BADGE_LABELS = [
  "Zero-Retention Worker",
  "Ed25519 Signed Manifest",
  "Non-Custodial Atomic Escrow",
] as const;

/**
 * Three plain-language cryptographic trust pills displayed exclusively after
 * client-side pinned-key + Ed25519 manifest verification passes (`UX-DR5`).
 */
export function TrustBadgesRow() {
  return (
    <ul
      role="list"
      data-testid="trust-badges-row"
      aria-label="Verified drop assurances"
      className="flex flex-wrap gap-2"
    >
      {TRUST_BADGE_LABELS.map((label) => (
        <li
          key={label}
          className="inline-flex min-h-8 items-center gap-2 rounded-[6px] border border-border-hairline bg-bg-surface px-3 py-1 text-[12px] font-medium leading-[1.35] text-text-primary"
        >
          <Check
            size={14}
            strokeWidth={1.5}
            className="shrink-0 text-status-positive"
            aria-hidden="true"
          />
          <span>{label}</span>
        </li>
      ))}
    </ul>
  );
}
