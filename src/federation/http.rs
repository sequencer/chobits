//! HTTP API router for the Misakas Federation Agent Framework (`/fed/v1/*`).
//!
//! All external actors (Studio browser, approval bridge, peer Misakas sites, and worker
//! adapters `misaka-codex` / `misaka-meka`) interact exclusively over HTTP APIs — never SQL.

use crate::federation::FederationEngine;
use crate::federation::crypto::SignedReceipt;
use crate::federation::directory::{PublishResourceRequest, UpsertDirectoryResource};
use crate::federation::gate::{HoldDecisionRequest, HoldRecord};
use crate::federation::mail::{
    EditPendingRequestBody, PeerControlAction, PeerInboxPayload, SubmitMessageRequest,
};
use crate::federation::types::{Actor, Address, FedError, FedResult};
use crate::federation::worker_api::{
    CancelTurnRequest, CheckpointRequest, ClaimTurnRequest, CompactConversationRequest,
    FinishTurnRequest, ReconcileTurnRequest, RenewLeaseRequest, SteerTurnRequest,
};
use crate::spiffe::PeerSpiffeId;
use axum::{
    Extension, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::convert::Infallible;
use std::str::FromStr;
use tokio_stream::{Stream, StreamExt, wrappers::BroadcastStream};
use uuid::Uuid;

impl IntoResponse for FedError {
    fn into_response(self) -> Response {
        let (status, message, details) = match self {
            FedError::BadRequest(m) => (StatusCode::BAD_REQUEST, m, None),
            FedError::Unauthorized(m) => (StatusCode::UNAUTHORIZED, m, None),
            FedError::Forbidden(m) => (StatusCode::FORBIDDEN, m, None),
            FedError::NotFound(m) => (StatusCode::NOT_FOUND, m, None),
            FedError::Conflict { message, details } => (StatusCode::CONFLICT, message, details),
            FedError::PayloadTooLarge(m) => (StatusCode::PAYLOAD_TOO_LARGE, m, None),
            FedError::Unavailable(m) => (StatusCode::SERVICE_UNAVAILABLE, m, None),
            FedError::Internal(e) => (StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"), None),
        };
        let mut body = json!({
            "error": message,
            "status": status.as_u16(),
        });
        if let Some(d) = details {
            body["details"] = d;
        }
        (status, Json(body)).into_response()
    }
}

/// Build the complete `/fed/v1/*` Axum router (both local and peer routes on one listener).
pub fn routes(engine: FederationEngine) -> Router {
    local_routes(engine.clone()).merge(peer_only_routes(engine))
}

/// Local control-plane, WebUI API, and worker router (`/fed/v1/site`, `/fed/v1/worker/*`, etc.).
/// Deliberately excludes peer federation inbox endpoints so localhost HTTP never exposes peer routes.
pub fn local_routes(engine: FederationEngine) -> Router {
    Router::new()
        // Site info & health
        .route("/fed/v1/health", get(health_info))
        .route("/fed/v1/site", get(site_info))
        // External human auth identity mapping: (issuer, subject) -> local user ID
        .route("/fed/v1/users/map", post(map_human_user))
        // Discovery & shared directory / fleet manifest
        .route("/fed/v1/discover", get(discover))
        .route("/fed/v1/directory/publish", post(publish_resource))
        .route("/fed/v1/directory/sites", get(list_directory_sites))
        .route(
            "/fed/v1/directory/resources",
            get(list_directory).post(upsert_directory),
        )
        .route("/fed/v1/directory/sync", post(sync_directory))
        .route("/fed/v1/peers/{site_id}/health", get(peer_health))
        // Unified message submission, blob CAS, & sender status
        .route("/fed/v1/messages", post(submit_message))
        .route("/fed/v1/messages/{message_id}", get(get_message_status))
        .route(
            "/fed/v1/blobs",
            post(upload_blob).layer(DefaultBodyLimit::disable()),
        )
        .route("/fed/v1/blobs/{sha256}", get(download_blob))
        // Pending request edit & withdraw (serialized against admission)
        .route("/fed/v1/requests/{request_id}/edit", post(edit_request))
        .route(
            "/fed/v1/requests/{request_id}/withdraw",
            post(withdraw_request),
        )
        .route("/fed/v1/requests/remote-control", post(remote_control))
        // Human stop-control gate (sender pause, holds, authenticated decisions)
        .route("/fed/v1/gate/senders/{address}/pause", post(pause_sender))
        .route("/fed/v1/gate/senders/{address}/resume", post(resume_sender))
        .route("/fed/v1/gate/holds", get(list_holds).post(create_hold))
        .route("/fed/v1/gate/holds/{hold_id}/decision", post(decide_hold))
        .route("/fed/v1/gate/inbound-policy", post(set_inbound_policy))
        // Worker HTTP API (claim, pre-dispatch fence, renew, checkpoint, finish, reconcile)
        .route("/fed/v1/worker/claim", post(worker_claim))
        .route(
            "/fed/v1/worker/attempts/{attempt_id}/dispatch",
            post(worker_dispatch),
        )
        .route(
            "/fed/v1/worker/attempts/{attempt_id}/renew",
            post(worker_renew),
        )
        .route(
            "/fed/v1/worker/attempts/{attempt_id}/checkpoint",
            post(worker_checkpoint),
        )
        .route(
            "/fed/v1/worker/attempts/{attempt_id}/finish",
            post(worker_finish),
        )
        // Fenced per-attempt Streamable HTTP MCP server for sandboxed agents
        .route(
            "/fed/v1/mcp/{attempt_id}",
            post(crate::federation::mcp::mcp_post)
                .get(crate::federation::mcp::mcp_get_not_allowed)
                .delete(crate::federation::mcp::mcp_delete_ok),
        )
        .route("/fed/v1/turns/{turn_id}/reconcile", post(reconcile_turn))
        .route("/fed/v1/turns/{turn_id}/steer", post(steer_turn))
        .route("/fed/v1/turns/{turn_id}/cancel", post(cancel_turn))
        // Conversation mailbox, canonical snapshot, compaction, and reconnectable SSE stream
        .route(
            "/fed/v1/conversations/{address}/mailbox",
            get(get_mailbox),
        )
        .route(
            "/fed/v1/conversations/{address}/snapshot",
            get(get_snapshot),
        )
        .route(
            "/fed/v1/conversations/{address}/compact",
            post(compact_conversation),
        )
        .route(
            "/fed/v1/conversations/{address}/compactions",
            get(list_compactions),
        )
        .route(
            "/fed/v1/conversations/{address}/events",
            get(conversation_events_sse),
        )
        .with_state(engine)
}

fn peer_only_routes(engine: FederationEngine) -> Router {
    Router::new()
        // Peer-to-peer signed JSON delivery, deferred receipts, blobs, & control endpoints
        .route("/fed/v1/inbox", post(peer_inbox))
        .route("/fed/v1/peer/blobs/{sha256}", get(download_blob))
        .route("/fed/v1/peer/control", post(peer_control))
        .route("/fed/v1/peer/receipt", post(peer_receipt))
        .route_layer(middleware::from_fn_with_state(
            engine.clone(),
            verify_peer_spiffe_layer,
        ))
        .with_state(engine)
}

/// Dedicated federation peer router exposed on the optional SPIFFE mTLS peer listener.
pub fn peer_routes(engine: FederationEngine) -> Router {
    Router::new()
        .route("/fed/v1/health", get(health_info))
        .route("/fed/v1/site", get(site_info))
        .with_state(engine.clone())
        .merge(peer_only_routes(engine))
}

/// Authenticate caller from headers:
/// - External human identity headers: `x-auth-issuer` + `x-auth-subject` -> mapped to local user ID
/// - Or explicit authenticated local actor header `x-misakas-actor` (verified against local correspondents)
async fn authenticate_actor(engine: &FederationEngine, headers: &HeaderMap) -> FedResult<Actor> {
    if let (Some(issuer), Some(subject)) = (
        headers.get("x-auth-issuer").and_then(|v| v.to_str().ok()),
        headers.get("x-auth-subject").and_then(|v| v.to_str().ok()),
    ) {
        return engine
            .resolve_human_identity(issuer, subject)
            .await?
            .ok_or_else(|| {
                FedError::Unauthorized(format!(
                    "External identity ({issuer}, {subject}) is not mapped to a local user"
                ))
            });
    }
    if let Some(actor_str) = headers
        .get("x-misakas-actor")
        .and_then(|v| v.to_str().ok())
    {
        let addr = Address::from_str(actor_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid x-misakas-actor: {e}")))?;
        return engine.resolve_local_actor(&addr).await;
    }
    Err(FedError::Unauthorized(
        "Missing authentication headers (x-auth-issuer + x-auth-subject or x-misakas-actor)"
            .into(),
    ))
}

#[derive(Clone)]
struct VerifiedPeerSite(String);

/// Authenticate peer mTLS X.509-SVID BEFORE body extraction so unauthenticated callers cannot
/// push 16 MiB payloads into memory or trigger storage/hold-queue DoS.
async fn verify_peer_spiffe_layer(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    if !engine.config.require_spiffe_peers {
        return next.run(req).await;
    }
    let Some(peer_id) = req.extensions().get::<PeerSpiffeId>().cloned() else {
        return FedError::Forbidden("Missing SPIFFE X.509-SVID for peer endpoint".into())
            .into_response();
    };
    let Some(site_id) = peer_id.0.site_id_in(&engine.config.spiffe_trust_domains) else {
        return FedError::Forbidden(format!(
            "SPIFFE ID {} is not an authorized /site/<site_id> peer",
            peer_id.0
        ))
        .into_response();
    };
    if let Some(hdr_site) = req
        .headers()
        .get("x-misakas-peer-site")
        .and_then(|v| v.to_str().ok())
        && hdr_site != site_id
    {
        return FedError::Forbidden(format!(
            "Header x-misakas-peer-site ({hdr_site}) conflicts with verified SPIFFE site ({site_id})"
        ))
        .into_response();
    }
    let verified = site_id.to_owned();
    req.extensions_mut().insert(VerifiedPeerSite(verified));
    next.run(req).await
}

fn check_worker_auth(engine: &FederationEngine, headers: &HeaderMap) -> FedResult<()> {
    if let Some(expected) = &engine.config.worker_token {
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let token = auth.strip_prefix("Bearer ").unwrap_or("");
        if token != expected {
            return Err(FedError::Unauthorized("Invalid worker bearer token".into()));
        }
    }
    Ok(())
}

async fn health_info(State(engine): State<FederationEngine>) -> Json<Value> {
    Json(json!({
        "ok": true,
        "site_id": engine.site_id(),
        "endpoint": engine.config.endpoint,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

async fn site_info(State(engine): State<FederationEngine>) -> Json<Value> {
    Json(json!({
        "site_id": engine.site_id(),
        "endpoint": engine.config.endpoint,
        "public_key_b64": engine.public_key_b64(),
        "storage_backend": engine.blobs.backend_name(),
        "description": engine.config.description,
        "features": engine.config.features,
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
struct MapUserBody {
    issuer: String,
    subject: String,
    local_name: String,
    display_name: String,
}

async fn map_human_user(
    State(engine): State<FederationEngine>,
    Json(body): Json<MapUserBody>,
) -> FedResult<Json<Value>> {
    let actor = engine
        .ensure_human_user(
            &body.issuer,
            &body.subject,
            &body.local_name,
            &body.display_name,
        )
        .await?;
    Ok(Json(json!({
        "user_id": actor.user_id,
        "address": actor.address,
        "is_human": actor.is_human,
    })))
}

#[derive(Deserialize)]
struct DiscoverQuery {
    q: Option<String>,
}

async fn discover(
    State(engine): State<FederationEngine>,
    Query(query): Query<DiscoverQuery>,
) -> FedResult<Json<Value>> {
    let (sites, resources) = engine.discover_all(query.q.as_deref()).await?;
    Ok(Json(json!({ "sites": sites, "resources": resources })))
}

async fn list_directory_sites(
    State(engine): State<FederationEngine>,
    Query(query): Query<DiscoverQuery>,
) -> FedResult<Json<Value>> {
    let sites = engine.discover_sites(query.q.as_deref()).await?;
    Ok(Json(serde_json::to_value(sites).map_err(anyhow::Error::from)?))
}

async fn peer_health(
    State(engine): State<FederationEngine>,
    Path(site_id): Path<String>,
) -> Json<Value> {
    let conn = engine.check_site_health(&site_id).await;
    Json(serde_json::to_value(conn).unwrap_or_else(|e| json!({ "error": e.to_string() })))
}

async fn publish_resource(
    State(engine): State<FederationEngine>,
    Json(req): Json<PublishResourceRequest>,
) -> FedResult<Json<Value>> {
    let resource = engine
        .register_correspondent(
            &req.address,
            req.kind,
            &req.description,
            req.capabilities,
            true,
            req.hold_inbound,
        )
        .await?;
    Ok(Json(serde_json::to_value(resource).map_err(anyhow::Error::from)?))
}

async fn list_directory(State(engine): State<FederationEngine>) -> FedResult<Json<Value>> {
    let resources = engine.discover(None).await?;
    Ok(Json(serde_json::to_value(resources).map_err(anyhow::Error::from)?))
}

async fn upsert_directory(
    State(engine): State<FederationEngine>,
    Json(req): Json<UpsertDirectoryResource>,
) -> FedResult<Json<Value>> {
    let res = engine.upsert_directory_resource(&req).await?;
    Ok(Json(serde_json::to_value(res).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct SyncDirBody {
    #[serde(default)]
    url: Option<String>,
}

async fn sync_directory(
    State(engine): State<FederationEngine>,
    body: Option<Json<SyncDirBody>>,
) -> FedResult<Json<Value>> {
    let url = body.and_then(|b| b.0.url);
    let synced = engine.sync_shared_directory(url.as_deref()).await?;
    Ok(Json(json!({ "synced": synced })))
}

#[derive(Deserialize)]
struct BlobUploadQuery {
    #[serde(default)]
    name: Option<String>,
}

async fn upload_blob(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Query(query): Query<BlobUploadQuery>,
    body: Body,
) -> FedResult<(StatusCode, Json<Value>)> {
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/octet-stream");
    let name = query.name.as_deref().unwrap_or("blob.bin");
    let manifest = engine.put_blob_from_body(media_type, name, body).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(manifest).map_err(anyhow::Error::from)?),
    ))
}

async fn download_blob(
    State(engine): State<FederationEngine>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    let Some((media_type, size_bytes, stream)) = engine.open_blob_stream(&sha256).await? else {
        return Err(FedError::NotFound(format!("Blob '{sha256}' not found")));
    };
    let mut resp = Response::new(Body::from_stream(stream));
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_str(&media_type)
            .unwrap_or_else(|_| header::HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(len_hdr) = header::HeaderValue::from_str(&size_bytes.to_string()) {
        headers.insert(header::CONTENT_LENGTH, len_hdr);
    }
    Ok(resp)
}

async fn submit_message(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<SubmitMessageRequest>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resp = engine.submit_message(&actor, req).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?),
    ))
}

async fn get_message_status(
    State(engine): State<FederationEngine>,
    Path(message_id): Path<String>,
) -> FedResult<Json<Value>> {
    let resp = engine.get_message_status(&message_id).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn edit_request(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
    Json(body): Json<EditPendingRequestBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resp = engine.edit_pending_request(&actor, request_id, body).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn withdraw_request(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(request_id): Path<Uuid>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resp = engine.withdraw_pending_request(&actor, request_id).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct RemoteControlBody {
    target_recipient: Address,
    message_id: String,
    action: PeerControlAction,
}

async fn remote_control(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<RemoteControlBody>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resp = engine
        .request_remote_control(&actor, &body.target_recipient, &body.message_id, body.action)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(resp)))
}

#[derive(Deserialize)]
struct PauseBody {
    #[serde(default)]
    reason: String,
}

async fn pause_sender(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(address): Path<String>,
    body: Option<Json<PauseBody>>,
) -> FedResult<Json<Value>> {
    let human = authenticate_actor(&engine, &headers).await?;
    let sender = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let reason = body.map(|b| b.0.reason).unwrap_or_default();
    engine.set_sender_paused(&human, &sender, true, &reason).await?;
    Ok(Json(json!({ "sender": sender, "paused": true })))
}

async fn resume_sender(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    let human = authenticate_actor(&engine, &headers).await?;
    let sender = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    engine.set_sender_paused(&human, &sender, false, "").await?;
    Ok(Json(json!({ "sender": sender, "paused": false })))
}

#[derive(Deserialize)]
struct ListHoldsQuery {
    status: Option<String>,
}

async fn list_holds(
    State(engine): State<FederationEngine>,
    Query(query): Query<ListHoldsQuery>,
) -> FedResult<Json<Vec<HoldRecord>>> {
    let holds = engine.list_holds(query.status.as_deref()).await?;
    Ok(Json(holds))
}

#[derive(Deserialize)]
struct CreateHoldBody {
    request_id: Uuid,
    #[serde(default)]
    reason: String,
}

async fn create_hold(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<CreateHoldBody>,
) -> FedResult<Json<HoldRecord>> {
    let human = authenticate_actor(&engine, &headers).await?;
    let hold = engine
        .hold_waiting_request(&human, body.request_id, &body.reason)
        .await?;
    Ok(Json(hold))
}

async fn decide_hold(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(hold_id): Path<Uuid>,
    Json(body): Json<HoldDecisionRequest>,
) -> FedResult<Json<Value>> {
    let human = authenticate_actor(&engine, &headers).await?;
    let resp = engine.decide_hold(&human, hold_id, body).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct InboundPolicyBody {
    target: Address,
    hold_inbound: bool,
}

async fn set_inbound_policy(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<InboundPolicyBody>,
) -> FedResult<Json<Value>> {
    let human = authenticate_actor(&engine, &headers).await?;
    engine
        .set_inbound_hold_policy(&human, &body.target, body.hold_inbound)
        .await?;
    Ok(Json(json!({
        "target": body.target,
        "hold_inbound": body.hold_inbound
    })))
}

fn effective_peer_site<'a>(
    engine: &FederationEngine,
    verified: Option<&'a VerifiedPeerSite>,
    headers: &'a HeaderMap,
) -> FedResult<Option<&'a str>> {
    if engine.config.require_spiffe_peers {
        let site = verified
            .map(|v| v.0.as_str())
            .ok_or_else(|| FedError::Forbidden("Unverified SPIFFE peer".into()))?;
        Ok(Some(site))
    } else {
        Ok(headers
            .get("x-misakas-peer-site")
            .and_then(|v| v.to_str().ok()))
    }
}

async fn peer_inbox(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerSite>>,
    Json(payload): Json<PeerInboxPayload>,
) -> FedResult<Json<Value>> {
    let peer_site = effective_peer_site(
        &engine,
        verified.as_ref().map(|v| &v.0),
        &headers,
    )?;
    let receipt = engine.receive_peer_envelope(peer_site, payload).await?;
    Ok(Json(serde_json::to_value(receipt).map_err(anyhow::Error::from)?))
}

async fn peer_control(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerSite>>,
    Json(action): Json<PeerControlAction>,
) -> FedResult<Json<Value>> {
    let peer_site = effective_peer_site(
        &engine,
        verified.as_ref().map(|v| &v.0),
        &headers,
    )?;
    let resp = engine.handle_peer_control(peer_site, action).await?;
    Ok(Json(resp))
}

async fn peer_receipt(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerSite>>,
    Json(signed): Json<SignedReceipt>,
) -> FedResult<StatusCode> {
    let peer_site = effective_peer_site(
        &engine,
        verified.as_ref().map(|v| &v.0),
        &headers,
    )?;
    engine.receive_peer_receipt(peer_site, signed).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn worker_claim(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<ClaimTurnRequest>,
) -> FedResult<Response> {
    check_worker_auth(&engine, &headers)?;
    match engine.claim_turn_wait(req).await? {
        Some(turn) => Ok((StatusCode::OK, Json(turn)).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn worker_dispatch(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(attempt_id): Path<Uuid>,
) -> FedResult<Json<Value>> {
    check_worker_auth(&engine, &headers)?;
    let ack = engine.mark_dispatched(attempt_id).await?;
    Ok(Json(serde_json::to_value(ack).map_err(anyhow::Error::from)?))
}

async fn worker_renew(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(attempt_id): Path<Uuid>,
    Json(req): Json<RenewLeaseRequest>,
) -> FedResult<Json<Value>> {
    check_worker_auth(&engine, &headers)?;
    let resp = engine.renew_lease(attempt_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_checkpoint(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(attempt_id): Path<Uuid>,
    Json(req): Json<CheckpointRequest>,
) -> FedResult<Json<Value>> {
    check_worker_auth(&engine, &headers)?;
    let resp = engine.checkpoint(attempt_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_finish(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(attempt_id): Path<Uuid>,
    Json(req): Json<FinishTurnRequest>,
) -> FedResult<Json<Value>> {
    check_worker_auth(&engine, &headers)?;
    let resp = engine.finish_turn(attempt_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn reconcile_turn(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(turn_id): Path<Uuid>,
    Json(req): Json<ReconcileTurnRequest>,
) -> FedResult<Json<Value>> {
    check_worker_auth(&engine, &headers)?;
    let resp = engine.reconcile_turn(turn_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn steer_turn(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(turn_id): Path<Uuid>,
    Json(req): Json<SteerTurnRequest>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resp = engine.steer_turn(&actor, turn_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn cancel_turn(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(turn_id): Path<Uuid>,
    body: Option<Json<CancelTurnRequest>>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let req = body.map(|b| b.0).unwrap_or(CancelTurnRequest { reason: None });
    let resp = engine.cancel_turn(&actor, turn_id, req).await?;
    Ok(Json(resp))
}

#[derive(Deserialize)]
struct MailboxQuery {
    #[serde(default)]
    after_cursor: i64,
    #[serde(default = "default_mailbox_limit")]
    limit: i64,
}

fn default_mailbox_limit() -> i64 {
    100
}

async fn get_mailbox(
    State(engine): State<FederationEngine>,
    Path(address): Path<String>,
    Query(query): Query<MailboxQuery>,
) -> FedResult<Json<Value>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let entries = engine
        .fetch_mailbox(&addr, query.after_cursor, query.limit)
        .await?;
    let cursor = entries
        .last()
        .map(|e| e.seq)
        .unwrap_or(query.after_cursor);
    Ok(Json(json!({
        "address": addr,
        "cursor": cursor,
        "entries": entries,
    })))
}

#[derive(Deserialize)]
struct SnapshotQuery {
    after_watermark: Option<i64>,
}

async fn get_snapshot(
    State(engine): State<FederationEngine>,
    Path(address): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> FedResult<Json<Value>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let snapshot = engine
        .get_conversation_snapshot(&addr, query.after_watermark)
        .await?;
    Ok(Json(serde_json::to_value(snapshot).map_err(anyhow::Error::from)?))
}

async fn compact_conversation(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(address): Path<String>,
    body: Option<Json<CompactConversationRequest>>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let resp = engine.compact_conversation(&actor, &addr, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn list_compactions(
    State(engine): State<FederationEngine>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let compactions = engine.list_compactions(&addr).await?;
    Ok(Json(json!({
        "conversation_address": addr,
        "compactions": compactions,
    })))
}

/// Reconnectable SSE stream: immediately emits the durable PostgreSQL snapshot + watermark,
/// then streams subsequent live events strictly newer than that watermark!
async fn conversation_events_sse(
    State(engine): State<FederationEngine>,
    Path(address): Path<String>,
    Query(query): Query<SnapshotQuery>,
) -> FedResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    // Subscribe BEFORE snapshotting so no event between snapshot and live stream is missed.
    let rx = engine.subscribe_live(&addr.as_canonical());
    let snapshot = engine
        .get_conversation_snapshot(&addr, query.after_watermark)
        .await?;
    let watermark = snapshot.watermark;
    let snapshot_json = serde_json::to_string(&snapshot).map_err(anyhow::Error::from)?;

    let initial = tokio_stream::once(Ok(Event::default()
        .event("snapshot")
        .id(watermark.to_string())
        .data(snapshot_json)));

    let live = BroadcastStream::new(rx).filter_map(move |item| match item {
        Ok(ev) if ev.seq > watermark => {
            let data = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default()
                .event(&ev.kind)
                .id(ev.seq.to_string())
                .data(data)))
        }
        _ => None,
    });

    Ok(Sse::new(initial.chain(live)).keep_alive(KeepAlive::default()))
}
