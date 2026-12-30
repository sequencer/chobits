use crate::share_service::LocalShareService;
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
pub use chobits_protocol::internal_rpc::*;
use chobits_protocol::service_boundaries::*;
use chobits_protocol::types::{FedError, FedResult};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
// ---------------------------------------------------------------------------
// 2. Share Server Internal Router (`/internal/v1/*`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct ShareInternalState {
    pub share: Arc<LocalShareService>,
    pub site_id: String,
    pub max_blob_bytes: u64,
}

pub fn share_internal_routes(state: ShareInternalState, allowed_domains: Vec<String>) -> Router {
    let auth_cfg = InternalAuthConfig {
        site_id: state.site_id.clone(),
        allowed_domains,
        allowed_services: vec!["core"],
    };
    Router::new()
        .route("/internal/v1/ready", get(share_int_ready))
        .route(
            "/internal/v1/blobs",
            post(share_int_ingest_blob).layer(DefaultBodyLimit::disable()),
        )
        .route("/internal/v1/blobs/exists/{sha256}", get(share_int_exists))
        .route(
            "/internal/v1/blobs/{sha256}",
            get(share_int_get_blob).delete(share_int_delete_blob),
        )
        .route("/internal/v1/blobs/fetch-peer", post(share_int_fetch_peer))
        .route("/internal/v1/blobs/inventory", get(share_int_inventory))
        .route(
            "/internal/v1/blobs/cleanup-staging",
            post(share_int_cleanup_staging),
        )
        .route_layer(middleware::from_fn_with_state(
            auth_cfg,
            verify_internal_mtls_caller,
        ))
        .with_state(state)
}

async fn share_int_ready(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
) -> Response {
    if require_caller(&caller, &["core"]).is_err() {
        return FedError::Forbidden("Only core may probe Share Server readiness".into())
            .into_response();
    }
    match state.share.check_ready().await {
        ServiceReadyState::Ok => (StatusCode::OK, Json(json!({ "status": "ok" }))).into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable" })),
        )
            .into_response(),
    }
}

async fn share_int_ingest_blob(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
    headers: HeaderMap,
    body: Body,
) -> FedResult<Json<StoredBlobResult>> {
    // Only Core may invoke internal Share Server routes; Workspace and Share Server never talk directly (`server-spec.md` §7.3).
    require_caller(&caller, &["core"])?;
    let expected_sha256 = headers
        .get("x-chobits-expected-sha256")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let expected_size = headers
        .get("x-chobits-expected-size")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let req_max = headers
        .get("x-chobits-max-bytes")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(state.max_blob_bytes)
        .min(state.max_blob_bytes);

    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(4);
    let pump = tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        while let Some(chunk_res) = stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx
                        .send(Err(format!("Internal ingest stream error: {err}")))
                        .await;
                    break;
                }
            }
        }
    });
    let res = state
        .share
        .ingest_stream(ShareIngestStreamReq {
            max_bytes: req_max,
            expected_sha256,
            expected_size,
            chunks: rx,
        })
        .await;
    pump.abort();
    Ok(Json(res?))
}

async fn share_int_exists(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
    Path(sha256): Path<String>,
) -> FedResult<Json<Value>> {
    require_caller(&caller, &["core"])?;
    let exists = state.share.exists(sha256).await?;
    Ok(Json(json!({ "exists": exists })))
}

async fn share_int_get_blob(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    require_caller(&caller, &["core"])?;
    let stream = state.share.open_stream(sha256, None).await?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, stream.size_bytes.to_string())
        .body(Body::from_stream(ReceiverStream::new(stream.rx)))
        .map_err(|e| FedError::Internal(e.into()))
}

async fn share_int_delete_blob(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
    Path(sha256): Path<String>,
) -> FedResult<Json<Value>> {
    require_caller(&caller, &["core"])?;
    state.share.delete_object(sha256).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn share_int_fetch_peer(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
    Json(req): Json<InternalPeerFetchWireReq>,
) -> FedResult<Json<StoredBlobResult>> {
    require_caller(&caller, &["core"])?;
    let stored = state
        .share
        .fetch_from_peer(
            SharePeerFetchReq {
                source_site: req.source_site,
                peer_babylon_origin: req.peer_babylon_origin,
                peer_trust_domain: req.peer_trust_domain,
                thread: req.thread,
                operation_id: req.operation_id,
                sha256: req.sha256,
                expected_size: req.expected_size,
                max_bytes: req.max_bytes.min(state.max_blob_bytes),
            },
            state.site_id,
        )
        .await?;
    Ok(Json(stored))
}

async fn share_int_inventory(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
) -> FedResult<Json<ShareInventoryResp>> {
    require_caller(&caller, &["core"])?;
    let digests = state.share.list_complete_digests().await?;
    Ok(Json(ShareInventoryResp {
        digests,
        active_writers: state.share.active_writers(),
    }))
}

async fn share_int_cleanup_staging(
    State(state): State<ShareInternalState>,
    Extension(caller): Extension<InternalCallerService>,
) -> FedResult<Json<Value>> {
    require_caller(&caller, &["core"])?;
    state.share.cleanup_abandoned_staging().await;
    Ok(Json(json!({ "ok": true })))
}
