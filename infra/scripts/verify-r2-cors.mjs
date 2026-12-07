import { pathToFileURL } from "node:url";

export function buildR2CorsPolicy(allowedOrigin = "https://demo.kagidrop.app") {
  return [
    {
      AllowedOrigins: [allowedOrigin],
      AllowedMethods: ["GET", "HEAD"],
      AllowedHeaders: [],
      ExposeHeaders: ["Content-Length", "ETag"],
      MaxAgeSeconds: 3600,
    },
  ];
}

export const REQUIRED_R2_CORS_POLICY = Object.freeze(buildR2CorsPolicy("https://demo.kagidrop.app"));

function normalizeOrigin(raw, label) {
  const trimmed = String(raw ?? "").trim();
  if (!trimmed) {
    throw new Error(`${label} is required`);
  }
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw new Error(`Invalid ${label} URL: ${trimmed}`);
  }
  if (parsed.protocol !== "https:" && parsed.protocol !== "http:") {
    throw new Error(`Unsupported ${label} protocol: ${parsed.protocol}`);
  }
  return parsed.origin;
}

export async function verifyR2Cors({
  origin = "https://demo.kagidrop.app",
  r2PublicOrigin,
  testObjectUrl,
  fetchImpl = fetch,
  timeoutMs = 10_000,
} = {}) {
  const normalizedOrigin = normalizeOrigin(origin, "origin");
  const targetUrl = String(testObjectUrl ?? "").trim()
    ? String(testObjectUrl).trim()
    : `${normalizeOrigin(r2PublicOrigin, "r2PublicOrigin")}/healthcheck-cors-probe`;

  // Simple GET with Origin header (matches browser fetchCiphertextBytes zero-custom-header GET)
  const getRes = await fetchImpl(targetUrl, {
    method: "GET",
    headers: { Origin: normalizedOrigin },
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!getRes.ok) {
    throw new Error(`R2 CORS GET ${targetUrl} failed with HTTP ${getRes.status}`);
  }
  const allowOrigin = getRes.headers?.get("access-control-allow-origin") ?? "";
  if (allowOrigin !== normalizedOrigin && allowOrigin !== "*") {
    throw new Error(
      `R2 GET response Access-Control-Allow-Origin mismatch: expected '${normalizedOrigin}' or '*', got '${allowOrigin}'`,
    );
  }
  const exposeHeaders = getRes.headers?.get("access-control-expose-headers") ?? "";
  const exposedList = exposeHeaders
    .split(",")
    .map((h) => h.trim().toLowerCase())
    .filter(Boolean);
  if (!exposedList.includes("content-length")) {
    await getRes.arrayBuffer().catch(() => {});
    throw new Error(
      `R2 GET Access-Control-Expose-Headers must include Content-Length, got '${exposeHeaders}'`,
    );
  }
  // Consume body cleanly so connections do not leak
  await getRes.arrayBuffer().catch(() => {});

  // OPTIONS preflight verification for browser compatibility
  const optRes = await fetchImpl(targetUrl, {
    method: "OPTIONS",
    headers: {
      Origin: normalizedOrigin,
      "Access-Control-Request-Method": "GET",
    },
    signal: AbortSignal.timeout(timeoutMs),
  });
  if (!optRes.ok) {
    await optRes.arrayBuffer().catch(() => {});
    throw new Error(`R2 CORS OPTIONS ${targetUrl} failed with HTTP ${optRes.status}`);
  }
  const optAllowOrigin = optRes.headers?.get("access-control-allow-origin") ?? "";
  if (optAllowOrigin !== normalizedOrigin && optAllowOrigin !== "*") {
    await optRes.arrayBuffer().catch(() => {});
    throw new Error(
      `R2 OPTIONS response Access-Control-Allow-Origin mismatch: expected '${normalizedOrigin}' or '*', got '${optAllowOrigin}'`,
    );
  }
  const allowMethodsRaw = optRes.headers?.get("access-control-allow-methods") ?? "";
  const allowMethods = allowMethodsRaw
    .split(",")
    .map((m) => m.trim().toUpperCase())
    .filter(Boolean);
  await optRes.arrayBuffer().catch(() => {});
  if (!allowMethods.includes("GET")) {
    throw new Error(
      `R2 OPTIONS Access-Control-Allow-Methods must include GET, got '${allowMethodsRaw}'`,
    );
  }

  return {
    ok: true,
    origin: normalizedOrigin,
    testObjectUrl: targetUrl,
    allowOrigin,
    allowMethods,
    exposeHeaders,
  };
}

async function main() {
  const args = new Set(process.argv.slice(2));
  if (args.has("--print-policy")) {
    const domain = process.env.KAGIDROP_DOMAIN?.trim();
    const origin = domain ? `https://${domain}` : "https://demo.kagidrop.app";
    process.stdout.write(`${JSON.stringify(buildR2CorsPolicy(origin), null, 2)}\n`);
    return;
  }

  const origin =
    process.env.CORS_ORIGIN?.trim() ||
    (process.env.KAGIDROP_DOMAIN?.trim()
      ? `https://${process.env.KAGIDROP_DOMAIN.trim()}`
      : "https://demo.kagidrop.app");

  const result = await verifyR2Cors({
    origin,
    r2PublicOrigin: process.env.R2_PUBLIC_ORIGIN,
    testObjectUrl: process.env.R2_TEST_OBJECT_URL,
  });
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((err) => {
    process.stderr.write(`VERIFY_R2_CORS_FAILED: ${err.message}\n`);
    process.exitCode = 1;
  });
}
