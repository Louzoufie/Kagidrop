import test from "node:test";
import assert from "node:assert/strict";
import { assertPinnedWorkerPubkeyParity, getPinnedWorkerPubkey } from "./env.ts";

const VALID_PUBKEY =
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";

test("getPinnedWorkerPubkey returns trimmed 64-char lowercase hex key", () => {
  const prev = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
  try {
    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = `  ${VALID_PUBKEY}  `;
    assert.equal(getPinnedWorkerPubkey(), VALID_PUBKEY);
  } finally {
    if (prev === undefined) {
      delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    } else {
      process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = prev;
    }
  }
});

test("getPinnedWorkerPubkey rejects missing, uppercase, 0x-prefixed, and wrong-length keys", () => {
  const prev = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
  try {
    delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    assert.throws(() => getPinnedWorkerPubkey(), /NEXT_PUBLIC_WORKER_PUBKEY_ED25519/);

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = VALID_PUBKEY.toUpperCase();
    assert.throws(() => getPinnedWorkerPubkey(), /lowercase hex/);

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = `0x${VALID_PUBKEY}`;
    assert.throws(() => getPinnedWorkerPubkey(), /without 0x prefix/);

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = VALID_PUBKEY.slice(0, 62);
    assert.throws(() => getPinnedWorkerPubkey(), /64-character/);

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = `${"g".repeat(64)}`;
    assert.throws(() => getPinnedWorkerPubkey(), /64-character/);
  } finally {
    if (prev === undefined) {
      delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    } else {
      process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = prev;
    }
  }
});

test("assertPinnedWorkerPubkeyParity accepts matching keys and rejects mismatches", () => {
  assert.equal(assertPinnedWorkerPubkeyParity(VALID_PUBKEY, undefined), VALID_PUBKEY);
  assert.equal(assertPinnedWorkerPubkeyParity(VALID_PUBKEY, ""), VALID_PUBKEY);
  assert.equal(
    assertPinnedWorkerPubkeyParity(VALID_PUBKEY, ` ${VALID_PUBKEY} `),
    VALID_PUBKEY
  );

  assert.throws(
    () => assertPinnedWorkerPubkeyParity(VALID_PUBKEY, "0".repeat(64)),
    /does not match EXPECTED_WORKER_PUBKEY_ED25519/
  );
  assert.throws(
    () => assertPinnedWorkerPubkeyParity(VALID_PUBKEY, `0x${VALID_PUBKEY}`),
    /EXPECTED_WORKER_PUBKEY_ED25519/
  );
  assert.throws(
    () => assertPinnedWorkerPubkeyParity("", VALID_PUBKEY),
    /NEXT_PUBLIC_WORKER_PUBKEY_ED25519/
  );
});
