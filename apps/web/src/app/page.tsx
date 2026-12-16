import { connection } from "next/server";
import { ShieldCheck } from "lucide-react";
import { SellerStudio } from "@/components/seller/seller-studio";

export default async function HomePage() {
  await connection();

  return (
    <>
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        <div className="mb-6 flex flex-col gap-2 border-b border-border-hairline pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
            <ShieldCheck
              size={16}
              strokeWidth={1.5}
              className="text-accent-brass"
              aria-hidden="true"
            />
            <span>Seller Studio</span>
          </div>
          <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
            Deliver files with instant UDT settlement
          </h1>
          <p className="max-w-2xl text-[14px] leading-[1.5] text-text-secondary">
            Zero accounts. Buyers inspect a watermarked preview or file tree, pay the Hold Invoice, and decrypt in-browser.
          </p>
        </div>

        <SellerStudio />
      </main>

      <footer className="mx-auto mt-2 flex max-w-[1360px] flex-col gap-2 border-t border-border-hairline px-4 py-6 text-[12px] leading-[1.5] text-text-muted md:flex-row md:items-center md:justify-between md:px-6">
        <p data-testid="export-compliance-notice">
          KagiDrop is non-custodial file-delivery software for cross-border digital exports (excluding domestic Indonesian retail payments under OJK POJK 27/2024 and Bank Indonesia Currency Law).
        </p>
        <span
          data-testid="footer-network-label"
          className="font-mono text-text-muted md:shrink-0"
        >
          Mode B · Private CKB Devnet (fibt)
        </span>
      </footer>
    </>
  );
}
