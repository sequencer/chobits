//! Blob metadata, digest validation and shared payload limits.
use crate::types::{FedError, FedResult};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
/// Attachments up to 256 KiB stay inline over JSON; larger ones transfer via `/fed/v1/peer/blobs/{sha256}`.
pub const INLINE_ATTACHMENT_THRESHOLD_BYTES: u64 = 256 * 1024;
/// Default maximum single-blob size (512 MiB) enforced on streaming uploads and fetches.
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024;
/// Chunk size (64 KiB) used for streaming blob hashing, OpenDAL transfers, and HTTP responses.
pub const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;
/// Private stage lifetime (24 hours) after the last successful staging (`docs/server-spec.md` §7.5).
pub const BLOB_STAGE_TTL_MS: i64 = 24 * 60 * 60 * 1000;
/// Sanitize an arbitrary attachment filename into a safe single basename segment.
pub fn sanitize_attachment_name(raw: &str) -> String {
    let basename = raw
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let mut clean = String::with_capacity(basename.len());
    for ch in basename.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            clean.push(ch);
        } else {
            clean.push('_');
        }
    }
    let clean = clean.trim_start_matches('.').trim_matches('_');
    let clean = if clean.is_empty() || clean == "." || clean == ".." {
        "attachment.bin"
    } else {
        clean
    };
    if clean.len() <= 120 {
        clean.to_string()
    } else {
        clean.chars().take(120).collect()
    }
}

pub fn guess_media_type(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "log") => "text/plain; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript",
        Some("py") => "text/x-python",
        Some("rs") => "text/x-rust",
        Some("png") => "image/png",
        Some("jpg" | "jpeg" | "jfif") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("avif") => "image/avif",
        Some("apng") => "image/apng",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("ogg" | "oga") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("m4a") => "audio/mp4",
        Some("aac") => "audio/aac",
        Some("flac") => "audio/flac",
        Some("weba") => "audio/webm",
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("ogv") => "video/ogg",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("pdf") => "application/pdf",
        Some("tar") => "application/x-tar",
        Some("gz" | "tgz") => "application/gzip",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

pub fn is_image_filename(name: &str) -> bool {
    guess_media_type(name).starts_with("image/")
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum BlobStorageConfig {
    Fs {
        root: PathBuf,
    },
    S3 {
        bucket: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_key_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_access_key: Option<String>,
        #[serde(default)]
        disable_config_load: bool,
    },
    Memory,
}

/// Compute lowercase 64-char hex SHA-256 digest of arbitrary bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn validate_digest(sha256: &str) -> FedResult<String> {
    let lower = sha256.trim().to_ascii_lowercase();
    if lower.len() != 64
        || !lower
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return Err(FedError::BadRequest(format!(
            "Invalid SHA-256 digest: '{sha256}'"
        )));
    }
    Ok(lower)
}

/// Inclusive byte range (`start..=end_inclusive`) for RFC 9110 `206 Partial Content`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRangeSlice {
    pub start: u64,
    pub end_inclusive: u64,
}

impl ByteRangeSlice {
    pub fn len(self) -> u64 {
        self.end_inclusive
            .saturating_sub(self.start)
            .saturating_add(1)
    }

    pub fn is_empty(self) -> bool {
        false
    }

    pub fn content_range_header(self, total_bytes: u64) -> String {
        format!(
            "bytes {}-{}/{}",
            self.start, self.end_inclusive, total_bytes
        )
    }
}

/// Parsed RFC 9110 single-range `Range: bytes=...` outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParsedByteRange {
    /// Absent, non-`bytes=` unit, malformed, or multi-part `Range` -> serve full `200 OK`.
    Full,
    /// Valid satisfiable single byte range -> serve `206 Partial Content`.
    Partial(ByteRangeSlice),
    /// Syntactically valid `bytes=` range outside `0..total_bytes` -> serve `416 Range Not Satisfiable`.
    Unsatisfiable,
}

fn parse_ascii_u64(raw: &str) -> Option<u64> {
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok()
}

/// Parse an HTTP `Range` header value against a resource of `total_bytes` bytes per RFC 9110 §14.1–§14.2.
pub fn parse_http_byte_range(raw_header: Option<&str>, total_bytes: u64) -> ParsedByteRange {
    let Some(raw) = raw_header.map(str::trim).filter(|s| !s.is_empty()) else {
        return ParsedByteRange::Full;
    };
    if raw.len() < 6 || !raw[..6].eq_ignore_ascii_case("bytes=") {
        return ParsedByteRange::Full;
    }
    let spec = raw[6..].trim();
    if spec.is_empty() || spec.contains(',') {
        return ParsedByteRange::Full;
    }
    let Some((start_str, end_str)) = spec.split_once('-') else {
        return ParsedByteRange::Full;
    };
    if start_str.is_empty() {
        // Suffix byte range: `bytes=-N`
        let Some(suffix_len) = parse_ascii_u64(end_str) else {
            return ParsedByteRange::Full;
        };
        if suffix_len == 0 || total_bytes == 0 {
            return ParsedByteRange::Unsatisfiable;
        }
        let take = suffix_len.min(total_bytes);
        return ParsedByteRange::Partial(ByteRangeSlice {
            start: total_bytes - take,
            end_inclusive: total_bytes - 1,
        });
    }
    let Some(start) = parse_ascii_u64(start_str) else {
        return ParsedByteRange::Full;
    };
    if end_str.is_empty() {
        // Open-ended byte range: `bytes=N-`
        if total_bytes == 0 || start >= total_bytes {
            return ParsedByteRange::Unsatisfiable;
        }
        return ParsedByteRange::Partial(ByteRangeSlice {
            start,
            end_inclusive: total_bytes - 1,
        });
    }
    // Closed byte range: `bytes=N-M`
    let Some(end_req) = parse_ascii_u64(end_str) else {
        return ParsedByteRange::Full;
    };
    if start > end_req {
        return ParsedByteRange::Full;
    }
    if total_bytes == 0 || start >= total_bytes {
        return ParsedByteRange::Unsatisfiable;
    }
    let end_inclusive = end_req.min(total_bytes - 1);
    ParsedByteRange::Partial(ByteRangeSlice {
        start,
        end_inclusive,
    })
}

/// Evaluate optional HTTP `Range` and `If-Range` headers against a resource's strong `ETag`
/// and `total_bytes` per RFC 9110 §13.1.5 and §14.1–§14.2.
///
/// Only applies `Range` when `If-Range` is absent/empty or strongly matches `strong_etag`
/// (neither weak `W/` nor mismatched). Non-matching `If-Range` values (including HTTP-dates
/// when validating by ETag) cleanly fall back to `ParsedByteRange::Full` (`200 OK`).
pub fn resolve_http_byte_range(
    range_header: Option<&str>,
    if_range_header: Option<&str>,
    strong_etag: Option<&str>,
    total_bytes: u64,
) -> ParsedByteRange {
    let effective_range = match if_range_header.map(str::trim).filter(|s| !s.is_empty()) {
        None => range_header,
        Some(ir) => match strong_etag {
            Some(etag)
                if !etag.is_empty()
                    && !etag.starts_with("W/")
                    && !etag.starts_with("w/")
                    && !ir.starts_with("W/")
                    && !ir.starts_with("w/")
                    && ir == etag =>
            {
                range_header
            }
            _ => None,
        },
    };
    parse_http_byte_range(effective_range, total_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_rfc9110_single_byte_ranges() {
        // Absent, unknown unit, malformed, inverted, and multi-range -> Full (200 OK)
        assert_eq!(parse_http_byte_range(None, 100), ParsedByteRange::Full);
        assert_eq!(
            parse_http_byte_range(Some("items=0-5"), 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=abc"), 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=10-5"), 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=0-1, 4-5"), 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=+0-5"), 100),
            ParsedByteRange::Full
        );

        // Safari probe `bytes=0-1`, closed range, clamped end, open-ended, suffix
        assert_eq!(
            parse_http_byte_range(Some("bytes=0-1"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 0,
                end_inclusive: 1
            })
        );
        assert_eq!(
            parse_http_byte_range(Some("BYTES=10-29"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 10,
                end_inclusive: 29
            })
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=90-500"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 90,
                end_inclusive: 99
            })
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=80-"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 80,
                end_inclusive: 99
            })
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=-16"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 84,
                end_inclusive: 99
            })
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=-999"), 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 0,
                end_inclusive: 99
            })
        );

        // Out of bounds / zero-length -> Unsatisfiable (416)
        assert_eq!(
            parse_http_byte_range(Some("bytes=100-150"), 100),
            ParsedByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=100-"), 100),
            ParsedByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=-0"), 100),
            ParsedByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=0-0"), 0),
            ParsedByteRange::Unsatisfiable
        );
        assert_eq!(
            parse_http_byte_range(Some("bytes=-1"), 0),
            ParsedByteRange::Unsatisfiable
        );
    }

    #[test]
    fn resolves_rfc9110_if_range_and_jfif_media_type() {
        let etag = Some("\"abcdef\"");
        assert_eq!(
            resolve_http_byte_range(Some("bytes=0-3"), None, etag, 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 0,
                end_inclusive: 3
            })
        );
        assert_eq!(
            resolve_http_byte_range(Some("bytes=0-3"), Some("\"abcdef\""), etag, 100),
            ParsedByteRange::Partial(ByteRangeSlice {
                start: 0,
                end_inclusive: 3
            })
        );
        assert_eq!(
            resolve_http_byte_range(Some("bytes=0-3"), Some("W/\"abcdef\""), etag, 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            resolve_http_byte_range(Some("bytes=0-3"), Some("\"stale\""), etag, 100),
            ParsedByteRange::Full
        );
        assert_eq!(
            resolve_http_byte_range(
                Some("bytes=0-3"),
                Some("Wed, 21 Oct 2015 07:28:00 GMT"),
                etag,
                100
            ),
            ParsedByteRange::Full
        );
        assert_eq!(guess_media_type("photo.jfif"), "image/jpeg");
    }
}
