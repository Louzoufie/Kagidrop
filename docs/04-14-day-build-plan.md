# KagiDrop — 14-Day Solo Build Plan (Dec 4 – Dec 18 UTC)

> **STRICT ELIGIBILITY RULE**: **ZERO application code** and **ZERO application `git init`** before **Dec 4, 00:00 UTC**.  
> **Schedule**: 14 strict build days (**Dec 4 – Dec 18**) structured as **11 core build/deploy days + 3 dedicated buffer, video, and submission days (Dec 16–18)**.  
> **Builder**: Solo Founder (Rust/Axum, Next.js/Tailwind, Fiber Forge, VPS Ops, Video).

---

## 1. Locked MVP Scope & Guardrails

### Included in MVP (Non-Negotiable Core)
1. **Seller Drop Flow**: Drag-and-drop **HD Image** (PNG/JPEG/WebP) or **ZIP Archive** (≤ 250 MB in MVP) + UDT price + Hold Invoice generation.
2. **Zero-Retention RAM Worker**: Generates watermarked HD image preview or verifiable ZIP file tree + Ed25519 Attestation Manifest + `HKDF(K, #s)` AES-256-GCM encryption + immediate `zeroize`.
3. **Buyer Delivery Page (`/d/[id]#s=...`)**: No sign-up; displays verifiable preview, hashes/manifest, raw Fiber Hold Invoice, and **1-Click "Pay with Demo Buyer Wallet"**.
4. **Atomic HTLC + Auto-Decrypt**: Live HTLC stepper via SSE (`Created` → `HTLC Locked` → `Settled (Preimage K Revealed)` → `Decrypted Locally via WebCrypto`) + `cancel_invoice` / expiry auto-refund flow.
5. **Routing Fee & Liquidity Dashboard**: Real-time view of KagiDrop LSP `tlc_fee_proportional_millionths` earned fees, channel balances, and circular auto-rebalance status.
6. **Hosted Live Demo**: Public HTTPS URL running `Fiber Forge` 3-node UDT topology (`Buyer -> KagiDrop LSP -> Seller`).

### Strictly Out of Scope (Deferred to V2)
- User accounts, OAuth, KYC, or fiat bank on-ramps.
- PDF rendering, CSV/dataset previews, or >1 GB multipart chunked uploads.
- On-chain ZK RISC-V / CKB-VM prover or live Bitcoin Lightning CCH bridge.
- Native mobile apps or custom studio domains.

---

## 2. Day-by-Day Solo Execution Schedule

| Date | Day | Primary Objective | Concrete Deliverables & Exit Criteria ("Done" = Testable) |
| :--- | :---: | :--- | :--- |
| **Dec 4** | **D1** | **Repo Init & Fiber RPC Verification Gate** | Initialize Git repo (`00:00+ UTC`). Boot `AD-2` 3-node Compose trio (`nervos/ckb:v0.201.0` + `nervos/fiber:0.11.0-rc2`, replacing `@truthixify/fiber-forge` `0.9.0-rc7`) with UDT channels. **Verify critical RPCs via `day1-rpc-gate.sh`**: `new_invoice` (`payment_hash` + `sha256`), `send_payment` across `Buyer -> KagiDrop -> Seller`, `settle_invoice`, `cancel_invoice`, `get_payment` returning `payment_preimage`, and `update_channel` proportional fee rate (`0x3a98`). Scaffold Rust (`Axum`) + Next.js monorepo. |
| **Dec 5** | **D2** | **Crypto Engine & Zero-Retention Worker** | Implement Rust crypto module: `K` (32B), `s` (16B), `payment_hash = SHA256(K)`, `HKDF-SHA256`, `AES-256-GCM`, Ed25519 manifest signing, `zeroize`. Build RAM-only preview generators (`image` diagonal tiled watermark + `zip` directory tree & entry hashes). Unit-test encrypt → decrypt roundtrip. |
| **Dec 6** | **D3** | **Storage, SQLite Schema & Drop API** | Wire SQLite (`sqlx`) drop state machine (`Pending` → `Held` → `Settled` / `Cancelled` / `Expired`). Implement `POST /api/drops` (multipart upload → RAM attest → R2 or local disk `/app/data/blobs` ciphertext + preview upload → zeroize) and `GET /api/drops/:id` returning `PublicDropMetadata` + signed manifest. |
| **Dec 7** | **D4** | **Fiber Orchestrator (`FnnRpcClient`)** | Build typed Rust JSON-RPC client for all 3 `fnn` nodes. Wire `new_invoice` on `Seller fnn` during drop creation. Implement `POST /api/drops/:id/demo-pay` (triggers `send_payment` on `Buyer fnn`), automatic `settle_invoice(K)` once invoice reaches `Received`, and `POST /api/drops/:id/cancel` (`cancel_invoice`). |
| **Dec 8** | **D5** | **SSE Real-Time Events & Fee Telemetry** | Implement `GET /api/drops/:id/events` SSE stream pushing real-time HTLC states + preimage `K` upon settlement. Build LSP routing telemetry endpoint querying `list_channels` / `get_payment` fees (`1.5%` / `15,000 ppm`) and implement circular auto-rebalance safeguard. |
| **Dec 9** | **D6** | **BACKEND FREEZE & E2E Rust Integration Test** | Run automated E2E integration test against live `Fiber Forge` trio: upload ZIP/Image → pay Hold Invoice → verify LSP fee delta → verify `settle_invoice` reveals `K` → test `cancel_invoice` refund path. Fix all backend/RPC edge cases. |
| **Dec 10** | **D7** | **Frontend Foundation & Seller Drop Studio** | Build Next.js App Router shell, dark/clean studio UI (Tailwind), Seller upload page (drag-and-drop HD Image / ZIP, UDT price input, fee breakdown preview), and copyable share link preserving `#s=...` URL fragment. |
| **Dec 11** | **D8** | **Buyer Delivery Page & Verifiable Inspector** | Build `/d/[id]` Buyer page: reads `#s` safely client-side, renders watermarked HD image modal or searchable ZIP file tree, displays signed Attestation Manifest badges (`plaintext_sha256`, `payment_hash`), and renders Fiber Hold Invoice QR/string. |
| **Dec 12** | **D9** | **WebCrypto Client-Side Decryption & HTLC Stepper** | Implement browser `SubtleCrypto` module (`HKDF-SHA256` + `AES-256-GCM` + `SHA-256` integrity check). Wire "1-Click Pay with Demo Buyer Node" + live 4-step HTLC progress bar via SSE → automatic instant file download + manual offline decrypt fallback (`K` input). |
| **Dec 13** | **D10** | **FEATURE FREEZE — Dashboard & Cancel/Refund UI** | Build `/dashboard` showing live 3-node topology status, UDT channel balances, total LSP routing fees collected, recent drops, and a 1-click "Simulate Seller Timeout / Cancel Refund" demo flow for judges. **No new features after today.** |
| **Dec 14** | **D11** | **VPS Deployment & HTTPS Public Demo** | Provision VPS, configure Docker Compose (`nervos/ckb:v0.201.0` + 3 `nervos/fiber:0.11.0-rc2` trio + Rust API + Next.js + Caddy 2.11.9 HTTPS + R2 / local disk). Verify public URL end-to-end from external browsers. Stress-test 15 consecutive drops to validate circular auto-rebalancer. |
| **Dec 15** | **D12** | **UX Polish, Error States & Resilience Testing** | Test mobile responsiveness, huge-image edge cases, expired drop states, and browser WebCrypto memory behavior on 50–200 MB ZIPs. Polish copy, micro-animations, and "Live vs Devnet" badge clearly visible in UI header/footer. |
| **Dec 16** | **D13** | **BUFFER DAY 1 — Bug Triage & Video Recording** | Fix any VPS/browser quirks. Record clean 1080p screencast following the `2:30` storyboard (`05-demo-video-script-and-shotlist.md`) showing real `fnn` / `kagidrop-api` logs + instant browser decryption. |
| **Dec 17** | **D14** | **BUFFER DAY 2 — Video Edit, README & CKBoost Draft** | Edit demo video (`2:00–2:45 min`, `2:30` target), add crisp captions. Finalize `README.md` (with Live vs Simulated matrix, architecture diagram, and reproducible local commands) and draft all 8 CKBoost submission fields. |
| **Dec 18** | **D15** | **FINAL SUBMISSION GATE (Pre-Deadline UTC)** | Re-verify hosted demo URL is green and channels are funded. Submit all 8 deliverables + AI Tooling Allowance claim receipts on CKBoost well ahead of UTC cutoff. |

---

## 3. 2–3 Minute Demo Video Storyboard (CKBoost Deliverable #5)

| Timecode | Scene | On-Screen Visual | Key Message |
| :--- | :--- | :--- | :--- |
| **0:00–0:20** | **The Hook** | Quick split graphic: Upwork/Gumroad 15% + 14-day freeze vs off-platform scam | "Freelancers lose 15% and wait weeks—or risk getting ghosted. KagiDrop turns any file into instant, non-custodial escrow on Nervos Fiber." |
| **0:20–0:50** | **Seller Drop & Attestation** | Drag-and-drop HD brand asset / ZIP → set 150 UDT → click Create → show manifest hashes & `#s` link | "Our Zero-Retention Rust worker builds a verifiable watermarked preview in RAM, binds `SHA256(K)` to a Fiber Hold Invoice, and wipes memory." |
| **0:50–1:40** | **Atomic Payment & Instant Decrypt** | Buyer opens link → inspects preview → clicks **Pay with Demo Buyer Wallet** (`152.25 UDT` total) → live HTLC stepper (`Locked` → `Settled` in <1s) → instant decrypted HD download + `SHA-256` match | "Payment and key release are one atomic HTLC step. WebCrypto decrypts 100% locally in the browser—our server never sees the `#s` salt." |
| **1:40–2:05** | **Routing Fees & Cancel Proof** | Dashboard showing real `1.5%` LSP fee earned on `KagiDrop_LSP` + 10-sec clip of `cancel_invoice` auto-refund | "KagiDrop earns non-custodial LSP routing fees without custody, and buyers are automatically refunded if a drop expires." |
| **2:05–2:30** | **Transparency & Vision** | Clean summary slide: 3-node Fiber live breakdown + Real-Yield Business Model + V2 Hosted LSP / ZK RISC-V / CCH | "Everything you saw ran on 3 real `nervos/fiber:0.11.0-rc2` nodes with UDT channels on devnet—sustainable real-yield fees with no extraneous token. Next: Mode A Hosted LSP (`v0.11+`), BTC Lightning via CCH, and CKB-VM ZK proofs." |

---

## 4. Emergency Scope-Cut Playbook (Solo Builder Safety Net)

If behind schedule at **Day 8 (Dec 11)** or **Day 10 (Dec 13)**, cut in this exact order—**never compromise the atomic core**:
1. **Cut #1**: Drop Cloudflare R2 integration and store encrypted blobs on local VPS disk/volume behind Rust API (still 100% encrypted + zero `#s` knowledge).
2. **Cut #2**: Replace live circular auto-rebalancer with a simple **"Reset Demo Channels" button** + generous initial channel funding (`1,000,000` test UDT).
3. **Cut #3**: Limit MVP upload size to **50 MB** (guarantees fast single-buffer RAM attestation and instant WebCrypto decryption during judging).
4. **Never Cut**: HD watermarked image + ZIP tree preview, real 3-node `Fiber Forge` Hold Invoice (`new_invoice` + `settle_invoice`), WebCrypto client-side decryption, and hosted public HTTPS demo URL.

---

## 5. CKBoost Submission & Jury Readiness Checklist

### 8 Mandatory CKBoost Deliverables
- [x] **1. Project Summary** (adapted from `docs/01-product-brief-gtm.md`; ready in `docs/07-ckboost-final-submission-packet.md`)
- [x] **2. Target Audience, Market Research, PMF & User Acquisition Plan** (includes TAM/SAM/SOM, CAC/LTV/retention, 4-layer moat, no-token real-yield tokenomics, solo-founder funding path & Build–Measure–Learn)
- [x] **3. Team Information** (Solo builder profile, founder–market fit, initial SEA BD & Protocol hires)
- [x] **4. Hosted Product Interface** (Live at `https://kagidrop.duckdns.org/` and `/dashboard`)
- [x] **5. Video Demonstration** (2:38 1080p captioned video live on YouTube: `https://youtu.be/j9bpLmKGljk`)
- [x] **6. Technical Breakdown of Fiber Network Usage** (Explicit Live vs. Private Devnet (`fibt`) / Demo-Assisted matrix, `nervos/fiber:0.11.0-rc2` `AD-2` Compose baseline)
- [x] **7. Future Roadmap & Go-To-Market** (Hosted LSP Mode A alignment on `v0.11.0-rc1+`, CCH, ZK RISC-V/CKB-VM, SEA compliance & Grant → Pre-Seed path)
- [x] **8. AI Tooling Allowance Claim** — Not Claimed (`$0.00`, waived by builder)

### 8 Jury Evaluation Criteria Self-Audit
- [x] **Functional completeness**: Upload → preview → Hold Invoice → settle/cancel → client decrypt all work end-to-end.
- [x] **User flow & UX**: Judge can complete a full atomic trade in **< 45 seconds** (`SM-1`) with 1-click demo wallet.
- [x] **Relevance to Fiber & CKB**: Uses Hold Invoices (`sha256`), UDT channels, multi-hop LSP routing fees, Hosted LSP (`v0.11.0-rc1` track), and CKB-VM ZK roadmap.
- [x] **Technical soundness**: `#s` URL-fragment defense, `zeroize` RAM worker, signed manifest, real `fnn` RPCs.
- [x] **User friendliness**: Clean WeTransfer-grade interface hiding hex complexity behind a live HTLC progress bar.
- [x] **Market viability**: Quantified TAM/SAM/SOM, `< $15` CAC & `> 4x–15x` LTV/CAC, 4-layer moat, no-token real-yield economics, OJK/BI-compliant SEA cross-border exports, and measured Build–Measure–Learn metrics (`SM-1`..`SM-4`).
- [x] **Documentation quality**: Architecture diagram, exact RPC payloads, reproducible `fiber-forge` / Compose setup.
- [x] **Potential for further development**: Clear path to Mode A Hosted LSP (`v0.11+`), BTC Lightning CCH, client-side RISC-V ZK proofs on CKB-VM, and Grant → Pre-Seed milestones.
