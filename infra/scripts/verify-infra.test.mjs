import test from "node:test";
import assert from "node:assert/strict";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { EXPECTED_ENVELOPE_SUM_MIB, verifyInfraRepo } from "./verify-infra.mjs";

const __dirname = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(__dirname, "../..");

function cloneRepoSubsetToTemp(t) {
  const tempRoot = mkdtempSync(join(tmpdir(), "kagidrop-verify-infra-"));
  t.after(() => rmSync(tempRoot, { recursive: true, force: true }));

  for (const rel of [".dockerignore", ".gitignore", ".env.example", ".env.vps.example"]) {
    const src = resolve(REPO_ROOT, rel);
    writeFileSync(resolve(tempRoot, rel), readFileSync(src));
  }
  cpSync(resolve(REPO_ROOT, "infra"), resolve(tempRoot, "infra"), { recursive: true });
  cpSync(resolve(REPO_ROOT, "apps/api/Dockerfile"), resolve(tempRoot, "apps/api/Dockerfile"));
  cpSync(resolve(REPO_ROOT, "apps/web/Dockerfile"), resolve(tempRoot, "apps/web/Dockerfile"));
  return tempRoot;
}

test("verifyInfraRepo passes on the repository with exact 5680 MiB container cap sum", () => {
  const result = verifyInfraRepo(REPO_ROOT);
  assert.equal(result.ok, true);
  assert.equal(result.memoryEnvelopeMiB, EXPECTED_ENVELOPE_SUM_MIB);
});

test("verifyInfraRepo rejects CRLF line endings in infra scripts, systemd units, and Caddyfile", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const shPath = resolve(tempRoot, "infra/scripts/provision-vps.sh");
  const orig = readFileSync(shPath, "utf8");
  writeFileSync(shPath, orig.replace(/\n/g, "\r\n"), "utf8");

  assert.throws(() => verifyInfraRepo(tempRoot), /provision-vps\.sh must use strict LF/);
});

test("verifyInfraRepo rejects Caddy Content-Security-Policy overrides and SSE compression", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const caddyPath = resolve(tempRoot, "infra/Caddyfile");
  const orig = readFileSync(caddyPath, "utf8");
  writeFileSync(
    caddyPath,
    orig.replace("-Server", '-Server\n    Content-Security-Policy "default-src \'self\'"'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /MUST NEVER set, override, or strip Content-Security-Policy/);

  writeFileSync(caddyPath, orig.replace("flush_interval -1", "encode gzip\n        flush_interval -1"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /@sse handler must NOT apply encode compression/);

  writeFileSync(caddyPath, orig.replace("route {", "encode gzip\n  route {"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /must NOT define global encode/);
});

test("verifyInfraRepo rejects host ports on fnn containers, Fibb leakage, and excess memory caps", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const fiberComposePath = resolve(tempRoot, "infra/docker-compose.fiber.yml");
  const origFiber = readFileSync(fiberComposePath, "utf8");

  writeFileSync(
    fiberComposePath,
    origFiber.replace('  expose:\n    - "8227"', '  ports: ["8227:8227"]'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /must NOT expose any host ports/);

  writeFileSync(fiberComposePath, origFiber.replace("FIBER_CHAIN: testnet", "FIBER_CHAIN: Fibb"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /must not contain Fibb/);

  writeFileSync(fiberComposePath, origFiber, "utf8");
  const appComposePath = resolve(tempRoot, "infra/docker-compose.yml");
  const origApp = readFileSync(appComposePath, "utf8");
  writeFileSync(appComposePath, origApp.replace("mem_limit: 2560m", "mem_limit: 4096m"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /exceeds 2560m cap/);
});

test("verifyInfraRepo rejects leaked WORKER_ED25519_PRIVKEY inside apps/web/Dockerfile and invalid init-fiber-devnet.sh schema", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const webDockerfile = resolve(tempRoot, "apps/web/Dockerfile");
  const orig = readFileSync(webDockerfile, "utf8");
  writeFileSync(webDockerfile, orig.replace("ARG KAGIDROP_ENV=production", "ARG WORKER_ED25519_PRIVKEY\nARG KAGIDROP_ENV=production"), "utf8");

  assert.throws(() => verifyInfraRepo(tempRoot), /MUST NEVER reference secret WORKER_ED25519_PRIVKEY/);
  writeFileSync(webDockerfile, orig, "utf8");

  const initShPath = resolve(tempRoot, "infra/scripts/init-fiber-devnet.sh");
  const origInit = readFileSync(initShPath, "utf8");
  writeFileSync(initShPath, origInit.replace("- cell_dep:", "- out_point:"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /must wrap every cell_deps out_point under - cell_dep:/);
});
