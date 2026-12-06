"use client";

import { useCallback, useEffect, useMemo, useState } from "react";
import Link from "next/link";
import { FileQuestion, Lock, RefreshCw, ShieldAlert } from "lucide-react";
import {
  PRIMARY_BUTTON_CLASSES,
  SECONDARY_BUTTON_CLASSES,
  SecondaryButton,
  Skeleton,
  StatusBanner,
} from "@/components/ui/primitives";
import {
  fetchPublicDrop,
  SellerApiError,
  type PublicDropMetadataDto,
} from "@/lib/api-client";
import { formatFileSize } from "@/lib/file-validation";
import {
  verifyManifest,
  type ManifestVerificationResult,
} from "@/lib/manifest";
import { extractSaltFromHash, parseSaltBase64Url } from "@/lib/salt";
import { HdWatermarkModal } from "./hd-watermark-modal";
import {
  formatBuyerExpiryLabel,
  HoldInvoiceCard,
} from "./hold-invoice-card";
import { ManifestDrawer } from "./manifest-drawer";
import { MissingSaltGuard } from "./missing-salt-guard";
import { TrustBadgesRow } from "./trust-badges-row";
import { ViralFooter } from "./viral-footer";
import { ZipTreeInspector } from "./zip-tree-inspector";

export interface BuyerDeliveryVaultProps {
  dropId: string;
}

type VaultLoadState =
  | { phase: "loading" }
  | { phase: "not-found" }
  | { phase: "error"; message: string }
  | {
      phase: "ready";
      drop: PublicDropMetadataDto;
      verification: ManifestVerificationResult;
    };

/**
 * Client orchestrator for `/d/[id]#s=...`:
 * - Hydrates `GET /api/drops/:id` (`no-store`) with `AbortController` cleanup
 * - Extracts `#s` strictly from `window.location.hash` (never transmitted to server)
 * - Verifies `worker_pubkey_ed25519` + RFC 8785 JCS + strict Ed25519 signature locally
 * - Enforces fail-closed `404`, `5xx`/network retry, tampered manifest lock, and `MissingSaltGuard`
 */
export function BuyerDeliveryVault({ dropId }: BuyerDeliveryVaultProps) {
  const [state, setState] = useState<VaultLoadState>({ phase: "loading" });
  const [retryToken, setRetryToken] = useState(0);
  const [urlHash, setUrlHash] = useState("");
  const [hashChecked, setHashChecked] = useState(false);
  const [manualSaltInput, setManualSaltInput] = useState("");
  const [demoPayNotice, setDemoPayNotice] = useState<string | null>(null);
  const [nowSec, setNowSec] = useState(() => Math.floor(Date.now() / 1000));

  useEffect(() => {
    const syncHash = () => {
      setUrlHash(window.location.hash);
      setHashChecked(true);
    };

    setManualSaltInput("");
    syncHash();
    window.addEventListener("hashchange", syncHash);
    window.addEventListener("popstate", syncHash);
    return () => {
      window.removeEventListener("hashchange", syncHash);
      window.removeEventListener("popstate", syncHash);
    };
  }, [dropId]);

  useEffect(() => {
    let active = true;
    const controller = new AbortController();

    setState({ phase: "loading" });
    setDemoPayNotice(null);

    async function loadAndVerify() {
      try {
        const dto = await fetchPublicDrop({
          dropId,
          signal: controller.signal,
        });
        if (!active || controller.signal.aborted) {
          return;
        }

        const verification = await verifyManifest({
          manifest: dto.manifest,
          dropMeta: {
            expected_drop_id: dropId,
            drop_id: dto.drop_id,
            net_udt_base: dto.net_udt_base,
            fee_base: dto.fee_base,
            buyer_total_base: dto.buyer_total_base,
            expires_at: dto.expires_at,
          },
        });
        if (!active || controller.signal.aborted) {
          return;
        }

        setNowSec(Math.floor(Date.now() / 1000));
        setState({ phase: "ready", drop: dto, verification });
      } catch (err) {
        if (!active || controller.signal.aborted) {
          return;
        }
        if (err instanceof SellerApiError && err.status === 404) {
          setState({ phase: "not-found" });
          return;
        }
        const message =
          err instanceof SellerApiError
            ? err.message
            : "Unable to reach the KagiDrop server. Check your connection and retry.";
        setState({ phase: "error", message });
      }
    }

    void loadAndVerify();

    return () => {
      active = false;
      controller.abort();
    };
  }, [dropId, retryToken]);

  const activeStatus = state.phase === "ready" ? state.drop.status : null;
  const activeExpiresAt = state.phase === "ready" ? state.drop.expires_at : null;
  useEffect(() => {
    if (
      (activeStatus !== "Pending" && activeStatus !== "Held") ||
      activeExpiresAt === null ||
      !Number.isFinite(activeExpiresAt) ||
      nowSec >= activeExpiresAt
    ) {
      return;
    }

    const remainingMs = (activeExpiresAt - nowSec) * 1000;
    const delayMs =
      remainingMs <= 30_000 ? Math.max(250, remainingMs + 250) : 30_000;

    const timer = window.setTimeout(() => {
      setNowSec(Math.floor(Date.now() / 1000));
    }, delayMs);

    return () => window.clearTimeout(timer);
  }, [activeStatus, activeExpiresAt, nowSec]);

  const hashSalt = useMemo(() => extractSaltFromHash(urlHash), [urlHash]);
  const manualSalt = useMemo(
    () => parseSaltBase64Url(manualSaltInput.trim()),
    [manualSaltInput]
  );
  const effectiveSalt = hashSalt.ok ? hashSalt : manualSalt;
  const showSaltGuard = hashChecked && !hashSalt.ok;

  const handleRetry = useCallback(() => {
    setRetryToken((prev) => prev + 1);
  }, []);

  const handleDemoPay = useCallback(() => {
    setDemoPayNotice(
      "Mode B Demo Buyer Wallet trigger activates in Story 3.5. Copy the Hold Invoice or scan the QR above to settle from an external Fiber wallet."
    );
  }, []);

  if (state.phase === "loading") {
    return (
      <>
        <main
          id="main-content"
          tabIndex={-1}
          aria-busy="true"
          className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
        >
          <h1 className="visually-hidden">Loading Atomic Drop delivery</h1>
          <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
            <Skeleton className="h-4 w-28" />
            <Skeleton className="h-7 w-72 max-w-full" />
            <Skeleton className="h-4 w-56 max-w-full" />
          </div>

          <div className="mt-6 grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
            <div className="space-y-4 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
              <Skeleton className="h-8 w-full max-w-md" />
              <Skeleton className="h-72 w-full" />
              <Skeleton className="h-11 w-full" />
            </div>
            <div className="space-y-4 bg-bg-deep p-5 sm:p-6">
              <Skeleton className="h-20 w-full" />
              <Skeleton className="h-32 w-full" />
              <Skeleton className="h-11 w-full" />
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  if (state.phase === "not-found") {
    return (
      <>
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
              <span className="font-mono">404 · Drop unavailable</span>
            </div>
            <h1 className="mt-3 text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
              Drop not found or expired
            </h1>
            <p className="mt-2 text-[14px] leading-[1.5] text-text-secondary">
              Drop{" "}
              <span className="break-all font-mono text-text-primary">
                {dropId}
              </span>{" "}
              does not exist or was purged after the 7-day retention TTL.
            </p>
            <div className="mt-6 flex flex-wrap items-center gap-3">
              <Link href="/" className={PRIMARY_BUTTON_CLASSES}>
                Create a new Atomic Drop
              </Link>
              <Link href="/dashboard" className={SECONDARY_BUTTON_CLASSES}>
                Open LSP Dashboard
              </Link>
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  if (state.phase === "error") {
    return (
      <>
        <main
          id="main-content"
          tabIndex={-1}
          className="mx-auto max-w-[1360px] px-4 py-10 md:px-6"
        >
          <div className="max-w-2xl space-y-5">
            <div className="space-y-1">
              <h1 className="text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
                Unable to load Atomic Drop
              </h1>
              <p className="break-all font-mono text-[12px] text-text-muted">
                Drop ID: {dropId}
              </p>
            </div>

            <StatusBanner
              variant="destructive"
              role="alert"
              title="Metadata fetch failed"
            >
              <p className="text-[13px] leading-[1.45]">{state.message}</p>
            </StatusBanner>

            <div className="flex flex-wrap items-center gap-3">
              <SecondaryButton onClick={handleRetry}>
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Retry</span>
              </SecondaryButton>
              <Link href="/" className={SECONDARY_BUTTON_CLASSES}>
                Return to Seller Studio
              </Link>
            </div>
          </div>
        </main>
        <ViralFooter />
      </>
    );
  }

  const { drop, verification } = state;
  const manifestVerified = verification.ok;
  const { manifest } = drop;
  const expiryLabel = formatBuyerExpiryLabel(drop.status, drop.expires_at, nowSec);
  const typeSummary =
    manifest.file_type === "zip"
      ? `ZIP · ${manifest.zip_entries_count} entries`
      : manifest.file_type.toUpperCase();

  return (
    <>
      <main
        id="main-content"
        tabIndex={-1}
        className="mx-auto max-w-[1360px] px-4 py-8 md:px-6"
      >
        {/* Header Summary */}
        <div className="flex flex-col gap-2 border-b border-border-hairline pb-6">
          <div className="flex items-center gap-2 text-[12px] font-medium text-text-secondary">
            {manifestVerified ? (
              <Lock
                size={16}
                strokeWidth={1.5}
                className="text-accent-brass"
                aria-hidden="true"
              />
            ) : (
              <ShieldAlert
                size={18}
                strokeWidth={1.5}
                className="text-status-destructive"
                aria-hidden="true"
              />
            )}
            <span>
              {manifestVerified
                ? "Verified Atomic Drop"
                : "Attestation verification failed"}
            </span>
          </div>

          <h1 className="break-words [overflow-wrap:anywhere] text-[24px] font-medium leading-[1.2] tracking-[-0.02em] text-text-primary">
            {manifestVerified ? manifest.filename : "Unverified drop package"}
          </h1>

          {manifestVerified ? (
            <p className="min-w-0 break-words font-mono text-[13px] text-text-secondary">
              {formatFileSize(manifest.plaintext_size_bytes)} · {typeSummary} ·{" "}
              {expiryLabel}
            </p>
          ) : (
            <p className="min-w-0 break-all font-mono text-[12px] text-text-muted">
              Drop ID: {drop.drop_id}
            </p>
          )}
        </div>

        {!manifestVerified ? (
          <div className="mt-6">
            <StatusBanner
              variant="destructive"
              role="alert"
              title="Manifest verification failed — payment and preview blocked"
            >
              <p className="text-[13px] leading-[1.45]">
                {verification.message} Do not pay or download files from an unverified manifest.
              </p>
            </StatusBanner>
          </div>
        ) : null}

        <div className="mt-6 grid grid-cols-1 overflow-hidden rounded-[12px] border border-border-hairline bg-bg-canvas lg:grid-cols-[minmax(0,1.25fr)_minmax(0,1fr)]">
          {/* Left Column: Trust Badges, Verifiable Preview, Collapsed Manifest Drawer */}
          <div className="flex flex-col gap-5 border-b border-border-hairline p-5 sm:p-6 lg:border-r lg:border-b-0">
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              Pre-payment inspection
            </h2>

            {manifestVerified ? (
              <>
                <TrustBadgesRow />

                {manifest.file_type === "zip" ? (
                  <ZipTreeInspector
                    entries={manifest.zip_entries}
                    totalCount={manifest.zip_entries_count}
                  />
                ) : (
                  <HdWatermarkModal
                    previewUrl={drop.preview_url}
                    filename={manifest.filename}
                  />
                )}
              </>
            ) : (
              <div className="rounded-[8px] border border-status-destructive bg-status-destructive-subtle p-4 text-[13px] leading-[1.5] text-status-destructive-ink">
                Trust badges, preview image, and archive tree are suppressed because the Attestation Manifest signature or pinned key check failed.
              </div>
            )}

            <ManifestDrawer manifest={manifest} verification={verification} />
          </div>

          {/* Right Column: Salt Guard, UDT Hold Invoice & Pay */}
          <aside
            aria-label="Settlement and payment verification"
            className="flex flex-col gap-4 bg-bg-deep p-5 sm:p-6"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              UDT Hold Invoice
            </h2>

            {manifestVerified && drop.status === "Cancelled" ? (
              <StatusBanner
                variant="destructive"
                role="alert"
                title="Atomic Drop cancelled"
              >
                <p className="text-[13px] leading-[1.45]">
                  This Hold Invoice was cancelled and 100% of any locked UDT remains safely in the Buyer channel.
                </p>
              </StatusBanner>
            ) : manifestVerified &&
              (drop.status === "Expired" ||
                (drop.status === "Pending" && drop.expires_at <= nowSec)) ? (
              <StatusBanner
                variant="warning"
                role="status"
                title="Hold Invoice expired"
              >
                <p className="text-[13px] leading-[1.45]">
                  The 24-hour invoice window elapsed before settlement. Ask the Seller to reissue or recreate the drop.
                </p>
              </StatusBanner>
            ) : manifestVerified && drop.status === "Held" ? (
              <StatusBanner
                variant="warning"
                role="status"
                title="Payment locked in flight"
              >
                <p className="text-[13px] leading-[1.45]">
                  A Fiber TLC is currently held for this invoice while settlement finalizes.
                </p>
              </StatusBanner>
            ) : manifestVerified && drop.status === "Settled" ? (
              <StatusBanner
                variant="positive"
                role="status"
                title="Hold Invoice settled"
              >
                <p className="text-[13px] leading-[1.45]">
                  Preimage revealed. Browser WebCrypto decryption and local download activate in Story 3.5.
                </p>
              </StatusBanner>
            ) : null}

            {manifestVerified &&
            showSaltGuard &&
            drop.status !== "Cancelled" &&
            drop.status !== "Expired" &&
            !(drop.status === "Pending" && drop.expires_at <= nowSec) ? (
              <MissingSaltGuard
                dropId={drop.drop_id}
                filename={manifest.filename}
                dropStatus={drop.status}
                hashReason={hashSalt.ok ? "missing" : hashSalt.reason}
                manualSaltValue={manualSaltInput}
                manualSaltResult={manualSalt}
                onManualSaltChange={setManualSaltInput}
              />
            ) : null}

            <HoldInvoiceCard
              netUdtBase={drop.net_udt_base}
              feeBase={drop.fee_base}
              buyerTotalBase={drop.buyer_total_base}
              holdInvoice={drop.hold_invoice}
              expiresAt={drop.expires_at}
              nowSec={nowSec}
              status={drop.status}
              manifestVerified={manifestVerified}
              saltValid={effectiveSalt.ok}
              onDemoPay={handleDemoPay}
              demoPayNotice={demoPayNotice}
            />

            <div className="flex flex-wrap items-center justify-between gap-2 border-t border-border-hairline pt-3 text-[12px] text-text-muted">
              <span>#s fragment read client-side only</span>
              <span className="font-mono">
                {manifestVerified ? "Ed25519 verified" : "Verification failed"}
              </span>
            </div>
          </aside>
        </div>
      </main>
      <ViralFooter />
    </>
  );
}
