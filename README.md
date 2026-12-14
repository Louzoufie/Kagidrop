# KagiDrop MVP

**"WeTransfer + Instant Cryptographic Escrow"** built on the **Nervos Fiber Network**.

**Live Hosted Demo:** https://kagidrop.duckdns.org/ · **Live 3-Node LSP Dashboard:** https://kagidrop.duckdns.org/dashboard

Every paid deliverable becomes a self-contained **Atomic Drop**: the seller drops an HD image (`PNG`, `JPEG`, `WebP`) or `ZIP` archive (`<= 250 MB` MVP cap; `50 MB` Cut #3 safety cap), sets a net price in stablecoin **UDT**, and shares a single `/d/[id]#s=...` link. The buyer inspects a verifiable preview without signing up, settles a Fiber **Hold Invoice** (`hash_algorithm = "sha256"`) with an additive `1.5%` (`15,000 ppm`) **LSP** routing fee, and decrypts the file locally in-browser via WebCrypto (`HKDF-SHA256(K, #s)` + `AES-256-GCM` + `SHA-256`).

> **Regulatory & Demo Boundary (`NFR-10`):** KagiDrop MVP runs strictly on **Fiber Forge** devnet (`FIBER_NETWORK_CURRENCY="Fibt"`). It never runs **Mode B (Hosted Hackathon Demo)** on mainnet (`Fibb`), complying with Japan FSA (`PSA`/`FIEA`) devnet-only guardrails and positioning strictly as non-custodial cross-border digital-export software (never a domestic Indonesian retail payment service under OJK `POJK 27/2024` and Bank Indonesia Currency Law).

## Monorepo Layout

```text
kagidrop/
  apps/
    api/          # Rust Hexagonal Monolith (kagidrop-api: domain, application, adapters, workers; binds 0.0.0.0:8080)
    web/          # Next.js 16 App Router + WebCrypto frontend + Playwright/Axe E2E suite (kagidrop-web)
  infra/          # Fiber Forge trio config, systemd units, Day-1 RPC Gate, Caddy & 8 GB VPS Docker Compose
  docs/           # Product brief (01), Fiber spec (02), mentor prep (03), build plan (04), demo script (05), CKBoost checklist (06)
  _bmad-output/   # Canonical SPEC, PRD, UX Design/Experience Spines, Architecture, Epics, QA & Sprint tracking
```

## Pinned Core Stack

- **Backend (`apps/api`):** Rust (`Axum 0.8.9`, `Tokio 1.54.1`, `SQLx 0.9.1` SQLite WAL, `reqwest 0.13.5`, `sha2 0.11.3`, `hkdf 0.13.0`, `aes-gcm 0.11.1`, `ed25519-dalek 3.0.0`, `serde_jcs 0.2.0`, `image 0.25.10`, `zip 9.0.5`, `zeroize 1.9.2`, `subtle 2.6.1`, `ulid 3.0.0`, `aws-sdk-s3 1.161.0`)
- **Frontend (`apps/web`):** Next.js `16.4.6`, React `19.3.1`, TypeScript `7.0.2` (`moduleResolution: "bundler"`), Tailwind CSS `4.3.5`, `motion 14.14.0`, `lucide-react 1.84.0`, `@noble/ed25519 3.2.0`, `@noble/hashes 2.4.0`, `canonicalize 5.1.0`, `qrcode.react 4.2.0`, `@playwright/test 1.65.2`, `@axe-core/playwright 4.14.1`
- **Fiber Network:** **`nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec`** (`rc1`/`rc2` Channel V2-only + Hosted LSP track; payers must run `v0.11+` for trampoline-hinted hosted invoices where the LSP handles the private last hop; pinned uniformly across `infra/docker-compose.fiber.yml`, `.env.example`, `.env.vps.example`, and `infra/scripts/verify-infra.mjs`; `@truthixify/fiber-forge@0.4.1` serves as topology reference)

## Live vs. Devnet Matrix (MVP)

| Component | Status | Notes |
| --- | --- | --- |
| Fiber Payment Network (`Buyer -> KagiDrop_LSP -> Seller`) | **Live RPC** | 3 `fnn` nodes (`nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec`), UDT Hold Invoices (`new_invoice` with `final_expiry_delta: "0x36ee800"` [`16h`, safely above `~160 min` release `MIN_TLC_EXPIRY_DELTA`], `get_invoice`, `settle_invoice`, explicit `cancel_invoice`), `list_channels`, `node_info`, and `15,000 ppm` proportional LSP fee (`update_channel` sets `tlc_fee_proportional_millionths: "0x3a98"`, omitting `tlc_fee_flat`) |
| Attestation & Encryption | **Live Crypto** | Zero-Retention RAM worker (`Zeroizing<Vec<u8>>`), RFC 8785 JCS Ed25519 manifest (`worker_pubkey_ed25519` & `worker_signature` in raw lowercase hex), browser WebCrypto (`HKDF-SHA256` + `AES-256-GCM` + `SHA-256`), `#s` kept strictly in URL fragment |
| Settlement Chain & Faucet | **Fiber Forge Devnet** | Underlying `ckb-devnet` (`nervos/ckb:v0.201.0`) ledger and test UDT liquidity (`Fibt` currency enforced at startup) |
| Buyer Payment Trigger | **Demo-Assisted** | 1-click Demo Buyer Wallet invoice payment (`send_payment` with `max_fee_rate: "0x10"` on hosted `Buyer fnn`) alongside raw Hold Invoice QR/string for manual inspection |

## Quickstart (Epics 1–5)

### Backend (`apps/api` — binds `0.0.0.0:8080` by default)

```bash
# Run full Rust unit + integration test suite & strict Clippy gate (-j 2 recommended on Windows)
cargo test --manifest-path apps/api/Cargo.toml -j 2
cargo clippy --manifest-path apps/api/Cargo.toml --all-targets -j 2 -- -D warnings

# Key Epics 1-5 integration suites:
#   story_1_1_startup_and_config, story_2_1_domain_attestation, story_2_2_storage_sqlite_ttl,
#   story_2_3_upload_hold_invoice_vault, story_3_1_public_metadata_cas_sse,
#   story_3_2_demo_pay_settlement_watcher, story_3_3_backend_freeze_e2e,
#   story_4_1_seller_cancel_recovery_reissue, story_4_2_expiry_refund_demo_timeout,
#   story_5_1_demo_bootstrapper_and_cards, story_5_2_telemetry_and_rebalancer,
#   story_5_4_stress_and_envelope
cargo test --manifest-path apps/api/Cargo.toml -j 2 --test story_5_4_stress_and_envelope

# Run local API server (pre-bind startup recovery reconciles active drops before listening on 0.0.0.0:8080):
#   Required process env (see .env.example — kagidrop-api reads process env directly, not .env automatically):
#   FIBER_NETWORK_CURRENCY=Fibt, WORKER_ED25519_PRIVKEY, EXPECTED_WORKER_PUBKEY_ED25519,
#   DATABASE_URL=sqlite://./data/kagidrop.db, STORAGE_BACKEND=local, LOCAL_STORAGE_DIR=./data/blobs,
#   FNN_BUYER_RPC_URL, FNN_LSP_RPC_URL, FNN_SELLER_RPC_URL
# Canonical Epics 1-5 API routes:
#   GET  /api/config
#   GET  /api/demo-drops
#   GET  /api/dashboard/telemetry
#   POST /api/dashboard/reset-channels
#   POST /api/drops
#   GET  /api/drops/:id
#   GET  /api/drops/:id/events (SSE)
#   POST /api/drops/:id/demo-pay
#   POST /api/drops/:id/demo-timeout
#   POST /api/drops/:id/cancel
#   POST /api/drops/:id/reissue
#   GET  /api/drops/:id/preview & /ciphertext (when STORAGE_BACKEND=local)
# Export env vars from .env.example first (matching apps/web/.env.local NEXT_PUBLIC_WORKER_PUBKEY_ED25519), then run:
cargo run --manifest-path apps/api/Cargo.toml --bin kagidrop-api
```

### Frontend & Cross-Browser E2E (`apps/web`)

Place `kagidrop-web` and `kagidrop-api` behind a reverse proxy routing `/api/*` to `kagidrop-api` and `/*` to `kagidrop-web` (same origin for SSE & uploads; handled in production by `infra/Caddyfile`). Set matching `NEXT_PUBLIC_WORKER_PUBKEY_ED25519` and `EXPECTED_WORKER_PUBKEY_ED25519` (`next build` asserts `NEXT_PUBLIC_WORKER_PUBKEY_ED25519` via `apps/web/.env.local` or env var).

```bash
cp apps/web/.env.example apps/web/.env.local
npm --prefix apps/web install
npm --prefix apps/web run typecheck
npm --prefix apps/web test
npm --prefix apps/web run build

# Standalone SSR nonce/CSP verification (run `start` in a separate terminal or background first)
npm --prefix apps/web run start
# In a second terminal:
VERIFY_BASE_URL=http://127.0.0.1:3000 npm --prefix apps/web run verify:csp

# Multi-browser Playwright E2E, WCAG 2.2 AA & 375px audit, NFR-8 WebCrypto benchmarks, & timed SM-1 real-stack flow
npm --prefix apps/web exec -- playwright install chromium firefox webkit
npm --prefix apps/web run test:e2e
```

### Infrastructure, 8 GB VPS & Stress Verification (`infra/`)

```bash
# Local static infra, Day-1 RPC Gate, and 15-drop stress tests (zero Docker daemon required)
node --test infra/scripts/verify-infra.test.mjs infra/scripts/day1-rpc-gate.test.mjs infra/scripts/stress-15-drops.test.mjs
node infra/scripts/verify-infra.mjs

# Live Ubuntu 24.04 LTS VPS stack (see infra/README.md §§3-6 for full runbook, /opt/kagidrop/.env setup & xUDT funding)
sudo bash infra/scripts/provision-vps.sh
docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.fiber.yml up -d --wait ckb-devnet
# Deploy xUDT contracts + populate UDT_TYPE_SCRIPT_JSON / FIBER_* outpoints in /opt/kagidrop/.env, then:
bash infra/scripts/init-fiber-devnet.sh
sudo systemctl enable --now fiber-forge.service
# Fund node CKB + xUDT wallets, then run channel bootstrap & Day-1 RPC gate inside private kagidrop_net:
docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/bootstrap-fiber-trio.sh
docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/day1-rpc-gate.sh
docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml up -d --wait
docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env -e BASE_URL=https://kagidrop.duckdns.org -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/stress-15-drops.sh
```

## Documentation & CKBoost Submission Dossier

- [docs/01-product-brief-gtm.md](docs/01-product-brief-gtm.md) — Executive summary, TAM/SAM/SOM, CAC/LTV, 4-layer moat, no-token real-yield economics, OJK/BI compliance, and acquisition plan
- [docs/02-fiber-architecture-spec.md](docs/02-fiber-architecture-spec.md) — System architecture, `#s` fragment defense, RFC 8785 JCS manifest schema, `nervos/fiber:0.11.0-rc2` JSON-RPC contracts, threat model, and V2 ZK/CCH roadmap
- [docs/03-mentor-session-prep.md](docs/03-mentor-session-prep.md) — Mentor Q&A log (`MDI`, `BRI`, `CKB DevRel`, `Fiber`), pitch scripts, and objection rebuttals
- [docs/04-14-day-build-plan.md](docs/04-14-day-build-plan.md) — 14-day build schedule, emergency scope-cut playbook, and jury readiness baseline
- [docs/05-demo-video-script-and-shotlist.md](docs/05-demo-video-script-and-shotlist.md) — Timed `2:00–2:45 min` 1080p captioned 5-scene demo video script and shot list
- [docs/06-ckboost-submission-checklist-and-ai-receipts.md](docs/06-ckboost-submission-checklist-and-ai-receipts.md) — `<= $20` AI tooling receipts register, 8-deliverable & 8-jury matrix, and **Executed Locally on Windows** vs. **Manual Pre-Dec-18 UTC Remaining** ledger
- [docs/07-ckboost-final-submission-packet.md](docs/07-ckboost-final-submission-packet.md) — Copy-paste-ready CKBoost final submission answers (4 subtasks), live test instructions, and 10-minute user-testing script
