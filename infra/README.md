# KagiDrop Infrastructure

Container orchestration, reverse proxy, systemd units, and Fiber Forge verification scripts live here:

- `scripts/day1-rpc-gate.sh` — Day-1 Fiber `v0.10.1` Hold Invoice & LSP fee verification gate (Story 1.2)
- `fiber-forge.yaml` & `systemd/fiber-forge.service` — 3-node `Buyer -> KagiDrop_LSP -> Seller` UDT devnet trio
- `Caddyfile` & `docker-compose.yml` — Production VPS reverse proxy and service envelope (Story 5.4)
