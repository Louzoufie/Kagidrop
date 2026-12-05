import { connection } from "next/server";
import { Lock } from "lucide-react";
import { Skeleton, StatusBanner } from "@/components/ui/primitives";

const HTLC_SHELL_STEPS = [
  "Inspect Preview",
  "Hold Invoice",
  "Verify & Settle",
  "Decrypt Locally",
] as const;

export default async function BuyerDropPage({
  params,
}: {
  params: Promise<{ id: string }>;
}) {
  await connection();
  const { id } = await params;

  return (
    <div data-route-scroll-padding="buyer">
      <section
        aria-label="HTLC settlement stages"
        className="sticky top-14 z-30 border-b border-border-hairline bg-bg-deep"
      >
        <div className="mx-auto grid max-w-[1360px] grid-cols-2 gap-2 px-4 py-3 md:grid-cols-4 md:px-6">
          {HTLC_SHELL_STEPS.map((label, index) => (
            <div
              key={label}
              className="flex items-center gap-2 rounded-[6px] border border-border-hairline bg-bg-surface px-3 py-2 text-[13px] text-text-secondary"
            >
              <span className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-border-strong bg-bg-raised font-mono text-[12px] text-text-primary">
                {index + 1}
              </span>
              <span className="truncate">{label}</span>
            </div>
          ))}
        </div>
      </section>

      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
            <Lock
              size={16}
              strokeWidth={1.5}
              className="text-accent-brass"
              aria-hidden="true"
            />
            <span>Drop Delivery</span>
          </div>
          <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
            Buyer Delivery Vault
          </h1>
          <p className="min-w-0 break-all font-mono text-[12px] text-text-muted">
            Drop ID: {id}
          </p>
        </div>

        <div className="mt-6">
          <StatusBanner
            variant="warning"
            title="Delivery shell ready"
          >
            <p className="text-[13px] text-text-secondary">
              Manifest attestation checks, Hold Invoice payment flow, and in-browser WebCrypto decryption arrive in Epic 3. URL salt fragments remain strictly client-side.
            </p>
          </StatusBanner>
        </div>

        <section
          aria-label="Buyer inspection and settlement placeholders"
          className="mt-6 grid grid-cols-1 gap-6 lg:grid-cols-[minmax(0,1fr)_380px]"
        >
          <div className="space-y-4 rounded-[12px] border border-border-hairline bg-bg-surface p-5">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              Pre-payment preview &amp; manifest
            </h2>
            <Skeleton className="h-52 w-full" />
            <Skeleton className="h-12 w-full" />
          </div>

          <aside
            aria-label="Hold invoice placeholder"
            className="space-y-4 rounded-[12px] border border-border-hairline bg-bg-surface p-5"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              UDT Hold Invoice
            </h2>
            <Skeleton className="h-36 w-full" />
            <Skeleton className="h-11 w-full" />
          </aside>
        </section>
      </main>
    </div>
  );
}
