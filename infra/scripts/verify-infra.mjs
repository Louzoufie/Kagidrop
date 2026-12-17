import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

export const VERIFIED_FIBER_VERSION = "0.11.0";
export const VERIFIED_FIBER_IMAGE =
  "nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec";
export const VERIFIED_FIBER_DIGEST =
  "sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec";
export const VERIFIED_CADDY_IMAGE =
  "caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0";
export const VERIFIED_RUST_BUILDER_IMAGE =
  "rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85";
export const VERIFIED_DEBIAN_RUNTIME_IMAGE =
  "debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e";
export const VERIFIED_NODE_BUILDER_IMAGE =
  "node:22-bookworm-slim@sha256:be979e5523c76fa4d5ca4ebd3099078f220aa47ec39c48ad5b5df9314debd6eb";
export const VERIFIED_NODE_RUNTIME_IMAGE =
  "node:22-alpine@sha256:4e5e4d771c83a7427bf92fa7706b43a3bb0e0374ff2583319a4af2e46e05e694";
export const VERIFIED_CKB_IMAGE =
  "nervos/ckb:v0.201.0@sha256:b995cd8b5f35571283d066f011317ef88b6d8e42f10c8b63c4c9ecf7b5cb647e";

export const MAX_ENVELOPE_MIB = 5_713; // <= 5.58 GiB (5,713.92 MiB) / 5.62 GB; expected 5,680 MiB
export const EXPECTED_ENVELOPE_SUM_MIB = 5_680;

const EXPECTED_SERVICE_CAPS_MIB = Object.freeze({
  "ckb-devnet": 1200,
  "fnn-buyer": 384,
  "fnn-lsp": 384,
  "fnn-seller": 384,
  "kagidrop-api": 2560,
  "kagidrop-web": 512,
  caddy: 256,
});

const REQUIRED_DOCKERIGNORE_PATTERNS = [
  "**/.env",
  "**/.env.*",
  "!apps/*/.env.example",
  "target/",
  "apps/api/target/",
  "node_modules/",
  "apps/web/node_modules/",
  "apps/web/.next/",
  "apps/web/out/",
  "**/data/",
  "**/blobs/",
  "**/*.tsbuildinfo",
  "_bmad-output/",
  ".git/",
];

const PLACEHOLDER_TOKENS = [
  "replace-with",
  "REPLACE_WITH",
  "0101010101010101010101010101010101010101010101010101010101010101",
  "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
];

function readRequiredUtf8(repoRoot, relPath, errors, options = {}) {
  const fullPath = resolve(repoRoot, relPath);
  if (!existsSync(fullPath)) {
    errors.push(`Missing required file: ${relPath}`);
    return null;
  }
  const content = readFileSync(fullPath, "utf8");
  if (content.charCodeAt(0) === 0xfeff) {
    errors.push(`File ${relPath} must not contain a UTF-8 BOM`);
  }
  if (options.requireLf && content.includes("\r\n")) {
    errors.push(`File ${relPath} must use strict LF (\\n) line endings, found CRLF (\\r\\n)`);
  }
  return content;
}

function stripHashComments(raw) {
  return raw
    .split(/\r?\n/)
    .filter((line) => !line.trimStart().startsWith("#"))
    .join("\n");
}

function parseMemCapToMiB(rawValue, label, errors) {
  const clean = String(rawValue ?? "").trim().replace(/^["']|["']$/g, "");
  const m = clean.match(/^(\d+(?:\.\d+)?)\s*(k|kb|kib|m|mb|mib|g|gb|gib)?$/i);
  if (!m) {
    errors.push(`Invalid memory cap '${rawValue}' for ${label}`);
    return 0;
  }
  const num = Number.parseFloat(m[1]);
  const unit = (m[2] ?? "b").toLowerCase();
  switch (unit) {
    case "k":
    case "kib":
      return Math.round(num / 1024);
    case "kb":
      return Math.round((num * 1000) / (1024 * 1024));
    case "m":
    case "mib":
      return Math.round(num);
    case "mb":
      return Math.round((num * 1000 * 1000) / (1024 * 1024));
    case "g":
    case "gib":
      return Math.round(num * 1024);
    case "gb":
      return Math.round((num * 1000 * 1000 * 1000) / (1024 * 1024));
    default:
      errors.push(`Unsupported memory unit '${rawValue}' for ${label}`);
      return 0;
  }
}

function extractComposeServices(composeRaw) {
  const lines = composeRaw.split("\n");
  const services = new Map();
  let inServices = false;
  let currentName = null;
  let currentLines = [];

  for (const line of lines) {
    if (/^services:\s*$/.test(line)) {
      inServices = true;
      continue;
    }
    if (inServices && /^[A-Za-z0-9_-]+:\s*/.test(line)) {
      if (currentName) {
        services.set(currentName, currentLines.join("\n"));
      }
      inServices = false;
      currentName = null;
      currentLines = [];
      continue;
    }
    if (!inServices) continue;

    const svcMatch = line.match(/^  ([A-Za-z0-9_-]+):\s*(?:#.*)?$/);
    if (svcMatch) {
      if (currentName) {
        services.set(currentName, currentLines.join("\n"));
      }
      currentName = svcMatch[1];
      currentLines = [line];
    } else if (currentName) {
      currentLines.push(line);
    }
  }
  if (currentName) {
    services.set(currentName, currentLines.join("\n"));
  }
  return services;
}

function resolveServiceMemoryCapMiB(serviceName, serviceBlock, commonAnchors, errors) {
  let memMatch = serviceBlock.match(/^\s*mem_limit:\s*([^\s#]+)/m);
  if (!memMatch && /<<:\s*\*fnn_common/.test(serviceBlock) && commonAnchors.fnnCommon) {
    memMatch = commonAnchors.fnnCommon.match(/^\s*mem_limit:\s*([^\s#]+)/m);
  }
  if (!memMatch) {
    errors.push(`Service '${serviceName}' is missing mem_limit`);
    return 0;
  }
  return parseMemCapToMiB(memMatch[1], `${serviceName}.mem_limit`, errors);
}

function parseEnvFile(content) {
  const out = {};
  for (const rawLine of content.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (!line || line.startsWith("#")) continue;
    const eq = line.indexOf("=");
    if (eq <= 0) continue;
    const key = line.slice(0, eq).trim();
    const val = line.slice(eq + 1).trim();
    out[key] = val;
  }
  return out;
}

function checkDockerignoreAndGitignore(repoRoot, errors) {
  const dockerignore = readRequiredUtf8(repoRoot, ".dockerignore", errors, { requireLf: true });
  if (dockerignore !== null) {
    const lines = new Set(dockerignore.split(/\r?\n/).map((l) => l.trim()));
    for (const pat of REQUIRED_DOCKERIGNORE_PATTERNS) {
      if (!lines.has(pat)) {
        errors.push(`.dockerignore missing required exclusion '${pat}'`);
      }
    }
  }

  const gitignore = readRequiredUtf8(repoRoot, ".gitignore", errors);
  if (gitignore !== null) {
    const lines = new Set(gitignore.split(/\r?\n/).map((l) => l.trim()));
    if (!lines.has("!.env.example")) {
      errors.push(".gitignore must whitelist !.env.example");
    }
    if (!lines.has("!.env.vps.example")) {
      errors.push(".gitignore must whitelist !.env.vps.example");
    }
  }
}

function checkEnvTemplates(repoRoot, errors) {
  const envExampleRaw = readRequiredUtf8(repoRoot, ".env.example", errors);
  if (envExampleRaw !== null) {
    const envMap = parseEnvFile(envExampleRaw);
    if (envMap.FIBER_NETWORK_CURRENCY !== "Fibt") {
      errors.push(".env.example must set FIBER_NETWORK_CURRENCY=Fibt");
    }
    if (!envMap.FIBER_IMAGE?.includes(VERIFIED_FIBER_DIGEST) || envMap.FIBER_IMAGE.includes("0.10.1")) {
      errors.push(`.env.example FIBER_IMAGE must pin ${VERIFIED_FIBER_IMAGE}`);
    }
    if (envMap.EXPECTED_FIBER_VERSION !== VERIFIED_FIBER_VERSION) {
      errors.push(`.env.example must set EXPECTED_FIBER_VERSION=${VERIFIED_FIBER_VERSION}`);
    }
    if (envMap.EXPECTED_FIBER_IMAGE_DIGEST !== VERIFIED_FIBER_DIGEST) {
      errors.push(`.env.example must set EXPECTED_FIBER_IMAGE_DIGEST=${VERIFIED_FIBER_DIGEST}`);
    }
    if (envMap.KAGIDROP_ENV !== "development") {
      errors.push(".env.example must set KAGIDROP_ENV=development");
    }
  }

  const vpsEnvRaw = readRequiredUtf8(repoRoot, ".env.vps.example", errors);
  if (vpsEnvRaw !== null) {
    const vpsMap = parseEnvFile(vpsEnvRaw);
    if (vpsMap.KAGIDROP_ENV !== "production") {
      errors.push(".env.vps.example must set KAGIDROP_ENV=production");
    }
    if (vpsMap.FIBER_NETWORK_CURRENCY !== "Fibt") {
      errors.push(".env.vps.example must set FIBER_NETWORK_CURRENCY=Fibt");
    }
    if (vpsMap.FIBER_IMAGE !== VERIFIED_FIBER_IMAGE) {
      errors.push(`.env.vps.example FIBER_IMAGE must equal ${VERIFIED_FIBER_IMAGE}`);
    }
    if (vpsMap.DATABASE_URL !== "sqlite:///app/data/sqlite/kagidrop.db") {
      errors.push(".env.vps.example DATABASE_URL must be sqlite:///app/data/sqlite/kagidrop.db");
    }
    if (vpsMap.LOCAL_STORAGE_DIR !== "/app/data/blobs") {
      errors.push(".env.vps.example LOCAL_STORAGE_DIR must be /app/data/blobs");
    }
    for (const [k, minVal] of [
      ["RATE_LIMIT_DROPS_PER_MIN", 120],
      ["RATE_LIMIT_DROPS_BURST", 30],
      ["RATE_LIMIT_DEMO_PAY_PER_MIN", 120],
      ["RATE_LIMIT_DEMO_PAY_BURST", 30],
    ]) {
      const num = Number.parseInt(vpsMap[k] ?? "", 10);
      if (!Number.isInteger(num) || num < minVal) {
        errors.push(`.env.vps.example ${k} must be >= ${minVal}`);
      }
    }
    for (const secretKey of [
      "WORKER_ED25519_PRIVKEY",
      "EXPECTED_WORKER_PUBKEY_ED25519",
      "NEXT_PUBLIC_WORKER_PUBKEY_ED25519",
      "R2_ACCESS_KEY_ID",
      "R2_SECRET_ACCESS_KEY",
      "FIBER_FUNDING_LOCK_CODE_HASH",
      "FIBER_FUNDING_LOCK_TX_HASH",
      "FIBER_COMMITMENT_LOCK_CODE_HASH",
      "FIBER_COMMITMENT_LOCK_TX_HASH",
      "UDT_CELL_DEP_TX_HASH",
    ]) {
      const val = vpsMap[secretKey] ?? "";
      if (!val || !PLACEHOLDER_TOKENS.some((tok) => val.includes(tok))) {
        errors.push(`.env.vps.example ${secretKey} must contain an explicit placeholder (no real secrets)`);
      }
    }
    if (/^\s*[^#]*\bFibb\b/m.test(vpsEnvRaw)) {
      errors.push(".env.vps.example must not set Fibb");
    }
  }
}

function checkDockerfiles(repoRoot, errors) {
  const apiDockerfile = readRequiredUtf8(repoRoot, "apps/api/Dockerfile", errors, { requireLf: true });
  if (apiDockerfile !== null) {
    for (const [needle, desc] of [
      [VERIFIED_RUST_BUILDER_IMAGE, "pinned rust:1.100.1-bookworm digest"],
      [VERIFIED_DEBIAN_RUNTIME_IMAGE, "pinned debian:bookworm-slim digest"],
      ["cmake", "cmake build dependency for aws-lc-sys"],
      ["build-essential", "build-essential dependency"],
      ["pkg-config", "pkg-config dependency"],
      ["ca-certificates", "ca-certificates"],
      ["migrations", "SQLite migrations copy"],
      ["/app/data/sqlite", "/app/data/sqlite writable dir"],
      ["/app/data/blobs", "/app/data/blobs writable dir"],
      ["USER kagidrop", "non-root USER kagidrop"],
      ["EXPOSE 8080", "EXPOSE 8080"],
      ["STOPSIGNAL SIGTERM", "STOPSIGNAL SIGTERM"],
      ["http://127.0.0.1:8080/api/config", "HEALTHCHECK on /api/config"],
    ]) {
      if (!apiDockerfile.includes(needle)) {
        errors.push(`apps/api/Dockerfile missing ${desc} (${needle})`);
      }
    }
  }

  const webDockerfile = readRequiredUtf8(repoRoot, "apps/web/Dockerfile", errors, { requireLf: true });
  if (webDockerfile !== null) {
    for (const [needle, desc] of [
      [VERIFIED_NODE_BUILDER_IMAGE, "pinned node:22-bookworm-slim digest"],
      [VERIFIED_NODE_RUNTIME_IMAGE, "pinned node:22-alpine digest"],
      ["ARG NEXT_PUBLIC_WORKER_PUBKEY_ED25519", "NEXT_PUBLIC_WORKER_PUBKEY_ED25519 build arg"],
      ["ARG EXPECTED_WORKER_PUBKEY_ED25519", "EXPECTED_WORKER_PUBKEY_ED25519 build arg"],
      ["ARG KAGIDROP_ENV=production", "KAGIDROP_ENV=production build arg"],
      ["npm run build", "Next.js build step"],
      ["USER node", "non-root USER node"],
      ["HOSTNAME=0.0.0.0", "HOSTNAME=0.0.0.0"],
      ["PORT=3000", "PORT=3000"],
      ["EXPOSE 3000", "EXPOSE 3000"],
      ["STOPSIGNAL SIGTERM", "STOPSIGNAL SIGTERM"],
      ["http://127.0.0.1:3000/", "HEALTHCHECK on /"],
      ['CMD ["node", "server.js"]', "standalone server entrypoint"],
    ]) {
      if (!webDockerfile.includes(needle)) {
        errors.push(`apps/web/Dockerfile missing ${desc} (${needle})`);
      }
    }
    for (const forbiddenSecret of [
      "WORKER_ED25519_PRIVKEY",
      "R2_ACCESS_KEY_ID",
      "R2_SECRET_ACCESS_KEY",
      "AWS_SECRET_ACCESS_KEY",
    ]) {
      if (webDockerfile.includes(forbiddenSecret)) {
        errors.push(`apps/web/Dockerfile MUST NEVER reference secret ${forbiddenSecret}`);
      }
    }
  }
}

function checkCaddyfile(repoRoot, errors) {
  const caddyfile = readRequiredUtf8(repoRoot, "infra/Caddyfile", errors, { requireLf: true });
  if (caddyfile === null) return;
  const cleanCaddy = stripHashComments(caddyfile);

  if (!cleanCaddy.includes("{$KAGIDROP_DOMAIN:demo.kagidrop.app}")) {
    errors.push("infra/Caddyfile must bind site {$KAGIDROP_DOMAIN:demo.kagidrop.app}");
  }
  if (!/protocols\s+tls1\.2\s+tls1\.3/.test(cleanCaddy)) {
    errors.push("infra/Caddyfile must enforce tls { protocols tls1.2 tls1.3 }");
  }
  for (const hdr of [
    "Strict-Transport-Security",
    'Referrer-Policy "no-referrer"',
    'X-Content-Type-Options "nosniff"',
    'X-Frame-Options "DENY"',
    'Permissions-Policy "camera=(), geolocation=(), microphone=()"',
    "-Server",
  ]) {
    if (!cleanCaddy.includes(hdr)) {
      errors.push(`infra/Caddyfile missing required security header directive: ${hdr}`);
    }
  }
  if (/Content-Security-Policy/i.test(cleanCaddy)) {
    errors.push("infra/Caddyfile MUST NEVER set, override, or strip Content-Security-Policy");
  }

  if (!/@sse\s+path_regexp\s+sse\s+\^\/api\/drops\/\[\^\/\]\+\/events\$/.test(cleanCaddy)) {
    errors.push("infra/Caddyfile missing @sse matcher for ^/api/drops/[^/]+/events$");
  }
  if (!/@upload\s+path\s+\/api\/drops(?:\s|$)/.test(cleanCaddy)) {
    errors.push("infra/Caddyfile missing @upload matcher for /api/drops");
  }

  const routeIdx = cleanCaddy.indexOf("route {");
  const sseIdx = cleanCaddy.indexOf("handle @sse");
  const uploadIdx = cleanCaddy.indexOf("handle @upload");
  const apiIdx = cleanCaddy.indexOf("handle /api/*");
  const webIdx = cleanCaddy.search(/^\s*handle\s*\{/m);

  if (routeIdx >= 0 && /\bencode\b/.test(cleanCaddy.slice(0, routeIdx))) {
    errors.push("infra/Caddyfile must NOT define global encode outside the frontend fallback handle");
  }

  if (sseIdx < 0 || uploadIdx < 0 || apiIdx < 0 || webIdx < 0) {
    errors.push("infra/Caddyfile missing required handle blocks (@sse, @upload, /api/*, fallback handle)");
  } else {
    if (!(sseIdx < apiIdx && uploadIdx < apiIdx && apiIdx < webIdx)) {
      errors.push("infra/Caddyfile handle blocks must be ordered @sse / @upload before /api/* before fallback");
    }
    if (routeIdx < 0) {
      errors.push("infra/Caddyfile should wrap handle blocks in `route {` to prevent Caddy matcher reordering");
    } else {
      const firstHandleIdx = Math.min(sseIdx, uploadIdx);
      if (/\bencode\b/.test(cleanCaddy.slice(routeIdx, firstHandleIdx))) {
        errors.push("infra/Caddyfile must NOT define encode inside `route {` before @sse/@upload handles");
      }
    }
    const sseSlice = cleanCaddy.slice(sseIdx, uploadIdx > sseIdx ? uploadIdx : apiIdx);
    if (!sseSlice.includes("flush_interval -1")) {
      errors.push("infra/Caddyfile @sse handler must set flush_interval -1");
    }
    if (!sseSlice.includes("read_timeout 0") || !sseSlice.includes("write_timeout 0")) {
      errors.push("infra/Caddyfile @sse handler must set read_timeout 0 and write_timeout 0");
    }
    if (!sseSlice.includes("reverse_proxy kagidrop-api:8080")) {
      errors.push("infra/Caddyfile @sse handler must reverse_proxy kagidrop-api:8080");
    }
    if (/\bencode\b/.test(sseSlice)) {
      errors.push("infra/Caddyfile @sse handler must NOT apply encode compression");
    }
    const uploadSlice = cleanCaddy.slice(uploadIdx, apiIdx);
    if (!/max_size\s+265MiB/.test(uploadSlice)) {
      errors.push("infra/Caddyfile @upload handler must set request_body { max_size 265MiB }");
    }
    if (!/read_timeout\s+120s/.test(uploadSlice) || !/write_timeout\s+120s/.test(uploadSlice)) {
      errors.push("infra/Caddyfile @upload handler must set >= 120s read/write timeouts");
    }
    if (!uploadSlice.includes("reverse_proxy kagidrop-api:8080")) {
      errors.push("infra/Caddyfile @upload handler must reverse_proxy kagidrop-api:8080");
    }
    if (/\bencode\b/.test(uploadSlice)) {
      errors.push("infra/Caddyfile @upload handler must NOT apply encode compression");
    }
    const apiSlice = cleanCaddy.slice(apiIdx, webIdx);
    if (!apiSlice.includes("reverse_proxy kagidrop-api:8080")) {
      errors.push("infra/Caddyfile /api/* handler must reverse_proxy kagidrop-api:8080");
    }
    if (/\bencode\b/.test(apiSlice)) {
      errors.push("infra/Caddyfile /api/* handler must NOT apply encode compression");
    }
    const webSlice = cleanCaddy.slice(webIdx);
    if (!/encode\s+zstd\s+gzip/.test(webSlice) || !webSlice.includes("kagidrop-web:3000")) {
      errors.push("infra/Caddyfile frontend fallback handle must scope `encode zstd gzip` strictly to kagidrop-web:3000");
    }
  }
}

function checkComposeFiles(repoRoot, errors) {
  const fiberRaw = readRequiredUtf8(repoRoot, "infra/docker-compose.fiber.yml", errors, { requireLf: true });
  const appRaw = readRequiredUtf8(repoRoot, "infra/docker-compose.yml", errors, { requireLf: true });

  const serviceCaps = new Map();

  if (fiberRaw !== null) {
    const clean = stripHashComments(fiberRaw);
    if (/0\.9\.|0\.10\./.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must not reference legacy Fiber 0.9.x or 0.10.x images");
    }
    if (/\bFibb\b/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must not contain Fibb");
    }
    if (!clean.includes(VERIFIED_FIBER_IMAGE)) {
      errors.push(`infra/docker-compose.fiber.yml must pin ${VERIFIED_FIBER_IMAGE}`);
    }
    if (!clean.includes("FIBER_CHAIN: testnet")) {
      errors.push("infra/docker-compose.fiber.yml must hard-pin FIBER_CHAIN: testnet");
    }
    for (const node of ["fnn-buyer", "fnn-lsp", "fnn-seller"]) {
      if (!clean.includes(`RPC_LISTENING_ADDR: ${node}:8227`)) {
        errors.push(`infra/docker-compose.fiber.yml must set RPC_LISTENING_ADDR: ${node}:8227`);
      }
    }
    if (clean.includes("RPC_LISTENING_ADDR: 0.0.0.0:8227")) {
      errors.push("infra/docker-compose.fiber.yml must not set RPC_LISTENING_ADDR: 0.0.0.0:8227 without biscuit_public_key");
    }
    if (!clean.includes("CKB_NODE_RPC_URL: http://ckb-devnet:8114")) {
      errors.push("infra/docker-compose.fiber.yml must set CKB_NODE_RPC_URL: http://ckb-devnet:8114");
    }
    if (/FIBER_BOOTNODE_ADDRS:\s*""/.test(clean)) {
      errors.push('infra/docker-compose.fiber.yml must not pass empty FIBER_BOOTNODE_ADDRS: ""');
    }
    if (clean.includes("FIBER_RPC_LISTENING_ADDR") || /\bCKB_RPC_URL\b/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must not use obsolete FIBER_RPC_LISTENING_ADDR / CKB_RPC_URL env vars");
    }
    if (/^\s*ports\s*:/m.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must NOT expose any host ports on ckb-devnet or fnn-*");
    }
    if (!clean.includes("fnn-cli") || !clean.includes("RPC_LISTENING_ADDR")) {
      errors.push("infra/docker-compose.fiber.yml fnn-* healthcheck must use fnn-cli against RPC_LISTENING_ADDR");
    }
    const fnnCommonMatch = clean.match(/x-fnn-common:[\s\S]*?(?=\nservices:)/);
    if (!fnnCommonMatch || fnnCommonMatch[0].includes("curl")) {
      errors.push("infra/docker-compose.fiber.yml fnn-* healthcheck must not invoke absent curl binary");
    }
    if (/\bcurl\b/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must not invoke absent curl binary in ckb-devnet or fnn-*");
    }
    if (/\bckb\s+miner\b/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml MUST NOT run ckb miner (use IntegrationTest generate_block)");
    }
    if (!clean.includes("kagidrop_fiber_internal") || !/external:\s*true/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml must use external kagidrop_fiber_internal");
    }
    if (/(?<!\$)\$(?:CKB_PID|HEARTBEAT_PID|INTERVAL|BODY|i)\b/.test(clean)) {
      errors.push("infra/docker-compose.fiber.yml shell variables inside Compose YAML must be escaped as $$CKB_PID / $$HEARTBEAT_PID / $$INTERVAL / $$BODY / $$i");
    }

    const services = extractComposeServices(clean);
    for (const svc of ["ckb-devnet", "fnn-buyer", "fnn-lsp", "fnn-seller"]) {
      const block = services.get(svc);
      if (!block) {
        errors.push(`infra/docker-compose.fiber.yml missing service '${svc}'`);
        continue;
      }
      const hasCpus = /^\s*cpus:\s*/m.test(block) || (/<<:\s*\*fnn_common/.test(block) && fnnCommonMatch && /^\s*cpus:\s*/m.test(fnnCommonMatch[0]));
      if (!hasCpus) {
        errors.push(`infra/docker-compose.fiber.yml service '${svc}' must define a cpus limit`);
      }
      const capMiB = resolveServiceMemoryCapMiB(svc, block, { fnnCommon: fnnCommonMatch?.[0] }, errors);
      serviceCaps.set(svc, capMiB);
    }
  }

  if (appRaw !== null) {
    const clean = stripHashComments(appRaw);
    if (!clean.includes(VERIFIED_CADDY_IMAGE)) {
      errors.push(`infra/docker-compose.yml must pin ${VERIFIED_CADDY_IMAGE}`);
    }
    if (!clean.includes("kagidrop_net") || !clean.includes("kagidrop_fiber_internal") || !/external:\s*true/.test(clean)) {
      errors.push("infra/docker-compose.yml must join external kagidrop_net and kagidrop_fiber_internal");
    }
    if (!clean.includes('max-size: "20m"') || !clean.includes('max-file: "3"')) {
      errors.push("infra/docker-compose.yml must enforce json-file log rotation (20m x 3)");
    }

    const services = extractComposeServices(clean);
    for (const svc of ["caddy", "kagidrop-web", "kagidrop-api"]) {
      const block = services.get(svc);
      if (!block) {
        errors.push(`infra/docker-compose.yml missing service '${svc}'`);
        continue;
      }
      if (!/restart:\s*unless-stopped/.test(block)) {
        errors.push(`infra/docker-compose.yml service '${svc}' must set restart: unless-stopped`);
      }
      if (svc !== "caddy" && /^\s*ports\s*:/m.test(block)) {
        errors.push(`infra/docker-compose.yml service '${svc}' must not expose host ports directly`);
      }
      const capMiB = resolveServiceMemoryCapMiB(svc, block, {}, errors);
      serviceCaps.set(svc, capMiB);
    }

    const apiBlock = services.get("kagidrop-api") ?? "";
    if (!apiBlock.includes("kagidrop_sqlite:/app/data/sqlite") || !apiBlock.includes("kagidrop_blobs:/app/data/blobs")) {
      errors.push("infra/docker-compose.yml kagidrop-api must mount kagidrop_sqlite and kagidrop_blobs");
    }
    const webBlock = services.get("kagidrop-web") ?? "";
    if (
      webBlock.includes("WORKER_ED25519_PRIVKEY") ||
      webBlock.includes("R2_ACCESS_KEY_ID") ||
      webBlock.includes("R2_SECRET_ACCESS_KEY")
    ) {
      errors.push("infra/docker-compose.yml kagidrop-web must never receive privkey or R2 secrets");
    }
  }

  let totalMiB = 0;
  for (const [svc, expectedMax] of Object.entries(EXPECTED_SERVICE_CAPS_MIB)) {
    const actual = serviceCaps.get(svc) ?? 0;
    if (actual > expectedMax) {
      errors.push(`Container '${svc}' mem_limit ${actual}m exceeds ${expectedMax}m cap`);
    }
    totalMiB += actual;
  }
  if (totalMiB > MAX_ENVELOPE_MIB) {
    errors.push(`Total Compose mem_limit sum ${totalMiB} MiB exceeds ${MAX_ENVELOPE_MIB} MiB (5.58 GiB) envelope`);
  }

  return totalMiB;
}

function checkSystemdAndScripts(repoRoot, errors) {
  const systemdDir = resolve(repoRoot, "infra/systemd");
  if (existsSync(systemdDir)) {
    for (const file of readdirSync(systemdDir)) {
      if (file.startsWith(".")) continue;
      readRequiredUtf8(repoRoot, join("infra/systemd", file), errors, { requireLf: true });
    }
  }

  const serviceRaw = readRequiredUtf8(repoRoot, "infra/systemd/fiber-forge.service", errors, { requireLf: true });
  if (serviceRaw !== null) {
    if (!serviceRaw.includes("--memory=1200m --memory-swap=1536m ckb-devnet")) {
      errors.push("infra/systemd/fiber-forge.service must pass --memory=1200m --memory-swap=1536m ckb-devnet");
    }
    if (!serviceRaw.includes("--memory=384m --memory-swap=512m fnn-buyer fnn-lsp fnn-seller")) {
      errors.push("infra/systemd/fiber-forge.service must pass --memory=384m --memory-swap=512m fnn-buyer fnn-lsp fnn-seller");
    }
  }

  const journaldRaw = readRequiredUtf8(repoRoot, "infra/systemd/kagidrop-journald.conf", errors, { requireLf: true });
  if (journaldRaw !== null) {
    if (!journaldRaw.includes("[Journal]") || !journaldRaw.includes("SystemMaxUse=500M")) {
      errors.push("infra/systemd/kagidrop-journald.conf must define [Journal] SystemMaxUse=500M");
    }
  }

  const scriptsDir = resolve(repoRoot, "infra/scripts");
  if (existsSync(scriptsDir)) {
    for (const file of readdirSync(scriptsDir)) {
      if (file.endsWith(".sh")) {
        readRequiredUtf8(repoRoot, join("infra/scripts", file), errors, { requireLf: true });
      }
    }
  }

  const provisionSh = readRequiredUtf8(repoRoot, "infra/scripts/provision-vps.sh", errors, { requireLf: true });
  if (provisionSh !== null) {
    for (const [needle, desc] of [
      ["/swapfile", "2 GB swapfile setup"],
      ["ufw", "UFW firewall setup"],
      ["22/tcp", "SSH port 22 rule"],
      ["80/tcp", "HTTP port 80 rule"],
      ["443/tcp", "HTTPS port 443 rule"],
      ["99-kagidrop.conf", "journald drop-in install"],
      ["kagidrop_net", "Docker kagidrop_net creation"],
      ["kagidrop_fiber_internal", "Docker kagidrop_fiber_internal creation"],
    ]) {
      if (!provisionSh.includes(needle)) {
        errors.push(`infra/scripts/provision-vps.sh missing ${desc} (${needle})`);
      }
    }
    if (!provisionSh.includes("SHARED_HOST")) {
      errors.push("infra/scripts/provision-vps.sh missing shared-host non-destructive guard (SHARED_HOST)");
    }
  }

  const initFiberSh = readRequiredUtf8(repoRoot, "infra/scripts/init-fiber-devnet.sh", errors, { requireLf: true });
  if (initFiberSh !== null) {
    if (!initFiberSh.includes("/fiber/config.yml") || !initFiberSh.includes("/fiber/ckb/key")) {
      errors.push("infra/scripts/init-fiber-devnet.sh must initialize /fiber/config.yml and /fiber/ckb/key");
    }
    if (!initFiberSh.includes("chain: testnet")) {
      errors.push("infra/scripts/init-fiber-devnet.sh must write chain: testnet into /fiber/config.yml");
    }
    if (!initFiberSh.includes("- cell_dep:") || /-\s*out_point:/.test(initFiberSh)) {
      errors.push("infra/scripts/init-fiber-devnet.sh must wrap every cell_deps out_point under - cell_dep:");
    }
    if (!initFiberSh.includes("requireNonZeroHash")) {
      errors.push("infra/scripts/init-fiber-devnet.sh must fail closed on all-zero devnet script hashes");
    }
  }

  const stressSh = readRequiredUtf8(repoRoot, "infra/scripts/stress-15-drops.sh", errors, { requireLf: true });
  if (stressSh !== null && !stressSh.includes("stress-15-drops.mjs")) {
    errors.push("infra/scripts/stress-15-drops.sh must exec stress-15-drops.mjs");
  }

  const renderSh = readRequiredUtf8(repoRoot, "infra/scripts/render-nginx-site.sh", errors, { requireLf: true });
  if (renderSh !== null && !renderSh.includes("render-nginx-site.mjs")) {
    errors.push("infra/scripts/render-nginx-site.sh must exec render-nginx-site.mjs");
  }
  readRequiredUtf8(repoRoot, "infra/scripts/render-nginx-site.mjs", errors, { requireLf: true });
}

function checkApiMigrations(repoRoot, errors) {
  const migrationsDir = resolve(repoRoot, "apps/api/migrations");
  if (!existsSync(migrationsDir)) {
    errors.push("Missing required directory: apps/api/migrations");
    return;
  }
  const sqlFiles = readdirSync(migrationsDir).filter((file) => file.endsWith(".sql"));
  if (sqlFiles.length === 0) {
    errors.push("apps/api/migrations must contain at least one .sql migration file");
    return;
  }
  for (const file of sqlFiles) {
    readRequiredUtf8(repoRoot, join("apps/api/migrations", file), errors, { requireLf: true });
  }
}

function checkSharedNginxArtifacts(repoRoot, errors) {
  const sharedComposeRaw = readRequiredUtf8(repoRoot, "infra/docker-compose.shared-nginx.yml", errors, { requireLf: true });
  if (sharedComposeRaw !== null) {
    const cleanShared = stripHashComments(sharedComposeRaw);
    const services = extractComposeServices(cleanShared);
    for (const forbiddenSvc of ["ckb-devnet", "fnn-buyer", "fnn-lsp", "fnn-seller"]) {
      if (services.has(forbiddenSvc)) {
        errors.push(`infra/docker-compose.shared-nginx.yml must not redefine or expose ${forbiddenSvc}`);
      }
    }
    const caddyBlock = services.get("caddy") ?? "";
    if (!caddyBlock.includes("profiles:") || !caddyBlock.includes("standalone-caddy")) {
      errors.push("infra/docker-compose.shared-nginx.yml must isolate caddy under profiles: [standalone-caddy]");
    }
    for (const [svc, containerPort] of [
      ["kagidrop-web", "3000"],
      ["kagidrop-api", "8080"],
    ]) {
      const block = services.get(svc) ?? "";
      if (!block) {
        errors.push(`infra/docker-compose.shared-nginx.yml missing service '${svc}'`);
        continue;
      }
      const portEntries = [...block.matchAll(/^\s*-\s*["']?([^"'\n]+?)["']?\s*$/gm)].map((m) => m[1].trim());
      if (portEntries.length === 0) {
        errors.push(`infra/docker-compose.shared-nginx.yml service '${svc}' must define loopback ports`);
      }
      for (const mapping of portEntries) {
        if (!mapping.startsWith("127.0.0.1:")) {
          errors.push(`infra/docker-compose.shared-nginx.yml must bind all published host ports strictly to 127.0.0.1 (found '${mapping}')`);
        }
      }
      if (!portEntries.some((m) => m.endsWith(`:${containerPort}`))) {
        errors.push(`infra/docker-compose.shared-nginx.yml service '${svc}' must map container port ${containerPort}`);
      }
    }
    const webBlock = services.get("kagidrop-web") ?? "";
    if (
      webBlock.includes("WORKER_ED25519_PRIVKEY") ||
      webBlock.includes("R2_ACCESS_KEY_ID") ||
      webBlock.includes("R2_SECRET_ACCESS_KEY")
    ) {
      errors.push("infra/docker-compose.shared-nginx.yml kagidrop-web must never reference secrets");
    }
  }

  const nginxTplRaw = readRequiredUtf8(repoRoot, "infra/nginx/kagidrop.conf.template", errors, { requireLf: true });
  if (nginxTplRaw !== null) {
    const cleanNginx = stripHashComments(nginxTplRaw);
    if (/Content-Security-Policy/i.test(cleanNginx)) {
      errors.push("infra/nginx/kagidrop.conf.template MUST NEVER set, override, strip, or hide Content-Security-Policy");
    }
    if (!cleanNginx.includes("server_tokens off;")) {
      errors.push("infra/nginx/kagidrop.conf.template must set server_tokens off;");
    }
    for (const hdr of ["X-Powered-By", "X-Frame-Options", "X-Content-Type-Options", "Referrer-Policy", "Permissions-Policy"]) {
      if (!new RegExp(`proxy_hide_header\\s+${hdr};`).test(cleanNginx)) {
        errors.push(`infra/nginx/kagidrop.conf.template missing proxy_hide_header ${hdr};`);
      }
    }
    for (const [needle, desc] of [
      ['add_header Strict-Transport-Security "max-age=31536000; includeSubDomains" always;', "Strict-Transport-Security"],
      ['add_header Referrer-Policy "no-referrer" always;', "Referrer-Policy"],
      ['add_header X-Content-Type-Options "nosniff" always;', "X-Content-Type-Options"],
      ['add_header X-Frame-Options "DENY" always;', "X-Frame-Options"],
      ['add_header Permissions-Policy "camera=(), geolocation=(), microphone=()" always;', "Permissions-Policy"],
    ]) {
      if (!cleanNginx.includes(needle)) {
        errors.push(`infra/nginx/kagidrop.conf.template missing server-level ${desc} always header`);
      }
    }

    const sseIdx = cleanNginx.indexOf("location ~ ^/api/drops/[^/]+/events$");
    const uploadIdx = cleanNginx.indexOf("location = /api/drops");
    const apiIdx = cleanNginx.indexOf("location /api/");
    const webIdx = cleanNginx.indexOf("location / {");
    if (sseIdx < 0 || uploadIdx < 0 || apiIdx < 0 || webIdx < 0) {
      errors.push("infra/nginx/kagidrop.conf.template missing required location blocks (SSE, upload, /api/, /)");
    } else {
      const firstLocIdx = Math.min(sseIdx, uploadIdx, apiIdx, webIdx);
      if (/\badd_header\b/.test(cleanNginx.slice(firstLocIdx))) {
        errors.push("infra/nginx/kagidrop.conf.template must NOT define add_header inside location blocks");
      }
      if (!(sseIdx < uploadIdx && uploadIdx < apiIdx && apiIdx < webIdx)) {
        errors.push("infra/nginx/kagidrop.conf.template locations must stay ordered SSE, /api/drops, /api/, /");
      }
      const sseSlice = cleanNginx.slice(sseIdx, uploadIdx);
      for (const req of [
        "proxy_pass http://127.0.0.1:__KAGIDROP_API_PORT__;",
        "proxy_buffering off;",
        "gzip off;",
        "proxy_set_header X-Forwarded-For $remote_addr;",
      ]) {
        if (!sseSlice.includes(req)) {
          errors.push(`infra/nginx/kagidrop.conf.template SSE location missing ${req}`);
        }
      }
      const uploadSlice = cleanNginx.slice(uploadIdx, apiIdx);
      for (const req of [
        "client_max_body_size 265m;",
        "proxy_request_buffering off;",
        "proxy_buffering off;",
        "gzip off;",
        "proxy_pass http://127.0.0.1:__KAGIDROP_API_PORT__;",
      ]) {
        if (!uploadSlice.includes(req)) {
          errors.push(`infra/nginx/kagidrop.conf.template upload location missing ${req}`);
        }
      }
      const apiSlice = cleanNginx.slice(apiIdx, webIdx);
      if (!apiSlice.includes("gzip off;") || !apiSlice.includes("proxy_pass http://127.0.0.1:__KAGIDROP_API_PORT__;")) {
        errors.push("infra/nginx/kagidrop.conf.template /api/ location must disable gzip and proxy to __KAGIDROP_API_PORT__");
      }
      const webSlice = cleanNginx.slice(webIdx);
      if (!webSlice.includes("gzip on;") || !webSlice.includes("proxy_pass http://127.0.0.1:__KAGIDROP_WEB_PORT__;")) {
        errors.push("infra/nginx/kagidrop.conf.template / location must enable gzip and proxy to __KAGIDROP_WEB_PORT__");
      }
    }
  }
}

export function verifyInfraRepo(repoRoot) {
  const errors = [];
  checkDockerignoreAndGitignore(repoRoot, errors);
  checkEnvTemplates(repoRoot, errors);
  checkDockerfiles(repoRoot, errors);
  checkCaddyfile(repoRoot, errors);
  const memoryEnvelopeMiB = checkComposeFiles(repoRoot, errors);
  checkSharedNginxArtifacts(repoRoot, errors);
  checkSystemdAndScripts(repoRoot, errors);
  checkApiMigrations(repoRoot, errors);

  if (errors.length > 0) {
    throw new Error(`Infra verification failed (${errors.length} issue(s)):\n- ${errors.join("\n- ")}`);
  }

  return {
    ok: true,
    memoryEnvelopeMiB,
    maxEnvelopeMiB: MAX_ENVELOPE_MIB,
  };
}

function main() {
  const repoRoot = resolve(import.meta.dirname, "../..");
  const result = verifyInfraRepo(repoRoot);
  process.stdout.write(`${JSON.stringify(result, null, 2)}\n`);
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    main();
  } catch (err) {
    process.stderr.write(`${err.message}\n`);
    process.exitCode = 1;
  }
}
