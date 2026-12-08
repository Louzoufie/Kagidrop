//! Structured JSON logging and secret-scrubbing utilities (`AD-12`, `NFR-4`).

use std::io::{self, Write};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::{EnvFilter, fmt};

/// HTTP header names that must never be logged in clear text.
pub const SENSITIVE_HEADER_NAMES: [&str; 2] = ["x-seller-token", "authorization"];

const MAX_SCRUB_BUFFER_BYTES: usize = 16_384;
const SCRUB_OVERLAP_TAIL_BYTES: usize = 256;

const KV_MARKERS: [&str; 32] = [
    "#s=",
    "%23s=",
    "%23s%3d",
    "salt=",
    "salt%3d",
    "salt_b64url=",
    "salt_b64url%3d",
    "preimage_hex=",
    "preimage_hex%3d",
    "preimage_k=",
    "preimage_k%3d",
    "payment_preimage=",
    "payment_preimage%3d",
    "k_aes=",
    "k_aes%3d",
    "seller_token=",
    "seller_token%3d",
    "x-seller-token=",
    "authorization=",
    "worker_ed25519_privkey=",
    "r2_access_key_id=",
    "r2_secret_access_key=",
    "aws_access_key_id=",
    "aws_secret_access_key=",
    "fiber_secret_key_password=",
    "fiber_secret_key_password%3d",
    "fiber_buyer_password=",
    "fiber_buyer_password%3d",
    "fiber_lsp_password=",
    "fiber_lsp_password%3d",
    "fiber_seller_password=",
    "fiber_seller_password%3d",
];

const EXTRA_QUERY_AUTH_MARKERS: [&str; 6] = [
    "x-amz-signature=",
    "x-amz-signature%3d",
    "x-amz-security-token=",
    "x-amz-security-token%3d",
    "x-amz-credential=",
    "x-amz-credential%3d",
];

const JSON_SECRET_KEYS: [&str; 21] = [
    "seller_token",
    "x-seller-token",
    "authorization",
    "preimage_hex",
    "preimage_k",
    "payment_preimage",
    "k_aes",
    "salt_b64url",
    "salt",
    "worker_ed25519_privkey",
    "r2_access_key_id",
    "r2_secret_access_key",
    "aws_access_key_id",
    "aws_secret_access_key",
    "x-amz-signature",
    "x-amz-security-token",
    "x-amz-credential",
    "fiber_secret_key_password",
    "fiber_buyer_password",
    "fiber_lsp_password",
    "fiber_seller_password",
];

const HEADER_COLON_MARKERS: [&str; 21] = [
    "x-seller-token:",
    "authorization:",
    "seller_token:",
    "preimage_hex:",
    "preimage_k:",
    "payment_preimage:",
    "k_aes:",
    "salt_b64url:",
    "salt:",
    "worker_ed25519_privkey:",
    "r2_access_key_id:",
    "r2_secret_access_key:",
    "aws_access_key_id:",
    "aws_secret_access_key:",
    "x-amz-signature:",
    "x-amz-security-token:",
    "x-amz-credential:",
    "fiber_secret_key_password:",
    "fiber_buyer_password:",
    "fiber_lsp_password:",
    "fiber_seller_password:",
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

    fn flush_range(&mut self, end_inclusive: usize) -> io::Result<()> {
        let text = String::from_utf8_lossy(&self.buf[..=end_inclusive]);
        let scrubbed = redact_sensitive_text(&text);
        self.inner.write_all(scrubbed.as_bytes())?;
        self.buf.drain(..=end_inclusive);
        Ok(())
    }

    fn flush_partial_with_overlap(&mut self) -> io::Result<()> {
        if self.buf.len() <= SCRUB_OVERLAP_TAIL_BYTES {
            return Ok(());
        }
        let mut split = self.buf.len() - SCRUB_OVERLAP_TAIL_BYTES;
        while split > 0 && (self.buf[split] & 0xC0) == 0x80 {
            split -= 1;
        }
        if split == 0 {
            return self.flush_scrubbed();
        }
        self.flush_range(split - 1)
    }

    fn flush_scrubbed(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let last = self.buf.len() - 1;
        self.flush_range(last)
    }
}

impl<W: Write> Write for ScrubbingWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        if let Some(last_nl) = self.buf.iter().rposition(|&b| b == b'\n') {
            self.flush_range(last_nl)?;
        } else if self.buf.len() >= MAX_SCRUB_BUFFER_BYTES {
            self.flush_partial_with_overlap()?;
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

/// Scrubs `#s=...`, `%23s=...`, `%23s%3d...`, `salt=...`, `salt_b64url=...`, `preimage_hex=...`,
/// `payment_preimage=...`, `seller_token=...`, `worker_ed25519_privkey=...`, `X-Seller-Token`,
/// `Authorization`, URL userinfo (`http(s)://user:pass@...`), and JSON/escaped-JSON secret fields
/// case-insensitively from log text.
#[must_use]
pub fn redact_sensitive_text(input: &str) -> String {
    let mut out = redact_url_userinfo(input);
    for key in JSON_SECRET_KEYS {
        out = redact_json_field(&out, key);
        out = redact_escaped_json_field(&out, key);
    }
    for marker in KV_MARKERS.into_iter().chain(EXTRA_QUERY_AUTH_MARKERS) {
        out = redact_kv_marker(&out, marker);
    }
    for marker in HEADER_COLON_MARKERS {
        out = redact_header_marker(&out, marker);
    }
    out
}

fn redact_url_userinfo(input: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let next_http = ascii_find_ci(rest, "http://");
        let next_https = ascii_find_ci(rest, "https://");
        let (idx, scheme_len) = match (next_http, next_https) {
            (Some(a), Some(b)) => {
                if a <= b {
                    (a, 7)
                } else {
                    (b, 8)
                }
            }
            (Some(a), None) => (a, 7),
            (None, Some(b)) => (b, 8),
            (None, None) => break,
        };
        let authority_start = idx + scheme_len;
        result.push_str(&rest[..authority_start]);
        let after_scheme = &rest[authority_start..];
        let authority_end = after_scheme
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | '\\' | ')')
            })
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if let Some(at_pos) = authority.rfind('@') {
            result.push_str("[REDACTED]@");
            result.push_str(&authority[at_pos + 1..]);
        } else {
            result.push_str(authority);
        }
        rest = &after_scheme[authority_end..];
    }
    result.push_str(rest);
    result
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
    c.is_whitespace() || matches!(c, '&' | '"' | '\'' | ',' | '}' | ']' | ';' | ')' | '\\')
}

fn find_closing_quote(s: &str, quote: char) -> Option<usize> {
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
        if ch == quote {
            return Some(idx);
        }
    }
    None
}

fn find_closing_escaped_json_quote(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\\' && idx + 1 < bytes.len() {
            if bytes[idx + 1] == b'"' {
                return Some(idx);
            }
            idx += 2;
            continue;
        }
        if bytes[idx] == b'"' {
            return None;
        }
        idx += 1;
    }
    None
}

fn redact_kv_marker(input: &str, marker_lower: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = ascii_find_ci(rest, marker_lower) {
        let end_of_marker = idx + marker_lower.len();
        result.push_str(&rest[..end_of_marker]);
        let after = &rest[end_of_marker..];
        if let Some(inner) = after.strip_prefix(r#"\""#) {
            result.push_str(r#"\""#);
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_escaped_json_quote(inner) {
                rest = &inner[close_idx..];
            } else {
                rest = "";
            }
        } else if let Some(q @ ('"' | '\'')) = after.chars().next() {
            result.push(q);
            let inner = &after[q.len_utf8()..];
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_quote(inner, q) {
                rest = &inner[close_idx..];
            } else {
                rest = "";
            }
        } else {
            result.push_str("[REDACTED]");
            let skip = after.find(is_kv_stop).unwrap_or(after.len());
            rest = &after[skip..];
        }
    }
    result.push_str(rest);
    result
}

fn redact_header_marker(input: &str, marker_lower: &str) -> String {
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    let is_auth = marker_lower == "authorization:";
    while let Some(idx) = ascii_find_ci(rest, marker_lower) {
        // Skip JSON-quoted or escaped-JSON-quoted keys (`"key":` or `\"key\":`)
        if (idx > 0 && rest.as_bytes()[idx - 1] == b'"')
            || (idx >= 2 && &rest.as_bytes()[idx - 2..idx] == b"\\\"")
        {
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
        if let Some(inner) = value_part.strip_prefix(r#"\""#) {
            result.push_str(r#"\""#);
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_escaped_json_quote(inner) {
                rest = &inner[close_idx..];
            } else {
                rest = "";
            }
        } else if let Some(q @ ('"' | '\'')) = value_part.chars().next() {
            result.push(q);
            let inner = &value_part[q.len_utf8()..];
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_quote(inner, q) {
                rest = &inner[close_idx..];
            } else {
                rest = "";
            }
        } else {
            let stop = value_part
                .find(|c: char| {
                    if is_auth {
                        matches!(c, '\r' | '\n' | ',' | '"' | '\'' | '}' | ']' | ';' | ')' | '\\')
                    } else {
                        is_kv_stop(c)
                    }
                })
                .unwrap_or(value_part.len());
            result.push_str("[REDACTED]");
            rest = &value_part[stop..];
        }
    }
    result.push_str(rest);
    result
}

fn redact_json_field(input: &str, key_lower: &str) -> String {
    let quoted_key = format!("\"{key_lower}\"");
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = ascii_find_ci(rest, &quoted_key) {
        if idx > 0 && rest.as_bytes()[idx - 1] == b'\\' {
            let step = idx + quoted_key.len();
            result.push_str(&rest[..step]);
            rest = &rest[step..];
            continue;
        }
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
        if after_colon[ws2..].starts_with('"') {
            // Preserve `"key" : "` verbatim and replace up to the closing unescaped `"`
            let prefix_len = after_key_idx + ws1 + 1 + ws2 + 1;
            result.push_str(&rest[..prefix_len]);
            let val_and_rest = &rest[prefix_len..];
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_quote(val_and_rest, '"') {
                rest = &val_and_rest[close_idx..];
            } else {
                rest = "";
            }
        } else {
            // Scrub unquoted scalar JSON values (numbers/booleans) as quoted "[REDACTED]"
            let prefix_len = after_key_idx + ws1 + 1 + ws2;
            result.push_str(&rest[..prefix_len]);
            let val_and_rest = &rest[prefix_len..];
            let stop = val_and_rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '}' | ']'))
                .unwrap_or(val_and_rest.len());
            if stop > 0 {
                result.push_str("\"[REDACTED]\"");
                rest = &val_and_rest[stop..];
            } else {
                rest = val_and_rest;
            }
        }
    }
    result.push_str(rest);
    result
}

fn redact_escaped_json_field(input: &str, key_lower: &str) -> String {
    let escaped_key = format!(r#"\"{key_lower}\""#);
    let mut result = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(idx) = ascii_find_ci(rest, &escaped_key) {
        let after_key_idx = idx + escaped_key.len();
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
        if after_colon[ws2..].starts_with(r#"\""#) {
            let prefix_len = after_key_idx + ws1 + 1 + ws2 + 2;
            result.push_str(&rest[..prefix_len]);
            let val_and_rest = &rest[prefix_len..];
            result.push_str("[REDACTED]");
            if let Some(close_idx) = find_closing_escaped_json_quote(val_and_rest) {
                rest = &val_and_rest[close_idx..];
            } else {
                rest = "";
            }
        } else {
            // Scrub unquoted escaped-JSON scalar values (numbers/booleans/null) consistently
            let prefix_len = after_key_idx + ws1 + 1 + ws2;
            result.push_str(&rest[..prefix_len]);
            let val_and_rest = &rest[prefix_len..];
            let stop = val_and_rest
                .find(|c: char| c.is_ascii_whitespace() || matches!(c, ',' | '}' | ']' | '\\'))
                .unwrap_or(val_and_rest.len());
            if stop > 0 {
                result.push_str(r#"\"[REDACTED]\""#);
                rest = &val_and_rest[stop..];
            } else {
                rest = val_and_rest;
            }
        }
    }
    result.push_str(rest);
    result
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    use super::{MAX_SCRUB_BUFFER_BYTES, ScrubbingWriter, redact_sensitive_text};

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    impl Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn redacts_fiber_password_variants_across_kv_json_and_headers() {
        let input = concat!(
            "fiber_secret_key_password=s3cr3tA ",
            "fiber_buyer_password%3ds3cr3tB ",
            r#"{"fiber_lsp_password":"s3cr3tC","fiber_seller_password": "s3cr3tD"} "#,
            "fiber_buyer_password: s3cr3tE\n"
        );
        let out = redact_sensitive_text(input);
        for secret in ["s3cr3tA", "s3cr3tB", "s3cr3tC", "s3cr3tD", "s3cr3tE"] {
            assert!(!out.contains(secret), "leaked secret {secret}: {out}");
        }
        assert!(out.contains("[REDACTED]"));
    }

    #[test]
    fn scrubbing_writer_retains_overlap_across_16k_boundary_without_newlines() {
        let sink = SharedBuf::default();
        let mut writer = ScrubbingWriter::new(sink.clone());

        let pad_len = MAX_SCRUB_BUFFER_BYTES - 10;
        let padding = "x".repeat(pad_len);
        writer.write_all(padding.as_bytes()).unwrap();
        writer.write_all(b"fiber_secret_key_password=hunter").unwrap();
        writer.write_all(b"2_split_boundary_secret").unwrap();
        writer.flush().unwrap();

        let captured = String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
        assert!(
            !captured.contains("hunter2_split_boundary_secret"),
            "split secret leaked across 16 KiB boundary"
        );
        assert!(captured.contains("fiber_secret_key_password=[REDACTED]"));
    }
}
