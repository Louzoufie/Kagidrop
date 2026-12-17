import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { cpSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

import { EXPECTED_ENVELOPE_SUM_MIB, verifyInfraRepo } from "./verify-infra.mjs";
import { renderNginxSite } from "./render-nginx-site.mjs";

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
  cpSync(resolve(REPO_ROOT, "apps/api/migrations"), resolve(tempRoot, "apps/api/migrations"), { recursive: true });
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

test("verifyInfraRepo rejects CRLF line endings in apps/api/migrations/*.sql", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const migPath = resolve(tempRoot, "apps/api/migrations/0002_create_telemetry_counters.sql");
  const orig = readFileSync(migPath, "utf8").replace(/\r\n/g, "\n");
  writeFileSync(migPath, orig.replace(/\n/g, "\r\n"), "utf8");

  assert.throws(
    () => verifyInfraRepo(tempRoot),
    /0002_create_telemetry_counters\.sql must use strict LF/,
  );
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

  writeFileSync(caddyPath, orig.replace("route {", "route {\n    encode gzip"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /must NOT define encode inside `route \{`/);

  writeFileSync(caddyPath, orig.replace("reverse_proxy kagidrop-api:8080 {", "reverse_proxy kagidrop-wrong:8080 {"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /@sse handler must reverse_proxy kagidrop-api:8080/);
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

  writeFileSync(
    fiberComposePath,
    origFiber.replace('wait "$$CKB_PID"', 'ckb miner -C /data &\n        wait "$$CKB_PID"'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /MUST NOT run ckb miner/);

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

test("verifyInfraRepo rejects docker-compose.yml host ports and leaked secrets on kagidrop-web", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const appComposePath = resolve(tempRoot, "infra/docker-compose.yml");
  const origApp = readFileSync(appComposePath, "utf8");

  writeFileSync(
    appComposePath,
    origApp.replace('    expose:\n      - "8080"', '    ports:\n      - "8080:8080"'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /service 'kagidrop-api' must not expose host ports directly/);

  writeFileSync(
    appComposePath,
    origApp.replace('    expose:\n      - "3000"', '    ports:\n      - "3000:3000"'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /service 'kagidrop-web' must not expose host ports directly/);

  writeFileSync(
    appComposePath,
    origApp.replace('PORT: "3000"', 'PORT: "3000"\n      WORKER_ED25519_PRIVKEY: ${WORKER_ED25519_PRIVKEY}'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /kagidrop-web must never receive privkey or R2 secrets/);

  writeFileSync(
    appComposePath,
    origApp.replace('PORT: "3000"', 'PORT: "3000"\n      R2_SECRET_ACCESS_KEY: ${R2_SECRET_ACCESS_KEY}'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /kagidrop-web must never receive privkey or R2 secrets/);
});

test("init-fiber-devnet.sh embedded Node YAML builder validates hex hashes and emits Fiber 0.11 schema", (t) => {
  const tempDir = mkdtempSync(join(tmpdir(), "kagidrop-init-fiber-"));
  t.after(() => rmSync(tempDir, { recursive: true, force: true }));

  const initSh = readFileSync(resolve(REPO_ROOT, "infra/scripts/init-fiber-devnet.sh"), "utf8");
  const match = initSh.match(/CONFIG_YAML="\$\([\s\S]*?node --input-type=module -e '([\s\S]*?)'\)"/);
  assert.ok(match, "Expected embedded Node YAML generator block in init-fiber-devnet.sh");

  const tempEnvPath = resolve(tempDir, "kagidrop.env");
  const scriptSrc = match[1].replaceAll('"/tmp/kagidrop.env"', JSON.stringify(tempEnvPath));

  const validEnv = [
    'UDT_TYPE_SCRIPT_JSON={"code_hash":"0x' + "11".repeat(32) + '","hash_type":"type","args":"0xabcd"}',
    "FIBER_FUNDING_LOCK_CODE_HASH=0x" + "22".repeat(32),
    "FIBER_FUNDING_LOCK_TX_HASH=0x" + "33".repeat(32),
    "FIBER_FUNDING_LOCK_INDEX=0x0",
    "FIBER_COMMITMENT_LOCK_CODE_HASH=0x" + "44".repeat(32),
    "FIBER_COMMITMENT_LOCK_TX_HASH=0x" + "55".repeat(32),
    "FIBER_COMMITMENT_LOCK_INDEX=0x1",
    "UDT_CELL_DEP_TX_HASH=0x" + "66".repeat(32),
    "UDT_CELL_DEP_INDEX=0x0",
  ].join("\n");
  writeFileSync(tempEnvPath, validEnv, "utf8");

  const okRes = spawnSync(process.execPath, ["--input-type=module", "-e", scriptSrc], {
    env: { ...process.env, UDT_TYPE_SCRIPT_JSON: "" },
    encoding: "utf8",
  });
  assert.equal(okRes.status, 0, `Expected exit 0, stderr: ${okRes.stderr}`);
  assert.match(okRes.stdout, /chain:\s*testnet/);
  assert.match(okRes.stdout, /- cell_dep:/);
  assert.match(okRes.stdout, /out_point:/);
  assert.match(okRes.stdout, /udt_whitelist:/);

  const devnetRes = spawnSync(process.execPath, ["--input-type=module", "-e", scriptSrc], {
    env: {
      ...process.env,
      UDT_TYPE_SCRIPT_JSON: "",
      FIBER_SCRIPTS_HASH_TYPE: "data2",
      FIBER_AUTH_TX_HASH: "0x" + "77".repeat(32),
      FIBER_AUTH_INDEX: "0x5",
      CKB_SECP256K1_DEP_GROUP_TX_HASH: "0x" + "88".repeat(32),
      CKB_SECP256K1_DEP_GROUP_INDEX: "0x0",
    },
    encoding: "utf8",
  });
  assert.equal(devnetRes.status, 0, `Expected devnet overrides exit 0, stderr: ${devnetRes.stderr}`);
  assert.match(devnetRes.stdout, /hash_type:\s*"data2"/);
  assert.match(devnetRes.stdout, /- name:\s*Secp256k1Lock/);
  assert.match(devnetRes.stdout, /dep_type:\s*dep_group/);
  assert.match(devnetRes.stdout, new RegExp("0x" + "77".repeat(32)));

  writeFileSync(tempEnvPath, validEnv.replace("0x" + "22".repeat(32), "0x" + "00".repeat(32)), "utf8");
  const zeroRes = spawnSync(process.execPath, ["--input-type=module", "-e", scriptSrc], {
    env: { ...process.env, FIBER_FUNDING_LOCK_CODE_HASH: "" },
    encoding: "utf8",
  });
  assert.notEqual(zeroRes.status, 0);
  assert.match(zeroRes.stderr, /must be a non-zero 0x \+ 64-hex hash/);
});

test("verifyInfraRepo rejects non-loopback shared-nginx ports and invalid nginx template directives", (t) => {
  const tempRoot = cloneRepoSubsetToTemp(t);
  const sharedComposePath = resolve(tempRoot, "infra/docker-compose.shared-nginx.yml");
  const origShared = readFileSync(sharedComposePath, "utf8");

  writeFileSync(
    sharedComposePath,
    origShared.replace('127.0.0.1:${KAGIDROP_WEB_HOST_PORT:-3020}:3000', "3020:3000"),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /must bind all published host ports strictly to 127\.0\.0\.1/);
  writeFileSync(sharedComposePath, origShared, "utf8");

  const nginxTplPath = resolve(tempRoot, "infra/nginx/kagidrop.conf.template");
  const origNginx = readFileSync(nginxTplPath, "utf8");

  writeFileSync(
    nginxTplPath,
    origNginx.replace("server_tokens off;", 'server_tokens off;\n  add_header Content-Security-Policy "default-src \'self\'" always;'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /MUST NEVER set, override, strip, or hide Content-Security-Policy/);

  writeFileSync(nginxTplPath, origNginx.replace("proxy_buffering off;", "proxy_buffering on;"), "utf8");
  assert.throws(() => verifyInfraRepo(tempRoot), /SSE location missing proxy_buffering off;/);

  writeFileSync(
    nginxTplPath,
    origNginx.replace("gzip on;", 'gzip on;\n    add_header X-Test "1";'),
    "utf8",
  );
  assert.throws(() => verifyInfraRepo(tempRoot), /must NOT define add_header inside location blocks/);
});

test("renderNginxSite substitutes host domain/ports cleanly and rejects unsafe inputs", () => {
  const template = readFileSync(resolve(REPO_ROOT, "infra/nginx/kagidrop.conf.template"), "utf8");
  const rendered = renderNginxSite({
    template,
    domain: "kagidrop.example.com",
    webPort: 3020,
    apiPort: 8080,
  });

  assert.match(rendered, /server_name kagidrop\.example\.com;/);
  assert.match(rendered, /proxy_pass http:\/\/127\.0\.0\.1:3020;/);
  assert.match(rendered, /proxy_pass http:\/\/127\.0\.0\.1:8080;/);
  assert.equal(/__KAGIDROP_/.test(rendered), false);

  assert.throws(
    () => renderNginxSite({ template, domain: "bad domain; evil", webPort: 3020, apiPort: 8080 }),
    /Invalid domain/,
  );
  assert.throws(
    () => renderNginxSite({ template, domain: "kagidrop.example.com", webPort: 80, apiPort: 8080 }),
    /expected port 1024\.\.65535/,
  );
  assert.throws(
    () => renderNginxSite({ template, domain: "kagidrop.example.com", webPort: 8080, apiPort: 8080 }),
    /must be distinct/,
  );
});
