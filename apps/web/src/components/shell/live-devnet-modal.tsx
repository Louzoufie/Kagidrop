"use client";

import { useId, useRef, type RefObject } from "react";
import { X } from "lucide-react";
import { SecondaryButton } from "@/components/ui/primitives";
import { useNativeDialog } from "@/lib/use-native-dialog";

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
    badgeClass:
      "border-status-positive bg-status-positive-subtle text-status-positive",
  },
  {
    component: "Attestation & Encryption",
    scope: "Zero-Retention RAM worker, Ed25519 manifest, WebCrypto AES-GCM",
    mode: "Live Crypto",
    badgeClass:
      "border-status-positive bg-status-positive-subtle text-status-positive",
  },
  {
    component: "Settlement Chain & Faucet",
    scope:
      "Isolated private ckb-devnet (no bootnodes; not public CKB testnet or mainnet Fibb) and test UDT liquidity",
    mode: "Private CKB Devnet",
    badgeClass:
      "border-status-warning-border bg-accent-brass-subtle text-accent-brass",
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
  const closeButtonRef = useRef<HTMLButtonElement>(null);

  const {
    dialogRef,
    handleDialogClose,
    handlePointerDown,
    handlePointerUp,
  } = useNativeDialog({
    isOpen,
    onClose,
    triggerRef,
    initialFocusRef: closeButtonRef,
  });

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
              Execution boundary across Fiber nodes, cryptography, devnet chain, and demo triggers
            </p>
          </div>
          <button
            ref={closeButtonRef}
            type="button"
            aria-label="Close disclosure modal"
            onClick={onClose}
            className="inline-flex min-h-[44px] min-w-[44px] shrink-0 cursor-pointer items-center justify-center rounded-[6px] border border-border-strong bg-bg-raised text-text-primary transition-colors motion-reduce:transition-none hover:bg-border-hairline md:min-h-[36px] md:min-w-[36px]"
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
                <th scope="col" className="px-3 py-3 font-medium sm:px-4">
                  Component
                </th>
                <th scope="col" className="px-3 py-3 font-medium sm:px-4">
                  Runtime scope
                </th>
                <th scope="col" className="px-3 py-3 text-right font-medium sm:px-4">
                  Mode
                </th>
              </tr>
            </thead>
            <tbody className="divide-y divide-border-hairline">
              {DISCLOSURE_ROWS.map((row) => (
                <tr key={row.component}>
                  <td className="px-3 py-3 align-top font-medium text-text-primary sm:px-4">
                    {row.component}
                  </td>
                  <td className="px-3 py-3 align-top text-text-secondary sm:px-4">
                    {row.scope}
                  </td>
                  <td className="px-3 py-3 text-right align-top sm:px-4">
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

        <div className="mt-5 flex flex-col gap-3 border-t border-border-hairline pt-4 sm:flex-row sm:items-center sm:justify-between">
          <p
            data-testid="modal-network-currency"
            className="font-mono text-[12px] leading-[1.45] text-text-muted"
          >
            Network currency: Fibt (fibt... invoices on isolated private ckb-devnet; not public testnet or mainnet Fibb)
          </p>
          <SecondaryButton onClick={onClose} className="shrink-0 self-end sm:self-auto">
            Close
          </SecondaryButton>
        </div>
      </div>
    </dialog>
  );
}
