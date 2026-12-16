# KagiDrop — Mentor Session Playbook (Nov 30 – Dec 4)

> **Target Mentors**: **Alvin Evander (MDI Ventures)**, **BRI Ventures** (Bank Rakyat Indonesia), **JJy (CKB Dev — Fiber & Hosted LSP)**, **Retric (DevRel — CKB / CCC)** & **Nervos Community Catalyst (NCC)**  
> **Session Objectives**: Validate SEA/Indonesian (`POJK 27/2024` + BI Currency Law) and Japan FSA (`Fibt` devnet-only Mode B guardrails, `NFR-10`) regulatory boundaries before mainnet, align investor readiness (market sizing, CAC/retention, moat, funding), confirm Fiber `v0.11.0-rc1`/`rc2` & Hosted LSP technical assumptions, and align demo UX with jury expectations.

---

## 1. Pitch Scripts

### 1.1 90-Second Executive Pitch (For MDI Ventures & BRI Ventures)
> "Hi everyone — I'm building **KagiDrop**, a non-custodial *WeTransfer meets instant cryptographic escrow* built on Nervos Fiber Network.
>
> Across Southeast Asia—especially in Indonesia's booming creative and software export sector—freelancers and boutique studios delivering digital work to clients in the US, Europe, and Japan face a broken choice. Platforms like Upwork, Fiverr, and Gumroad take **10% to 20%** in fees and freeze payouts for **7 to 14 days**. Going off-platform via WeTransfer or Drive exposes both sides to fraud: unpaid deliverables or corrupt files.
>
> KagiDrop eliminates that trust gap in one link. A studio drops an HD design or ZIP deliverable and sets a price in **stablecoin UDT**. Our zero-retention worker generates a verifiable watermarked preview or ZIP file tree, encrypts the file with AES-256-GCM, and locks the decryption key inside a **Fiber Hold Invoice** (`payment_hash = SHA256(K)`). The international client inspects the preview without creating an account and pays in **under one second**. Settling the invoice atomically reveals the decryption key `K` over the Fiber channel, decrypting the file locally in the buyer's browser—zero custody, zero chargebacks.
>
> Critically, for Indonesia, KagiDrop is designed strictly for **cross-border digital exports**, never domestic retail payments—respecting Bank Indonesia's IDR mandate while routing final off-ramps through OJK-licensed exchanges. Our business model combines a **1%–1.5% non-custodial LSP routing fee** with a **$19/month Studio tier** and a **B2B paywall API**, targeting **85%+ gross margins**."

### 1.2 60-Second Technical Pitch (For NCC & BlockDev)
> "Technically, KagiDrop is a textbook *only-possible-on-Fiber* use case combining **sub-second HTLC/TLC preimage settlement**, **native UDT stablecoins**, and **multi-hop LSP routing**.
>
> We force `hash_algorithm: "sha256"` on `new_invoice` so the Fiber `payment_hash` maps 1:1 to browser **WebCrypto** (`SHA-256` + `HKDF-SHA256` + `AES-256-GCM`) and remains compatible with **Fiber Cross-Chain Hub (CCH)** for future Bitcoin Lightning buyers.
>
> One subtle engineering problem we solved in the spec: if KagiDrop acts as the multi-hop routing node (`Buyer -> KagiDrop LSP -> Seller`), it sees `K` return on settlement—which enables instant 1-click SSE auto-decryption in the buyer's browser, *without* giving our server decryption power over R2 blobs, because the HKDF salt `#s` lives strictly in the URL fragment.
>
> For the Dec 4–18 build, we're deploying a **hosted 3-node `Fiber Forge` topology** on a VPS with real UDT channels, real `settle_invoice` / `cancel_invoice` lifecycles, and circular auto-rebalancing so judges can test the full atomic flow live in one click."

---

## 2. Nine High-Impact Mentor Questions

### A. For BRI Ventures (Banking, Compliance & Cross-Border FX)

1. **Cross-Border Export Framing vs. BI Domestic Payment Ban**
   - *Question*: "We know Bank Indonesia strictly prohibits crypto/stablecoins for domestic payments while OJK regulates crypto as a Digital Financial Asset under POJK 27/2024. If KagiDrop positions itself strictly as non-custodial escrow software for **Indonesian creative/dev agencies exporting to US/EU/JP clients**, with IDR conversion routed through OJK-licensed exchanges, does that framing avoid regulatory red flags for an institutional partner like BRI Ventures?"
   - *Decision unlocked*: Confirms compliance narrative in CKBoost Deliverable #2 & landing-page copy.

2. **B2B Invoice & Tax Receipt Needs for Indonesian Agencies**
   - *Question*: "For Indonesian digital agencies or freelancers receiving cross-border payments via OJK-licensed off-ramps, what export documentation or automated PDF invoice fields (e.g., NPWP reference, client VAT/export memo) matter most so they can reconcile earnings cleanly with local banks?"
   - *Decision unlocked*: Defines Pro tier automated receipt fields (V2 roadmap).

3. **Stablecoin UDT Trust & FX Liquidity Perception**
   - *Question*: "From a fintech VC lens in SEA, what makes a stablecoin-denominated escrow credible to a cautious studio owner—transparent USD-pegged reserves on CKB/Fiber, or seamless off-ramp quotes in IDR shown upfront before they send a drop?"
   - *Decision unlocked*: Prioritizes UI currency-conversion display vs off-ramp integration roadmap.

### B. For MDI Ventures (Telkom Ecosystem, Distribution & Pricing)

4. **Telkom / SME Distribution & B2B Paywall Wedge**
   - *Question*: "Between direct-to-freelancer viral adoption and our B2B 'Atomic Paywall API' for digital marketplaces or Telkom-adjacent SME creator platforms, which channel do you see scaling fastest in Indonesia over the next 12 months?"
   - *Decision unlocked*: Weights GTM focus between creator self-serve vs B2B API partnerships.

5. **SEA Willingness-to-Pay ($19/mo Pro vs. Pure Take Rate)**
   - *Question*: "For Indonesian studios billing $300–$1,500 per project, is a **1%–1.5% pay-as-you-go transaction fee** with **$0 fixed monthly cost** far stronger for initial adoption than pushing a **$19/month Studio subscription** early?"
   - *Decision unlocked*: Tunes pricing hierarchy on landing page and pitch deck.

6. **Investor Readiness, Solo-Founder Risk & Pre-Seed Milestones (Alvin Evander — MDI Ventures)**
   - *Question*: "For a solo technical founder shipping non-custodial cross-border export tooling on Fiber, what post-hackathon traction metrics (active SEA export studios, repeat drop retention, or blended CAC) and key initial hires make the project genuinely investable at Pre-Seed?"
   - *Decision unlocked*: Focuses 90-day post-hackathon KPIs (`SM-5`) and Stage 1 Grant → Stage 2 Pre-Seed roadmap in `01-product-brief-gtm.md`.

### C. For JJy, Retric & NCC (Fiber `v0.11.0-rc1`, Hosted LSP & CKB DevRel)

7. **Hosted LSP + Hold Invoices (`nervos/fiber:0.11.0-rc1`) & Invoice Routing**
   - *Question*: "On **`nervos/fiber:0.11.0-rc1`**, how does the **Hosted LSP** pattern interact with **Hold Invoices** (`new_invoice` with `payment_hash` only + `settle_invoice`), and does `new_invoice` support private-channel route hints?"
   - *Answer recorded (`2026-12-06`, Fiber Telegram; confirmed `2026-12-08`, CKB DevRel via Lead Dev)*: Hold Invoices work identically in Hosted LSP mode (`rc1` and `rc2` share this behavior). Hosted invoices include a **trampoline hint to the public LSP node** rather than a private-channel route hint; compatible `v0.11+` payers pay using just the invoice and the LSP handles the private last hop (MPP is not yet supported on hosted invoices). Separately, testnet operators confirmed expired Hold Invoices do not self-clean (`Received`/`Inflight` sat 8+ hrs past expiry) so explicit `cancel_invoice` at deadline is mandatory, and `MIN_TLC_EXPIRY_DELTA = 2/3` epoch (`~160 min` in release with 4h epochs, `2s` in debug; RPC README's `16h` min is out of date).
   - *Decision unlocked*: Confirms Mode A / Hosted LSP upgrade path from `0.10.1`, mandates uniform `v0.11+` nodes and single-channel capacity (`AutoRebalancer`), and validates `SettlementWatcher` / Story 4.1–4.2 active `cancel_invoice` + `16h` `final_expiry_delta` margin.

8. **Expired `payment_hash` Reissue & Canonical `ckb-devnet` xUDT Minting**
   - *Question*: "In `v0.11.0-rc1`, does `new_invoice` permit reissuing a fresh Hold Invoice on a previously expired `payment_hash`, and what is the cleanest `@ckb-ccc/core` workflow on `ckb-devnet` to mint test `xUDT` tokens for Fiber channels?"
   - *Answer recorded (`2026-12-06`, Fiber Telegram; expanded `2026-12-08`, CKB DevRel via Lead Dev)*: You need a fresh `payment_hash` (`fnn` keeps old invoices even when expired and refuses a second invoice with the same hash). For `ckb-devnet` xUDT setup, three verified options exist: (1) Fiber repo's `tests/deploy/init-dev-chain.sh` + `tests/deploy/deploy.sh` (`docs/dev/README.md`) to deploy contracts, fund nodes, and configure acceptance; (2) `@ckb-ccc/core` manual mint transaction spending a plain CKB cell from the test account, using that account's lock script hash as the `xUDT` owner lock hash, sending minted `xUDT` directly to each Fiber node's funding wallet with remaining CKB returned as change (and registering the token in each node's config); or (3) **OffCKB** for local devnet management and built-in `xUDT` issue/transfer commands.
   - *Decision unlocked*: Resolves `SPEC.md` `Q1` (**`ENABLE_HOLD_INVOICE_REISSUE=false`**) and simplifies `epic-1-retro-item-5` live Docker/VPS devnet setup.

9. **Hosted `Fiber Forge` 3-Node Demo & Cross-Chain Hub (CCH) Readiness**
   - *Question*: "To guarantee zero faucet failures and sub-second UX for all judges, we host a live 3-node Fiber UDT topology with a 1-click demo Buyer button alongside full transparency in Deliverable #6, and plan **Fiber CCH** in Phase 2 so Bitcoin Lightning wallets can pay Fiber UDT invoices. How does the jury view hosted devnet trios, and what is the realistic CCH timeline on mainnet/testnet?"
   - *Decision unlocked*: De-risks Deliverable #4/#6 architecture and calibrates Phase 2 GTM claims.

---

## 3. Tough Objections & Crisp Rebuttals

| Likely Objection | Crisp 2–3 Sentence Rebuttal |
| :--- | :--- |
| **"Why wouldn't a seller just send a WeTransfer link + crypto address?"** | "Because zero atomicity means either the seller delivers first and gets ghosted, or the buyer pays first and gets a corrupt file. KagiDrop ties the AES-256-GCM decryption key mathematically to the HTLC preimage—neither side can cheat financial finality." |
| **"Your Zero-Retention worker still touches the file in RAM—isn't that centralized?"** | "Financial custody is 100% non-custodial on Fiber HTLCs; the server can never steal funds. Content attestation happens in RAM with immediate `zeroize` and a signed manifest in the 14-day MVP, and our V2 roadmap replaces that worker completely with a client-side RISC-V ZK proof verified on CKB-VM—plus we offer an optional Blind E2EE mode today." |
| **"Nobody has a Fiber UDT wallet yet—how do you get buyers?"** | "We don't ask mainstream clients to install CKB wallets on Day 1. Phase 1 targets Web3-native freelancers already paid in crypto; Phase 2 uses Fiber's Cross-Chain Hub (CCH) so *any* Bitcoin Lightning wallet (Strike, Alby, Phoenix) pays the invoice while the seller receives stable UDT." |
| **"A 1.5% routing fee gets bypassed on Lightning/Fiber!"** | "Agreed—on public gossip alone, it would be bypassed. KagiDrop acts as the seller's **Hosted LSP** supplying scarce inbound UDT liquidity with trampoline-hinted Hosted LSP invoices (`v0.11+` payers; LSP handles the private last hop), bundled with optional Zero-Retention attestation and R2 CDN delivery." |
| **"Isn't stablecoin payment illegal in Indonesia?"** | "Domestically in IDR, yes—Bank Indonesia forbids crypto for local retail payments. KagiDrop is non-custodial escrow software strictly targeting **cross-border digital exports** to foreign clients, with sellers liquidating proceeds to IDR via OJK-licensed domestic exchanges." |
| **"Can a solo founder really ship Rust + Fiber + Next.js in 14 days?"** | "Yes, because we cut every non-essential surface: only HD watermarked images + ZIP trees (no heavy PDF rendering, no OAuth/user accounts, no ZK in MVP) and `Fiber Forge` gives us a reproducible 3-node UDT environment in under 60 seconds." |
| **"What are your tokenomics / why is there no KagiDrop token?"** | "We deliberately avoid an extraneous token: KagiDrop captures real-yield revenue in **stablecoin xUDT** (`1%–1.5%` LSP + attestation fees) and **`$19/mo` Pro SaaS**, while driving organic demand for Fiber xUDT channel liquidity and CKB L1 cell capacity / V2 CKB-VM ZK verification." |
| **"What is your moat if someone clones the upload UI?"** | "The UI is the surface; the moat is the **funded Hosted LSP UDT liquidity + automated rebalancing**, the **viral buyer-side delivery footer**, **OJK/BI-compliant SEA export workflow & tax receipts**, and **V2 Fiber CCH** bridging Bitcoin Lightning buyers into Fiber UDT." |
| **"Is this a one-shot utility or is there real retention and low CAC?"** | "Export studios deliver **3–8 paid milestones per month**, making repeat drop fees and `$19/mo` Pro sticky, while every `/d/[id]` buyer page acts as a zero-CAC acquisition funnel converting paying clients and peer agencies at peak delight." |

---

## 4. Recorded Protocol & Community Feedback Log

| Date | Source | Key Feedback Received | Spec / Code Adjustment | Status |
| :--- | :--- | :--- | :--- | :---: |
| 2026-12-06 | Fiber maintainers & testnet operators (Telegram) | 1) Hosted LSP works with Hold Invoices (`rc1`/`rc2`), points directly to LSP (no private route hints, `v0.11+` payer required, no MPP yet); 2) Expired `payment_hash` cannot be reused (`fnn` keeps expired invoices); 3) Simplest devnet xUDT setup is `tests/deploy/init-dev-chain.sh` + `tests/deploy/deploy.sh` (`docs/dev/README.md`); 4) Expired Hold Invoices do not self-clean (`Received`/`Inflight` stuck 8+ hrs without explicit `cancel_invoice`); 5) Release `MIN_TLC_EXPIRY_DELTA = 2/3` epoch (`~160 min` in release w/ 4h epochs, `2s` in debug; RPC README `16h` min is out of date). | Updated `SPEC.md` (`Q1` resolved `ENABLE_HOLD_INVOICE_REISSUE=false`), `ARCHITECTURE-SPINE.md`, `architecture.md`, `epics.md`, `prd.md`/`addendum.md`, `deferred-work.md`, `sprint-status.yaml`, `README.md`, `infra/README.md`, `01-product-brief-gtm.md`, `02-fiber-architecture-spec.md`, and `03-mentor-session-prep.md`. | ☑ |
| 2026-12-08 | CKB DevRel (via Lead Dev) | Confirmed Hosted LSP Hold Invoices embed a **trampoline hint to the public LSP node** (LSP handles the private last hop; no private-channel route hint), confirmed a fresh `payment_hash` is required on expiry, and specified the exact `@ckb-ccc/core` `xUDT` mint tx recipe (plain CKB input cell -> owner lock script hash -> minted `xUDT` to Fiber funding wallet + CKB change) plus **OffCKB** devnet/xUDT tooling. | Refined `01-product-brief-gtm.md`, `02-fiber-architecture-spec.md`, `03-mentor-session-prep.md`, `infra/README.md`, and `sprint-status.yaml` (`epic-1-retro-item-5`) ahead of Story 5.4 VPS provisioning. | ☑ |
| 2026-12-16 | Fiber / CKB Telegram Community (live demo review) | Flagged ambiguity between the `Live fnn · Devnet` header badge / `Fiber Forge Devnet` footer and `fibt1...` Hold Invoices (emitted by `chain: testnet` on an isolated private `ckb-devnet` with empty bootnodes), making it unclear whether payments ran on public CKB testnet. | Clarified `Private CKB Devnet (fibt)` across all 5 UI surfaces (`LiveDevnetBadge`, `LiveDevnetMatrixModal`, `/` footer, `/dashboard` & `TopologyStrip`, and `InvoiceNetworkNote` on active/closed `HoldInvoiceCard`), aligned `fibt1...` E2E/unit fixtures, and added WCAG 2.2 SC 2.5.3 label-in-name + mobile `<dialog>` overflow checks (commits `27a32c3` & `d911141`). | ☑ |
