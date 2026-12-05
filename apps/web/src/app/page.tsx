import { connection } from "next/server";
import { ShieldCheck } from "lucide-react";
import { Skeleton, StatusBanner } from "@/components/ui/primitives";

export default async function HomePage() {
  await connection();

  return (
    <>
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        <div className="flex flex-col gap-2 border-b border-[#29292C] pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-[#A1A1A6]">
            <ShieldCheck
              size={16}
              strokeWidth={1.5}
              className="text-[#E2A83B]"
              aria-hidden="true"
            />
            <span>Seller Studio</span>
          </div>
          <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-[#EDEDED]">
            KagiDrop Seller Studio
          </h1>
          <p className="max-w-2xl text-[14px] leading-[1.5] text-[#A1A1A6]">
            Zero-retention paid file delivery with Ed25519 attested previews, UDT Hold Invoices on Fiber Network, and client-side WebCrypto encryption.
          </p>
        </div>

        <div className="mt-6">
          <StatusBanner
            variant="positive"
            title="Machined Vault web shell active"
          >
            <p className="text-[13px] text-[#A1A1A6]">
              Dynamic per-request CSP nonces and persistent Live vs. Devnet disclosure are active. File upload and Hold Invoice creation arrive in Epic 2.
            </p>
          </StatusBanner>
        </div>

        <section
          aria-label="Seller Studio workspace preview"
          className="mt-6 grid grid-cols-1 gap-6 lg:grid-cols-[minmax(0,1fr)_360px]"
        >
          <div className="space-y-4 rounded-[12px] border border-[#29292C] bg-[#19191B] p-5">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-[#EDEDED]">
              Package &amp; pricing workbench
            </h2>
            <Skeleton className="h-40 w-full" />
            <div className="grid grid-cols-1 gap-4 sm:grid-cols-2">
              <Skeleton className="h-11 w-full" />
              <Skeleton className="h-11 w-full" />
            </div>
            <Skeleton className="h-24 w-full" />
          </div>

          <aside
            aria-label="Key capsule and sample drops"
            className="space-y-4 rounded-[12px] border border-[#29292C] bg-[#19191B] p-5"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-[#EDEDED]">
              Key-Capsule &amp; demo drops
            </h2>
            <Skeleton className="h-[184px] w-full" />
            <Skeleton className="h-24 w-full" />
          </aside>
        </section>
      </main>

      <footer className="mx-auto mt-2 flex max-w-[1360px] flex-col gap-2 border-t border-[#29292C] px-4 py-6 text-[12px] leading-[1.5] text-[#8E8E95] md:flex-row md:items-center md:justify-between md:px-6">
        <p data-testid="export-compliance-notice">
          KagiDrop is non-custodial file-delivery software for cross-border digital exports (excluding domestic Indonesian retail payments under OJK POJK 27/2024 and Bank Indonesia Currency Law).
        </p>
        <span className="shrink-0 font-mono text-[#8E8E95]">
          Mode B · Fiber Forge Devnet
        </span>
      </footer>
    </>
  );
}
