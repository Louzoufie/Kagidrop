//! Bounded per-IP token-bucket rate limiter and reverse-proxy-aware IP extraction (`BLK-3`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use axum::http::HeaderMap;
use tokio::sync::Mutex;

use crate::domain::error::DomainError;

const RATE_LIMIT_RETRY_AFTER_SECS: u64 = 5;
const MAX_TRACKED_IPS: usize = 10_000;
const STALE_BUCKET_AGE: Duration = Duration::from_secs(120);

#[derive(Debug, Clone)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

/// Bounded in-memory per-IP token-bucket rate limiter.
pub struct IpRateLimiter {
    refill_per_sec: f64,
    burst: f64,
    buckets: Mutex<HashMap<IpAddr, Bucket>>,
}

impl IpRateLimiter {
    /// Constructs a new [`IpRateLimiter`] with `per_min` steady replenishment and `burst` capacity.
    #[must_use]
    pub fn new(per_min: u32, burst: u32) -> Self {
        let per_min_clamped = f64::from(per_min.max(1));
        let burst_clamped = f64::from(burst.max(1));
        Self {
            refill_per_sec: per_min_clamped / 60.0,
            burst: burst_clamped,
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Consumes `1.0` token for `ip` or returns [`DomainError::RateLimited`] (`Retry-After: 5`).
    pub async fn check(&self, ip: IpAddr) -> Result<(), DomainError> {
        let now = Instant::now();
        let mut guard = self.buckets.lock().await;

        if !guard.contains_key(&ip) && guard.len() >= MAX_TRACKED_IPS {
            evict_stale_or_oldest(&mut guard, now);
        }

        let bucket = guard.entry(ip).or_insert(Bucket {
            tokens: self.burst,
            last_refill: now,
        });

        let elapsed_secs = now
            .saturating_duration_since(bucket.last_refill)
            .as_secs_f64();
        bucket.tokens = (bucket.tokens + elapsed_secs * self.refill_per_sec).min(self.burst);
        bucket.last_refill = now;

        if bucket.tokens >= 1.0 {
            bucket.tokens -= 1.0;
            Ok(())
        } else {
            Err(DomainError::RateLimited {
                retry_after_secs: RATE_LIMIT_RETRY_AFTER_SECS,
            })
        }
    }
}

fn evict_stale_or_oldest(buckets: &mut HashMap<IpAddr, Bucket>, now: Instant) {
    buckets.retain(|_, b| now.saturating_duration_since(b.last_refill) < STALE_BUCKET_AGE);
    if buckets.len() < MAX_TRACKED_IPS {
        return;
    }
    if let Some(oldest_ip) = buckets
        .iter()
        .min_by_key(|(_, b)| b.last_refill)
        .map(|(ip, _)| *ip)
    {
        buckets.remove(&oldest_ip);
    }
}

/// Extracts client IP while resisting `X-Forwarded-For` spoofing from direct untrusted peers.
///
/// Only trusts `X-Forwarded-For` / `X-Real-IP` when `connect_info` is absent (in-process tests)
/// or comes from a local/private reverse proxy (Caddy/Docker network, including IPv4-mapped IPv6).
/// Inspects strictly the rightmost non-empty `X-Forwarded-For` entry so malformed trailing entries
/// never fall back leftward into attacker-controlled values.
#[must_use]
pub fn extract_client_ip(headers: &HeaderMap, connect_info: Option<SocketAddr>) -> IpAddr {
    let peer_ip = connect_info.map(|addr| addr.ip());
    let trust_forwarded = peer_ip.is_none_or(is_trusted_proxy_ip);

    if trust_forwarded {
        if let Some(last_xff) = headers
            .get_all("x-forwarded-for")
            .iter()
            .rev()
            .filter_map(|v| v.to_str().ok())
            .find(|s| !s.trim().is_empty())
            && let Some(rightmost) = last_xff.rsplit(',').map(str::trim).find(|s| !s.is_empty())
            && let Ok(parsed) = rightmost.parse::<IpAddr>()
        {
            return parsed;
        }
        if let Some(real_ip) = headers
            .get_all("x-real-ip")
            .iter()
            .rev()
            .filter_map(|v| v.to_str().ok())
            .find(|s| !s.trim().is_empty())
            && let Ok(parsed) = real_ip.trim().parse::<IpAddr>()
        {
            return parsed;
        }
    }

    peer_ip.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST))
}

fn is_trusted_proxy_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0b1100_0000) == 64)
        }
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_trusted_proxy_ip(IpAddr::V4(mapped_v4));
            }
            v6.is_loopback()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}
