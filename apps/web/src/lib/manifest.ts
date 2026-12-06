/**
 * Client-side Ed25519 + RFC 8785 JCS attestation manifest verifier (`FR-7`, `AD-5`, `AD-11`).
 * Matches `apps/api/src/domain/attest.rs` `verify_manifest_signature` (`verify_strict`).
 */

import * as ed from "@noble/ed25519";
import { sha512 } from "@noble/hashes/sha2.js";
import canonicalize from "canonicalize";
import type { AttestationManifest } from "./api-client.ts";
import { getPinnedWorkerPubkey } from "./env.ts";
import {
  hasDisallowedControlOrBidiChars,
  validateFilename,
} from "./file-validation.ts";
import { isExactAdditivePricing } from "./pricing.ts";

ed.hashes.sha512 = sha512;
ed.hashes.sha512Async = async (message) => {
  const subtle = globalThis?.crypto?.subtle;
  if (subtle) {
    try {
      const owned = new Uint8Array(message.byteLength);
      owned.set(message);
      return new Uint8Array(await subtle.digest("SHA-512", owned));
    } catch {
      return sha512(message);
    }
  }
  return sha512(message);
};

const LOWERCASE_HEX_64_RE = /^[0-9a-f]{64}$/;
const LOWERCASE_HEX_128_RE = /^[0-9a-f]{128}$/;
const UNSIGNED_DIGITS_RE = /^\d+$/;
const DROP_ID_RE = /^kd_[0-9A-Za-z]{26}$/;
const MAX_ZIP_ENTRIES = 5_000;
const VALID_FILE_TYPES = new Set(["png", "jpeg", "webp", "zip"]);
const UTF8_ENCODER = new TextEncoder();

/**
 * Canonicalizes a `kd_<26-char ULID>` identifier to uppercase ULID to match Rust `DropId::parse`.
 */
export function canonicalizeDropId(raw: string): string {
  const trimmed = raw.trim();
  if (DROP_ID_RE.test(trimmed)) {
    return `kd_${trimmed.slice(3).toUpperCase()}`;
  }
  return trimmed;
}

export interface VerifyManifestInput {
  manifest: AttestationManifest;
  dropMeta?: {
    expected_drop_id?: string;
    drop_id: string;
    net_udt_base: string;
    fee_base?: string;
    buyer_total_base?: string;
    expires_at: number;
  };
  expectedPubkeyHex?: string;
}

export interface ManifestVerificationSuccess {
  ok: true;
  canonicalJson: string;
  pinnedPubkeyHex: string;
}

export interface ManifestVerificationFailure {
  ok: false;
  reason:
    | "missing-pinned-key"
    | "invalid-schema"
    | "metadata-mismatch"
    | "pubkey-mismatch"
    | "invalid-signature";
  message: string;
  canonicalJson: string | null;
}

export type ManifestVerificationResult =
  | ManifestVerificationSuccess
  | ManifestVerificationFailure;

function resolvePinnedPubkey(expectedPubkeyHex?: string): string | null {
  if (expectedPubkeyHex !== undefined) {
    const trimmed = expectedPubkeyHex.trim();
    return LOWERCASE_HEX_64_RE.test(trimmed) ? trimmed : null;
  }

  try {
    return getPinnedWorkerPubkey();
  } catch {
    return null;
  }
}

function constantTimeHexEqual(a: string, b: string): boolean {
  if (a.length !== b.length) {
    return false;
  }
  let diff = 0;
  for (let i = 0; i < a.length; i += 1) {
    diff |= a.charCodeAt(i) ^ b.charCodeAt(i);
  }
  return diff === 0;
}

function validateManifestInvariants(manifest: AttestationManifest): string | null {
  if (!manifest || typeof manifest !== "object") {
    return "Attestation manifest payload is missing.";
  }
  if (manifest.version !== "1.0") {
    return `Unsupported manifest version "${String(manifest.version)}".`;
  }
  if (manifest.hash_algorithm !== "sha256") {
    return `Unsupported manifest hash algorithm "${String(manifest.hash_algorithm)}".`;
  }
  if (
    typeof manifest.drop_id !== "string" ||
    manifest.drop_id.trim().length === 0 ||
    manifest.drop_id !== manifest.drop_id.trim() ||
    manifest.drop_id !== canonicalizeDropId(manifest.drop_id)
  ) {
    return "Manifest drop_id is invalid.";
  }
  if (!VALID_FILE_TYPES.has(manifest.file_type)) {
    return `Unsupported manifest file_type "${String(manifest.file_type)}".`;
  }
  if (
    typeof manifest.filename !== "string" ||
    validateFilename(manifest.filename) !== manifest.filename
  ) {
    return "Manifest filename is missing or contains disallowed characters.";
  }
  if (
    typeof manifest.plaintext_size_bytes !== "number" ||
    !Number.isSafeInteger(manifest.plaintext_size_bytes) ||
    manifest.plaintext_size_bytes < 0
  ) {
    return "Manifest plaintext_size_bytes is invalid.";
  }
  if (
    typeof manifest.plaintext_sha256 !== "string" ||
    !LOWERCASE_HEX_64_RE.test(manifest.plaintext_sha256) ||
    typeof manifest.ciphertext_sha256 !== "string" ||
    !LOWERCASE_HEX_64_RE.test(manifest.ciphertext_sha256) ||
    typeof manifest.preview_sha256 !== "string" ||
    !LOWERCASE_HEX_64_RE.test(manifest.preview_sha256) ||
    typeof manifest.payment_hash !== "string" ||
    !LOWERCASE_HEX_64_RE.test(manifest.payment_hash) ||
    typeof manifest.worker_pubkey_ed25519 !== "string" ||
    !LOWERCASE_HEX_64_RE.test(manifest.worker_pubkey_ed25519)
  ) {
    return "Manifest SHA-256 or Ed25519 public key fields must be 64 lowercase hex characters.";
  }
  if (
    typeof manifest.worker_signature !== "string" ||
    !LOWERCASE_HEX_128_RE.test(manifest.worker_signature)
  ) {
    return "Manifest worker_signature must be 128 lowercase hex characters.";
  }
  if (
    typeof manifest.udt_amount !== "string" ||
    !UNSIGNED_DIGITS_RE.test(manifest.udt_amount)
  ) {
    return "Manifest udt_amount must be a base-unit integer string.";
  }
  if (
    typeof manifest.expiry_unix !== "number" ||
    !Number.isSafeInteger(manifest.expiry_unix) ||
    manifest.expiry_unix <= 0
  ) {
    return "Manifest expiry_unix must be a positive safe integer.";
  }
  if (!Array.isArray(manifest.zip_entries)) {
    return "Manifest zip_entries must be an array.";
  }
  if (
    typeof manifest.zip_entries_count !== "number" ||
    !Number.isSafeInteger(manifest.zip_entries_count) ||
    manifest.zip_entries_count !== manifest.zip_entries.length
  ) {
    return "Manifest zip_entries_count does not match zip_entries length.";
  }
  if (manifest.zip_entries.length > MAX_ZIP_ENTRIES) {
    return `Manifest zip_entries exceeds ${MAX_ZIP_ENTRIES} entries.`;
  }
  if (manifest.file_type !== "zip" && manifest.zip_entries.length > 0) {
    return "Non-ZIP manifest cannot carry zip_entries.";
  }

  for (const entry of manifest.zip_entries) {
    if (
      !entry ||
      typeof entry.path !== "string" ||
      entry.path.trim().length === 0 ||
      entry.path.includes("\\") ||
      entry.path.startsWith("/") ||
      entry.path.split("/").some((segment) => segment === "..") ||
      hasDisallowedControlOrBidiChars(entry.path) ||
      typeof entry.size_bytes !== "number" ||
      !Number.isSafeInteger(entry.size_bytes) ||
      entry.size_bytes < 0 ||
      typeof entry.sha256 !== "string" ||
      !LOWERCASE_HEX_64_RE.test(entry.sha256)
    ) {
      return "Manifest zip_entries contains a malformed entry.";
    }
  }

  return null;
}

/**
 * Produces the exact RFC 8785 JCS JSON payload signed by `apps/api` (excluding `worker_signature`).
 */
export function canonicalizeManifestWithoutSignature(
  manifest: AttestationManifest
): string | null {
  try {
    const sanitizedEntries = Array.isArray(manifest.zip_entries)
      ? manifest.zip_entries.map((entry) => ({
          path: entry.path,
          size_bytes: entry.size_bytes,
          sha256: entry.sha256,
        }))
      : manifest.zip_entries;

    const signingPayload = {
      version: manifest.version,
      drop_id: manifest.drop_id,
      file_type: manifest.file_type,
      filename: manifest.filename,
      plaintext_size_bytes: manifest.plaintext_size_bytes,
      plaintext_sha256: manifest.plaintext_sha256,
      ciphertext_sha256: manifest.ciphertext_sha256,
      preview_sha256: manifest.preview_sha256,
      payment_hash: manifest.payment_hash,
      hash_algorithm: manifest.hash_algorithm,
      udt_amount: manifest.udt_amount,
      expiry_unix: manifest.expiry_unix,
      zip_entries_count: manifest.zip_entries_count,
      zip_entries: sanitizedEntries,
      worker_pubkey_ed25519: manifest.worker_pubkey_ed25519,
    };

    const canonical = canonicalize(signingPayload);
    return typeof canonical === "string" ? canonical : null;
  } catch {
    return null;
  }
}

/**
 * Fails closed unless pinned worker public key, schema invariants, metadata parity,
 * RFC 8785 JCS canonicalization, and strict RFC 8032 Ed25519 (`zip215: false`) all pass.
 */
export async function verifyManifest({
  manifest,
  dropMeta,
  expectedPubkeyHex,
}: VerifyManifestInput): Promise<ManifestVerificationResult> {
  const canonicalJson = canonicalizeManifestWithoutSignature(manifest);
  const pinnedPubkeyHex = resolvePinnedPubkey(expectedPubkeyHex);

  if (!pinnedPubkeyHex) {
    return {
      ok: false,
      reason: "missing-pinned-key",
      message:
        "Pinned worker Ed25519 public key is missing or malformed in this build.",
      canonicalJson,
    };
  }

  const schemaError = validateManifestInvariants(manifest);
  if (schemaError) {
    return {
      ok: false,
      reason: "invalid-schema",
      message: schemaError,
      canonicalJson,
    };
  }

  if (dropMeta) {
    if (
      dropMeta.expected_drop_id !== undefined &&
      canonicalizeDropId(dropMeta.expected_drop_id) !== manifest.drop_id
    ) {
      return {
        ok: false,
        reason: "metadata-mismatch",
        message:
          "Drop metadata returned by the server does not match the requested drop ID.",
        canonicalJson,
      };
    }

    if (
      dropMeta.drop_id !== manifest.drop_id ||
      dropMeta.net_udt_base !== manifest.udt_amount ||
      dropMeta.expires_at !== manifest.expiry_unix
    ) {
      return {
        ok: false,
        reason: "metadata-mismatch",
        message:
          "Drop metadata returned by the server does not match the signed Attestation Manifest.",
        canonicalJson,
      };
    }

    if (
      dropMeta.fee_base !== undefined &&
      dropMeta.buyer_total_base !== undefined
    ) {
      if (
        !UNSIGNED_DIGITS_RE.test(dropMeta.fee_base) ||
        !UNSIGNED_DIGITS_RE.test(dropMeta.buyer_total_base) ||
        !isExactAdditivePricing(
          BigInt(manifest.udt_amount),
          BigInt(dropMeta.fee_base),
          BigInt(dropMeta.buyer_total_base)
        )
      ) {
        return {
          ok: false,
          reason: "metadata-mismatch",
          message:
            "Invoice fee or total returned by the server does not match the signed net UDT amount.",
          canonicalJson,
        };
      }
    }
  }

  if (!constantTimeHexEqual(manifest.worker_pubkey_ed25519, pinnedPubkeyHex)) {
    return {
      ok: false,
      reason: "pubkey-mismatch",
      message:
        "Manifest worker_pubkey_ed25519 does not match the build-pinned attestation key.",
      canonicalJson,
    };
  }

  if (!canonicalJson) {
    return {
      ok: false,
      reason: "invalid-schema",
      message: "Failed to canonicalize Attestation Manifest via RFC 8785 JCS.",
      canonicalJson: null,
    };
  }

  try {
    const pubBytes = ed.etc.hexToBytes(pinnedPubkeyHex);
    const sigBytes = ed.etc.hexToBytes(manifest.worker_signature);
    const msgBytes = UTF8_ENCODER.encode(canonicalJson);
    const isValid = await ed.verifyAsync(sigBytes, msgBytes, pubBytes, {
      zip215: false,
    });

    if (!isValid) {
      return {
        ok: false,
        reason: "invalid-signature",
        message:
          "Ed25519 signature verification failed for the Attestation Manifest.",
        canonicalJson,
      };
    }
  } catch {
    return {
      ok: false,
      reason: "invalid-signature",
      message:
        "Ed25519 signature verification failed for the Attestation Manifest.",
      canonicalJson,
    };
  }

  return {
    ok: true,
    canonicalJson,
    pinnedPubkeyHex,
  };
}
