import test from "node:test";
import assert from "node:assert/strict";
import {
  buildAskSellerMessage,
  extractSaltFromHash,
  extractSaltFromManualInput,
  parseSaltBase64Url,
  SALT_B64URL_RE,
} from "./salt.ts";

const VALID_SALT = "k9P2mV8xQ4rT7nB1wZ5cAA";

test("parseSaltBase64Url accepts canonical 22-char base64url 16-byte salts", () => {
  const parsed = parseSaltBase64Url(VALID_SALT);
  assert.equal(parsed.ok, true);
  if (parsed.ok) {
    assert.equal(parsed.saltB64url, VALID_SALT);
    assert.equal(parsed.bytes.length, 16);
  }
  assert.ok(SALT_B64URL_RE.test(VALID_SALT));

  // Verify exact decoded bytes for an all-zero 16-byte salt ("AAAAAAAAAAAAAAAAAAAAAA")
  const zeroSalt = parseSaltBase64Url("AAAAAAAAAAAAAAAAAAAAAA");
  assert.equal(zeroSalt.ok, true);
  if (zeroSalt.ok) {
    assert.deepEqual(Array.from(zeroSalt.bytes), new Array(16).fill(0));
  }

  // Verify '-' and '_' base64url alphabet characters decode cleanly to 16 bytes
  const urlSafeSalt = parseSaltBase64Url("-_8AAAAAAAAAAAAAAAAAAA");
  assert.equal(urlSafeSalt.ok, true);
  if (urlSafeSalt.ok) {
    assert.equal(urlSafeSalt.bytes[0], 0xfb);
    assert.equal(urlSafeSalt.bytes[1], 0xff);
    assert.equal(urlSafeSalt.bytes.length, 16);
  }
});

test("parseSaltBase64Url rejects missing, non-canonical trailing bits, padded, short, long, and standard base64 (+ or /) salts", () => {
  const empty = parseSaltBase64Url("");
  assert.equal(empty.ok, false);
  if (!empty.ok) {
    assert.equal(empty.reason, "missing");
  }

  for (const validLastChar of ["A", "Q", "g", "w"]) {
    const candidate = `k9P2mV8xQ4rT7nB1wZ5cA${validLastChar}`;
    const res = parseSaltBase64Url(candidate);
    assert.equal(res.ok, true, `expected canonical '${candidate}' to pass`);
  }

  for (const invalid of [
    "short-salt",
    "k9P2mV8xQ4rT7nB1wZ5cA", // 21 chars
    "k9P2mV8xQ4rT7nB1wZ5cAAA", // 23 chars
    "k9P2mV8xQ4rT7nB1wZ5cAB", // non-zero trailing bits (Rust URL_SAFE_NO_PAD rejects)
    "k9P2mV8xQ4rT7nB1wZ5cAC", // non-zero trailing bits
    "k9P2mV8xQ4rT7nB1wZ5cAz", // non-zero trailing bits
    "k9P2mV8xQ4rT7nB1wZ5cA1", // non-zero trailing bits
    "k9P2mV8xQ4rT7nB1wZ5cA_", // non-zero trailing bits
    "AbCdEfGhIjKlMnOpQrSt==", // padded
    "k9P2mV8xQ4rT7nB1wZ5c+A", // standard base64 '+'
    "k9P2mV8xQ4rT7nB1wZ5c/A", // standard base64 '/'
    "k9P2mV8xQ4rT7nB1wZ5c A", // space
    "k9P2mV8xQ4rT7nB1wZ5c!@", // symbols
  ]) {
    const res = parseSaltBase64Url(invalid);
    assert.equal(res.ok, false, `expected '${invalid}' to fail validation`);
    if (!res.ok) {
      assert.equal(res.reason, "invalid");
    }
  }
});

test("extractSaltFromHash parses #s strictly without URLSearchParams + corruption", () => {
  assert.deepEqual(extractSaltFromHash(""), {
    ok: false,
    reason: "missing",
    message: "Missing decryption salt (#s) in the URL fragment.",
  });

  assert.equal(extractSaltFromHash("#other=123").ok, false);

  const direct = extractSaltFromHash(`#s=${VALID_SALT}`);
  assert.equal(direct.ok, true);
  if (direct.ok) {
    assert.equal(direct.saltB64url, VALID_SALT);
  }

  const multiParam = extractSaltFromHash(`#utm=1&s=${VALID_SALT}&v=2`);
  assert.equal(multiParam.ok, true);
  if (multiParam.ok) {
    assert.equal(multiParam.saltB64url, VALID_SALT);
  }

  // '+' must be rejected rather than converted to space by URLSearchParams
  const plusRes = extractSaltFromHash("#s=k9P2mV8xQ4rT7nB1wZ5c+A");
  assert.equal(plusRes.ok, false);
  if (!plusRes.ok) {
    assert.equal(plusRes.reason, "invalid");
  }

  // URL-encoded '=', duplicate #s, and non-canonical 22nd character must be rejected
  assert.equal(extractSaltFromHash("#s=k9P2mV8xQ4rT7nB1wZ5c%3D").ok, false);
  assert.equal(extractSaltFromHash(`#s=${VALID_SALT}&s=${VALID_SALT}`).ok, false);
  const nonCanonical = extractSaltFromHash("#s=k9P2mV8xQ4rT7nB1wZ5cAB");
  assert.equal(nonCanonical.ok, false);
  if (!nonCanonical.ok) {
    assert.equal(nonCanonical.reason, "invalid");
  }
});

test("buildAskSellerMessage creates a plain-language request without leaking any secret", () => {
  const msg = buildAskSellerMessage({
    dropId: "kd_01JE0ABC1234567890XYZ123",
    filename: "bali-brand-kit-v3.zip",
  });
  assert.ok(msg.includes("kd_01JE0ABC1234567890XYZ123"));
  assert.ok(msg.includes("bali-brand-kit-v3.zip"));
  assert.ok(msg.includes("#s=..."));
  assert.equal(msg.includes("!"), false);
});

test("extractSaltFromManualInput accepts bare salt, #s=, s=, and full /d/[id]#s=... URLs cleanly", () => {
  const empty = extractSaltFromManualInput("   ");
  assert.equal(empty.ok, false);
  if (!empty.ok) {
    assert.equal(empty.reason, "missing");
  }

  for (const input of [
    `  ${VALID_SALT}  `,
    `#s=${VALID_SALT}`,
    `s=${VALID_SALT}`,
    `https://kagidrop.app/d/kd_01JE0ABC1234567890XYZ123#utm=1&s=${VALID_SALT}`,
    `/d/kd_01je0abc1234567890xyz123#s=${VALID_SALT}`,
  ]) {
    const res = extractSaltFromManualInput(input);
    assert.equal(res.ok, true, `expected '${input}' to parse`);
    if (res.ok) {
      assert.equal(res.saltB64url, VALID_SALT);
    }
  }

  const nonCanonical = extractSaltFromManualInput(
    "https://kagidrop.app/d/kd_01JE0ABC1234567890XYZ123#s=k9P2mV8xQ4rT7nB1wZ5cAB"
  );
  assert.equal(nonCanonical.ok, false);
  if (!nonCanonical.ok) {
    assert.equal(nonCanonical.reason, "invalid");
  }
});
