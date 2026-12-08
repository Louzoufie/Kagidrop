# KagiDrop Infrastructure

Container orchestration, systemd units, reverse proxy, and Fiber Forge verification scripts live here:

- `fiber-forge.yaml` — `@truthixify/fiber-forge@0.4.1` 3-node topology (`buyer`, `lsp`, `seller`)
- `docker-compose.fiber.yml` — `AD-2` fallback pinning `nervos/ckb:v0.201.0` and uniform `nervos/fiber:0.11.0-rc2` (`sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec`) across `fnn-buyer`, `fnn-lsp`, and `fnn-seller` on private external network `kagidrop_net` (`FIBER_CHAIN=testnet`, `RPC_LISTENING_ADDR=0.0.0.0:8227`, `CKB_NODE_RPC_URL=http://ckb-devnet:8114`, `fnn-cli` healthcheck)
- `docker-compose.yml` — Production VPS application stack (`caddy:2.11.9-alpine` `256m`, `kagidrop-web` `512m`, `kagidrop-api` `2560m`) sharing `kagidrop_net` within the `5,680 MiB` (`5.55 GiB` <= `5.58 GiB`) 8 GB VPS envelope
- `docker-compose.shared-nginx.yml` — Override for shared hosts running system `nginx` on `80`/`443`: moves `caddy` to profile `standalone-caddy` and binds `kagidrop-web` (`127.0.0.1:${KAGIDROP_WEB_HOST_PORT:-3020}:3000`) and `kagidrop-api` (`127.0.0.1:${KAGIDROP_API_HOST_PORT:-8080}:8080`) strictly on loopback
- `nginx/kagidrop.conf.template`, `scripts/render-nginx-site.mjs`, & `scripts/render-nginx-site.sh` — Host Nginx vhost renderer matching `Caddyfile` (`265m` unbuffered `/api/drops`, unbuffered/uncompressed SSE `/api/drops/*/events`, zero `Content-Security-Policy` override so Next.js per-request nonces remain intact)
- `Caddyfile` — DNS-only TLS 1.2/1.3 reverse proxy, security headers (without overriding Next.js per-request nonce CSP), `265MiB` `/api/drops` upload ceiling, and unbuffered/uncompressed `/api/drops/*/events` SSE streaming
- `systemd/fiber-forge.service` & `systemd/kagidrop-journald.conf` — `Option 3A` systemd unit managing `kagidrop_net`, container startup, `ExecStartPost` RAM/swap caps (`ckb-devnet` `1200m`/`1536m`, each `fnn` `384m`/`512m`), and `500M` journald disk cap
- `scripts/provision-vps.sh` — Idempotent Ubuntu `24.04 LTS` host setup (`2 GB` `/swapfile`, `ufw` `22`/`80`/`443`, `journald` `500M` drop-in, `kagidrop_net`, DNS-only A-record verification)
- `scripts/init-fiber-devnet.sh` — Runs inside `node:22-alpine` (parsing `.env` safely without shell quote-stripping), validates non-zero devnet `FundingLock`/`CommitmentLock`/`UDT_CELL_DEP` outpoints, and initializes `/fiber/config.yml` (`chain: testnet`, `bootnode_addrs: []`, `cell_dep` schema) and `/fiber/ckb/key` across Fiber Docker volumes
- `scripts/bootstrap-fiber-trio.sh` & `scripts/bootstrap-fiber-trio.mjs` — Verifies uniform `0.11.0` + `Fibt` currency, connects peers (excluding link-local `fe80:`/`169.254.`, preferring `/dns4/` for Docker hostnames and requiring `/p2p/<peer_id>`), opens `1,000,000.00 UDT` (`0xe8d4a51000`) channels sequentially (avoiding UTXO contention), polls `ChannelReady` in parallel, and sets proportional-only `tlc_fee_proportional_millionths: "0x3a98"` (`15,000 ppm`)
- `scripts/day1-rpc-gate.sh` & `scripts/day1-rpc-gate.mjs` — 8-check Day-1 Fiber `v0.11.0` Hold Invoice, LSP fee delta, Buyer pre-cancel debit + auto-refund, `40`-block margin & live `Received` TLC expiry calibration, and expired-hash cleanup/reissue gate
- `scripts/verify-infra.mjs` & `scripts/verify-infra.test.mjs` — Static repo contract, LF line-ending, secret-hygiene, Caddyfile, Dockerfile, and `5,680 MiB` memory envelope validator
- `scripts/verify-r2-cors.mjs` — `P1-016` Cloudflare R2 `GET` + `OPTIONS` CORS compatibility verifier
- `scripts/stress-15-drops.sh`, `scripts/stress-15-drops.mjs`, & `scripts/stress-15-drops.test.mjs` — Live `15/15` end-to-end stress, JCS Ed25519 manifest, WebCrypto decrypt, `SM-2` KPI fee isolation, `SM-3` `demo-timeout`, and `SM-4` leak scanner
- `scripts/day1-rpc-gate.test.mjs` — Zero-dependency `node --test` suite validating all 8 checks, bootstrapper RPCs, and static infra contracts locally against a deterministic localhost HTTP mock trio

## AD-2 Fallback Trigger (`nervos/fiber:0.11.0-rc2` Pinned / `v0.11.0-rc1` Track Resolved)

`@truthixify/fiber-forge@0.4.1` validates `infra/fiber-forge.yaml`, but pins `nervos/fiber:0.9.0-rc7`. Because KagiDrop requires uniform Channel V2 + Hosted LSP semantics across all three nodes, `infra/systemd/fiber-forge.service` activates the `AD-2` fallback (`infra/docker-compose.fiber.yml`).

- **Verified Docker Hub Pin (`0.11.0-rc2`):** `.env.example`, `.env.vps.example`, `infra/docker-compose.fiber.yml`, and `infra/scripts/day1-rpc-gate.mjs` pin **`nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec`** (Docker Hub `nervos/fiber` publishes `0.11.0-rc2` multi-arch `amd64`/`arm64` and does not publish a `0.11.0-rc1` tag; both `rc1` and `rc2` share identical Channel V2 + Hosted LSP + hold-invoice semantics). Override via `FIBER_IMAGE` + `EXPECTED_FIBER_IMAGE_DIGEST` only after inspecting the target digest on Docker Hub.
- **`v0.11.0` Maintainer-Verified Behavior (`epic-1-retro-item-5`):**
  - **Hosted LSP & `v0.11+` Payers:** Hold Invoices (`payment_hash` only + `settle_invoice`) work identically in Hosted LSP mode, embedding a **trampoline hint to the public LSP node** rather than a private-channel route hint; compatible `v0.11+` payers pay using just the invoice and the LSP handles the private last hop (multi-part payments [MPP] are not yet supported on hosted invoices).
  - **No Expired `payment_hash` Reuse (`ENABLE_HOLD_INVOICE_REISSUE=false`):** `fnn` retains old invoices even past expiry and refuses a second `new_invoice` with the same `payment_hash` (a fresh `payment_hash` is required).
  - **Active `cancel_invoice` Cleanup Required:** Expired Hold Invoices do not clean themselves up (`Received`/`Inflight` can remain stuck 8+ hours past expiry), so `SettlementWatcher` and startup recovery MUST actively call `cancel_invoice`.
  - **Devnet `xUDT` Bootstrap:** Three verified options:
    1. Fiber's own `tests/deploy/init-dev-chain.sh` followed by `tests/deploy/deploy.sh` (`docs/dev/README.md`), which deploy contracts, fund nodes with test tokens, and configure node token acceptance.
    2. Manual `@ckb-ccc/core` mint transaction spending a plain CKB cell from a test account, using that account's lock script hash as the `xUDT` owner lock hash, sending the minted `xUDT` directly to the Fiber node's funding wallet with remaining CKB returned as change (and registering the token in each node's config).
    3. **OffCKB** for local devnet management with built-in commands to issue and transfer `xUDT`.

### Verified `nervos/fiber:0.11.0` RPC Wire Alignment

- `new_invoice`: Hold Invoices omit `payment_preimage`, set `currency: "Fibt"`, `hash_algorithm: "sha256"`, `final_expiry_delta: "0x36ee800"` (`57,600,000 ms` = `16h`, safely above `MIN_TLC_EXPIRY_DELTA = 2/3` epoch [`~160 min` in release with `4h` epochs, way lower in debug with `2s` epochs]; Fiber's RPC README `16h` min is out of date—never drop below `~160 min` in release/test runs), and `0x`-prefixed lowercase hex integers/hashes.
- `update_channel`: Sets proportional-only `tlc_fee_proportional_millionths: "0x3a98"` (`15,000 ppm` = `1.5%`) without `tlc_fee_flat`.
- `send_payment`: Passes `max_fee_rate: "0x10"` alongside `max_fee_amount` (`0x`-prefixed lowercase hex).

## Production VPS Operator Runbook (`https://demo.kagidrop.app`)

Target host: Ubuntu `24.04 LTS` (`4 vCPU / 8 GB RAM / >= 40 GB NVMe`).

### 1. Generate Fresh Production Keys & Verify Registry Digests Off-VPS

1. Generate a fresh 32-byte Ed25519 worker keypair on a secure workstation (never reuse `.env.example`'s `0101...` key on production):
   ```bash
   node --input-type=module -e '
     import { generateKeyPairSync } from "node:crypto";
     const { publicKey, privateKey } = generateKeyPairSync("ed25519");
     const spki = publicKey.export({ format: "der", type: "spki" });
     const pkcs8 = privateKey.export({ format: "der", type: "pkcs8" });
     console.log("WORKER_ED25519_PRIVKEY=" + pkcs8.subarray(pkcs8.length - 32).toString("hex"));
     console.log("PUBKEY=" + spki.subarray(spki.length - 32).toString("hex"));
   '
   ```
2. Verify upstream multi-arch digests before pulling/building:
   ```bash
   docker buildx imagetools inspect nervos/fiber:0.11.0-rc2
   docker buildx imagetools inspect caddy:2.11.9-alpine
   ```
   Confirm `nervos/fiber:0.11.0-rc2` resolves to `sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec` (`rc1` and `rc2` share identical Hosted LSP & hold-invoice behavior).

### 2. Build Application Images Off-VPS & Transfer to VPS

Build release images on your workstation or CI runner so the 8 GB VPS never compiles Rust or Next.js under memory pressure. **Never** pass `WORKER_ED25519_PRIVKEY` or Cloudflare R2 secrets into `apps/web/Dockerfile`.

```bash
export PUBKEY="<64-hex-public-key-from-step-1>"

docker buildx build --platform linux/amd64 -f apps/api/Dockerfile -t kagidrop-api:release --load .
docker buildx build --platform linux/amd64 -f apps/web/Dockerfile \
  --build-arg NEXT_PUBLIC_WORKER_PUBKEY_ED25519="${PUBKEY}" \
  --build-arg EXPECTED_WORKER_PUBKEY_ED25519="${PUBKEY}" \
  --build-arg KAGIDROP_ENV=production \
  -t kagidrop-web:release --load .

# Transfer to VPS via SSH (or push to a private registry)
docker save kagidrop-api:release kagidrop-web:release | gzip | ssh root@<VPS_IP> 'gunzip | docker load'
```

### 3. DNS-Only Record & VPS Host Provisioning

1. In Cloudflare DNS, create an **A** record for `demo.kagidrop.app` -> `<VPS_IP>` with **DNS only (grey cloud)** disabled HTTP proxy so Let's Encrypt ACME terminates directly on Caddy and SSE/250 MiB uploads bypass Cloudflare proxy buffering.
2. On the VPS (`cd /opt/kagidrop`), copy `.env.vps.example` to `.env`, populate all `REPLACE_WITH_*` values (`WORKER_ED25519_PRIVKEY`, `EXPECTED_WORKER_PUBKEY_ED25519`, `NEXT_PUBLIC_WORKER_PUBKEY_ED25519`, R2 credentials, Fiber passwords; leave devnet script outpoints until Step 4), and run:
   ```bash
   sudo chmod 600 /opt/kagidrop/.env
   sudo bash infra/scripts/provision-vps.sh
   ```
   `provision-vps.sh` automatically reads `KAGIDROP_DOMAIN` from `/opt/kagidrop/.env` (safe under `sudo`), idempotently creates the `2 GB` `/swapfile`, resets & enforces `ufw` (`22`/`80`/`443` only), installs `/etc/systemd/journald.conf.d/99-kagidrop.conf` (`SystemMaxUse=500M`), creates `kagidrop_net`, and verifies the DNS A-record points exclusively to the VPS IPv4.

### 4. Devnet xUDT Bootstrap, Fiber Trio Startup & Day-1 Gate

1. Start **`ckb-devnet` alone first** so devnet contract/xUDT deployment runs against a live node:
   ```bash
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.fiber.yml up -d --wait ckb-devnet
   ```
   Deploy devnet `xUDT` contracts via one of the three verified paths (`tests/deploy/init-dev-chain.sh` + `tests/deploy/deploy.sh`, `@ckb-ccc/core` mint tx, or `OffCKB`), then populate `UDT_TYPE_SCRIPT_JSON`, `FIBER_FUNDING_LOCK_{CODE_HASH,TX_HASH,INDEX}`, `FIBER_COMMITMENT_LOCK_{CODE_HASH,TX_HASH,INDEX}`, and `UDT_CELL_DEP_{TX_HASH,INDEX}` in `/opt/kagidrop/.env`.
2. Seed `/fiber/config.yml` and `/fiber/ckb/key` across the Fiber Docker volumes (`init-fiber-devnet.sh` parses `/opt/kagidrop/.env` inside `node:22-alpine` — do **not** run `. /opt/kagidrop/.env` in bash, which strips JSON quotes) and launch `fiber-forge.service`:
   ```bash
   bash infra/scripts/init-fiber-devnet.sh
   sudo cp infra/systemd/fiber-forge.service /etc/systemd/system/fiber-forge.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now fiber-forge.service
   ```
3. Fund each node's `/fiber/ckb/key` wallet address (`node_info` / derived lock hash) with devnet CKB + `xUDT`, then bootstrap directional `1,000,000.00 UDT` channels (`0x3a98` proportional LSP fee) and run the 8-check Day-1 RPC gate inside `kagidrop_net`:
   ```bash
   docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/bootstrap-fiber-trio.sh
   docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/day1-rpc-gate.sh
   ```

### 5. Configure Cloudflare R2 CORS (`P1-016`), Validate Caddy & Launch App Stack

1. Apply the printed R2 CORS JSON policy (`GET`/`HEAD`, `AllowedOrigins: ["https://demo.kagidrop.app"]`, `ExposeHeaders: ["Content-Length", "ETag"]`) to your Cloudflare R2 bucket:
   ```bash
   docker run --rm --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine node infra/scripts/verify-r2-cors.mjs --print-policy
   ```
2. Validate `infra/Caddyfile` syntax and boot `caddy`, `kagidrop-web`, and `kagidrop-api` (**always pass `--env-file /opt/kagidrop/.env`** so `kagidrop-web` receives `R2_PUBLIC_ORIGIN` for CSP and `NEXT_PUBLIC_WORKER_PUBKEY_ED25519`):
   ```bash
   KAGIDROP_DOMAIN="$(awk -F= '/^KAGIDROP_DOMAIN=/{print $2}' /opt/kagidrop/.env)"
   docker run --rm -v "$PWD/infra/Caddyfile:/etc/caddy/Caddyfile:ro" \
     -e KAGIDROP_DOMAIN="${KAGIDROP_DOMAIN:-demo.kagidrop.app}" \
     caddy:2.11.9-alpine@sha256:003a97808e781aa9f7e75cc2f43d34d461099031faf5e20faefb9f61126836f0 \
     caddy validate --config /etc/caddy/Caddyfile
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml up -d --wait
   ```

### 6. Live R2 CORS, `15/15` Stress, Memory Envelope & Rate-Limit Restore

1. Verify R2 CORS (`P1-016`) against a live object URL and run the `15/15` stress harness (`SM-2`, `SM-3`, `SM-4`, cross-origin R2 CSP check) via `node:22-alpine` (or host Node `22+`):
   ```bash
   docker run --rm --env-file /opt/kagidrop/.env -e R2_TEST_OBJECT_URL="https://blobs.demo.kagidrop.app/<object-key>" \
     -v "$PWD:/work" -w /work node:22-alpine node infra/scripts/verify-r2-cors.mjs
   docker run --rm --env-file /opt/kagidrop/.env -e BASE_URL="https://demo.kagidrop.app" \
     -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/stress-15-drops.sh
   ```
2. Inspect container RAM caps & Linux peak RSS (`VmHWM` on `kagidrop-api` must remain `<= 2.5 GiB`, total active footprint `<= 5.62 GB`):
   ```bash
   docker stats --no-stream --format "table {{.Name}}\t{{.MemUsage}}\t{{.MemPerc}}"
   API_PID="$(docker inspect --format '{{.State.Pid}}' kagidrop-api)"
   grep -E '^(VmHWM|VmRSS):' "/proc/${API_PID}/status"
   ```
3. **Restore production rate limits:** Update `/opt/kagidrop/.env` from the `BLK-3` stress profile (`120`/`30`) back to production limits (`RATE_LIMIT_DROPS_PER_MIN=10`, `RATE_LIMIT_DROPS_BURST=5`, `RATE_LIMIT_DEMO_PAY_PER_MIN=30`, `RATE_LIMIT_DEMO_PAY_BURST=10`) and recreate `kagidrop-api`:
   ```bash
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml up -d --force-recreate kagidrop-api
   ```

### 7. Shared Host / Oracle ARM64 (`aarch64` + Existing Host Nginx) Runbook

When deploying onto an existing multi-service VPS (such as Oracle Cloud Ampere `VM.Standard.A1.Flex` `aarch64` already running host `nginx`, Certbot, other containers, and swap):

1. **Native `linux/arm64` images (verified manifests):** `rust:1.100.1-bookworm`, `debian:bookworm-slim`, `node:22-bookworm-slim`, `node:22-alpine`, `nervos/ckb:v0.201.0`, and `nervos/fiber:0.11.0-rc2` all publish native `linux/arm64` digests. On an `aarch64` host, build `kagidrop-api:release` and `kagidrop-web:release` natively on the VPS (or via `docker buildx build --platform linux/arm64 ...`).
2. **Non-destructive network & DNS provisioning:** `provision-vps.sh` automatically aborts if it detects an active host reverse proxy (`nginx`/`apache2`/`traefik`/`haproxy`) or non-KagiDrop Docker containers. Always run it in shared-host mode so it skips `/swapfile`, `ufw --force reset`, and `systemd-journald` edits:
   ```bash
   sudo SHARED_HOST=1 bash infra/scripts/provision-vps.sh
   ```
3. **Avoid port conflicts on loopback & `80`/`443`:** Set `KAGIDROP_WEB_HOST_PORT` (default `3020`, avoiding `127.0.0.1:3000` if occupied) and `KAGIDROP_API_HOST_PORT` (default `8080`) in `/opt/kagidrop/.env`, then launch the app stack using the shared override so `caddy` never starts:
   ```bash
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml -f infra/docker-compose.shared-nginx.yml up -d --wait
   ```
4. **Render host Nginx site & issue Certbot TLS:**
   ```bash
   sudo docker run --rm --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/render-nginx-site.sh --env-file /opt/kagidrop/.env --out /etc/nginx/sites-available/kagidrop.conf
   sudo ln -sf /etc/nginx/sites-available/kagidrop.conf /etc/nginx/sites-enabled/kagidrop.conf
   sudo nginx -t && sudo systemctl reload nginx
   sudo certbot --nginx -d "$(awk -F= '/^KAGIDROP_DOMAIN=/{print $2}' /opt/kagidrop/.env)" --redirect
   ```

### 8. Emergency Scope-Cut Toggles (`AD-12`)

- **Cut #1 — R2 Outage (Local Disk Blob Fallback):** Set `STORAGE_BACKEND=local` in `/opt/kagidrop/.env` and run `docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml up -d --force-recreate kagidrop-api`. Caddy `/api/*` streams previews and ciphertexts directly from `/app/data/blobs` (`kagidrop_blobs` volume).
- **Cut #2 — AutoRebalancer Lag (Manual Reset):** Set `REBALANCER_MODE=manual` in `/opt/kagidrop/.env`, recreate `kagidrop-api` (`--env-file /opt/kagidrop/.env`), and use `/dashboard` (`POST /api/dashboard/reset-channels`) to trigger manual 60% restoration.
- **Cut #3 — Upload RAM Pressure (50 MiB Cap):** Set `MAX_UPLOAD_BYTES=52428800` in `/opt/kagidrop/.env` and recreate `kagidrop-api` (`--env-file /opt/kagidrop/.env`).

## Verification Scope (Local Host vs. Live VPS)

```bash
# Local static, mock, and compiled-binary verification (no Docker daemon / live VPS required)
node --test infra/scripts/verify-infra.test.mjs infra/scripts/day1-rpc-gate.test.mjs infra/scripts/stress-15-drops.test.mjs
docker compose --env-file .env.example -f infra/docker-compose.fiber.yml config --quiet
docker compose --env-file .env.vps.example -f infra/docker-compose.yml config --quiet
cargo test --manifest-path apps/api/Cargo.toml -j 2 --test story_5_4_stress_and_envelope
```

- **Local host scope:** Validates all Dockerfiles, `.dockerignore`, Compose schemas/caps, `Caddyfile`, LF endings, secret hygiene, `day1-rpc-gate` + `bootstrap-fiber-trio` against HTTP mocks, `stress-15-drops` + `verify-r2-cors` against HTTP/SSE mocks, and compiled-binary Rust `15/15` + `AutoRebalancer` + `DemoBootstrapper` + `SM-2`/`SM-3`/`SM-4` checks.
- **Live Ubuntu `24.04 LTS` VPS scope:** Off-VPS image builds, `provision-vps.sh`, `init-fiber-devnet.sh`, `fiber-forge.service`, `caddy validate`, live `nervos/fiber:0.11.0-rc2` `bootstrap-fiber-trio.sh` & `day1-rpc-gate.sh`, live R2 CORS `verify-r2-cors.mjs`, live `stress-15-drops.sh`, and `docker stats` + `/proc/<pid>/status` `VmHWM` capture run on the target Linux VPS.

