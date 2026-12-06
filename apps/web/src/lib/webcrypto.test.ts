import test from "node:test";
import assert from "node:assert/strict";
import {
  decryptAndVerifyCiphertext,
  DOWNLOAD_REVOKE_DELAY_MS,
  fetchCiphertextBytes,
  normalizePreimageHex,
  normalizePreimageToLowerHex,
  toArrayBufferBytes,
  triggerVerifiedDownload,
  WebCryptoError,
  type DownloadDocumentLike,
} from "./webcrypto.ts";

function hexToBytes(hex: string): Uint8Array<ArrayBuffer> {
  const out = new Uint8Array(new ArrayBuffer(hex.length / 2));
  for (let i = 0; i < out.length; i += 1) {
    out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
  }
  return out;
}

// Golden ciphertext vector generated directly by Rust (`hkdf =0.13.0`, `aes-gcm =0.11.1`,
// `sha2 =0.11.3`, `base64 0.22`) matching `apps/api/src/domain/crypto.rs` (`nonce[12] || ct || tag[16]`,
// `HKDF-SHA256(ikm = K, salt = s, info = "kagidrop-aes-256-gcm-v1")`, empty AAD).
const RUST_GOLDEN_VECTOR = {
  kHex: "11".repeat(32),
  saltB64url: "IiIiIiIiIiIiIiIiIiIiIg",
  plaintextText: "kagidrop-rust-interop-golden-vector-2026",
  plaintextSha256:
    "14afc9618dd2082daf6b944b32460048096539bad7a7d107c221f8f60ceca58f",
  ciphertextSha256:
    "cbf4167ba1453830079a924a94596d0e0b1f50df740e79ce2c9ac38469f8e446",
  blobHex:
    "3333333333333333333333336d9d63620e1b769aeadd2c268aae06b7c5a0b85045061e4d89ad907d71c85e846a1d8622734c6465ed5650c826861125e3fc07bcddf3e472",
} as const;

test("decryptAndVerifyCiphertext decrypts authentic Rust crypto.rs HKDF-SHA256 + AES-256-GCM golden vector", async () => {
  const ciphertextBytes = hexToBytes(RUST_GOLDEN_VECTOR.blobHex);
  const expectedPlaintext = new TextEncoder().encode(
    RUST_GOLDEN_VECTOR.plaintextText
  );

  const result = await decryptAndVerifyCiphertext({
    ciphertextBytes,
    preimageHex: RUST_GOLDEN_VECTOR.kHex,
    saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
    expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
    expectedPlaintextSizeBytes: expectedPlaintext.byteLength,
    expectedCiphertextSha256: RUST_GOLDEN_VECTOR.ciphertextSha256,
  });

  assert.equal(
    new TextDecoder().decode(result.plaintextBytes),
    RUST_GOLDEN_VECTOR.plaintextText
  );
  assert.equal(result.plaintextSha256, RUST_GOLDEN_VECTOR.plaintextSha256);
  assert.ok(result.plaintextBytes.buffer instanceof ArrayBuffer);
});

test("normalizePreimageHex accepts 0x/0X prefix, whitespace, and mixed case while rejecting invalid inputs", () => {
  const raw = "ab".repeat(32);
  const prefixed = `  0x${raw.slice(0, 32).toUpperCase()} ${raw.slice(32)} \n`;
  const normalizedBytes = normalizePreimageHex(prefixed);
  assert.equal(normalizedBytes.byteLength, 32);
  assert.ok(normalizedBytes.buffer instanceof ArrayBuffer);
  assert.equal(normalizePreimageToLowerHex(`0X${raw}`), raw);

  for (const invalid of [
    "",
    "0x" + "ab".repeat(31),
    "ab".repeat(33),
    "zz".repeat(32),
    "0 x" + raw,
  ]) {
    assert.throws(
      () => normalizePreimageHex(invalid),
      (err: unknown) =>
        err instanceof WebCryptoError && err.code === "invalid-preimage"
    );
  }

  const owned = toArrayBufferBytes(new Uint8Array([1, 2, 3]));
  assert.ok(owned.buffer instanceof ArrayBuffer);
  assert.deepEqual([...owned], [1, 2, 3]);
});

test("decryptAndVerifyCiphertext rejects wrong K, wrong #s, tampered ciphertext/tag, corrupt blobs, and SHA-256/size mismatch", async () => {
  const ciphertextBytes = hexToBytes(RUST_GOLDEN_VECTOR.blobHex);
  const expectedLen = new TextEncoder().encode(
    RUST_GOLDEN_VECTOR.plaintextText
  ).byteLength;

  // 0x-prefixed K with whitespace succeeds
  const withPrefix = await decryptAndVerifyCiphertext({
    ciphertextBytes,
    preimageHex: `  0x${RUST_GOLDEN_VECTOR.kHex.toUpperCase()}  `,
    saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
    expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
    expectedPlaintextSizeBytes: expectedLen,
  });
  assert.equal(withPrefix.plaintextBytes.byteLength, expectedLen);

  // Wrong preimage K -> decrypt-auth-failed
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: "12" + "11".repeat(31),
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "decrypt-auth-failed"
  );

  // Wrong #s salt -> decrypt-auth-failed
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: "k9P2mV8xQ4rT7nB1wZ5cAA",
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "decrypt-auth-failed"
  );

  // Malformed #s salt -> invalid-salt
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: "not-a-valid-salt",
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "invalid-salt"
  );

  // Tampered auth tag (last byte) -> decrypt-auth-failed
  const tamperedTag = new Uint8Array(ciphertextBytes);
  tamperedTag[tamperedTag.length - 1] ^= 0xff;
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes: tamperedTag,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "decrypt-auth-failed"
  );

  // Truncated blob < 28 bytes -> ciphertext-corrupt
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes: ciphertextBytes.subarray(0, 27),
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "ciphertext-corrupt"
  );

  // Tampered expectedCiphertextSha256 -> ciphertext-corrupt
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen,
        expectedCiphertextSha256: "f".repeat(64),
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "ciphertext-corrupt"
  );

  // Tampered plaintext SHA-256 -> hash-mismatch
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: "0".repeat(64),
        expectedPlaintextSizeBytes: expectedLen,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "hash-mismatch"
  );

  // Size mismatch -> hash-mismatch
  await assert.rejects(
    () =>
      decryptAndVerifyCiphertext({
        ciphertextBytes,
        preimageHex: RUST_GOLDEN_VECTOR.kHex,
        saltB64url: RUST_GOLDEN_VECTOR.saltB64url,
        expectedPlaintextSha256: RUST_GOLDEN_VECTOR.plaintextSha256,
        expectedPlaintextSizeBytes: expectedLen + 1,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "hash-mismatch"
  );
});

test("fetchCiphertextBytes executes zero-custom-header GET and validates resource URL", async () => {
  let capturedUrl = "";
  let capturedInit: RequestInit | undefined;
  const payload = hexToBytes(RUST_GOLDEN_VECTOR.blobHex);

  const bytes = await fetchCiphertextBytes({
    ciphertextUrl: "https://cdn.kagidrop.example/drops/kd_123/ciphertext.bin",
    fetchImpl: async (input, init) => {
      capturedUrl = String(input);
      capturedInit = init;
      return new Response(payload, { status: 200 });
    },
  });

  assert.equal(
    capturedUrl,
    "https://cdn.kagidrop.example/drops/kd_123/ciphertext.bin"
  );
  assert.equal(capturedInit?.method, "GET");
  assert.equal(capturedInit?.headers, undefined);
  assert.deepEqual(bytes, payload);

  await assert.rejects(
    () =>
      fetchCiphertextBytes({
        ciphertextUrl: "http://evil.example/ciphertext.bin",
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "fetch-failed"
  );

  await assert.rejects(
    () =>
      fetchCiphertextBytes({
        ciphertextUrl: "/api/drops/kd_123/ciphertext",
        fetchImpl: async () => new Response("Not Found", { status: 404 }),
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "fetch-failed"
  );

  // Forwards AbortSignal and rethrows AbortError without wrapping into fetch-failed
  const controller = new AbortController();
  let capturedSignal: AbortSignal | undefined;
  await assert.rejects(
    () =>
      fetchCiphertextBytes({
        ciphertextUrl: "/api/drops/kd_123/ciphertext",
        signal: controller.signal,
        fetchImpl: async (_url, init) => {
          capturedSignal = init?.signal ?? undefined;
          throw new DOMException("Aborted", "AbortError");
        },
      }),
    (err: unknown) => err instanceof DOMException && err.name === "AbortError"
  );
  assert.equal(capturedSignal, controller.signal);

  // Mid-stream body read failure after 200 OK maps to fetch-failed rather than decrypt-auth-failed
  await assert.rejects(
    () =>
      fetchCiphertextBytes({
        ciphertextUrl: "/api/drops/kd_123/ciphertext",
        fetchImpl: async () =>
          ({
            ok: true,
            status: 200,
            arrayBuffer: async () => {
              throw new TypeError("stream truncated");
            },
          }) as unknown as Response,
      }),
    (err: unknown) =>
      err instanceof WebCryptoError && err.code === "fetch-failed"
  );
});

test("decryptAndVerifyCiphertext supports 0-byte plaintext blobs and non-zero byteOffset subarrays", async () => {
  const kHex = "22".repeat(32);
  const kBytes = normalizePreimageHex(kHex);
  const sB64url = RUST_GOLDEN_VECTOR.saltB64url;
  const sBytes = Uint8Array.from(
    atob(`${sB64url.replace(/-/g, "+").replace(/_/g, "/")}==`),
    (c) => c.charCodeAt(0)
  );
  const hkdfKey = await crypto.subtle.importKey("raw", kBytes, "HKDF", false, [
    "deriveKey",
  ]);
  const aesKey = await crypto.subtle.deriveKey(
    {
      name: "HKDF",
      hash: "SHA-256",
      salt: sBytes,
      info: new TextEncoder().encode("kagidrop-aes-256-gcm-v1"),
    },
    hkdfKey,
    { name: "AES-GCM", length: 256 },
    false,
    ["encrypt"]
  );
  const iv = new Uint8Array(12).fill(7);
  const ctAndTag = new Uint8Array(
    await crypto.subtle.encrypt(
      { name: "AES-GCM", iv, tagLength: 128 },
      aesKey,
      new Uint8Array(0)
    )
  );
  const padded = new Uint8Array(5 + 12 + ctAndTag.byteLength);
  padded.set(iv, 5);
  padded.set(ctAndTag, 17);
  const subView = padded.subarray(5);
  const emptySha =
    "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

  const result = await decryptAndVerifyCiphertext({
    ciphertextBytes: subView,
    preimageHex: kHex,
    saltB64url: sB64url,
    expectedPlaintextSha256: emptySha,
    expectedPlaintextSizeBytes: 0,
  });

  assert.equal(result.plaintextBytes.byteLength, 0);
  assert.equal(result.plaintextSha256, emptySha);
});

test("triggerVerifiedDownload creates canonical Blob, clicks <a download>, and defers URL.revokeObjectURL by 10s", () => {
  const createdBlobs: Blob[] = [];
  const revokedUrls: string[] = [];
  const scheduledTimers: Array<{ ms: number; cb: () => void }> = [];
  const createdAnchors: Array<{
    href: string;
    download: string;
    style: { display: string };
    clicked: boolean;
    removed: boolean;
    click: () => void;
    remove: () => void;
  }> = [];

  const mockDocument: DownloadDocumentLike = {
    createElement: () => {
      const node = {
        href: "",
        download: "",
        style: { display: "" },
        clicked: false,
        removed: false,
        click() {
          this.clicked = true;
        },
        remove() {
          this.removed = true;
        },
      };
      createdAnchors.push(node);
      return node;
    },
    body: {
      appendChild: () => {},
    },
  };

  const plaintext = new Uint8Array(new ArrayBuffer(4));
  plaintext.set([0x89, 0x50, 0x4e, 0x47]);

  const res = triggerVerifiedDownload({
    plaintextBytes: plaintext,
    filename: "kit.zip",
    fileType: "zip",
    documentObj: mockDocument,
    urlApi: {
      createObjectURL: (blob) => {
        createdBlobs.push(blob);
        return "blob:https://kagidrop.test/verified-123";
      },
      revokeObjectURL: (url) => {
        revokedUrls.push(url);
      },
    },
    setTimeoutFn: (cb, ms) => {
      scheduledTimers.push({ cb, ms });
      return 99 as unknown as ReturnType<typeof setTimeout>;
    },
    clearTimeoutFn: () => {},
  });

  assert.equal(createdBlobs.length, 1);
  assert.equal(createdBlobs[0].type, "application/zip");
  assert.equal(createdBlobs[0].size, 4);
  assert.equal(res.objectUrl, "blob:https://kagidrop.test/verified-123");
  assert.equal(createdAnchors.length, 1);
  assert.equal(createdAnchors[0].href, "blob:https://kagidrop.test/verified-123");
  assert.equal(createdAnchors[0].download, "kit.zip");
  assert.equal(createdAnchors[0].clicked, true);
  assert.equal(createdAnchors[0].removed, true);

  assert.equal(revokedUrls.length, 0);
  assert.equal(scheduledTimers.length, 1);
  assert.equal(scheduledTimers[0].ms, DOWNLOAD_REVOKE_DELAY_MS);
  assert.equal(DOWNLOAD_REVOKE_DELAY_MS, 10_000);

  scheduledTimers[0].cb();
  assert.deepEqual(revokedUrls, ["blob:https://kagidrop.test/verified-123"]);
});
