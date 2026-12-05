import { connection } from "next/server";
import { Activity } from "lucide-react";
import { Skeleton, StatusBanner } from "@/components/ui/primitives";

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
          3-node Fiber Forge topology, cumulative LSP fee accounting, and demo channel controls.
        </p>
      </div>

      <div className="mt-6">
        <StatusBanner
          variant="warning"
          title="Telemetry shell ready"
        >
          <p className="text-[13px] text-text-secondary">
            Live fnn node balances, settlement KPIs, and demo timeout simulation controls arrive in Epic 5.
          </p>
        </StatusBanner>
      </div>

      <section
        aria-label="Topology strip placeholders"
        className="mt-6 grid grid-cols-1 gap-4 md:grid-cols-3"
      >
        <Skeleton className="h-28 w-full rounded-[12px]" />
        <Skeleton className="h-28 w-full rounded-[12px]" />
        <Skeleton className="h-28 w-full rounded-[12px]" />
      </section>

      <section
        aria-label="KPI summary placeholders"
        className="mt-6 grid grid-cols-1 gap-4 md:grid-cols-3"
      >
        <Skeleton className="h-24 w-full rounded-[12px]" />
        <Skeleton className="h-24 w-full rounded-[12px]" />
        <Skeleton className="h-24 w-full rounded-[12px]" />
      </section>

      <section
        aria-label="Atomic drops table placeholder"
        className="mt-6 rounded-[12px] border border-border-hairline bg-bg-surface p-5"
      >
        <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
          Recent atomic drops
        </h2>
        <Skeleton className="mt-4 h-52 w-full" />
      </section>
    </main>
  );
}
