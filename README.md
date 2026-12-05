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
- **Fiber Network:** `nervosnetwork/fiber:v0.10.1` (`@truthixify/fiber-forge`)

## Live vs. Devnet Matrix (MVP)

| Component | Status | Notes |
| --- | --- | --- |
| 3-Node Fiber Network (`Buyer -> KagiDrop_LSP -> Seller`) | **Live `fnn` RPCs** | Real `nervosnetwork/fiber:v0.10.1` nodes |
| UDT Hold Invoices (`new_invoice` / `settle_invoice` / `cancel_invoice`) | **Live** | `sha256`, `15,000 ppm` additive LSP routing fee |
| Zero-Retention RAM Attestation & Ed25519 JCS Manifest | **Live** | Single-buffer `Zeroizing<Vec<u8>>` |
| Browser WebCrypto Decryption (`HKDF` + `AES-256-GCM` + `SHA-256`) | **Live** | Client-side `SubtleCrypto`, `#s` kept in URL fragment |
| Settlement Chain | **Devnet (`Fiber Forge`)** | Local `ckb-devnet` (`Fibt` currency enforced at startup) |
| 1-Click Judge Demo Payment | **Demo-Assisted** | Calls real `send_payment` on hosted `Buyer fnn` |

## Quickstart (Story 1.1 Scaffold)

```bash
# Backend checks (from apps/api)
cargo test

# Frontend checks (from apps/web)
cp .env.example .env.local
npm install
npm run typecheck
npm test
npm run build
```
