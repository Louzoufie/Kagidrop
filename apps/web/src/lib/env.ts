/** Public non-secret runtime flags returned by `GET /api/config` (`AD-1`). */
export interface PublicApiConfig {
  max_upload_bytes: number;
  rebalancer_mode: "auto" | "manual";
  can_reissue_enabled: boolean;
  network_currency: string;
}

export const EXAMPLE_WORKER_PUBKEY_HEX =
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";

const HEX_64_RE = /^[0-9a-f]{64}$/;

/**
 * Returns the build-pinned worker Ed25519 public key (64-char lowercase hex, no `0x`).
 * Matches `EXPECTED_WORKER_PUBKEY_ED25519` on `kagidrop-api` (`AD-5`, `AD-11`).
 */
export function getPinnedWorkerPubkey(): string {
  const raw = (process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 ?? "").trim();
  if (!HEX_64_RE.test(raw)) {
    throw new Error(
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must be set to a 64-character lowercase hex Ed25519 public key without 0x prefix"
    );
  }
  return raw;
}

/**
 * Validates `NEXT_PUBLIC_WORKER_PUBKEY_ED25519` format and enforces parity with
 * `EXPECTED_WORKER_PUBKEY_ED25519` whenever the backend expected key is present (or always in production).
 */
export function assertPinnedWorkerPubkeyParity(
  nextPublicKey: string | undefined = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519,
  expectedBackendKey: string | undefined = process.env.EXPECTED_WORKER_PUBKEY_ED25519,
  kagidropEnv: string | undefined = process.env.KAGIDROP_ENV
): string {
  const pubkey = (nextPublicKey ?? "").trim();
  if (!HEX_64_RE.test(pubkey)) {
    throw new Error(
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must be set to a 64-character lowercase hex Ed25519 public key without 0x prefix"
    );
  }

  const isProduction = (kagidropEnv ?? "").trim().toLowerCase() === "production";
  if (isProduction && pubkey === EXAMPLE_WORKER_PUBKEY_HEX) {
    throw new Error(
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 cannot use the committed example key when KAGIDROP_ENV=production"
    );
  }

  const expected = (expectedBackendKey ?? "").trim();
  if (isProduction && expected.length === 0) {
    throw new Error(
      "EXPECTED_WORKER_PUBKEY_ED25519 must be set to enforce parity when KAGIDROP_ENV=production"
    );
  }

  if (expected.length > 0) {
    if (!HEX_64_RE.test(expected)) {
      throw new Error(
        "EXPECTED_WORKER_PUBKEY_ED25519 must be a 64-character lowercase hex Ed25519 public key without 0x prefix"
      );
    }
    if (pubkey !== expected) {
      throw new Error(
        "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 does not match EXPECTED_WORKER_PUBKEY_ED25519"
      );
    }
  }
  return pubkey;
}
