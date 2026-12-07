# KagiDrop MVP

**"WeTransfer + Instant Cryptographic Escrow"** built on the **Nervos Fiber Network**.

Every paid deliverable becomes a self-contained **Atomic Drop**: the seller drops an HD image (`PNG`, `JPEG`, `WebP`) or `ZIP` archive, sets a net price in stablecoin **UDT**, and shares a single `/d/[id]#s=...` link. The buyer inspects a verifiable preview without signing up, settles a Fiber **Hold Invoice** (`hash_algorithm = "sha256"`) with an additive `1.5%` (`15,000 ppm`) **LSP** routing fee, and decrypts the file locally in-browser via WebCrypto (`HKDF-SHA256(K, #s)` + `AES-256-GCM` + `SHA-256`).

> **Regulatory & Demo Boundary:** KagiDrop MVP runs strictly on **Fiber Forge** devnet (`FIBER_NETWORK_CURRENCY="Fibt"`). It is non-custodial cross-border digital-export software and never runs **Mode B (Hosted Hackathon Demo)** on mainnet (`Fibb`).

## Monorepo Layout

```text
kagidrop/
  apps/
    api/          # Rust Hexagonal Monolith (kagidrop-api: domain, application, adapters, workers)
    web/          # Next.js 16 App Router + WebCrypto frontend (kagidrop-web)
  infra/          # Fiber Forge trio config, systemd units, Day-1 RPC Gate, Caddy & Docker Compose
  docs/           # Product brief, Fiber architecture spec, mentor prep, 14-day build plan
  _bmad-output/   # Canonical SPEC, PRD, UX Design/Experience Spines, Architecture, Epics, QA & Sprint tracking
```

## Pinned Core Stack

- **Backend (`apps/api`):** Rust (`Axum 0.8.9`, `Tokio 1.54.1`, `SQLx 0.9.1` SQLite WAL, `reqwest 0.13.5`, `sha2 0.11.3`, `hkdf 0.13.0`, `aes-gcm 0.11.1`, `ed25519-dalek 3.0.0`, `serde_jcs 0.2.0`, `image 0.25.10`, `zip 9.0.5`, `zeroize 1.9.2`, `subtle 2.6.1`, `ulid 3.0.0`, `aws-sdk-s3 1.161.0`)
- **Frontend (`apps/web`):** Next.js `16.4.6`, React `19.3.1`, TypeScript `7.0.2` (`moduleResolution: "bundler"`), Tailwind CSS `4.3.5`, `motion 14.14.0`, `lucide-react 1.84.0`, `@noble/ed25519 3.2.0`, `@noble/hashes 2.4.0`, `canonicalize 5.1.0`, `qrcode.react 4.2.0`
- **Fiber Network:** **`nervos/fiber:0.11.0-rc1`** hackathon target (`rc1`/`rc2` Channel V2-only + Hosted LSP track; payers must run `v0.11+` for LSP-addressed hosted invoices; `infra/docker-compose.fiber.yml` and `.env.example` currently retain the locally verified `0.10.1` `sha256:a808a66e9b3d0f8b31fc848e6a96b7e225add71213b266f01e1a5780abdfbbab` digest until live VPS image pull & RPC gate verification bump the pin; `@truthixify/fiber-forge@0.4.1` currently pins `nervos/fiber:0.9.0-rc7`)

## Live vs. Devnet Matrix (MVP)

| Component | Status | Notes |
| --- | --- | --- |
| Fiber Payment Network (`Buyer -> KagiDrop_LSP -> Seller`) | **Live RPC** | 3 `fnn` nodes (`nervos/fiber:0.11.0-rc1` target; local Compose baseline `0.10.1` pending VPS pull), UDT Hold Invoices (`new_invoice` with `final_expiry_delta: "0x36ee800"` [`16h`, safely above `~160 min` release `MIN_TLC_EXPIRY_DELTA`], `settle_invoice`, explicit `cancel_invoice`), `15,000 ppm` proportional LSP fee (`update_channel` omits `tlc_fee_flat`) |
| Attestation & Encryption | **Live Crypto** | Zero-Retention RAM worker (`Zeroizing<Vec<u8>>`), Ed25519 JCS manifest, browser WebCrypto (`HKDF` + `AES-256-GCM` + `SHA-256`), `#s` kept in URL fragment |
| Settlement Chain & Faucet | **Fiber Forge Devnet** | Underlying `ckb-devnet` ledger and test UDT liquidity (`Fibt` currency enforced at startup) |
| Buyer Payment Trigger | **Demo-Assisted** | 1-click Demo Buyer Wallet invoice payment (`send_payment` with `max_fee_rate: "0x10"` on hosted `Buyer fnn`) |

## Quickstart (Epic 1–4)

```bash
# Backend checks & local API server (Rust API listens on 127.0.0.1:3001 by default)
cargo test --manifest-path apps/api/Cargo.toml
# Key E2E & lifecycle suites (full Hold Invoice flow, startup recovery, cancel/reissue, demo-timeout refund):
cargo test --manifest-path apps/api/Cargo.toml --test story_3_3_backend_freeze_e2e
cargo test --manifest-path apps/api/Cargo.toml --test story_4_1_seller_cancel_recovery_reissue
cargo test --manifest-path apps/api/Cargo.toml --test story_4_2_expiry_refund_demo_timeout
# Configure apps/api runtime environment:
#   DATABASE_URL=sqlite://./data/kagidrop.db
#   STORAGE_BACKEND=local
#   LOCAL_STORAGE_DIR=./data/blobs
#   FNN_BUYER_RPC_URL / FNN_LSP_RPC_URL / FNN_SELLER_RPC_URL
#   WORKER_ED25519_PRIVKEY / EXPECTED_WORKER_PUBKEY_ED25519
#   SETTLE_SAFETY_MARGIN_SECS=300
#   ENABLE_HOLD_INVOICE_REISSUE=false  # Confirmed on Fiber v0.11.0 (expired payment_hash cannot be reused)
# Canonical Epic 2–4 routes (pre-bind startup recovery reconciles active drops before HTTP bind):
#   GET /api/config, POST /api/drops
#   GET /api/drops/:id, GET /api/drops/:id/events (SSE)
#   POST /api/drops/:id/demo-pay, POST /api/drops/:id/demo-timeout
#   POST /api/drops/:id/cancel, POST /api/drops/:id/reissue
#   GET /api/drops/:id/preview & /ciphertext (when STORAGE_BACKEND=local)
cargo run --manifest-path apps/api/Cargo.toml --bin kagidrop-api

# Infra gate checks (unit tests locally; live 3-node Fiber trio on Linux/VPS)
node --test infra/scripts/day1-rpc-gate.test.mjs
docker compose -f infra/docker-compose.fiber.yml up -d --wait
bash infra/scripts/bootstrap-fiber-trio.sh
bash infra/scripts/day1-rpc-gate.sh

# Frontend checks (from apps/web; set matching NEXT_PUBLIC_WORKER_PUBKEY_ED25519 & EXPECTED_WORKER_PUBKEY_ED25519)
# Buyer delivery route `/d/[id]#s=...` verifies Ed25519 manifests & runs client WebCrypto HKDF+AES-GCM decryption.
# Place Next.js + kagidrop-api behind a reverse proxy routing /api/* to kagidrop-api (same origin for SSE + uploads)
cp .env.example .env.local
npm install
npm run typecheck
npm test
npm run build
# Standalone server requires .next/static copied into .next/standalone/.next/static (handled by build or script)
npm run start
npm run verify:csp
```
