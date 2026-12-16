# KagiDrop — Product Brief, Market Research & Go-To-Market Plan

> **Hackathon Track**: *Show Me the Use Case: Fiber Network Product Hackathon* (Nervos CKB / CKBoost)  
> **Build Status**: Pre-Build Spec (Pre-Dec 4 Zero-Code Baseline) · **Epics 1–5 MVP Implemented & Reconciled (Dec 4–18 Build Window)**  
> **Builder Mode**: Solo Builder (Product, Rust/Axum, Next.js, Fiber Ops, Video & GTM)

---

## 1. Executive Summary (CKBoost Deliverable #1 — *Project Summary*)

**KagiDrop** is a non-custodial **"WeTransfer + Instant Cryptographic Escrow"** built on the **Nervos Fiber Network**. It enables freelancers, creative studios, photographers, indie developers, and digital asset sellers to deliver paid files through a single link where **payment settlement and decryption-key release happen in one atomic Hash/Time-Locked Contract (HTLC/TLC) step**.

Instead of trusting centralized platforms that extract **10%–20%** in fees and freeze payouts for **7–14 days**, or risking off-platform delivery scams, KagiDrop binds a file's **AES-256-GCM** encryption key directly to a **Fiber Hold Invoice** (`payment_hash = SHA256(K)`):
1. The seller uploads a file (MVP: **HD Image** or **ZIP Archive**), sets a price in **stablecoin UDT** (eliminating crypto volatility), and gets a shareable delivery link with a **Zero-Retention attested preview** (watermarked HD preview or verifiable ZIP directory tree + cryptographic hashes).
2. The buyer inspects the preview without creating an account and pays the Fiber Hold Invoice in **< 1 second**.
3. Settling the invoice (`settle_invoice`) reveals the preimage `K` over the Fiber channel; the buyer's browser receives `K` and **decrypts the full deliverable locally via WebCrypto (`100% client-side`)**. If the seller fails to settle before expiry, `cancel_invoice` refunds the buyer automatically.

**Why this is impossible without Fiber Network**: On-chain Layer 1 smart contracts are too slow and expensive for sub-second, low-value digital deliveries, while traditional Bitcoin Lightning lacks native **stablecoin (UDT)** support. Fiber combines **sub-second HTLC/TLC preimage settlement**, **native UDT stablecoins**, and **multi-hop LSP routing**—making atomic Pay-for-Preimage file commerce practical for global creative exports.

---

## 2. The Problem & Market Pain

| Scenario | Current Reality | Quantified Pain |
| :--- | :--- | :--- |
| **Centralized Marketplaces** (Upwork, Fiverr, Gumroad) | Custodial middlemen hold funds and arbitrate disputes manually | **10%–20%** platform + FX fees; **7–14 day** payout holds; chargeback fraud; sudden account bans or corridor exclusions |
| **Off-Platform Delivery** (WeTransfer, Google Drive, Telegram + Wire/Crypto) | Zero linkage between file delivery and payment finality | **Seller risk**: client downloads deliverable and ghosts on final milestone. **Buyer risk**: pays invoice and receives empty, corrupted, or wrong archive |
| **Cross-Border SEA Freelance Exports** | Wise/PayPal/SWIFT friction for Indonesian, Vietnamese, Philippine studios billing US/EU/JP clients | **3%–6%** FX spread + intermediary bank fees, T+2 to T+5 clearing delays, and high minimum transfer thresholds |

---

## 3. Product Solution & MVP Scope Lock

### 3.1 Core 5-Step Atomic User Flow
1. **Drop & Price**: Seller drags and drops an **HD Image** (PNG/JPEG/WebP) or **ZIP Archive**, enters a UDT stablecoin price, and clicks **Create Atomic Drop**.
2. **Zero-Retention Attestation**: An ephemeral RAM-only Rust worker verifies file integrity, computes `plaintext_sha256`, generates the verifiable preview (**watermarked HD image** or **ZIP file tree with sizes & per-entry hashes**), encrypts the payload with `HKDF-SHA256(K, salt)`, signs an **Attestation Manifest**, uploads only ciphertext to **Cloudflare R2**, and calls `zeroize` on RAM immediately.
3. **Shareable Delivery Link**: Seller sends `https://kagidrop.app/d/<drop_id>#s=<url_safe_salt>` (no buyer sign-up required). Notice `#s` stays in the URL fragment and never hits the backend.
4. **Inspect & Pay (< 1s)**: Buyer checks the watermarked preview/ZIP tree and signed manifest, then pays the **Fiber Hold Invoice** in UDT (1-click demo wallet in hackathon MVP; external Fiber wallet or BTC Lightning via Fiber CCH in production).
5. **Atomic Reveal & Client-Side Decrypt**: `settle_invoice` releases preimage `K` across the `Buyer -> KagiDrop LSP -> Seller` route. The buyer's browser receives `K`, derives `K_aes = HKDF(K, s)`, decrypts the R2 ciphertext locally via **WebCrypto AES-256-GCM**, and verifies `SHA256(plaintext) == plaintext_sha256`.

### 3.2 MVP vs. V2 Scope Boundary (14-Day Solo Discipline)
- **MVP (Dec 4–18)**: HD watermarked images + ZIP archive trees; Fiber Hold Invoices (`sha256`); 3-node `Fiber Forge` hosted topology (`Buyer -> KagiDrop LSP -> Seller`); instant WebCrypto browser decryption; `cancel_invoice` / expiry auto-refund; simple routing-fee & drop status dashboard.
- **V2 Roadmap (Post-Hackathon)**: PDF first-page previews & CSV/JSON dataset schema previews; Fiber **Cross-Chain Hub (CCH)** for Bitcoin Lightning payers; **Mode A** self-sovereign settlement aligned with Fiber's **Hosted LSP** architecture (`v0.11.0-rc1` track), where sellers retain signing keys and fund control while KagiDrop LSP manages connectivity, inbound UDT liquidity, and trampoline-hinted hosted invoices to the public LSP (`v0.11+` payers; LSP handles the private last hop; single-path until MPP lands); client-side **RISC-V / SP1 ZK proof** verified on **CKB-VM** (removing even the RAM attestation worker); custom domains; B2B SDK; OJK-licensed fiat off-ramp integrations.

---

## 4. Target Audience, Market Research & Regulatory Positioning (CKBoost Deliverable #2)

### 4.1 Priority Geographies & Personas
1. **Primary Beachhead — Cross-Border Digital Exporters (SEA / Indonesia, Vietnam, Philippines)**:
   - *Persona*: "Raka," a 27-year-old 3D/brand designer or indie game asset studio in Bali/Jakarta/Bandung delivering $150–$2,500 milestone packages to clients in Singapore, Europe, the US, and Japan.
   - *Need*: Instant milestone finality without losing 15% to marketplaces or waiting days on international wires.
2. **Global Indie Creators & Technical Sellers (Europe, Japan, North America)**:
   - *Persona*: Photographers, UI kit makers, audio/SFX producers, security auditors, and AI fine-tuning dataset/LoRA creators selling direct over X, Discord, and Telegram.
   - *Need*: Zero-signup checkout link with verifiable proof-of-contents before payment.

### 4.2 Market Sizing (TAM / SAM / SOM)

| Tier | Scope & Methodology | Estimated Scale |
| :--- | :--- | :--- |
| **TAM** *(Global Freelance & Digital Delivery)* | Direct global freelance platform revenue (**$6.4B–$7.2B** in 2025, projected **$7.3B–$8.9B** in 2026 at **~15%–19% CAGR**) within the broader multi-hundred-billion digital creator & freelance economy. **Southeast Asia's** digital economy surpassed **$300B** in 2025 (*Google / Temasek / Bain e-Conomy SEA*; Indonesia **~$90B+**), with **APAC** the fastest-growing freelance platform region (**~18% CAGR**). | **$7.3B–$8.9B** platform revenue (2026E) / **$300B+** SEA digital economy |
| **SAM** *(Bottom-Up Cross-Border Digital Deliverable Exports)* | ~**250,000** active cross-border creative/dev micro-studios & indie digital sellers (SEA export hubs + global Web3/indie creators) delivering **$12,000–$25,000/yr** in direct off-platform milestones (`$150–$2,500` per drop). | **$3.0B–$6.0B** annual GMV (**$30M–$90M/yr** fee pool at `1.0%–1.5%`) |
| **SOM** *(12–24 Month Obtainable Wedge)* | Year-1 target (`M12`) of **1,800 active sellers** + **10 B2B API partners** scaling post-CCH in Year 2. | **$10.2M** annualized GMV (`$850k/mo`) / **~$168k ARR** (`~$14k MRR`) at M12 |

### 4.3 Regulatory Positioning — Japan FSA & Indonesian OJK / BI (`NFR-10`, Critical for BRI Ventures & MDI Ventures)
KagiDrop enforces strict dual-jurisdiction compliance by design:
- **Japan FSA (*Payment Services Act / FIEA*)**: Hosted hackathon Mode B (`1-click Demo Buyer Wallet`) is strictly locked at startup to **Fiber Forge devnet (`FIBER_NETWORK_CURRENCY="Fibt"`)** and aborts if configured for mainnet (`"Fibb"`), avoiding custodial crypto-exchange/money-transmission classification. Production Mode A routes self-sovereign settlement keys solely on Seller wallets.
- **Indonesia OJK Oversight (*POJK No. 27/2024*)**: Crypto oversight transitioned from Bappebti to the Financial Services Authority (**OJK**), classifying crypto assets as regulated *Digital Financial Assets*.
- **Bank Indonesia (BI) Currency Law**: Bank Indonesia strictly **prohibits using crypto or stablecoins (USDT/USDC) for domestic Indonesian payments**; the Indonesian Rupiah (IDR) is the sole legal tender within Indonesia.
- **KagiDrop's Compliant Design**:
  - KagiDrop is **non-custodial cryptographic escrow software** (never takes custody of funds, never operates as a payment processor or fiat-to-crypto exchange).
  - Target positioning in Indonesia is strictly **B2B/freelance cross-border digital exports** (Indonesian creative/dev studios billing overseas buyers in US/EU/JP).
  - Local IDR conversion happens strictly off-platform via **OJK-licensed Indonesian exchanges** (e.g., Indodax, Tokocrypto, Pintu) or future licensed off-ramp API partners—never as domestic retail crypto checkout.

### 4.4 Realistic 3-Phase Go-To-Market Adoption Wedge (Solving Cold-Start Liquidity)
A common trap for Layer-2 startups is assuming mainstream freelancers already run payment-channel nodes. KagiDrop solves the chicken-and-egg problem in three pragmatic stages:
1. **Phase 1 — Crypto-Native Creative & Dev Beachhead (Months 1–3)**: Target freelancers, Web3 UI designers, smart-contract/security auditors, and AI asset creators who already accept crypto/Lightning on Discord/Telegram and suffer directly from escrow scams.
2. **Phase 2 — Cross-Chain Demand Multiplier via Fiber CCH (Months 3–6)**: Integrate **Fiber Cross-Chain Hub (CCH)** so **buyers pay from any existing Bitcoin Lightning wallet** (Phoenix, Alby, Strike, Wallet of Satoshi) while **sellers settle in stablecoin UDT on Fiber**—expanding addressable buyer wallets by 100x without forcing buyers to onboard to CKB first.
3. **Phase 3 — SEA Agency & B2B SDK Scale (Months 6–12)**: Partner with Indonesian/SEA digital export agencies and boutique marketplaces via the 3-line **Atomic Paywall SDK**, paired with LSP automated inbound UDT liquidity and OJK-compliant off-ramp links.

---

## 5. Competitive Landscape

| Feature / Dimension | **KagiDrop (Fiber)** | WeTransfer Pro | Gumroad | Upwork / Fiverr | Escrow.com | Naive Crypto Link |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Take Rate / Fees** | **0.5%–1.5%** | Flat sub (no escrow) | **10%+** (+ card fees) | **10%–20%** | 1.5%–3.25% ($25+ min) | 0.5%–2% |
| **Settlement Speed** | **< 1 second (atomic)** | N/A | 7–14 days | 5–14 days | 2–5 business days | Seconds–Minutes |
| **Non-Custodial** | **Yes (HTLC/TLC)** | N/A | No | No | No | Varies |
| **Chargeback Risk** | **Zero** | N/A | High | High | Low (manual) | Zero |
| **Verifiable File Preview** | **Yes (Attested / V2 ZK)** | Basic | Manual thumbnail | None | None | **None (blind)** |
| **Buyer Sign-Up Required** | **No** | No | Optional/Email | **Yes (KYC)** | **Yes (KYC)** | No |
| **Stablecoin (UDT) Support** | **Native on Fiber** | No | No | No | No | On-chain gas |

---

## 6. Business Model & Unit Economics

### 6.1 Three Monetization Pillars (Challenged for Routing Realism)
> **Critical Architectural Reality**: On a public gossip payment network, a naive `1.5%` (`15,000 ppm`) public routing fee would be bypassed by pathfinding algorithms or rejected by wallet `max_fee_amount` caps. KagiDrop captures sustainable economics by combining **LSP Liquidity Provision** with **SaaS & Attestation Services**:

1. **Non-Custodial LSP Routing + Attestation Fee (`1.0%–1.5%`)**:
   - KagiDrop acts as the seller's **Liquidity Service Provider (LSP)**, opening inbound UDT channels and issuing **Hosted LSP** invoices addressed directly to the LSP (`Buyer -> KagiDrop LSP -> Seller`, requiring `v0.11+` payers). Freelancers get instant ability to receive UDT without managing channel liquidity; KagiDrop earns `0.5%–1.0%` LSP routing fee (plus `0.5%` optional Zero-Retention attestation/CDN hosting fee where applicable) without ever holding user funds.
2. **Pro / Studio Plan (`$19/month`, payable on Fiber or card)**:
   - Max file size **10 GB** (vs `<= 250 MB` MVP cap; `50 MB` Emergency Cut #3 safety cap), fee reduced to **0.5%**, custom domain (`deliver.mystudio.com`), custom studio watermarks, 30-day R2 retention, and automated downloadable PDF tax/export receipts.
3. **B2B API — "Atomic Paywall-as-a-Service" (`0.5%–1.0%`)**:
   - 3-line embeddable widget/API for boutique design marketplaces, AI dataset/LoRA storefronts, and digital publishers wanting instant Pay-for-Preimage delivery without building Fiber infrastructure.

### 6.2 Unit Economics & 12-Month Illustrative Projections
- **Infrastructure Cost Structure (Lean Serverless + Rust)**:
  - **Cloudflare R2**: **$0 egress fees**; $0.015/GB-month storage with strict 7-day (Free) / 30-day (Pro) auto-expiry. Storing 1 TB of ephemeral encrypted drops costs **$15/month**.
  - **Rust (`Axum`) + Fiber (`fnn`) VPS**: ~$40–$150/month (plus channel liquidity capital recycled continuously).
  - **Gross Margin**: **85%–95%** at scale (excluding initial LSP liquidity float, which remains owned capital).
- **Example Economics at $200 Average Drop Value**:
  - Revenue per drop (`1.25%` blended take): **$2.50** | Variable storage/compute cost (500 MB × 7 days): **~$0.004** → **>99% contribution margin**.
  - **Breakeven**: Only **~80 drops/month ($16,000 GMV)** covers a $200/month production infrastructure budget.
- **12-Month Target Milestones (Post-Hackathon)**:
  - *M3*: 100 active freelancers • $35k monthly GMV • ~$500 MRR.
  - *M6 (post-CCH)*: 450 active sellers • $180k monthly GMV • ~$3,200 MRR (fees + 40 Pro studios).
  - *M12*: 1,800 sellers + 10 B2B API partners • $850k monthly GMV • ~$14,000 MRR.

### 6.3 CAC, Retention, LTV/CAC & Defensibility (Moat)
- **Customer Acquisition Cost (CAC)**: Year-1 blended target **< $15 per active seller**, anchored by direct ecosystem demos (Sellers 1–25), SEA creative export community outreach with 5 fee-free starter drops (Sellers 25–85), and a **near-$0 viral loop** built into every `/d/[id]` buyer delivery footer—converting satisfied international clients and freelance peers at the moment of instant WebCrypto decryption.
- **Retention & Recurring Revenue**: Digital export studios ship **3–8 milestone deliverables per month** (repeat HTLC flow fees), compounded by the **$19/month Pro Studio** subscription (10 GB cap, custom domains/watermarks, export receipts) and **B2B Atomic Paywall SDK** integrations that embed KagiDrop into partner storefronts.
- **Illustrative LTV / CAC**: At an average active seller sending `$1,500/mo` across `6` months (`~$112` flow revenue at `1.25%`) or upgrading to Pro (`$19/mo` + flow fees = `~$225+`), LTV/CAC targets **> 7x–15x** (`> 4x` conservative floor) with minimal support overhead.
- **Four-Layer Defensibility (Moat)**:
  1. **Hosted LSP Inbound UDT Liquidity & Trampoline Routing**: Unlike naive UI clones, reliable `< 1s` atomic settlement requires funded, balanced Fiber UDT channels (`Buyer -> LSP -> Seller`), trampoline-hinted Hosted LSP invoices (`v0.11+`; LSP handles the private last hop), and automated circular rebalancing (especially since MPP is not yet supported on hosted invoices).
  2. **Viral Buyer-to-Seller Loop**: Every delivery link showcases zero-signup inspection + instant decryption to high-intent creative buyers and agencies.
  3. **SEA Cross-Border Compliance & Workflow Tooling**: Purpose-built non-custodial export framing (OJK/BI compliant) and V2 automated export/tax receipts tailored to Indonesian and SEA agencies.
  4. **Cross-Chain Reach (V2 Fiber CCH)**: Bridging Bitcoin Lightning payers directly into Fiber UDT seller settlement locks in two-sided liquidity network effects.

### 6.4 Tokenomics, Solo-Founder Readiness & Funding Path
- **Tokenomics ("No Extraneous Token" Discipline)**: KagiDrop intentionally launches with **no native KagiDrop token**. Value accrues directly as **real-yield protocol/SaaS revenue** (`1.0%–1.5%` LSP routing + attestation fees in **stablecoin xUDT**, plus `$19/mo` Pro subscriptions), eliminating speculative token dilution while generating organic ecosystem demand for **Fiber xUDT channel liquidity** and **CKB L1 cell capacity** (plus V2 **CKB-VM** ZK proof verification).
- **Solo-Founder Execution & First Hires**: Built solo across Rust (`Axum`), Next.js (`WebCrypto`), and Fiber ops (`100%` of MVP spec delivered within the 14-day build window) with deep product-security focus on SEA digital exports. Post-hackathon scaling explicitly addresses solo-founder bandwidth by prioritizing two hires on initial capital: (1) a **SEA Growth & Agency BD Lead** (Indonesia/Vietnam/Philippines partnerships + OJK off-ramp integrations) and (2) a **Protocol & Security Engineer** (Fiber `v0.11+` / CCH / ZK verification).
- **Staged Funding Roadmap**:
  - **Stage 1 — Nervos / CKBoost Grant**: Fund external smart-contract/crypto security audit, formal **Japan FSA (PSA/FIEA)** + Indonesian OJK legal opinion for Mode A mainnet, and a 25–50 studio SEA export pilot.
  - **Stage 2 — Pre-Seed Round**: Scale **Hosted LSP UDT liquidity float** (owned balance-sheet capital recycled via circular rebalancing), complete **Fiber CCH** Bitcoin Lightning bridge, and fund the SEA BD + Protocol hires.

### 6.5 Iterative Validation (Build–Measure–Learn)
- **Measured Devnet Benchmarks**: Every build sprint is gated by automated telemetry targets—**`< 45s` Judge end-to-end trade time (`SM-1`)**, **`15/15` consecutive atomic settlements (`SM-2`)**, **`100%` cancel/expiry refund fidelity (`SM-3`)**, and **`0`-byte secret retention (`SM-4`)**.
- **Mentor & User Feedback Loops**: Architecture, compliance framing, and pricing hierarchy are calibrated iteratively against **MDI Ventures**, **BRI Ventures**, and **CKB DevRel / NCC** mentor clinics (`03-mentor-session-prep.md`), followed by live usability tests with target Indonesian/SEA freelance studios prior to any mainnet pilot.

---

## 7. Acquisition Plan: First 100 Freelancers (90 Days)

1. **Ecosystem & Builder Channels (Sellers 1–25)**: Direct demos in Nervos CKB, Fiber Network, and Bitcoin Lightning builder communities (Discord/X/Telegram) targeting Web3 designers, illustrators, and auditors.
2. **SEA Creative Export Studios — Bali, Jakarta, Bandung (Sellers 25–60)**: Leverage MDI/BRI mentor introductions and local remote-work/design agency communities (Dribbble/Behance Indonesian export circles) offering **$0-fee first 5 drops** for cross-border client deliveries.
3. **AI Asset & Indie Dev Micro-Sellers (Sellers 60–85)**: Outreach on indie game asset Discords (itch.io creators), AI LoRA/dataset communities, and Figma/UI kit creators tired of Gumroad's 10%+ cut.
4. **Built-In Viral Loop (Sellers 85–100+)**: Every buyer delivery page displays a clean footer: *"Delivered atomically via KagiDrop — Non-custodial Fiber escrow. Send your next deliverable in 30 seconds."* Every satisfied client who is also a freelancer or agency sees the product in action at peak delight (instant decryption).

---

## 8. CKBoost Deliverables Cross-Reference

| CKBoost Deliverable | Covered In | Status / Reference |
| :--- | :--- | :--- |
| **1. Project Summary** | Section 1 (`01-product-brief-gtm.md`) | Ready in `07-ckboost-final-submission-packet.md` (Subtask 1) |
| **2. Target Audience, Market, PMF & Acquisition** | Sections 4–7 (`01-product-brief-gtm.md`) | Verified against Fiber / CKB DevRel & Telegram community feedback (`03-mentor-session-prep.md` §4) |
| **3. Team Information** | Solo Builder Profile (`Louzoufie` — Full-stack Rust/TypeScript/Web3) | Solo Builder (`Louzoufie`) — GitHub: https://github.com/Louzoufie/Kagidrop |
| **4. Hosted Product Interface** | `02-fiber-architecture-spec.md` §5 & `06-ckboost-submission-checklist-and-ai-receipts.md` | Live on ARM64 VPS (`https://kagidrop.duckdns.org/`) with 3 real `nervos/fiber:0.11.0-rc2` nodes |
| **5. Video Demonstration (2–3 min)** | `05-demo-video-script-and-shotlist.md` & `04-14-day-build-plan.md` §3 | Live 1080p captioned video on YouTube: https://youtu.be/j9bpLmKGljk |
| **6. Technical Breakdown (Live vs Simulated)** | `02-fiber-architecture-spec.md` §5 & `README.md` | Live vs. Private Devnet (`fibt`) / Demo-Assisted matrix in `README.md`, UI modal & `07-ckboost-final-submission-packet.md` |
| **7. Future Roadmap & GTM** | Sections 3.2, 4.4, 6 (`01-product-brief-gtm.md`) & ZK §6 (`02`) | Mode A Hosted LSP (`v0.11+`), CCH & RISC-V/CKB-VM ZK roadmap (`07-ckboost-final-submission-packet.md` Subtask 4) |
| **8. AI Tooling Allowance Claim (up to $20)** | `06-ckboost-submission-checklist-and-ai-receipts.md` | Not Claimed (`$0.00` — waived by builder) |
