//! Structured JSON logging and secret-scrubbing utilities (`AD-12`, `NFR-4`).

use tracing_subscriber::{EnvFilter, fmt};

/// HTTP header names that must never be logged in clear text.
pub const SENSITIVE_HEADER_NAMES: [&str; 2] = ["x-seller-token", "authorization"];

/// Initializes JSON `tracing` output on stdout.
pub fn init_json_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = fmt()
        .with_env_filter(filter)
        .json()
        .with_current_span(false)
        .try_init();
}

/// Scrubs URL-fragment `#s=...`, query-string `salt=...`, and `X-Seller-Token` markers from log text.
#[must_use]
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_string();
    for marker in ["#s=", "salt_b64url=", "preimage_hex=", "seller_token="] {
        out = redact_marker_value(&out, marker);
    }
    out
}

fn redact_marker_value(input: &str, marker: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = rest.find(marker) {
        let end_of_marker = idx + marker.len();
        result.push_str(&rest[..end_of_marker]);
        result.push_str("[REDACTED]");
        let after = &rest[end_of_marker..];
        let skip = after
            .find(|c: char| c.is_whitespace() || c == '&' || c == '"' || c == ',' || c == '}')
            .unwrap_or(after.len());
        rest = &after[skip..];
    }
    result.push_str(rest);
    result
}
