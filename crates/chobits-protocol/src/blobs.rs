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
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("avif") => "image/avif",
        Some("bmp") => "image/bmp",
        Some("ico") => "image/x-icon",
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
