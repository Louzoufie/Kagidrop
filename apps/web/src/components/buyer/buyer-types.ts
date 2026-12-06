import type { DropStatus, PublicDropMetadataDto } from "@/lib/api-client";
import type { AcceptedFileType } from "@/lib/file-validation";
import type { ManifestVerificationResult } from "@/lib/manifest";
import type { WebCryptoErrorCode } from "@/lib/webcrypto";

export type VaultLoadState =
  | { phase: "loading" }
  | { phase: "not-found" }
  | { phase: "error"; message: string }
  | {
      phase: "ready";
      drop: PublicDropMetadataDto;
      verification: ManifestVerificationResult;
    };

export type DecryptState =
  | { status: "idle" }
  | { status: "decrypting" }
  | {
      status: "decrypted";
      plaintextBytes: Uint8Array<ArrayBuffer>;
      plaintextSha256: string;
      filename: string;
      fileType: AcceptedFileType;
    }
  | {
      status: "failed";
      message: string;
      code: WebCryptoErrorCode;
      source: "auto" | "manual";
    };

export const STATUS_RANK: Record<DropStatus, number> = {
  Pending: 0,
  Held: 1,
  Expired: 2,
  Settled: 3,
  Cancelled: 3,
};
