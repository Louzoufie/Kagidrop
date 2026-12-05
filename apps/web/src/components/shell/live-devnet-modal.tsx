"use client";

import {
  useEffect,
  useId,
  useRef,
  type PointerEvent,
  type RefObject,
} from "react";
import { X } from "lucide-react";
import { SecondaryButton } from "@/components/ui/primitives";

interface MatrixRow {
  component: string;
  scope: string;
  mode: string;
  badgeClass: string;
}

const DISCLOSURE_ROWS: readonly MatrixRow[] = [
  {
    component: "Fiber Payment Network",
    scope: "3 fnn nodes, UDT Hold Invoices, 1.5% LSP fee",
    mode: "Live RPC",
    badgeClass: "border-status-positive bg-status-positive-subtle text-status-positive",
  },
  {
    component: "Attestation & Encryption",
    scope: "Zero-Retention RAM worker, Ed25519 manifest, WebCrypto AES-GCM",
    mode: "Live Crypto",
    badgeClass: "border-status-positive bg-status-positive-subtle text-status-positive",
  },
  {
    component: "Settlement Chain & Faucet",
    scope: "Underlying CKB devnet ledger and test UDT liquidity",
    mode: "Fiber Forge Devnet",
    badgeClass: "border-status-warning-border bg-accent-brass-subtle text-accent-brass",
  },
  {
    component: "Buyer Payment Trigger",
    scope: "1-click Demo Buyer Wallet invoice payment",
    mode: "Demo-Assisted",
    badgeClass: "border-border-strong bg-bg-raised text-text-secondary",
  },
];

export interface LiveDevnetMatrixModalProps {
  id: string;
  isOpen: boolean;
  onClose: () => void;
  triggerRef: RefObject<HTMLButtonElement | null>;
}

function isOutsideElementRect(
  clientX: number,
  clientY: number,
  rect: DOMRect
): boolean {
  return (
    clientX < rect.left ||
    clientX > rect.right ||
    clientY < rect.top ||
    clientY > rect.bottom
  );
}

/**
 * Native top-layer modal disclosing Live vs. Devnet vs. Demo-Assisted boundaries.
 */
export function LiveDevnetMatrixModal({
  id,
  isOpen,
  onClose,
  triggerRef,
}: LiveDevnetMatrixModalProps) {
  const titleId = useId();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const closeButtonRef = useRef<HTMLButtonElement>(null);
  const pointerDownOutsideRef = useRef(false);
  const wasOpenRef = useRef(false);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }

    if ("closedBy" in HTMLDialogElement.prototype) {
      (dialog as HTMLDialogElement & { closedBy?: string }).closedBy = "any";
    }
  }, []);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) {
      return;
    }

    let frameId: number | null = null;

    if (isOpen) {
      if (!dialog.open) {
        dialog.showModal();
      }
      wasOpenRef.current = true;
      frameId = requestAnimationFrame(() => {
        closeButtonRef.current?.focus();
      });
    } else {
      if (dialog.open) {
        dialog.close();
      }
      if (wasOpenRef.current) {
        wasOpenRef.current = false;
        if (document.activeElement !== triggerRef.current) {
          frameId = requestAnimationFrame(() => {
            if (document.activeElement !== triggerRef.current) {
              triggerRef.current?.focus();
            }
          });
        }
      }
    }

    return () => {
      if (frameId !== null) {
        cancelAnimationFrame(frameId);
      }
    };
  }, [isOpen, triggerRef]);

  function handleDialogClose() {
    if (isOpen) {
      onClose();
    }
  }

  function handlePointerDown(event: PointerEvent<HTMLDialogElement>) {
    if ("closedBy" in HTMLDialogElement.prototype) {
      return;
    }
    const dialog = dialogRef.current;
    if (!dialog || event.target !== dialog) {
      pointerDownOutsideRef.current = false;
      return;
    }
    pointerDownOutsideRef.current = isOutsideElementRect(
      event.clientX,
      event.clientY,
      dialog.getBoundingClientRect()
    );
  }

  function handlePointerUp(event: PointerEvent<HTMLDialogElement>) {
    if ("closedBy" in HTMLDialogElement.prototype) {
      return;
    }
    if (!pointerDownOutsideRef.current) {
      return;
    }
    pointerDownOutsideRef.current = false;
    const dialog = dialogRef.current;
    if (
      dialog &&
      event.target === dialog &&
      isOutsideElementRect(
        event.clientX,
        event.clientY,
        dialog.getBoundingClientRect()
      )
    ) {
      onClose();
    }
  }

  return (
    <dialog
      ref={dialogRef}
      id={id}
      data-testid="live-devnet-modal"
      aria-labelledby={titleId}
      className="vault-dialog"
      onClose={handleDialogClose}
      onPointerDown={handlePointerDown}
      onPointerUp={handlePointerUp}
    >
      <div className="bg-bg-surface p-5 sm:p-6">
        <div className="flex items-start justify-between gap-4 border-b border-border-hairline pb-4">
          <div>
            <h2
              id={titleId}
              className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary"
            >
              Live vs. Devnet Component Disclosure
            </h2>
            <p className="mt-1 text-[13px] leading-[1.45] text-text-secondary">
              Execution boundary across Fiber nodes, cryptography, devnet chain, and demo triggers.
            </p>
          </div>
          <button
            ref={closeButtonRef}
            type="button"
            aria-label="Close disclosure modal"
            onClick={onClose}
            className="inline-flex min-h-[44px] min-w-[44px] shrink-0 cursor-pointer items-center justify-center rounded-[6px] border border-border-strong bg-bg-raised text-text-primary transition-colors hover:bg-border-hairline md:min-h-[36px] md:min-w-[36px]"
          >
            <X size={16} strokeWidth={1.5} aria-hidden="true" />
          </button>
        </div>

        <div
          tabIndex={0}
          role="region"
          aria-label="Live versus Devnet disclosure table"
          className="mt-4 overflow-x-auto rounded-[8px] border border-border-hairline bg-bg-deep"
        >
          <table className="w-full border-collapse text-left text-[13px]">
            <caption className="visually-hidden">
              Live, Devnet, and Demo-Assisted execution breakdown for KagiDrop
            </caption>
            <thead>
              <tr className="border-b border-border-hairline bg-bg-deep text-[12px] font-medium text-text-secondary">
                <th scope="col" className="px-4 py-3 font-medium">
                  Component
                </th>
                <th scope="col" className="px-4 py-3 font-medium">
                  Runtime scope
                </th>
                <th scope="col" className="px-4 py-3 text-right font-medium">
                  Mode
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border-hairline">
              {DISCLOSURE_ROWS.map((row) => (
                <tr key={row.component}>
                  <td className="px-4 py-3 align-top font-medium text-text-primary">
                    {row.component}
                  </td>
                  <td className="px-4 py-3 align-top text-text-secondary">
                    {row.scope}
                  </td>
                  <td className="px-4 py-3 text-right align-top">
                    <span
                      className={`inline-flex whitespace-nowrap rounded-[4px] border px-2 py-0.5 font-mono text-[12px] leading-[1.35] ${row.badgeClass}`}
                    >
                      {row.mode}
                    </span>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>

        <div className="mt-5 flex items-center justify-between gap-3 border-t border-border-hairline pt-4">
          <span className="font-mono text-[12px] text-text-muted">
            Network currency: Fibt (Devnet)
          </span>
          <SecondaryButton onClick={onClose}>Close</SecondaryButton>
        </div>
      </div>
    </dialog>
  );
}
