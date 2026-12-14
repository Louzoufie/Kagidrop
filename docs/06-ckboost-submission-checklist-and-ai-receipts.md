# KagiDrop — CKBoost Final Submission Checklist, Jury Matrix & AI Receipts (Deliverable #8)

> **Track:** *Show Me the Use Case: Fiber Network Product Hackathon* (Nervos CKB / CKBoost)  
> **Hard Submission Deadline:** **Dec 18, 2026 (23:59 UTC)**  
> **Builder Profile:** Solo Builder (`Louzoufie` — Rust/Axum, TypeScript/Next.js, WebCrypto, Fiber Ops)  
> **Compliance & Safety Baseline (`NFR-10`):** Mode B (`1-click Demo Buyer Wallet`) enforces `FIBER_NETWORK_CURRENCY="Fibt"` devnet-only boot guardrails in `apps/api` and surfaces persistent **Live fnn · Devnet** honesty disclosure (`LiveDevnetBadge` + `LiveDevnetMatrixModal`).

---

## 1. CKBoost 8-Deliverable Submission Checklist

| # | CKBoost Deliverable | Primary Evidence in Repo | Status | Final Pre-Submission Action |
| :--- | :--- | :--- | :--- | :--- |
| **1** | **Project Summary** | [README.md](../README.md), [01-product-brief-gtm.md](./01-product-brief-gtm.md) §1 | Ready | Paste final polished abstract + repo URL into CKBoost portal form on Dec 17. |
| **2** | **Target Audience, Market, PMF & Acquisition** | [01-product-brief-gtm.md](./01-product-brief-gtm.md) §§4–7, [03-mentor-session-prep.md](./03-mentor-session-prep.md) | Ready | Confirm BRI Ventures / MDI Ventures mentor log entries before lock. |
| **3** | **Team Information** | Solo Builder (`Louzoufie`), [01-product-brief-gtm.md](./01-product-brief-gtm.md) §6.4 | Ready | Enter GitHub, X/Discord handle, and solo-builder + post-grant hire plan on CKBoost form. |
| **4** | **Hosted Product Interface** | [infra/docker-compose.yml](../infra/docker-compose.yml), [infra/docker-compose.fiber.yml](../infra/docker-compose.fiber.yml), [infra/Caddyfile](../infra/Caddyfile), [02-fiber-architecture-spec.md](./02-fiber-architecture-spec.md) §5 | Live Deployed · Final Gate Pending | Live on `https://kagidrop.duckdns.org/` with 3 real `nervos/fiber:0.11.0-rc2` nodes; confirm funded channels and run `day1-rpc-gate.sh` + `stress-15-drops.sh`. |
| **5** | **Video Demonstration (2–3 min, 1080p captioned)** | [05-demo-video-script-and-shotlist.md](./05-demo-video-script-and-shotlist.md), [04-14-day-build-plan.md](./04-14-day-build-plan.md) §3 | Script Ready · Capture Pending | Record `2:30` `1920x1080` screencast on live `https://kagidrop.duckdns.org/` with English `.srt` captions and terminal `fnn` log overlay. |
| **6** | **Technical Breakdown (Live vs. Simulated)** | [README.md](../README.md), [02-fiber-architecture-spec.md](./02-fiber-architecture-spec.md) §5, [live-devnet-modal.tsx](../apps/web/src/components/shell/live-devnet-modal.tsx) | Ready | Mirror the exact 3-node Live / Devnet / Demo-Assisted honesty matrix verbatim in CKBoost submission fields. |
| **7** | **Future Roadmap & GTM** | [01-product-brief-gtm.md](./01-product-brief-gtm.md) §§3.2, 4.4, 6, [02-fiber-architecture-spec.md](./02-fiber-architecture-spec.md) §6 | Ready | Highlight Mode A Hosted LSP (`v0.11+` trampoline routing), Fiber CCH (Bitcoin Lightning), and CKB-VM / RISC-V ZK roadmap. |
| **8** | **AI Tooling Allowance Claim (`<= $20.00`)** | §3 below | Template Ready · PDFs Pending | Export official Dec 4–18 UTC receipts totaling `<= $20.00` USD and attach in CKBoost submission packet. |

---

## 2. Eight-Criterion Jury Readiness & Evidence Matrix

| Jury Evaluation Dimension | How KagiDrop Demonstrates Excellence | Verified Code & Spec Evidence |
| :--- | :--- | :--- |
| **1. "Only Possible on Fiber" Architecture** | Sub-second SHA-256 Hold Invoice (`new_invoice` -> `SendPayment` Inflight/Held -> `settle_invoice`) binds file AES-256-GCM key derivation `HKDF-SHA256(K, #s)` to native stablecoin UDT atomic settlement—zero escrow custody. | [fnn_rpc.rs](../apps/api/src/adapters/fnn_rpc.rs), [crypto.rs](../apps/api/src/domain/crypto.rs), [webcrypto.ts](../apps/web/src/lib/webcrypto.ts), [02-fiber-architecture-spec.md](./02-fiber-architecture-spec.md) |
| **2. Zero-Knowledge & Zero-Retention Security** | HKDF salt `#s` stays strictly in URL fragment (`#s=...`, verified zero network leak); Rust worker calls `zeroize`, signs canonical RFC 8785 JCS Ed25519 manifest (`worker_pubkey_ed25519` + `worker_signature`), uploads ciphertext only to R2, and rejects bombs/polyglots. | [attest.rs](../apps/api/src/domain/attest.rs), [manifest.ts](../apps/web/src/lib/manifest.ts), [proxy.ts](../apps/web/src/proxy.ts), [verify-ssr-csp.mjs](../apps/web/scripts/verify-ssr-csp.mjs) |
| **3. Sub-45s Judge Demo Flow (`SM-1`)** | Uncut Seller upload -> signed manifest -> 1-click Demo Pay -> SSE `Settled` + preimage `K` -> client-side `SubtleCrypto` decrypt + SHA-256 verify -> `/dashboard` `1.5%` LSP fee telemetry verified well under `< 45s` against real `kagidrop-api` + mock Fiber trio + `kagidrop-web` standalone. | [judge-flow-real-stack.spec.ts](../apps/web/e2e/judge-flow-real-stack.spec.ts), [real-stack-harness.ts](../apps/web/e2e/helpers/real-stack-harness.ts) |
| **4. Channel Fault Tolerance & `100%` Auto-Refund (`SM-2` / `SM-3`)** | Single-channel `nervos/fiber:0.11.0-rc2` `AutoRebalancer`, deadline `SettlementWatcher` invoking explicit `cancel_invoice`, one-click `/dashboard` `Simulate Seller Timeout / Cancel Refund`, and `Reset Demo Channels` operational safeguards. | [stress-15-drops.mjs](../infra/scripts/stress-15-drops.mjs), [dashboard.spec.ts](../apps/web/e2e/dashboard.spec.ts) |
| **5. Browser WebCrypto Performance (`NFR-8`)** | Cross-browser `SubtleCrypto` HKDF-SHA256 + AES-256-GCM decrypt + SHA-256 verification benchmarked cleanly well below `5,000 ms` (`50 MB`) and `15,000 ms` (`200 MB`) limits across Chromium, Firefox, and WebKit. | [webcrypto-benchmark.spec.ts](../apps/web/e2e/webcrypto-benchmark.spec.ts), [webcrypto.ts](../apps/web/src/lib/webcrypto.ts) |
| **6. Craft, Accessibility (`WCAG 2.2 AA`) & Mobile UX** | Theme B (`Studio Graphite + Kagi Brass`) tokens, zero-CLS layouts, `@axe-core/playwright` zero-violation sweeps (`wcag2a/aa/21a/21aa/22aa`), `>= 44x44px` mobile hit targets with `>= 8px` spacing and zero `375px` horizontal overflow, and `prefers-reduced-motion` support. | [a11y-mobile-polish.spec.ts](../apps/web/e2e/a11y-mobile-polish.spec.ts), [global-shell.spec.ts](../apps/web/e2e/global-shell.spec.ts), [DESIGN.md](../_bmad-output/planning-artifacts/ux-designs/ux-Kagidrop-2026-11-28/DESIGN.md) |
| **7. Business Viability, Compliance & Investor Readiness** | Grounded `TAM/SAM/SOM` (`$7.3B–$8.9B` / `$3B–$6B` / `$10.2M` M12 GMV), `< $15` target CAC with viral `/d/[id]` footer, `3–8/mo` studio retention, no extraneous token, Mode A Hosted LSP + CCH + ZK roadmap, and strict Japan FSA + Indonesian `POJK 27/2024` / BI Currency Law framing (`NFR-10`). | [01-product-brief-gtm.md](./01-product-brief-gtm.md) §§4–6, [03-mentor-session-prep.md](./03-mentor-session-prep.md) |
| **8. Honesty & Reproducibility** | Live/Devnet disclosure badge & modal across every route; deterministic `infra/` scripts pinning exact image digests (`nervos/fiber:0.11.0-rc2`, `caddy:2.11.9-alpine`, `nervos/ckb:v0.201.0`, `rust:1.100.1-bookworm`, `node:22-bookworm-slim`) and `5,680 MiB` VPS memory cap. | [verify-infra.mjs](../infra/scripts/verify-infra.mjs), [infra/README.md](../infra/README.md), [live-devnet-modal.tsx](../apps/web/src/components/shell/live-devnet-modal.tsx) |

---

## 3. AI Tooling Allowance Receipt Register (`<= $20.00` Dec 4–18 UTC Window — Deliverable #8)

> **Eligibility Rules:** Only AI tool, IDE subscription, or API token charges incurred strictly between **2026-12-04 00:00 UTC** and **2026-12-18 23:59 UTC** for building KagiDrop are claimable, up to a strict **$20.00 USD** ceiling. Pre-Dec-4 ideation/spec sessions and post-Dec-18 charges are **excluded**.

| Line | Invoice Date (UTC) | Vendor / Service | Receipt / Invoice ID | Amount (USD) | Eligible Build Scope (Dec 4–18) | Receipt File / Proof Status |
| :---: | :--- | :--- | :--- | :---: | :--- | :--- |
| `1` | `2026-12-__` *(Dec 4–18 UTC)* | *[Vendor — e.g. AI IDE / LLM API]* | `[INV-____]` | `$__.__` | Epics 1–5 Rust/Next.js dev, test & audit assistance | `[ ]` Attach PDF/PNG receipt |
| `2` | `2026-12-__` *(Dec 4–18 UTC)* | *[Optional secondary AI API invoice]* | `[INV-____]` | `$__.__` | Regression & documentation synthesis within cap | `[ ]` Optional / `$0.00` |
| — | **Total Claimed** | — | **Cap `<= $20.00 USD`** | **`$__.__ <= $20.00`** | **Strictly Dec 4–18, 2026 UTC build window** | **`[ ]` Verify sum prior to upload** |

### Pre-Submission Receipt Hygiene Checklist
- [ ] Confirm every claimed invoice timestamp falls between `2026-12-04T00:00:00Z` and `2026-12-18T23:59:59Z`.
- [ ] Redact personal card digits while leaving vendor name, billing date, line-item description, and USD total legible.
- [ ] Confirm combined receipt total does not exceed `$20.00 USD` (even if total API spend exceeded `$20`, claim at most `$20.00`).
- [ ] Exclude any VPS hosting, domain registration, or R2 fees from Deliverable #8 (infrastructure costs stay separate from AI tooling allowance).

---

## 4. Verification Status Split: Local Windows Gates vs. Manual Pre-Dec-18 UTC Remaining

### 4.1 Executed & Verified Locally on Windows

| Verification Layer | Command | Coverage & Verified Scope |
| :--- | :--- | :--- |
| **Web Typecheck & Unit Suite** | `npm --prefix apps/web run typecheck` ; `npm --prefix apps/web test` | Zero TypeScript errors; `87/87` Node unit tests passing across CSP/proxy, pricing, file validation, canonical `#s`, JCS Ed25519 manifest signing, ZIP filtering (`< 100 ms` on `5,000` entries), SSE state/reconcile/bfcache lifecycle, WebCrypto golden vectors, and telemetry math. |
| **Standalone Build & SSR/CSP Probe** | `npm --prefix apps/web run build` ; start `npm --prefix apps/web run start` (in background/second terminal) ; `VERIFY_BASE_URL=http://127.0.0.1:3000 npm --prefix apps/web run verify:csp` | Verifies strict CSP nonces (`default-src 'self'`, zero `'unsafe-inline'` scripts, `frame-ancestors 'none'`), security headers, Seller SSR anti-flash landmarks without `#s` or Cut #3 leakage, Buyer vault loading SSR markers, and Worker Ed25519 pubkey parity. |
| **Cross-Browser Playwright E2E Matrix** | `npm --prefix apps/web run test:e2e` | `56`-test matrix across `chromium-desktop` (`1440x900`), `chromium-mobile` (`Pixel 5`, `375x812`, touch), `firefox-desktop` (`1440x900`), and `webkit-desktop` (`Desktop Safari`, `1440x900`): `52` executed + `4` desktop-only checks (`1280x720` fold/hover, desktop `NFR-8` `50 MB`/`200 MB`, desktop `SM-1` real-stack) explicitly gated from `chromium-mobile`. Includes `@axe-core/playwright` (`wcag2a/2aa/21a/21aa/22aa`, all impact levels), `375px` touch target (`>= 44x44px`, `>= 8px` gap, `0` horizontal overflow), bottom-to-top sticky focus, `prefers-reduced-motion`, `NFR-8` (`50 MB < 5s`, `200 MB < 15s` + SHA-256 & byte-size check), and `< 45s` `SM-1` full real-stack Judge flow (`kagidrop-api` + localhost mock Fiber JSON-RPC trio + `kagidrop-web` standalone). |
| **Infra Policy & Script Suite** | `node --test infra/scripts/verify-infra.test.mjs infra/scripts/day1-rpc-gate.test.mjs infra/scripts/stress-15-drops.test.mjs` | `28/28` passing tests: enforces `.dockerignore` LF + required patterns, exact image digests (`nervos/fiber:0.11.0-rc2`, `nervos/ckb:v0.201.0`, Caddy/Rust/Node), `5,680 MiB` total VPS RAM envelope, `init-fiber-devnet.sh` YAML generation, Day-1 RPC multi-hop invoice smoke logic, and `15/15` + `auto_refund` stress gate logic (`MockFiberLspRpcServer`). |
| **Rust API Tests & Strict Lint** | `cargo test --manifest-path apps/api/Cargo.toml -j 2` ; `cargo clippy --manifest-path apps/api/Cargo.toml --all-targets -j 2 -- -D warnings` | `118 passed, 0 failed, 1 #[ignore]` live-Docker test and zero clippy warnings (`-D warnings`), covering full unit + integration suites across `kagidrop-api` (`config.rs`, `crypto.rs`, `attest.rs`, `fnn_rpc.rs`, `NFR-10` `Fibt` boot guard, SQLite atomic drop ledger, Hold Invoice/SSE lifecycle, and `50 MB` Cut #3 enforcement). |

> **Important Cross-Browser Caveat (Windows Host):** `webkit-desktop` in Playwright executes Playwright's Windows WebKit build (`webkit-2388`), NOT native macOS Safari (`Secure Enclave` / Metal compositor) or iOS Safari (`iOS 17/18 WKWebView` touch/file-download sandbox). Native Apple WebKit hardware validation remains required prior to final submission lock.

---

### 4.2 Manual Pre-Dec-18 UTC Remaining Actions

1. **Real macOS & iOS Safari Hardware Pass (Apple Silicon / iPhone)**
   - Validate `https://kagidrop.duckdns.org/` end-to-end on real macOS Safari and iOS Safari (`#s=` fragment retention across `a[download]` Blob download, `SubtleCrypto` `50 MB` memory stability on iOS, `375px` touch ergonomics, and SSE `Settled` wake/reconnect behavior).
2. **Live Linux / Docker VPS Deployment & Hosted `Fiber Forge` Verification (cf. open `epic-1-retro-item-5`)**
   - Provision clean Linux VPS (`>= 8 GB RAM`, Ubuntu/Debian) via `infra/scripts/provision-vps.sh`.
   - Start `ckb-devnet` (`nervos/ckb:v0.201.0`), deploy test `xUDT` contracts and populate `/opt/kagidrop/.env`, seed `/fiber/config.yml` + `/fiber/ckb/key` via `infra/scripts/init-fiber-devnet.sh`, boot `fiber-forge.service` (3 `nervos/fiber:0.11.0-rc2` nodes), and fund node CKB + `xUDT` wallets (`infra/README.md` §4).
   - Run `bootstrap-fiber-trio.sh`, `day1-rpc-gate.sh`, and `stress-15-drops.sh` inside `docker run --rm --network kagidrop_net --env-file /opt/kagidrop/.env ... node:22-alpine` alongside `kagidrop-api` + `kagidrop-web` + `caddy:2.11.9-alpine` at `https://kagidrop.duckdns.org/` and `verify-r2-cors.mjs` against real Cloudflare R2 bucket CORS headers.
3. **1080p Captioned Demo Video Recording & Upload (`Deliverable #5`)**
   - Capture uncut `2:30` `1920x1080` screencast against live `https://kagidrop.duckdns.org/` following [05-demo-video-script-and-shotlist.md](./05-demo-video-script-and-shotlist.md), bundle `kagidrop-ckboost-demo-en.srt`, and verify audio loudness (`-14 LUFS`).
4. **AI Tooling Receipts & Final CKBoost Portal Lock (`Deliverable #8`)**
   - Fill §3 receipt table with real Dec 4–18 UTC invoice IDs/amounts (`<= $20.00`), attach official receipt PDFs/PNGs, complete CKBoost submission fields, and run one final live smoke trade from clean incognito before Dec 18, 2026 23:59 UTC.
