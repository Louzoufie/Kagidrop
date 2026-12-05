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
        className="border-b border-[#29292C] bg-[#0F0F10]"
      >
        <div className="mx-auto grid max-w-[1360px] grid-cols-2 gap-2 px-4 py-3 md:grid-cols-4 md:px-6">
          {HTLC_SHELL_STEPS.map((label, index) => (
            <div
              key={label}
              className="flex items-center gap-2 rounded-[6px] border border-[#29292C] bg-[#19191B] px-3 py-2 text-[13px] text-[#A1A1A6]"
            >
              <span className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-[#656569] bg-[#232325] font-mono text-[12px] text-[#EDEDED]">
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
        <div className="flex flex-col gap-2 border-b border-[#29292C] pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-[#A1A1A6]">
            <Lock
              size={16}
              strokeWidth={1.5}
              className="text-[#E2A83B]"
              aria-hidden="true"
            />
            <span>Drop Delivery</span>
          </div>
          <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-[#EDEDED]">
            Buyer Delivery Vault
          </h1>
          <p className="min-w-0 break-all font-mono text-[12px] text-[#8E8E95]">
            Drop ID: {id}
          </p>
        </div>

        <div className="mt-6">
          <StatusBanner
            variant="warning"
            title="Delivery shell ready"
          >
            <p className="text-[13px] text-[#A1A1A6]">
              Manifest attestation checks, Hold Invoice payment flow, and in-browser WebCrypto decryption arrive in Epic 3. URL salt fragments remain strictly client-side.
            </p>
          </StatusBanner>
        </div>

        <section
          aria-label="Buyer inspection and settlement placeholders"
          className="mt-6 grid grid-cols-1 gap-6 lg:grid-cols-[minmax(0,1fr)_380px]"
        >
          <div className="space-y-4 rounded-[12px] border border-[#29292C] bg-[#19191B] p-5">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-[#EDEDED]">
              Pre-payment preview &amp; manifest
            </h2>
            <Skeleton className="h-52 w-full" />
            <Skeleton className="h-12 w-full" />
          </div>

          <aside
            aria-label="Hold invoice placeholder"
            className="space-y-4 rounded-[12px] border border-[#29292C] bg-[#19191B] p-5"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-[#EDEDED]">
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
