# KagiDrop — Mentor Session Playbook (Nov 30 – Dec 4)

> **Target Mentors**: **MDI Ventures** (Telkom Indonesia), **BRI Ventures** (Bank Rakyat Indonesia), **Nervos Community Catalyst (NCC)** & **BlockDev**  
> **Session Objectives**: Validate SEA/Indonesian regulatory boundaries before coding, stress-test LSP monetization, confirm Fiber `fnn` technical assumptions, and align demo UX with jury expectations.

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

## 2. Eight High-Impact Mentor Questions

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

### C. For NCC & BlockDev (Fiber Protocol & Hackathon Jury Standards)

6. **LSP Route Hints & `tlc_fee_proportional_millionths` Economics**
   - *Question*: "On public Fiber gossip, a `15,000 ppm` (1.5%) routing fee could be routed around or hit wallet `max_fee_amount` defaults. Does `fnn` currently support reliable **private-channel Route Hints** in `new_invoice` so KagiDrop can operate as an inbound-liquidity LSP for sellers?"
   - *Decision unlocked*: Validates whether LSP fee alone works in production or must be paired with an attestation micro-fee.

7. **Hosted `Fiber Forge` 3-Node Demo vs. Public Testnet Expectations**
   - *Question*: "To guarantee zero faucet failures and sub-second UX for all judges, we plan to host a live **3-node `Fiber Forge` UDT topology** on our VPS with a 1-click demo Buyer button, alongside full transparency in Deliverable #6. Will the technical jury view a live hosted `Fiber Forge` trio favorably compared to relying on public testnet liquidity?"
   - *Decision unlocked*: De-risks Deliverable #4 & #6 architecture before Day 1.

8. **Cross-Chain Hub (CCH) Readiness for V2 GTM**
   - *Question*: "Our Phase 2 GTM relies on **Fiber CCH** so buyers can pay from standard Bitcoin Lightning wallets while sellers receive UDT on Fiber. What is the realistic timeline and maturity of CCH on Fiber mainnet/testnet today?"
   - *Decision unlocked*: Calibrates credible Phase 2 timeline claims in our Roadmap (Deliverable #7).

---

## 3. Tough Objections & Crisp Rebuttals

| Likely Objection | Crisp 2–3 Sentence Rebuttal |
| :--- | :--- |
| **"Why wouldn't a seller just send a WeTransfer link + crypto address?"** | "Because zero atomicity means either the seller delivers first and gets ghosted, or the buyer pays first and gets a corrupt file. KagiDrop ties the AES-256-GCM decryption key mathematically to the HTLC preimage—neither side can cheat financial finality." |
| **"Your Zero-Retention worker still touches the file in RAM—isn't that centralized?"** | "Financial custody is 100% non-custodial on Fiber HTLCs; the server can never steal funds. Content attestation happens in RAM with immediate `zeroize` and a signed manifest in the 14-day MVP, and our V2 roadmap replaces that worker completely with a client-side RISC-V ZK proof verified on CKB-VM—plus we offer an optional Blind E2EE mode today." |
| **"Nobody has a Fiber UDT wallet yet—how do you get buyers?"** | "We don't ask mainstream clients to install CKB wallets on Day 1. Phase 1 targets Web3-native freelancers already paid in crypto; Phase 2 uses Fiber's Cross-Chain Hub (CCH) so *any* Bitcoin Lightning wallet (Strike, Alby, Phoenix) pays the invoice while the seller receives stable UDT." |
| **"A 1.5% routing fee gets bypassed on Lightning/Fiber!"** | "Agreed—on public gossip alone, it would be bypassed. KagiDrop acts as the seller's **LSP** providing scarce inbound UDT liquidity over private channels with invoice Route Hints, bundled with optional Zero-Retention attestation and R2 CDN delivery." |
| **"Isn't stablecoin payment illegal in Indonesia?"** | "Domestically in IDR, yes—Bank Indonesia forbids crypto for local retail payments. KagiDrop is non-custodial escrow software strictly targeting **cross-border digital exports** to foreign clients, with sellers liquidating proceeds to IDR via OJK-licensed domestic exchanges." |
| **"Can a solo founder really ship Rust + Fiber + Next.js in 14 days?"** | "Yes, because we cut every non-essential surface: only HD watermarked images + ZIP trees (no heavy PDF rendering, no OAuth/user accounts, no ZK in MVP) and `Fiber Forge` gives us a reproducible 3-node UDT environment in under 60 seconds." |

---

## 4. Post-Session Mentor Action Log (Fill Nov 30 – Dec 3)

| Date | Mentor / Org | Key Feedback Received | Spec / GTM Adjustment | Status |
| :--- | :--- | :--- | :--- | :---: |
| | BRI Ventures | | | ☐ |
| | MDI Ventures | | | ☐ |
| | NCC / BlockDev | | | ☐ |
| | UX / PMF Clinic | | | ☐ |
