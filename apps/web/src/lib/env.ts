/** Public non-secret runtime flags returned by `GET /api/config` (`AD-1`). */
export interface PublicApiConfig {
  max_upload_bytes: number;
  rebalancer_mode: "auto" | "manual";
  can_reissue_enabled: boolean;
  network_currency: string;
}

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
 * `EXPECTED_WORKER_PUBKEY_ED25519` whenever the backend expected key is also present.
 */
export function assertPinnedWorkerPubkeyParity(
  nextPublicKey: string | undefined = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519,
  expectedBackendKey: string | undefined = process.env.EXPECTED_WORKER_PUBKEY_ED25519
): string {
  const pubkey = (nextPublicKey ?? "").trim();
  if (!HEX_64_RE.test(pubkey)) {
    throw new Error(
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must be set to a 64-character lowercase hex Ed25519 public key without 0x prefix"
    );
  }
  const expected = (expectedBackendKey ?? "").trim();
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
