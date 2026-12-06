import type { Metadata } from "next";
import { connection } from "next/server";
import { BuyerDeliveryVault } from "@/components/buyer/buyer-delivery-vault";

export const metadata: Metadata = {
  title: "Drop Delivery | KagiDrop",
  description:
    "Verify the signed Attestation Manifest, inspect pre-payment previews, and settle atomically via UDT Hold Invoice.",
};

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
        <ol className="mx-auto grid max-w-[1360px] grid-cols-2 gap-2 px-4 py-2 min-[820px]:grid-cols-4 min-[820px]:py-3 md:px-6">
          {HTLC_SHELL_STEPS.map((label, index) => (
            <li
              key={label}
              className="flex min-h-8 items-center gap-2 rounded-[6px] border border-border-hairline bg-bg-surface px-3 py-1 text-[13px] text-text-secondary"
            >
              <span
                aria-hidden="true"
                className="inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-border-strong bg-bg-raised font-mono text-[12px] text-text-primary"
              >
                {index + 1}
              </span>
              <span className="truncate">{label}</span>
            </li>
          ))}
        </ol>
      </section>

      <BuyerDeliveryVault dropId={id} />
    </div>
  );
}
