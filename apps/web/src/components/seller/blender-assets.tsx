import {
  Ban,
  Clock,
  FileLock2,
  KeyRound,
  Lock,
  LockOpen,
  ShieldCheck,
  type LucideIcon,
} from "lucide-react";
import type { DropStatus } from "@/lib/api-client";

export interface AtomicFlowVisualProps {
  filename?: string;
  fileSizeLabel?: string;
  netUdtLabel?: string;
  buyerTotalLabel?: string;
}

interface FlowStageItem {
  id: string;
  title: string;
  meta: string;
  icon: LucideIcon;
  iconBoxClass: string;
  metaClass: string;
  subline?: string;
  detail: string;
}

/**
 * Right-column architectural diagram explaining KagiDrop's 3-step zero-retention
 * upload, Fiber Hold Invoice escrow, local decryption, and `#s` URL split.
 */
export function BlenderHeroSlot({
  filename,
  fileSizeLabel,
  netUdtLabel,
  buyerTotalLabel,
}: AtomicFlowVisualProps) {
  const fileSummary = filename
    ? `${filename}${fileSizeLabel ? ` · ${fileSizeLabel}` : ""}`
    : undefined;

  const stages: FlowStageItem[] = [
    {
      id: "attest",
      title: "Encrypt & sign in RAM",
      meta: "AES-256",
      icon: FileLock2,
      iconBoxClass: "border-border-strong bg-bg-raised text-text-primary",
      metaClass: "text-text-muted",
      subline: fileSummary,
      detail: filename
        ? "Watermarked preview created, plaintext discarded"
        : "Watermarked preview created, plaintext never saved to disk",
    },
    {
      id: "hold",
      title: "Lock via Fiber Hold Invoice",
      meta: buyerTotalLabel ? `${buyerTotalLabel} UDT` : "Net + 1.5%",
      icon: KeyRound,
      iconBoxClass: "border-accent-brass bg-accent-brass-subtle text-accent-brass",
      metaClass: "text-accent-brass",
      detail: netUdtLabel
        ? `You receive ${netUdtLabel} UDT net · 1.5% Fiber LSP fee`
        : "Buyer verifies preview and locks funds before key release",
    },
    {
      id: "settle",
      title: "Settle & decrypt locally",
      meta: "SHA-256",
      icon: ShieldCheck,
      iconBoxClass:
        "border-status-positive bg-status-positive-subtle text-status-positive",
      metaClass: "text-status-positive",
      detail: "Payment reveals key K so Buyer decrypts locally with K + #s",
    },
  ];

  return (
    <section
      aria-label="KagiDrop atomic delivery flow"
      className="flex flex-col rounded-[12px] border border-border-hairline bg-bg-surface p-5"
    >
      <ol className="flex flex-col">
        {stages.map((stage, index) => {
          const StageIcon = stage.icon;
          const isLast = index === stages.length - 1;
          return (
            <li key={stage.id} className="flex items-stretch gap-3">
              <div className="flex w-8 shrink-0 flex-col items-center">
                <div
                  className={`flex h-8 w-8 shrink-0 items-center justify-center rounded-[6px] border ${stage.iconBoxClass}`}
                >
                  <StageIcon size={16} strokeWidth={1.5} aria-hidden="true" />
                </div>
                {!isLast ? (
                  <span
                    aria-hidden="true"
                    className="my-1 w-px flex-1 bg-border-hairline"
                  />
                ) : null}
              </div>

              <div className={`min-w-0 flex-1 ${isLast ? "" : "pb-4"}`}>
                <div className="flex items-baseline justify-between gap-2">
                  <span className="text-[14px] font-medium leading-[1.35] text-text-primary">
                    {stage.title}
                  </span>
                  <span
                    className={`shrink-0 font-mono text-[12px] font-medium ${stage.metaClass}`}
                  >
                    {stage.meta}
                  </span>
                </div>
                {stage.subline ? (
                  <p
                    className="mt-1 truncate font-mono text-[12px] text-text-primary"
                    title={filename}
                  >
                    {stage.subline}
                  </p>
                ) : null}
                <p className="mt-1 text-[12px] leading-[1.45] text-text-secondary">
                  {stage.detail}
                </p>
              </div>
            </li>
          );
        })}
      </ol>

      <div className="mt-4 border-t border-border-hairline pt-4">
        <p className="text-[12px] font-medium text-text-secondary">
          Zero-knowledge link split
        </p>
        <div className="mt-2 rounded-[8px] border border-border-strong bg-bg-deep p-3">
          <p className="break-all font-mono text-[12px] leading-[1.45]">
            <span className="text-text-secondary">/d/kd_01JE…</span>
            <span className="font-medium text-accent-brass">
              #s=k9P2mV8xQ4rT7nB1wZ5cAA
            </span>
          </p>
          <div className="mt-2 grid grid-cols-1 gap-2 border-t border-border-hairline pt-2 text-[12px] sm:grid-cols-2">
            <span className="text-text-muted">
              Server stores ciphertext ID only
            </span>
            <span className="text-text-secondary sm:text-right">
              <span className="font-mono text-accent-brass">#s</span> stays in
              browser fragment
            </span>
          </div>
        </div>
      </div>
    </section>
  );
}

export const AtomicFlowVisual = BlenderHeroSlot;

const VIGNETTE_STATE_MAP: Record<
  DropStatus,
  {
    icon: LucideIcon;
    tileClasses: string;
    heading: string;
    description: string;
  }
> = {
  Pending: {
    icon: Lock,
    tileClasses: "border-border-strong bg-bg-raised text-text-secondary",
    heading: "Vault Locked · Awaiting Buyer payment",
    description:
      "Encrypted package stays locked until atomic settlement completes.",
  },
  Held: {
    icon: KeyRound,
    tileClasses: "border-accent-brass bg-accent-brass-subtle text-accent-brass",
    heading: "Vault Locked · Payment Reserved",
    description:
      "Buyer funds are reserved in flight and awaiting final settlement verification.",
  },
  Settled: {
    icon: LockOpen,
    tileClasses:
      "border-status-positive bg-status-positive-subtle text-status-positive",
    heading: "Vault Unlocked · Settled",
    description:
      "Settlement is complete and the decryption key was delivered to the Buyer.",
  },
  Cancelled: {
    icon: Ban,
    tileClasses: "border-border-hairline bg-bg-raised text-text-muted",
    heading: "Vault Closed · Cancelled",
    description: "Drop was cancelled cleanly and zero funds were settled.",
  },
  Expired: {
    icon: Clock,
    tileClasses:
      "border-status-warning-border bg-accent-brass-subtle text-accent-brass",
    heading: "Vault Locked · Expired",
    description: "The 24-hour invoice window elapsed before settlement.",
  },
};

/**
 * Semantic vault state indicator paired with explicit non-color status copy
 * (`DESIGN.md` / `EXPERIENCE.md`). Preserves `data-testid="blender-state-vignette"`.
 */
export function BlenderStateVignette({ status }: { status: DropStatus }) {
  const cfg = VIGNETTE_STATE_MAP[status];
  const StatusIcon = cfg.icon;

  return (
    <div
      data-testid="blender-state-vignette"
      className="flex items-center gap-4 rounded-[12px] border border-border-hairline bg-bg-surface p-4"
    >
      <div
        className={`flex h-12 w-12 shrink-0 items-center justify-center rounded-[8px] border ${cfg.tileClasses}`}
      >
        <StatusIcon size={18} strokeWidth={1.5} aria-hidden="true" />
      </div>
      <div className="min-w-0 flex-1">
        <p className="text-[14px] font-medium leading-[1.35] text-text-primary">
          {cfg.heading}
        </p>
        <p className="mt-1 text-[12px] leading-[1.4] text-text-secondary">
          {cfg.description}
        </p>
      </div>
    </div>
  );
}
