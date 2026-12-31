use crate::blobs::{BLOB_STREAM_CHUNK_BYTES, BlobRangeStream, BlobStore, purge_staging_dir};
use axum::body::Bytes;
use chobits_protocol::service_boundaries::{
    BoxFuture, ServiceReadyState, ShareIngestStreamReq, ShareObjectStream, SharePeerFetchReq,
    ShareService, StoredBlobResult,
};
use chobits_protocol::types::{FedError, FedResult};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use uuid::Uuid;

/// RAII guard tracking active writers against the Share Server so offline GC can
/// verify exclusive access (`active_writers() == 0`) before sweeping.
struct ActiveWriterGuard {
    counter: Arc<AtomicUsize>,
}

impl ActiveWriterGuard {
    fn new(counter: &Arc<AtomicUsize>) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self {
            counter: Arc::clone(counter),
        }
    }
}

impl Drop for ActiveWriterGuard {
    fn drop(&mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Private RAII staging file (`<staging_root>/ingest-<uuid>.part`) deleted automatically on drop.
struct TempStageFile {
    path: PathBuf,
}

impl TempStageFile {
    fn new(staging_root: &Path) -> FedResult<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(staging_root)
                .map_err(|e| {
                    FedError::babylon_unavailable(format!(
                        "Failed creating Share Server staging directory: {e}"
                    ))
                })?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(staging_root).map_err(|e| {
                FedError::babylon_unavailable(format!(
                    "Failed creating Share Server staging directory: {e}"
                ))
            })?;
        }
        Ok(Self {
            path: staging_root.join(format!("ingest-{}.part", Uuid::new_v4().hyphenated())),
        })
    }
}

impl Drop for TempStageFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Map backend storage I/O/availability errors to `503 babylon_unavailable`, preserving
/// validation, authorization, conflict, not-found, and payload-size errors.
fn map_share_storage_err(err: FedError, blobs: &BlobStore) -> FedError {
    match err {
        FedError::BadRequest(_)
        | FedError::BadRequestWithDetails { .. }
        | FedError::Unauthorized(_)
        | FedError::UnauthorizedWithDetails { .. }
        | FedError::Forbidden(_)
        | FedError::ForbiddenWithDetails { .. }
        | FedError::NotFound(_)
        | FedError::Gone(_)
        | FedError::Conflict { .. }
        | FedError::PayloadTooLarge(_) => err,
        FedError::UnavailableWithDetails { .. } if err.is_babylon_unavailable() => err,
        other => {
            let reason = if !blobs.is_fs_root_available() {
                "Share Server storage root is unavailable".to_owned()
            } else {
                format!("Share Server storage backend unavailable: {other}")
            };
            FedError::babylon_unavailable(reason)
        }
    }
}

type PeerClient = dyn Fn(&SharePeerFetchReq) -> FedResult<reqwest::Client> + Send + Sync;

/// Babylon implementation of [`ShareService`] backed by [`BlobStore`] (OpenDAL).
///
/// Consolidates device uploads, workspace imports, and peer blob fetches behind one
/// 64 KiB streaming verification pipeline and tracks live writers for offline GC.
#[derive(Clone)]
pub struct LocalShareService {
    blobs: BlobStore,
    peer_client: Arc<PeerClient>,
    active_writers: Arc<AtomicUsize>,
}

impl LocalShareService {
    pub fn new(blobs: BlobStore) -> Self {
        Self {
            blobs,
            peer_client: Arc::new(|_| {
                Err(FedError::babylon_unavailable(
                    "Peer transfers require a Share Server identity",
                ))
            }),
            active_writers: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub fn with_peer_client(
        mut self,
        client: impl Fn(&SharePeerFetchReq) -> FedResult<reqwest::Client> + Send + Sync + 'static,
    ) -> Self {
        self.peer_client = Arc::new(client);
        self
    }

    pub fn blobs(&self) -> &BlobStore {
        &self.blobs
    }

    pub fn active_writers(&self) -> usize {
        self.active_writers.load(Ordering::SeqCst)
    }

    pub fn active_writers_counter(&self) -> Arc<AtomicUsize> {
        Arc::clone(&self.active_writers)
    }

    pub async fn open_range_stream(
        &self,
        sha256: &str,
        range_header: Option<&str>,
    ) -> FedResult<BlobRangeStream> {
        self.open_http_range_stream(sha256, range_header, None, true)
            .await
    }

    pub async fn open_http_range_stream(
        &self,
        sha256: &str,
        range_header: Option<&str>,
        if_range_header: Option<&str>,
        include_body: bool,
    ) -> FedResult<BlobRangeStream> {
        let normalized = sha256.trim().to_ascii_lowercase();
        let _ = BlobStore::blob_key(&normalized)?;
        if !self.blobs.is_fs_root_available() {
            return Err(FedError::babylon_unavailable(
                "Share Server storage root is unavailable",
            ));
        }
        let Some(stream) = self
            .blobs
            .open_range_chunk_receiver_with_options(
                &normalized,
                range_header,
                if_range_header,
                include_body,
            )
            .await
            .map_err(|e| map_share_storage_err(e, &self.blobs))?
        else {
            return Err(FedError::NotFound(format!("Blob '{normalized}' not found")));
        };
        Ok(stream)
    }
}

impl ShareService for LocalShareService {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async move {
            if self.blobs.check_ready().await {
                ServiceReadyState::Ok
            } else {
                ServiceReadyState::Unavailable
            }
        })
    }

    fn ingest_stream(
        &self,
        mut req: ShareIngestStreamReq,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>> {
        Box::pin(async move {
            let _writer_guard = ActiveWriterGuard::new(&self.active_writers);

            let expected_sha = match req.expected_sha256 {
                Some(raw) => {
                    let norm = raw.trim().to_ascii_lowercase();
                    let _ = BlobStore::blob_key(&norm)?;
                    Some(norm)
                }
                None => None,
            };

            if let Some(exp_size) = req.expected_size
                && exp_size > req.max_bytes
            {
                return Err(FedError::PayloadTooLarge(format!(
                    "Declared blob size {exp_size} exceeds maximum allowed size of {} bytes",
                    req.max_bytes
                )));
            }

            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }

            let stage = TempStageFile::new(self.blobs.staging_root())?;
            let mut file = tokio::fs::File::create(&stage.path).await.map_err(|e| {
                FedError::babylon_unavailable(format!("Failed creating Share Server stage file: {e}"))
            })?;

            let mut hasher = Sha256::new();
            let mut total_bytes = 0u64;

            while let Some(chunk_res) = req.chunks.recv().await {
                let chunk = chunk_res.map_err(|e| {
                    FedError::babylon_unavailable(format!("Artifact ingest stream interrupted: {e}"))
                })?;
                for slice in chunk.chunks(BLOB_STREAM_CHUNK_BYTES) {
                    total_bytes = total_bytes
                        .checked_add(slice.len() as u64)
                        .ok_or_else(|| FedError::PayloadTooLarge("Blob size overflow".into()))?;
                    if total_bytes > req.max_bytes {
                        return Err(FedError::PayloadTooLarge(format!(
                            "Blob exceeds maximum allowed size of {} bytes",
                            req.max_bytes
                        )));
                    }
                    hasher.update(slice);
                    file.write_all(slice).await.map_err(|e| {
                        FedError::babylon_unavailable(format!(
                            "Failed writing Share Server stage file: {e}"
                        ))
                    })?;
                }
            }

            file.flush().await.map_err(|e| {
                FedError::babylon_unavailable(format!("Failed flushing Share Server stage file: {e}"))
            })?;
            drop(file);

            if let Some(exp_size) = req.expected_size
                && total_bytes != exp_size
            {
                return Err(FedError::conflict(format!(
                    "Blob size mismatch: expected {exp_size}, got {total_bytes}"
                )));
            }

            let sha = hex::encode(hasher.finalize());
            if let Some(ref exp_sha) = expected_sha
                && sha != *exp_sha
            {
                return Err(FedError::conflict(format!(
                    "Blob SHA-256 mismatch: expected {exp_sha}, got {sha}"
                )));
            }

            let (stored_sha, stored_len) = self
                .blobs
                .put_file_streaming(&stage.path, Some(&sha), req.max_bytes)
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))?;

            Ok(StoredBlobResult {
                sha256: stored_sha,
                size_bytes: stored_len,
            })
        })
    }

    fn put_verified_bytes(
        &self,
        expected_sha256: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let _writer_guard = ActiveWriterGuard::new(&self.active_writers);
            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }
            self.blobs
                .put_verified(&expected_sha256, &bytes)
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))
        })
    }

    fn exists(&self, sha256: String) -> BoxFuture<'_, FedResult<bool>> {
        Box::pin(async move {
            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }
            self.blobs
                .exists(&sha256)
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))
        })
    }

    fn open_stream(
        &self,
        sha256: String,
        expected_size: Option<u64>,
    ) -> BoxFuture<'_, FedResult<ShareObjectStream>> {
        Box::pin(async move {
            let normalized = sha256.trim().to_ascii_lowercase();
            let _ = BlobStore::blob_key(&normalized)?;
            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }
            let Some((size_bytes, rx)) = self
                .blobs
                .open_chunk_receiver(&normalized)
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))?
            else {
                return Err(FedError::NotFound(format!("Blob '{normalized}' not found")));
            };
            if let Some(exp) = expected_size
                && size_bytes != exp
            {
                return Err(FedError::conflict(format!(
                    "Stored blob '{normalized}' size mismatch: expected {exp}, got {size_bytes}"
                )));
            }
            Ok(ShareObjectStream {
                sha256: normalized,
                size_bytes,
                rx,
            })
        })
    }

    fn fetch_from_peer(
        &self,
        req: SharePeerFetchReq,
        local_site_id: String,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>> {
        Box::pin(async move {
            let sha_lower = req.sha256.trim().to_ascii_lowercase();
            let _ = BlobStore::blob_key(&sha_lower)?;
            if req.expected_size > req.max_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Blob {sha_lower} size {} exceeds max_bytes {}",
                    req.expected_size, req.max_bytes
                )));
            }
            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }

            let origin = req.peer_babylon_origin.trim_end_matches('/');
            if origin.is_empty() {
                return Err(FedError::babylon_unavailable(format!(
                    "Peer '{}' has empty share origin",
                    req.source_site
                )));
            }
            let mut url =
                reqwest::Url::parse(&format!("{origin}/peer/v1/blobs/{sha_lower}"))
                    .map_err(|e| FedError::BadRequest(format!("Invalid peer blob URL: {e}")))?;
            {
                let mut pairs = url.query_pairs_mut();
                pairs.append_pair("home_site", &req.thread.home_site);
                pairs.append_pair("thread_id", &req.thread.thread_id);
                if let Some(op_id) = req.operation_id {
                    pairs.append_pair("operation_id", &op_id.hyphenated().to_string());
                }
            }

            let peer_client = (self.peer_client)(&req)?;
            let mut resp = peer_client
                .get(url.clone())
                .header("x-chobits-peer-site", &local_site_id)
                .send()
                .await
                .map_err(|e| {
                    FedError::babylon_unavailable(format!("Peer blob fetch from {url} failed: {e}"))
                })?;

            let status = resp.status();
            if status.is_redirection() || resp.url().as_str() != url.as_str() {
                return Err(FedError::BadRequest(format!(
                    "Peer blob fetch from {url} attempted redirect (HTTP {status})"
                )));
            }

            if !status.is_success() {
                let msg = format!("Peer blob fetch from {url} returned HTTP {status}");
                return Err(match status {
                    reqwest::StatusCode::FORBIDDEN => FedError::Forbidden(msg),
                    reqwest::StatusCode::NOT_FOUND => FedError::NotFound(msg),
                    reqwest::StatusCode::BAD_REQUEST => FedError::BadRequest(msg),
                    reqwest::StatusCode::CONFLICT => FedError::conflict(msg),
                    reqwest::StatusCode::PAYLOAD_TOO_LARGE => FedError::PayloadTooLarge(msg),
                    _ => FedError::babylon_unavailable(msg),
                });
            }

            let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(8);
            tokio::spawn(async move {
                loop {
                    match resp.chunk().await {
                        Ok(Some(chunk)) => {
                            if tx.send(Ok(chunk)).await.is_err() {
                                break;
                            }
                        }
                        Ok(None) => break,
                        Err(e) => {
                            let _ = tx
                                .send(Err(format!("Peer blob stream read failed: {e}")))
                                .await;
                            break;
                        }
                    }
                }
            });

            self.ingest_stream(ShareIngestStreamReq {
                max_bytes: req.max_bytes,
                expected_sha256: Some(sha_lower),
                expected_size: Some(req.expected_size),
                chunks: rx,
            })
            .await
        })
    }

    fn list_complete_digests(&self) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async move {
            self.blobs
                .list_complete_digests()
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))
        })
    }

    fn delete_object(&self, sha256: String) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            if !self.blobs.is_fs_root_available() {
                return Err(FedError::babylon_unavailable(
                    "Share Server storage root is unavailable",
                ));
            }
            self.blobs
                .delete(&sha256)
                .await
                .map_err(|e| map_share_storage_err(e, &self.blobs))
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.active_writers.load(Ordering::SeqCst) == 0 {
                let _ = purge_staging_dir(self.blobs.staging_root());
            }
        })
    }

    fn active_writers(&self) -> usize {
        self.active_writers.load(Ordering::SeqCst)
    }
}

// ---------------------------------------------------------------------------
// Standalone Share Server Ingress, Peer mTLS Transfer Router & Runner
// ---------------------------------------------------------------------------

use crate::internal_rpc::{
    InternalCoreCallbackClient, PeerBlobAuthReq, ShareInternalState, StudioCorsConfig,
    chunk_bytes_stream, share_internal_routes, studio_cors_middleware,
};
use crate::spiffe::{
    PeerSpiffeId, SpiffeTransport,
    internal_pki::{configured_internal_mtls, load_or_provision_internal_mtls},
    serve_axum_with_internal_loopback_mtls_until, serve_axum_with_spiffe_mtls,
};
use axum::{
    Extension, Form, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path as RoutePath, Query, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use chobits_protocol::blobs::{guess_media_type, sanitize_attachment_name};
use chobits_protocol::grants::{CommitBlobStageRequest, VerifyGrantRequest};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use tokio_stream::wrappers::ReceiverStream;

/// State for the standalone Babylon client ingress (`site.babylon.listen_addr`).
#[derive(Clone)]
pub struct ShareIngressState {
    pub share: Arc<LocalShareService>,
    pub core: InternalCoreCallbackClient,
    pub max_blob_bytes: u64,
    pub cors: StudioCorsConfig,
}

/// State for the standalone Babylon peer mTLS transfer listener (`site.babylon.peer_listen_addr`).
#[derive(Clone)]
pub struct SharePeerIngressState {
    pub share: Arc<LocalShareService>,
    pub core: InternalCoreCallbackClient,
    pub allowed_trust_domains: Vec<String>,
}

fn extract_bearer_grant(headers: &HeaderMap) -> FedResult<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| FedError::Unauthorized("Missing Bearer grant token".into()))
}

fn sanitize_download_media_type(mt: &str) -> &str {
    let lower = mt.to_ascii_lowercase();
    if lower.contains("html")
        || lower.contains("svg")
        || lower.contains("javascript")
        || lower.contains("xml")
    {
        "application/octet-stream"
    } else {
        mt
    }
}

/// Build the Share Server client ingress router (`/api/v1/blobs`, `/api/v1/blobs/{sha256}`,
/// `/api/v1/blobs/{sha256}/download`) with exact Studio-origin CORS and Core grant callbacks.
pub fn share_ingress_router(state: ShareIngressState) -> Router {
    let cors_cfg = state.cors.clone();
    Router::new()
        .route(
            "/api/v1/blobs",
            post(share_ingress_upload_blob).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/v1/blobs/{sha256}", get(share_ingress_download_blob))
        .route(
            "/api/v1/blobs/{sha256}/download",
            post(share_ingress_download_blob_form).layer(DefaultBodyLimit::max(4096)),
        )
        .route(
            "/{*rest}",
            any(|| async {
                FedError::NotFound("Unknown Share Server endpoint".into()).into_response()
            }),
        )
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            cors_cfg,
            studio_cors_middleware,
        ))
}

async fn share_ingress_upload_blob(
    State(state): State<ShareIngressState>,
    headers: HeaderMap,
    Query(query): Query<BTreeMap<String, String>>,
    body: Body,
) -> FedResult<Json<Value>> {
    let token = extract_bearer_grant(&headers)?;
    let content_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "babylon".to_owned(),
            method: "POST".to_owned(),
            path: "/api/v1/blobs".to_owned(),
            query: query.clone(),
            if_none_match: None,
            content_type: content_type.clone(),
            consume: true,
        })
        .await?;

    let effective_max = grant.max_bytes.min(state.max_blob_bytes);
    let expected_sha256 = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("sha256"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let expected_size = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("size_bytes"))
        .and_then(Value::as_u64);

    let (pump, rx) = chunk_bytes_stream(body);
    let stored = state
        .share
        .ingest_stream(ShareIngestStreamReq {
            max_bytes: effective_max,
            expected_sha256,
            expected_size,
            chunks: rx,
        })
        .await;
    pump.abort();
    let stored = stored?;

    let name = query
        .get("name")
        .map(String::as_str)
        .map(sanitize_attachment_name)
        .unwrap_or_else(|| "artifact.bin".to_owned());
    let media_type = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("media_type"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(content_type)
        .unwrap_or_else(|| guess_media_type(&name).to_owned());
    let format = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("format"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let file_count = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("file_count"))
        .and_then(Value::as_i64);
    let base_commit = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("base_commit"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let manifest = state
        .core
        .commit_blob_stage(CommitBlobStageRequest {
            grant_id: grant.grant_id,
            actor_address: grant.actor_address,
            is_human: grant.is_human,
            user_id: grant.user_id,
            attempt_id: grant.attempt_id,
            thread: grant.thread,
            sha256: stored.sha256,
            name,
            media_type,
            size_bytes: stored.size_bytes,
            format,
            file_count,
            base_commit,
        })
        .await?;
    Ok(Json(manifest))
}

async fn stream_verified_blob_download(
    state: &ShareIngressState,
    sha: &str,
    intent: Option<&Value>,
    range_header: Option<&str>,
    if_range_header: Option<&str>,
    include_body: bool,
) -> FedResult<Response> {
    let range_stream = state
        .share
        .open_http_range_stream(sha, range_header, if_range_header, include_body)
        .await?;
    let name = intent
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .map(sanitize_attachment_name)
        .unwrap_or_else(|| "artifact.bin".to_owned());
    let raw_mt = intent
        .and_then(|v| v.get("media_type"))
        .and_then(Value::as_str)
        .unwrap_or_else(|| guess_media_type(&name));
    let effective_mt = sanitize_download_media_type(raw_mt);
    let etag = format!("\"{sha}\"");
    match range_stream {
        BlobRangeStream::Unsatisfiable { total_bytes } => Response::builder()
            .status(StatusCode::RANGE_NOT_SATISFIABLE)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_RANGE, format!("bytes */{total_bytes}"))
            .header(header::CONTENT_LENGTH, "0")
            .header(header::ETAG, etag)
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox")
            .body(Body::empty())
            .map_err(|e| FedError::Internal(e.into())),
        BlobRangeStream::Partial {
            total_bytes,
            slice,
            rx,
        } => Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, effective_mt)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_RANGE, slice.content_range_header(total_bytes))
            .header(header::CONTENT_LENGTH, slice.len().to_string())
            .header(header::ETAG, etag)
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            )
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox")
            .body(Body::from_stream(ReceiverStream::new(rx)))
            .map_err(|e| FedError::Internal(e.into())),
        BlobRangeStream::Full { total_bytes, rx } => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, effective_mt)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, total_bytes.to_string())
            .header(header::ETAG, etag)
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            )
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox")
            .body(Body::from_stream(ReceiverStream::new(rx)))
            .map_err(|e| FedError::Internal(e.into())),
    }
}

async fn share_ingress_download_blob(
    State(state): State<ShareIngressState>,
    method: Method,
    headers: HeaderMap,
    RoutePath(sha256): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> FedResult<Response> {
    let token = extract_bearer_grant(&headers)?;
    let range_header = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let if_range_header = headers
        .get(header::IF_RANGE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let sha = sha256.trim().to_ascii_lowercase();
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "babylon".to_owned(),
            method: "GET".to_owned(),
            path: format!("/api/v1/blobs/{sha}"),
            query,
            if_none_match: None,
            content_type: None,
            consume: false,
        })
        .await?;
    stream_verified_blob_download(
        &state,
        &sha,
        grant.intent.as_ref(),
        range_header.as_deref(),
        if_range_header.as_deref(),
        method != Method::HEAD,
    )
    .await
}

#[derive(Deserialize)]
struct DownloadGrantForm {
    grant: String,
}

async fn share_ingress_download_blob_form(
    State(state): State<ShareIngressState>,
    RoutePath(sha256): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
    Form(form): Form<DownloadGrantForm>,
) -> FedResult<Response> {
    let sha = sha256.trim().to_ascii_lowercase();
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token: form.grant,
            service: "babylon".to_owned(),
            method: "POST".to_owned(),
            path: format!("/api/v1/blobs/{sha}/download"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    stream_verified_blob_download(&state, &sha, grant.intent.as_ref(), None, None, true).await
}

#[derive(Deserialize)]
struct SharePeerBlobQuery {
    home_site: Option<String>,
    thread_id: Option<String>,
    operation_id: Option<String>,
}

/// Build the Share Server peer mTLS router (`GET /peer/v1/blobs/{sha256}`) requiring
/// strictly `spiffe://<trust_domain>/site/<peer_site>/share` client certificates.
pub fn share_peer_router(state: SharePeerIngressState) -> Router {
    Router::new()
        .route("/peer/v1/blobs/{sha256}", get(share_peer_download_blob))
        .route(
            "/{*rest}",
            any(|| async {
                FedError::NotFound("Unknown Share Server peer endpoint".into()).into_response()
            }),
        )
        .with_state(state)
}

async fn share_peer_download_blob(
    State(state): State<SharePeerIngressState>,
    peer_svid: Option<Extension<PeerSpiffeId>>,
    RoutePath(sha256): RoutePath<String>,
    Query(q): Query<SharePeerBlobQuery>,
) -> FedResult<Response> {
    let Some(Extension(PeerSpiffeId(spiffe_id))) = peer_svid else {
        return Err(FedError::Forbidden(
            "Verified SPIFFE /site/<id>/babylon mTLS certificate required".into(),
        ));
    };
    let Some(peer_site) = spiffe_id.babylon_site_id_in(&state.allowed_trust_domains) else {
        return Err(FedError::Forbidden(format!(
            "SPIFFE identity '{}' is not authorized for Babylon peer transfers (expected /site/<id>/babylon)",
            spiffe_id
        )));
    };
    let sha = sha256.trim().to_ascii_lowercase();
    let home_site = q
        .home_site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("home_site query parameter required".into()))?
        .to_owned();
    let thread_id = q
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("thread_id query parameter required".into()))?
        .to_owned();
    let operation_id = q
        .operation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let auth = state
        .core
        .peer_blob_auth(PeerBlobAuthReq {
            peer_site: peer_site.to_owned(),
            peer_trust_domain: spiffe_id.trust_domain().to_owned(),
            home_site,
            thread_id,
            operation_id,
            sha256: sha.clone(),
        })
        .await?;
    if !auth.authorized {
        return Err(FedError::Forbidden(
            "Peer blob transfer denied by core".into(),
        ));
    }

    let stream_obj = state.share.open_stream(sha, auth.size_bytes).await?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, stream_obj.size_bytes.to_string())
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from_stream(ReceiverStream::new(stream_obj.rx)))
        .map_err(|e| FedError::Internal(e.into()))
}

/// CLI options for `babylon`.
#[derive(Debug, Clone, PartialEq, Eq, Default, clap::Args)]
pub struct ServeShareArgs {
    /// Validate configuration and exit without binding listeners or opening storage.
    #[arg(long)]
    pub check: bool,
    /// Path to JSON config file.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Client ingress IP:port (overrides `site.babylon.listen_addr`).
    #[arg(long)]
    pub listen: Option<String>,
    /// Loopback internal mTLS IP:port (overrides `site.babylon.internal_listen_addr`).
    #[arg(long)]
    pub internal_listen: Option<String>,
    /// Optional peer mTLS IP:port (overrides `site.babylon.peer_listen_addr`).
    #[arg(long)]
    pub peer_listen: Option<String>,
    /// State directory override.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Site ID override.
    #[arg(long)]
    pub site_id: Option<String>,
}

async fn wait_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

/// Run the standalone Share Server (`babylon`).
pub async fn run_share_server(args: ServeShareArgs) -> anyhow::Result<()> {
    let mut settings = crate::config::Settings::load_from_path(args.config.as_deref())?;
    settings.apply_cli_serve_overrides(
        None,
        None,
        false,
        args.state_dir.as_deref(),
        None,
        args.site_id.as_deref(),
    );
    settings.apply_babylon_overrides(args.listen, args.internal_listen, args.peer_listen);
    crate::init_logging(settings.log_filter())?;
    let site = settings.babylon_site()?;
    let transport = SpiffeTransport::initialize(&settings).await?;
    if site.babylon.peer_listen_addr.is_some() && transport.svid.is_none() {
        anyhow::bail!(
            "site.babylon.peer_listen_addr requires an active SPIFFE X.509-SVID (/site/<id>/babylon)"
        );
    }
    if args.check {
        configured_internal_mtls(&site.internal, &site.site_id, "babylon", &transport)?;
        println!("Babylon storage for site {} configuration OK", site.site_id);
        return Ok(());
    }

    let mtls = load_or_provision_internal_mtls(
        &site.internal,
        &site.site_id,
        "babylon",
        &transport,
        &site.state_dir,
    )?;

    let blobs = BlobStore::from_config(&site.storage)?;
    let mut share = LocalShareService::new(blobs);
    if let Some(svid) = transport.svid.clone() {
        let domains = transport.domains.clone();
        share = share.with_peer_client(move |req| {
            let domain = req
                .peer_trust_domain
                .as_ref()
                .ok_or_else(|| FedError::Forbidden("Missing pinned peer trust domain".into()))?;
            if !domains.contains(domain) {
                return Err(FedError::Forbidden("Untrusted Babylon domain".into()));
            }
            crate::spiffe::build_reqwest_client(
                &svid,
                vec![domain.clone()],
                Some(format!("/site/{}/babylon", req.source_site)),
                std::time::Duration::from_secs(60),
            )
            .map_err(|e| {
                FedError::babylon_unavailable(format!("Building peer share TLS client: {e}"))
            })
        });
    }
    let share = Arc::new(share);
    share.cleanup_abandoned_staging().await;

    let core_cb =
        InternalCoreCallbackClient::new(site.internal.core_listen_addr, &site.site_id, &mtls)?;

    let client_listener = tokio::net::TcpListener::bind(site.babylon.listen_addr).await?;
    let internal_listener =
        tokio::net::TcpListener::bind(site.babylon.internal_listen_addr).await?;
    let peer_listener = match site.babylon.peer_listen_addr {
        Some(addr) => Some(tokio::net::TcpListener::bind(addr).await?),
        None => None,
    };

    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        wait_shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    let cors = StudioCorsConfig {
        studio_origin: site.babylon.studio_origin.clone(),
        self_origin: site
            .babylon
            .public_origin
            .clone()
            .or_else(|| Some(format!("http://{}", site.babylon.listen_addr))),
        preview_domain: site.preview_domain.clone(),
    };

    let ingress_app = share_ingress_router(ShareIngressState {
        share: share.clone(),
        core: core_cb.clone(),
        max_blob_bytes: site.max_blob_bytes,
        cors,
    });
    let internal_app = share_internal_routes(
        ShareInternalState {
            share: share.clone(),
            site_id: site.site_id.clone(),
            max_blob_bytes: site.max_blob_bytes,
        },
        vec![mtls.trust_domain.clone()],
    );

    let mut client_rx = shutdown_rx.clone();
    let client_fut = async move {
        axum::serve(
            client_listener,
            ingress_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            if !*client_rx.borrow() {
                while client_rx.changed().await.is_ok() {
                    if *client_rx.borrow() {
                        break;
                    }
                }
            }
        })
        .await
        .map_err(anyhow::Error::from)
    };

    let internal_fut = serve_axum_with_internal_loopback_mtls_until(
        internal_listener,
        internal_app,
        mtls.svid.clone(),
        vec![mtls.trust_domain.clone()],
        shutdown_rx.clone(),
    );

    let peer_fut = async move {
        if let (Some(listener), Some(svid)) = (peer_listener, transport.svid) {
            let peer_app = share_peer_router(SharePeerIngressState {
                share,
                core: core_cb,
                allowed_trust_domains: transport.domains.clone(),
            });
            let mut rx = shutdown_rx;
            tokio::select! {
                res = serve_axum_with_spiffe_mtls(
                    listener,
                    peer_app,
                    svid,
                    transport.domains,
                    true,
                ) => res,
                _ = async {
                    if !*rx.borrow() {
                        while rx.changed().await.is_ok() {
                            if *rx.borrow() {
                                break;
                            }
                        }
                    }
                } => Ok(()),
            }
        } else {
            Ok::<(), anyhow::Error>(())
        }
    };

    tracing::info!(
        site = %site.site_id,
        ingress = %site.babylon.listen_addr,
        internal = %site.babylon.internal_listen_addr,
        "Babylon service ready"
    );
    tokio::try_join!(client_fut, internal_fut, peer_fut)?;
    Ok(())
}
