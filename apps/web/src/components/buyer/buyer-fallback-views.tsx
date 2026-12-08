import Link from "next/link";
import { FileQuestion, RefreshCw } from "lucide-react";
import {
  PRIMARY_BUTTON_CLASSES,
  SECONDARY_BUTTON_CLASSES,
  SecondaryButton,
  Skeleton,
  StatusBanner,
} from "@/components/ui/primitives";
import { HtlcProgressRail } from "./htlc-progress-rail";
import { ViralFooter } from "./viral-footer";

export function BuyerLoadingView() {
  return (
    <>
      <HtlcProgressRail
        status={null}
        wasHeld={false}
        decryptionState="idle"
      />
      <main
        id="main-content"
        data-testid="buyer-loading-view"
        tabIndex={-1}
        aria-busy="true"
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        <h1 className="visually-hidden">Loading Atomic Drop delivery</h1>
        <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
          <Skeleton className="h-4 w-28" />
          <Skeleton className="h-7 w-72 max-w-full" />
          <Skeleton className="h-4 w-56 max-w-full" />
        </div>

        <div className="mt-6 grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
          <div className="space-y-4 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
            <Skeleton className="h-8 w-full max-w-md" />
            <Skeleton className="h-72 w-full" />
            <Skeleton className="h-11 w-full" />
          </div>
          <div className="space-y-4 bg-bg-deep p-5 sm:p-6">
            <Skeleton className="h-20 w-full" />
            <Skeleton className="h-32 w-full" />
            <Skeleton className="h-11 w-full" />
          </div>
        </div>
      </main>
      <ViralFooter />
    </>
  );
}

export function BuyerNotFoundView({ dropId }: { dropId: string }) {
  return (
    <>
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-12 md:px-6"
      >
        <div className="max-w-xl rounded-[12px] border border-border-hairline bg-bg-surface p-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
            <FileQuestion
              size={16}
              strokeWidth={1.5}
              className="text-accent-brass"
              aria-hidden="true"
            />
            <span className="font-mono">404 · Drop unavailable</span>
          </div>
          <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
            Drop not found or expired
          </h1>
          <p className="mt-2 text-[14px] leading-[1.5] text-text-secondary">
            Drop{" "}
            <span className="break-all font-mono text-text-primary">
              {dropId}
            </span>{" "}
            does not exist or was purged after the 7-day retention TTL.
          </p>
          <div className="mt-6 flex flex-wrap items-center gap-3">
            <Link href="/" className={PRIMARY_BUTTON_CLASSES}>
              Create a new Atomic Drop
            </Link>
            <Link href="/dashboard" className={SECONDARY_BUTTON_CLASSES}>
              Open LSP Dashboard
            </Link>
          </div>
        </div>
      </main>
      <ViralFooter />
    </>
  );
}

export function BuyerErrorView({
  dropId,
  message,
  onRetry,
}: {
  dropId: string;
  message: string;
  onRetry: () => void;
}) {
  return (
    <>
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-10 md:px-6"
      >
        <div className="max-w-2xl space-y-5">
          <div className="space-y-1">
            <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
              Unable to load Atomic Drop
            </h1>
            <p className="break-all font-mono text-[12px] text-text-muted">
              Drop ID: {dropId}
            </p>
          </div>

          <StatusBanner
            variant="destructive"
            role="alert"
            title="Metadata fetch failed"
          >
            <p className="text-[13px] leading-[1.45]">{message}</p>
          </StatusBanner>

          <div className="flex flex-wrap items-center gap-3">
            <SecondaryButton onClick={onRetry}>
              <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
              <span>Retry</span>
            </SecondaryButton>
            <Link href="/" className={SECONDARY_BUTTON_CLASSES}>
              Return to Seller Studio
            </Link>
          </div>
        </div>
      </main>
      <ViralFooter />
    </>
  );
}
