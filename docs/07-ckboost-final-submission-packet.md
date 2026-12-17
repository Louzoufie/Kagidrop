# KagiDrop — CKBoost Final Project Submission Packet (1000 Points)

> **Track:** *Show Me the Use Case: Fiber Network Product Hackathon* (Nervos CKB / CKBoost)  
> **Hard Submission Deadline:** **Dec 18, 2026 (23:59 UTC)**  
> **Live Hosted Demo:** https://kagidrop.duckdns.org/  
> **Live 3-Node LSP Operations Dashboard:** https://kagidrop.duckdns.org/dashboard  
> **Live Runtime Stack:** 3 real `nervos/fiber:0.11.0-rc2` nodes (`fnn-buyer`, `fnn-lsp`, `fnn-seller`) + `nervos/ckb:v0.201.0` (`ckb-devnet`, `Fibt`) + `kagidrop-api` (Rust/Axum) + `kagidrop-web` (Next.js 16 standalone) on ARM64 Linux VPS behind HTTPS reverse proxy  
> **Reminder:** **Do NOT attach images or videos directly** in the CKBoost submission form — use external links only.

---

## Subtask 1 — Project Pitch *(Copy-Paste Ready · 3 Sentences)*

> KagiDrop is a non-custodial "WeTransfer + instant cryptographic escrow" built on the Nervos Fiber Network for cross-border freelancers, indie designers, and creative agencies who lose 10–20% to marketplace fees and payout holds or risk getting ghosted off-platform. A seller drops any digital file (PNG, JPEG, WebP, or ZIP) with zero sign-up, and KagiDrop binds its AES-256-GCM decryption key directly to a SHA-256 Fiber Hold Invoice while keeping the `#s=` salt strictly in the browser URL fragment—never stored on the server. Buyers inspect a signed Ed25519 preview before paying, settle in sub-second UDT with a transparent 1.5% buyer-paid Hosted LSP fee (plus 100% automatic refunds on timeout), and decrypt locally in-browser via WebCrypto with zero escrow custody.

---

## Subtask 2 — Demo Video *(Copy-Paste Ready · External Link Only)*

**Demo Video Link:** https://youtu.be/j9bpLmKGljk  
*(1080p captioned screencast hosted on YouTube — external link only. Full shot list & captions script: [05-demo-video-script-and-shotlist.md](./05-demo-video-script-and-shotlist.md).)*

**Walkthrough Summary (Uncut `< 45s` Core Trade + `2:30` Full Demo):**
1. **Seller Upload & Zero-Retention Attestation:** Dropping a studio archive on `https://kagidrop.duckdns.org/` with no login, showing the additive `1.5%` Hosted LSP fee ledger (`FeeLedger`), RAM-only Ed25519 JCS manifest signing + encryption + `zeroize`, and the shareable `/d/<id>#s=...` delivery link where the `#s=` salt stays strictly in the URL fragment.
2. **Buyer Verifiable Preview & Live 3-Node Fiber Hold Invoice:** Opening the link in a fresh incognito window, verifying the worker's Ed25519 signature and searchable ZIP tree before paying, then clicking **Pay with Demo Buyer Wallet** to execute a real multi-hop `nervos/fiber:0.11.0-rc2` Hold Invoice (`new_invoice` -> `send_payment` across `fnn-buyer -> fnn-lsp -> fnn-seller` with `15,000 ppm` / `1.5%` proportional LSP fee -> `settle_invoice` revealing preimage `K`).
3. **Client-Side WebCrypto Decryption:** Watching the 4-step HTLC progress rail snap live over SSE (`Created -> HTLC Locked -> Settled (Preimage K) -> Decrypted Locally`), deriving the key in-browser with `HKDF-SHA256(K, #s)` + `AES-256-GCM`, and matching `SHA-256` locally—paired with live `kagidrop-api` and `fnn` log overlays.
4. **Live `/dashboard` & Automatic Refund:** Viewing live UDT channel balances and earned `1.5%` LSP fees on `https://kagidrop.duckdns.org/dashboard`, then triggering **Simulate Seller Timeout / Cancel Refund** to lock a real TLC and invoke explicit Fiber `cancel_invoice`, returning `100%` of locked UDT to `fnn-buyer`.

**Mocked / Devnet / Demo-Assisted Steps Explicitly Called Out:**
- **Settlement Chain (`ckb-devnet` / `Fibt`):** Underlying settlement runs on `ckb-devnet` (`nervos/ckb:v0.201.0`) with test xUDT tokens (`FIBER_NETWORK_CURRENCY="Fibt"` enforced fail-closed at startup — never mainnet `Fibb`).
- **Buyer Payment Trigger (Demo-Assisted):** The 1-click **Pay with Demo Buyer Wallet** button dispatches `send_payment` from our hosted `fnn-buyer` node so judges can complete the trade without installing a Fiber wallet or using a faucet. All 3 Fiber nodes, Hold Invoices, fee routing, preimage reveals, cancellations, and browser WebCrypto decryption are **100% live**. Every route displays the persistent **`Live fnn · Private Devnet (fibt)`** disclosure badge (shown compactly as **`Devnet`** on narrow mobile screens) & modal.

---

## Subtask 3 — Hosted Demo & Testing Instructions *(Copy-Paste Ready)*

- **Live Hosted App:** https://kagidrop.duckdns.org/
- **Live 3-Node Fiber LSP Dashboard:** https://kagidrop.duckdns.org/dashboard
- **Source & Docs:** https://github.com/Louzoufie/Kagidrop

### Try It in Under 45 Seconds (4 Steps — Zero Sign-Up, Zero Faucet)

1. **Create or Pick a Drop (`https://kagidrop.duckdns.org/`):** Click one of the pre-seeded **Demo Drop** cards for instant testing, *or* drag-and-drop any PNG, JPEG, WebP, or ZIP file, enter a net UDT payout price (note the additive `1.5%` buyer-paid LSP fee ledger), and click **Create Atomic Drop**.
2. **Inspect as the Buyer (`/d/<id>#s=...`):** Open the generated delivery link in a fresh incognito tab (no account needed). Notice the amber `#s=` fragment (never transmitted to the server), the verified Ed25519 manifest drawer, and the watermarked preview / searchable ZIP tree inspector.
3. **Settle on Live Fiber & Decrypt Locally:** Click **Pay with Demo Buyer Wallet**. Watch the 4-step HTLC rail progress in real time over SSE (`Created -> HTLC Locked -> Settled (Preimage K) -> Decrypted Locally`), confirm the local `SHA-256 (Match)` verification, then click **Download Verified File** to save the decrypted file. You can also expand the **Manual Offline Decrypt** drawer to re-verify `K + #s` locally.
4. **Verify Live 3-Node Liquidity & `100%` Auto-Refund (`https://kagidrop.duckdns.org/dashboard`):** Inspect live `nervos/fiber:0.11.0-rc2` UDT channel balances (`Buyer fnn -> KagiDrop_LSP -> Seller fnn`) and cumulative `1.5%` LSP fees earned. Click **Simulate Seller Timeout / Cancel Refund** on a pending drop to lock a real on-channel TLC, execute Fiber `cancel_invoice`, and verify `100%` UDT returns automatically to `Buyer fnn` (plus `Auto-Refunds Verified` increments).

> **Transparency Note:** Click the **`Live fnn · Private Devnet (fibt)`** badge (compact **`Devnet`** on narrow mobile screens) in the top navigation bar at any time to inspect the exact breakdown of **100% Live** vs. **Devnet** vs. **Demo-Assisted** components.

---

## Subtask 4 — What Works Now and What Comes Next *(Copy-Paste Ready)*

### What Users Can Do Today (100% Live on Production ARM64 VPS)
- **Live 3-Node Nervos Fiber Network:** Three real `nervos/fiber:0.11.0-rc2` containers (`fnn-buyer`, `fnn-lsp`, `fnn-seller`) + `ckb-devnet` (`nervos/ckb:v0.201.0`) executing real multi-hop UDT Hold Invoices (`new_invoice`, `send_payment`, `settle_invoice`, `cancel_invoice`, `list_channels`, and proportional-only `15,000 ppm` / `1.5%` LSP fees via `update_channel`).
- **Zero-Retention RAM Worker & Signed Manifests:** Rust/Axum API (`kagidrop-api`) validates uploads against bombs/polyglots, generates watermarked previews or ZIP directory trees, encrypts in RAM, signs canonical RFC 8785 JCS Ed25519 manifests (`worker_pubkey_ed25519` + `worker_signature`), stores ciphertext only, and scrubs sensitive buffers with `zeroize`.
- **Client-Side WebCrypto & `#s=` Zero-Knowledge Separation:** Browser verifies the Ed25519 manifest client-side, derives the key locally via `HKDF-SHA256(K, #s)`, decrypts `AES-256-GCM`, and checks `SHA-256`—while `#s=` stays strictly in the URL fragment (plus a **Manual Offline Decrypt** drawer).
- **Real-Time Lifecycle, Refunds & LSP Ops:** Live SSE 4-step HTLC rail, pending-only seller cancel & drop recreation, isolated `SettlementWatcher` auto-expiry refund calling explicit `cancel_invoice`, circular auto-rebalancer + `Reset Demo Channels` on `/dashboard`, and `WCAG 2.2 AA` / `375px` mobile polish verified across Chromium, Firefox, and WebKit.
- **Automated Quality Gates:** `118` Rust tests (`0` Clippy `-D warnings`), `87` web unit tests, `56` Playwright multi-browser + `@axe-core/playwright` E2E tests (including `< 45s` `SM-1` real-stack flow and `NFR-8` `50 MB`/`200 MB` WebCrypto benchmarks), and `28` infra policy/script tests.

### What Is Devnet-Scoped, Demo-Assisted, or Incomplete
- **Devnet Settlement Only (`Fibt`):** Runs strictly on `ckb-devnet` (`FIBER_NETWORK_CURRENCY="Fibt"` enforced fail-closed at startup — never mainnet `Fibb`) for zero-faucet judge reliability and compliance with Japan FSA (`PSA`/`FIEA`) and Indonesian OJK `POJK 27/2024` / Bank Indonesia Currency Law cross-border digital-export positioning.
- **Demo-Assisted Buyer Wallet (Mode B):** Uses a 1-click hosted `fnn-buyer` wallet alongside the raw Hold Invoice QR/string. Self-sovereign **Mode A** (external user Fiber wallets) is slated for V2.
- **Trusted RAM Attestation (Pre-ZK):** Preview/manifest attestation is performed by a zero-retention Rust worker signing Ed25519 manifests rather than client-side zero-knowledge proofs.

### Significant Changes & Findings Since Quest 2

**Protocol & Architecture Changes (Verified with Fiber Maintainers & CKB DevRel):**
- **Uniform `nervos/fiber:0.11.0-rc2` Upgrade (Channel V2 + Hosted LSP Track):** Replaced legacy `0.9.0-rc7` Fiber Forge defaults with pinned `nervos/fiber:0.11.0-rc2` multi-arch (`amd64`/`arm64`) images across all 3 nodes.
- **No Expired `payment_hash` Reuse:** Maintainers confirmed `fnn` retains expired invoices and rejects duplicate `payment_hash` reissues; we set `ENABLE_HOLD_INVOICE_REISSUE=false` and built clean fresh-drop recreation UX instead.
- **Explicit `cancel_invoice` Cleanup & Release `MIN_TLC_EXPIRY_DELTA` Alignment:** Because expired Hold Invoices can remain stuck `Received`/`Inflight` for 8+ hours without explicit cancellation, we added active `cancel_invoice` cleanup in `SettlementWatcher` and pre-bind startup recovery, and pinned `final_expiry_delta` safely above the `~160 min` release `MIN_TLC_EXPIRY_DELTA` (avoiding outdated 16h min assumptions).
- **Live ARM64 Shared-Host Production Deployment & Brand Craft:** Added non-destructive shared-host Nginx + ARM64 Compose overlay (`infra/docker-compose.shared-nginx.yml` + `render-nginx-site.mjs`), deployed all 3 live `fnn` nodes + `ckb-devnet` to `https://kagidrop.duckdns.org/`, tightened non-UTF-8 env fail-closed validation, and replaced generic icons with the bespoke **Machined Kagi Seal** logo and favicon.

**External Community & Protocol Feedback Since Quest 2:**
- **Live Demo Review (`Fiber / CKB Telegram Community`, Dec 16, 2026):** An external reviewer testing `https://kagidrop.duckdns.org/` noticed that the `Live fnn · Devnet` badge and `Fiber Forge Devnet` footer appeared alongside `fibt1...` Hold Invoices (emitted because `fnn` uses `chain: testnet` on an isolated private `ckb-devnet` with empty bootnodes), creating ambiguity over whether payments ran on public CKB testnet. **Action taken (shipped in `8de1034` & `337c28a`):** Clarified `Private CKB Devnet (fibt)` across all 5 surfaces (`LiveDevnetBadge`, `LiveDevnetMatrixModal`, `/` footer, `/dashboard` & `TopologyStrip`, and a new `InvoiceNetworkNote` on active and closed `HoldInvoiceCard` states stating *"Invoices use `fibt` format on an isolated private CKB devnet (not public testnet or mainnet `Fibb`)"*), aligned E2E/unit fixtures (`fibt1...`), and added WCAG 2.2 SC 2.5.3 label-in-name + mobile `<dialog>` overflow tests.
- **Mobile Live-Demo Review (Swap, Phone-Size Screen, Dec 17, 2026):** Testing `Hero_Sculpt` on a phone-size screen went from `Created` to `Decrypted` in ~5 seconds with `SHA-256` match, and `/` auto-reseeded a fresh drop for the next tester. Two UX issues were flagged: (1) **Copy Hold Invoice** and *"Paid from an external Fiber wallet"* alongside the private-devnet note left ambiguity over whether external public wallets could pay, and (2) the browser started downloading the file automatically before tapping **Download Verified File**. **Action taken:** Kept QR and **Copy Hold Invoice** for live invoice inspection while updating `InvoiceNetworkNote` (active and closed `HoldInvoiceCard` states) to state explicitly that public external wallets cannot pay this hosted devnet invoice and to use **Pay with Demo Buyer Wallet**, revised `ManualOfflineDecryptDrawer` subtitle/success copy to describe local recovery/re-verification (or self-hosted settlement), updated the `Vault Unlocked` banner copy, and removed automatic `triggerVerifiedDownload` calls from both auto-decrypt and manual offline decrypt so files save strictly when tapping **Download Verified File**, backed by Playwright regression assertions.
- **Additional Community Architecture Feedback (Dec 17, 2026):** A community reviewer validated the core cryptographic binding: *"tying the decrypt key to the hold invoice is a really neat design"*.
- **Fiber Maintainers, Testnet Operators & CKB DevRel Feedback (Telegram, Dec 6 & Dec 8, 2026):** Confirmed `v0.11.0-rc1/rc2` Hosted LSP Hold Invoice trampoline-hint behavior (`v0.11+` payers, no MPP yet), confirmed `fnn` rejects duplicate `payment_hash` reissues after expiry, and warned that expired Hold Invoices do not self-clean (`Received`/`Inflight` stuck 8+ hours). **Action taken:** Disabled expired hash reuse (`ENABLE_HOLD_INVOICE_REISSUE=false`) in favor of clean fresh-drop recreation UX, added active `cancel_invoice` cleanup in `SettlementWatcher` and pre-bind startup recovery, and aligned `final_expiry_delta` safely above the `~160 min` release `MIN_TLC_EXPIRY_DELTA`.
- **Scope Disclosure on Broader Usability Testing:** External live feedback prior to submission came from multiple community reviewers (Fiber/CKB Telegram live-demo testers, community architecture reviewers, and Fiber maintainers / CKB DevRel), alongside automated cross-browser Playwright/Axe desktop and `375px` mobile suites. Unguided usability sessions with 25–60 non-crypto creative studios (using the 10-minute script in the Appendix) remain queued as our immediate post-hackathon validation step.

### What Comes Next (Build, Improve, Validate)
- **Build:**
  - **Mode A Self-Sovereign Hosted LSP** leveraging `v0.11+` trampoline-hinted Hold Invoices so external Fiber wallets can pay and receive without hosted demo wallets.
  - **Fiber CCH Integration** enabling Bitcoin Lightning buyers to settle Fiber stablecoin UDT Hold Invoices cross-network.
  - **RISC-V / CKB-VM ZK Attestation Proofs** replacing trusted RAM preview generation with verifiable client-side proofs of encryption/preview integrity.
- **Improve:**
  - Automated cross-border export PDF invoices (NPWP / client VAT / export memo fields) and transparent off-ramp guidance via OJK-licensed exchanges for Southeast Asian agencies.
  - Native macOS & iOS Safari hardware telemetry pass (`#s=` retention across Blob downloads and mobile WebCrypto memory profiling).
- **Validate:**
  - Live usability and repeat-usage pilot with **25–60 creative export studios** (Bali, Jakarta, Bandung) to test `1.5%` pay-as-you-go pricing vs. `$19/mo` Pro tier, repeat drop retention (`3–8/mo` target), and organic viral CAC (`< $15` target) driven by the `/d/[id]` delivery footer.

---

## Appendix — 10-Minute User Testing Script (5 Questions for 3–5 Real Testers)

Run this unguided session with 3–5 real people (freelancers, designers, or developers) on `https://kagidrop.duckdns.org/`. Share the link and **do not explain how it works first**. Record exact quotes/hesitations, then fill the 3 `Finding` bullets in Subtask 4 above.

1. **5-Second First Impression (`/`):**  
   *EN:* "Without clicking yet, what do you think this site does, who is it for, and would you trust it with a paid client file?"  
   *FR:* « Sans cliquer encore, qu'est-ce que ce site fait selon toi, pour qui, et lui ferais-tu confiance pour un fichier client payant ? »  
   *(Watch for: Do they grasp "WeTransfer + instant escrow" and notice `Live fnn · Private Devnet (fibt)`?)*
2. **Unguided Seller Upload (`/` -> `FeeLedger` -> `#s=` Link):**  
   *EN:* "Try sending a small image or ZIP for `150` UDT. Before copying the link, who pays the `1.5%` fee and what happens if you strip everything after `#s=`?"  
   *FR:* « Essaie d'envoyer une petite image ou un ZIP à `150` UDT. Avant de copier le lien, qui paie les `1.5%` et que se passe-t-il si on enlève `#s=` ? »  
   *(Watch for: Confusion on additive pricing or the amber `#s=` fragment warning.)*
3. **Buyer Incognito Inspection (`/d/<id>#s=...`):**  
   *EN:* "Open the link in a private window like a client receiving it. Would you feel safe paying now? What makes you trust or doubt the preview?"  
   *FR:* « Ouvre le lien en navigation privée comme un client. Paierais-tu maintenant ? Qu'est-ce qui te rassure ou te fait douter sur l'aperçu ? »  
   *(Watch for: Whether they notice/expand the Ed25519 manifest drawer or ZIP search.)*
4. **1-Click Payment & Local Decryption (`Pay with Demo Buyer Wallet`):**  
   *EN:* "Go ahead and pay, then tell me what just happened between clicking Pay and receiving the file."  
   *FR:* « Vas-y, clique sur payer, puis explique-moi ce qu'il vient de se passer entre le clic et la réception du fichier. »  
   *(Watch for: Clarity of the 4-step HTLC rail and local decryption confirmation.)*
5. **Trust, Dashboard & Timeout Refund (`/dashboard`):**  
   *EN:* "Open `/dashboard` and try *Simulate Seller Timeout / Cancel Refund*. After testing, what do you think is real on Fiber vs. simulated for the demo?"  
   *FR:* « Ouvre `/dashboard` et essaie *Simulate Seller Timeout / Cancel Refund*. Après ce test, qu'est-ce qui est réel sur Fiber vs simulé pour la démo ? »  
   *(Watch for: Whether transparency feels credible and what single improvement they'd want first.)*
