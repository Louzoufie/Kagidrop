/** Public non-secret runtime flags returned by `GET /api/config` (`AD-1`). */
export interface PublicApiConfig {
  max_upload_bytes: number;
  rebalancer_mode: "auto" | "manual";
  can_reissue_enabled: boolean;
  network_currency: string;
}

const HEX_64_RE = /^[0-9a-f]{64}$/;

/**
 * Returns the build-pinned worker Ed25519 public key (64-char lowercase hex).
 * Matches `EXPECTED_WORKER_PUBKEY_ED25519` on `kagidrop-api` (`AD-5`, `AD-11`).
 */
export function getPinnedWorkerPubkey(): string {
  const raw = (process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 ?? "").trim().toLowerCase();
  if (!HEX_64_RE.test(raw)) {
    throw new Error(
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must be set to a 64-character lowercase hex Ed25519 public key"
    );
  }
  return raw;
}
