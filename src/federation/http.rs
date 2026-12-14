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
use crate::federation::peering::PeerPairAckPayload;
use crate::federation::studio_store::{
    CreateProjectReq, CreateThreadReq, CreateVirtualDirReq, DecideHoldReq,
    SetSummaryAgentReq, SpawnAgentReq, SubmitPostReq, UpdateAgentReq, UpdateGatePolicyReq,
    UpdateParticipantReq, UpdatePreferencesReq, UpdateProjectReq, UpdateSummaryReq,
    UpdateThreadReq, UpdateVirtualDirReq, UpsertDraftReq, UpsertWikiPageReq,
};
use crate::federation::types::{Actor, Address, FedError, FedResult};
use crate::federation::worker_api::{
    CancelTurnRequest, CheckpointRequest, ClaimTurnRequest, CompactConversationRequest,
    FinishTurnRequest, ReconcileTurnRequest, RenewLeaseRequest, SteerTurnRequest,
};
use crate::federation::workspace_fs;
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
    routing::{delete, get, patch, post, put},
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
        // Misakas Studio SPA bootstrap, SSE live events, & preferences
        .route("/fed/v1/studio/bootstrap", get(studio_bootstrap))
        .route("/fed/v1/studio/events", get(studio_events_sse))
        .route("/fed/v1/me/preferences", patch(update_my_preferences))
        // Studio Projects, Members, & Wikis
        .route("/fed/v1/projects", post(create_studio_project))
        .route("/fed/v1/projects/{project_id}", patch(update_studio_project))
        .route(
            "/fed/v1/projects/{project_id}/members",
            post(add_studio_project_member),
        )
        .route(
            "/fed/v1/projects/{project_id}/members/{addr}",
            patch(update_studio_project_member).delete(remove_studio_project_member),
        )
        .route("/fed/v1/projects/{project_id}/wiki", post(create_project_wiki))
        .route(
            "/fed/v1/projects/{project_id}/wiki/{slug}",
            put(upsert_project_wiki).delete(delete_project_wiki),
        )
        .route("/fed/v1/wikis", get(list_global_wikis))
        // Studio Threads, Posts, Summary, Participants, HopGuard, & Runs
        .route(
            "/fed/v1/threads",
            get(list_studio_threads).post(create_studio_thread),
        )
        .route(
            "/fed/v1/threads/{thread_id}",
            get(get_studio_thread).patch(update_studio_thread),
        )
        .route(
            "/fed/v1/threads/{thread_id}/pin",
            put(pin_studio_thread).delete(unpin_studio_thread),
        )
        .route("/fed/v1/threads/{thread_id}/posts", post(create_studio_post))
        .route(
            "/fed/v1/threads/{thread_id}/summary-agent",
            put(set_thread_summary_agent),
        )
        .route(
            "/fed/v1/threads/{thread_id}/summary/refresh",
            post(refresh_thread_summary),
        )
        .route(
            "/fed/v1/threads/{thread_id}/summary",
            put(update_thread_summary),
        )
        .route(
            "/fed/v1/threads/{thread_id}/participants/{addr}",
            put(upsert_thread_participant).delete(remove_thread_participant),
        )
        .route(
            "/fed/v1/threads/{thread_id}/agents/{addr}/compact",
            post(compact_thread_agent),
        )
        .route("/fed/v1/studio/workers", get(list_studio_workers))
        .route("/fed/v1/studio/agents", post(spawn_studio_agent))
        .route("/fed/v1/studio/agents/{addr}", patch(update_studio_agent))
        .route(
            "/fed/v1/studio/agents/{addr}/archive",
            post(archive_studio_agent),
        )
        .route("/fed/v1/me/approval-history", get(list_approval_history))
        .route(
            "/fed/v1/threads/{thread_id}/runs/{run_id}/steer",
            post(steer_studio_run),
        )
        .route(
            "/fed/v1/threads/{thread_id}/runs/{run_id}/cancel",
            post(cancel_studio_run),
        )
        // Inbox dashboard, unread receipts, mentions
        .route("/fed/v1/inbox/dashboard", get(get_inbox_dashboard))
        .route("/fed/v1/threads/{thread_id}/read", post(mark_thread_read))
        .route("/fed/v1/inbox/read-all", post(mark_all_threads_read))
        .route(
            "/fed/v1/threads/{thread_id}/posts/{seq}/mention-handled",
            post(mark_mention_handled),
        )
        .route("/fed/v1/inbox/mentions/handle-all", post(handle_all_mentions))
        // Personal sidebar (pins, virtual directories, thread drafts)
        .route(
            "/fed/v1/me/pinned-threads/{thread_id}",
            put(pin_user_thread).delete(unpin_user_thread),
        )
        .route(
            "/fed/v1/me/archived-threads/{thread_id}",
            put(archive_user_thread).delete(unarchive_user_thread),
        )
        .route("/fed/v1/me/directories", post(create_virtual_dir))
        .route(
            "/fed/v1/me/directories/{dir_id}",
            patch(update_virtual_dir).delete(delete_virtual_dir),
        )
        .route(
            "/fed/v1/me/directories/assignments/{thread_id}",
            put(assign_thread_dir),
        )
        .route("/fed/v1/me/thread-drafts", post(create_thread_draft))
        .route(
            "/fed/v1/me/thread-drafts/{draft_id}",
            put(update_thread_draft).delete(delete_thread_draft),
        )
        // Studio Gate Policy & Studio Hold Decisions
        .route(
            "/fed/v1/gate/policy",
            get(get_studio_gate_policy).patch(update_studio_gate_policy),
        )
        .route(
            "/fed/v1/studio/holds/{hold_id}/decision",
            post(decide_studio_hold),
        )
        // Same-site 1-hop resource shares
        .route(
            "/fed/v1/resources/shares",
            get(list_resource_shares).post(create_resource_share),
        )
        .route(
            "/fed/v1/resources/shares/policy",
            put(set_resource_share_policy),
        )
        .route(
            "/fed/v1/resources/shares/{share_id}",
            delete(delete_resource_share),
        )
        // Peer pairing (local admin initiate/list/decide; remote pair dispatch on unified listener)
        .route(
            "/fed/v1/peers/requests",
            get(list_peer_requests).post(initiate_peer_pairing_req),
        )
        .route("/fed/v1/peers/pair", post(peers_pair_dispatch))
        .route(
            "/fed/v1/peers/requests/{request_id}/decision",
            post(decide_peer_request),
        )
        // Thread workspace filesystem & Git status
        .route(
            "/fed/v1/threads/{thread_id}/files",
            get(list_thread_files).delete(delete_thread_files),
        )
        .route(
            "/fed/v1/threads/{thread_id}/files/{*path}",
            get(read_thread_file).put(put_thread_file),
        )
        .route("/fed/v1/threads/{thread_id}/folders", post(create_thread_folder))
        .route(
            "/fed/v1/threads/{thread_id}/files/rename",
            post(rename_thread_file),
        )
        .route(
            "/fed/v1/threads/{thread_id}/git/status",
            get(get_thread_git_status),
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
        .route("/fed/v1/peers/pair/ack", post(peer_pair_ack))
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
        .route("/fed/v1/peers/pair", post(peers_pair_dispatch))
        .with_state(engine.clone())
        .merge(peer_only_routes(engine))
}

/// Authenticate caller from headers:
/// - External human identity headers: `x-auth-issuer` + `x-auth-subject` -> mapped to local user ID
/// - Explicit authenticated local actor header `x-misakas-actor` (verified against local correspondents)
/// - In `DeploymentMode::Local`, loopback headerless requests resolve to the auto-seeded OS user owner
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
        match engine.resolve_local_actor(&addr).await {
            Ok(actor) => return Ok(actor),
            Err(err) => {
                if engine.is_local_mode() && addr.site == engine.site_id() {
                    let owner = engine.resolve_or_seed_local_owner().await?;
                    if owner.address == addr
                        || (addr.discriminator_id().is_none()
                            && addr.short_name() == owner.address.short_name())
                    {
                        return Ok(owner);
                    }
                }
                return Err(err);
            }
        }
    }
    if engine.is_local_mode() {
        return engine.resolve_or_seed_local_owner().await;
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
    let spiffe_id = engine
        .config
        .spiffe_svid
        .as_ref()
        .map(|s| s.current_spiffe_id().as_str().to_owned());
    let trust_domain = engine
        .config
        .spiffe_svid
        .as_ref()
        .map(|s| s.current_spiffe_id().trust_domain().to_owned());
    Json(json!({
        "site_id": engine.site_id(),
        "site_uuid": engine.identity.site_uuid(),
        "mode": engine.config.mode,
        "spiffe_id": spiffe_id,
        "trust_domain": trust_domain,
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

// ============================================================================
// Misakas Studio SPA, Workspaces, Resource Shares & Peer Pairing Endpoints
// ============================================================================

fn studio_workspaces_root(engine: &FederationEngine) -> std::path::PathBuf {
    if let Some(ref dir) = engine.config.workspaces_dir {
        return dir.clone();
    }
    if let Some(ref key_path) = engine.config.key_path
        && let Some(parent) = key_path.parent()
    {
        return parent.join("workspaces");
    }
    std::env::temp_dir().join(format!("misakas-workspaces-{}", engine.site_id()))
}

async fn studio_bootstrap(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let workers = engine.worker_supervisor_snapshot().await;
    let payload = engine.studio_bootstrap(&actor, workers.as_ref()).await?;
    Ok(Json(serde_json::to_value(payload).map_err(anyhow::Error::from)?))
}

async fn studio_events_sse(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let _actor = authenticate_actor(&engine, &headers).await?;
    let rx = engine.subscribe_studio_events();
    let live = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(ev) => {
            let data = serde_json::to_string(&ev).unwrap_or_default();
            Some(Ok(Event::default().id(ev.seq.to_string()).data(data)))
        }
        Err(_) => None,
    });
    Ok(Sse::new(live).keep_alive(KeepAlive::default()))
}

async fn update_my_preferences(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<UpdatePreferencesReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let prefs = engine.update_user_preferences(&actor, req).await?;
    Ok(Json(serde_json::to_value(prefs).map_err(anyhow::Error::from)?))
}

async fn create_studio_project(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<CreateProjectReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let project = engine.create_studio_project(&actor, req).await?;
    let wiki = engine
        .list_project_wiki(&actor, &project.id)
        .await
        .unwrap_or_default();
    Ok(Json(json!({
        "project": project,
        "wiki": wiki,
    })))
}

async fn update_studio_project(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<UpdateProjectReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let project = engine
        .update_studio_project(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct MemberPermissionBody {
    permission: String,
}

async fn add_studio_project_member(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<crate::federation::studio_store::UpsertMemberReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let project = engine
        .add_studio_project_member(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn update_studio_project_member(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((project_id, addr)): Path<(String, String)>,
    Json(body): Json<MemberPermissionBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let project = engine
        .update_studio_project_member(&actor, &project_id, &addr, &body.permission)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn remove_studio_project_member(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((project_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let project = engine
        .remove_studio_project_member(&actor, &project_id, &addr)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn create_project_wiki(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let page = engine
        .upsert_project_wiki_page(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(page).map_err(anyhow::Error::from)?))
}

async fn upsert_project_wiki(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((project_id, slug)): Path<(String, String)>,
    Json(mut req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    req.slug = Some(slug);
    let page = engine
        .upsert_project_wiki_page(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(page).map_err(anyhow::Error::from)?))
}

async fn delete_project_wiki(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((project_id, slug)): Path<(String, String)>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine
        .delete_project_wiki_page(&actor, &project_id, &slug)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_global_wikis(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let wikis = engine.list_global_wikis(&actor).await?;
    Ok(Json(serde_json::to_value(wikis).map_err(anyhow::Error::from)?))
}

async fn list_studio_threads(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let threads = engine.list_visible_threads(&actor).await?;
    Ok(Json(serde_json::to_value(threads).map_err(anyhow::Error::from)?))
}

async fn create_studio_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<CreateThreadReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.create_studio_thread(&actor, req).await?;
    let ws_root = studio_workspaces_root(&engine);
    let _ = workspace_fs::ensure_thread_workspace_dir(
        &ws_root,
        &thread.id,
        Some(&thread.starter),
        Some(&thread.title),
    )
    .await;
    let tree = workspace_fs::list_workspace_tree(&ws_root, &thread.id).await?;
    let git = workspace_fs::get_workspace_git_repo(&ws_root, &thread.id).await?;
    Ok(Json(json!({
        "thread": thread,
        "files": tree.files,
        "git": git,
    })))
}

async fn get_studio_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.get_studio_thread(&actor, &thread_id).await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn update_studio_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateThreadReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.update_studio_thread(&actor, &thread_id, req).await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn pin_studio_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine
        .set_studio_thread_pinned(&actor, &thread_id, true)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn unpin_studio_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine
        .set_studio_thread_pinned(&actor, &thread_id, false)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn create_studio_post(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(req): Json<SubmitPostReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.submit_studio_post(&actor, &thread_id, req).await?;
    let holds: Vec<_> = engine
        .list_studio_holds(&actor, None)
        .await?
        .into_iter()
        .filter(|h| h.thread_id == thread_id)
        .collect();
    Ok(Json(json!({
        "thread": thread,
        "holds": holds,
    })))
}

async fn set_thread_summary_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(req): Json<SetSummaryAgentReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine
        .set_studio_summary_agent(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn refresh_thread_summary(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.refresh_studio_summary(&actor, &thread_id).await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn update_thread_summary(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateSummaryReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine
        .update_studio_summary_manual(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn upsert_thread_participant(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, addr)): Path<(String, String)>,
    Json(mut req): Json<UpdateParticipantReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    req.address = addr;
    let thread = engine
        .update_studio_participant(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn remove_thread_participant(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine
        .remove_studio_participant(&actor, &thread_id, &addr)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn list_studio_workers(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let _actor = authenticate_actor(&engine, &headers).await?;
    let workers = engine.worker_supervisor_snapshot().await;
    let items = engine.list_studio_worker_resources(workers.as_ref()).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

async fn spawn_studio_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<SpawnAgentReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let workers = engine.worker_supervisor_snapshot().await;
    let identity = engine
        .spawn_studio_agent(&actor, req, workers.as_ref())
        .await?;
    Ok(Json(serde_json::to_value(identity).map_err(anyhow::Error::from)?))
}

async fn update_studio_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(addr): Path<String>,
    Json(req): Json<UpdateAgentReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let workers = engine.worker_supervisor_snapshot().await;
    let identity = engine
        .update_studio_agent(&actor, &addr, req, workers.as_ref())
        .await?;
    Ok(Json(serde_json::to_value(identity).map_err(anyhow::Error::from)?))
}

async fn archive_studio_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let identity = engine.archive_studio_agent(&actor, &addr).await?;
    Ok(Json(serde_json::to_value(identity).map_err(anyhow::Error::from)?))
}

async fn list_approval_history(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let items = engine.list_approval_history(&actor).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct CompactAgentBody {
    #[serde(default)]
    instructions: Option<String>,
    #[serde(default)]
    current_used_tokens: Option<usize>,
}

async fn compact_thread_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, addr)): Path<(String, String)>,
    body: Option<Json<CompactAgentBody>>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let resp = engine
        .compact_studio_agent_context(&actor, &thread_id, &addr, req.instructions.as_deref())
        .await?;
    let compacted_tokens = req.current_used_tokens.map(|t| t / 3);
    Ok(Json(json!({
        "compactedTokens": compacted_tokens,
        "result": resp,
    })))
}

#[derive(Deserialize)]
struct SteerRunBody {
    instruction: String,
}

async fn steer_studio_run(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, run_id)): Path<(String, String)>,
    Json(body): Json<SteerRunBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let run = engine
        .steer_studio_run(&actor, &thread_id, &run_id, &body.instruction)
        .await?;
    Ok(Json(serde_json::to_value(run).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize, Default)]
struct CancelRunBody {
    #[serde(default)]
    reason: Option<String>,
}

async fn cancel_studio_run(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, run_id)): Path<(String, String)>,
    body: Option<Json<CancelRunBody>>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let reason = body.and_then(|b| b.0.reason);
    let run = engine
        .cancel_studio_run(&actor, &thread_id, &run_id, reason.as_deref())
        .await?;
    Ok(Json(serde_json::to_value(run).map_err(anyhow::Error::from)?))
}

async fn get_inbox_dashboard(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let dash = engine.get_studio_inbox_dashboard(&actor).await?;
    Ok(Json(serde_json::to_value(dash).map_err(anyhow::Error::from)?))
}

async fn mark_thread_read(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine.mark_studio_thread_read(&actor, &thread_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mark_all_threads_read(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let count = engine.mark_all_studio_threads_read(&actor).await?;
    Ok(Json(json!({ "updated": count })))
}

async fn mark_mention_handled(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, seq)): Path<(String, i64)>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine
        .mark_studio_mention_handled(&actor, &thread_id, seq)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_all_mentions(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let count = engine.mark_all_studio_mentions_handled(&actor).await?;
    Ok(Json(json!({ "updated": count })))
}

async fn pin_user_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let pins = engine
        .set_user_pinned_thread(&actor, &thread_id, true)
        .await?;
    Ok(Json(json!({ "pinned": pins })))
}

async fn unpin_user_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine
        .set_user_pinned_thread(&actor, &thread_id, false)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn archive_user_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let archived = engine
        .set_user_archived_thread(&actor, &thread_id, true)
        .await?;
    Ok(Json(json!({ "archived": archived })))
}

async fn unarchive_user_thread(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine
        .set_user_archived_thread(&actor, &thread_id, false)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_virtual_dir(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<CreateVirtualDirReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let dirs = engine.create_user_virtual_dir(&actor, req).await?;
    let created = dirs
        .into_iter()
        .last()
        .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Created directory missing")))?;
    Ok(Json(serde_json::to_value(created).map_err(anyhow::Error::from)?))
}

async fn update_virtual_dir(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(dir_id): Path<String>,
    Json(req): Json<UpdateVirtualDirReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let dirs = engine
        .update_user_virtual_dir(&actor, &dir_id, req)
        .await?;
    let updated = dirs
        .into_iter()
        .find(|d| d.id == dir_id)
        .ok_or_else(|| FedError::NotFound(format!("Virtual directory '{dir_id}' not found")))?;
    Ok(Json(serde_json::to_value(updated).map_err(anyhow::Error::from)?))
}

async fn delete_virtual_dir(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(dir_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine.delete_user_virtual_dir(&actor, &dir_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AssignThreadDirBody {
    #[serde(default, alias = "dir_id")]
    directory_id: Option<String>,
}

async fn assign_thread_dir(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(body): Json<AssignThreadDirBody>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine
        .assign_thread_virtual_dir(&actor, &thread_id, body.directory_id.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_thread_draft(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let draft = engine.upsert_user_thread_draft(&actor, req).await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn update_thread_draft(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(draft_id): Path<String>,
    Json(mut req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    req.id = Some(draft_id);
    let draft = engine.upsert_user_thread_draft(&actor, req).await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn delete_thread_draft(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(draft_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine.delete_user_thread_draft(&actor, &draft_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_studio_gate_policy(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let _actor = authenticate_actor(&engine, &headers).await?;
    let policy = engine.get_studio_gate_policy().await?;
    Ok(Json(serde_json::to_value(policy).map_err(anyhow::Error::from)?))
}

async fn update_studio_gate_policy(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(req): Json<UpdateGatePolicyReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let policy = engine.update_studio_gate_policy(&actor, req).await?;
    Ok(Json(serde_json::to_value(policy).map_err(anyhow::Error::from)?))
}

async fn decide_studio_hold(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(hold_id): Path<String>,
    Json(req): Json<DecideHoldReq>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let hold = engine.decide_studio_hold(&actor, &hold_id, req).await?;
    let thread = if !hold.thread_id.trim().is_empty() {
        engine.get_studio_thread(&actor, &hold.thread_id).await.ok()
    } else {
        None
    };
    Ok(Json(json!({
        "hold": hold,
        "thread": thread,
    })))
}

async fn list_resource_shares(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let shares = engine.list_resource_shares(&actor).await?;
    Ok(Json(serde_json::to_value(shares).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateResourceShareBody {
    #[serde(alias = "resource_address")]
    resource_address: String,
    #[serde(alias = "grantee_address")]
    grantee_address: String,
}

async fn create_resource_share(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<CreateResourceShareBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resource = Address::from_str(body.resource_address.trim())
        .map_err(|e| FedError::BadRequest(format!("Invalid resource address: {e}")))?;
    let grantee = Address::from_str(body.grantee_address.trim())
        .map_err(|e| FedError::BadRequest(format!("Invalid grantee address: {e}")))?;
    let share = engine
        .grant_resource_share(&actor, &resource, &grantee)
        .await?;
    Ok(Json(serde_json::to_value(share).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetResourceSharePolicyBody {
    #[serde(alias = "resource_address")]
    resource_address: String,
    #[serde(alias = "grantee_address")]
    grantee_address: String,
    policy: String,
}

async fn set_resource_share_policy(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<SetResourceSharePolicyBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let resource = Address::from_str(body.resource_address.trim())
        .map_err(|e| FedError::BadRequest(format!("Invalid resource address: {e}")))?;
    let grantee = Address::from_str(body.grantee_address.trim())
        .map_err(|e| FedError::BadRequest(format!("Invalid grantee address: {e}")))?;
    let share = engine
        .set_resource_share_policy(&actor, &resource, &grantee, body.policy.trim())
        .await?;
    Ok(Json(serde_json::to_value(share).map_err(anyhow::Error::from)?))
}

async fn delete_resource_share(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(share_id): Path<String>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    engine.revoke_resource_share(&actor, &share_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ListPeerRequestsQuery {
    status: Option<String>,
}

async fn list_peer_requests(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Query(query): Query<ListPeerRequestsQuery>,
) -> FedResult<Json<Value>> {
    let _actor = authenticate_actor(&engine, &headers).await?;
    let list = engine
        .list_peer_requests(query.status.as_deref())
        .await?;
    Ok(Json(serde_json::to_value(list).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InitiatePairBody {
    #[serde(default, alias = "endpoint", alias = "peer_endpoint")]
    peer_endpoint: String,
}

async fn initiate_peer_pairing_req(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<InitiatePairBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let rec = engine
        .initiate_peer_pairing(&actor, &body.peer_endpoint)
        .await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

async fn peers_pair_dispatch(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    peer_ext: Option<Extension<PeerSpiffeId>>,
    Json(body): Json<Value>,
) -> FedResult<Json<Value>> {
    if body.get("public_key_b64").is_some() {
        let payload: crate::federation::peering::PeerPairRequestPayload =
            serde_json::from_value(body)
                .map_err(|e| FedError::BadRequest(format!("Invalid pair payload: {e}")))?;
        let peer_spiffe = if engine.config.require_spiffe_peers {
            let Some(Extension(ref peer_id)) = peer_ext else {
                return Err(FedError::Forbidden(
                    "Missing SPIFFE X.509-SVID for peer pairing".into(),
                ));
            };
            let Some(verified_site) = peer_id.0.site_id_in(&engine.config.spiffe_trust_domains)
            else {
                return Err(FedError::Forbidden(format!(
                    "SPIFFE ID {} is not an authorized /site/<site_id> peer",
                    peer_id.0
                )));
            };
            if verified_site != payload.site_id {
                return Err(FedError::Forbidden(format!(
                    "SPIFFE site '{verified_site}' does not match payload site '{}'",
                    payload.site_id
                )));
            }
            Some(peer_id.0.as_str().to_owned())
        } else {
            peer_ext
                .map(|Extension(p)| p.0.as_str().to_owned())
                .or_else(|| {
                    headers
                        .get("x-misakas-peer-spiffe-id")
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned)
                })
        };
        let rec = engine
            .receive_peer_pair_request(payload, peer_spiffe.as_deref())
            .await?;
        return Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?));
    }

    let endpoint = body
        .get("peerEndpoint")
        .or_else(|| body.get("endpoint"))
        .or_else(|| body.get("peer_endpoint"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let actor = authenticate_actor(&engine, &headers).await?;
    let rec = engine.initiate_peer_pairing(&actor, endpoint).await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

async fn peer_pair_ack(
    State(engine): State<FederationEngine>,
    Json(ack): Json<PeerPairAckPayload>,
) -> FedResult<Json<Value>> {
    engine.apply_peer_pair_ack(ack).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct DecidePeerBody {
    #[serde(default)]
    approved: Option<bool>,
    #[serde(default)]
    action: Option<String>,
}

async fn decide_peer_request(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(request_id): Path<String>,
    Json(body): Json<DecidePeerBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let approved = match (body.approved, body.action.as_deref()) {
        (Some(b), _) => b,
        (None, Some("approve")) => true,
        (None, Some("reject")) => false,
        _ => {
            return Err(FedError::BadRequest(
                "Expected approved boolean or action ('approve'|'reject')".into(),
            ));
        }
    };
    let rec = engine
        .decide_peer_request(&actor, &request_id, approved)
        .await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

async fn list_thread_files(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.require_thread_access(&actor, &thread_id, false).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::ensure_thread_workspace_dir(
        &root,
        &thread_id,
        Some(&thread.starter),
        Some(&thread.title),
    )
    .await?;
    let tree = workspace_fs::list_workspace_tree(&root, &thread_id).await?;
    Ok(Json(serde_json::to_value(tree).map_err(anyhow::Error::from)?))
}

async fn read_thread_file(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, raw_path)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let _ = engine.require_thread_access(&actor, &thread_id, false).await?;
    let root = studio_workspaces_root(&engine);
    let clean = raw_path.strip_prefix('/').unwrap_or(&raw_path);
    let file = workspace_fs::read_workspace_file(&root, &thread_id, clean).await?;
    Ok(Json(serde_json::to_value(file).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct PutFileBody {
    content: String,
}

async fn put_thread_file(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path((thread_id, raw_path)): Path<(String, String)>,
    Json(body): Json<PutFileBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::ensure_thread_workspace_dir(
        &root,
        &thread_id,
        Some(&thread.starter),
        Some(&thread.title),
    )
    .await?;
    let clean = raw_path.strip_prefix('/').unwrap_or(&raw_path);
    let file = workspace_fs::write_workspace_file(&root, &thread_id, clean, &body.content).await?;
    Ok(Json(serde_json::to_value(file).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct CreateFolderBody {
    path: String,
}

async fn create_thread_folder(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(body): Json<CreateFolderBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::ensure_thread_workspace_dir(
        &root,
        &thread_id,
        Some(&thread.starter),
        Some(&thread.title),
    )
    .await?;
    let clean = workspace_fs::sanitize_rel_path(&body.path)?;
    workspace_fs::create_workspace_folder(&root, &thread_id, &clean).await?;
    Ok(Json(json!({ "path": clean })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameFileBody {
    from_path: String,
    to_path: String,
}

async fn rename_thread_file(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(body): Json<RenameFileBody>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let _ = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    let clean_from = workspace_fs::sanitize_rel_path(&body.from_path)?;
    let clean_to = workspace_fs::sanitize_rel_path(&body.to_path)?;
    workspace_fs::rename_workspace_entry(&root, &thread_id, &clean_from, &clean_to).await?;
    Ok(Json(json!({
        "fromPath": clean_from,
        "toPath": clean_to,
    })))
}

#[derive(Deserialize)]
struct DeleteFilesBody {
    paths: Vec<String>,
}

async fn delete_thread_files(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(body): Json<DeleteFilesBody>,
) -> FedResult<StatusCode> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let _ = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::delete_workspace_entries(&root, &thread_id, &body.paths).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_thread_git_status(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let actor = authenticate_actor(&engine, &headers).await?;
    let thread = engine.require_thread_access(&actor, &thread_id, false).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::ensure_thread_workspace_dir(
        &root,
        &thread_id,
        Some(&thread.starter),
        Some(&thread.title),
    )
    .await?;
    let git = workspace_fs::get_workspace_git_repo(&root, &thread_id).await?;
    Ok(Json(serde_json::to_value(git).map_err(anyhow::Error::from)?))
}
