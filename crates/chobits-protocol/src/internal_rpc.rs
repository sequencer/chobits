//! Internal loopback mTLS RPC transport, concurrency budgets, Studio CORS middleware,
//! and strict authority validation between Core, Workspace, and the Share Server
//! (`docs/server-spec.md` §7.3–§7.5, §8.4).

use crate::blobs::BLOB_STREAM_CHUNK_BYTES;
use crate::grants::{CommitBlobStageRequest, VerifiedGrant, VerifyGrantRequest};
use crate::service_boundaries::{
    DirIdentity, GitCredentials, PrepareCheckoutSpec, ProbeRepositoryReq, WorkspaceGitCloneReq,
    WorkspaceGitFetchReq, WorkspaceGitPushReq,
};
use crate::spiffe::{InternalMtlsMaterial, PeerSpiffeId};
use crate::types::{FedError, FedResult, HttpErrorEnvelope, ThreadRef};
use axum::{
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsConnector;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;
use zeroize::Zeroizing;

pub const INTERNAL_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
pub const INTERNAL_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5);
pub const INTERNAL_RPC_TIMEOUT: Duration = Duration::from_secs(30);
pub const INTERNAL_CHECKOUT_TIMEOUT: Duration = Duration::from_secs(120);

/// Isolated concurrency semaphores preventing outbound saturation from starving
/// readiness probes or inbound core callbacks (`docs/server-spec.md` §7.3).
#[derive(Clone)]
pub struct InternalRpcBudgets {
    pub probes: Arc<Semaphore>,
    pub callbacks: Arc<Semaphore>,
    pub outbound_workspace: Arc<Semaphore>,
    pub outbound_share: Arc<Semaphore>,
}

impl Default for InternalRpcBudgets {
    fn default() -> Self {
        Self {
            probes: Arc::new(Semaphore::new(8)),
            callbacks: Arc::new(Semaphore::new(64)),
            outbound_workspace: Arc::new(Semaphore::new(32)),
            outbound_share: Arc::new(Semaphore::new(32)),
        }
    }
}

/// Verified internal caller service name (`"core"`, `"babylon"`, or `"aigis"`).
#[derive(Debug, Clone)]
pub struct InternalCallerService(pub String);

#[derive(Clone)]
pub struct InternalAuthConfig {
    pub site_id: String,
    pub allowed_domains: Vec<String>,
    pub allowed_services: Vec<&'static str>,
}

pub async fn verify_internal_mtls_caller(
    State(cfg): State<InternalAuthConfig>,
    mut req: Request,
    next: Next,
) -> Response {
    let Some(PeerSpiffeId(spiffe_id)) = req.extensions().get::<PeerSpiffeId>().cloned() else {
        return FedError::Forbidden("Verified internal mTLS client certificate required".into())
            .into_response();
    };
    let Some(svc) = spiffe_id.internal_service_or_spiffe_in(
        &cfg.allowed_domains,
        &cfg.site_id,
        &cfg.allowed_services,
    ) else {
        return FedError::Forbidden(format!(
            "SPIFFE identity '{}' is not authorized for this internal route",
            spiffe_id
        ))
        .into_response();
    };
    req.extensions_mut()
        .insert(InternalCallerService(svc.to_owned()));
    next.run(req).await
}

pub fn require_caller(caller: &InternalCallerService, allowed: &[&str]) -> FedResult<()> {
    if allowed.contains(&caller.0.as_str()) {
        Ok(())
    } else {
        Err(FedError::Forbidden(format!(
            "Internal caller '{}' is not permitted on this endpoint",
            caller.0
        )))
    }
}

// ---------------------------------------------------------------------------
// Wire DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WireGitCredentials {
    Anonymous,
    Https {
        username: String,
        password_b64: String,
    },
    Ssh {
        private_key_b64: String,
    },
}

impl From<GitCredentials> for WireGitCredentials {
    fn from(cred: GitCredentials) -> Self {
        use base64::Engine;
        match cred {
            GitCredentials::Anonymous => Self::Anonymous,
            GitCredentials::Https { username, password } => Self::Https {
                username,
                password_b64: base64::engine::general_purpose::STANDARD.encode(password.as_slice()),
            },
            GitCredentials::Ssh { private_key } => Self::Ssh {
                private_key_b64: base64::engine::general_purpose::STANDARD
                    .encode(private_key.as_slice()),
            },
        }
    }
}

impl TryFrom<WireGitCredentials> for GitCredentials {
    type Error = FedError;

    fn try_from(wire: WireGitCredentials) -> FedResult<Self> {
        use base64::Engine;
        match wire {
            WireGitCredentials::Anonymous => Ok(Self::Anonymous),
            WireGitCredentials::Https {
                username,
                password_b64,
            } => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(password_b64.as_bytes())
                    .map_err(|_| {
                        FedError::BadRequest("Invalid base64 in git credentials".into())
                    })?;
                Ok(Self::Https {
                    username,
                    password: Zeroizing::new(bytes),
                })
            }
            WireGitCredentials::Ssh { private_key_b64 } => {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(private_key_b64.as_bytes())
                    .map_err(|_| FedError::BadRequest("Invalid base64 in SSH key".into()))?;
                Ok(Self::Ssh {
                    private_key: Zeroizing::new(bytes),
                })
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPrepareReq {
    pub spec: PrepareCheckoutSpec,
    #[serde(default)]
    pub credentials: Option<WireGitCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPublishReq {
    pub workspace_id: String,
    pub preparation_id: String,
    pub expected_identity: DirIdentity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalInspectReq {
    pub workspace_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalInspectResp {
    pub identity: Option<DirIdentity>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalProbeRepoReq {
    pub req: ProbeRepositoryReq,
    #[serde(default)]
    pub credentials: Option<WireGitCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalGitCloneReq {
    pub req: WorkspaceGitCloneReq,
    #[serde(default)]
    pub credentials: Option<WireGitCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalGitFetchReq {
    pub req: WorkspaceGitFetchReq,
    #[serde(default)]
    pub credentials: Option<WireGitCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalGitPushReq {
    pub req: WorkspaceGitPushReq,
    #[serde(default)]
    pub credentials: Option<WireGitCredentials>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPathQuery {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalFolderReq {
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalRenameReq {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalDeleteReq {
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerBlobAuthReq {
    pub peer_site: String,
    pub peer_trust_domain: String,
    pub home_site: String,
    pub thread_id: String,
    #[serde(default)]
    pub operation_id: Option<String>,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerBlobAuthResp {
    pub authorized: bool,
    pub media_type: Option<String>,
    pub size_bytes: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewAccessReq {
    pub user_id: Uuid,
    pub actor_address: String,
    pub home_site: String,
    pub thread_id: String,
    #[serde(default)]
    pub plugin_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewAccessResp {
    pub allowed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewTicketConsumeReq {
    pub instance_id: String,
    pub ticket: String,
    pub user_id: Uuid,
    pub actor_address: String,
    pub home_site: String,
    pub thread_id: String,
    pub plugin_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewTicketConsumeResp {
    pub allowed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPreviewStartReq {
    pub actor_address: String,
    pub user_id: Uuid,
    pub thread: ThreadRef,
    pub workspace_id: Uuid,
    pub plugin: String,
    pub name: String,
    pub inputs: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPreviewListReq {
    pub workspace_id: Uuid,
    pub user_id: Uuid,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPreviewInstanceOpReq {
    pub instance_id: String,
    pub user_id: Uuid,
    pub thread: ThreadRef,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPreviewRevokeReq {
    #[serde(default)]
    pub plugin_id: Option<String>,
    #[serde(default)]
    pub thread: Option<ThreadRef>,
    #[serde(default)]
    pub user_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InternalPeerFetchWireReq {
    pub source_site: String,
    pub peer_babylon_origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_trust_domain: Option<String>,
    pub thread: ThreadRef,
    pub operation_id: Option<Uuid>,
    pub sha256: String,
    pub expected_size: u64,
    pub max_bytes: u64,
    pub local_site_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareInventoryResp {
    pub digests: Vec<String>,
    pub active_writers: usize,
}

// ---------------------------------------------------------------------------
// Error decoding helper for internal HTTP clients
// ---------------------------------------------------------------------------

pub async fn decode_remote_error(
    resp: reqwest::Response,
    unavailable_fn: impl Fn(String) -> FedError,
) -> FedError {
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    if let Ok(env) = serde_json::from_str::<HttpErrorEnvelope>(&text) {
        return match status.as_u16() {
            400 => match env.details {
                Some(d) => FedError::bad_request_with_details(env.error, d),
                None => FedError::BadRequest(env.error),
            },
            401 => match env.details {
                Some(d) => FedError::unauthorized_with_details(env.error, d),
                None => FedError::Unauthorized(env.error),
            },
            403 => match env.details {
                Some(d) => FedError::forbidden_with_details(env.error, d),
                None => FedError::Forbidden(env.error),
            },
            404 => FedError::NotFound(env.error),
            409 => match env.details {
                Some(d) => FedError::conflict_with_details(env.error, d),
                None => FedError::conflict(env.error),
            },
            410 => FedError::Gone(env.error),
            413 => FedError::PayloadTooLarge(env.error),
            503 => match env.details {
                Some(d) => FedError::unavailable_with_details(env.error, d),
                None => unavailable_fn(env.error),
            },
            _ => unavailable_fn(env.error),
        };
    }
    match status.as_u16() {
        400 => FedError::BadRequest(text),
        401 => FedError::Unauthorized(text),
        403 => FedError::Forbidden(text),
        404 => FedError::NotFound(text),
        409 => FedError::conflict(text),
        413 => FedError::PayloadTooLarge(text),
        _ => unavailable_fn(format!("Internal RPC returned HTTP {status}: {text}")),
    }
}

/// Stream a chunk receiver over internal loopback mTLS using Hyper HTTP/1.1 without buffering
/// the entire payload in memory.
pub async fn send_streaming_mtls_request(
    addr: SocketAddr,
    tls_cfg: Arc<rustls::ClientConfig>,
    method: Method,
    path_and_query: &str,
    headers: Vec<(header::HeaderName, String)>,
    chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    timeout: Duration,
    unavailable_fn: impl Fn(String) -> FedError,
) -> FedResult<(StatusCode, Vec<u8>)> {
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| unavailable_fn(format!("Timed out connecting to internal service {addr}")))?
        .map_err(|e| {
            unavailable_fn(format!("Failed connecting to internal service {addr}: {e}"))
        })?;
    let server_name = ServerName::IpAddress(addr.ip().into());
    let connector = TlsConnector::from(tls_cfg);
    let tls_stream =
        tokio::time::timeout(Duration::from_secs(5), connector.connect(server_name, tcp))
            .await
            .map_err(|_| unavailable_fn(format!("Internal TLS handshake timed out for {addr}")))?
            .map_err(|e| {
                unavailable_fn(format!("Internal TLS handshake failed for {addr}: {e}"))
            })?;

    let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls_stream))
        .await
        .map_err(|e| unavailable_fn(format!("Internal HTTP handshake failed: {e}")))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });

    let body_stream =
        ReceiverStream::new(chunks).map(|res| res.map_err(|e| std::io::Error::other(e)));
    let mut builder = hyper::Request::builder()
        .method(method)
        .uri(path_and_query)
        .header(header::HOST, addr.to_string());
    for (k, v) in headers {
        builder = builder.header(k, v);
    }
    let req = builder
        .body(Body::from_stream(body_stream))
        .map_err(|e| FedError::Internal(e.into()))?;

    let resp = tokio::time::timeout(timeout, sender.send_request(req))
        .await
        .map_err(|_| unavailable_fn("Internal streaming RPC timed out".into()))?
        .map_err(|e| unavailable_fn(format!("Internal streaming RPC failed: {e}")))?;

    let status = resp.status();
    let bytes = axum::body::to_bytes(Body::new(resp.into_body()), 4 * 1024 * 1024)
        .await
        .map_err(|e| unavailable_fn(format!("Reading internal streaming response failed: {e}")))?;
    Ok((status, bytes.to_vec()))
}

pub fn parse_raw_error_response(
    status: StatusCode,
    bytes: &[u8],
    unavailable_fn: impl Fn(String) -> FedError,
) -> FedError {
    let text = String::from_utf8_lossy(bytes).into_owned();
    if let Ok(env) = serde_json::from_str::<HttpErrorEnvelope>(&text) {
        return match status.as_u16() {
            400 => match env.details {
                Some(d) => FedError::bad_request_with_details(env.error, d),
                None => FedError::BadRequest(env.error),
            },
            401 => match env.details {
                Some(d) => FedError::unauthorized_with_details(env.error, d),
                None => FedError::Unauthorized(env.error),
            },
            403 => match env.details {
                Some(d) => FedError::forbidden_with_details(env.error, d),
                None => FedError::Forbidden(env.error),
            },
            404 => FedError::NotFound(env.error),
            409 => match env.details {
                Some(d) => FedError::conflict_with_details(env.error, d),
                None => FedError::conflict(env.error),
            },
            413 => FedError::PayloadTooLarge(env.error),
            503 => match env.details {
                Some(d) => FedError::unavailable_with_details(env.error, d),
                None => unavailable_fn(env.error),
            },
            _ => unavailable_fn(env.error),
        };
    }
    unavailable_fn(format!("Internal RPC returned HTTP {status}: {text}"))
}

// ---------------------------------------------------------------------------
// 6. Internal Core Callback Client (used by `babylon` & `aigis`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct InternalCoreCallbackClient {
    base_url: String,
    client: reqwest::Client,
}

impl InternalCoreCallbackClient {
    pub fn new(
        core_internal_addr: SocketAddr,
        site_id: &str,
        mtls: &InternalMtlsMaterial,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            core_internal_addr.ip().is_loopback(),
            "Core internal callback address must be loopback (got {core_internal_addr})"
        );
        let client = mtls.build_client_for_service(site_id, "core", INTERNAL_CALLBACK_TIMEOUT)?;
        Ok(Self {
            base_url: format!("https://{core_internal_addr}"),
            client,
        })
    }

    pub async fn verify_grant(&self, req: VerifyGrantRequest) -> FedResult<VerifiedGrant> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/callbacks/verify-grant",
                self.base_url
            ))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Core verify-grant callback failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::Unavailable).await);
        }
        resp.json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid verify-grant response: {e}")))
    }

    pub async fn commit_blob_stage(&self, req: CommitBlobStageRequest) -> FedResult<Value> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/callbacks/commit-blob-stage",
                self.base_url
            ))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Core commit-blob-stage callback failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::Unavailable).await);
        }
        resp.json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid commit-blob-stage response: {e}")))
    }

    pub async fn peer_blob_auth(&self, req: PeerBlobAuthReq) -> FedResult<PeerBlobAuthResp> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/callbacks/peer-blob-auth",
                self.base_url
            ))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Core peer-blob-auth callback failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::Unavailable).await);
        }
        resp.json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid peer-blob-auth response: {e}")))
    }

    pub async fn preview_access(&self, req: PreviewAccessReq) -> FedResult<bool> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/callbacks/preview-access",
                self.base_url
            ))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Core preview-access callback failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::Unavailable).await);
        }
        let body: PreviewAccessResp = resp
            .json()
            .await
            .map_err(|e| FedError::Unavailable(format!("Invalid preview-access response: {e}")))?;
        Ok(body.allowed)
    }

    pub async fn consume_preview_ticket(&self, req: PreviewTicketConsumeReq) -> FedResult<bool> {
        let resp = self
            .client
            .post(format!(
                "{}/internal/v1/callbacks/preview-ticket/consume",
                self.base_url
            ))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Core preview-ticket/consume callback failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::Unavailable).await);
        }
        let body: PreviewTicketConsumeResp = resp.json().await.map_err(|e| {
            FedError::Unavailable(format!("Invalid preview-ticket/consume response: {e}"))
        })?;
        Ok(body.allowed)
    }
}

// ---------------------------------------------------------------------------
// 7. Exact Studio-Origin CORS & Strict Authority Validation (`server-spec.md` §7.3)
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct StudioCorsConfig {
    pub studio_origin: Option<String>,
    pub self_origin: Option<String>,
    pub preview_domain: Option<String>,
}

/// Exact Studio-origin CORS middleware for dedicated `aigisOrigin` / `babylonOrigin` listeners.
/// Rejects browser requests from preview origins and unauthorized cross-origins.
pub async fn studio_cors_middleware(
    State(cfg): State<StudioCorsConfig>,
    req: Request,
    next: Next,
) -> Response {
    let origin_opt = req
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let Some(origin) = origin_opt else {
        if *req.method() == Method::OPTIONS {
            return StatusCode::FORBIDDEN.into_response();
        }
        return next.run(req).await;
    };

    // Explicitly reject preview origins on workspace/share APIs.
    if let Some(ref preview_domain) = cfg.preview_domain
        && let Ok(uri) = origin.parse::<axum::http::Uri>()
        && let Some(host) = uri.host()
        && (host.eq_ignore_ascii_case(preview_domain)
            || host
                .to_ascii_lowercase()
                .ends_with(&format!(".{}", preview_domain.to_ascii_lowercase())))
    {
        return FedError::Forbidden("Preview origins are forbidden on this API".into())
            .into_response();
    }

    let is_self = cfg
        .self_origin
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(&origin));
    let is_studio = cfg
        .studio_origin
        .as_deref()
        .is_some_and(|s| s.eq_ignore_ascii_case(&origin));

    if !is_self && !is_studio {
        return FedError::Forbidden("Origin not permitted by CORS policy".into()).into_response();
    }

    if *req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut(), &origin);
        return resp;
    }

    let mut resp = next.run(req).await;
    if is_studio {
        apply_cors_headers(resp.headers_mut(), &origin);
    }
    resp
}

fn apply_cors_headers(headers: &mut HeaderMap, origin: &str) {
    if let Ok(val) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, HEAD, POST, PUT, DELETE, OPTIONS"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        HeaderValue::from_static(
            "Authorization, Content-Type, If-None-Match, Accept, Range, If-Range",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static(
            "ETag, Content-Disposition, Content-Length, Content-Range, Accept-Ranges",
        ),
    );
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
}

/// Strictly parse and validate HTTP `Host` / HTTP/2 `:authority` BEFORE path matching.
///
/// - Ignores `X-Forwarded-Host` and `Forwarded`.
/// - Rejects missing, empty, duplicate, malformed, or conflicting `Host` vs `:authority` with `400`.
/// - Returns normalized `(lowercase_host, Option<port>)`.
pub fn extract_validated_authority(req: &Request) -> FedResult<(String, Option<u16>)> {
    let host_values: Vec<&HeaderValue> = req.headers().get_all(header::HOST).iter().collect();
    if host_values.len() > 1 {
        return Err(FedError::BadRequest("Duplicate Host header".into()));
    }
    let header_auth = match host_values.first() {
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| FedError::BadRequest("Invalid UTF-8 in Host header".into()))?;
            Some(parse_authority_token(s)?)
        }
        None => None,
    };
    let uri_auth = match req.uri().authority() {
        Some(a) => Some(parse_authority_token(a.as_str())?),
        None => None,
    };
    match (header_auth, uri_auth) {
        (Some(h), Some(u)) => {
            if h != u {
                return Err(FedError::BadRequest(
                    "Conflicting Host header and :authority pseudo-header".into(),
                ));
            }
            Ok(h)
        }
        (Some(h), None) => Ok(h),
        (None, Some(u)) => Ok(u),
        (None, None) => Err(FedError::BadRequest(
            "Missing Host / :authority header".into(),
        )),
    }
}

fn parse_authority_token(raw: &str) -> FedResult<(String, Option<u16>)> {
    if raw.is_empty()
        || raw.bytes().any(|b| {
            b <= 0x20 || b == 0x7f || b == b'@' || b == b'/' || b == b'\\' || b == b'?' || b == b'#'
        })
    {
        return Err(FedError::BadRequest("Malformed Host / :authority".into()));
    }
    let auth: axum::http::uri::Authority = raw
        .parse()
        .map_err(|_| FedError::BadRequest("Malformed Host / :authority".into()))?;
    let host = auth.host();
    if host.is_empty() {
        return Err(FedError::BadRequest(
            "Empty host in Host / :authority".into(),
        ));
    }
    Ok((host.to_ascii_lowercase(), auth.port_u16()))
}

/// Helper to read a `Bytes` channel into `ShareObjectStream` chunks of `BLOB_STREAM_CHUNK_BYTES`.
pub fn chunk_bytes_stream(
    body: Body,
) -> (
    tokio::task::JoinHandle<()>,
    mpsc::Receiver<std::result::Result<Bytes, String>>,
) {
    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(4);
    let handle = tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        while let Some(chunk_res) = stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    for slice in chunk.chunks(BLOB_STREAM_CHUNK_BYTES) {
                        if tx.send(Ok(Bytes::copy_from_slice(slice))).await.is_err() {
                            return;
                        }
                    }
                }
                Err(err) => {
                    let _ = tx
                        .send(Err(format!("Request body stream error: {err}")))
                        .await;
                    return;
                }
            }
        }
    });
    (handle, rx)
}
