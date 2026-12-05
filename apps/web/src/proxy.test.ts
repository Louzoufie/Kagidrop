import test from "node:test";
import assert from "node:assert/strict";
import { NextRequest } from "next/server.js";
import { config, proxy } from "./proxy.ts";
import { SECURITY_HEADERS } from "./lib/csp.ts";

test("proxy propagates unique x-nonce, Content-Security-Policy, and SECURITY_HEADERS", () => {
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
  assert.ok(responseCsp.includes(`script-src 'self' 'nonce-${forwardedNonce}'`));

  for (const [headerName, expectedValue] of Object.entries(SECURITY_HEADERS)) {
    assert.equal(response.headers.get(headerName), expectedValue);
  }

  const secondResponse = proxy(new NextRequest("https://kagidrop.test/"));
  const secondNonce = secondResponse.headers.get("x-middleware-request-x-nonce");
  assert.ok(secondNonce);
  assert.notEqual(secondNonce, forwardedNonce);
});

test("config.matcher covers app routes without prefetch exclusions and excludes static/api/icon paths", () => {
  assert.deepEqual(config.matcher, [
    "/((?!api|_next/static|_next/image|favicon.ico|icon.svg).*)",
  ]);

  const matcherSource = config.matcher[0];
  const innerPattern = matcherSource.slice(1);
  const regex = new RegExp(`^/${innerPattern}$`);

  assert.equal(regex.test("/"), true);
  assert.equal(regex.test("/d/demo-drop"), true);
  assert.equal(regex.test("/dashboard"), true);
  assert.equal(regex.test("/unknown-route"), true);

  assert.equal(regex.test("/api/health"), false);
  assert.equal(regex.test("/_next/static/chunks/main.js"), false);
  assert.equal(regex.test("/_next/image?url=foo"), false);
  assert.equal(regex.test("/favicon.ico"), false);
  assert.equal(regex.test("/icon.svg"), false);
});
