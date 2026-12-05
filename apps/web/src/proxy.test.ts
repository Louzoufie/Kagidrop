import test from "node:test";
import assert from "node:assert/strict";
import { NextRequest } from "next/server.js";
import { config, proxy } from "./proxy.ts";
import { SECURITY_HEADERS } from "./lib/csp.ts";

test("proxy propagates unique x-nonce, Content-Security-Policy, and SECURITY_HEADERS in production with R2_PUBLIC_ORIGIN", () => {
  const env = process.env as Record<string, string | undefined>;
  const prevNodeEnv = env.NODE_ENV;
  const prevR2 = env.R2_PUBLIC_ORIGIN;
  try {
    env.NODE_ENV = "production";
    env.R2_PUBLIC_ORIGIN = "https://blobs.demo.kagidrop.app/path/";

    const request = new NextRequest("https://kagidrop.test/dashboard", {
      headers: {
        "next-router-prefetch": "1",
        purpose: "prefetch",
        "x-custom": "keep-me",
      },
    });

    const response = proxy(request);
    const responseCsp = response.headers.get("Content-Security-Policy");
    const forwardedHeadersOverride = response.headers.get(
      "x-middleware-override-headers"
    );
    const forwardedNonce = response.headers.get("x-middleware-request-x-nonce");
    const forwardedCsp = response.headers.get(
      "x-middleware-request-content-security-policy"
    );

    assert.ok(responseCsp);
    assert.ok(forwardedNonce);
    assert.equal(forwardedCsp, responseCsp);
    assert.ok(forwardedHeadersOverride?.includes("x-nonce"));
    assert.ok(forwardedHeadersOverride?.includes("content-security-policy"));
    assert.ok(
      responseCsp.includes(`script-src 'self' 'nonce-${forwardedNonce}';`)
    );
    assert.equal(responseCsp.includes("'unsafe-eval'"), false);
    assert.equal(responseCsp.includes("'unsafe-inline'; style-src"), false);
    assert.ok(
      responseCsp.includes(
        "img-src 'self' blob: data: https://blobs.demo.kagidrop.app; connect-src 'self' https://blobs.demo.kagidrop.app;"
      )
    );

    for (const [headerName, expectedValue] of Object.entries(SECURITY_HEADERS)) {
      assert.equal(response.headers.get(headerName), expectedValue);
    }

    const secondResponse = proxy(new NextRequest("https://kagidrop.test/"));
    const secondNonce = secondResponse.headers.get(
      "x-middleware-request-x-nonce"
    );
    assert.ok(secondNonce);
    assert.notEqual(secondNonce, forwardedNonce);
  } finally {
    if (prevNodeEnv === undefined) {
      delete env.NODE_ENV;
    } else {
      env.NODE_ENV = prevNodeEnv;
    }
    if (prevR2 === undefined) {
      delete env.R2_PUBLIC_ORIGIN;
    } else {
      env.R2_PUBLIC_ORIGIN = prevR2;
    }
  }
});

test("config.matcher covers app routes, /icon.svg, and /api-info while excluding /api and Next internals", () => {
  assert.deepEqual(config.matcher, [
    "/((?!api(?:/|$)|_next/static|_next/image|favicon.ico).*)",
  ]);

  const matcherSource = config.matcher[0];
  const innerPattern = matcherSource.slice(1);
  const regex = new RegExp(`^/${innerPattern}$`);

  assert.equal(regex.test("/"), true);
  assert.equal(regex.test("/d/demo-drop"), true);
  assert.equal(regex.test("/dashboard"), true);
  assert.equal(regex.test("/unknown-route"), true);
  assert.equal(regex.test("/icon.svg"), true);
  assert.equal(regex.test("/api-info"), true);

  assert.equal(regex.test("/api"), false);
  assert.equal(regex.test("/api/health"), false);
  assert.equal(regex.test("/_next/static/chunks/main.js"), false);
  assert.equal(regex.test("/_next/image?url=foo"), false);
  assert.equal(regex.test("/favicon.ico"), false);
});
