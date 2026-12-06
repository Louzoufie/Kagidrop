import { Download, RefreshCw } from "lucide-react";
import {
  PrimaryButton,
  SecondaryButton,
  StatusBanner,
} from "@/components/ui/primitives";
import type { PublicDropMetadataDto } from "@/lib/api-client";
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
  const showMobileOomBanner =
    manifestVerified &&
    manifest.plaintext_size_bytes > MOBILE_OOM_THRESHOLD_BYTES &&
    !isClosedDrop &&
    decryptState.status !== "decrypted";

  return (
    <>
      {manifestVerified && drop.status === "Cancelled" ? (
        <StatusBanner
          variant="destructive"
          role="alert"
          title="Atomic Drop cancelled"
        >
          <p className="text-[13px] leading-[1.45]">
            This Hold Invoice was cancelled and 100% of any locked UDT remains
            safely in the Buyer channel.
          </p>
        </StatusBanner>
      ) : manifestVerified &&
        (drop.status === "Expired" || isLocallyExpired) &&
        decryptState.status !== "decrypted" ? (
        <StatusBanner
          variant="warning"
          role="status"
          title="Hold Invoice expired"
        >
          <p className="text-[13px] leading-[1.45]">
            The 24-hour invoice window elapsed before settlement. Ask the Seller
            to reissue or recreate the drop.
          </p>
        </StatusBanner>
      ) : manifestVerified &&
        drop.status === "Held" &&
        decryptState.status !== "decrypted" ? (
        <StatusBanner
          variant="warning"
          role="status"
          title="Payment locked in flight"
        >
          <p className="text-[13px] leading-[1.45]">
            A Fiber TLC is currently held for this invoice while settlement
            finalizes.
          </p>
        </StatusBanner>
      ) : manifestVerified &&
        drop.status === "Settled" &&
        !effectiveSaltOk &&
        decryptState.status === "idle" ? (
        <StatusBanner
          variant="positive"
          role="status"
          title="Hold Invoice settled"
        >
          <p className="text-[13px] leading-[1.45]">
            Preimage revealed. Paste the #s salt below or expand Manual Offline
            Decrypt to verify and save the file.
          </p>
        </StatusBanner>
      ) : manifestVerified &&
        drop.status === "Settled" &&
        !settledPreimageHex &&
        effectiveSaltOk &&
        decryptState.status === "idle" ? (
        <StatusBanner
          variant="warning"
          role="status"
          title="Hold Invoice settled — awaiting preimage sync"
        >
          <p className="text-[13px] leading-[1.45]">
            Settlement succeeded, but the revealed preimage is still syncing.
            Retry shortly or paste Preimage (K) inside Manual Offline Decrypt.
          </p>
          <div className="mt-3">
            <SecondaryButton onClick={onRefreshMetadata}>
              <RefreshCw size={16} strokeWidth={1.5} aria-hidden="true" />
              <span>Retry sync</span>
            </SecondaryButton>
          </div>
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
              Preimage K combined with #s via SubtleCrypto HKDF-SHA256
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
