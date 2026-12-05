import Link from "next/link";
import { connection } from "next/server";
import { FileQuestion } from "lucide-react";

export default async function NotFound() {
  await connection();

  return (
    <main
      id="main-content"
      tabIndex={-1}
      className="mx-auto max-w-[1360px] px-4 py-12 md:px-6"
    >
      <div className="max-w-xl rounded-[12px] border border-[#29292C] bg-[#19191B] p-6">
        <div className="flex items-center gap-2 text-[12px] font-medium text-[#A1A1A6]">
          <FileQuestion
            size={16}
            strokeWidth={1.5}
            className="text-[#E2A83B]"
            aria-hidden="true"
          />
          <span className="font-mono">404 · Route not found</span>
        </div>
        <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-[#EDEDED]">
          Vault route unavailable
        </h1>
        <p className="mt-2 text-[14px] leading-[1.5] text-[#A1A1A6]">
          The requested page or drop path does not exist on this KagiDrop node.
        </p>
        <div className="mt-6 flex flex-wrap items-center gap-3">
          <Link
            href="/"
            className="inline-flex min-h-[44px] items-center justify-center rounded-[8px] border border-transparent bg-[#EDEDED] px-4 py-2 text-[14px] font-medium leading-[1.25] text-[#141415] shadow-[inset_0_1px_0_rgba(255,255,255,0.22)] transition-colors hover:bg-[#FFFFFF]"
          >
            Return to Seller Studio
          </Link>
          <Link
            href="/dashboard"
            className="inline-flex min-h-[44px] items-center justify-center rounded-[6px] border border-[#656569] bg-[#232325] px-3.5 py-2 text-[13px] font-medium leading-[1.25] text-[#EDEDED] transition-colors hover:bg-[#29292C] md:min-h-[36px] md:py-1.5"
          >
            Open LSP Dashboard
          </Link>
        </div>
      </div>
    </main>
  );
}
