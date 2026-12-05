//! Structured JSON logging and secret-scrubbing utilities (`AD-12`, `NFR-4`).

use std::io::{self, Write};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::{EnvFilter, fmt};

/// HTTP header names that must never be logged in clear text.
pub const SENSITIVE_HEADER_NAMES: [&str; 2] = ["x-seller-token", "authorization"];

const KV_MARKERS: [&str; 9] = [
    "#s=",
    "%23s=",
    "salt=",
    "salt_b64url=",
    "preimage_hex=",
    "payment_preimage=",
    "seller_token=",
    "x-seller-token=",
    "authorization=",
];

const JSON_SECRET_KEYS: [&str; 8] = [
    "seller_token",
    "x-seller-token",
    "authorization",
    "preimage_hex",
    "payment_preimage",
    "salt_b64url",
    "salt",
    "worker_ed25519_privkey",
];

const HEADER_COLON_MARKERS: [&str; 6] = [
    "x-seller-token:",
    "authorization:",
    "seller_token:",
    "preimage_hex:",
    "payment_preimage:",
    "salt_b64url:",
];

/// `tracing_subscriber` writer factory that scrubs sensitive fields before writing to stdout.
#[derive(Debug, Clone, Copy, Default)]
pub struct ScrubbingMakeWriter;

impl<'a> MakeWriter<'a> for ScrubbingMakeWriter {
    type Writer = ScrubbingWriter<io::Stdout>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubbingWriter::new(io::stdout())
    }
}

/// Buffering `io::Write` wrapper that runs `redact_sensitive_text` before flushing to the sink.
pub struct ScrubbingWriter<W: Write> {
    inner: W,
    buf: Vec<u8>,
}

impl<W: Write> ScrubbingWriter<W> {
    pub fn new(inner: W) -> Self {
        Self {
            inner,
            buf: Vec::with_capacity(512),
        }
    }

    fn flush_scrubbed(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let text = String::from_utf8_lossy(&self.buf);
        let scrubbed = redact_sensitive_text(&text);
        self.buf.clear();
        self.inner.write_all(scrubbed.as_bytes())
    }
}

impl<W: Write> Write for ScrubbingWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.ends_with(b"\n") {
            self.flush_scrubbed()?;
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_scrubbed()?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for ScrubbingWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_scrubbed();
    }
}

/// Initializes JSON `tracing` output on stdout with automatic secret scrubbing.
pub fn init_json_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = fmt()
        .with_env_filter(filter)
        .json()
        .with_current_span(false)
        .with_writer(ScrubbingMakeWriter)
        .try_init();
}

/// Scrubs `#s=...`, `%23s=...`, `salt=...`, `salt_b64url=...`, `preimage_hex=...`,
/// `payment_preimage=...`, `seller_token=...`, `X-Seller-Token`, `Authorization`,
/// and JSON-serialized secret fields case-insensitively from log text.
#[must_use]
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = input.to_string();
    for key in JSON_SECRET_KEYS {
        out = redact_json_field(&out, key);
    }
    for marker in KV_MARKERS {
        out = redact_kv_marker(&out, marker);
    }
    for marker in HEADER_COLON_MARKERS {
        out = redact_header_marker(&out, marker);
    }
    out
}

fn ascii_find_ci(haystack: &str, needle_lower: &str) -> Option<usize> {
    let hay = haystack.as_bytes();
    let needle = needle_lower.as_bytes();
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
}

fn is_kv_stop(c: char) -> bool {
    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | '}' | ']' | ';' | ')')
}

fn redact_kv_marker(input: &str, marker_lower: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = ascii_find_ci(rest, marker_lower) {
        let end_of_marker = idx + marker_lower.len();
        result.push_str(&rest[..end_of_marker]);
        result.push_str("[REDACTED]");
        let after = &rest[end_of_marker..];
        let skip = after.find(is_kv_stop).unwrap_or(after.len());
        rest = &after[skip..];
    }
    result.push_str(rest);
    result
}

fn redact_header_marker(input: &str, marker_lower: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let is_auth = marker_lower == "authorization:";
    while let Some(idx) = ascii_find_ci(rest, marker_lower) {
        // Skip JSON-quoted keys already handled by redact_json_field (`"key":`)
        if idx > 0 && rest.as_bytes()[idx - 1] == b'"' {
            let step = idx + marker_lower.len();
            result.push_str(&rest[..step]);
            rest = &rest[step..];
            continue;
        }
        let end_of_marker = idx + marker_lower.len();
        result.push_str(&rest[..end_of_marker]);
        let after = &rest[end_of_marker..];
        let ws_len = after
            .find(|c: char| !matches!(c, ' ' | '\t'))
            .unwrap_or(after.len());
        result.push_str(&after[..ws_len]);
        let value_part = &after[ws_len..];
        let stop = value_part
            .find(|c: char| {
                if is_auth {
                    matches!(c, '\r' | '\n' | ',' | '"' | '\'' | '}' | ']' | ';' | ')')
                } else {
                    is_kv_stop(c)
                }
            })
            .unwrap_or(value_part.len());
        result.push_str("[REDACTED]");
        rest = &value_part[stop..];
    }
    result.push_str(rest);
    result
}

fn redact_json_field(input: &str, key_lower: &str) -> String {
    let quoted_key = format!("\"{key_lower}\"");
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = ascii_find_ci(rest, &quoted_key) {
        let after_key_idx = idx + quoted_key.len();
        let after_key = &rest[after_key_idx..];
        let ws1 = after_key
            .find(|c: char| !c.is_ascii_whitespace())
            .unwrap_or(after_key.len());
        if !after_key[ws1..].starts_with(':') {
            result.push_str(&rest[..after_key_idx]);
            rest = after_key;
            continue;
        }
        let after_colon = &after_key[ws1 + 1..];
        let ws2 = after_colon
            .find(|c: char| !c.is_ascii_whitespace())
            .unwrap_or(after_colon.len());
        if !after_colon[ws2..].starts_with('"') {
            result.push_str(&rest[..after_key_idx]);
            rest = after_key;
            continue;
        }

        // Preserve `"key" : "` verbatim and replace up to the closing unescaped `"`
        let prefix_len = after_key_idx + ws1 + 1 + ws2 + 1;
        result.push_str(&rest[..prefix_len]);
        let val_and_rest = &rest[prefix_len..];
        if let Some(close_idx) = find_closing_json_quote(val_and_rest) {
            result.push_str("[REDACTED]");
            rest = &val_and_rest[close_idx..];
        } else {
            result.push_str("[REDACTED]");
            rest = "";
        }
    }
    result.push_str(rest);
    result
}

fn find_closing_json_quote(s: &str) -> Option<usize> {
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            return Some(idx);
        }
    }
    None
}
