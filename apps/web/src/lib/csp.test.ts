import test from "node:test";
import assert from "node:assert/strict";
import {
  _resetR2OriginWarningCacheForTest,
  buildContentSecurityPolicy,
  generateCspNonce,
  sanitizeR2PublicOrigin,
  SECURITY_HEADERS,
} from "./csp.ts";

test("generateCspNonce produces unique 128-bit base64 tokens", () => {
  const first = generateCspNonce();
  const second = generateCspNonce();

  assert.notEqual(first, second);
  assert.equal(Buffer.from(first, "base64").byteLength, 16);
  assert.equal(Buffer.from(second, "base64").byteLength, 16);
  assert.match(first, /^[A-Za-z0-9+/]{22}==$/);
});

test("buildContentSecurityPolicy emits strict production directives with normalized R2 origin", () => {
  const nonce = generateCspNonce();
  const csp = buildContentSecurityPolicy({
    nonce,
    nodeEnv: "production",
    r2PublicOrigin: "https://blobs.demo.kagidrop.app/path/",
  });

  assert.equal(
    csp,
    [
      "default-src 'self'",
      `script-src 'self' 'nonce-${nonce}'`,
      "style-src 'self' 'unsafe-inline'",
      "font-src 'self'",
      "img-src 'self' blob: data: https://blobs.demo.kagidrop.app",
      "connect-src 'self' https://blobs.demo.kagidrop.app",
      "object-src 'none'",
      "base-uri 'self'",
      "form-action 'self'",
      "frame-ancestors 'none'",
    ].join("; ")
  );

  const scriptDirective = csp
    .split("; ")
    .find((directive) => directive.startsWith("script-src "));
  assert.ok(scriptDirective);
  assert.equal(scriptDirective.includes("'unsafe-eval'"), false);
  assert.equal(scriptDirective.includes("'unsafe-inline'"), false);
});

test("buildContentSecurityPolicy omits R2 origin cleanly when unset or whitespace", () => {
  const nonce = generateCspNonce();

  for (const emptyValue of [undefined, "", "   \t\n  "]) {
    const csp = buildContentSecurityPolicy({
      nonce,
      nodeEnv: "production",
      r2PublicOrigin: emptyValue,
    });
    assert.ok(csp.includes("img-src 'self' blob: data:; connect-src 'self';"));
    assert.equal(csp.includes("undefined"), false);
    assert.equal(csp.includes("  "), false);
  }
});

test("sanitizeR2PublicOrigin rejects malformed or hostile values and warns once per distinct value", () => {
  _resetR2OriginWarningCacheForTest();
  const warnings: string[] = [];
  const originalWarn = console.warn;
  console.warn = (...args: unknown[]) => {
    warnings.push(args.map(String).join(" "));
  };

  try {
    const hostileValues = [
      "javascript:alert(1)",
      "https://ok.app; script-src *",
      "https://ok.app https://evil.app",
      "ftp://blobs.example.com",
      "https://user:pass@blobs.example.com",
      "https://*.app",
      "https://*.demo.kagidrop.app",
      "not-a-valid-url",
    ];

    for (const value of hostileValues) {
      assert.equal(sanitizeR2PublicOrigin(value), null);
      assert.equal(sanitizeR2PublicOrigin(value), null);
    }

    assert.equal(warnings.length, hostileValues.length);

    const csp = buildContentSecurityPolicy({
      nonce: generateCspNonce(),
      nodeEnv: "production",
      r2PublicOrigin: "https://ok.app; script-src *",
    });
    assert.equal(csp.includes("ok.app"), false);
    assert.equal(csp.includes("script-src *"), false);
  } finally {
    console.warn = originalWarn;
  }
});

test("buildContentSecurityPolicy rejects cleartext http R2 origins in production but allows them in development", () => {
  _resetR2OriginWarningCacheForTest();
  const warnings: string[] = [];
  const originalWarn = console.warn;
  console.warn = (...args: unknown[]) => {
    warnings.push(args.map(String).join(" "));
  };

  try {
    const nonce = generateCspNonce();
    const prodCsp = buildContentSecurityPolicy({
      nonce,
      nodeEnv: "production",
      r2PublicOrigin: "http://blobs.local:9000",
    });
    assert.equal(prodCsp.includes("blobs.local"), false);
    assert.ok(prodCsp.includes("img-src 'self' blob: data:; connect-src 'self';"));
    assert.equal(warnings.length, 1);

    const devCsp = buildContentSecurityPolicy({
      nonce,
      nodeEnv: "development",
      r2PublicOrigin: "http://blobs.local:9000/bucket",
    });
    assert.ok(
      devCsp.includes(
        "img-src 'self' blob: data: http://blobs.local:9000; connect-src 'self' http://blobs.local:9000;"
      )
    );
  } finally {
    console.warn = originalWarn;
  }
});

test("buildContentSecurityPolicy includes unsafe-eval only in development", () => {
  const nonce = generateCspNonce();
  const devCsp = buildContentSecurityPolicy({
    nonce,
    nodeEnv: "development",
    r2PublicOrigin: undefined,
  });

  assert.ok(devCsp.includes(`script-src 'self' 'nonce-${nonce}' 'unsafe-eval';`));
  assert.ok(devCsp.includes("object-src 'none'"));
  assert.ok(devCsp.includes("frame-ancestors 'none'"));
});

test("SECURITY_HEADERS specifies strict companion headers", () => {
  assert.deepEqual(SECURITY_HEADERS, {
    "X-Frame-Options": "DENY",
    "X-Content-Type-Options": "nosniff",
    "Referrer-Policy": "no-referrer",
    "Permissions-Policy": "camera=(), geolocation=(), microphone=()",
  });
});

test("buildContentSecurityPolicy rejects short nonces and nonces with embedded '=' characters", () => {
  for (const badNonce of [
    "",
    "short",
    "abc123==",
    "abcdefghijklmno",
    "abcdefghijklmnop=qrst==",
    "a=b",
    "abcdefghijklmnop===",
  ]) {
    assert.throws(
      () =>
        buildContentSecurityPolicy({
          nonce: badNonce,
          nodeEnv: "production",
          r2PublicOrigin: undefined,
        }),
      /CSP nonce/
    );
  }
});

test("buildContentSecurityPolicy honors explicit r2PublicOrigin: undefined even when process.env.R2_PUBLIC_ORIGIN is set", () => {
  const env = process.env as Record<string, string | undefined>;
  const prevOrigin = env.R2_PUBLIC_ORIGIN;
  const prevNodeEnv = env.NODE_ENV;
  try {
    env.R2_PUBLIC_ORIGIN = "https://env.demo.kagidrop.app";
    env.NODE_ENV = "development";

    const nonce = generateCspNonce();
    const csp = buildContentSecurityPolicy({
      nonce,
      nodeEnv: undefined,
      r2PublicOrigin: undefined,
    });

    assert.equal(csp.includes("env.demo.kagidrop.app"), false);
    assert.equal(csp.includes("'unsafe-eval'"), false);
    assert.ok(csp.includes("img-src 'self' blob: data:; connect-src 'self';"));
  } finally {
    if (prevOrigin === undefined) {
      delete env.R2_PUBLIC_ORIGIN;
    } else {
      env.R2_PUBLIC_ORIGIN = prevOrigin;
    }
    if (prevNodeEnv === undefined) {
      delete env.NODE_ENV;
    } else {
      env.NODE_ENV = prevNodeEnv;
    }
  }
});
