import assert from "node:assert/strict";

const EXAMPLE_WORKER_PUBKEY_HEX =
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c";
const HEX_64_RE = /^[0-9a-f]{64}$/;

const baseUrl = (process.env.VERIFY_BASE_URL ?? "http://127.0.0.1:13001").replace(
  /\/+$/,
  ""
);

function verifyWorkerPubkeyConfig() {
  const kagidropEnv = (process.env.KAGIDROP_ENV ?? "").trim().toLowerCase();
  const nextPublic = (process.env.NEXT_PUBLIC_WORKER_PUBKEY_ED25519 ?? "").trim();
  const expectedBackend = (process.env.EXPECTED_WORKER_PUBKEY_ED25519 ?? "").trim();

  if (nextPublic.length > 0) {
    assert.match(
      nextPublic,
      HEX_64_RE,
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must be 64-char lowercase hex"
    );
  }
  if (expectedBackend.length > 0) {
    assert.match(
      expectedBackend,
      HEX_64_RE,
      "EXPECTED_WORKER_PUBKEY_ED25519 must be 64-char lowercase hex"
    );
    if (nextPublic.length > 0) {
      assert.equal(
        nextPublic,
        expectedBackend,
        "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 must match EXPECTED_WORKER_PUBKEY_ED25519"
      );
    }
  }
  if (kagidropEnv === "production") {
    assert.ok(
      nextPublic.length === 64,
      "KAGIDROP_ENV=production requires NEXT_PUBLIC_WORKER_PUBKEY_ED25519"
    );
    assert.notEqual(
      nextPublic,
      EXAMPLE_WORKER_PUBKEY_HEX,
      "KAGIDROP_ENV=production forbids EXAMPLE_WORKER_PUBKEY_HEX"
    );
    assert.ok(
      expectedBackend.length === 64,
      "KAGIDROP_ENV=production requires EXPECTED_WORKER_PUBKEY_ED25519"
    );
  }
}

async function waitUntilReady(timeoutMs = 10_000) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(`${baseUrl}/`);
      await res.text();
      return;
    } catch {
      await new Promise((r) => setTimeout(r, 250));
    }
  }
  throw new Error(`Timed out waiting for ${baseUrl}`);
}

async function fetchHtmlCheck(path, expectedStatus, headers = {}) {
  const res = await fetch(`${baseUrl}${path}`, { headers });
  assert.equal(res.status, expectedStatus, `${path} status mismatch`);
  const body = await res.text();
  const csp = res.headers.get("content-security-policy") || "";
  const match = csp.match(/'nonce-([^']+)'/);
  assert.ok(match, `${path} missing nonce in Content-Security-Policy: ${csp}`);
  const nonce = match[1];
  assert.ok(nonce.length >= 16, `${path} nonce shorter than 16 chars`);
  assert.equal(
    csp.includes("'unsafe-eval'"),
    false,
    `${path} production CSP leaked unsafe-eval`
  );
  assert.ok(csp.includes("object-src 'none'"));
  assert.ok(csp.includes("frame-ancestors 'none'"));

  assert.equal(res.headers.get("x-frame-options"), "DENY");
  assert.equal(res.headers.get("x-content-type-options"), "nosniff");
  assert.equal(res.headers.get("referrer-policy"), "no-referrer");
  assert.equal(
    res.headers.get("permissions-policy"),
    "camera=(), geolocation=(), microphone=()"
  );

  const scriptNonces = [...body.matchAll(/<script[^>]*nonce="([^"]+)"/g)].map(
    (m) => m[1]
  );
  assert.ok(scriptNonces.length > 0, `${path} had zero <script nonce=...> tags`);
  for (const tagNonce of scriptNonces) {
    assert.equal(tagNonce, nonce, `${path} script nonce mismatch`);
  }

  assert.ok(body.includes('id="main-content"'), `${path} missing #main-content`);
  assert.ok(
    body.includes('data-testid="skip-to-main"'),
    `${path} missing skip-to-main`
  );
  assert.ok(body.includes('data-testid="top-nav"'), `${path} missing top-nav`);
  assert.ok(
    body.includes('data-testid="live-devnet-badge"'),
    `${path} missing live-devnet-badge`
  );
  assert.ok(
    body.includes('data-testid="live-announcer"'),
    `${path} missing live-announcer`
  );

  return { path, nonce, body };
}

verifyWorkerPubkeyConfig();
await waitUntilReady();

const home1 = await fetchHtmlCheck("/", 200);
const home2 = await fetchHtmlCheck("/", 200);
assert.notEqual(home1.nonce, home2.nonce, "Consecutive / requests reused nonce");
assert.ok(
  home1.body.includes('data-testid="export-compliance-notice"'),
  "/ missing export-compliance-notice"
);
assert.ok(
  home1.body.includes("Seller Studio"),
  "/ missing Seller Studio SSR heading"
);
assert.ok(
  home1.body.includes("Deliver files with instant UDT settlement"),
  "/ missing primary h1 headline"
);
assert.ok(
  home1.body.includes('data-testid="seller-studio-workbench"'),
  "/ missing data-testid=seller-studio-workbench"
);
assert.ok(
  home1.body.includes('data-testid="seller-creation-skeleton"'),
  "/ missing data-testid=seller-creation-skeleton"
);
assert.ok(
  home1.body.includes("Package &amp; pricing"),
  "/ missing Package & pricing SSR section heading"
);
assert.ok(
  home1.body.includes("How atomic delivery works"),
  "/ missing How atomic delivery works SSR section heading"
);
assert.equal(
  home1.body.includes('data-testid="dropzone"'),
  false,
  "/ SSR must keep Dropzone gated behind /api/config so Cut #3 limit never flashes"
);
assert.ok(
  home1.body.includes('data-testid="demo-drop-cards"'),
  "/ missing data-testid=demo-drop-cards"
);
assert.equal(
  home1.body.includes("#s="),
  false,
  "/ SSR response must never contain #s fragment"
);

const buyer = await fetchHtmlCheck("/d/demo-drop", 200);
assert.ok(
  buyer.body.includes('data-route-scroll-padding="buyer"'),
  "/d/[id] missing data-route-scroll-padding=buyer"
);
assert.ok(
  buyer.body.includes('data-testid="buyer-loading-view"'),
  "/d/[id] missing data-testid=buyer-loading-view"
);
assert.ok(
  buyer.body.includes('aria-busy="true"'),
  "/d/[id] missing aria-busy=true on BuyerLoadingView"
);
assert.ok(
  buyer.body.includes("Loading Atomic Drop delivery"),
  "/d/[id] missing visually-hidden h1 on BuyerLoadingView"
);
assert.ok(
  buyer.body.includes('data-testid="viral-footer-cta"'),
  "/d/[id] missing viral-footer-cta"
);
assert.ok(
  buyer.body.includes("HTLC settlement stages"),
  "/d/[id] missing sticky HTLC settlement stages rail"
);
assert.ok(
  buyer.body.includes('data-testid="htlc-progress-rail"'),
  "/d/[id] missing data-testid=htlc-progress-rail"
);
for (const step of [1, 2, 3, 4]) {
  assert.ok(
    buyer.body.includes(`data-testid="htlc-step-${step}"`),
    `/d/[id] missing data-testid=htlc-step-${step}`
  );
}
assert.ok(
  buyer.body.includes('aria-current="step"'),
  "/d/[id] missing aria-current=step on active HTLC step"
);
assert.equal(
  buyer.body.includes("#s="),
  false,
  "/d/[id] SSR response must never contain #s fragment"
);

const dash = await fetchHtmlCheck("/dashboard", 200);
assert.ok(
  dash.body.includes("LSP Telemetry &amp; Demo Ops"),
  "/dashboard missing LSP Telemetry & Demo Ops SSR heading"
);
for (const testId of [
  "topology-strip",
  "node-card-buyer",
  "node-card-lsp",
  "node-card-seller",
  "kpi-lsp-fees",
  "kpi-settled-drops",
  "kpi-auto-refunds",
  "drops-telemetry-table",
  "rebalancer-card",
  "reset-channels-btn",
]) {
  assert.ok(
    dash.body.includes(`data-testid="${testId}"`),
    `/dashboard missing data-testid=${testId}`
  );
}
assert.equal(
  dash.body.includes("#s="),
  false,
  "/dashboard SSR response must never contain #s fragment"
);
const dash2 = await fetchHtmlCheck("/dashboard", 200, {
  purpose: "prefetch",
  "next-router-prefetch": "1",
});
assert.notEqual(
  dash.nonce,
  dash2.nonce,
  "Consecutive /dashboard requests reused nonce"
);
await fetchHtmlCheck("/nonexistent-404", 404);

const iconRes = await fetch(`${baseUrl}/icon.svg`);
assert.equal(iconRes.status, 200, "/icon.svg status mismatch");
assert.equal(iconRes.headers.get("x-frame-options"), "DENY");
assert.equal(iconRes.headers.get("x-content-type-options"), "nosniff");
assert.ok(
  (iconRes.headers.get("content-security-policy") || "").includes("object-src 'none'"),
  "/icon.svg missing Content-Security-Policy"
);

const nextChunkMatch = home1.body.match(/src="(\/_next\/static\/[^"]+\.js)"/);
assert.ok(nextChunkMatch, "/ missing /_next/static JS bundle script reference");
const chunkRes = await fetch(`${baseUrl}${nextChunkMatch[1]}`);
assert.equal(chunkRes.status, 200, `${nextChunkMatch[1]} status mismatch`);
const chunkBody = await chunkRes.text();
assert.ok(chunkBody.length > 0, `${nextChunkMatch[1]} returned empty body`);

console.log(
  JSON.stringify({
    ok: true,
    uniqueNoncesVerified: true,
    routesChecked: ["/","/d/demo-drop","/dashboard","/nonexistent-404","/icon.svg"],
    assetsChecked: [nextChunkMatch[1]],
  })
);
