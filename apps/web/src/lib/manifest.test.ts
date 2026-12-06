import fs from "node:fs";
import test from "node:test";
import assert from "node:assert/strict";
import * as ed from "@noble/ed25519";
import { sha512 } from "@noble/hashes/sha2.js";
import canonicalize from "canonicalize";
import type { AttestationManifest } from "./api-client.ts";
import { EXAMPLE_WORKER_PUBKEY_HEX } from "./env.ts";
import {
  canonicalizeDropId,
  canonicalizeManifestWithoutSignature,
  verifyManifest,
} from "./manifest.ts";

ed.hashes.sha512 = sha512;

const EXAMPLE_WORKER_PRIVKEY_HEX = "01".repeat(32);

async function signTestManifest(
  base: Omit<AttestationManifest, "worker_pubkey_ed25519" | "worker_signature">,
  privkeyHex = EXAMPLE_WORKER_PRIVKEY_HEX
): Promise<AttestationManifest> {
  const privBytes = ed.etc.hexToBytes(privkeyHex);
  const pubBytes = await ed.getPublicKeyAsync(privBytes);
  const workerPubkeyHex = ed.etc.bytesToHex(pubBytes);

  const unsigned: Omit<AttestationManifest, "worker_signature"> = {
    ...base,
    worker_pubkey_ed25519: workerPubkeyHex,
  };
  const canonical = canonicalize(unsigned);
  assert.equal(typeof canonical, "string");
  const sigBytes = await ed.signAsync(
    new TextEncoder().encode(canonical as string),
    privBytes
  );

  return {
    ...unsigned,
    worker_signature: ed.etc.bytesToHex(sigBytes),
  };
}

function makeBasePngManifest(): Omit<
  AttestationManifest,
  "worker_pubkey_ed25519" | "worker_signature"
> {
  return {
    version: "1.0",
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    file_type: "png",
    filename: "concept-art.png",
    plaintext_size_bytes: 1_048_576,
    plaintext_sha256: "a".repeat(64),
    ciphertext_sha256: "b".repeat(64),
    preview_sha256: "c".repeat(64),
    payment_hash: "d".repeat(64),
    hash_algorithm: "sha256",
    udt_amount: "150000000",
    expiry_unix: 1_800_000_000,
    zip_entries_count: 0,
    zip_entries: [],
  };
}

function makeBaseZipManifest(): Omit<
  AttestationManifest,
  "worker_pubkey_ed25519" | "worker_signature"
> {
  return {
    version: "1.0",
    drop_id: "kd_01JE0ABC1234567890ZIP123",
    file_type: "zip",
    filename: "bali-brand-kit-v3.zip",
    plaintext_size_bytes: 189_163_110,
    plaintext_sha256: "1".repeat(64),
    ciphertext_sha256: "2".repeat(64),
    preview_sha256: "3".repeat(64),
    payment_hash: "4".repeat(64),
    hash_algorithm: "sha256",
    udt_amount: "150000000",
    expiry_unix: 1_800_000_000,
    zip_entries_count: 2,
    zip_entries: [
      {
        path: "01_Identity/Kagi_Wordmark_Master.svg",
        size_bytes: 1_887_436,
        sha256: "9f4c".padEnd(64, "a"),
      },
      {
        path: "02_3D_Renders/Hero_Key_4K.png",
        size_bytes: 67_318_579,
        sha256: "3a81".padEnd(64, "b"),
      },
    ],
  };
}

test("EXAMPLE_WORKER_PRIVKEY_HEX derives EXAMPLE_WORKER_PUBKEY_HEX cleanly", async () => {
  const pub = await ed.getPublicKeyAsync(
    ed.etc.hexToBytes(EXAMPLE_WORKER_PRIVKEY_HEX)
  );
  assert.equal(ed.etc.bytesToHex(pub), EXAMPLE_WORKER_PUBKEY_HEX);
});

test("verifyManifest validates signed PNG and ZIP manifests via RFC 8785 JCS and strict Ed25519", async () => {
  const pngManifest = await signTestManifest(makeBasePngManifest());
  const canonical = canonicalizeManifestWithoutSignature(pngManifest);
  assert.ok(canonical?.startsWith('{"ciphertext_sha256":'));
  assert.equal(canonical?.includes("worker_signature"), false);

  const pngResult = await verifyManifest({
    manifest: pngManifest,
    dropMeta: {
      drop_id: pngManifest.drop_id,
      net_udt_base: pngManifest.udt_amount,
      expires_at: pngManifest.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(pngResult.ok, true);

  const zipManifest = await signTestManifest(makeBaseZipManifest());
  const zipResult = await verifyManifest({
    manifest: zipManifest,
    dropMeta: {
      drop_id: zipManifest.drop_id,
      net_udt_base: zipManifest.udt_amount,
      expires_at: zipManifest.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(zipResult.ok, true);
});

test("verifyManifest fails closed when NEXT_PUBLIC_WORKER_PUBKEY_ED25519 is missing or malformed", async () => {
  const manifest = await signTestManifest(makeBasePngManifest());
  const prev = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
  try {
    delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    const missingEnvRes = await verifyManifest({ manifest });
    assert.equal(missingEnvRes.ok, false);
    if (!missingEnvRes.ok) {
      assert.equal(missingEnvRes.reason, "missing-pinned-key");
    }

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = EXAMPLE_WORKER_PUBKEY_HEX;
    const validEnvRes = await verifyManifest({ manifest });
    assert.equal(validEnvRes.ok, true);
  } finally {
    if (prev === undefined) {
      delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    } else {
      process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = prev;
    }
  }
});

test("verifyManifest rejects tampered fields, pubkey mismatch, metadata mismatch, and schema violations", async () => {
  const signed = await signTestManifest(makeBasePngManifest());

  // 1. Tampered signed field -> invalid-signature
  const tamperedAmount = await verifyManifest({
    manifest: { ...signed, udt_amount: "150000001" },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(tamperedAmount.ok, false);
  if (!tamperedAmount.ok) {
    assert.equal(tamperedAmount.reason, "invalid-signature");
  }

  // 2. Pubkey mismatch -> pubkey-mismatch (even if signed by that other key)
  const otherKey = "02".repeat(32);
  const signedByOtherKey = await signTestManifest(makeBasePngManifest(), otherKey);
  const pubkeyMismatch = await verifyManifest({
    manifest: signedByOtherKey,
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(pubkeyMismatch.ok, false);
  if (!pubkeyMismatch.ok) {
    assert.equal(pubkeyMismatch.reason, "pubkey-mismatch");
  }

  // 3. Metadata parity mismatch -> metadata-mismatch
  const metaMismatch = await verifyManifest({
    manifest: signed,
    dropMeta: {
      drop_id: signed.drop_id,
      net_udt_base: "999999999",
      expires_at: signed.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(metaMismatch.ok, false);
  if (!metaMismatch.ok) {
    assert.equal(metaMismatch.reason, "metadata-mismatch");
  }

  // 4. Non-ZIP manifest with non-empty zip_entries -> invalid-schema
  const nonZipWithEntries = await signTestManifest({
    ...makeBasePngManifest(),
    zip_entries_count: 1,
    zip_entries: [
      { path: "sneaky.txt", size_bytes: 12, sha256: "e".repeat(64) },
    ],
  });
  const nonZipRejected = await verifyManifest({
    manifest: nonZipWithEntries,
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(nonZipRejected.ok, false);
  if (!nonZipRejected.ok) {
    assert.equal(nonZipRejected.reason, "invalid-schema");
  }

  // 5. Uppercase hex signature -> invalid-schema
  const upperSig = await verifyManifest({
    manifest: {
      ...signed,
      worker_signature: signed.worker_signature.toUpperCase(),
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(upperSig.ok, false);
  if (!upperSig.ok) {
    assert.equal(upperSig.reason, "invalid-schema");
  }

  // 6. Strict RFC 8032 / zip215: false rejects non-canonical small-order / out-of-range point signature
  const nonCanonicalSig = await verifyManifest({
    manifest: {
      ...signed,
      worker_signature: "ff".repeat(64),
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(nonCanonicalSig.ok, false);
  if (!nonCanonicalSig.ok) {
    assert.equal(nonCanonicalSig.reason, "invalid-signature");
  }
});

test("verifyManifest verifies Rust ed25519-dalek + serde_json_canonicalizer golden vector cleanly", async () => {
  // Generated in Rust using ed25519-dalek SigningKey::from_bytes(&[0x01; 32]) + serde_json_canonicalizer::to_string
  const rustCanonical =
    '{"ciphertext_sha256":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","drop_id":"kd_01JE0ABC1234567890RUST01","expiry_unix":1800000000,"file_type":"zip","filename":"rust-golden-kit.zip","hash_algorithm":"sha256","payment_hash":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd","plaintext_sha256":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","plaintext_size_bytes":12345,"preview_sha256":"cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc","udt_amount":"150000000","version":"1.0","worker_pubkey_ed25519":"8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c","zip_entries":[{"path":"01_Identity/logo.svg","sha256":"1111111111111111111111111111111111111111111111111111111111111111","size_bytes":512},{"path":"02_Media/preview-é.png","sha256":"2222222222222222222222222222222222222222222222222222222222222222","size_bytes":11833}],"zip_entries_count":2}';

  const rustGoldenManifest: AttestationManifest = {
    version: "1.0",
    drop_id: "kd_01JE0ABC1234567890RUST01",
    file_type: "zip",
    filename: "rust-golden-kit.zip",
    plaintext_size_bytes: 12345,
    plaintext_sha256: "a".repeat(64),
    ciphertext_sha256: "b".repeat(64),
    preview_sha256: "c".repeat(64),
    payment_hash: "d".repeat(64),
    hash_algorithm: "sha256",
    udt_amount: "150000000",
    expiry_unix: 1800000000,
    zip_entries_count: 2,
    zip_entries: [
      { path: "01_Identity/logo.svg", size_bytes: 512, sha256: "1".repeat(64) },
      { path: "02_Media/preview-é.png", size_bytes: 11833, sha256: "2".repeat(64) },
    ],
    worker_pubkey_ed25519: EXAMPLE_WORKER_PUBKEY_HEX,
    worker_signature:
      "0600e4a67ae1f4ec159d45a0e501188db08d83c3a462297c2bfb9902c33f6693c15d2c9bf20ad454040467a0658d0a8bc551d6ede59794de16b79c20fecee30b",
  };

  assert.equal(canonicalizeManifestWithoutSignature(rustGoldenManifest), rustCanonical);

  const verified = await verifyManifest({
    manifest: rustGoldenManifest,
    dropMeta: {
      expected_drop_id: "kd_01JE0ABC1234567890RUST01",
      drop_id: "kd_01JE0ABC1234567890RUST01",
      net_udt_base: "150000000",
      fee_base: "2250000",
      buyer_total_base: "152250000",
      expires_at: 1800000000,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(verified.ok, true);
});

test("verifyManifest rejects a signature that passes ZIP-215 malleability rules but violates strict RFC 8032", async () => {
  const baseSigned = await signTestManifest(makeBasePngManifest());
  const canonical = canonicalizeManifestWithoutSignature(baseSigned);
  assert.ok(canonical);

  const privBytes = ed.etc.hexToBytes(EXAMPLE_WORKER_PRIVKEY_HEX);
  const pubBytes = await ed.getPublicKeyAsync(privBytes);
  const msgBytes = new TextEncoder().encode(canonical);

  // Small-order R = (0, 1) with non-canonical sign bit (R[0]=1, R[31]=0x80) and S = (k * s) mod L
  const R = new Uint8Array(32);
  R[0] = 1;
  R[31] = 0x80;
  const hPriv = sha512(privBytes);
  const head = hPriv.slice(0, 32);
  head[0] &= 248;
  head[31] &= 127;
  head[31] |= 64;

  const L = 2n ** 252n + 27742317777372353535851937790883648493n;
  const modL = (bytes: Uint8Array) => {
    let n = 0n;
    for (let i = bytes.length - 1; i >= 0; i -= 1) {
      n = (n << 8n) | BigInt(bytes[i]);
    }
    return n % L;
  };
  const s = modL(head);
  const k = modL(sha512(ed.etc.concatBytes(R, pubBytes, msgBytes)));
  let tmp = (k * s) % L;
  const sBytes = new Uint8Array(32);
  for (let i = 0; i < 32; i += 1) {
    sBytes[i] = Number(tmp & 0xffn);
    tmp >>= 8n;
  }
  const zip215OnlySig = ed.etc.concatBytes(R, sBytes);

  // Confirm the vector genuinely passes ZIP-215 before proving verifyManifest enforces zip215: false
  assert.equal(
    await ed.verifyAsync(zip215OnlySig, msgBytes, pubBytes, { zip215: true }),
    true
  );

  const rejected = await verifyManifest({
    manifest: {
      ...baseSigned,
      worker_signature: ed.etc.bytesToHex(zip215OnlySig),
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(rejected.ok, false);
  if (!rejected.ok) {
    assert.equal(rejected.reason, "invalid-signature");
  }
});

test("verifyManifest falls back to @noble/hashes sha512 when WebCrypto subtle is absent or rejects", async () => {
  const signed = await signTestManifest(makeBasePngManifest());
  const originalCrypto = Object.getOwnPropertyDescriptor(globalThis, "crypto");

  try {
    Object.defineProperty(globalThis, "crypto", {
      configurable: true,
      value: undefined,
    });
    const noCryptoRes = await verifyManifest({
      manifest: signed,
      expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
    });
    assert.equal(noCryptoRes.ok, true);

    Object.defineProperty(globalThis, "crypto", {
      configurable: true,
      value: {
        subtle: {
          digest: async () => {
            throw new Error("Simulated WebCrypto subtle failure");
          },
        },
      },
    });
    const rejectingSubtleRes = await verifyManifest({
      manifest: signed,
      expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
    });
    assert.equal(rejectingSubtleRes.ok, true);
  } finally {
    if (originalCrypto) {
      Object.defineProperty(globalThis, "crypto", originalCrypto);
    } else {
      delete (globalThis as { crypto?: unknown }).crypto;
    }
  }
});

test("verifyManifest rejects route drop_id/expiry/fee mismatches, >5000 ZIP entries, and unsafe archive paths", async () => {
  const zipManifest = await signTestManifest(makeBaseZipManifest());

  const routeDropIdMismatch = await verifyManifest({
    manifest: zipManifest,
    dropMeta: {
      expected_drop_id: "kd_OTHER_ROUTE_ID",
      drop_id: zipManifest.drop_id,
      net_udt_base: zipManifest.udt_amount,
      expires_at: zipManifest.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(routeDropIdMismatch.ok, false);
  if (!routeDropIdMismatch.ok) {
    assert.equal(routeDropIdMismatch.reason, "metadata-mismatch");
  }

  const expiryMismatch = await verifyManifest({
    manifest: zipManifest,
    dropMeta: {
      drop_id: zipManifest.drop_id,
      net_udt_base: zipManifest.udt_amount,
      expires_at: zipManifest.expiry_unix + 60,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(expiryMismatch.ok, false);
  if (!expiryMismatch.ok) {
    assert.equal(expiryMismatch.reason, "metadata-mismatch");
  }

  const feeMismatch = await verifyManifest({
    manifest: zipManifest,
    dropMeta: {
      drop_id: zipManifest.drop_id,
      net_udt_base: zipManifest.udt_amount,
      fee_base: "100",
      buyer_total_base: "152250000",
      expires_at: zipManifest.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(feeMismatch.ok, false);
  if (!feeMismatch.ok) {
    assert.equal(feeMismatch.reason, "metadata-mismatch");
  }

  const countMismatch = await verifyManifest({
    manifest: { ...zipManifest, zip_entries_count: 99 },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(countMismatch.ok, false);
  if (!countMismatch.ok) {
    assert.equal(countMismatch.reason, "invalid-schema");
  }

  const tooManyEntries = Array.from({ length: 5001 }, (_, idx) => ({
    path: `dir/file_${idx}.png`,
    size_bytes: 100,
    sha256: "e".repeat(64),
  }));
  const overCapManifest = await verifyManifest({
    manifest: {
      ...zipManifest,
      zip_entries_count: 5001,
      zip_entries: tooManyEntries,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(overCapManifest.ok, false);
  if (!overCapManifest.ok) {
    assert.equal(overCapManifest.reason, "invalid-schema");
  }

  for (const unsafePath of [
    "../secret.txt",
    "dir\\windows.png",
    "/absolute/root.png",
    "dir/evil\u202Egpj.exe",
  ]) {
    const unsafeEntry = await verifyManifest({
      manifest: {
        ...zipManifest,
        zip_entries_count: 1,
        zip_entries: [{ path: unsafePath, size_bytes: 64, sha256: "a".repeat(64) }],
      },
      expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
    });
    assert.equal(unsafeEntry.ok, false, `expected unsafe path '${unsafePath}' to fail`);
    if (!unsafeEntry.ok) {
      assert.equal(unsafeEntry.reason, "invalid-schema");
    }
  }

  for (const unsafeName of ["../secret.zip", "dir/file.zip", "safe\u202Ename.zip"]) {
    const unsafeFilename = await verifyManifest({
      manifest: {
        ...zipManifest,
        filename: unsafeName,
      },
      expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
    });
    assert.equal(unsafeFilename.ok, false, `expected unsafe filename '${unsafeName}' to fail`);
    if (!unsafeFilename.ok) {
      assert.equal(unsafeFilename.reason, "invalid-schema");
    }
  }
});

test("verifyManifest canonicalizes lowercase expected_drop_id, rejects non-canonical lowercase manifest.drop_id, and matches shared golden fixture", async () => {
  const fixture = JSON.parse(
    fs.readFileSync(
      new URL("../../../../fixtures/crypto-interop-golden-v1.json", import.meta.url),
      "utf8"
    )
  ) as {
    pubkey_hex: string;
    canonical_json: string;
    signature_ed25519: string;
    manifest: AttestationManifest;
  };

  assert.equal(
    canonicalizeManifestWithoutSignature(fixture.manifest),
    fixture.canonical_json
  );
  assert.equal(fixture.manifest.worker_signature, fixture.signature_ed25519);

  // Lowercase 26-char ULID route parameter matches canonical uppercase signed manifest.drop_id (`DropId::parse` parity).
  const canonical26Id = "kd_01JE0ABC1234567890ABCD1234";
  const lower26Id = canonical26Id.toLowerCase();
  assert.equal(canonicalizeDropId(lower26Id), canonical26Id);
  const canonical26Manifest = await signTestManifest({
    ...makeBasePngManifest(),
    drop_id: canonical26Id,
  });
  const lowercaseRouteRes = await verifyManifest({
    manifest: canonical26Manifest,
    dropMeta: {
      expected_drop_id: lower26Id,
      drop_id: canonical26Manifest.drop_id,
      net_udt_base: canonical26Manifest.udt_amount,
      expires_at: canonical26Manifest.expiry_unix,
    },
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(lowercaseRouteRes.ok, true);

  // Also verify shared golden fixture directly.
  const fixtureRes = await verifyManifest({
    manifest: fixture.manifest,
    dropMeta: {
      expected_drop_id: fixture.manifest.drop_id,
      drop_id: fixture.manifest.drop_id,
      net_udt_base: fixture.manifest.udt_amount,
      expires_at: fixture.manifest.expiry_unix,
    },
    expectedPubkeyHex: fixture.pubkey_hex,
  });
  assert.equal(fixtureRes.ok, true);

  // Non-canonical 26-char lowercase drop_id inside manifest itself is rejected as invalid-schema.
  const lowercaseManifest = await signTestManifest({
    ...makeBasePngManifest(),
    drop_id: lower26Id,
  });
  const nonCanonicalRes = await verifyManifest({
    manifest: lowercaseManifest,
    expectedPubkeyHex: EXAMPLE_WORKER_PUBKEY_HEX,
  });
  assert.equal(nonCanonicalRes.ok, false);
  if (!nonCanonicalRes.ok) {
    assert.equal(nonCanonicalRes.reason, "invalid-schema");
  }
});
