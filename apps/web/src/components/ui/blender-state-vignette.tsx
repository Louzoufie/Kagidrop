import {
  Ban,
  Clock,
  KeyRound,
  Lock,
  LockOpen,
  ShieldAlert,
  type LucideIcon,
} from "lucide-react";
import type { DropStatus } from "@/lib/api-client";

export interface BlenderStateVignetteProps {
  status: DropStatus;
  unlocked?: boolean;
  errorState?: boolean;
  heading?: string;
  description?: string;
}

interface VignetteVisual {
  icon: LucideIcon;
  tileClasses: string;
  heading: string;
  description: string;
}

const VIGNETTE_STATE_MAP: Record<DropStatus, VignetteVisual> = {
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

function resolveVignetteVisual(
  status: DropStatus,
  unlocked: boolean | undefined,
  errorState: boolean | undefined
): VignetteVisual {
  if (errorState) {
    return {
      icon: ShieldAlert,
      tileClasses:
        "border-status-destructive bg-status-destructive-subtle text-status-destructive-ink",
      heading: "Vault Locked · Verification failed",
      description:
        "Cryptographic verification failed; encrypted payload was not saved.",
    };
  }

  if (status === "Settled" && unlocked === false) {
    return {
      icon: Lock,
      tileClasses:
        "border-accent-brass bg-accent-brass-subtle text-accent-brass",
      heading: "Vault Locked · Awaiting local decryption",
      description:
        "Settlement succeeded. Provide #s and run local WebCrypto verification to unlock.",
    };
  }

  if (status === "Settled" && unlocked === true) {
    return {
      icon: LockOpen,
      tileClasses:
        "border-status-positive bg-status-positive-subtle text-status-positive",
      heading: "Vault Unlocked · Decrypted locally",
      description:
        "AES-256-GCM decrypted and SHA-256 verified inside your browser.",
    };
  }

  return VIGNETTE_STATE_MAP[status];
}

/**
 * Semantic vault state indicator paired with explicit non-color status copy
 * (`DESIGN.md` / `EXPERIENCE.md`). Preserves `data-testid="blender-state-vignette"`.
 */
export function BlenderStateVignette({
  status,
  unlocked,
  errorState,
  heading,
  description,
}: BlenderStateVignetteProps) {
  const cfg = resolveVignetteVisual(status, unlocked, errorState);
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
          {heading ?? cfg.heading}
        </p>
        <p className="mt-1 text-[12px] leading-[1.4] text-text-secondary">
          {description ?? cfg.description}
        </p>
      </div>
    </div>
  );
}
