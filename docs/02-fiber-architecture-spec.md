# KagiDrop — Fiber Network Technical Architecture Specification

> **Hackathon Track**: *Show Me the Use Case: Fiber Network Product Hackathon* (Nervos CKB / CKBoost)  
> **Build Status**: Pre-Build Spec Reconciled Against Epics 1–5 Implementation (`apps/api`, `apps/web`, `infra/`)  
> **Primary Reference**: `nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec` (`rc1`/`rc2` Channel V2-only + Hosted LSP track) · **Infra Trio (`AD-2`)**: `infra/docker-compose.fiber.yml` (`nervos/ckb:v0.201.0` + 3 `fnn` containers)

---

## 1. Architectural Overview & System Components

KagiDrop separates **financial trust** (100% non-custodial Fiber Network HTLC/TLC) from **content verification** (ephemeral Zero-Retention RAM attestation in MVP; client-side ZK proof on CKB-VM in V2).

```
+-----------------------------------------------------------------------------------+
|                                CLIENT BROWSERS                                    |
|  Seller UI (Next.js App Router)          Buyer UI (Next.js + WebCrypto API)       |
|  - Drag & drop (HD Image / ZIP)          - Inspects watermarked preview / ZIP tree|
|  - Sets UDT price & triggers drop        - 1-click Pay (Demo Wallet / Fiber Inv.) |
|  - Monitors live drop & fee status       - SSE/WS receives preimage K             |
|                                          - Derives K_aes = HKDF(K, #s) locally    |
|                                          - Decrypts R2 blob via AES-256-GCM       |
+-------------------+---------------------------------------+-----------------------+
                    | HTTPS (File upload / Attestation)     | HTTPS + SSE (no #s sent)
                    v                                       v
+-----------------------------------------------------------------------------------+
|                        KAGIDROP BACKEND (Rust / Axum)                             |
|  1. Zero-Retention Attestation Worker                                             |
|     - RAM-only inspection (`image` watermark / `zip` tree + entry SHA-256)        |
|     - Generates random 32B `K` + generates `payment_hash = SHA256(K)`             |
|     - Encrypts payload with `K_aes = HKDF(K, s)` -> uploads ciphertext to R2      |
|     - Signs Attestation Manifest (Ed25519) -> calls `zeroize` on plaintext & `K`  |
|  2. Fiber Orchestrator (`FnnRpcClient`)                                           |
|     - Hold Invoices (`new_invoice`, `get_invoice`, `settle_invoice`, `cancel_inv`)|
|     - Routing fee telemetry (`list_channels`, `get_payment`) & auto-rebalance     |
+--------+-----------------------------------+--------------------------------------+
         | S3 API (Ciphertext + Preview)     | JSON-RPC (Local / Private Network)
         v                                   v
+-----------------------------+    +-----------------------------------------------------+
| Cloudflare R2 / Local Disk  |    | FIBER NETWORK LAYER (3-Node Docker Compose Trio)    |
| - Ciphertext blobs          |    |  [Buyer fnn] ---> [KagiDrop LSP fnn] ---> [Seller]  |
|   (TTL 7-30d, $0 egress R2) |    |       (1.5% / 15,000 ppm LSP Route Hint Channel)    |
| - Watermarked previews      |    |  Backed by local CKB Devnet + UDT Channel Liquidity |
+-----------------------------+    +-----------------------------------------------------+
```

### Stack Summary
- **Frontend**: Next.js (App Router, TypeScript, Tailwind CSS) + native browser **WebCrypto API** (`SubtleCrypto` for `HKDF`, `AES-GCM`, `SHA-256`) + Server-Sent Events (SSE) for real-time HTLC progress.
- **Backend**: Rust (`Axum`, `tokio`, `reqwest`, `sha2`, `hkdf`, `aes-gcm`, `ed25519-dalek`, `image`, `zip`, `zeroize`).
- **Metadata Store**: SQLite (`sqlx`) storing `drop_id`, `payment_hash`, signed manifest JSON, `preview_url`, `ciphertext_url`, `status`, and `expiry_ts`. **Never stores plaintext, `K`, or URL-fragment salt `s`.**
- **Blob Storage**: Cloudflare R2 (`STORAGE_BACKEND=r2`, $0 egress) or local VPS disk fallback (`STORAGE_BACKEND=local`, `/app/data/blobs` behind `kagidrop-api` Cut #1).

---

## 2. Cryptographic Design & The URL-Fragment Salt Defense

### 2.1 Solving the Multi-Hop Preimage Visibility Paradox
In a multi-hop HTLC payment (`Buyer -> KagiDrop LSP -> Seller`), when the Seller settles the Hold Invoice with `K`, `K` naturally propagates back through KagiDrop's routing node to the Buyer.
- **Benefit**: KagiDrop's backend can push `K` via SSE to the Buyer's browser in milliseconds—giving a magical **1-click auto-decryption UX** without forcing the user to copy-paste a 64-char hex string from a wallet.
- **Risk if naive**: If `K` alone encrypted the R2 blob, KagiDrop (or an attacker compromising KagiDrop's R2 bucket + routing logs) could decrypt the seller's deliverable after settlement.
- **KagiDrop Solution (`HKDF` + URL Fragment `#s`)**:
  1. Worker generates `K` (32 random bytes) and `s` (16 random salt bytes).
  2. `payment_hash = SHA256(K)` (explicitly using `hash_algorithm: "sha256"`, **not** `ckb_hash`/Blake2b, ensuring 100% compatibility with browser WebCrypto and Bitcoin Lightning CCH).
  3. `K_aes = HKDF-SHA256(ikm = K, salt = s, info = "kagidrop-aes-256-gcm-v1")`.
  4. File is encrypted using `AES-256-GCM(key = K_aes, nonce = 12_random_bytes)` (nonce prepended to ciphertext).
  5. Worker signs the Attestation Manifest, returns `https://kagidrop.app/d/<drop_id>#s=<base64url(s)>` to the Seller, and **zeroizes `K`, `s`, `K_aes`, and plaintext from RAM**.
  6. **Because `#s=...` is a URL fragment, browsers NEVER transmit it in HTTP requests to KagiDrop's server.** Even after observing `K` on the HTLC return path, KagiDrop's server cannot decrypt the R2 blob. Meanwhile, a power-user Buyer can always decrypt 100% offline by combining `K` from their own node's `get_payment` RPC with `#s` from the link.

### 2.2 Public Drop Metadata & Signed Attestation Manifest Schema
`GET /api/drops/{id}` returns a `PublicDropMetadata` wrapper (`apps/api/src/application/drop_service/mod.rs`) containing `drop_id`, `status`, `is_demo`, `hold_invoice`, `preview_url`, `ciphertext_url`, `net_udt_base`, `fee_base`, `buyer_total_base`, `expires_at`, `can_reissue`, `settled_preimage_hex`, and the nested signed `"manifest"` (`AttestationManifest`):
```json
{
  "drop_id": "kd_01JFKAGIDROP00000000000001",
  "status": "Pending",
  "is_demo": false,
  "hold_invoice": "fib1...",
  "preview_url": "/api/drops/kd_01JFKAGIDROP00000000000001/preview",
  "ciphertext_url": "https://blobs.demo.kagidrop.app/drops/kd_01JFKAGIDROP00000000000001.enc",
  "net_udt_base": "150000000",
  "fee_base": "2250000",
  "buyer_total_base": "152250000",
  "expires_at": 1765584000,
  "can_reissue": false,
  "settled_preimage_hex": null,
  "manifest": {
    "version": "1.0",
    "drop_id": "kd_01JFKAGIDROP00000000000001",
    "file_type": "zip",
    "filename": "brand-kit-v3.zip",
    "plaintext_size_bytes": 48291044,
    "plaintext_sha256": "a3f900000000000000000000000000000000000000000000000000000000c102",
    "ciphertext_sha256": "7b120000000000000000000000000000000000000000000000000000000088e4",
    "preview_sha256": "5c01000000000000000000000000000000000000000000000000000000009d2a",
    "payment_hash": "6d830000000000000000000000000000000000000000000000000000000042b0",
    "hash_algorithm": "sha256",
    "udt_amount": "150000000",
    "expiry_unix": 1765584000,
    "zip_entries_count": 2,
    "zip_entries": [
      {
        "path": "assets/hero.png",
        "size_bytes": 1048576,
        "sha256": "111100000000000000000000000000000000000000000000000000000000aaaa"
      },
      {
        "path": "docs/license.txt",
        "size_bytes": 2048,
        "sha256": "222200000000000000000000000000000000000000000000000000000000bbbb"
      }
    ],
    "worker_pubkey_ed25519": "8a88e3dd7409f195fd52db2d3cba5d72ca6709bf1d94121bf3748801b40f6f5c",
    "worker_signature": "4f1e0000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000"
  }
}
```
*(Matches `apps/api/src/domain/models.rs` `AttestationManifest`: `"file_type"` is `"png" | "jpeg" | "webp" | "zip"`, `"zip_entries"` is present as an array [`[]` for images], and `"worker_pubkey_ed25519"` / `"worker_signature"` are raw 64-char / 128-char lowercase hex without prefixes.)*

---

## 3. Exact Atomic HTLC Sequence Diagram

```mermaid
sequenceDiagram
    autonumber
    actor Seller
    participant Web as Frontend (Next.js + WebCrypto)
    participant API as KagiDrop Rust Worker (RAM-only)
    participant R2 as Cloudflare R2 (Ciphertext)
    participant SellerNode as Seller fnn
    participant LSP as KagiDrop LSP fnn
    participant BuyerNode as Buyer fnn
    actor Buyer

    Seller->>Web: Drop HD Image or ZIP + set UDT price
    Web->>API: POST /api/drops (multipart upload)
    API->>API: Verify file, build watermark/ZIP preview in RAM
    API->>API: Generate 32B K & 16B salt s; H = SHA256(K)
    API->>API: K_aes = HKDF(K, s); encrypt payload (AES-256-GCM)
    API->>R2: Put ciphertext + preview (image/webp, image/png, image/jpeg, or application/json)
    API->>SellerNode: RPC new_invoice(amount, payment_hash=H, hash_algorithm="sha256")
    SellerNode-->>API: Hold Invoice string (fib1...)
    API->>API: Sign Attestation Manifest & zeroize() RAM
    API-->>Web: Return drop_id + hold_invoice + #s fragment
    Web-->>Seller: Display shareable link (/d/{id}#s=...)

    Seller->>Buyer: Shares delivery link
    Buyer->>Web: Opens /d/{id}#s=... (browser keeps #s local)
    Web->>API: GET /api/drops/{id} + open SSE /api/drops/{id}/events
    API-->>Web: Manifest + preview + Hold Invoice + ciphertext URL

    Buyer->>Web: Inspects watermarked image / ZIP tree, clicks Pay with Demo Buyer Wallet
    Web->>API: POST /api/drops/{id}/demo-pay
    API->>BuyerNode: RPC send_payment(invoice=fib1..., max_fee_amount, max_fee_rate="0x10")
    BuyerNode->>LSP: Lock TLC (amount + 1.5% LSP fee, hash=H)
    LSP->>SellerNode: Forward TLC (amount, hash=H)
    SellerNode-->>API: Invoice state = Received (funds locked, not settled)

    alt Happy Path: Valid Drop & Active Seller
        API->>SellerNode: RPC settle_invoice(payment_hash=H, payment_preimage=K)
        SellerNode->>LSP: Reveal preimage K (claim amount)
        LSP->>BuyerNode: Reveal preimage K (claim amount + LSP fee)
        API-->>Web: SSE push {status: "Settled", preimage_hex: K}
        Web->>R2: Fetch ciphertext blob
        Web->>Web: WebCrypto HKDF(K, #s) -> AES-256-GCM decrypt -> verify SHA256
        Web-->>Buyer: Instant decrypted file download!
    else Abort / Timeout Path: Seller Offline or Cancelled
        API->>SellerNode: RPC cancel_invoice(payment_hash=H)
        SellerNode-->>LSP: Fail TLC
        LSP-->>BuyerNode: Auto-refund locked UDT to Buyer
        API-->>Web: SSE push {status: "Cancelled"}
    end
```

---

## 4. Fiber (`fnn`) JSON-RPC Contracts & Day-1 Verification Gate

### 4.1 Target JSON-RPC Payloads (`nervos/fiber:0.11.0-rc2` pinned; matches `apps/api/src/adapters/fnn_rpc.rs`)

**1. Create Hold Invoice (`new_invoice`)** — Supply `payment_hash` (without `payment_preimage`), set `"final_expiry_delta": "0x36ee800"` (`57,600,000 ms` = `16h`, safely above `MIN_TLC_EXPIRY_DELTA = 2/3` epoch [`~160 min` in release with `4h` epochs, way lower in debug with `2s` epochs]; Fiber's RPC README `16h` min is out of date), and force `"hash_algorithm": "sha256"`:
> **Operational notes (`v0.11.0-rc1`/`rc2` verified):** Expired Hold Invoices do **not** self-clean (`Received`/`Inflight` can remain stuck 8+ hours past expiry), so KagiDrop MUST actively invoke `cancel_invoice` at deadline/expiry. `fnn` also keeps expired invoices and rejects duplicate `payment_hash` in `new_invoice` (`ENABLE_HOLD_INVOICE_REISSUE=false`).
```json
{
  "id": 1,
  "jsonrpc": "2.0",
  "method": "new_invoice",
  "params": [{
    "amount": "0x8f0d180",
    "currency": "Fibt",
    "description": "KagiDrop #kd_01J",
    "expiry": "0x15180",
    "final_expiry_delta": "0x36ee800",
    "payment_hash": "0x6d831ded841c73a62d057a6279f64aa20c3a290130bb86259e846cc13bc942b0",
    "hash_algorithm": "sha256",
    "udt_type_script": { "code_hash": "0x...", "hash_type": "type", "args": "0x..." }
  }]
}
```

**2. Settle Hold Invoice (`settle_invoice`)** — Releases locked TLC funds by revealing `K`:
```json
{
  "id": 2,
  "jsonrpc": "2.0",
  "method": "settle_invoice",
  "params": [{
    "payment_hash": "0x6d831ded841c73a62d057a6279f64aa20c3a290130bb86259e846cc13bc942b0",
    "payment_preimage": "0xd3b07384d113edec49eaa6238adfffff00000000000000000000000000000001"
  }]
}
```

**3. Cancel Hold Invoice (`cancel_invoice`)** — Safely rolls back pending TLCs:
```json
{
  "id": 3,
  "jsonrpc": "2.0",
  "method": "cancel_invoice",
  "params": [{
    "payment_hash": "0x6d831ded841c73a62d057a6279f64aa20c3a290130bb86259e846cc13bc942b0"
  }]
}
```

**4. Send & Track Payment (`send_payment` / `get_payment`) & Channel/Node Telemetry (`list_channels` / `node_info` / `update_channel`)**:
- `send_payment`: `{ "invoice": "fib1...", "max_fee_amount": "0x...", "max_fee_rate": "0x10" }`
- `get_payment`: `{ "payment_hash": "0x..." }` → returns `status` (`Created` | `Sending` | `Inflight` | `Success` | `Failed`), `fee`, and `payment_preimage`.
- `get_invoice`: `{ "payment_hash": "0x..." }` → returns `status` (`Open` | `Received` | `Paid` | `Cancelled` | `Expired`), `invoice`, and `tlc_expiry_unix` / `tlcs`.
- `list_channels`: `{}` → filters ready `ChannelReady` channels matching `UDT_TYPE_SCRIPT_JSON` (`local_balance`, `remote_balance`, `pending_tlcs`).
- `node_info`: `[]` → best-effort node health / `version` / `addresses` probe.
- `update_channel`: sets proportional-only `tlc_fee_proportional_millionths` (e.g., `"0x3a98"` for `15,000` ppm = `1.5%` in `infra/scripts/bootstrap-fiber-trio.mjs`), omitting `tlc_fee_flat` (`0` flat fee is implicit in Channel V2). All numeric scalars use `0x`-prefixed lowercase hex.

### 4.2 Mandatory Day-1 Verification Gate (`infra/scripts/day1-rpc-gate.sh`)
Per `AD-2`, `infra/docker-compose.fiber.yml` (`nervos/ckb:v0.201.0` + 3 `nervos/fiber:0.11.0-rc2` containers managed by `infra/systemd/fiber-forge.service`) supersedes `@truthixify/fiber-forge@0.4.1` (`0.9.0-rc7`), and `infra/scripts/day1-rpc-gate.sh` verifies these behaviors on the pinned `fnn` binary inside private `kagidrop_net`:
1. **Hold Invoice Parameter Shape**: Confirm whether `new_invoice` accepts `payment_hash` directly in `params[0]` and places the invoice into `Received` state when paid without auto-settling.
2. **Preimage Extraction**: Confirm `get_payment` on the Buyer `fnn` node populates `payment_preimage` immediately upon `status == "Success"`.
3. **LSP Fee, `max_fee_amount` Ceiling & Hosted LSP Addressing**: Confirm `send_payment` does not reject `15,000` ppm (`1.5%`) by default, pass explicit `max_fee_amount`, and note that Fiber `v0.11.0` Hosted LSP invoices omit private-channel route hints and instead embed a **trampoline hint to the public LSP node** where the LSP handles the private last hop (requiring `v0.11+` payers; MPP is not yet supported on hosted invoices).
4. **Routing Telemetry**: Verify how KagiDrop LSP node reports earned routing fees (`list_channels` balance delta vs node event/logs) so the Routing Fee Dashboard shows real `fnn` numbers.
5. **Production vs. Demo Settlement Split**:
   - *Mode A (Self-Sovereign Seller — Production V2, Aligned with Fiber Hosted LSP)*: Follows Fiber's **Hosted LSP** architecture (`v0.11.0-rc1+`), where the Seller's own wallet/node retains signing keys, fund control, and `K` (`settle_invoice`) while KagiDrop LSP manages connectivity, inbound UDT liquidity, and trampoline-hinted hosted invoices (`v0.11+` payers; LSP handles the private last hop; single-path until MPP lands) without ever controlling settlement.
   - *Mode B (Hosted Hackathon Demo — 1-Click Judge UX)*: KagiDrop's orchestrator coordinates `Buyer fnn`, `KagiDrop LSP fnn`, and `Seller fnn` on the VPS so any judge can complete the full atomic lifecycle in `< 45 seconds` (`SM-1`).

---

## 5. Hosted Demo Strategy & Live vs. Simulated Breakdown (CKBoost Deliverables #4 & #6)

### 5.1 VPS Deployment Topology (Docker Compose, `8 GB` RAM Envelope)
Single Ubuntu `24.04 LTS` VPS (`4 vCPU / 8 GB RAM`) running `infra/docker-compose.fiber.yml` + `infra/docker-compose.yml`:
- `ckb-devnet` (`nervos/ckb:v0.201.0`, `<= 1200 MB`) + 3 real `fnn` containers (`nervos/fiber:0.11.0-rc2`, `<= 384 MB` each: `Buyer`, `KagiDrop_LSP`, `Seller`, pre-funded with UDT channels on private `kagidrop_net`).
- `kagidrop-api` (Rust/Axum backend `<= 2560 MB` + Cloudflare R2 or local disk `/app/data/blobs` fallback).
- `kagidrop-web` (Next.js standalone frontend `<= 512 MB`) behind `caddy:2.11.9-alpine` (`<= 256 MB`) TLS + unbuffered SSE (`https://kagidrop.duckdns.org/`, also supporting shared-host Nginx TLS via `infra/docker-compose.shared-nginx.yml`).

### 5.2 Liquidity Protection for Consecutive Judges
If 20 judges test the demo sequentially, `Buyer -> KagiDrop -> Seller` outbound liquidity would deplete.
- **Solution**: A **Circular Auto-Rebalancer** background task in `kagidrop-api` (`apps/api/src/adapters/fnn_rpc.rs` `execute_reverse_rebalance`, plus a "Reset Demo Channels" button on `/dashboard`): whenever `Buyer` outbound balance drops below `25%` of channel capacity, `fnn-buyer` issues a regular `new_invoice` (with `payment_preimage`) and `fnn-seller` pays it via `send_payment` back to `Buyer` over the existing channels (restoring Buyer outbound balance toward `60%`).

### 5.3 Explicit Live vs. Simulated Transparency Table (CKBoost Requirement)

| Component | Status in Hosted Demo | Technical Detail |
| :--- | :---: | :--- |
| **3-Node Fiber Network (`fnn`)** | **100% LIVE** | Pinned **`nervos/fiber:0.11.0-rc2@sha256:825825143a5a36e4fc745ba3f52613e3ca32e44114f8aa175a3f6d20e5db25ec`** (`rc1`/`rc2` Channel V2-only + Hosted LSP track; `infra/docker-compose.fiber.yml` & `.env*.example`) |
| **UDT Payment Channels & Multi-Hop HTLC** | **100% LIVE** | Real `Buyer -> KagiDrop LSP -> Seller` UDT channel locking & settlement |
| **Hold Invoice (`new_invoice` / `settle` / `cancel`)** | **100% LIVE** | Real `sha256` Hold Invoices & TLC preimage reveal / cancellation |
| **LSP Routing Fee Capture** | **100% LIVE** | Real `tlc_fee_proportional_millionths` fee deducted on `KagiDrop_LSP` |
| **Zero-Retention Attestation (Watermark / ZIP Tree)** | **100% LIVE** | Real Rust `image`/`zip` processing in RAM + `zeroize` + Ed25519 manifest |
| **Client-Side Decryption** | **100% LIVE** | Real browser WebCrypto `HKDF-SHA256` + `AES-256-GCM` + SHA-256 verify |
| **Settlement Chain (CKB Devnet vs Mainnet)** | **DEVNET (Fiber Forge)** | Local `nervos/ckb:v0.201.0` devnet via `infra/docker-compose.fiber.yml` for zero-latency, faucet-independent judge testing |
| **Judge Buyer Wallet UX** | **DEMO-ASSISTED** | 1-click "Pay with Demo Buyer Node" button calls real `send_payment` on hosted `Buyer fnn`; raw Hold Invoice string is also displayed for inspection |

---

## 6. Threat Model & Fair Exchange Roadmap (ZK RISC-V / CKB-VM)

### 6.1 Threat Matrix & MVP Mitigations
| Threat / Attack Vector | Risk Level | MVP Mitigation | V2 Permanent Fix |
| :--- | :--- | :--- | :--- |
| **Seller uploads empty/corrupt file** | High | Zero-Retention RAM worker inspects image/ZIP & signs manifest binding `plaintext_sha256` + preview | Client-side RISC-V ZK proof verified on CKB-VM |
| **Seller refuses to call `settle_invoice` (Hold griefing)** | Medium | Strict short invoice expiry (`expiry`); `cancel_invoice` refunds Buyer automatically | Automated watchtower / atomic reveal penalty |
| **KagiDrop server compromises R2 blobs** | High | `K_aes = HKDF(K, #s)` where `#s` is in URL fragment (never hits server) + `zeroize` RAM | Client-side encryption + ZK proof (server never sees plaintext) |
| **Buyer bypasses public 1.5% routing fee** | High | KagiDrop operates as **Hosted LSP** supplying inbound UDT liquidity with trampoline-hinted hosted invoices to the public LSP (`v0.11+` payers; LSP handles the private last hop; no private-channel route hints) | LSP subscription + B2B SDK contracts |
| **Ultra-sensitive seller rejects RAM attestation** | Low | Optional **Blind E2EE Mode** (browser encrypts locally; buyer relies on seller reputation) | Client-side ZK attestation |

### 6.2 V2 Fair Exchange Roadmap (For CKB Technical Jury)
To eliminate even the ephemeral RAM worker in V2:
- **Client-Side ZK Proof (RISC-V / SP1 → CKB-VM)**: Seller generates a succinct proof locally in browser/CLI proving:
  1. `SHA256(K) == payment_hash`
  2. `Encrypt(plaintext, HKDF(K, s)) == ciphertext`
  3. `Preview(plaintext) == committed_preview` and `SHA256(plaintext) == plaintext_sha256`
- **Why CKB?** Nervos CKB's **RISC-V CKB-VM** can natively verify RISC-V ZK proofs or anchor verifiable attestations on L1 if needed, while keeping all payments sub-second on Fiber L2.
- **Cross-Chain Hub (CCH)**: Add an LND + Fiber CCH bridge node so buyers pay standard **BOLT11 Bitcoin Lightning** invoices while sellers receive stablecoin UDT on Fiber.
