"use client";

import { useId, useRef, useState } from "react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { KeyRound } from "lucide-react";
import { LiveDevnetBadge } from "./live-devnet-badge";
import { LiveDevnetMatrixModal } from "./live-devnet-modal";

const NAV_LINKS = [
  { href: "/", desktopLabel: "Seller Studio", mobileLabel: "Studio" },
  { href: "/dashboard", desktopLabel: "LSP Dashboard", mobileLabel: "LSP" },
] as const;

/**
 * Fixed 56px top navigation bar with brand mark, route links, and persistent Live/Devnet disclosure.
 */
export function TopNav() {
  const pathname = usePathname();
  const modalId = useId();
  const [isModalOpen, setIsModalOpen] = useState(false);
  const badgeButtonRef = useRef<HTMLButtonElement>(null);

  return (
    <>
      <header
        data-testid="top-nav"
        className="fixed inset-x-0 top-0 z-40 h-14 border-b border-[#29292C] bg-[#0F0F10]"
      >
        <div className="mx-auto flex h-full max-w-[1360px] items-center justify-between gap-1.5 px-3 sm:gap-3 sm:px-6">
          <Link
            href="/"
            className="inline-flex min-h-[44px] shrink-0 items-center gap-1.5 rounded-[6px] text-[14px] font-medium tracking-[-0.01em] text-[#EDEDED] sm:gap-2 sm:text-[15px] md:min-h-[36px]"
          >
            <KeyRound
              size={18}
              strokeWidth={1.5}
              className="shrink-0 text-[#E2A83B]"
              aria-hidden="true"
            />
            <span>KagiDrop</span>
          </Link>

          <nav
            aria-label="Primary navigation"
            className="flex items-center gap-1 sm:gap-2"
          >
            {NAV_LINKS.map((item) => {
              const isActive = pathname === item.href;
              return (
                <Link
                  key={item.href}
                  href={item.href}
                  aria-current={isActive ? "page" : undefined}
                  className="group inline-flex min-h-[44px] min-w-[44px] items-center justify-center rounded-[6px] md:min-h-0 md:min-w-0"
                >
                  <span
                    className={`inline-flex h-7 items-center justify-center rounded-[6px] border px-2 text-[12px] font-medium whitespace-nowrap transition-colors sm:px-3 sm:text-[13px] md:h-8 ${
                      isActive
                        ? "border-border-hairline bg-bg-raised text-text-primary"
                        : "border-transparent text-text-secondary group-hover:bg-bg-surface group-hover:text-text-primary"
                    }`}
                  >
                    <span className="sm:hidden">{item.mobileLabel}</span>
                    <span className="hidden sm:inline">{item.desktopLabel}</span>
                  </span>
                </Link>
              );
            })}
          </nav>

          <LiveDevnetBadge
            isOpen={isModalOpen}
            modalId={modalId}
            onOpen={() => setIsModalOpen(true)}
            buttonRef={badgeButtonRef}
          />
        </div>
      </header>

      <LiveDevnetMatrixModal
        id={modalId}
        isOpen={isModalOpen}
        onClose={() => setIsModalOpen(false)}
        triggerRef={badgeButtonRef}
      />
    </>
  );
}
