#!/usr/bin/env bash
set -euo pipefail

# Initializes /fiber/config.yml and /fiber/ckb/key inside the Fiber Docker volumes
# (`fnn_buyer_data`, `fnn_lsp_data`, `fnn_seller_data`) prior to starting
# `infra/docker-compose.fiber.yml` (`nervos/fiber:0.11.0-rc2`, chain: testnet -> Fibt).
#
# Runs entirely inside pinned `node:22-alpine` (no host Node.js required; avoids Bash
# quote-stripping of UDT_TYPE_SCRIPT_JSON when reading `.env`).
#
# Devnet xUDT deployment & wallet funding workflow (`epic-1-retro-item-5`):
#   Option A (Upstream Fiber scripts, docs/dev/README.md):
#     Run Fiber repo's `tests/deploy/init-dev-chain.sh` then `tests/deploy/deploy.sh`
#     against `http://ckb-devnet:8114`, then set UDT_TYPE_SCRIPT_JSON,
#     FIBER_FUNDING_LOCK_*, FIBER_COMMITMENT_LOCK_*, and UDT_CELL_DEP_* in `/opt/kagidrop/.env`.
#   Option B (`@ckb-ccc/core` manual mint):
#     Mint xUDT from a devnet CKB cell using the owner lock script hash -> send minted
#     xUDT directly to each fnn node's funding wallet with remaining CKB returned as change.
#   Option C (`OffCKB` devnet/xUDT CLI):
#     Use OffCKB built-in xUDT issue/transfer commands and export UDT_TYPE_SCRIPT_JSON + outpoints.

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "${SCRIPT_DIR}/../.." && pwd)"
ENV_FILE="${ENV_FILE:-${REPO_ROOT}/.env}"
COMPOSE_PROJECT="${COMPOSE_PROJECT_NAME:-infra}"
NODE_ALPINE_IMAGE="node:22-alpine@sha256:4e5e4d771c83a7427bf92fa7706b43a3bb0e0374ff2583319a4af2e46e05e694"

if ! command -v docker >/dev/null 2>&1; then
  echo "Docker CLI is required." >&2
  exit 1
fi

if [ ! -f "${ENV_FILE}" ]; then
  echo "Environment file not found: ${ENV_FILE}" >&2
  exit 1
fi

CONFIG_YAML="$(docker run --rm \
  -v "${ENV_FILE}:/tmp/kagidrop.env:ro" \
  -e "UDT_TYPE_SCRIPT_JSON=${UDT_TYPE_SCRIPT_JSON:-}" \
  -e "FIBER_FUNDING_LOCK_TX_HASH=${FIBER_FUNDING_LOCK_TX_HASH:-}" \
  -e "FIBER_FUNDING_LOCK_INDEX=${FIBER_FUNDING_LOCK_INDEX:-}" \
  -e "FIBER_FUNDING_LOCK_CODE_HASH=${FIBER_FUNDING_LOCK_CODE_HASH:-}" \
  -e "FIBER_COMMITMENT_LOCK_TX_HASH=${FIBER_COMMITMENT_LOCK_TX_HASH:-}" \
  -e "FIBER_COMMITMENT_LOCK_INDEX=${FIBER_COMMITMENT_LOCK_INDEX:-}" \
  -e "FIBER_COMMITMENT_LOCK_CODE_HASH=${FIBER_COMMITMENT_LOCK_CODE_HASH:-}" \
  -e "UDT_CELL_DEP_TX_HASH=${UDT_CELL_DEP_TX_HASH:-}" \
  -e "UDT_CELL_DEP_INDEX=${UDT_CELL_DEP_INDEX:-}" \
  -e "FIBER_SCRIPTS_HASH_TYPE=${FIBER_SCRIPTS_HASH_TYPE:-}" \
  -e "FIBER_AUTH_TX_HASH=${FIBER_AUTH_TX_HASH:-}" \
  -e "FIBER_AUTH_INDEX=${FIBER_AUTH_INDEX:-}" \
  -e "CKB_SECP256K1_DEP_GROUP_TX_HASH=${CKB_SECP256K1_DEP_GROUP_TX_HASH:-}" \
  -e "CKB_SECP256K1_DEP_GROUP_INDEX=${CKB_SECP256K1_DEP_GROUP_INDEX:-}" \
  -e "CKB_SECP256K1_CODE_HASH=${CKB_SECP256K1_CODE_HASH:-}" \
  "${NODE_ALPINE_IMAGE}" \
  node --input-type=module -e '
    import { readFileSync } from "node:fs";

    const envFromFile = {};
    for (const rawLine of readFileSync("/tmp/kagidrop.env", "utf8").split(/\r?\n/)) {
      const line = rawLine.trim();
      if (!line || line.startsWith("#")) continue;
      const eq = line.indexOf("=");
      if (eq <= 0) continue;
      const key = line.slice(0, eq).trim();
      let val = line.slice(eq + 1).trim();
      if (
        (val.startsWith("\"") && val.endsWith("\"")) ||
        (val.startsWith("\x27") && val.endsWith("\x27"))
      ) {
        val = val.slice(1, -1);
      }
      envFromFile[key] = val;
    }

    const pick = (key) => {
      const override = (process.env[key] ?? "").trim();
      return override || (envFromFile[key] ?? "").trim();
    };

    const ZERO_HASH = "0x" + "0".repeat(64);
    const HEX64_RE = /^0x[0-9a-fA-F]{64}$/;
    const HEX_U32_RE = /^0x[0-9a-fA-F]+$/;

    const requireNonZeroHash = (key) => {
      const val = pick(key);
      if (!HEX64_RE.test(val) || val.toLowerCase() === ZERO_HASH) {
        throw new Error(`${key} must be a non-zero 0x + 64-hex hash in ${"/tmp/kagidrop.env"}`);
      }
      return val.toLowerCase();
    };

    const requireOptionalNonZeroHash = (key) => {
      const val = pick(key);
      if (!val) return "";
      if (!HEX64_RE.test(val) || val.toLowerCase() === ZERO_HASH) {
        throw new Error(`${key} must be a non-zero 0x + 64-hex hash in ${"/tmp/kagidrop.env"}`);
      }
      return val.toLowerCase();
    };

    const requireHexIndex = (key, fallback = "0x0") => {
      const val = pick(key) || fallback;
      if (!HEX_U32_RE.test(val)) {
        throw new Error(`${key} must be 0x-prefixed hex integer, got "${val}"`);
      }
      return val.toLowerCase();
    };

    const rawUdt = pick("UDT_TYPE_SCRIPT_JSON");
    if (!rawUdt) {
      throw new Error("UDT_TYPE_SCRIPT_JSON is required");
    }
    const udt = JSON.parse(rawUdt);
    if (!udt || typeof udt !== "object") {
      throw new Error("UDT_TYPE_SCRIPT_JSON must parse to an object");
    }
    const udtCodeHash = String(udt.code_hash ?? "").trim().toLowerCase();
    const udtHashType = String(udt.hash_type ?? "").trim();
    const udtArgs = String(udt.args ?? "").trim().toLowerCase();
    if (!HEX64_RE.test(udtCodeHash) || udtCodeHash === ZERO_HASH) {
      throw new Error("UDT_TYPE_SCRIPT_JSON.code_hash must be a non-zero 0x + 64-hex hash");
    }
    if (!["type", "data", "data1", "data2"].includes(udtHashType)) {
      throw new Error(`Invalid UDT_TYPE_SCRIPT_JSON.hash_type "${udtHashType}"`);
    }
    if (!/^0x(?:[0-9a-f]{2})*$/i.test(udtArgs) || udtArgs.includes("replace")) {
      throw new Error("UDT_TYPE_SCRIPT_JSON.args must be valid even-length 0x hex bytes");
    }

    const fundingCodeHash = requireNonZeroHash("FIBER_FUNDING_LOCK_CODE_HASH");
    const fundingTxHash = requireNonZeroHash("FIBER_FUNDING_LOCK_TX_HASH");
    const fundingIdx = requireHexIndex("FIBER_FUNDING_LOCK_INDEX");
    const commitmentCodeHash = requireNonZeroHash("FIBER_COMMITMENT_LOCK_CODE_HASH");
    const commitmentTxHash = requireNonZeroHash("FIBER_COMMITMENT_LOCK_TX_HASH");
    const commitmentIdx = requireHexIndex("FIBER_COMMITMENT_LOCK_INDEX");
    const udtCellDepTxHash = requireNonZeroHash("UDT_CELL_DEP_TX_HASH");
    const udtCellDepIdx = requireHexIndex("UDT_CELL_DEP_INDEX");

    const scriptsHashType = (pick("FIBER_SCRIPTS_HASH_TYPE") || "type").toLowerCase();
    if (!["type", "data", "data1", "data2"].includes(scriptsHashType)) {
      throw new Error(`Invalid FIBER_SCRIPTS_HASH_TYPE "${scriptsHashType}"`);
    }
    const authTxHash = requireOptionalNonZeroHash("FIBER_AUTH_TX_HASH");
    const authIdx = requireHexIndex("FIBER_AUTH_INDEX", "0x5");
    const secpDepGroupTxHash = requireOptionalNonZeroHash("CKB_SECP256K1_DEP_GROUP_TX_HASH");
    const secpDepGroupIdx = requireHexIndex("CKB_SECP256K1_DEP_GROUP_INDEX", "0x0");
    const secpCodeHash = (
      pick("CKB_SECP256K1_CODE_HASH") ||
      "0x9bd7e06f3ecf4be0f2fcd2188b23f1b9fcc88e5d4b65a8637b17723bbda3cce8"
    ).toLowerCase();
    if (!HEX64_RE.test(secpCodeHash) || secpCodeHash === ZERO_HASH) {
      throw new Error("CKB_SECP256K1_CODE_HASH must be a non-zero 0x + 64-hex hash");
    }

    const q = (v) => JSON.stringify(v);
    const pushAuthDep = (lines) => {
      if (!authTxHash) return;
      lines.push(
        "        - cell_dep:",
        "            out_point:",
        `              tx_hash: ${q(authTxHash)}`,
        `              index: ${q(authIdx)}`,
        "            dep_type: code",
      );
    };

    const lines = [
      "fiber:",
      `  listening_addr: ${q("/ip4/0.0.0.0/tcp/8228")}`,
      "  announce_listening_addr: true",
      "  announce_private_addr: true",
      "  bootnode_addrs: []",
      "  chain: testnet",
      "  scripts:",
      "    - name: FundingLock",
      "      script:",
      `        code_hash: ${q(fundingCodeHash)}`,
      `        hash_type: ${q(scriptsHashType)}`,
      `        args: ${q("0x")}`,
      "      cell_deps:",
      "        - cell_dep:",
      "            out_point:",
      `              tx_hash: ${q(fundingTxHash)}`,
      `              index: ${q(fundingIdx)}`,
      "            dep_type: code",
    ];
    pushAuthDep(lines);
    lines.push(
      "    - name: CommitmentLock",
      "      script:",
      `        code_hash: ${q(commitmentCodeHash)}`,
      `        hash_type: ${q(scriptsHashType)}`,
      `        args: ${q("0x")}`,
      "      cell_deps:",
      "        - cell_dep:",
      "            out_point:",
      `              tx_hash: ${q(commitmentTxHash)}`,
      `              index: ${q(commitmentIdx)}`,
      "            dep_type: code",
    );
    pushAuthDep(lines);
    if (secpDepGroupTxHash) {
      lines.push(
        "    - name: Secp256k1Lock",
        "      script:",
        `        code_hash: ${q(secpCodeHash)}`,
        `        hash_type: ${q("type")}`,
        `        args: ${q("0x")}`,
        "      cell_deps:",
        "        - cell_dep:",
        "            out_point:",
        `              tx_hash: ${q(secpDepGroupTxHash)}`,
        `              index: ${q(secpDepGroupIdx)}`,
        "            dep_type: dep_group",
      );
    }
    lines.push(
      "rpc:",
      `  listening_addr: ${q("127.0.0.1:8227")}`,
      "ckb:",
      `  rpc_url: ${q("http://ckb-devnet:8114")}`,
      "  udt_whitelist:",
      "    - name: KAGIDROP_DEV_XUDT",
      "      script:",
      `        code_hash: ${q(udtCodeHash)}`,
      `        hash_type: ${q(udtHashType)}`,
      `        args: ${q(udtArgs)}`,
      "      cell_deps:",
      "        - cell_dep:",
      "            out_point:",
      `              tx_hash: ${q(udtCellDepTxHash)}`,
      `              index: ${q(udtCellDepIdx)}`,
      "            dep_type: code",
      "      auto_accept_amount: 1000000000",
      "services:",
      "  - fiber",
      "  - rpc",
      "  - ckb",
      "",
    );
    process.stdout.write(lines.join("\n"));
')"

for role in buyer lsp seller; do
  VOL_NAME="${COMPOSE_PROJECT}_fnn_${role}_data"
  docker volume create "${VOL_NAME}" >/dev/null
  docker run --rm -i \
    -v "${VOL_NAME}:/fiber" \
    -e "CONFIG_YAML=${CONFIG_YAML}" \
    "${NODE_ALPINE_IMAGE}" \
    node --input-type=module -e '
      import { chmodSync, existsSync, mkdirSync, statSync, writeFileSync } from "node:fs";
      import { randomBytes } from "node:crypto";

      mkdirSync("/fiber/ckb", { recursive: true });
      const keyPath = "/fiber/ckb/key";
      if (!existsSync(keyPath) || statSync(keyPath).size === 0) {
        writeFileSync(keyPath, randomBytes(32).toString("hex") + "\n", { mode: 0o600 });
        chmodSync(keyPath, 0o600);
      }
      const cfgPath = "/fiber/config.yml";
      writeFileSync(cfgPath, process.env.CONFIG_YAML, { mode: 0o644 });
      chmodSync(cfgPath, 0o644);
    '
  echo "Initialized ${VOL_NAME} (/fiber/config.yml + /fiber/ckb/key)."
done

echo "Next: start fiber-forge.service, inspect node funding addresses via node_info, and fund CKB + xUDT before bootstrap-fiber-trio.sh."
