"use client";

import { useId, useRef, useState } from "react";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { KagiDropLogo } from "./kagidrop-logo";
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
        className="fixed inset-x-0 top-0 z-40 h-14 border-b border-border-hairline bg-bg-deep"
      >
        <div className="mx-auto flex h-full max-w-[1360px] items-center justify-between gap-2 px-4 sm:gap-3 sm:px-6">
          <Link
            href="/"
            className="inline-flex min-h-[44px] shrink-0 items-center gap-2 rounded-[6px] text-[14px] font-medium tracking-[-0.01em] text-text-primary md:min-h-[36px]"
          >
            <KagiDropLogo size={24} className="shrink-0" />
            <span className="tracking-[-0.02em]">
              <span className="text-text-primary">Kagi</span>
              <span className="text-text-secondary">Drop</span>
            </span>
          </Link>

          <nav
            aria-label="Primary navigation"
            className="flex items-center gap-2 sm:gap-3"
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
                    className={`inline-flex h-7 items-center justify-center rounded-[6px] border px-2 text-[12px] font-medium whitespace-nowrap transition-colors motion-reduce:transition-none sm:px-3 sm:text-[13px] md:h-8 ${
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
