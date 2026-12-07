"use client";

import { useRef } from "react";
import { Lock, ShieldAlert } from "lucide-react";
import { BlenderStateVignette } from "@/components/ui/blender-state-vignette";
import { StatusBanner } from "@/components/ui/primitives";
import type { DropStatus } from "@/lib/api-client";
import { resolveHoldInvoiceControls } from "@/lib/buyer-vault-state";
import { formatExpiryCountdown } from "@/lib/expiry";
import { formatFileSize } from "@/lib/file-validation";
import {
  BuyerErrorView,
  BuyerLoadingView,
  BuyerNotFoundView,
} from "./buyer-fallback-views";
import { BuyerStatusBanners } from "./buyer-status-banners";
import { HdWatermarkModal } from "./hd-watermark-modal";
import { HoldInvoiceCard } from "./hold-invoice-card";
import {
  HtlcProgressRail,
  type HtlcDecryptionPhase,
} from "./htlc-progress-rail";
import { ManifestDrawer } from "./manifest-drawer";
import { ManualOfflineDecryptDrawer } from "./manual-offline-decrypt-drawer";
import { TrustBadgesRow } from "./trust-badges-row";
import { useAutoDecrypt } from "./use-auto-decrypt";
import { useBuyerDropSession } from "./use-buyer-drop-session";
import { ViralFooter } from "./viral-footer";
import { ZipTreeInspector } from "./zip-tree-inspector";

export interface BuyerDeliveryVaultProps {
  dropId: string;
}

/**
 * Client orchestrator for `/d/[id]#s=...`:
 * - Hydrates `GET /api/drops/:id` (`no-store`) and verifies `Ed25519` + RFC 8785 JCS manifest
 * - Extracts `#s` strictly from `window.location.hash` (never transmitted to server)
 * - Streams live HTLC transitions (`Pending -> Held -> Settled / Cancelled / Expired`) via `lib/sse.ts`
 * - Executes single-flight `POST /api/drops/:id/demo-pay` (`409`/`429`/`502`/`503` guarded)
 * - Runs native `SubtleCrypto` `HKDF-SHA256` + `AES-256-GCM` + `SHA-256` gate and deferred `10s` Blob URL cleanup
 */
export function BuyerDeliveryVault({ dropId }: BuyerDeliveryVaultProps) {
  const onManifestInvalidatedRef = useRef<() => void>(() => {});

  const session = useBuyerDropSession({
    dropId,
    onManifestInvalidated: () => onManifestInvalidatedRef.current(),
  });

  const effectiveSaltStr = session.effectiveSalt.ok
    ? session.effectiveSalt.saltB64url
    : "";

  const decrypt = useAutoDecrypt({
    dropId,
    state: session.state,
    effectiveSaltStr,
    saltValid: session.effectiveSalt.ok,
    applyDropUpdate: session.applyDropUpdate,
  });

  onManifestInvalidatedRef.current = decrypt.resetDecryptState;

  if (session.state.phase === "loading") {
    return <BuyerLoadingView />;
  }

  if (session.state.phase === "not-found") {
    return <BuyerNotFoundView dropId={dropId} />;
  }

  if (session.state.phase === "error") {
    return (
      <BuyerErrorView
        dropId={dropId}
        message={session.state.message}
        onRetry={session.handleRetry}
      />
    );
  }

  const { drop, verification } = session.state;
  const manifestVerified = verification.ok;
  const { manifest } = drop;
  const { isLocallyExpired, isClosedDrop } = resolveHoldInvoiceControls({
    status: drop.status,
    expiresAt: drop.expires_at,
    nowSec: session.nowSec,
    manifestVerified,
    saltValid: session.effectiveSalt.ok,
    isPaying: session.isPaying,
  });

  const railDecryptionPhase: HtlcDecryptionPhase =
    decrypt.decryptState.status === "decrypted"
      ? "decrypted"
      : decrypt.decryptState.status === "failed"
        ? "failed"
        : decrypt.decryptState.status === "decrypting"
          ? "decrypting"
          : "idle";

  const effectiveRailStatus: DropStatus =
    decrypt.decryptState.status === "decrypted" ? "Settled" : drop.status;

  const expiryLabel = formatExpiryCountdown(
    drop.status,
    drop.expires_at,
    session.nowSec
  );
  const typeSummary =
    manifest.file_type === "zip"
      ? `ZIP · ${manifest.zip_entries_count} entries`
      : manifest.file_type.toUpperCase();

  const vignetteUnlocked = decrypt.decryptState.status === "decrypted";
  const vignetteError =
    !manifestVerified ||
    (decrypt.decryptState.status === "failed" &&
      decrypt.decryptState.source === "auto");

  return (
    <>
      <HtlcProgressRail
        status={manifestVerified ? effectiveRailStatus : null}
        wasHeld={manifestVerified ? session.wasHeld : false}
        decryptionState={manifestVerified ? railDecryptionPhase : "idle"}
        isLocallyExpired={
          manifestVerified &&
          isLocallyExpired &&
          decrypt.decryptState.status !== "decrypted"
        }
      />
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
                {verification.message} Do not pay or download files from an
                unverified manifest.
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
                Trust badges, preview image, and archive tree are suppressed
                because the Attestation Manifest signature or pinned key check
                failed.
              </div>
            )}

            <ManifestDrawer manifest={manifest} verification={verification} />
          </div>

          {/* Right Column: State Vignette, Salt Guard, UDT Hold Invoice & Pay, Offline Decrypt */}
          <aside
            aria-label="Settlement and payment verification"
            className="flex flex-col gap-4 bg-bg-deep p-5 sm:p-6"
          >
            <h2 className="text-[16px] font-medium leading-[1.35] tracking-[-0.01em] text-text-primary">
              UDT Hold Invoice
            </h2>

            <BlenderStateVignette
              status={
                !manifestVerified
                  ? "Pending"
                  : isLocallyExpired &&
                      decrypt.decryptState.status !== "decrypted"
                    ? "Expired"
                    : effectiveRailStatus
              }
              unlocked={vignetteUnlocked}
              errorState={vignetteError}
            />

            <BuyerStatusBanners
              drop={drop}
              manifestVerified={manifestVerified}
              isLocallyExpired={isLocallyExpired}
              isClosedDrop={isClosedDrop}
              decryptState={decrypt.decryptState}
              ssePaused={session.ssePaused}
              shouldStreamSse={session.shouldStreamSse}
              showSaltGuard={session.showSaltGuard}
              hashSalt={session.hashSalt}
              manualSaltInput={session.manualSaltInput}
              manualSalt={session.manualSalt}
              effectiveSaltOk={session.effectiveSalt.ok}
              onManualSaltChange={session.setManualSaltInput}
              onManualRedownload={decrypt.handleManualRedownload}
              onRetryAutoDecrypt={decrypt.handleRetryAutoDecrypt}
              onRefreshMetadata={session.handleRefreshMetadata}
            />

            <HoldInvoiceCard
              netUdtBase={drop.net_udt_base}
              feeBase={drop.fee_base}
              buyerTotalBase={drop.buyer_total_base}
              holdInvoice={drop.hold_invoice}
              expiresAt={drop.expires_at}
              nowSec={session.nowSec}
              status={drop.status}
              manifestVerified={manifestVerified}
              saltValid={session.effectiveSalt.ok}
              isPaying={session.isPaying}
              onDemoPay={session.handleDemoPay}
              payError={session.payError}
              payNotice={session.payNotice}
            />

            <ManualOfflineDecryptDrawer
              dropId={drop.drop_id}
              manifestVerified={manifestVerified}
              ciphertextUrl={drop.ciphertext_url}
              manifest={manifest}
              settledPreimageHex={drop.settled_preimage_hex}
              activeSaltB64url={
                session.effectiveSalt.ok
                  ? session.effectiveSalt.saltB64url
                  : null
              }
              onDecryptSuccess={decrypt.handleManualDecryptSuccess}
              onDecryptFailure={decrypt.handleManualDecryptFailure}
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
