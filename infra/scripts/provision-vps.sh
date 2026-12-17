#!/usr/bin/env bash
set -euo pipefail

# Idempotent Ubuntu 24.04 LTS VPS provisioning for KagiDrop (AD-12, NFR-7):
# - Creates 2 GB /swapfile if absent and persists it in /etc/fstab
# - Configures UFW to allow only 22/tcp, 80/tcp, and 443/tcp
# - Installs 500M journald cap drop-in (/etc/systemd/journald.conf.d/99-kagidrop.conf)
# - Ensures external Docker bridge network `kagidrop_net` exists
# - Verifies DNS-only A-record resolution for KAGIDROP_DOMAIN (no Cloudflare orange proxy)
# - Supports SHARED_HOST=1 on multi-app hosts (skips /swapfile, ufw reset, and journald edits)

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
INFRA_DIR="$(CDPATH= cd -- "${SCRIPT_DIR}/.." && pwd)"
ROOT_ENV_FILE="${INFRA_DIR}/../.env"
JOURNALD_SRC="${INFRA_DIR}/systemd/kagidrop-journald.conf"
JOURNALD_DST="/etc/systemd/journald.conf.d/99-kagidrop.conf"

DOMAIN="${KAGIDROP_DOMAIN:-}"
if [ -z "${DOMAIN}" ] && [ -f "${ROOT_ENV_FILE}" ]; then
  DOMAIN="$(awk -F= '/^KAGIDROP_DOMAIN=/{sub(/^[^=]*=/, ""); gsub(/^[[:space:]"'\'']+|[[:space:]"'\'']+$/, ""); print; exit}' "${ROOT_ENV_FILE}")"
fi
DOMAIN="${DOMAIN:-demo.kagidrop.app}"

if [ "$(id -u)" -ne 0 ]; then
  echo "provision-vps.sh must run as root (or via sudo)" >&2
  exit 1
fi

SHARED_HOST="${SHARED_HOST:-0}"
FORCE_STANDALONE_PROVISION="${FORCE_STANDALONE_PROVISION:-0}"

if ! command -v docker >/dev/null 2>&1; then
  echo "Docker Engine is required before running provision-vps.sh" >&2
  exit 1
fi

if [ "${SHARED_HOST}" != "1" ] && [ "${FORCE_STANDALONE_PROVISION}" != "1" ]; then
  CONFLICT_REASON=""
  for proxy_svc in nginx apache2 traefik haproxy; do
    if command -v systemctl >/dev/null 2>&1 && systemctl is-active --quiet "${proxy_svc}"; then
      CONFLICT_REASON="active host reverse proxy '${proxy_svc}'"
      break
    fi
  done
  if [ -z "${CONFLICT_REASON}" ]; then
    NON_KAGIDROP_CONTAINERS="$(docker ps --format '{{.Names}}' 2>/dev/null | grep -Ev '^(caddy|kagidrop-web|kagidrop-api|ckb-devnet|fnn-buyer|fnn-lsp|fnn-seller)$' | head -n 5 || true)"
    if [ -n "${NON_KAGIDROP_CONTAINERS}" ]; then
      CONFLICT_REASON="existing non-KagiDrop containers ($(printf '%s' "${NON_KAGIDROP_CONTAINERS}" | tr '\n' ' ' | sed 's/ *$//'))"
    fi
  fi
  if [ -n "${CONFLICT_REASON}" ]; then
    echo "ABORTING: detected ${CONFLICT_REASON} on this host." >&2
    echo "Standalone provisioning runs 'ufw --force reset' and modifies /swapfile & journald." >&2
    echo "Re-run safely for a shared VPS with: sudo SHARED_HOST=1 bash infra/scripts/provision-vps.sh" >&2
    exit 1
  fi
fi

if [ "${SHARED_HOST}" = "1" ]; then
  echo "SHARED_HOST=1: preserving existing host swap, UFW firewall, and systemd-journald configuration."
else
# 1. Idempotent 2 GB swapfile (with dd fallback if fallocate fails swapon on XFS/Btrfs)
if ! swapon --show=NAME --noheadings | grep -qx "/swapfile"; then
  if [ ! -f /swapfile ]; then
    if command -v fallocate >/dev/null 2>&1; then
      fallocate -l 2G /swapfile || dd if=/dev/zero of=/swapfile bs=1M count=2048 status=progress
    else
      dd if=/dev/zero of=/swapfile bs=1M count=2048 status=progress
    fi
  fi
  chmod 600 /swapfile
  if ! blkid /swapfile 2>/dev/null | grep -q 'TYPE="swap"'; then
    mkswap /swapfile
  fi
  if ! swapon /swapfile 2>/dev/null; then
    rm -f /swapfile
    dd if=/dev/zero of=/swapfile bs=1M count=2048 status=progress
    chmod 600 /swapfile
    mkswap /swapfile
    swapon /swapfile
  fi
fi

if ! grep -q '^/swapfile[[:space:]]' /etc/fstab; then
  printf '/swapfile none swap sw 0 0\n' >> /etc/fstab
fi

# 2. UFW firewall (reset residual rules so ONLY 22/tcp, 80/tcp, 443/tcp are allowed)
if ! command -v ufw >/dev/null 2>&1; then
  DEBIAN_FRONTEND=noninteractive apt-get update
  DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends ufw
fi
ufw --force reset
ufw default deny incoming
ufw default allow outgoing
ufw allow 22/tcp
ufw allow 80/tcp
ufw allow 443/tcp
ufw --force enable

# 3. Journald 500M disk cap drop-in
mkdir -p /etc/systemd/journald.conf.d
cp "${JOURNALD_SRC}" "${JOURNALD_DST}"
chmod 644 "${JOURNALD_DST}"
systemctl restart systemd-journald
fi

# 4. External Docker bridge networks (app + strictly internal Fiber/CKB devnet isolation)
if ! docker network inspect kagidrop_net >/dev/null 2>&1; then
  docker network create --driver bridge kagidrop_net
fi
if ! docker network inspect kagidrop_fiber_internal >/dev/null 2>&1; then
  docker network create --driver bridge --internal kagidrop_fiber_internal
fi

# 5. Fail-closed DNS-only A-record check (ensures direct TLS to Caddy without Cloudflare proxy buffering)
if [ "${SKIP_DNS_CHECK:-0}" != "1" ]; then
  if ! command -v getent >/dev/null 2>&1 || ! command -v curl >/dev/null 2>&1; then
    echo "ERROR: 'getent' and 'curl' are required for DNS-only A-record verification (or set SKIP_DNS_CHECK=1)." >&2
    exit 1
  fi
  RESOLVED_IPS="$(getent ahostsv4 "${DOMAIN}" | awk '{print $1}' | sort -u || true)"
  RESOLVED_IPV6S="$(getent ahostsv6 "${DOMAIN}" | awk '$1 !~ /^::ffff:/ {print $1}' | sort -u || true)"
  HOST_PUBLIC_IP="$(curl -4 -sf --max-time 5 https://api.ipify.org || true)"
  if [ -z "${RESOLVED_IPS}" ]; then
    echo "ERROR: DNS A-record for '${DOMAIN}' did not resolve; configure DNS-only A record before continuing (or SKIP_DNS_CHECK=1)." >&2
    exit 1
  fi
  if [ -z "${HOST_PUBLIC_IP}" ]; then
    echo "ERROR: Could not determine host public IPv4 from api.ipify.org; cannot prove DNS-only A-record (set SKIP_DNS_CHECK=1 to override)." >&2
    exit 1
  fi
  if [ "${RESOLVED_IPS}" != "${HOST_PUBLIC_IP}" ]; then
    echo "ERROR: '${DOMAIN}' A-records [${RESOLVED_IPS}] do not match this host IPv4 (${HOST_PUBLIC_IP}). Disable Cloudflare orange-cloud proxy (DNS-only) and remove stale records." >&2
    exit 1
  fi
  if [ -n "${RESOLVED_IPV6S}" ]; then
    HOST_PUBLIC_IPV6="$(curl -6 -sf --max-time 5 https://api64.ipify.org || true)"
    if [ -z "${HOST_PUBLIC_IPV6}" ] || [ "${RESOLVED_IPV6S}" != "${HOST_PUBLIC_IPV6}" ]; then
      echo "ERROR: '${DOMAIN}' has AAAA records [${RESOLVED_IPV6S}] that do not match this host IPv6 (${HOST_PUBLIC_IPV6:-none}); remove proxied/stale AAAA records." >&2
      exit 1
    fi
  fi
  echo "DNS-only A-record verified for ${DOMAIN}: ${RESOLVED_IPS}"
fi

if [ "${SHARED_HOST}" = "1" ]; then
  echo "KagiDrop shared-host provisioning complete (kagidrop_net ready; host swap/UFW/journald untouched)."
else
  echo "KagiDrop VPS provisioning complete (2 GB swapfile, UFW 22/80/443, journald 500M, kagidrop_net)."
fi
