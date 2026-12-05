import Link from "next/link";
import { connection } from "next/server";
import { FileQuestion } from "lucide-react";
import {
  PRIMARY_BUTTON_CLASSES,
  SECONDARY_BUTTON_CLASSES,
} from "@/components/ui/primitives";

export default async function NotFound() {
  await connection();

  return (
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
          <span className="font-mono">404 · Route not found</span>
        </div>
        <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
          Vault route unavailable
        </h1>
        <p className="mt-2 text-[14px] leading-[1.5] text-text-secondary">
          The requested page or drop path does not exist on this KagiDrop node.
        </p>
        <div className="mt-6 flex flex-wrap items-center gap-3">
          <Link href="/" className={PRIMARY_BUTTON_CLASSES}>
            Return to Seller Studio
          </Link>
          <Link href="/dashboard" className={SECONDARY_BUTTON_CLASSES}>
            Open LSP Dashboard
          </Link>
        </div>
      </div>
    </main>
  );
}
