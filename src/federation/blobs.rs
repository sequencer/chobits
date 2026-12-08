//! Content-addressed blob storage backed by Apache OpenDAL (`services-fs`, `services-s3`, `services-memory`).
//!
//! Blobs are keyed strictly by lowercase SHA-256 (`sha256/<aa>/<bb>/<sha256>`), keeping SQLite
//! (`fed_attachments`) metadata-only while allowing local `state_dir/blobs` or S3-compatible stores.

use crate::federation::crypto::sha256_hex;
use crate::federation::types::{FedError, FedResult};
use anyhow::{Context, Result};
use axum::body::Bytes;
use opendal::{ErrorKind, Operator, layers::RetryLayer, services};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Component, Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_stream::wrappers::ReceiverStream;

/// Attachments up to 256 KiB stay inline over JSON; larger ones transfer via `/fed/v1/peer/blobs/{sha256}`.
pub const INLINE_ATTACHMENT_THRESHOLD_BYTES: u64 = 256 * 1024;
/// Default maximum single-blob size (512 MiB) enforced on streaming uploads and fetches.
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024;
/// Chunk size (64 KiB) used for streaming blob hashing, OpenDAL transfers, and HTTP responses.
pub const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub const MISAKA_FILE_PREFIX: &str = "misaka-file://";
pub const MISAKA_BLOB_PREFIX: &str = "misaka-blob://sha256/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisakaFileRef {
    pub start: usize,
    pub end: usize,
    pub rel_path: String,
}

/// Deterministic workspace directory slug matching `workers/misaka_worker.py::resolve_conversation_workdir`.
pub fn conversation_workspace_slug(address: &str) -> String {
    let mut slug = String::with_capacity(address.len() + 8);
    for ch in address.chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            slug.push(ch);
        } else if ch == '@' {
            slug.push_str("_at_");
        } else {
            slug.push('_');
        }
    }
    if slug.is_empty() {
        "conversation".to_string()
    } else {
        slug
    }
}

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

pub fn format_blob_uri(sha256: &str, name: &str) -> String {
    format!(
        "{MISAKA_BLOB_PREFIX}{}/{}",
        sha256.to_ascii_lowercase(),
        sanitize_attachment_name(name)
    )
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
        Some("pdf") => "application/pdf",
        Some("tar") => "application/x-tar",
        Some("gz" | "tgz") => "application/gzip",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Extract all `misaka-file://<rel_path>` occurrences from agent-authored text.
pub fn extract_misaka_file_refs(text: &str) -> Vec<MisakaFileRef> {
    let mut refs = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(MISAKA_FILE_PREFIX) {
        let start = cursor + offset;
        let path_start = start + MISAKA_FILE_PREFIX.len();
        let rest = &text[path_start..];
        let mut rel_end_rel = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';')
            })
            .unwrap_or(rest.len());
        while rel_end_rel > 0
            && matches!(
                rest[..rel_end_rel].chars().last(),
                Some('.' | ':' | '?' | '!')
            )
        {
            rel_end_rel -= 1;
        }
        let end = path_start + rel_end_rel;
        refs.push(MisakaFileRef {
            start,
            end,
            rel_path: text[path_start..end].to_string(),
        });
        cursor = end.max(start + MISAKA_FILE_PREFIX.len());
    }
    refs
}

fn validate_relative_workspace_components(raw_rel: &str) -> FedResult<PathBuf> {
    let trimmed = raw_rel.strip_prefix(MISAKA_FILE_PREFIX).unwrap_or(raw_rel);
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace path must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') || trimmed.contains('\\') || trimmed.starts_with('/') {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must be relative to the conversation workspace"
        )));
    }
    let mut clean_rel = PathBuf::new();
    let mut has_normal = false;
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(part) => {
                clean_rel.push(part);
                has_normal = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(FedError::BadRequest(format!(
                    "Workspace path '{trimmed}' escapes conversation workspace"
                )));
            }
        }
    }
    if !has_normal {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must name a file"
        )));
    }
    Ok(clean_rel)
}

/// Resolve an existing regular file strictly inside `workspace_root` (blocking `..`, leading `/`, and escaping symlinks).
pub fn resolve_workspace_file(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    let canon_root = std::fs::canonicalize(workspace_root).map_err(|_| {
        FedError::BadRequest(format!(
            "Workspace file '{}' cannot be resolved because conversation workspace does not exist",
            rel.display()
        ))
    })?;
    let candidate = workspace_root.join(&rel);
    let canon_file = std::fs::canonicalize(&candidate).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FedError::BadRequest(format!("Workspace file '{}' not found", rel.display()))
        } else {
            FedError::BadRequest(format!(
                "Workspace file '{}' is unreadable: {err}",
                rel.display()
            ))
        }
    })?;
    if !canon_file.starts_with(&canon_root) {
        return Err(FedError::BadRequest(format!(
            "Workspace file '{}' escapes conversation workspace",
            rel.display()
        )));
    }
    let meta = std::fs::metadata(&canon_file).map_err(|e| {
        FedError::BadRequest(format!("Cannot inspect workspace file '{}': {e}", rel.display()))
    })?;
    if !meta.is_file() {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{}' must refer to a regular file",
            rel.display()
        )));
    }
    Ok(canon_file)
}

/// Resolve and prepare a destination file path strictly inside `workspace_root` for `misaka_fetch_attachment`.
pub fn resolve_workspace_dest(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    std::fs::create_dir_all(workspace_root).map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to create conversation workspace '{}': {e}",
            workspace_root.display()
        ))
    })?;
    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| FedError::Internal(anyhow::anyhow!("Failed to canonicalize workspace: {e}")))?;

    let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel
        .file_name()
        .ok_or_else(|| FedError::BadRequest("Destination path must include a filename".into()))?;
    let mut cur = canon_root.clone();
    for comp in parent_rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        let resolved = std::fs::canonicalize(&cur).map_err(|_| {
                            FedError::BadRequest(format!(
                                "Destination directory '{}' contains a dangling symlink",
                                rel.display()
                            ))
                        })?;
                        if !resolved.starts_with(&canon_root) {
                            return Err(FedError::BadRequest(format!(
                                "Destination path '{}' escapes conversation workspace",
                                rel.display()
                            )));
                        }
                    } else if !meta.is_dir() {
                        return Err(FedError::BadRequest(format!(
                            "Destination parent '{}' is not a directory",
                            cur.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&cur).map_err(|e| FedError::Internal(e.into()))?;
                }
                Err(err) => return Err(FedError::Internal(err.into())),
            }
        }
    }
    let canon_parent = std::fs::canonicalize(&cur)
        .map_err(|e| FedError::Internal(anyhow::anyhow!("Canonicalize dest parent: {e}")))?;
    if !canon_parent.starts_with(&canon_root) {
        return Err(FedError::BadRequest(format!(
            "Destination path '{}' escapes conversation workspace",
            rel.display()
        )));
    }
    let dest = canon_parent.join(file_name);
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(FedError::BadRequest(format!(
                "Refusing to overwrite symlink destination '{}'",
                rel.display()
            )));
        }
        if meta.is_dir() {
            return Err(FedError::BadRequest(format!(
                "Destination '{}' is a directory",
                rel.display()
            )));
        }
    }
    Ok(dest)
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

#[derive(Clone)]
pub struct BlobStore {
    op: Operator,
    backend_name: &'static str,
}

impl BlobStore {
    pub fn from_config(cfg: &BlobStorageConfig) -> Result<Self> {
        let (op, backend_name) = match cfg {
            BlobStorageConfig::Fs { root } => {
                std::fs::create_dir_all(root).with_context(|| {
                    format!("Creating OpenDAL filesystem blob root {}", root.display())
                })?;
                let builder = services::Fs::default().root(&root.to_string_lossy());
                let op = Operator::new(builder)
                    .context("Initializing OpenDAL Fs operator")?;
                (op, "fs")
            }
            BlobStorageConfig::S3 {
                bucket,
                root,
                region,
                endpoint,
                access_key_id,
                secret_access_key,
                disable_config_load,
            } => {
                let _ = rustls::crypto::ring::default_provider().install_default();
                let mut builder = services::S3::default().bucket(bucket);
                if let Some(r) = root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.root(r);
                }
                if let Some(reg) = region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.region(reg);
                }
                if let Some(ep) = endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.endpoint(ep);
                }
                if let Some(ak) = access_key_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    builder = builder.access_key_id(ak);
                }
                if let Some(sk) = secret_access_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    builder = builder.secret_access_key(sk);
                }
                if *disable_config_load {
                    builder = builder.disable_config_load();
                }
                let op = Operator::new(builder)
                    .context("Initializing OpenDAL S3 operator")?
                    .layer(RetryLayer::new());
                (op, "s3")
            }
            BlobStorageConfig::Memory => {
                let op = Operator::new(services::Memory::default())
                    .context("Initializing OpenDAL Memory operator")?;
                (op, "memory")
            }
        };
        Ok(Self { op, backend_name })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend_name
    }

    /// Validate a SHA-256 hex digest and map it to its immutable CAS path (`sha256/<aa>/<bb>/<hash>`).
    pub fn blob_key(sha256: &str) -> FedResult<String> {
        let lower = sha256.trim().to_ascii_lowercase();
        if lower.len() != 64 || !lower.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(FedError::BadRequest(format!(
                "Invalid SHA-256 digest: '{sha256}'"
            )));
        }
        Ok(format!("sha256/{}/{}/{}", &lower[0..2], &lower[2..4], lower))
    }

    pub async fn exists(&self, sha256: &str) -> FedResult<bool> {
        let key = Self::blob_key(sha256)?;
        self.op
            .exists(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))
    }

    /// Store `bytes` after verifying its SHA-256 matches `sha256` (no-op if already present).
    pub async fn put_verified(&self, sha256: &str, bytes: &[u8]) -> FedResult<()> {
        let expected = sha256.trim().to_ascii_lowercase();
        let actual = sha256_hex(bytes);
        if actual != expected {
            return Err(FedError::BadRequest(format!(
                "Blob SHA-256 mismatch: expected {expected}, got {actual}"
            )));
        }
        let key = Self::blob_key(&expected)?;
        if self
            .op
            .exists(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?
        {
            return Ok(());
        }
        self.op
            .write(&key, bytes.to_vec())
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        Ok(())
    }

    /// Read and integrity-verify a blob by SHA-256, returning `Ok(None)` when absent.
    pub async fn get_verified(&self, sha256: &str) -> FedResult<Option<Vec<u8>>> {
        let expected = sha256.trim().to_ascii_lowercase();
        let key = Self::blob_key(&expected)?;
        match self.op.read(&key).await {
            Ok(buf) => {
                let bytes = buf.to_vec();
                let actual = sha256_hex(&bytes);
                if actual != expected {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Stored blob {key} failed integrity check (expected {expected}, got {actual})"
                    )));
                }
                Ok(Some(bytes))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(FedError::Internal(err.into())),
        }
    }

    pub async fn delete(&self, sha256: &str) -> FedResult<()> {
        let key = Self::blob_key(sha256)?;
        self.op
            .delete(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))
    }

    /// Return the stored blob length without reading the payload bytes, or `None` if missing.
    pub async fn stat_size(&self, sha256: &str) -> FedResult<Option<u64>> {
        let key = Self::blob_key(sha256)?;
        match self.op.stat(&key).await {
            Ok(meta) => Ok(Some(meta.content_length())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(FedError::Internal(err.into())),
        }
    }

    /// Hash, size-check, deduplicate, and stream a local file into content-addressed storage.
    pub async fn put_file_streaming(
        &self,
        path: &Path,
        expected_sha256: Option<&str>,
        max_bytes: u64,
    ) -> FedResult<(String, u64)> {
        if let Some(exp) = expected_sha256 {
            let _ = Self::blob_key(exp)?;
        }

        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        let mut buf = vec![0u8; BLOB_STREAM_CHUNK_BYTES];
        loop {
            let n = file
                .read(&mut buf)
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes
                .checked_add(n as u64)
                .ok_or_else(|| FedError::PayloadTooLarge("Blob size overflow".into()))?;
            if total_bytes > max_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Blob exceeds maximum allowed size of {max_bytes} bytes"
                )));
            }
            hasher.update(&buf[..n]);
        }

        let actual_sha256 = hex::encode(hasher.finalize());
        if let Some(exp) = expected_sha256 {
            if actual_sha256 != exp {
                return Err(FedError::BadRequest(format!(
                    "Blob SHA-256 mismatch: expected {exp}, got {actual_sha256}"
                )));
            }
        }

        let key = Self::blob_key(&actual_sha256)?;
        if self.exists(&actual_sha256).await? {
            return Ok((actual_sha256, total_bytes));
        }

        drop(file);
        let mut reader_file = tokio::fs::File::open(path)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        let mut writer = self
            .op
            .writer(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        loop {
            let n = match reader_file.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    let _ = writer.abort().await;
                    return Err(FedError::Internal(e.into()));
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = writer.write(buf[..n].to_vec()).await {
                let _ = writer.abort().await;
                return Err(FedError::Internal(e.into()));
            }
        }
        writer
            .close()
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        Ok((actual_sha256, total_bytes))
    }

    /// Stream and SHA-256-verify a stored blob directly to `dest_path` using constant memory.
    pub async fn read_to_file_streaming(&self, sha256: &str, dest_path: &Path) -> FedResult<u64> {
        let key = Self::blob_key(sha256)?;
        let Some(total_bytes) = self.stat_size(sha256).await? else {
            return Err(FedError::NotFound(format!("Blob '{sha256}' not found")));
        };
        let reader = self
            .op
            .reader(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;

        let parent = dest_path
            .parent()
            .ok_or_else(|| FedError::BadRequest("Destination path has no parent directory".into()))?;
        let temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Create temp output file: {e}")))?;
        let (std_file, temp_path) = temp.into_parts();
        let mut out = tokio::fs::File::from_std(std_file);
        let mut hasher = Sha256::new();
        let mut offset = 0u64;

        let stream_res: FedResult<()> = async {
            while offset < total_bytes {
                let end = (offset + BLOB_STREAM_CHUNK_BYTES as u64).min(total_bytes);
                let chunk = reader
                    .read(offset..end)
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
                let bytes = chunk.to_bytes();
                if bytes.is_empty() {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Unexpected EOF streaming blob '{sha256}' at offset {offset}/{total_bytes}"
                    )));
                }
                hasher.update(&bytes);
                out.write_all(&bytes)
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
                offset += bytes.len() as u64;
            }
            out.flush()
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            let actual = hex::encode(hasher.finalize());
            if actual != sha256 {
                return Err(FedError::Internal(anyhow::anyhow!(
                    "Stored blob '{sha256}' failed integrity check on stream (got {actual})"
                )));
            }
            Ok(())
        }
        .await;

        drop(out);
        if let Err(err) = stream_res {
            let _ = temp_path.close();
            return Err(err);
        }

        let dest = dest_path.to_path_buf();
        tokio::task::spawn_blocking(move || temp_path.persist(&dest))
            .await
            .map_err(|e| FedError::Internal(e.into()))?
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Persist materialized file: {e}")))?;

        Ok(total_bytes)
    }

    /// Open a 64 KiB chunk stream for HTTP responses without buffering the blob in memory.
    pub async fn open_chunk_stream(
        &self,
        sha256: &str,
    ) -> FedResult<Option<(u64, ReceiverStream<std::result::Result<Bytes, std::io::Error>>)>> {
        let key = Self::blob_key(sha256)?;
        let Some(total_bytes) = self.stat_size(sha256).await? else {
            return Ok(None);
        };
        let op = self.op.clone();
        let expected = sha256.to_string();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let reader = match op.reader(&key).await {
                Ok(r) => r,
                Err(err) => {
                    let _ = tx
                        .send(Err(std::io::Error::other(format!(
                            "OpenDAL reader failed for {expected}: {err}"
                        ))))
                        .await;
                    return;
                }
            };
            let mut hasher = Sha256::new();
            let mut offset = 0u64;
            while offset < total_bytes {
                let end = (offset + BLOB_STREAM_CHUNK_BYTES as u64).min(total_bytes);
                match reader.read(offset..end).await {
                    Ok(chunk) => {
                        let bytes = chunk.to_bytes();
                        if bytes.is_empty() {
                            let _ = tx
                                .send(Err(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    format!("Unexpected EOF reading blob {expected}"),
                                )))
                                .await;
                            return;
                        }
                        hasher.update(&bytes);
                        offset += bytes.len() as u64;
                        if tx.send(Ok(bytes)).await.is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx
                            .send(Err(std::io::Error::other(format!(
                                "OpenDAL read failed for {expected}: {err}"
                            ))))
                            .await;
                        return;
                    }
                }
            }
            let actual = hex::encode(hasher.finalize());
            if actual != expected {
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("Stored blob {expected} integrity mismatch (got {actual})"),
                    )))
                    .await;
            }
        });

        Ok(Some((total_bytes, ReceiverStream::new(rx))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn exercise_store(store: &BlobStore) {
        let data = b"misakas opendal payload".to_vec();
        let hash = sha256_hex(&data);
        assert!(!store.exists(&hash).await.unwrap());
        assert!(store.get_verified(&hash).await.unwrap().is_none());
        assert_eq!(store.stat_size(&hash).await.unwrap(), None);

        store.put_verified(&hash, &data).await.unwrap();
        // Second put with same hash deduplicates cleanly.
        store.put_verified(&hash, &data).await.unwrap();
        assert!(store.exists(&hash).await.unwrap());
        assert_eq!(store.stat_size(&hash).await.unwrap(), Some(data.len() as u64));
        assert_eq!(store.get_verified(&hash).await.unwrap().as_deref(), Some(data.as_slice()));

        // Streaming upload + download round-trip (larger than 64 KiB chunk boundary).
        let temp_src_dir = tempfile::tempdir().unwrap();
        let big_src = temp_src_dir.path().join("big.bin");
        let big_payload: Vec<u8> = (0..(200 * 1024 + 17)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&big_src, &big_payload).unwrap();
        let (big_hash, big_len) = store
            .put_file_streaming(&big_src, None, 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(big_len, big_payload.len() as u64);
        assert_eq!(big_hash, sha256_hex(&big_payload));

        let big_dest = temp_src_dir.path().join("downloaded.bin");
        let copied = store.read_to_file_streaming(&big_hash, &big_dest).await.unwrap();
        assert_eq!(copied, big_payload.len() as u64);
        assert_eq!(std::fs::read(&big_dest).unwrap(), big_payload);

        // Exceeding max_bytes rejects with PayloadTooLarge.
        assert!(matches!(
            store.put_file_streaming(&big_src, None, 1024).await,
            Err(FedError::PayloadTooLarge(_))
        ));

        // Hash mismatch rejected.
        let wrong_hash = "0".repeat(64);
        assert!(matches!(
            store.put_verified(&wrong_hash, &data).await,
            Err(FedError::BadRequest(_))
        ));

        // Path traversal / invalid digest rejected.
        assert!(matches!(
            BlobStore::blob_key("../etc/passwd"),
            Err(FedError::BadRequest(_))
        ));
        assert!(matches!(
            BlobStore::blob_key(&"z".repeat(64)),
            Err(FedError::BadRequest(_))
        ));

        store.delete(&hash).await.unwrap();
        store.delete(&big_hash).await.unwrap();
        assert!(!store.exists(&hash).await.unwrap());
    }

    #[test]
    fn workspace_slug_and_file_ref_extraction_and_containment() {
        assert_eq!(conversation_workspace_slug("coder@site-a"), "coder_at_site-a");
        assert_eq!(
            format_blob_uri(&"A".repeat(64), "../evil dir/report (1).md"),
            format!("misaka-blob://sha256/{}/report__1_.md", "a".repeat(64))
        );

        let refs = extract_misaka_file_refs(
            "See misaka-file://out/a.txt, [b](misaka-file://sub/b.md), and misaka-file://c.log.",
        );
        let paths: Vec<&str> = refs.iter().map(|r| r.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["out/a.txt", "sub/b.md", "c.log"]);

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, b"top-secret").unwrap();
        let ws = tmp.path().join("ws");
        std::fs::create_dir_all(ws.join("sub")).unwrap();
        let inside = ws.join("sub/report.txt");
        std::fs::write(&inside, b"ok").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, ws.join("escape.txt")).unwrap();

        let ok = resolve_workspace_file(&ws, "sub/report.txt").unwrap();
        assert_eq!(ok, std::fs::canonicalize(&inside).unwrap());
        assert!(resolve_workspace_file(&ws, "../secret.txt").is_err());
        assert!(resolve_workspace_file(&ws, "/etc/passwd").is_err());
        assert!(resolve_workspace_file(&ws, "sub").is_err());
        #[cfg(unix)]
        assert!(resolve_workspace_file(&ws, "escape.txt").is_err());

        assert!(resolve_workspace_dest(&ws, "../outside.txt").is_err());
        assert!(resolve_workspace_dest(&ws, "/tmp/abs.txt").is_err());
        let dest = resolve_workspace_dest(&ws, ".misakas/inbox/test.txt").unwrap();
        assert!(dest.starts_with(std::fs::canonicalize(&ws).unwrap()));
    }

    #[tokio::test]
    async fn memory_and_fs_stores_verify_and_dedup() {
        let mem = BlobStore::from_config(&BlobStorageConfig::Memory).unwrap();
        assert_eq!(mem.backend_name(), "memory");
        exercise_store(&mem).await;

        let dir = tempfile::tempdir().unwrap();
        let fs_store = BlobStore::from_config(&BlobStorageConfig::Fs {
            root: dir.path().join("blobs"),
        })
        .unwrap();
        assert_eq!(fs_store.backend_name(), "fs");
        exercise_store(&fs_store).await;
    }
}
