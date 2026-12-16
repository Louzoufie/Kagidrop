"use client";

import type { Ref } from "react";

export interface LiveDevnetBadgeProps {
  isOpen: boolean;
  modalId: string;
  onOpen: () => void;
  buttonRef?: Ref<HTMLButtonElement>;
}

/**
 * Persistent top-bar pill opening the Live vs. Devnet component disclosure modal.
 * Enforces a 44x44px touch hit target below 768px while keeping a 28px visual pill.
 */
export function LiveDevnetBadge({
  isOpen,
  modalId,
  onOpen,
  buttonRef,
}: LiveDevnetBadgeProps) {
  return (
    <button
      ref={buttonRef}
      type="button"
      data-testid="live-devnet-badge"
      aria-haspopup="dialog"
      aria-expanded={isOpen}
      aria-controls={modalId}
      onClick={onOpen}
      className="inline-flex min-h-[44px] min-w-[44px] shrink-0 cursor-pointer items-center justify-center rounded-[6px] border-0 bg-transparent p-0 md:min-h-0 md:min-w-0"
    >
      <span className="inline-flex h-7 items-center gap-2 whitespace-nowrap rounded-[6px] border border-border-strong bg-bg-surface px-2 font-mono text-[12px] font-normal leading-none text-text-primary transition-colors motion-reduce:transition-none hover:border-accent-brass hover:bg-bg-raised sm:px-3 md:h-8">
        <span
          className="h-2 w-2 shrink-0 rounded-full bg-status-positive"
          aria-hidden="true"
        />
        <span aria-hidden="true" className="sm:hidden">
          Devnet
        </span>
        <span aria-hidden="true" className="hidden sm:inline md:hidden">
          Private Devnet (fibt)
        </span>
        <span className="sr-only md:not-sr-only">
          Live fnn · Private Devnet (fibt)
        </span>
      </span>
    </button>
  );
}
