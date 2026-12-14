# KagiDrop — 1080p Captioned Demo Video Script & Shot List (CKBoost Deliverable #5)

> **Target Runtime:** `2:30` (`2:00–2:45 min` hard window) · **Resolution:** `1920x1080` (`1080p`, 30/60 fps) · **Captions:** Burned-in English SRT + clean narration  
> **Primary Target URL:** `https://kagidrop.duckdns.org/` (live 3-node `nervos/fiber:0.11.0-rc2` Fiber Forge trio behind HTTPS reverse proxy)  
> **Pacing Anchor (`SM-1`):** Core Judge trade (`UJ-2` + `UJ-4`) shown uncut in `< 45 seconds`.

---

## Pre-Recording Operator Checklist

1. Confirm live VPS health (`https://kagidrop.duckdns.org/` and `https://kagidrop.duckdns.org/dashboard` show all 3 `fnn` nodes `Online`, `Fibt` currency, and `DemoDropCards` populated).
2. Prepare two test files locally on desktop:
   - `bali-brand-kit.zip` (~15 MB creative studio ZIP archive with clean directory structure)
   - `archviz-render.png` (HD illustration for optional visual cut or pre-seeded demo drop)
3. Open a clean terminal split on monitor 2 (or picture-in-picture overlay for Scene 4) tailing live `fnn` & `kagidrop-api` logs:
   ```bash
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.fiber.yml logs -f --tail=40 fnn-buyer fnn-lsp fnn-seller
   docker compose --env-file /opt/kagidrop/.env -f infra/docker-compose.yml logs -f --tail=40 kagidrop-api
   ```
4. Set browser zoom to `100%` (`1920x1080` window, dark system chrome, clean bookmarks bar hidden) and enable OBS noise suppression + lossless MKV recording.

---

## Timed 5-Scene Shot List & Narration Script

### Scene 1 — Problem Hook & Architecture (`0:00 – 0:25`, 25s)

| Time | Visual / Camera / Overlay | Spoken Narration & On-Screen Captions |
| :--- | :--- | :--- |
| **0:00 – 0:12** | Split-screen title card (Studio Graphite `#141415` + Kagi Brass `#E2A83B`): **Left:** Marketplaces (`10%–20%` fee, `7–14 day` hold) · **Right:** Off-platform WeTransfer (`ghosted or blind payment`). | "Cross-border freelancers lose 10 to 20 percent on marketplaces and wait weeks for payouts—or risk getting ghosted off-platform. **KagiDrop** turns any digital file into instant, non-custodial escrow on **Nervos Fiber**." |
| **0:12 – 0:25** | Crisp animated architecture overlay (`Browser WebCrypto` ↔ `Zero-Retention Rust Worker` ↔ `Buyer fnn -> KagiDrop_LSP -> Seller fnn` + `#s` fragment callout). | "Instead of custodial escrow, KagiDrop binds a file's AES-256-GCM key directly to a SHA-256 **Fiber Hold Invoice**, while keeping the `#s` decryption salt strictly in the browser URL fragment—never stored on the server." |

---

### Scene 2 — Live Seller Studio Upload & Ed25519 Attestation (`0:25 – 0:58`, 33s)

| Time | Visual / Camera / Overlay | Spoken Narration & On-Screen Captions |
| :--- | :--- | :--- |
| **0:25 – 0:40** | Live screen recording on `https://kagidrop.duckdns.org/`: cursor clicks `Live fnn · Devnet` badge briefly to show the **Live vs. Devnet Component Disclosure** modal, closes it, then drags `bali-brand-kit.zip` into the `Dropzone`. | "Here is our live Seller Studio running against 3 real `nervos/fiber:0.11.0-rc2` nodes on devnet. I drop a studio ZIP archive—no login, no account." |
| **0:40 – 0:50** | Enter `150` in `Net payout price (UDT)`. Zoom callout on `FeeLedger`: `150.00 UDT` Seller net + `+ 2.25 UDT` additive `1.5%` LSP fee = `152.25 UDT` Buyer total. Click **Create Atomic Drop**. | "I set a 150 UDT payout. Our additive fee ledger shows the 1.5% Hosted LSP routing fee paid by the buyer. In RAM, our Rust worker inspects the ZIP, generates a signed Ed25519 manifest, encrypts with `HKDF(K, #s)`, issues a Hold Invoice, and zeroizes memory." |
| **0:50 – 0:58** | `SellerConfirmation` view appears (`Pending`). Highlight `ZeroKnowledgeBanner` and the amber `#s=...` suffix in `DeliveryLinkBox`. Click **Copy Delivery Link**. | "Notice the amber `#s=` fragment at the end of the shareable link. That salt never touches our backend or SQLite database." |

---

### Scene 3 — Buyer Inspection, 1-Click Fiber Hold Invoice & WebCrypto Decrypt (`0:58 – 1:42`, 44s — Live `< 45s` `SM-1` Uncut Flow)

| Time | Visual / Camera / Overlay | Spoken Narration & On-Screen Captions |
| :--- | :--- | :--- |
| **0:58 – 1:14** | Open the copied `/d/<id>#s=...` URL in a fresh incognito Buyer browser window. Show pinned `HtlcProgressRail`, 3 verified `TrustBadgesRow` pills, and filter `ZipTreeInspector` by path. Briefly expand `ManifestDrawer` to show raw RFC 8785 JCS + `worker_signature`, then collapse. | "Opening the link as the buyer requires zero sign-up. My browser verifies the worker's Ed25519 signature client-side, lets me search every file and SHA-256 inside the archive before paying, and displays the Fiber Hold Invoice." |
| **1:14 – 1:28** | Click **Pay with Demo Buyer Wallet**. Show live `HtlcProgressRail` snapping from `1. Created` → `2. HTLC Locked` → `3. Settled (Preimage K)` → `4. Decrypted Locally` via real SSE, `DecryptedText` SHA-256 reveal, `Vault Unlocked · Decrypted locally` vignette (`Vault Unlocked · SHA-256 Verified` banner), and instant browser file download. | "One click pays the Hold Invoice from our hosted Buyer `fnn` node across KagiDrop LSP to Seller. Settling atomically reveals preimage `K` over SSE. Within a second, browser `SubtleCrypto` derives the key with `K + #s`, decrypts locally, and matches `SHA-256`." |
| **1:28 – 1:42** | Quick inset clip (picture-in-picture) of `kagidrop-api` & `fnn` terminal log lines showing `"settled Received Hold Invoice within SLA"` / `"committed drop lifecycle transition"` (`RUST_LOG=info`, redacted secrets) + `fnn-cli get_invoice` `Received` → `Paid`, plus `ViralFooter` at bottom of Buyer page. | "Because `#s` never leaves the URL fragment, even the routing LSP cannot decrypt the stored ciphertext. And every delivery footer invites the buyer to send their next drop in 30 seconds." |

---

### Scene 4 — Live 3-Node LSP `/dashboard`, Real `Fiber` Logs & `cancel_invoice` Auto-Refund (`1:42 – 2:12`, 30s)

| Time | Visual / Camera / Overlay | Spoken Narration & On-Screen Captions |
| :--- | :--- | :--- |
| **1:42 – 1:54** | Navigate to `/dashboard`. Highlight `TopologyStrip` (`Buyer fnn` → `KagiDrop_LSP fnn` → `Seller fnn`), channel UDT liquidity bars with `25%` rebalance threshold tick, and `KpiStatCard` showing incremented `Cumulative 1.5% LSP Fees Earned` (`2.25 UDT`) and `Settled Atomic Drops`. | "On the live LSP Operations Dashboard, you see real UDT channel balances across all three Fiber nodes, cumulative 1.5% LSP fees earned, and our circular auto-rebalancer keeping judge liquidity healthy." |
| **1:54 – 2:12** | In `DropsTelemetryTable` on a pre-seeded `Pending` demo drop, click **Simulate Seller Timeout / Cancel Refund**. Overlay `kagidrop-api` log (`"demo-timeout completed refund lifecycle transition"`) + `fnn` / `fnn-cli get_invoice` (`Received` TLC locked → explicit `cancel_invoice` → `Cancelled`), while dashboard KPI `Auto-Refunds Verified` increments and `100%` of locked UDT returns to `Buyer fnn`. | "What if a seller goes offline? Clicking *Simulate Seller Timeout* locks a real TLC on-channel, then invokes Fiber `cancel_invoice`—returning 100% of locked UDT back to the buyer automatically with zero manual dispute." |

---

### Scene 5 — Transparency, Business Model & Compliance Closing (`2:12 – 2:30`, 18s)

| Time | Visual / Camera / Overlay | Spoken Narration & On-Screen Captions |
| :--- | :--- | :--- |
| **2:12 – 2:30** | Clean Studio Graphite summary slide: **Live vs. Devnet Matrix** · **Real-Yield Economics** (`1.5%` Hosted LSP + `$19/mo` Pro, no extraneous token) · **Compliance (`NFR-10`):** `Fibt` devnet-only & OJK/BI cross-border digital exports · **V2 Roadmap:** Mode A Hosted LSP (`v0.11+` trampoline routing), Fiber CCH (BTC Lightning), and RISC-V / CKB-VM ZK proofs. | "Everything ran live across 3 real `fnn` nodes on devnet, with no extraneous token and strict cross-border export compliance. Next up: self-sovereign Mode A Hosted LSP, Bitcoin Lightning via Fiber CCH, and RISC-V ZK proofs on CKB-VM. Try it now at `kagidrop.duckdns.org`." |

---

## Captions & Export Specifications

- Export `kagidrop-ckboost-demo-1080p.mp4` (`H.264`, `AAC 48 kHz`, `-14 LUFS` normalized voiceover).
- Export companion `kagidrop-ckboost-demo-en.srt` captions matching the exact spoken script above (explicitly spell out `fnn`, `HTLC/TLC`, `SHA-256`, `WebCrypto`, `Fibt` devnet, `OJK POJK 27/2024`).
- Keep raw unedited screen captures + `fnn` log clips backed up until Dec 18 UTC jury evaluation completes.
