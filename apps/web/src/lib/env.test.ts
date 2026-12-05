import test from "node:test";
import assert from "node:assert/strict";
import { PHASE_DEVELOPMENT_SERVER, PHASE_PRODUCTION_BUILD } from "next/constants.js";
import nextConfig from "../../next.config.ts";
import {
  assertPinnedWorkerPubkeyParity,
  EXAMPLE_WORKER_PUBKEY_HEX,
  getPinnedWorkerPubkey,
} from "./env.ts";

const VALID_PUBKEY = EXAMPLE_WORKER_PUBKEY_HEX;
const NON_EXAMPLE_PUBKEY =
  "a".repeat(64);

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

test("assertPinnedWorkerPubkeyParity accepts matching keys and enforces production safeguards", () => {
  assert.equal(
    assertPinnedWorkerPubkeyParity(VALID_PUBKEY, undefined, "development"),
    VALID_PUBKEY
  );
  assert.equal(
    assertPinnedWorkerPubkeyParity(VALID_PUBKEY, "", "development"),
    VALID_PUBKEY
  );
  assert.equal(
    assertPinnedWorkerPubkeyParity(VALID_PUBKEY, ` ${VALID_PUBKEY} `, "development"),
    VALID_PUBKEY
  );

  assert.throws(
    () => assertPinnedWorkerPubkeyParity(VALID_PUBKEY, "0".repeat(64), "development"),
    /does not match EXPECTED_WORKER_PUBKEY_ED25519/
  );
  assert.throws(
    () => assertPinnedWorkerPubkeyParity(VALID_PUBKEY, `0x${VALID_PUBKEY}`, "development"),
    /EXPECTED_WORKER_PUBKEY_ED25519/
  );
  assert.throws(
    () => assertPinnedWorkerPubkeyParity("", VALID_PUBKEY, "development"),
    /NEXT_PUBLIC_WORKER_PUBKEY_ED25519/
  );

  // Production rejections: example key forbidden, EXPECTED_WORKER_PUBKEY_ED25519 mandatory
  assert.throws(
    () =>
      assertPinnedWorkerPubkeyParity(
        EXAMPLE_WORKER_PUBKEY_HEX,
        EXAMPLE_WORKER_PUBKEY_HEX,
        "production"
      ),
    /committed example key/
  );
  assert.throws(
    () => assertPinnedWorkerPubkeyParity(NON_EXAMPLE_PUBKEY, undefined, "production"),
    /EXPECTED_WORKER_PUBKEY_ED25519 must be set/
  );
  assert.equal(
    assertPinnedWorkerPubkeyParity(NON_EXAMPLE_PUBKEY, NON_EXAMPLE_PUBKEY, "production"),
    NON_EXAMPLE_PUBKEY
  );
});

test("nextConfig enforces worker pubkey parity during PHASE_PRODUCTION_BUILD", () => {
  const prevNextKey = process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
  const prevExpectedKey = process.env.EXPECTED_WORKER_PUBKEY_ED25519;
  const prevKagidropEnv = process.env.KAGIDROP_ENV;

  try {
    delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    delete process.env.EXPECTED_WORKER_PUBKEY_ED25519;
    delete process.env.KAGIDROP_ENV;

    assert.throws(
      () => nextConfig(PHASE_PRODUCTION_BUILD),
      /NEXT_PUBLIC_WORKER_PUBKEY_ED25519/
    );

    // Non-production-build phase returns config without throwing
    assert.deepEqual(nextConfig(PHASE_DEVELOPMENT_SERVER), { output: "standalone" });

    process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = NON_EXAMPLE_PUBKEY;
    process.env.EXPECTED_WORKER_PUBKEY_ED25519 = "b".repeat(64);
    assert.throws(
      () => nextConfig(PHASE_PRODUCTION_BUILD),
      /does not match EXPECTED_WORKER_PUBKEY_ED25519/
    );

    process.env.EXPECTED_WORKER_PUBKEY_ED25519 = NON_EXAMPLE_PUBKEY;
    assert.deepEqual(nextConfig(PHASE_PRODUCTION_BUILD), { output: "standalone" });
  } finally {
    if (prevNextKey === undefined) {
      delete process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519;
    } else {
      process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 = prevNextKey;
    }
    if (prevExpectedKey === undefined) {
      delete process.env.EXPECTED_WORKER_PUBKEY_ED25519;
    } else {
      process.env.EXPECTED_WORKER_PUBKEY_ED25519 = prevExpectedKey;
    }
    if (prevKagidropEnv === undefined) {
      delete process.env.KAGIDROP_ENV;
    } else {
      process.env.KAGIDROP_ENV = prevKagidropEnv;
    }
  }
});
