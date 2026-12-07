"use client";

import { useId } from "react";
import { ArrowUpRight } from "lucide-react";
import { Skeleton, StatusBanner } from "@/components/ui/primitives";
import { SpotlightCard } from "@/components/ui/spotlight-card";
import type { DemoDropItemDto } from "@/lib/api-client";
import { buildDemoDropHref, formatDemoDropMeta } from "@/lib/demo-drops";

export interface DemoDropCardsProps {
  drops: DemoDropItemDto[];
  loading: boolean;
  errorMessage: string | null;
}

/**
 * Surfaces 1-2 pre-seeded ready-to-pay demo Atomic Drops above the fold on desktop
 * (`FR-14`, `UX-DR1`, `UX-DR4`, `UX-DR8`), linking directly to `/d/[id]#s=...` in client RAM.
 */
export function DemoDropCards({
  drops,
  loading,
  errorMessage,
}: DemoDropCardsProps) {
  const headingId = useId();

  return (
    <section
      data-testid="demo-drop-cards"
      aria-labelledby={headingId}
      className="flex flex-col gap-3"
    >
      <div className="flex flex-col gap-1">
        <h2
          id={headingId}
          className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary"
        >
          Pre-seeded demo drops
        </h2>
        <p className="text-[13px] leading-[1.45] text-text-secondary">
          Open a ready-to-pay Atomic Drop to test Fiber settlement and browser decryption in under 45 seconds
        </p>
      </div>

      {errorMessage ? (
        <StatusBanner variant="warning" role="status">
          <p className="text-[13px]">{errorMessage}</p>
        </StatusBanner>
      ) : null}

      {loading ? (
        <div className="flex flex-col gap-3">
          <Skeleton className="h-[88px] w-full" />
          <Skeleton className="h-[88px] w-full" />
        </div>
      ) : drops.length === 0 ? (
        errorMessage ? null : (
          <div
            data-testid="demo-drops-empty"
            className="flex flex-col gap-1 rounded-[8px] border border-border-hairline bg-bg-surface p-4"
          >
            <p className="text-[14px] font-medium leading-[1.35] text-text-primary">
              Replenishing demo drops...
            </p>
            <p className="text-[13px] leading-[1.45] text-text-secondary">
              New pre-seeded Atomic Drops become ready within 10 seconds
            </p>
          </div>
        )
      ) : (
        <div className="rounded-[8px] border border-border-hairline bg-bg-surface p-3">
          <ul className="flex flex-col gap-3">
            {drops.map((drop) => {
              let href: string;
              let meta: ReturnType<typeof formatDemoDropMeta>;
              try {
                href = buildDemoDropHref(drop.drop_id, drop.salt_b64url);
                meta = formatDemoDropMeta(drop);
              } catch {
                return null;
              }
              const filenameId = `${headingId}-${drop.drop_id}-filename`;

              return (
                <li key={drop.drop_id}>
                  <SpotlightCard
                    data-testid={`demo-drop-card-${drop.drop_id}`}
                    className="p-3 sm:p-4"
                  >
                    <div className="flex flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
                      <div className="min-w-0 flex-1 space-y-1">
                        <div className="flex flex-wrap items-center gap-2">
                          <span className="inline-flex items-center rounded-[4px] border border-status-warning-border bg-accent-brass-subtle px-2 py-1 font-mono text-[12px] font-medium leading-none text-accent-brass">
                            {meta.fileTypeBadge}
                          </span>
                          <span
                            id={filenameId}
                            className="min-w-0 wrap-anywhere text-[14px] font-medium leading-[1.35] text-text-primary"
                          >
                            {drop.filename}
                          </span>
                        </div>
                        <p className="flex flex-wrap items-center gap-x-2 gap-y-1 font-mono text-[12px] leading-[1.35] text-text-secondary">
                          <span className="whitespace-nowrap">{meta.sizeLabel}</span>
                          <span aria-hidden="true">·</span>
                          <span className="whitespace-nowrap text-accent-brass">
                            {meta.totalLabel} total
                          </span>
                        </p>
                      </div>

                      <a
                        href={href}
                        aria-describedby={filenameId}
                        data-testid="open-demo-drop-btn"
                        className="inline-flex min-h-[44px] min-w-[44px] w-full shrink-0 items-center justify-center gap-2 rounded-[6px] bg-accent-brass px-3 py-2 text-[13px] font-medium leading-[1.25] text-accent-brass-ink transition-[filter,background-color] duration-150 ease-[cubic-bezier(0.22,1,0.36,1)] motion-reduce:transition-none hover:brightness-105 sm:w-auto md:min-h-[32px] md:min-w-0 md:py-1"
                      >
                        <span>Open Demo Drop</span>
                        <ArrowUpRight size={16} strokeWidth={1.5} aria-hidden="true" />
                      </a>
                    </div>
                  </SpotlightCard>
                </li>
              );
            })}

            {drops.length === 1 && !errorMessage ? (
              <li
                data-testid="demo-drops-replenishing-slot"
                className="rounded-[8px] border border-border-hairline bg-bg-raised px-4 py-3 text-[13px] leading-[1.45] text-text-secondary"
              >
                Replenishing demo drops...
              </li>
            ) : null}
          </ul>
        </div>
      )}
    </section>
  );
}
