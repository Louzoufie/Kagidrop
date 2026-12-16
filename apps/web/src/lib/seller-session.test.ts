import test from "node:test";
import assert from "node:assert/strict";
import {
  buildDeliveryLink,
  clearActiveSellerDropPointer,
  isValidDropStatus,
  loadActiveSellerDropSession,
  loadSellerDropSession,
  saveSellerDropSession,
  updateSellerDropSessionStatus,
  type SellerDropSessionRecord,
  type StorageLike,
} from "./seller-session.ts";

function createMemoryStorage(): StorageLike {
  const map = new Map<string, string>();
  return {
    getItem(key: string) {
      return map.get(key) ?? null;
    },
    setItem(key: string, value: string) {
      map.set(key, value);
    },
    removeItem(key: string) {
      map.delete(key);
    },
  };
}

const SAMPLE_RECORD: SellerDropSessionRecord = {
  drop_id: "kd_01JE0ABC1234567890XYZ123",
  hold_invoice: "fibt1qqqqexampleholdinvoice",
  seller_token: "seller-secret-token-32bytes",
  salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
  expires_at: 1_800_000_000,
  status: "Pending",
  net_udt_base: "150000000",
  fee_base: "2250000",
  buyer_total_base: "152250000",
  manifest: {
    version: "1.0",
    drop_id: "kd_01JE0ABC1234567890XYZ123",
    file_type: "zip",
    filename: "bali-brand-kit-v3.zip",
    plaintext_size_bytes: 189_163_110,
    plaintext_sha256: "a".repeat(64),
    ciphertext_sha256: "b".repeat(64),
    preview_sha256: "c".repeat(64),
    payment_hash: "d".repeat(64),
    hash_algorithm: "sha256",
    udt_amount: "150000000",
    expiry_unix: 1_800_000_000,
    zip_entries_count: 42,
    zip_entries: [],
    worker_pubkey_ed25519: "e".repeat(64),
    worker_signature: "f".repeat(128),
  },
};

test("seller session roundtrips strictly via StorageLike and rejects corrupt payloads", () => {
  const session = createMemoryStorage();

  assert.equal(saveSellerDropSession(SAMPLE_RECORD, session), true);
  assert.deepEqual(loadSellerDropSession(SAMPLE_RECORD.drop_id, session), SAMPLE_RECORD);
  assert.deepEqual(loadActiveSellerDropSession(session), SAMPLE_RECORD);

  const updated = updateSellerDropSessionStatus(SAMPLE_RECORD.drop_id, "Held", session);
  assert.equal(updated?.status, "Held");
  assert.equal(loadSellerDropSession(SAMPLE_RECORD.drop_id, session)?.status, "Held");

  clearActiveSellerDropPointer(session);
  assert.equal(loadActiveSellerDropSession(session), null);
  assert.equal(loadSellerDropSession(SAMPLE_RECORD.drop_id, session)?.status, "Held");

  // Corrupt JSON missing numeric net_udt_base or invalid status returns null instead of crashing
  session.setItem(
    "kagidrop:seller:drop:kd_bad",
    JSON.stringify({ drop_id: "kd_bad", net_udt_base: "not-a-bigint", manifest: {} })
  );
  assert.equal(loadSellerDropSession("kd_bad", session), null);

  session.setItem(
    "kagidrop:seller:drop:kd_blank_id",
    JSON.stringify({ ...SAMPLE_RECORD, drop_id: "   " })
  );
  assert.equal(loadSellerDropSession("kd_blank_id", session), null);

  session.setItem(
    "kagidrop:seller:drop:kd_empty_invoice",
    JSON.stringify({ ...SAMPLE_RECORD, hold_invoice: "  " })
  );
  assert.equal(loadSellerDropSession("kd_empty_invoice", session), null);

  session.setItem(
    "kagidrop:seller:drop:kd_bad_salt",
    JSON.stringify({ ...SAMPLE_RECORD, salt_b64url: "invalid==" })
  );
  assert.equal(loadSellerDropSession("kd_bad_salt", session), null);

  session.setItem(
    "kagidrop:seller:drop:kd_noncanonical_salt",
    JSON.stringify({ ...SAMPLE_RECORD, salt_b64url: "k9P2mV8xQ4rT7nB1wZ5cAB" })
  );
  assert.equal(loadSellerDropSession("kd_noncanonical_salt", session), null);

  assert.equal(isValidDropStatus("Settled"), true);
  assert.equal(isValidDropStatus("UnknownState"), false);
});

test("buildDeliveryLink formats absolute and relative /d/[id]#s=... links and rejects empty salt", () => {
  const link = buildDeliveryLink(
    "https://demo.kagidrop.app/",
    "kd_01JE0ABC1234567890XYZ123",
    "k9P2mV8xQ4rT7nB1wZ5cAA"
  );
  assert.equal(
    link.fullUrl,
    "https://demo.kagidrop.app/d/kd_01JE0ABC1234567890XYZ123#s=k9P2mV8xQ4rT7nB1wZ5cAA"
  );
  assert.equal(link.basePath, "https://demo.kagidrop.app/d/kd_01JE0ABC1234567890XYZ123");
  assert.equal(link.fragment, "#s=k9P2mV8xQ4rT7nB1wZ5cAA");

  const relLink = buildDeliveryLink("", "kd_01JE0ABC1234567890XYZ123", "k9P2mV8xQ4rT7nB1wZ5cAA");
  assert.equal(relLink.fullUrl, "/d/kd_01JE0ABC1234567890XYZ123#s=k9P2mV8xQ4rT7nB1wZ5cAA");

  assert.throws(() => buildDeliveryLink("", "kd_123", ""), /non-empty/);
});
