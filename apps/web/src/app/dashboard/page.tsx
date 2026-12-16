import type { Metadata } from "next";
import { connection } from "next/server";
import { Activity } from "lucide-react";
import { DashboardConsole } from "@/components/dashboard/dashboard-console";

export const metadata: Metadata = {
  title: "LSP Telemetry & Demo Ops | KagiDrop",
  description:
    "Live 3-node private CKB devnet (fibt) Fiber topology, cumulative 1.5% LSP fee accounting, recent Atomic Drops, and demo refund controls.",
};

export default async function DashboardPage() {
  await connection();

  return (
    <main
      id="main-content"
      tabIndex={-1}
      className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
    >
      <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
        <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
          <Activity
            size={16}
            strokeWidth={1.5}
            className="text-accent-brass"
            aria-hidden="true"
          />
          <span>Network Operations</span>
        </div>
        <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
          LSP Telemetry &amp; Demo Ops
        </h1>
        <p className="max-w-2xl text-[14px] leading-[1.5] text-text-secondary">
          3-node private CKB devnet (fibt) Fiber topology, cumulative LSP fee accounting, and demo channel controls
        </p>
      </div>

      <DashboardConsole />
    </main>
  );
}
