import Link from "next/link";
import { ArrowRight } from "lucide-react";

/**
 * Permanent Buyer route footer rendered outside `<main>` with verbatim PRD viral CTA (`AC #3`).
 */
export function ViralFooter() {
  return (
    <footer className="mt-2 border-t border-border-hairline bg-bg-deep">
      <div className="mx-auto flex max-w-[1360px] flex-col gap-3 px-4 py-5 text-[13px] leading-[1.45] text-text-secondary sm:flex-row sm:items-center sm:justify-between md:px-6">
        <p>
          Delivered atomically via KagiDrop — Non-custodial Fiber escrow. Send your next deliverable in 30 seconds.
        </p>
        <Link
          href="/"
          data-testid="viral-footer-cta"
          className="inline-flex min-h-[44px] min-w-[44px] shrink-0 items-center gap-2 font-mono text-[13px] font-medium text-accent-brass underline-offset-4 transition-colors motion-reduce:transition-none hover:underline md:min-h-[36px] md:min-w-0"
        >
          <span>Create a Drop</span>
          <ArrowRight size={14} strokeWidth={1.5} aria-hidden="true" />
        </Link>
      </div>
    </footer>
  );
}
