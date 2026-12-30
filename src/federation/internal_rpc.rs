use crate::federation::FederationEngine;
use crate::federation::grants::{
    CommitBlobStageRequest, VerifiedGrant, VerifyGrantRequest, commit_blob_stage_callback,
    verify_grant_callback,
};
use crate::spiffe::InternalMtlsMaterial;
use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
pub use chobits_protocol::internal_rpc::*;
use chobits_protocol::service_boundaries::*;
use chobits_protocol::types::{FedError, FedResult, ThreadRef};
use chobits_protocol::workspace::{WorkspaceFileDto, WorkspaceGitRepoDto, WorkspaceTreeDto};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;
// ---------------------------------------------------------------------------
// 1. Core Internal Callback Router (`/internal/v1/callbacks/*`)
// ---------------------------------------------------------------------------

pub fn core_internal_routes(engine: FederationEngine, allowed_domains: Vec<String>) -> Router {
    let auth_cfg = InternalAuthConfig {
        site_id: engine.site_id().to_owned(),
        allowed_domains,
        allowed_services: vec!["babylon", "aigis"],
    };
    Router::new()
        .route("/internal/v1/ready", get(core_internal_ready))
        .route(
            "/internal/v1/callbacks/verify-grant",
            post(core_cb_verify_grant),
        )
        .route(
            "/internal/v1/callbacks/commit-blob-stage",
            post(core_cb_commit_blob_stage),
        )
        .route(
            "/internal/v1/callbacks/peer-blob-auth",
            post(core_cb_peer_blob_auth),
        )
        .route(
            "/internal/v1/callbacks/preview-access",
            post(core_cb_preview_access),
        )
        .route(
            "/internal/v1/callbacks/preview-ticket/consume",
            post(core_cb_preview_ticket_consume),
        )
        .route_layer(middleware::from_fn_with_state(
            auth_cfg,
            verify_internal_mtls_caller,
        ))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(engine)
}

async fn core_internal_ready(State(engine): State<FederationEngine>) -> Response {
    if engine.is_shutting_down() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "shutting_down" })),
        )
            .into_response();
    }
    let db_ok = tokio::time::timeout(
        INTERNAL_PROBE_TIMEOUT,
        sqlx::query_scalar::<_, i64>("SELECT 1 FROM site_config WHERE site_id = $1 LIMIT 1")
            .bind(engine.site_id())
            .fetch_optional(engine.db.pool()),
    )
    .await
    .ok()
    .and_then(Result::ok)
    .flatten()
        == Some(1);
    if db_ok {
        (StatusCode::OK, Json(json!({ "status": "ok" }))).into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable" })),
        )
            .into_response()
    }
}

async fn acquire_callback_permit(
    engine: &FederationEngine,
) -> FedResult<tokio::sync::OwnedSemaphorePermit> {
    tokio::time::timeout(
        INTERNAL_PROBE_TIMEOUT,
        engine.rpc_budgets.callbacks.clone().acquire_owned(),
    )
    .await
    .map_err(|_| FedError::Unavailable("Core callback concurrency budget exhausted".into()))?
    .map_err(|_| FedError::Unavailable("Core callback semaphore closed".into()))
}

async fn core_cb_verify_grant(
    State(engine): State<FederationEngine>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<VerifyGrantRequest>,
) -> FedResult<Json<VerifiedGrant>> {
    let _permit = acquire_callback_permit(&engine).await?;
    require_caller(&caller, &["babylon", "aigis"])?;
    if req.service != caller.0 {
        return Err(FedError::Forbidden(format!(
            "Caller '{}' cannot verify grant for service '{}'",
            caller.0, req.service
        )));
    }
    let verified = tokio::time::timeout(
        INTERNAL_CALLBACK_TIMEOUT,
        verify_grant_callback(&engine, req),
    )
    .await
    .map_err(|_| FedError::Unavailable("Core verify-grant callback timed out".into()))??;
    Ok(Json(verified))
}

async fn core_cb_commit_blob_stage(
    State(engine): State<FederationEngine>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<CommitBlobStageRequest>,
) -> FedResult<Json<Value>> {
    let _permit = acquire_callback_permit(&engine).await?;
    require_caller(&caller, &["babylon", "aigis"])?;
    let manifest = tokio::time::timeout(
        INTERNAL_CALLBACK_TIMEOUT,
        commit_blob_stage_callback(&engine, req),
    )
    .await
    .map_err(|_| FedError::Unavailable("Core commit-blob-stage callback timed out".into()))??;
    Ok(Json(manifest))
}

async fn core_cb_peer_blob_auth(
    State(engine): State<FederationEngine>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<PeerBlobAuthReq>,
) -> FedResult<Json<PeerBlobAuthResp>> {
    let _permit = acquire_callback_permit(&engine).await?;
    require_caller(&caller, &["babylon"])?;
    let sha = req.sha256.trim().to_ascii_lowercase();
    let authorized = tokio::time::timeout(INTERNAL_CALLBACK_TIMEOUT, async {
        let paired = engine
            .resolve_pinned_peer(&req.peer_site)
            .await?
            .is_some_and(|peer| {
                !peer.blocked
                    && peer.trust_domain.as_deref() == Some(req.peer_trust_domain.as_str())
            });
        if !paired {
            return Ok(false);
        }
        crate::federation::blobs::is_blob_authorized_for_peer_in_thread(
            engine.db.pool(),
            engine.site_id(),
            &req.peer_site,
            &req.home_site,
            &req.thread_id,
            req.operation_id.as_deref(),
            &sha,
        )
        .await
    })
    .await
    .map_err(|_| FedError::Unavailable("Core peer-blob-auth callback timed out".into()))??;
    if !authorized {
        return Err(FedError::Forbidden(
            "Blob not authorized for peer site in this thread".into(),
        ));
    }
    let meta: Option<(String, i64)> = sqlx::query_as(
        "SELECT media_type, size_bytes FROM blobs WHERE site_id = $1 AND sha256 = $2",
    )
    .bind(engine.site_id())
    .bind(&sha)
    .fetch_optional(engine.db.pool())
    .await?;
    Ok(Json(PeerBlobAuthResp {
        authorized: true,
        media_type: meta.as_ref().map(|(m, _)| m.clone()),
        size_bytes: meta.map(|(_, s)| s.max(0) as u64),
    }))
}

async fn core_cb_preview_access(
    State(engine): State<FederationEngine>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<PreviewAccessReq>,
) -> FedResult<Json<PreviewAccessResp>> {
    let _permit = acquire_callback_permit(&engine).await?;
    require_caller(&caller, &["aigis"])?;
    let allowed = tokio::time::timeout(
        INTERNAL_CALLBACK_TIMEOUT,
        engine.check_preview_access_from_db(
            req.user_id,
            &req.actor_address,
            &ThreadRef {
                home_site: req.home_site,
                thread_id: req.thread_id,
            },
            req.plugin_id.as_deref(),
        ),
    )
    .await
    .map_err(|_| FedError::Unavailable("Core preview-access callback timed out".into()))?;
    match allowed {
        Ok(()) => Ok(Json(PreviewAccessResp { allowed: true })),
        Err(FedError::Forbidden(_) | FedError::NotFound(_)) => {
            Ok(Json(PreviewAccessResp { allowed: false }))
        }
        Err(err) => Err(err),
    }
}

async fn core_cb_preview_ticket_consume(
    State(engine): State<FederationEngine>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<PreviewTicketConsumeReq>,
) -> FedResult<Json<PreviewTicketConsumeResp>> {
    let _permit = acquire_callback_permit(&engine).await?;
    require_caller(&caller, &["aigis"])?;
    let allowed = tokio::time::timeout(
        INTERNAL_CALLBACK_TIMEOUT,
        engine.check_preview_access_from_db(
            req.user_id,
            &req.actor_address,
            &ThreadRef {
                home_site: req.home_site,
                thread_id: req.thread_id,
            },
            Some(&req.plugin_id),
        ),
    )
    .await
    .map_err(|_| FedError::Unavailable("Core preview-ticket/consume callback timed out".into()))?;
    match allowed {
        Ok(()) => Ok(Json(PreviewTicketConsumeResp { allowed: true })),
        Err(FedError::Forbidden(_) | FedError::NotFound(_)) => {
            Ok(Json(PreviewTicketConsumeResp { allowed: false }))
        }
        Err(err) => Err(err),
    }
}

// ---------------------------------------------------------------------------
// 4. HttpShareClient (`impl ShareService`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct HttpShareClient {
    addr: SocketAddr,
    base_url: String,
    probe_client: reqwest::Client,
    rpc_client: reqwest::Client,
    tls_cfg: Arc<rustls::ClientConfig>,
    budgets: InternalRpcBudgets,
}

impl HttpShareClient {
    pub fn new(
        addr: SocketAddr,
        site_id: &str,
        mtls: &InternalMtlsMaterial,
        budgets: InternalRpcBudgets,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            addr.ip().is_loopback(),
            "Share internal endpoint must be loopback (got {addr})"
        );
        let probe_client =
            mtls.build_client_for_service(site_id, "babylon", INTERNAL_PROBE_TIMEOUT)?;
        let rpc_client =
            mtls.build_client_for_service(site_id, "babylon", Duration::from_secs(60))?;
        let tls_cfg = mtls.build_tls_client_config_for_service(site_id, "babylon")?;
        Ok(Self {
            addr,
            base_url: format!("https://{addr}"),
            probe_client,
            rpc_client,
            tls_cfg,
            budgets,
        })
    }

    pub async fn inventory_with_writers(&self) -> FedResult<ShareInventoryResp> {
        let _permit = self
            .budgets
            .outbound_share
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
        let resp = self
            .rpc_client
            .get(format!("{}/internal/v1/blobs/inventory", self.base_url))
            .send()
            .await
            .map_err(|e| FedError::babylon_unavailable(format!("Share inventory RPC failed: {e}")))?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::babylon_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::babylon_unavailable(format!("Invalid share inventory response: {e}"))
        })
    }
}

impl ShareService for HttpShareClient {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async move {
            let Ok(Ok(_permit)) = tokio::time::timeout(
                INTERNAL_PROBE_TIMEOUT,
                self.budgets.probes.clone().acquire_owned(),
            )
            .await
            else {
                return ServiceReadyState::Unavailable;
            };
            match self
                .probe_client
                .get(format!("{}/internal/v1/ready", self.base_url))
                .header(header::CONNECTION, "close")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => ServiceReadyState::Ok,
                _ => ServiceReadyState::Unavailable,
            }
        })
    }

    fn ingest_stream(
        &self,
        req: ShareIngestStreamReq,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_share
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
            let mut headers = vec![(
                header::HeaderName::from_static("x-chobits-max-bytes"),
                req.max_bytes.to_string(),
            )];
            if let Some(sha) = req.expected_sha256 {
                headers.push((
                    header::HeaderName::from_static("x-chobits-expected-sha256"),
                    sha,
                ));
            }
            if let Some(sz) = req.expected_size {
                headers.push((
                    header::HeaderName::from_static("x-chobits-expected-size"),
                    sz.to_string(),
                ));
            }
            let (status, bytes) = send_streaming_mtls_request(
                self.addr,
                self.tls_cfg.clone(),
                Method::POST,
                "/internal/v1/blobs",
                headers,
                req.chunks,
                Duration::from_secs(300),
                FedError::babylon_unavailable,
            )
            .await?;
            if !status.is_success() {
                return Err(parse_raw_error_response(
                    status,
                    &bytes,
                    FedError::babylon_unavailable,
                ));
            }
            serde_json::from_slice(&bytes).map_err(|e| {
                FedError::babylon_unavailable(format!("Invalid share ingest response: {e}"))
            })
        })
    }

    fn put_verified_bytes(
        &self,
        expected_sha256: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let len = bytes.len() as u64;
            let (tx, rx) = mpsc::channel(2);
            let _ = tx.send(Ok(Bytes::from(bytes))).await;
            drop(tx);
            let _ = self
                .ingest_stream(ShareIngestStreamReq {
                    max_bytes: len.max(1),
                    expected_sha256: Some(expected_sha256),
                    expected_size: Some(len),
                    chunks: rx,
                })
                .await?;
            Ok(())
        })
    }

    fn exists(&self, sha256: String) -> BoxFuture<'_, FedResult<bool>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_share
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/blobs/exists/{sha256}",
                    self.base_url
                ))
                .send()
                .await
                .map_err(|e| {
                    FedError::babylon_unavailable(format!("Share exists RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::babylon_unavailable).await);
            }
            let body: Value = resp.json().await.map_err(|e| {
                FedError::babylon_unavailable(format!("Invalid exists response: {e}"))
            })?;
            Ok(body.get("exists").and_then(Value::as_bool).unwrap_or(false))
        })
    }

    fn open_stream(
        &self,
        sha256: String,
        expected_size: Option<u64>,
    ) -> BoxFuture<'_, FedResult<ShareObjectStream>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_share
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
            let mut resp = self
                .rpc_client
                .get(format!("{}/internal/v1/blobs/{sha256}", self.base_url))
                .send()
                .await
                .map_err(|e| FedError::babylon_unavailable(format!("Share get RPC failed: {e}")))?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::babylon_unavailable).await);
            }
            let size_bytes = resp
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .or(expected_size)
                .unwrap_or(0);
            if let Some(exp) = expected_size
                && size_bytes != exp
            {
                return Err(FedError::conflict(format!(
                    "Blob '{sha256}' size mismatch: expected {exp}, got {size_bytes}"
                )));
            }
            let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(4);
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
                            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                            break;
                        }
                    }
                }
            });
            Ok(ShareObjectStream {
                sha256,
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
            let _permit = self
                .budgets
                .outbound_share
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
            let wire = InternalPeerFetchWireReq {
                source_site: req.source_site,
                peer_babylon_origin: req.peer_babylon_origin,
                peer_trust_domain: req.peer_trust_domain,
                thread: req.thread,
                operation_id: req.operation_id,
                sha256: req.sha256,
                expected_size: req.expected_size,
                max_bytes: req.max_bytes,
                local_site_id,
            };
            let resp = self
                .rpc_client
                .post(format!("{}/internal/v1/blobs/fetch-peer", self.base_url))
                .json(&wire)
                .send()
                .await
                .map_err(|e| {
                    FedError::babylon_unavailable(format!("Share fetch-peer RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::babylon_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::babylon_unavailable(format!("Invalid fetch-peer response: {e}"))
            })
        })
    }

    fn list_complete_digests(&self) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async move {
            let inv = self.inventory_with_writers().await?;
            if inv.active_writers > 0 {
                return Err(FedError::conflict(format!(
                    "Refusing offline GC while {} Share Server writer(s) are active",
                    inv.active_writers
                )));
            }
            Ok(inv.digests)
        })
    }

    fn delete_object(&self, sha256: String) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_share
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::babylon_unavailable("Share RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .delete(format!("{}/internal/v1/blobs/{sha256}", self.base_url))
                .send()
                .await
                .map_err(|e| {
                    FedError::babylon_unavailable(format!("Share delete RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::babylon_unavailable).await);
            }
            Ok(())
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self
                .rpc_client
                .post(format!(
                    "{}/internal/v1/blobs/cleanup-staging",
                    self.base_url
                ))
                .send()
                .await;
        })
    }
}

// ---------------------------------------------------------------------------
// 5. HttpWorkspaceClient (`impl WorkspaceService` + preview RPC)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct HttpWorkspaceClient {
    addr: SocketAddr,
    base_url: String,
    probe_client: reqwest::Client,
    rpc_client: reqwest::Client,
    checkout_client: reqwest::Client,
    tls_cfg: Arc<rustls::ClientConfig>,
    budgets: InternalRpcBudgets,
}

impl HttpWorkspaceClient {
    pub fn new(
        addr: SocketAddr,
        site_id: &str,
        mtls: &InternalMtlsMaterial,
        budgets: InternalRpcBudgets,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            addr.ip().is_loopback(),
            "Workspace internal endpoint must be loopback (got {addr})"
        );
        let probe_client =
            mtls.build_client_for_service(site_id, "aigis", INTERNAL_PROBE_TIMEOUT)?;
        let rpc_client =
            mtls.build_client_for_service(site_id, "aigis", INTERNAL_RPC_TIMEOUT)?;
        let checkout_client =
            mtls.build_client_for_service(site_id, "aigis", INTERNAL_CHECKOUT_TIMEOUT)?;
        let tls_cfg = mtls.build_tls_client_config_for_service(site_id, "aigis")?;
        Ok(Self {
            addr,
            base_url: format!("https://{addr}"),
            probe_client,
            rpc_client,
            checkout_client,
            tls_cfg,
            budgets,
        })
    }

    pub async fn preview_catalog(&self) -> FedResult<Value> {
        let _permit = self
            .budgets
            .outbound_workspace
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
        let resp = self
            .rpc_client
            .get(format!("{}/internal/v1/previews/catalog", self.base_url))
            .send()
            .await
            .map_err(|e| {
                FedError::aigis_unavailable(format!("Workspace preview catalog failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::aigis_unavailable(format!("Invalid preview catalog response: {e}"))
        })
    }

    pub async fn preview_list_instances(
        &self,
        workspace_id: Uuid,
        user_id: Uuid,
    ) -> FedResult<Value> {
        let _permit = self
            .budgets
            .outbound_workspace
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
        let resp = self
            .rpc_client
            .post(format!("{}/internal/v1/previews/instances", self.base_url))
            .json(&InternalPreviewListReq {
                workspace_id,
                user_id,
            })
            .send()
            .await
            .map_err(|e| {
                FedError::aigis_unavailable(format!("Workspace preview list failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::aigis_unavailable(format!("Invalid preview list response: {e}"))
        })
    }

    pub async fn preview_start(&self, req: InternalPreviewStartReq) -> FedResult<Value> {
        let _permit = self
            .budgets
            .outbound_workspace
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
        let resp = self
            .checkout_client
            .post(format!("{}/internal/v1/previews/start", self.base_url))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::aigis_unavailable(format!("Workspace preview start failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::aigis_unavailable(format!("Invalid preview start response: {e}"))
        })
    }

    pub async fn preview_stop(&self, req: InternalPreviewInstanceOpReq) -> FedResult<Value> {
        let _permit = self
            .budgets
            .outbound_workspace
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
        let resp = self
            .rpc_client
            .post(format!("{}/internal/v1/previews/stop", self.base_url))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::aigis_unavailable(format!("Workspace preview stop failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::aigis_unavailable(format!("Invalid preview stop response: {e}"))
        })
    }

    pub async fn preview_revoke(&self, req: InternalPreviewRevokeReq) {
        let _ = self
            .rpc_client
            .post(format!("{}/internal/v1/previews/revoke", self.base_url))
            .json(&req)
            .send()
            .await;
    }

    pub async fn preview_ticket(&self, req: InternalPreviewInstanceOpReq) -> FedResult<Value> {
        let _permit = self
            .budgets
            .outbound_workspace
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
        let resp = self
            .rpc_client
            .post(format!("{}/internal/v1/previews/ticket", self.base_url))
            .json(&req)
            .send()
            .await
            .map_err(|e| {
                FedError::aigis_unavailable(format!("Workspace preview ticket failed: {e}"))
            })?;
        if !resp.status().is_success() {
            return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
        }
        resp.json().await.map_err(|e| {
            FedError::aigis_unavailable(format!("Invalid preview ticket response: {e}"))
        })
    }
}

impl WorkspaceService for HttpWorkspaceClient {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async move {
            let Ok(Ok(_permit)) = tokio::time::timeout(
                INTERNAL_PROBE_TIMEOUT,
                self.budgets.probes.clone().acquire_owned(),
            )
            .await
            else {
                return ServiceReadyState::Unavailable;
            };
            match self
                .probe_client
                .get(format!("{}/internal/v1/ready", self.base_url))
                .header(header::CONNECTION, "close")
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => ServiceReadyState::Ok,
                _ => ServiceReadyState::Unavailable,
            }
        })
    }

    fn stage_or_reconcile_preparation(
        &self,
        spec: PrepareCheckoutSpec,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<PrepareWorkspaceOutcome>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .checkout_client
                .post(format!("{}/internal/v1/workspaces/prepare", self.base_url))
                .json(&InternalPrepareReq {
                    spec,
                    credentials: credentials.map(WireGitCredentials::from),
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace prepare RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid prepare response: {e}"))
            })
        })
    }

    fn publish_staged_preparation(
        &self,
        workspace_id: String,
        preparation_id: String,
        expected_identity: DirIdentity,
    ) -> BoxFuture<'_, FedResult<DirIdentity>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .post(format!("{}/internal/v1/workspaces/publish", self.base_url))
                .json(&InternalPublishReq {
                    workspace_id,
                    preparation_id,
                    expected_identity,
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace publish RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid publish response: {e}"))
            })
        })
    }

    fn inspect_workspace_dir(
        &self,
        workspace_id: String,
    ) -> BoxFuture<'_, FedResult<Option<DirIdentity>>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .post(format!("{}/internal/v1/workspaces/inspect", self.base_url))
                .json(&InternalInspectReq { workspace_id })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace inspect RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            let out: InternalInspectResp = resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid inspect response: {e}"))
            })?;
            Ok(out.identity)
        })
    }

    fn probe_repository(
        &self,
        req: ProbeRepositoryReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<ProbeRepositoryResp>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .checkout_client
                .post(format!("{}/internal/v1/repositories/probe", self.base_url))
                .json(&InternalProbeRepoReq {
                    req,
                    credentials: credentials.map(WireGitCredentials::from),
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace probe RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid probe response: {e}"))
            })
        })
    }

    fn list_tree(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceTreeDto>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/tree",
                    self.base_url
                ))
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace list_tree RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid list_tree response: {e}"))
            })
        })
    }

    fn list_paths(&self, workspace_id: String) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/paths",
                    self.base_url
                ))
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace list_paths RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid list_paths response: {e}"))
            })
        })
    }

    fn read_text_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceFileDto>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/text",
                    self.base_url
                ))
                .query(&[("path", rel_path)])
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace read_text RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid read_text response: {e}"))
            })
        })
    }

    fn read_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryReadStream>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let mut resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/binary",
                    self.base_url
                ))
                .query(&[("path", rel_path.clone())])
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!(
                        "Workspace read_binary RPC failed: {e}"
                    ))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            let size_bytes = resp
                .headers()
                .get(header::CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0);
            let etag = resp
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let clean_rel = resp
                .headers()
                .get("x-chobits-clean-rel")
                .and_then(|v| v.to_str().ok())
                .unwrap_or(&rel_path)
                .to_owned();
            let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(4);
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
                            let _ = tx.send(Err(std::io::Error::other(e.to_string()))).await;
                            break;
                        }
                    }
                }
            });
            Ok(WorkspaceBinaryReadStream {
                clean_rel,
                size_bytes,
                etag,
                rx,
            })
        })
    }

    fn create_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
        max_bytes: u64,
        declared_len: Option<u64>,
        declared_sha256: Option<String>,
        chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryCreateResp>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let mut url = reqwest::Url::parse(&format!(
                "https://127.0.0.1/internal/v1/workspaces/{workspace_id}/binary"
            ))
            .map_err(|e| FedError::Internal(e.into()))?;
            url.query_pairs_mut().append_pair("path", &rel_path);
            let path_and_query = match url.query() {
                Some(q) => format!("{}?{q}", url.path()),
                None => url.path().to_owned(),
            };
            let mut headers = vec![(
                header::HeaderName::from_static("x-chobits-max-bytes"),
                max_bytes.to_string(),
            )];
            if let Some(len) = declared_len {
                headers.push((
                    header::HeaderName::from_static("x-chobits-declared-len"),
                    len.to_string(),
                ));
            }
            if let Some(sha) = declared_sha256 {
                headers.push((
                    header::HeaderName::from_static("x-chobits-declared-sha256"),
                    sha,
                ));
            }
            let (status, bytes) = send_streaming_mtls_request(
                self.addr,
                self.tls_cfg.clone(),
                Method::PUT,
                &path_and_query,
                headers,
                chunks,
                Duration::from_secs(300),
                FedError::aigis_unavailable,
            )
            .await?;
            if !status.is_success() {
                return Err(parse_raw_error_response(
                    status,
                    &bytes,
                    FedError::aigis_unavailable,
                ));
            }
            serde_json::from_slice(&bytes).map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid create_binary response: {e}"))
            })
        })
    }

    fn create_folder(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/folders",
                    self.base_url
                ))
                .json(&InternalFolderReq { path: rel_path })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace folder RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            Ok(())
        })
    }

    fn rename_entry(
        &self,
        workspace_id: String,
        from: String,
        to: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/rename",
                    self.base_url
                ))
                .json(&InternalRenameReq { from, to })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace rename RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            Ok(())
        })
    }

    fn delete_entries(
        &self,
        workspace_id: String,
        paths: Vec<String>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/delete",
                    self.base_url
                ))
                .json(&InternalDeleteReq { paths })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace delete RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            Ok(())
        })
    }

    fn git_status(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceGitRepoDto>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .rpc_client
                .get(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/git-status",
                    self.base_url
                ))
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace git_status RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid git_status response: {e}"))
            })
        })
    }

    fn git_clone_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitCloneReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitCloneResp>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .checkout_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/git-clone",
                    self.base_url
                ))
                .json(&InternalGitCloneReq {
                    req,
                    credentials: credentials.map(WireGitCredentials::from),
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace git_clone RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid git_clone response: {e}"))
            })
        })
    }

    fn git_fetch_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitFetchReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitFetchResp>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .checkout_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/git-fetch",
                    self.base_url
                ))
                .json(&InternalGitFetchReq {
                    req,
                    credentials: credentials.map(WireGitCredentials::from),
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace git_fetch RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid git_fetch response: {e}"))
            })
        })
    }

    fn git_push_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitPushReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitPushResp>> {
        Box::pin(async move {
            let _permit = self
                .budgets
                .outbound_workspace
                .clone()
                .acquire_owned()
                .await
                .map_err(|_| FedError::aigis_unavailable("Workspace RPC semaphore closed"))?;
            let resp = self
                .checkout_client
                .post(format!(
                    "{}/internal/v1/workspaces/{workspace_id}/git-push",
                    self.base_url
                ))
                .json(&InternalGitPushReq {
                    req,
                    credentials: credentials.map(WireGitCredentials::from),
                })
                .send()
                .await
                .map_err(|e| {
                    FedError::aigis_unavailable(format!("Workspace git_push RPC failed: {e}"))
                })?;
            if !resp.status().is_success() {
                return Err(decode_remote_error(resp, FedError::aigis_unavailable).await);
            }
            resp.json().await.map_err(|e| {
                FedError::aigis_unavailable(format!("Invalid git_push response: {e}"))
            })
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self
                .rpc_client
                .post(format!(
                    "{}/internal/v1/workspaces/cleanup-staging",
                    self.base_url
                ))
                .send()
                .await;
        })
    }
}
