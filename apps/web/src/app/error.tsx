"use client";

import Link from "next/link";
import { AlertCircle } from "lucide-react";
import {
  PrimaryButton,
  SECONDARY_BUTTON_CLASSES,
  StatusBanner,
} from "@/components/ui/primitives";

export default function RouteError({
  reset,
}: {
  error: Error & { digest?: string };
  reset: () => void;
}) {
  return (
    <main
      id="main-content"
      tabIndex={-1}
      className="mx-auto max-w-[1360px] px-4 py-12 md:px-6"
    >
      <div className="max-w-xl rounded-[12px] border border-border-hairline bg-bg-surface p-6">
        <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
          <AlertCircle
            size={18}
            strokeWidth={1.5}
            className="text-status-destructive"
            aria-hidden="true"
          />
          <span className="font-mono">Runtime error</span>
        </div>
        <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
          Unable to render this vault view
        </h1>
        <div className="mt-4">
          <StatusBanner variant="destructive" title="Unexpected view failure">
            <p className="text-[13px] text-status-destructive-ink">
              Reload this view or return to Seller Studio. Any active drop link or URL salt fragment remains in your browser address bar.
            </p>
          </StatusBanner>
        </div>
        <div className="mt-6 flex flex-wrap items-center gap-3">
          <PrimaryButton onClick={reset}>Retry view</PrimaryButton>
          <Link href="/" className={SECONDARY_BUTTON_CLASSES}>
            Return to Seller Studio
          </Link>
        </div>
      </div>
    </main>
  );
}
