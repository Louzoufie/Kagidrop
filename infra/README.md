# KagiDrop Infrastructure

Container orchestration, systemd units, reverse proxy, and Fiber Forge verification scripts live here:

- `fiber-forge.yaml` — `@truthixify/fiber-forge@0.4.1` 3-node topology (`buyer`, `lsp`, `seller`)
- `docker-compose.fiber.yml` — `AD-2` fallback pinning `nervos/ckb:v0.201.0` and uniform `nervos/fiber:0.10.1` (`sha256:a808a66e9b3d0f8b31fc848e6a96b7e225add71213b266f01e1a5780abdfbbab`) across `fnn-buyer`, `fnn-lsp`, and `fnn-seller` on private external network `kagidrop_net`
- `systemd/fiber-forge.service` — `Option 3A` systemd unit managing `kagidrop_net`, container startup, and `ExecStartPost` RAM caps (`ckb-devnet <= 1.2 GB`, each `fnn <= 384 MB`)
- `scripts/bootstrap-fiber-trio.sh` & `scripts/bootstrap-fiber-trio.mjs` — Verifies uniform `0.10.1` + `Fibt` currency, connects peers, opens `1,000,000.00 UDT` (`0xe8d4a51000`) channels per direction, and sets proportional-only `tlc_fee_proportional_millionths: "0x3a98"` (`15,000 ppm`)
- `scripts/day1-rpc-gate.sh` & `scripts/day1-rpc-gate.mjs` — 8-check Day-1 Fiber `v0.10.1` Hold Invoice, LSP fee delta, auto-refund, block-rate margin calibration, and expired-hash reissue verification gate
- `scripts/day1-rpc-gate.test.mjs` — Zero-dependency `node --test` suite validating all 8 checks, bootstrapper RPCs, and static infra configs locally against a deterministic localhost HTTP mock trio
- `Caddyfile` & `docker-compose.yml` — Production VPS reverse proxy and service envelope (Story 5.4)

## AD-2 Fallback Trigger (`nervos/fiber:0.10.1` Baseline -> `v0.11.0-rc1` Upgrade Track)

`@truthixify/fiber-forge@0.4.1` validates `infra/fiber-forge.yaml`, but pins `nervos/fiber:0.9.0-rc7`. Because KagiDrop requires uniform Channel V2 semantics across all three nodes, `infra/systemd/fiber-forge.service` activates the `AD-2` fallback (`infra/docker-compose.fiber.yml`).

- **Current local baseline:** `docker-compose.fiber.yml`, `.env.example`, and `day1-rpc-gate.mjs` currently pin `nervos/fiber:0.10.1` (`sha256:a808a66e9b3d0f8b31fc848e6a96b7e225add71213b266f01e1a5780abdfbbab`) for deterministic mock tests.
- **`v0.11.0-rc1` Upgrade Track (Hackathon Organizer Recommendation):** On the live Linux/Docker VPS provisioning run (`epic-1-retro-item-5`), bump `.env.example`, `infra/docker-compose.fiber.yml`, and `infra/scripts/day1-rpc-gate.mjs` (`EXPECTED_FIBER_VERSION` + `EXPECTED_FIBER_IMAGE_DIGEST`) together to the verified **`nervos/fiber:0.11.0-rc1`** digest (Channel V2-only + Hosted LSP hardening) and confirm `day1-rpc-gate.sh` + Hosted LSP / `@ckb-ccc/core` `xUDT` minting end-to-end.

### Verified `nervos/fiber:0.10.1` RPC Wire Alignment

- `new_invoice`: Hold Invoices omit `payment_preimage`, set `currency: "Fibt"`, `hash_algorithm: "sha256"`, `final_expiry_delta: "0x36ee800"` (`16h` minimum in ms), and `0x`-prefixed lowercase hex integers/hashes.
- `update_channel`: Sets proportional-only `tlc_fee_proportional_millionths: "0x3a98"` (`15,000 ppm` = `1.5%`) without `tlc_fee_flat`.
- `send_payment`: Passes `max_fee_rate: "0x10"` alongside `max_fee_amount` (`0x`-prefixed lowercase hex).

## Usage

```bash
# 1. Local verification (no Docker required; deterministic localhost mock trio)
node --test infra/scripts/day1-rpc-gate.test.mjs

# 2. Linux/VPS trio startup (AD-2 fallback via systemd or Compose)
docker network create kagidrop_net || true
docker compose -f infra/docker-compose.fiber.yml up -d --wait

# 3. Bootstrap channels (1,000,000.00 UDT per direction, 0x3a98 LSP fee) and run Day-1 gate inside kagidrop_net
docker run --rm --network kagidrop_net --env-file .env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/bootstrap-fiber-trio.sh
docker run --rm --network kagidrop_net --env-file .env -v "$PWD:/work" -w /work node:22-alpine sh infra/scripts/day1-rpc-gate.sh
```
