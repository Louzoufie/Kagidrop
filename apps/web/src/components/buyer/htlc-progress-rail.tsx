"use client";

import { AlertCircle, Ban, Check, Clock } from "lucide-react";
import { motion } from "motion/react";
import type { DropStatus } from "@/lib/api-client";

export type HtlcDecryptionPhase = "idle" | "decrypting" | "decrypted" | "failed";

export interface HtlcProgressRailProps {
  status: DropStatus | null;
  wasHeld: boolean;
  decryptionState: HtlcDecryptionPhase;
  isLocallyExpired?: boolean;
}

type StepVisualState =
  | "done"
  | "active"
  | "cancelled"
  | "expired"
  | "failed"
  | "waiting";

const STEP_LABELS = [
  "1. Created",
  "2. HTLC Locked",
  "3. Settled (Preimage K)",
  "4. Decrypted Locally",
] as const;

const STEP_TAG_TEXT: Record<StepVisualState, string> = {
  done: "Done",
  active: "Active",
  cancelled: "Cancelled",
  expired: "Expired",
  failed: "Failed",
  waiting: "Waiting",
};

const STEP_HIGHLIGHT_BORDER: Record<StepVisualState, string> = {
  done: "border-status-positive",
  active: "border-accent-brass",
  cancelled: "border-status-destructive",
  expired: "border-status-warning-border",
  failed: "border-status-destructive",
  waiting: "border-border-hairline",
};

function resolveRailState({
  status,
  wasHeld,
  decryptionState,
  isLocallyExpired,
}: HtlcProgressRailProps): {
  steps: [StepVisualState, StepVisualState, StepVisualState, StepVisualState];
  currentStepIndex: number;
} {
  const effectiveStatus =
    status === "Pending" && isLocallyExpired ? "Expired" : status;

  if (effectiveStatus === null || effectiveStatus === "Pending") {
    return {
      steps: ["active", "waiting", "waiting", "waiting"],
      currentStepIndex: 0,
    };
  }

  if (effectiveStatus === "Held") {
    return {
      steps: ["done", "active", "waiting", "waiting"],
      currentStepIndex: 1,
    };
  }

  if (effectiveStatus === "Settled") {
    if (decryptionState === "decrypted") {
      return {
        steps: ["done", "done", "done", "done"],
        currentStepIndex: 3,
      };
    }
    if (decryptionState === "failed") {
      return {
        steps: ["done", "done", "done", "failed"],
        currentStepIndex: 3,
      };
    }
    return {
      steps: ["done", "done", "done", "active"],
      currentStepIndex: 3,
    };
  }

  const closedState: StepVisualState =
    effectiveStatus === "Cancelled" ? "cancelled" : "expired";

  if (wasHeld) {
    return {
      steps: ["done", closedState, "waiting", "waiting"],
      currentStepIndex: 1,
    };
  }

  return {
    steps: [closedState, "waiting", "waiting", "waiting"],
    currentStepIndex: 0,
  };
}

function renderStepBadge(stepIndex: number, state: StepVisualState) {
  if (state === "done") {
    return (
      <span
        aria-hidden="true"
        className="relative z-10 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-status-positive bg-status-positive-subtle text-status-positive"
      >
        <Check size={14} strokeWidth={1.5} aria-hidden="true" />
      </span>
    );
  }

  if (state === "active") {
    return (
      <span
        aria-hidden="true"
        className="relative z-10 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-accent-brass bg-accent-brass font-mono text-[12px] font-medium text-accent-brass-ink"
      >
        {stepIndex + 1}
      </span>
    );
  }

  if (state === "cancelled" || state === "failed") {
    const Icon = state === "cancelled" ? Ban : AlertCircle;
    return (
      <span
        aria-hidden="true"
        className="relative z-10 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-status-destructive bg-status-destructive-subtle text-status-destructive-ink"
      >
        <Icon size={14} strokeWidth={1.5} aria-hidden="true" />
      </span>
    );
  }

  if (state === "expired") {
    return (
      <span
        aria-hidden="true"
        className="relative z-10 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-status-warning-border bg-accent-brass-subtle text-accent-brass"
      >
        <Clock size={14} strokeWidth={1.5} aria-hidden="true" />
      </span>
    );
  }

  return (
    <span
      aria-hidden="true"
      className="relative z-10 inline-flex h-6 w-6 shrink-0 items-center justify-center rounded-[4px] border border-border-strong bg-bg-raised font-mono text-[12px] text-text-muted"
    >
      {stepIndex + 1}
    </span>
  );
}

/**
 * Sticky full-width 4-step HTLC / TLC settlement rail (`UX-DR8`, `UX-DR12`, `AC #1`).
 * Pairs non-color icons + explicit state tags with `aria-current="step"` and `motion/react` `layoutId`.
 */
export function HtlcProgressRail(props: HtlcProgressRailProps) {
  const { steps, currentStepIndex } = resolveRailState(props);

  return (
    <section
      aria-label="HTLC settlement stages"
      className="sticky top-14 z-30 border-b border-border-hairline bg-bg-deep"
    >
      <ol
        data-testid="htlc-progress-rail"
        className="mx-auto grid max-w-[1360px] grid-cols-2 gap-2 px-4 py-2 min-[820px]:grid-cols-4 min-[820px]:py-3 md:px-6"
      >
        {STEP_LABELS.map((label, index) => {
          const stepState = steps[index];
          const isCurrent = index === currentStepIndex;

          const containerClasses =
            stepState === "done" || stepState === "active"
              ? "border-border-hairline bg-bg-surface text-text-primary"
              : stepState === "cancelled" || stepState === "failed"
                ? "border-border-hairline bg-bg-surface text-status-destructive-ink"
                : stepState === "expired"
                  ? "border-border-hairline bg-bg-surface text-text-primary"
                  : "border-border-hairline bg-bg-surface text-text-muted";

          const tagClasses =
            stepState === "done"
              ? "text-status-positive"
              : stepState === "active" || stepState === "expired"
                ? "text-accent-brass"
                : stepState === "cancelled" || stepState === "failed"
                  ? "text-status-destructive-ink"
                  : "text-text-muted";

          return (
            <li
              key={label}
              data-testid={`htlc-step-${index + 1}`}
              aria-current={isCurrent ? "step" : undefined}
              className={`relative flex min-h-10 items-center gap-2 rounded-[6px] border px-3 py-2 transition-colors ${containerClasses}`}
            >
              {isCurrent ? (
                <motion.span
                  layoutId="htlc-active-highlight"
                  aria-hidden="true"
                  transition={{ duration: 0.24, ease: [0.22, 1, 0.36, 1] }}
                  className={`pointer-events-none absolute -inset-px rounded-[6px] border ${STEP_HIGHLIGHT_BORDER[stepState]}`}
                />
              ) : null}

              {renderStepBadge(index, stepState)}

              <div className="relative z-10 flex min-w-0 flex-1 flex-col min-[980px]:flex-row min-[980px]:items-center min-[980px]:justify-between min-[980px]:gap-2">
                <span className="text-[12px] font-medium leading-[1.3] min-[980px]:truncate min-[980px]:text-[13px]">
                  {label}
                </span>
                <span className={`shrink-0 font-mono text-[12px] leading-[1.3] ${tagClasses}`}>
                  {STEP_TAG_TEXT[stepState]}
                </span>
              </div>
            </li>
          );
        })}
      </ol>
    </section>
  );
}
