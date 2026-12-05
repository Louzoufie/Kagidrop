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
      <span className="inline-flex h-7 items-center gap-1.5 whitespace-nowrap rounded-[6px] border border-[#656569] bg-[#19191B] px-2 font-mono text-[11px] font-normal leading-none text-[#EDEDED] transition-colors hover:border-[#E2A83B] hover:bg-[#232325] sm:px-2.5 sm:text-[12px] md:h-8">
        <span
          className="h-[7px] w-[7px] shrink-0 rounded-full bg-[#4CC38A]"
          aria-hidden="true"
        />
        <span>Live fnn · Devnet</span>
      </span>
    </button>
  );
}
