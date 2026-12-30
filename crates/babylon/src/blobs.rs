//! Verified content-addressed storage backed by OpenDAL.
use anyhow::{Context, Result};
use axum::body::Bytes;
pub use chobits_protocol::blobs::*;
use chobits_protocol::types::{FedError, FedResult};
use opendal::{ErrorKind, Operator, layers::RetryLayer, services};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;
/// Purge interrupted private blob staging artifacts under `staging_root` on startup (§8).
pub fn purge_staging_dir(staging_root: &Path) -> Result<()> {
    if staging_root.exists() {
        std::fs::remove_dir_all(staging_root)
            .with_context(|| format!("Purging staging directory {}", staging_root.display()))?;
    }
    Ok(())
}

/// Outcome of opening a content-addressed blob stream with an optional RFC 9110 `Range` header.
pub enum BlobRangeStream {
    Full {
        total_bytes: u64,
        rx: tokio::sync::mpsc::Receiver<std::result::Result<Bytes, std::io::Error>>,
    },
    Partial {
        total_bytes: u64,
        slice: ByteRangeSlice,
        rx: tokio::sync::mpsc::Receiver<std::result::Result<Bytes, std::io::Error>>,
    },
    Unsatisfiable {
        total_bytes: u64,
    },
}

#[derive(Clone)]
pub struct BlobStore {
    op: Operator,
    backend_name: &'static str,
    fs_root: Option<PathBuf>,
    staging_root: PathBuf,
}

impl BlobStore {
    pub fn from_config(cfg: &BlobStorageConfig) -> Result<Self> {
        let (op, backend_name, fs_root, staging_root) = match cfg {
            BlobStorageConfig::Fs { root } => {
                std::fs::create_dir_all(root).with_context(|| {
                    format!("Creating OpenDAL filesystem blob root {}", root.display())
                })?;
                let builder = services::Fs::default().root(&root.to_string_lossy());
                let op = Operator::new(builder).context("Initializing OpenDAL Fs operator")?;
                let staging = root.join(".staging");
                (op, "fs", Some(root.clone()), staging)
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
                let staging =
                    std::env::temp_dir().join(format!("chobits-staging-{}", Uuid::new_v4()));
                (op, "s3", None, staging)
            }
            BlobStorageConfig::Memory => {
                let op = Operator::new(services::Memory::default())
                    .context("Initializing OpenDAL Memory operator")?;
                let staging =
                    std::env::temp_dir().join(format!("chobits-staging-{}", Uuid::new_v4()));
                (op, "memory", None, staging)
            }
        };
        Ok(Self {
            op,
            backend_name,
            fs_root,
            staging_root,
        })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend_name
    }

    /// Ephemeral staging directory (`<blobs_root>/.staging` for `fs`, per-instance temp dir otherwise).
    pub fn staging_root(&self) -> &Path {
        &self.staging_root
    }

    /// Returns `true` when the filesystem root (if configured) is present and is a directory.
    pub fn is_fs_root_available(&self) -> bool {
        match self.fs_root {
            Some(ref root) => std::fs::metadata(root).is_ok_and(|m| m.is_dir()),
            None => true,
        }
    }

    /// Bounded, non-mutating readiness probe for operator `/fed/v1/ready` checks.
    pub async fn check_ready(&self) -> bool {
        if !self.is_fs_root_available() {
            return false;
        }
        matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(2),
                self.op.exists("sha256/.ready"),
            )
            .await,
            Ok(Ok(_))
        )
    }

    /// Walk `sha256/` recursively in OpenDAL and return all complete 64-char lowercase hex digests
    /// stored under `sha256/<aa>/<bb>/<digest>` (ignoring `.staging`, `.ready`, or partial files).
    pub async fn list_complete_digests(&self) -> FedResult<Vec<String>> {
        if !self.is_fs_root_available() {
            return Err(FedError::babylon_unavailable(
                "Blob storage root directory is unavailable",
            ));
        }
        let entries = match self.op.list_with("sha256/").recursive(true).await {
            Ok(entries) => entries,
            Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => {
                return Err(FedError::babylon_unavailable(format!(
                    "Listing blob storage failed: {err}"
                )));
            }
        };
        let mut digests = BTreeSet::new();
        for entry in entries {
            if !entry.metadata().is_file() {
                continue;
            }
            let path = entry.path().trim_start_matches('/');
            let mut parts = path.split('/');
            let (Some(prefix), Some(p1), Some(p2), Some(digest), None) = (
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
                parts.next(),
            ) else {
                continue;
            };
            if prefix != "sha256"
                || digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
                || p1 != &digest[0..2]
                || p2 != &digest[2..4]
            {
                continue;
            }
            digests.insert(digest.to_owned());
        }
        Ok(digests.into_iter().collect())
    }

    /// Validate a SHA-256 hex digest and map it to its immutable CAS path (`sha256/<aa>/<bb>/<hash>`).
    pub fn blob_key(sha256: &str) -> FedResult<String> {
        let lower = validate_digest(sha256)?;
        Ok(format!(
            "sha256/{}/{}/{}",
            &lower[0..2],
            &lower[2..4],
            lower
        ))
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
        if let Some(exp) = expected_sha256
            && actual_sha256 != exp
        {
            return Err(FedError::BadRequest(format!(
                "Blob SHA-256 mismatch: expected {exp}, got {actual_sha256}"
            )));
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

        let parent = dest_path.parent().ok_or_else(|| {
            FedError::BadRequest("Destination path has no parent directory".into())
        })?;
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

    /// Open a 64 KiB chunk receiver for streaming reads with optional RFC 9110 `Range` / `If-Range`
    /// handling. When `include_body` is `false` (for `HEAD`), returns exact range metadata with an
    /// already-closed receiver without spawning a background OpenDAL reader task.
    pub async fn open_range_chunk_receiver_with_options(
        &self,
        sha256: &str,
        range_header: Option<&str>,
        if_range_header: Option<&str>,
        include_body: bool,
    ) -> FedResult<Option<BlobRangeStream>> {
        let expected = sha256.trim().to_ascii_lowercase();
        let key = Self::blob_key(&expected)?;
        let Some(total_bytes) = self.stat_size(&expected).await? else {
            return Ok(None);
        };
        let etag = format!("\"{expected}\"");
        let parsed = resolve_http_byte_range(range_header, if_range_header, Some(&etag), total_bytes);
        if matches!(parsed, ParsedByteRange::Unsatisfiable) {
            return Ok(Some(BlobRangeStream::Unsatisfiable { total_bytes }));
        }

        let (start_offset, end_exclusive, verify_full_sha, partial_slice) = match parsed {
            ParsedByteRange::Full => (0, total_bytes, true, None),
            ParsedByteRange::Partial(slice) => (
                slice.start,
                slice.end_inclusive + 1,
                slice.start == 0 && slice.len() == total_bytes,
                Some(slice),
            ),
            ParsedByteRange::Unsatisfiable => unreachable!(),
        };

        let rx = if !include_body {
            let (_tx, rx) = tokio::sync::mpsc::channel(1);
            rx
        } else {
            let op = self.op.clone();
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
                let mut hasher = verify_full_sha.then(Sha256::new);
                let mut offset = start_offset;
                while offset < end_exclusive {
                    let end = (offset + BLOB_STREAM_CHUNK_BYTES as u64).min(end_exclusive);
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
                            if let Some(ref mut h) = hasher {
                                h.update(&bytes);
                            }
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
                if let Some(h) = hasher {
                    let actual = hex::encode(h.finalize());
                    if actual != expected {
                        let _ = tx
                            .send(Err(std::io::Error::new(
                                std::io::ErrorKind::InvalidData,
                                format!("Stored blob {expected} integrity mismatch (got {actual})"),
                            )))
                            .await;
                    }
                }
            });
            rx
        };

        Ok(Some(match partial_slice {
            Some(slice) => BlobRangeStream::Partial {
                total_bytes,
                slice,
                rx,
            },
            None => BlobRangeStream::Full { total_bytes, rx },
        }))
    }

    /// Open a 64 KiB chunk receiver for streaming reads with optional RFC 9110 byte-range slicing.
    pub async fn open_range_chunk_receiver(
        &self,
        sha256: &str,
        range_header: Option<&str>,
    ) -> FedResult<Option<BlobRangeStream>> {
        self.open_range_chunk_receiver_with_options(sha256, range_header, None, true)
            .await
    }

    /// Open a 64 KiB chunk receiver for streaming verified reads without buffering the blob in memory.
    pub async fn open_chunk_receiver(
        &self,
        sha256: &str,
    ) -> FedResult<
        Option<(
            u64,
            tokio::sync::mpsc::Receiver<std::result::Result<Bytes, std::io::Error>>,
        )>,
    > {
        Ok(match self.open_range_chunk_receiver(sha256, None).await? {
            Some(BlobRangeStream::Full { total_bytes, rx }) => Some((total_bytes, rx)),
            _ => None,
        })
    }

    /// Open a 64 KiB chunk stream for HTTP responses without buffering the blob in memory.
    pub async fn open_chunk_stream(
        &self,
        sha256: &str,
    ) -> FedResult<
        Option<(
            u64,
            ReceiverStream<std::result::Result<Bytes, std::io::Error>>,
        )>,
    > {
        Ok(self
            .open_chunk_receiver(sha256)
            .await?
            .map(|(total_bytes, rx)| (total_bytes, ReceiverStream::new(rx))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn exercise_store(store: &BlobStore) {
        let data = b"chobits opendal payload".to_vec();
        let hash = sha256_hex(&data);
        assert!(!store.exists(&hash).await.unwrap());
        assert!(store.get_verified(&hash).await.unwrap().is_none());
        assert_eq!(store.stat_size(&hash).await.unwrap(), None);

        store.put_verified(&hash, &data).await.unwrap();
        store.put_verified(&hash, &data).await.unwrap();
        assert!(store.exists(&hash).await.unwrap());
        assert_eq!(
            store.stat_size(&hash).await.unwrap(),
            Some(data.len() as u64)
        );
        assert_eq!(
            store.get_verified(&hash).await.unwrap().as_deref(),
            Some(data.as_slice())
        );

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
        let copied = store
            .read_to_file_streaming(&big_hash, &big_dest)
            .await
            .unwrap();
        assert_eq!(copied, big_payload.len() as u64);
        assert_eq!(std::fs::read(&big_dest).unwrap(), big_payload);

        // Verify byte-range slicing across 64 KiB chunk boundaries and suffix / 416 cases
        for (hdr, expected_slice) in [
            ("bytes=0-1", &big_payload[0..2]),
            ("bytes=65530-65550", &big_payload[65530..65551]),
            ("bytes=-17", &big_payload[big_payload.len() - 17..]),
        ] {
            let Some(BlobRangeStream::Partial {
                total_bytes,
                slice,
                mut rx,
            }) = store
                .open_range_chunk_receiver(&big_hash, Some(hdr))
                .await
                .unwrap()
            else {
                panic!("expected Partial for {hdr}");
            };
            assert_eq!(total_bytes, big_payload.len() as u64);
            assert_eq!(slice.len(), expected_slice.len() as u64);
            let mut got = Vec::new();
            while let Some(chunk) = rx.recv().await {
                got.extend_from_slice(&chunk.unwrap());
            }
            assert_eq!(got.as_slice(), expected_slice, "mismatch for {hdr}");
        }
        assert!(matches!(
            store
                .open_range_chunk_receiver(&big_hash, Some("bytes=999999-"))
                .await
                .unwrap(),
            Some(BlobRangeStream::Unsatisfiable { .. })
        ));

        assert!(matches!(
            store.put_file_streaming(&big_src, None, 1024).await,
            Err(FedError::PayloadTooLarge(_))
        ));

        let wrong_hash = "0".repeat(64);
        assert!(matches!(
            store.put_verified(&wrong_hash, &data).await,
            Err(FedError::BadRequest(_))
        ));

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
