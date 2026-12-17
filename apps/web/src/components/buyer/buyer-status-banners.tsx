import { Download, RefreshCw } from "lucide-react";
import {
  PrimaryButton,
  SecondaryButton,
  StatusBanner,
} from "@/components/ui/primitives";
import type { PublicDropMetadataDto } from "@/lib/api-client";
import { resolveBuyerStatusBannerConfig } from "@/lib/buyer-vault-state";
import { formatFileSize } from "@/lib/file-validation";
import type { SaltParseResult } from "@/lib/salt";
import { formatShortHash } from "@/lib/zip-filter";
import { DecryptedText } from "./decrypted-text";
import { MissingSaltGuard } from "./missing-salt-guard";
import type { DecryptState } from "./buyer-types";

const MOBILE_OOM_THRESHOLD_BYTES = 52_428_800;

export interface BuyerStatusBannersProps {
  drop: PublicDropMetadataDto;
  manifestVerified: boolean;
  isLocallyExpired: boolean;
  isClosedDrop: boolean;
  decryptState: DecryptState;
  ssePaused: boolean;
  shouldStreamSse: boolean;
  showSaltGuard: boolean;
  hashSalt: SaltParseResult;
  manualSaltInput: string;
  manualSalt: SaltParseResult;
  effectiveSaltOk: boolean;
  onManualSaltChange: (nextValue: string) => void;
  onManualRedownload: () => void;
  onRetryAutoDecrypt: () => void;
  onRefreshMetadata: () => void;
}

export function BuyerStatusBanners({
  drop,
  manifestVerified,
  isLocallyExpired,
  isClosedDrop,
  decryptState,
  ssePaused,
  shouldStreamSse,
  showSaltGuard,
  hashSalt,
  manualSaltInput,
  manualSalt,
  effectiveSaltOk,
  onManualSaltChange,
  onManualRedownload,
  onRetryAutoDecrypt,
  onRefreshMetadata,
}: BuyerStatusBannersProps) {
  const { manifest } = drop;
  const settledPreimageHex = drop.settled_preimage_hex;
  const primaryBanner = resolveBuyerStatusBannerConfig({
    status: drop.status,
    manifestVerified,
    isLocallyExpired,
    decryptStatus: decryptState.status,
    effectiveSaltOk,
    settledPreimageHex,
    canReissue: drop.can_reissue,
  });
  const showMobileOomBanner =
    manifestVerified &&
    manifest.plaintext_size_bytes > MOBILE_OOM_THRESHOLD_BYTES &&
    !isClosedDrop &&
    decryptState.status !== "decrypted";

  return (
    <>
      {primaryBanner ? (
        <StatusBanner
          variant={primaryBanner.variant}
          role={primaryBanner.role}
          title={primaryBanner.title}
        >
          <p className="text-[13px] leading-[1.45]">{primaryBanner.body}</p>
          {primaryBanner.showRetrySync ? (
            <div className="mt-3">
              <SecondaryButton onClick={onRefreshMetadata}>
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>{primaryBanner.retryLabel ?? "Retry sync"}</span>
              </SecondaryButton>
            </div>
          ) : null}
        </StatusBanner>
      ) : null}

      {manifestVerified && decryptState.status === "decrypting" ? (
        <StatusBanner
          variant="positive"
          role="status"
          title="Hold Invoice settled — decrypting locally"
        >
          <p className="text-[13px] leading-[1.45]">
            Preimage revealed. Deriving AES-256-GCM key via WebCrypto and
            verifying SHA-256 integrity.
          </p>
        </StatusBanner>
      ) : null}

      {manifestVerified && decryptState.status === "decrypted" ? (
        <div className="space-y-3">
          <StatusBanner
            variant="positive"
            role="status"
            title="Vault Unlocked · SHA-256 Verified"
          >
            <p className="text-[13px] leading-[1.45]">
              Preimage K combined with #s via SubtleCrypto HKDF-SHA256. Decrypted
              and verified locally; use Download Verified File below to save.
            </p>
            <div className="mt-2">
              <span
                title={decryptState.plaintextSha256}
                className="font-mono text-[12px] font-medium text-status-positive"
              >
                SHA-256:{" "}
                <DecryptedText
                  active={true}
                  text={formatShortHash(decryptState.plaintextSha256)}
                />{" "}
                (Match)
              </span>
            </div>
          </StatusBanner>

          <PrimaryButton
            data-testid="download-verified-btn"
            onClick={onManualRedownload}
            className="w-full"
          >
            <Download size={16} strokeWidth={1.5} aria-hidden="true" />
            <span>Download Verified File</span>
          </PrimaryButton>
        </div>
      ) : null}

      {manifestVerified &&
      decryptState.status === "failed" &&
      decryptState.source === "auto" ? (
        <StatusBanner
          variant="destructive"
          role="alert"
          title="Decryption or integrity check failed"
        >
          <p className="text-[13px] leading-[1.45]">{decryptState.message}</p>
          {drop.status === "Settled" &&
          drop.settled_preimage_hex &&
          effectiveSaltOk ? (
            <div className="mt-3">
              <SecondaryButton onClick={onRetryAutoDecrypt}>
                <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
                <span>Retry local decrypt</span>
              </SecondaryButton>
            </div>
          ) : null}
        </StatusBanner>
      ) : null}

      {ssePaused && shouldStreamSse ? (
        <StatusBanner variant="warning" role="status">
          <p className="text-[12px]">Live stream paused — reconnecting...</p>
        </StatusBanner>
      ) : null}

      {manifestVerified &&
      showSaltGuard &&
      !isClosedDrop &&
      decryptState.status !== "decrypted" ? (
        <MissingSaltGuard
          dropId={drop.drop_id}
          filename={manifest.filename}
          dropStatus={drop.status}
          hashReason={hashSalt.ok ? "missing" : hashSalt.reason}
          manualSaltValue={manualSaltInput}
          manualSaltResult={manualSalt}
          onManualSaltChange={onManualSaltChange}
        />
      ) : null}

      {showMobileOomBanner ? (
        <StatusBanner
          data-testid="mobile-oom-banner"
          variant="warning"
          role="status"
          title={`Large file on mobile (${formatFileSize(manifest.plaintext_size_bytes)})`}
          className="md:hidden"
        >
          <p className="text-[13px] leading-[1.45]">
            Files above <span className="font-mono">50 MB</span> may hit mobile
            browser memory limits during WebCrypto decryption. Desktop
            recommended.
          </p>
        </StatusBanner>
      ) : null}
    </>
  );
}
