//! HTTP API router for the Chobits Federation Agent Framework (`/fed/v1/*`, `docs/server-spec.md` §2.1, §2.3, §9).
//!
//! All external actors (Studio browser, approval bridge, peer Chobits sites, and worker
//! adapters `chobits-codex` / `chobits-omp` / `chobits-agy`) interact exclusively over HTTP APIs — never SQL.

use crate::config::{TrustedProxyNet, canonical_ip, is_trusted_proxy_peer};
use crate::federation::FederationEngine;
use crate::federation::secrets::{CreateUserSecretReq, MintSecretLeasesReq, UpdateUserSecretReq};
use crate::federation::account_pool::{
    BorrowWorkerAccountReq, CreateTeamReq, StartLoginSessionReq, SubmitLoginSessionReq,
    UpdateTeamReq, UpdateWorkerAccountReq, UpsertTeamMemberReq, WorkerAccountPollRequest,
    WorkerBalanceBatchRequest, WorkerLoginCompleteRequest, WorkerLoginSnapshotRequest,
    WorkerLogoutAckRequest,
};
use crate::federation::blobs::{extract_chobits_file_refs, is_blob_authorized_for_peer};
use crate::federation::cronjob::{CreateCronjobReq, RunCronjobNowReq, UpdateCronjobReq};
use crate::federation::directory::{PublishResourceRequest, UpsertDirectoryResource};
use crate::federation::gate::{HoldDecisionRequest, HoldRecord};
use crate::federation::mail::{
    EditPendingRequestBody, RemoteControlBody, SubmitMessageRequest,
};
use crate::federation::studio_replay::{Delivery, Resume, StudioSubscription};
use crate::federation::studio_store::{
    CommitFuseDraftReq, CreateAgentSpawnReq, CreateFuseDraftReq, CreateProjectReq, CreateThreadReq,
    DecideHoldReq, DecideSpawnRequestReq, PeerAgentProxyReq, PredictWordCompleteReq,
    ReviseFuseDraftReq, SetSummaryAgentReq, SpawnAgentReq, SubmitPostReq, UpdateAgentReq,
    UpdateFuseDraftReq, UpdateGatePolicyReq, UpdateParticipantReq, UpdatePreferencesReq,
    UpdateProjectReq, UpdateSummaryReq, UpdateThreadReq, UpsertDraftReq, UpsertMemberReq,
    UpsertWikiPageReq, prepare_thread_for_agent, validate_idempotency_key_header,
};
use crate::federation::types::{Actor, Address, FedError, FedResult, MessageKind};
use crate::federation::worker_api::{
    AttemptTokenContext, CancelTurnRequest, CheckpointRequest, ClaimTurnRequest,
    ReconcileTurnRequest, SteerTurnRequest,
};
use crate::federation::workspace_fs;
use crate::spiffe::PeerSpiffeId;
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{any, delete, get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

impl IntoResponse for FedError {
    fn into_response(self) -> Response {
        let status = StatusCode::from_u16(self.status_code())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.into_error_envelope())).into_response()
    }
}

fn operator_probe_routes() -> Router<FederationEngine> {
    Router::new()
        .route("/fed/v1/health", get(health_info))
        .route("/healthz", get(health_info))
        .route("/fed/v1/ready", get(readiness_info))
        .route("/readyz", get(readiness_info))
        .route("/fed/v1/version", get(version_info))
        .route("/version", get(version_info))
}

/// Build the complete `/fed/v1/*` Axum router (used in single-listener in-process tests).
pub fn routes(engine: FederationEngine) -> Router {
    let authed_test = human_routes_inner().route_layer(middleware::from_fn_with_state(
        engine.clone(),
        authenticate_test_local_middleware,
    ));
    let worker_routes = worker_routes_inner(engine.clone());
    let secret_lease_routes = agent_secret_lease_routes(engine.clone());

    Router::new()
        .merge(operator_probe_routes())
        .route("/fed/v1/site", get(site_info))
        .route("/fed/v1/users/map", post(map_human_user))
        .merge(authed_test)
        .merge(worker_routes)
        .merge(secret_lease_routes)
        .with_state(engine.clone())
        .merge(peer_only_routes(engine))
        .route("/fed/{*rest}", any(api_not_found))
}

/// Human/Studio control-plane router exposed on the reverse-proxy Unix socket and (when wrapped
/// by [`wrap_trusted_proxy_router`]) on the dedicated human/Studio HTTP proxy listener.
/// Deliberately excludes `/fed/v1/worker/*`, `/fed/v1/inbox`, and all `/fed/v1/peer/*` routes.
pub fn proxy_routes(engine: FederationEngine) -> Router {
    let authed_proxy = human_routes_inner().route_layer(middleware::from_fn_with_state(
        engine.clone(),
        authenticate_proxy_middleware,
    ));

    Router::new()
        .merge(operator_probe_routes())
        .route("/fed/v1/site", get(site_info))
        .route("/fed/v1/users/map", post(map_human_user))
        .merge(authed_proxy)
        .route("/fed/{*rest}", any(api_not_found))
        .with_state(engine)
}

/// Human/Studio control-plane router for the dedicated TCP HTTP proxy listener, enforcing
/// default-deny socket-peer source verification (`site.http.trusted_proxies`).
pub fn proxy_tcp_routes(engine: FederationEngine, trusted_proxies: Vec<TrustedProxyNet>) -> Router {
    wrap_trusted_proxy_router(proxy_routes(engine), trusted_proxies)
}

/// Wrap a proxy `Router` (including any static Studio fallback) with default-deny socket-peer
/// verification against `trusted_proxies`. `X-Forwarded-*`, `X-Real-IP`, and `Forwarded` headers
/// are ignored completely for trust evaluation.
pub fn wrap_trusted_proxy_router(app: Router, trusted_proxies: Vec<TrustedProxyNet>) -> Router {
    let allowlist = Arc::new(trusted_proxies);
    app.layer(middleware::from_fn_with_state(
        allowlist,
        verify_trusted_proxy_peer_middleware,
    ))
}

fn agent_secret_lease_routes(engine: FederationEngine) -> Router<FederationEngine> {
    Router::new()
        .route(
            "/fed/v1/secret-leases/{lease_token}",
            get(redeem_secret_lease),
        )
        .route("/fed/v1/mailbox", get(agent_get_mailbox))
        .route("/fed/v1/agent/workers", get(agent_list_workers))
        .route(
            "/fed/v1/agent/spawn-requests",
            get(agent_list_spawn_requests).post(agent_create_spawn_request),
        )
        .route(
            "/fed/v1/agent/spawn-requests/{request_id}",
            get(agent_get_spawn_request),
        )
        .route_layer(middleware::from_fn_with_state(
            engine,
            authenticate_agent_middleware,
        ))
}

/// Worker & agent router exposed on the loopback TCP listener (`site.http.listen_addr`).
/// Never accepts `x-auth-*` human proxy headers or exposes human/Studio mutation routes.
pub fn worker_agent_routes(engine: FederationEngine) -> Router {
    let worker_routes = worker_routes_inner(engine.clone());
    let agent_routes = Router::new()
        .route("/fed/v1/discover", get(discover))
        .route("/fed/v1/threads/{thread_id}", get(get_studio_thread))
        .route(
            "/fed/v1/blobs",
            post(agent_upload_blob).layer(DefaultBodyLimit::disable()),
        )
        .route("/fed/v1/blobs/{sha256}", get(download_blob))
        .route(
            "/fed/v1/secret-leases/{lease_token}",
            get(redeem_secret_lease),
        )
        .route("/fed/v1/messages", post(agent_submit_message))
        .route("/fed/v1/messages/{message_id}", get(get_message_status))
        .route("/fed/v1/mailbox", get(agent_get_mailbox))
        .route("/fed/v1/agent/workers", get(agent_list_workers))
        .route(
            "/fed/v1/agent/spawn-requests",
            get(agent_list_spawn_requests).post(agent_create_spawn_request),
        )
        .route(
            "/fed/v1/agent/spawn-requests/{request_id}",
            get(agent_get_spawn_request),
        )
        .route_layer(middleware::from_fn_with_state(
            engine.clone(),
            authenticate_agent_middleware,
        ));

    Router::new()
        .merge(operator_probe_routes())
        .route("/fed/v1/site", get(site_info))
        .merge(worker_routes)
        .merge(agent_routes)
        .route("/fed/{*rest}", any(api_not_found))
        .with_state(engine)
}

fn worker_routes_inner(engine: FederationEngine) -> Router<FederationEngine> {
    Router::new()
        .route("/fed/v1/worker/claim", post(worker_claim))
        .route(
            "/fed/v1/worker/attempts/{attempt_id}/checkpoint",
            post(worker_checkpoint).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/fed/v1/worker/accounts/poll", post(worker_accounts_poll))
        .route(
            "/fed/v1/worker/accounts/login/{login_id}/snapshot",
            post(worker_login_snapshot),
        )
        .route(
            "/fed/v1/worker/accounts/login/{login_id}/complete",
            post(worker_login_complete),
        )
        .route(
            "/fed/v1/worker/accounts/logout/{slot_id}/ack",
            post(worker_logout_ack),
        )
        .route(
            "/fed/v1/worker/accounts/balance",
            post(worker_accounts_balance),
        )
        .route("/fed/v1/worker/models", post(worker_report_models))
        .route_layer(middleware::from_fn_with_state(
            engine,
            verify_worker_token_middleware,
        ))
}

fn human_routes_inner() -> Router<FederationEngine> {
    Router::new()
        // Discovery & shared directory
        .route("/fed/v1/discover", get(discover))
        .route("/fed/v1/directory/sites", get(list_directory_sites))
        .route("/fed/v1/directory/publish", post(publish_resource))
        .route(
            "/fed/v1/directory/resources",
            get(list_directory).post(upsert_directory),
        )
        .route("/fed/v1/directory/sync", post(sync_directory))
        .route("/fed/v1/peers/{site_id}/health", get(peer_health))
        // User account lifecycle (federation human management)
        .route("/fed/v1/users/{address}/archive", post(archive_human_user))
        .route(
            "/fed/v1/users/{address}/unarchive",
            post(unarchive_human_user),
        )
        .route("/fed/v1/users/{address}", delete(delete_human_user))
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
        .route(
            "/fed/v1/gate/policy",
            get(get_studio_gate_policy).patch(update_studio_gate_policy),
        )
        .route(
            "/fed/v1/studio/holds/{hold_id}/decision",
            post(decide_studio_hold),
        )
        // Turns & local worker status
        .route("/fed/v1/turns/{turn_id}/reconcile", post(reconcile_turn))
        .route("/fed/v1/turns/{turn_id}/steer", post(steer_turn))
        .route("/fed/v1/turns/{turn_id}/cancel", post(cancel_turn))
        .route("/fed/v1/turns/{turn_id}/frames", get(get_turn_frames))
        .route("/fed/v1/turns/{turn_id}/activities", get(get_turn_activities))
        .route("/fed/v1/local/workers", get(list_local_workers))
        // Conversation mailbox & turn list (no v1 /compact, /snapshot, /compactions, /events)
        .route(
            "/fed/v1/conversations/{address}/mailbox",
            get(get_mailbox),
        )
        .route(
            "/fed/v1/conversations/{address}/turns",
            get(list_conversation_turns),
        )
        // Chobits Studio SPA bootstrap, SSE live events, & preferences
        .route("/fed/v1/studio/bootstrap", get(studio_bootstrap))
        .route("/fed/v1/studio/events", get(studio_events_sse))
        .route("/fed/v1/me/preferences", patch(update_my_preferences))
        .route("/fed/v1/me/approval-history", get(list_approval_history))
        // Studio Projects, Members, & Wikis
        .route(
            "/fed/v1/projects",
            get(list_studio_projects).post(create_studio_project),
        )
        .route(
            "/fed/v1/projects/{project_id}",
            get(get_studio_project)
                .patch(update_studio_project)
                .delete(delete_studio_project),
        )
        .route(
            "/fed/v1/projects/{project_id}/members",
            get(list_studio_project_members).post(add_studio_project_member),
        )
        .route(
            "/fed/v1/projects/{project_id}/members/{addr}",
            patch(update_studio_project_member).delete(remove_studio_project_member),
        )
        .route(
            "/fed/v1/projects/{project_id}/wiki",
            get(list_project_wiki).post(create_project_wiki),
        )
        .route(
            "/fed/v1/projects/{project_id}/wiki/{slug}",
            get(get_project_wiki_page)
                .put(upsert_project_wiki)
                .delete(delete_project_wiki),
        )
        .route("/fed/v1/wikis", get(list_global_wikis))
        // Studio Threads, Posts, Summary, Participants, Agents, & Runs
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
            "/fed/v1/threads/{thread_id}/fuse-drafts",
            post(create_thread_fuse_draft),
        )
        .route(
            "/fed/v1/threads/{thread_id}/fuse-drafts/{draft_id}",
            patch(update_thread_fuse_draft).delete(discard_thread_fuse_draft),
        )
        .route(
            "/fed/v1/threads/{thread_id}/fuse-drafts/{draft_id}/revise",
            post(revise_thread_fuse_draft),
        )
        .route(
            "/fed/v1/threads/{thread_id}/fuse-drafts/{draft_id}/commit",
            post(commit_thread_fuse_draft),
        )
        .route(
            "/fed/v1/threads/{thread_id}/participants/{addr}",
            put(upsert_thread_participant).delete(remove_thread_participant),
        )
        .route("/fed/v1/studio/workers", get(list_studio_workers))
        .route(
            "/fed/v1/studio/predict/complete",
            post(complete_studio_word_prediction),
        )
        .route(
            "/fed/v1/studio/worker-accounts",
            get(list_studio_worker_accounts),
        )
        .route(
            "/fed/v1/studio/worker-accounts/login-sessions",
            post(start_studio_worker_login_session),
        )
        .route(
            "/fed/v1/studio/worker-accounts/login-sessions/{login_id}",
            get(get_studio_worker_login_session),
        )
        .route(
            "/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
            post(submit_studio_worker_login_session),
        )
        .route(
            "/fed/v1/studio/worker-accounts/login-sessions/{login_id}/cancel",
            post(cancel_studio_worker_login_session),
        )
        .route(
            "/fed/v1/studio/worker-accounts/{slot_id}",
            patch(update_studio_worker_account),
        )
        .route(
            "/fed/v1/studio/worker-accounts/{slot_id}/logout",
            post(logout_studio_worker_account),
        )
        .route(
            "/fed/v1/studio/worker-accounts/{slot_id}/probe",
            post(probe_studio_worker_account),
        )
        .route(
            "/fed/v1/studio/worker-accounts/{slot_id}/borrow",
            post(borrow_studio_worker_account),
        )
        .route(
            "/fed/v1/studio/teams",
            get(list_studio_teams).post(create_studio_team),
        )
        .route(
            "/fed/v1/studio/teams/{team_id}",
            patch(update_studio_team).delete(delete_studio_team),
        )
        .route(
            "/fed/v1/studio/teams/{team_id}/members",
            post(upsert_studio_team_member),
        )
        .route(
            "/fed/v1/studio/teams/{team_id}/members/{addr}",
            delete(remove_studio_team_member),
        )
        .route("/fed/v1/studio/agents", post(spawn_studio_agent))
        .route(
            "/fed/v1/studio/spawn-requests",
            get(list_studio_spawn_requests),
        )
        .route(
            "/fed/v1/studio/spawn-requests/{request_id}/decision",
            post(decide_studio_spawn_request),
        )
        .route(
            "/fed/v1/studio/agents/{addr}",
            patch(update_studio_agent).delete(delete_studio_agent),
        )
        .route(
            "/fed/v1/studio/agents/{addr}/archive",
            post(archive_studio_agent),
        )
        .route(
            "/fed/v1/studio/agents/{addr}/unarchive",
            post(unarchive_studio_agent),
        )
        .route(
            "/fed/v1/threads/{thread_id}/runs/{run_id}/steer",
            post(steer_studio_run),
        )
        .route(
            "/fed/v1/threads/{thread_id}/runs/{run_id}/cancel",
            post(cancel_studio_run),
        )
        .route(
            "/fed/v1/threads/{thread_id}/runs/{run_id}/reconcile",
            post(reconcile_studio_run),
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
        // Personal sidebar (pins, archives, thread drafts)
        .route(
            "/fed/v1/me/pinned-threads/{thread_id}",
            put(pin_user_thread).delete(unpin_user_thread),
        )
        .route(
            "/fed/v1/me/archived-threads/{thread_id}",
            put(archive_user_thread).delete(unarchive_user_thread),
        )
        .route("/fed/v1/me/thread-drafts", post(create_thread_draft))
        .route(
            "/fed/v1/me/thread-drafts/{draft_id}",
            put(update_thread_draft).delete(delete_thread_draft),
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
        // Thread workspace filesystem & non-executing Git status
        .route(
            "/fed/v1/threads/{thread_id}/files",
            get(list_thread_files).delete(delete_thread_files),
        )
        .route(
            "/fed/v1/threads/{thread_id}/files/{*path}",
            get(read_thread_file)
                .put(put_thread_file)
                .delete(delete_thread_file_path),
        )
        .route("/fed/v1/threads/{thread_id}/folders", post(create_thread_folder))
        .route(
            "/fed/v1/threads/{thread_id}/files-rename",
            post(rename_thread_file),
        )
        .route(
            "/fed/v1/threads/{thread_id}/git/status",
            get(get_thread_git_status),
        )
        // User-configured Cronjobs & URL Event Pollers
        .route(
            "/fed/v1/cronjobs",
            get(list_cronjobs).post(create_cronjob),
        )
        .route(
            "/fed/v1/cronjobs/{job_id}",
            get(get_cronjob_detail)
                .patch(update_cronjob)
                .delete(delete_cronjob),
        )
        .route("/fed/v1/cronjobs/{job_id}/run", post(run_cronjob_now))
        // Encrypted User Secrets & Bounded Capability Leases
        .route(
            "/fed/v1/me/secrets",
            get(list_my_secrets).post(create_my_secret),
        )
        .route(
            "/fed/v1/me/secrets/leases",
            post(mint_my_secret_leases),
        )
        .route(
            "/fed/v1/me/secrets/{secret_id}",
            patch(update_my_secret).delete(delete_my_secret),
        )
        .route(
            "/fed/v1/me/secrets/{secret_id}/accesses",
            get(get_my_secret_accesses),
        )
        .route(
            "/fed/v1/me/secret-leases/{lease_id}/revoke",
            post(revoke_my_secret_lease),
        )
}

fn peer_only_routes(engine: FederationEngine) -> Router {
    Router::new()
        // Peer-to-peer signed JSON delivery, deferred receipts, blobs, control, pairing, & remote agent proxy (§9.1)
        .route("/fed/v1/peer/pair", post(peer_pair_receive))
        .route("/fed/v1/peer/pair/ack", post(peer_pair_ack))
        .route(
            "/fed/v1/inbox",
            post(peer_inbox).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/fed/v1/peer/blobs/{sha256}", get(peer_download_blob))
        .route("/fed/v1/peer/control", post(peer_control))
        .route("/fed/v1/peer/receipt", post(peer_receipt))
        .route("/fed/v1/peer/agents/spawn", post(peer_spawn_agent))
        .route(
            "/fed/v1/peer/agents/{address}",
            patch(peer_update_agent).delete(peer_delete_agent),
        )
        .route(
            "/fed/v1/peer/agents/{address}/archive",
            post(peer_archive_agent),
        )
        .route(
            "/fed/v1/peer/agents/{address}/unarchive",
            post(peer_unarchive_agent),
        )
        .route(
            "/fed/v1/peer/worker-accounts/sync",
            post(peer_worker_accounts_sync),
        )
        .route_layer(middleware::from_fn_with_state(
            engine.clone(),
            verify_peer_spiffe_layer,
        ))
        .with_state(engine)
}

/// Dedicated federation peer router exposed on the SPIFFE mTLS peer listener (§2.3, §9.1).
pub fn peer_routes(engine: FederationEngine) -> Router {
    Router::new()
        .merge(operator_probe_routes())
        .route("/fed/v1/site", get(site_info))
        .with_state(engine.clone())
        .merge(peer_only_routes(engine))
        .route("/fed/{*rest}", any(api_not_found))
}

/// Dedicated local console control router exposed strictly on `<runtime_dir>/admin.sock` (mode `0600`).
pub fn admin_console_routes(engine: FederationEngine) -> Router {
    Router::new()
        .merge(operator_probe_routes())
        .route("/fed/v1/site", get(site_info))
        .route(
            "/admin/v1/peers/requests",
            get(list_peer_requests).post(initiate_peer_pairing_req),
        )
        .route("/admin/v1/peers/pair", post(local_initiate_peer_pair))
        .route(
            "/admin/v1/peers/requests/{request_id}/decision",
            post(decide_peer_request),
        )
        .with_state(engine)
        .route("/{*rest}", any(api_not_found))
}

// ============================================================================
// Authentication & RBAC Middleware (§2.1, §2.3, §9.2)
// ============================================================================

#[derive(Clone)]
struct VerifiedPeerInfo {
    site_id: String,
    spiffe_id: String,
    trust_domain: String,
}

fn route_allowed_for_agent(method: &Method, path: &str) -> bool {
    match *method {
        Method::GET => {
            if path == "/fed/v1/discover"
                || path == "/fed/v1/mailbox"
                || path == "/fed/v1/agent/workers"
                || path == "/fed/v1/agent/spawn-requests"
            {
                return true;
            }
            if let Some(rest) = path.strip_prefix("/fed/v1/agent/spawn-requests/") {
                return !rest.is_empty() && !rest.contains('/');
            }
            if let Some(rest) = path.strip_prefix("/fed/v1/threads/") {
                return !rest.is_empty() && !rest.contains('/');
            }
            if let Some(rest) = path.strip_prefix("/fed/v1/blobs/") {
                return !rest.is_empty() && !rest.contains('/');
            }
            if let Some(rest) = path.strip_prefix("/fed/v1/secret-leases/") {
                return !rest.is_empty() && !rest.contains('/');
            }
            if let Some(rest) = path.strip_prefix("/fed/v1/messages/") {
                return !rest.is_empty() && !rest.contains('/');
            }
            false
        }
        Method::POST => {
            path == "/fed/v1/messages"
                || path == "/fed/v1/blobs"
                || path == "/fed/v1/agent/spawn-requests"
        }
        _ => false,
    }
}

fn extract_bearer_token(headers: &HeaderMap) -> Option<&str> {
    let auth = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())?;
    let token = auth.strip_prefix("Bearer ")?.trim();
    if token.is_empty() {
        None
    } else {
        Some(token)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    use sha2::{Digest, Sha256};
    let da = Sha256::digest(a);
    let db = Sha256::digest(b);
    let mut diff = 0u8;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= std::hint::black_box(*x ^ *y);
    }
    diff == 0
}

fn parse_single_nonempty_auth_header<'a>(
    headers: &'a HeaderMap,
    name: &'static str,
) -> FedResult<&'a str> {
    let mut iter = headers.get_all(name).iter();
    let Some(first) = iter.next() else {
        return Err(FedError::BadRequest(format!(
            "Missing or empty {name} header"
        )));
    };
    if iter.next().is_some() {
        return Err(FedError::BadRequest(format!(
            "Multiple {name} headers are not allowed"
        )));
    }
    let raw = first
        .to_str()
        .map_err(|_| FedError::BadRequest(format!("Invalid UTF-8 in {name} header")))?;
    if raw.chars().any(char::is_control) {
        return Err(FedError::BadRequest(format!(
            "Control characters are not allowed in {name} header"
        )));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(format!(
            "Missing or empty {name} header"
        )));
    }
    Ok(trimmed)
}

fn parse_required_proxy_identity(headers: &HeaderMap) -> FedResult<(&str, &str)> {
    if headers.contains_key("x-chobits-actor") {
        return Err(FedError::BadRequest(
            "x-chobits-actor header is forbidden alongside reverse-proxy authentication".into(),
        ));
    }
    for conn_val in headers.get_all(header::CONNECTION) {
        if let Ok(raw_conn) = conn_val.to_str() {
            for token in raw_conn.split(',').map(str::trim) {
                if token.eq_ignore_ascii_case("x-auth-issuer")
                    || token.eq_ignore_ascii_case("x-auth-subject")
                    || token.eq_ignore_ascii_case("x-chobits-actor")
                {
                    return Err(FedError::BadRequest(
                        "Authentication headers must not appear in Connection hop-by-hop header"
                            .into(),
                    ));
                }
            }
        }
    }
    let has_issuer = headers.contains_key("x-auth-issuer");
    let has_subject = headers.contains_key("x-auth-subject");
    if !has_issuer && !has_subject {
        return Err(FedError::Unauthorized(
            "Missing valid authentication credentials".into(),
        ));
    }
    let issuer = parse_single_nonempty_auth_header(headers, "x-auth-issuer")?;
    let subject = parse_single_nonempty_auth_header(headers, "x-auth-subject")?;
    Ok((issuer, subject))
}

async fn verify_trusted_proxy_peer_middleware(
    State(trusted_proxies): State<Arc<Vec<TrustedProxyNet>>>,
    req: Request,
    next: Next,
) -> Response {
    let peer_addr = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| ci.0);
    let allowed = peer_addr
        .map(|addr| is_trusted_proxy_peer(&trusted_proxies, addr.ip()))
        .unwrap_or(false);
    if !allowed {
        tracing::warn!(
            peer = ?peer_addr,
            method = %req.method(),
            path = %req.uri().path(),
            "Rejected request on proxy HTTP listener from untrusted socket peer"
        );
        return FedError::Forbidden("Forbidden".into()).into_response();
    }
    next.run(req).await
}

async fn authenticate_proxy_headers(
    engine: &FederationEngine,
    headers: &HeaderMap,
) -> FedResult<Actor> {
    let (issuer, subject) = parse_required_proxy_identity(headers)?;
    let actor = engine
        .resolve_human_identity(issuer, subject)
        .await?
        .ok_or_else(|| {
            FedError::unauthorized_with_details(
                format!("External identity ({issuer}, {subject}) is not mapped to a local user"),
                json!({
                    "code": "unmapped_user",
                    "issuer": issuer,
                    "subject": subject,
                }),
            )
        })?;
    engine.ensure_account_active(&actor).await?;
    Ok(actor)
}

async fn authenticate_agent_headers(
    engine: &FederationEngine,
    method: &Method,
    path: &str,
    headers: &HeaderMap,
) -> FedResult<(Actor, AttemptTokenContext)> {
    if headers.contains_key("x-auth-issuer")
        || headers.contains_key("x-auth-subject")
        || headers.contains_key("x-chobits-actor")
    {
        return Err(FedError::Unauthorized(
            "x-auth-* headers are only accepted on the human proxy listener".into(),
        ));
    }
    let Some(token) = extract_bearer_token(headers) else {
        return Err(FedError::Unauthorized(
            "Missing valid agent bearer token".into(),
        ));
    };
    let (actor, attempt_ctx) = engine.authenticate_agent_token_context(token).await?;
    if !route_allowed_for_agent(method, path) {
        return Err(FedError::Forbidden(format!(
            "Agent token is not permitted to access {method} {path}"
        )));
    }
    Ok((actor, attempt_ctx))
}

async fn authenticate_proxy_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    let actor = match authenticate_proxy_headers(&engine, req.headers()).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    req.extensions_mut().insert(actor);
    next.run(req).await
}

async fn authenticate_agent_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let (actor, attempt_ctx) =
        match authenticate_agent_headers(&engine, &method, &path, req.headers()).await {
            Ok(pair) => pair,
            Err(err) => return err.into_response(),
        };
    req.extensions_mut().insert(attempt_ctx);
    req.extensions_mut().insert(actor);
    next.run(req).await
}

async fn authenticate_test_local_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    let method = req.method().clone();
    let path = req.uri().path().to_owned();
    let headers = req.headers();
    if headers.contains_key("x-chobits-actor")
        || headers.contains_key("x-auth-issuer")
        || headers.contains_key("x-auth-subject")
    {
        match authenticate_proxy_headers(&engine, headers).await {
            Ok(actor) => {
                req.extensions_mut().insert(actor);
            }
            Err(err) => return err.into_response(),
        }
    } else if extract_bearer_token(headers).is_some() {
        match authenticate_agent_headers(&engine, &method, &path, headers).await {
            Ok((actor, attempt_ctx)) => {
                req.extensions_mut().insert(attempt_ctx);
                req.extensions_mut().insert(actor);
            }
            Err(err) => return err.into_response(),
        }
    } else {
        return FedError::Unauthorized("Missing valid authentication credentials".into())
            .into_response();
    }
    next.run(req).await
}

async fn verify_worker_token_middleware(
    State(engine): State<FederationEngine>,
    req: Request,
    next: Next,
) -> Response {
    if let Err(err) = check_worker_auth(&engine, req.headers()) {
        return err.into_response();
    }
    next.run(req).await
}

fn check_worker_auth(engine: &FederationEngine, headers: &HeaderMap) -> FedResult<()> {
    let expected = engine
        .config
        .worker_token
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::Unauthorized("Worker token is not configured".into()))?;
    let token = extract_bearer_token(headers).unwrap_or("");
    if token.is_empty() || !constant_time_eq(token.as_bytes(), expected.as_bytes()) {
        return Err(FedError::Unauthorized("Invalid worker bearer token".into()));
    }
    Ok(())
}

/// Authenticate peer mTLS X.509-SVID BEFORE body extraction so unauthenticated callers cannot
/// push 16 MiB payloads into memory or trigger storage/hold-queue DoS.
async fn verify_peer_spiffe_layer(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    if !engine.config.require_spiffe_peers {
        if let Some(peer_id) = req.extensions().get::<PeerSpiffeId>().cloned()
            && let Some(site_id) = peer_id.0.site_id_in(&engine.config.spiffe_trust_domains)
        {
            req.extensions_mut().insert(VerifiedPeerInfo {
                site_id: site_id.to_owned(),
                spiffe_id: peer_id.0.as_str().to_owned(),
                trust_domain: peer_id.0.trust_domain().to_owned(),
            });
        }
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
        .get("x-chobits-peer-site")
        .and_then(|v| v.to_str().ok())
        && hdr_site != site_id
    {
        return FedError::Forbidden(format!(
            "Header x-chobits-peer-site ({hdr_site}) conflicts with verified SPIFFE site ({site_id})"
        ))
        .into_response();
    }
    req.extensions_mut().insert(VerifiedPeerInfo {
        site_id: site_id.to_owned(),
        spiffe_id: peer_id.0.as_str().to_owned(),
        trust_domain: peer_id.0.trust_domain().to_owned(),
    });
    next.run(req).await
}

fn effective_peer_info<'a>(
    engine: &FederationEngine,
    verified: Option<&'a VerifiedPeerInfo>,
    headers: &'a HeaderMap,
) -> FedResult<(Option<&'a str>, Option<&'a str>, Option<&'a str>)> {
    if engine.config.require_spiffe_peers {
        let info = verified
            .ok_or_else(|| FedError::Forbidden("Unverified SPIFFE peer".into()))?;
        Ok((
            Some(info.site_id.as_str()),
            Some(info.spiffe_id.as_str()),
            Some(info.trust_domain.as_str()),
        ))
    } else if let Some(info) = verified {
        Ok((
            Some(info.site_id.as_str()),
            Some(info.spiffe_id.as_str()),
            Some(info.trust_domain.as_str()),
        ))
    } else {
        let site = headers
            .get("x-chobits-peer-site")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let spiffe = headers
            .get("x-chobits-peer-spiffe-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let td = headers
            .get("x-chobits-peer-trust-domain")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        Ok((site, spiffe, td))
    }
}

async fn require_site_admin(engine: &FederationEngine, actor: &Actor) -> FedResult<()> {
    if !engine.is_site_admin_async(actor).await? {
        return Err(FedError::Forbidden(
            "Only site_admin may perform this operation".into(),
        ));
    }
    Ok(())
}

fn require_human(actor: &Actor) -> FedResult<()> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Only authenticated humans may access this endpoint".into(),
        ));
    }
    Ok(())
}

async fn require_gate_policy_access(engine: &FederationEngine, actor: &Actor) -> FedResult<()> {
    if !engine.can_access_gate_policy(actor).await? {
        return Err(FedError::Forbidden(
            "Only a resource owner, agent creator, worker owner, or site_admin may access gate policy".into(),
        ));
    }
    Ok(())
}

fn extract_idempotency_key(headers: &HeaderMap) -> FedResult<Option<String>> {
    let raw = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok());
    validate_idempotency_key_header(raw)
}

// ============================================================================
// Health, Site Card, Users & Discovery
// ============================================================================

async fn api_not_found() -> Response {
    FedError::NotFound("API endpoint not found".into()).into_response()
}

async fn health_info(State(engine): State<FederationEngine>) -> Response {
    if engine.is_shutting_down() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "status": "shutting_down",
                "site_id": engine.site_id(),
                "version": env!("CARGO_PKG_VERSION"),
            })),
        )
            .into_response();
    }
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "status": "ok",
            "site_id": engine.site_id(),
            "version": env!("CARGO_PKG_VERSION"),
        })),
    )
        .into_response()
}

async fn readiness_info(State(engine): State<FederationEngine>) -> Response {
    let report = engine.check_readiness().await;
    let code = if report.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    let mut checks = serde_json::Map::new();
    checks.insert("database".into(), json!(report.database));
    checks.insert("storage".into(), json!(report.storage));
    if let Some(workers) = report.workers {
        checks.insert("workers".into(), json!(workers));
    }
    (
        code,
        Json(json!({
            "ok": report.ready,
            "ready": report.ready,
            "status": report.status,
            "site_id": engine.site_id(),
            "version": env!("CARGO_PKG_VERSION"),
            "checks": checks,
        })),
    )
        .into_response()
}

fn build_revision() -> Option<String> {
    option_env!("CHOBITS_BUILD_REV")
        .or(option_env!("GIT_REV"))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("CHOBITS_BUILD_REV")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

async fn version_info() -> Json<Value> {
    let mut obj = serde_json::Map::new();
    obj.insert("service".into(), json!("chobits"));
    obj.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
    obj.insert("api_version".into(), json!("v1"));
    if let Some(rev) = build_revision() {
        obj.insert("revision".into(), json!(rev));
    }
    Json(Value::Object(obj))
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
        "peering_enabled": engine.config.spiffe_svid.is_some(),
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
    #[serde(default)]
    issuer: String,
    #[serde(default)]
    subject: String,
    local_name: String,
    display_name: String,
}

async fn map_human_user(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Json(body): Json<MapUserBody>,
) -> FedResult<Json<Value>> {
    let (hdr_issuer, hdr_subject) = parse_required_proxy_identity(&headers)?;
    let body_issuer = body.issuer.trim();
    let body_subject = body.subject.trim();
    if (!body_issuer.is_empty() && body_issuer != hdr_issuer)
        || (!body_subject.is_empty() && body_subject != hdr_subject)
    {
        return Err(FedError::BadRequest(
            "Request body issuer/subject conflicts with verified x-auth-* headers".into(),
        ));
    }
    let issuer = hdr_issuer.to_owned();
    let subject = hdr_subject.to_owned();

    let actor = engine
        .ensure_human_user(&issuer, &subject, &body.local_name, &body.display_name)
        .await?;
    Ok(Json(json!({
        "user_id": actor.user_id,
        "address": actor.address,
        "is_human": actor.is_human,
    })))
}

async fn archive_human_user(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.archive_human_user(&actor, &address).await?))
}

async fn unarchive_human_user(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.unarchive_human_user(&actor, &address).await?))
}

async fn delete_human_user(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine.delete_human_user_explicit(&actor, &address).await?,
    ))
}

#[derive(Deserialize)]
struct DiscoverQuery {
    q: Option<String>,
}

async fn discover(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<DiscoverQuery>,
) -> FedResult<Json<Value>> {
    // §2.1 & §3.2: agent_token / non-human callers strictly read local cache only,
    // and never receive existing Conversation instances from other threads.
    let (sites, mut resources) = if !actor.is_human {
        engine.discover_all_cached(query.q.as_deref()).await?
    } else {
        engine.discover_all(query.q.as_deref()).await?
    };
    if !actor.is_human {
        resources.retain(|r| r.kind != crate::federation::types::CorrespondentKind::Conversation);
    }
    Ok(Json(json!({ "sites": sites, "resources": resources })))
}

async fn list_directory_sites(
    State(engine): State<FederationEngine>,
    Extension(_actor): Extension<Actor>,
    Query(query): Query<DiscoverQuery>,
) -> FedResult<Json<Value>> {
    let sites = engine
        .discover_sites_for_actor(query.q.as_deref(), true)
        .await?;
    Ok(Json(serde_json::to_value(sites).map_err(anyhow::Error::from)?))
}

async fn peer_health(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(site_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_site_admin(&engine, &actor).await?;
    let conn = engine.check_site_health(&site_id).await;
    Ok(Json(
        serde_json::to_value(conn).unwrap_or_else(|e| json!({ "error": e.to_string() })),
    ))
}

async fn publish_resource(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<PublishResourceRequest>,
) -> FedResult<Json<Value>> {
    require_site_admin(&engine, &actor).await?;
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
    Ok(Json(
        serde_json::to_value(resource).map_err(anyhow::Error::from)?,
    ))
}

async fn list_directory(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_site_admin(&engine, &actor).await?;
    let resources = engine.discover_for_actor(None, true).await?;
    Ok(Json(
        serde_json::to_value(resources).map_err(anyhow::Error::from)?,
    ))
}

async fn upsert_directory(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpsertDirectoryResource>,
) -> FedResult<Json<Value>> {
    require_site_admin(&engine, &actor).await?;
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
    Extension(actor): Extension<Actor>,
    body: Option<Json<SyncDirBody>>,
) -> FedResult<Json<Value>> {
    require_site_admin(&engine, &actor).await?;
    let url = body.and_then(|b| b.0.url);
    let synced = engine.sync_shared_directory(url.as_deref()).await?;
    Ok(Json(json!({ "synced": synced })))
}

// ============================================================================
// Blobs, Mail & Mail Gate
// ============================================================================

#[derive(Deserialize)]
struct BlobUploadQuery {
    #[serde(default)]
    name: Option<String>,
}

async fn upload_blob(
    State(engine): State<FederationEngine>,
    Extension(_actor): Extension<Actor>,
    attempt_ctx: Option<Extension<AttemptTokenContext>>,
    headers: HeaderMap,
    Query(query): Query<BlobUploadQuery>,
    body: Body,
) -> FedResult<(StatusCode, Json<Value>)> {
    if let Some(Extension(ctx)) = attempt_ctx
        && ctx.read_only
    {
        return Err(FedError::Forbidden(
            "Blob uploads are disabled for read-only turns".into(),
        ));
    }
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

async fn agent_upload_blob(
    state: State<FederationEngine>,
    actor: Extension<Actor>,
    Extension(attempt_ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    query: Query<BlobUploadQuery>,
    body: Body,
) -> FedResult<(StatusCode, Json<Value>)> {
    upload_blob(state, actor, Some(Extension(attempt_ctx)), headers, query, body).await
}

async fn stream_blob_response(
    engine: &FederationEngine,
    sha256: &str,
) -> FedResult<Response> {
    let Some((media_type, size_bytes, stream)) = engine.open_blob_stream(sha256).await? else {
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
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("private, max-age=31536000, immutable"),
    );
    if media_type
        .trim()
        .to_ascii_lowercase()
        .starts_with("image/svg+xml")
    {
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            header::HeaderValue::from_static("sandbox"),
        );
    }
    Ok(resp)
}

async fn download_blob(
    State(engine): State<FederationEngine>,
    Extension(_actor): Extension<Actor>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    stream_blob_response(&engine, &sha256).await
}

async fn peer_download_blob(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let Some(ps) = peer_site else {
        return Err(FedError::Forbidden(
            "Peer site identity is required to fetch peer blobs".into(),
        ));
    };
    let authorized =
        is_blob_authorized_for_peer(engine.db.pool(), engine.site_id(), ps, &sha256).await?;
    if !authorized {
        return Err(FedError::NotFound(format!(
            "Blob '{sha256}' not found for peer '{ps}'"
        )));
    }
    stream_blob_response(&engine, &sha256).await
}

async fn submit_message(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    attempt_ctx: Option<Extension<AttemptTokenContext>>,
    headers: HeaderMap,
    Json(mut req): Json<SubmitMessageRequest>,
) -> FedResult<(StatusCode, Json<Value>)> {
    if let Some(Extension(ctx)) = attempt_ctx
        && ctx.read_only
    {
        return Err(FedError::Forbidden(
            "Outbound messages are disabled for read-only turns".into(),
        ));
    }
    if !actor.is_human {
        if req.kind == MessageKind::Result {
            return Err(FedError::BadRequest(
                "Agents cannot manually send 'result' envelopes".into(),
            ));
        }
        if !extract_chobits_file_refs(&req.payload.text).is_empty() {
            return Err(FedError::BadRequest(
                "Upload workspace files via POST /fed/v1/blobs and use chobits-blob:// URIs instead of chobits-file://".into(),
            ));
        }
    }
    let hdr_key = extract_idempotency_key(&headers)?;
    match (hdr_key, req.idempotency_key.as_deref()) {
        (Some(hk), Some(bk)) if hk != bk.trim() => {
            return Err(FedError::BadRequest(
                "Idempotency-Key header conflicts with body idempotency_key".into(),
            ));
        }
        (Some(hk), None) => {
            req.idempotency_key = Some(hk);
        }
        _ => {}
    }
    let resp = engine.submit_message(&actor, req).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?),
    ))
}

async fn agent_submit_message(
    state: State<FederationEngine>,
    actor: Extension<Actor>,
    Extension(attempt_ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    body: Json<SubmitMessageRequest>,
) -> FedResult<(StatusCode, Json<Value>)> {
    submit_message(state, actor, Some(Extension(attempt_ctx)), headers, body).await
}

async fn get_message_status(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(message_id): Path<String>,
) -> FedResult<Json<Value>> {
    let resp = engine.get_message_status(&actor, &message_id).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn edit_request(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(request_id): Path<Uuid>,
    Json(body): Json<EditPendingRequestBody>,
) -> FedResult<Json<Value>> {
    let resp = engine.edit_pending_request(&actor, request_id, body).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn withdraw_request(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(request_id): Path<Uuid>,
) -> FedResult<Json<Value>> {
    let resp = engine.withdraw_pending_request(&actor, request_id).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn remote_control(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<RemoteControlBody>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let resp = engine.request_remote_control(&actor, body).await?;
    Ok((StatusCode::ACCEPTED, Json(resp)))
}

#[derive(Deserialize)]
struct PauseBody {
    #[serde(default)]
    reason: String,
}

async fn pause_sender(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
    body: Option<Json<PauseBody>>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let sender = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let reason = body.map(|b| b.0.reason).unwrap_or_default();
    engine
        .set_sender_paused(&actor, &sender, true, &reason)
        .await?;
    Ok(Json(json!({ "sender": sender, "paused": true })))
}

async fn resume_sender(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let sender = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    engine
        .set_sender_paused(&actor, &sender, false, "")
        .await?;
    Ok(Json(json!({ "sender": sender, "paused": false })))
}

#[derive(Deserialize)]
struct ListHoldsQuery {
    status: Option<String>,
}

async fn list_holds(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<ListHoldsQuery>,
) -> FedResult<Json<Vec<HoldRecord>>> {
    let holds = engine.list_holds(&actor, query.status.as_deref()).await?;
    Ok(Json(holds))
}

#[derive(Deserialize)]
struct CreateHoldBody {
    #[serde(default)]
    request_id: Option<Uuid>,
    #[serde(default)]
    delivery_seq: Option<i64>,
    #[serde(default)]
    reason: String,
}

async fn create_hold(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<CreateHoldBody>,
) -> FedResult<Json<HoldRecord>> {
    let hold = engine
        .place_manual_hold(&actor, body.request_id, body.delivery_seq, &body.reason)
        .await?;
    Ok(Json(hold))
}

async fn decide_hold(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(hold_id): Path<Uuid>,
    Json(body): Json<HoldDecisionRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.decide_hold(&actor, hold_id, body).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct InboundPolicyBody {
    target: Address,
    hold_inbound: bool,
}

async fn set_inbound_policy(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<InboundPolicyBody>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    engine
        .set_inbound_hold_policy(&actor, &body.target, body.hold_inbound)
        .await?;
    Ok(Json(json!({
        "target": body.target,
        "hold_inbound": body.hold_inbound
    })))
}

// ============================================================================
// Peer Federation Inbound Routes (§9.1)
// ============================================================================

async fn peer_inbox(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let receipt = engine.receive_peer_envelope_raw(peer_site, &body).await?;
    Ok(Json(
        serde_json::to_value(receipt).map_err(anyhow::Error::from)?,
    ))
}

async fn peer_control(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let resp = engine.handle_peer_control_raw(peer_site, &body).await?;
    Ok(Json(resp))
}

async fn peer_receipt(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<StatusCode> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    engine.receive_peer_receipt_raw(peer_site, &body).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn peer_pair_receive(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, peer_spiffe, peer_trust_domain) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let rec = engine
        .receive_peer_pair_request_raw(&body, peer_site, peer_spiffe, peer_trust_domain)
        .await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

async fn peer_pair_ack(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, peer_trust_domain) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    engine
        .apply_peer_pair_ack_raw(&body, peer_site, peer_trust_domain)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct PeerSpawnBody {
    actor: Address,
    req: SpawnAgentReq,
}

async fn peer_spawn_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Json(body): Json<Value>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let idem_key = extract_idempotency_key(&headers)?;
    let (actor_addr, req) = if body.get("req").is_some() {
        let parsed: PeerSpawnBody = serde_json::from_value(body)
            .map_err(|e| FedError::BadRequest(format!("Invalid peer spawn body: {e}")))?;
        (parsed.actor, parsed.req)
    } else {
        let hdr_actor = headers
            .get("x-chobits-forwarded-actor")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                FedError::BadRequest("Missing forwarded actor in peer agent spawn request".into())
            })?;
        let actor_addr = Address::from_str(hdr_actor.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid forwarded actor: {e}")))?;
        let req: SpawnAgentReq = serde_json::from_value(body)
            .map_err(|e| FedError::BadRequest(format!("Invalid spawn payload: {e}")))?;
        (actor_addr, req)
    };
    let identity = engine
        .peer_spawn_agent(peer_site, &actor_addr, req, idem_key.as_deref())
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(identity).map_err(anyhow::Error::from)?),
    ))
}

fn parse_forwarded_peer_actor_and_payload(
    peer_site: Option<&str>,
    headers: &HeaderMap,
    raw_body: &[u8],
) -> FedResult<(Actor, Value)> {
    let trimmed = std::str::from_utf8(raw_body)
        .map_err(|_| FedError::BadRequest("Request body must be valid UTF-8 JSON".into()))?
        .trim();
    let (actor_addr, payload) = if !trimmed.is_empty() {
        if let Ok(wrapped) = serde_json::from_str::<PeerAgentProxyReq>(trimmed) {
            (wrapped.actor, wrapped.payload)
        } else {
            let hdr_actor = headers
                .get("x-chobits-forwarded-actor")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    FedError::BadRequest("Missing forwarded actor for peer agent proxy".into())
                })?;
            let actor = Address::from_str(hdr_actor.trim())
                .map_err(|e| FedError::BadRequest(format!("Invalid forwarded actor: {e}")))?;
            let val: Value = serde_json::from_str(trimmed)
                .map_err(|e| FedError::BadRequest(format!("Invalid JSON payload: {e}")))?;
            (actor, val)
        }
    } else {
        let hdr_actor = headers
            .get("x-chobits-forwarded-actor")
            .and_then(|v| v.to_str().ok())
            .ok_or_else(|| {
                FedError::BadRequest("Missing forwarded actor for peer agent proxy".into())
            })?;
        let actor = Address::from_str(hdr_actor.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid forwarded actor: {e}")))?;
        (actor, json!({}))
    };

    if let Some(ps) = peer_site
        && ps != actor_addr.site
    {
        return Err(FedError::Forbidden(format!(
            "Verified SPIFFE peer '{ps}' cannot act for remote actor '{}'",
            actor_addr
        )));
    }
    if !actor_addr.is_account() {
        return Err(FedError::BadRequest(
            "Forwarded peer actor must be a valid Human Account".into(),
        ));
    }
    let actor = Actor {
        user_id: actor_addr.id_uuid(),
        address: actor_addr,
        is_human: true,
    };
    Ok((actor, payload))
}

async fn peer_update_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Path(address): Path<String>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let (actor, payload) = parse_forwarded_peer_actor_and_payload(peer_site, &headers, &body)?;
    let req: UpdateAgentReq = serde_json::from_value(payload)
        .map_err(|e| FedError::BadRequest(format!("Invalid UpdateAgentReq payload: {e}")))?;
    let workers = engine.worker_supervisor_snapshot().await;
    let identity = engine
        .update_studio_agent(&actor, &address, req, workers.as_ref())
        .await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn peer_archive_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Path(address): Path<String>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let (actor, _) = parse_forwarded_peer_actor_and_payload(peer_site, &headers, &body)?;
    let identity = engine.archive_studio_agent(&actor, &address).await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn peer_unarchive_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Path(address): Path<String>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let (actor, _) = parse_forwarded_peer_actor_and_payload(peer_site, &headers, &body)?;
    let identity = engine.unarchive_studio_agent(&actor, &address).await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn peer_delete_agent(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    Path(address): Path<String>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let (actor, _) = parse_forwarded_peer_actor_and_payload(peer_site, &headers, &body)?;
    let resp = engine.delete_studio_agent(&actor, &address).await?;
    Ok(Json(resp))
}

async fn peer_worker_accounts_sync(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    verified: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let (peer_site, _, _) =
        effective_peer_info(&engine, verified.as_ref().map(|v| &v.0), &headers)?;
    let resp = engine.receive_peer_slot_sync_raw(peer_site, &body).await?;
    Ok(Json(resp))
}

// ============================================================================
// Worker & Turns (§9.2)
// ============================================================================

async fn worker_claim(
    State(engine): State<FederationEngine>,
    Json(req): Json<ClaimTurnRequest>,
) -> FedResult<Response> {
    match engine.claim_turn_wait(req).await? {
        Some(turn) => Ok((StatusCode::OK, Json(turn)).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn worker_checkpoint(
    State(engine): State<FederationEngine>,
    Path(attempt_id): Path<Uuid>,
    Json(req): Json<CheckpointRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.checkpoint(attempt_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_accounts_poll(
    State(engine): State<FederationEngine>,
    Json(req): Json<WorkerAccountPollRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_poll_account_commands(req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_login_snapshot(
    State(engine): State<FederationEngine>,
    Path(login_id): Path<String>,
    Json(req): Json<WorkerLoginSnapshotRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_post_login_snapshot(&login_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_login_complete(
    State(engine): State<FederationEngine>,
    Path(login_id): Path<String>,
    Json(req): Json<WorkerLoginCompleteRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_complete_login_session(&login_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn worker_logout_ack(
    State(engine): State<FederationEngine>,
    Path(slot_id): Path<String>,
    Json(req): Json<WorkerLogoutAckRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_ack_logout(&slot_id, req).await?;
    Ok(Json(resp))
}

async fn worker_accounts_balance(
    State(engine): State<FederationEngine>,
    Json(req): Json<WorkerBalanceBatchRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_report_balances(req).await?;
    Ok(Json(resp))
}

async fn worker_report_models(
    State(engine): State<FederationEngine>,
    Json(req): Json<crate::federation::account_pool::WorkerModelsReportRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.worker_report_models(req).await?;
    Ok(Json(resp))
}

// ============================================================================
// Studio Worker Accounts, Ephemeral CLI-Login & Teams
// ============================================================================

async fn list_studio_worker_accounts(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let slots = engine.list_worker_account_slots(&actor).await?;
    Ok(Json(serde_json::to_value(slots).map_err(anyhow::Error::from)?))
}

async fn update_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
    Json(req): Json<UpdateWorkerAccountReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let slot = engine
        .update_worker_account_slot(&actor, &slot_id, req)
        .await?;
    Ok(Json(serde_json::to_value(slot).map_err(anyhow::Error::from)?))
}

async fn logout_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let slot = engine.logout_worker_account_slot(&actor, &slot_id).await?;
    Ok(Json(serde_json::to_value(slot).map_err(anyhow::Error::from)?))
}

async fn probe_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.probe_worker_account_slot(&actor, &slot_id).await?;
    Ok(Json(resp))
}

async fn borrow_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
    body: Option<Json<BorrowWorkerAccountReq>>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let req = body.map(|b| b.0).unwrap_or_default();
    let resp = engine
        .request_borrow_worker_account_slot(&actor, &slot_id, req)
        .await?;
    Ok(Json(resp))
}

async fn start_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<StartLoginSessionReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    require_human(&actor)?;
    let session = engine.start_worker_login_session(&actor, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(session).map_err(anyhow::Error::from)?),
    ))
}

async fn get_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let session = engine.get_worker_login_session(&actor, &login_id).await?;
    Ok(Json(
        serde_json::to_value(session).map_err(anyhow::Error::from)?,
    ))
}

async fn submit_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
    Json(req): Json<SubmitLoginSessionReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let session = engine
        .submit_worker_login_session(&actor, &login_id, req)
        .await?;
    Ok(Json(
        serde_json::to_value(session).map_err(anyhow::Error::from)?,
    ))
}

async fn cancel_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let session = engine
        .cancel_worker_login_session(&actor, &login_id)
        .await?;
    Ok(Json(
        serde_json::to_value(session).map_err(anyhow::Error::from)?,
    ))
}

async fn list_studio_teams(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let teams = engine.list_studio_teams(&actor).await?;
    Ok(Json(serde_json::to_value(teams).map_err(anyhow::Error::from)?))
}

async fn create_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateTeamReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    require_human(&actor)?;
    let team = engine.create_studio_team(&actor, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(team).map_err(anyhow::Error::from)?),
    ))
}

async fn update_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
    Json(req): Json<UpdateTeamReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let team = engine.update_studio_team(&actor, &team_id, req).await?;
    Ok(Json(serde_json::to_value(team).map_err(anyhow::Error::from)?))
}

async fn delete_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.delete_studio_team(&actor, &team_id).await?;
    Ok(Json(resp))
}

async fn upsert_studio_team_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
    Json(req): Json<UpsertTeamMemberReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let team = engine
        .upsert_studio_team_member(&actor, &team_id, req)
        .await?;
    Ok(Json(serde_json::to_value(team).map_err(anyhow::Error::from)?))
}

async fn remove_studio_team_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((team_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let team = engine
        .remove_studio_team_member(&actor, &team_id, &addr)
        .await?;
    Ok(Json(serde_json::to_value(team).map_err(anyhow::Error::from)?))
}

async fn reconcile_turn(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<Uuid>,
    Json(req): Json<ReconcileTurnRequest>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.reconcile_turn(&actor, turn_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn steer_turn(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<Uuid>,
    Json(req): Json<SteerTurnRequest>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.steer_turn(&actor, turn_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn cancel_turn(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<Uuid>,
    body: Option<Json<CancelTurnRequest>>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let req = body
        .map(|b| b.0)
        .unwrap_or(CancelTurnRequest { reason: None });
    let resp = engine.cancel_turn(&actor, turn_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct TurnFramesQuery {
    #[serde(default)]
    attempt_id: Option<Uuid>,
    #[serde(default)]
    after_seq: u64,
}

async fn get_turn_frames(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<Uuid>,
    Query(query): Query<TurnFramesQuery>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine
        .get_turn_frames(&actor, turn_id, query.attempt_id, query.after_seq)
        .await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn get_turn_activities(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<Uuid>,
    Query(query): Query<TurnFramesQuery>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    engine
        .get_turn_activities(&actor, turn_id, query.attempt_id, query.after_seq)
        .await
        .map(Json)
}

async fn list_local_workers(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    if !engine.is_any_worker_owner(&actor).await? {
        return Err(FedError::Forbidden(
            "Only site_admin or a configured worker_owner may inspect local worker processes"
                .into(),
        ));
    }
    if let Some(snap) = engine.worker_supervisor_snapshot().await {
        Ok(Json(serde_json::to_value(snap).map_err(anyhow::Error::from)?))
    } else {
        Ok(Json(json!({
            "managed": false,
            "workspaces_dir": studio_workspaces_root(&engine).display().to_string(),
            "workers": [],
        })))
    }
}

// ============================================================================
// Conversation Mailbox & Turns
// ============================================================================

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
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
    Query(query): Query<MailboxQuery>,
) -> FedResult<Json<Value>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let entries = engine
        .fetch_mailbox(&actor, &addr, query.after_cursor, query.limit)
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

async fn agent_get_mailbox(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<MailboxQuery>,
) -> FedResult<Json<Value>> {
    let entries = engine
        .fetch_mailbox(&actor, &actor.address, query.after_cursor, query.limit)
        .await?;
    let cursor = entries
        .last()
        .map(|e| e.seq)
        .unwrap_or(query.after_cursor);
    Ok(Json(json!({
        "address": actor.address,
        "cursor": cursor,
        "entries": entries,
    })))
}

async fn list_conversation_turns(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(address): Path<String>,
) -> FedResult<Json<Value>> {
    let addr = Address::from_str(&address)
        .map_err(|e| FedError::BadRequest(format!("Invalid address: {e}")))?;
    let turns = engine.list_conversation_turns(&actor, &addr).await?;
    Ok(Json(json!({
        "address": addr,
        "turns": turns,
    })))
}

// ============================================================================
// Chobits Studio SPA, Workspaces, Resource Shares & Peer Pairing Endpoints
// ============================================================================

fn studio_workspaces_root(engine: &FederationEngine) -> std::path::PathBuf {
    engine.config.effective_workspaces_dir()
}

async fn studio_bootstrap(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    // Replay from before the first read to cover updates racing the snapshot.
    let current_seq = engine.current_studio_event_seq();
    let workers = engine.worker_supervisor_snapshot().await;
    let payload = engine.studio_bootstrap(&actor, workers.as_ref()).await?;
    let mut value = serde_json::to_value(payload).map_err(anyhow::Error::from)?;
    value["bootId"] = json!(engine.boot_id);
    value["currentSeq"] = json!(current_seq);
    Ok(Json(value))
}

#[derive(Deserialize)]
struct StudioEventsQuery {
    after: Option<String>,
}

struct HumanPresenceGuard {
    engine: FederationEngine,
    addr: String,
}

impl Drop for HumanPresenceGuard {
    fn drop(&mut self) {
        if self.engine.record_human_sse_disconnect(&self.addr) {
            let engine = self.engine.clone();
            let addr = std::mem::take(&mut self.addr);
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    engine.touch_human_last_seen(&addr).await;
                    engine.broadcast_presence(&addr, "offline");
                });
            }
        }
    }
}

async fn studio_events_sse(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Query(query): Query<StudioEventsQuery>,
) -> FedResult<impl IntoResponse> {
    require_human(&actor)?;
    let viewer_canonical = actor.address.as_canonical();
    let mut presence_rx = engine.subscribe_presence_events();
    let went_online = engine.record_human_sse_connect(&viewer_canonical);
    engine.touch_human_last_seen(&viewer_canonical).await;
    if went_online {
        engine.broadcast_presence(&viewer_canonical, "online");
    }
    let presence_guard = HumanPresenceGuard {
        engine: engine.clone(),
        addr: viewer_canonical.clone(),
    };
    // Native EventSource reconnects keep the original URL. Its header is newer.
    let cursor = headers
        .get("last-event-id")
        .map(|header| header.to_str().unwrap_or_default())
        .or(query.after.as_deref());
    let mut subscription = StudioSubscription::open(&engine, cursor);
    let boot = engine.boot_id;
    let mut hello = json!({ "bootId": boot, "currentSeq": subscription.head });
    let mut first = Event::default().event("hello");
    match subscription.resume {
        Resume::Fresh => {
            hello["resume"] = json!("fresh");
            first = first.id(format!("{boot}:{}", subscription.head));
        }
        Resume::Replay(seq) => {
            hello["resume"] = json!("replayed");
            hello["replayFromSeq"] = json!(seq);
            // A disconnect during replay must resume from the last delivered event.
            first = first.id(format!("{boot}:{seq}"));
        }
        Resume::Resync(_) => {
            hello["resume"] = json!("resync");
            // Advance the browser cursor only when resync_required arrives.
        }
    }
    let (tx, stream_rx) = mpsc::channel::<Result<Event, Infallible>>(1);
    let _ = tx.send(Ok(first.data(hello.to_string()))).await;

    tokio::spawn(async move {
        let _presence_guard = presence_guard;
        loop {
            // Wait for a writable slot before authorizing the next event. A slow
            // connection must not accumulate an already-authorized backlog.
            let Ok(permit) = tx.reserve().await else {
                break;
            };
            let event = tokio::select! {
                _ = tx.closed() => break,
                pres = presence_rx.recv() => {
                    match pres {
                        Ok((addr, status)) => {
                            if addr == viewer_canonical || !engine.is_viewer_active(&actor).await {
                                continue;
                            }
                            let payload = json!({
                                "kind": "presence_updated",
                                "payload": { "address": addr, "status": status }
                            });
                            Event::default()
                                .event("presence_updated")
                                .data(payload.to_string())
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                delivery = subscription.next(&engine) => {
                    match delivery {
                        None => break,
                        Some(Delivery::Resync(reason)) => {
                            if !engine.is_viewer_active(&actor).await {
                                break;
                            }
                            let head = subscription.head;
                            let payload = json!({ "bootId": boot, "currentSeq": head, "reason": reason });
                            Event::default()
                                .event("resync_required")
                                .id(format!("{boot}:{head}"))
                                .data(payload.to_string())
                        }
                        Some(Delivery::Event(ev)) => {
                            // Replay and live events must pass the same current ACL and redaction.
                            match engine.studio_event_access(&actor, &ev).await {
                                Ok(true) => {}
                                Ok(false) => continue,
                                Err(_) => break,
                            }
                            let Ok(ev) = engine.redact_studio_event_for_viewer(&actor, ev).await else {
                                break;
                            };
                            let Ok(data) = serde_json::to_string(&ev) else {
                                break;
                            };
                            Event::default()
                                .event(&ev.kind)
                                .id(format!("{boot}:{}", ev.seq))
                                .data(data)
                        }
                    }
                }
            };
            permit.send(Ok(event));
        }
    });

    let sse = Sse::new(ReceiverStream::new(stream_rx)).keep_alive(KeepAlive::default());
    let mut resp = sse.into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-cache"),
    );
    resp.headers_mut().insert(
        header::HeaderName::from_static("x-accel-buffering"),
        header::HeaderValue::from_static("no"),
    );
    Ok(resp)
}

async fn update_my_preferences(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpdatePreferencesReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let prefs = engine.update_user_preferences(&actor, req).await?;
    Ok(Json(serde_json::to_value(prefs).map_err(anyhow::Error::from)?))
}

async fn list_studio_projects(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let projects = engine.list_visible_projects(&actor).await?;
    Ok(Json(
        serde_json::to_value(projects).map_err(anyhow::Error::from)?,
    ))
}

async fn get_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    let project = engine.get_studio_project(&actor, &project_id).await?;
    Ok(Json(
        serde_json::to_value(project).map_err(anyhow::Error::from)?,
    ))
}

async fn create_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateProjectReq>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpdateProjectReq>,
) -> FedResult<Json<Value>> {
    let project = engine
        .update_studio_project(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn delete_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<StatusCode> {
    engine.delete_studio_project(&actor, &project_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct MemberPermissionBody {
    permission: String,
}

async fn list_studio_project_members(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    let members = engine
        .list_studio_project_members(&actor, &project_id)
        .await?;
    Ok(Json(
        serde_json::to_value(members).map_err(anyhow::Error::from)?,
    ))
}

async fn add_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertMemberReq>,
) -> FedResult<Json<Value>> {
    let project = engine
        .add_studio_project_member(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn update_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, addr)): Path<(String, String)>,
    Json(body): Json<MemberPermissionBody>,
) -> FedResult<Json<Value>> {
    let project = engine
        .update_studio_project_member(&actor, &project_id, &addr, &body.permission)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn remove_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let project = engine
        .remove_studio_project_member(&actor, &project_id, &addr)
        .await?;
    Ok(Json(serde_json::to_value(project).map_err(anyhow::Error::from)?))
}

async fn list_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    let pages = engine.list_project_wiki(&actor, &project_id).await?;
    Ok(Json(
        serde_json::to_value(pages).map_err(anyhow::Error::from)?,
    ))
}

async fn get_project_wiki_page(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, slug)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let page = engine
        .get_project_wiki_page(&actor, &project_id, &slug)
        .await?;
    Ok(Json(serde_json::to_value(page).map_err(anyhow::Error::from)?))
}

async fn create_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    let page = engine
        .upsert_project_wiki_page(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(page).map_err(anyhow::Error::from)?))
}

async fn upsert_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, slug)): Path<(String, String)>,
    Json(mut req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    req.slug = Some(slug);
    let page = engine
        .upsert_project_wiki_page(&actor, &project_id, req)
        .await?;
    Ok(Json(serde_json::to_value(page).map_err(anyhow::Error::from)?))
}

async fn delete_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, slug)): Path<(String, String)>,
) -> FedResult<StatusCode> {
    engine
        .delete_project_wiki_page(&actor, &project_id, &slug)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_global_wikis(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let wikis = engine.list_global_wikis(&actor).await?;
    Ok(Json(serde_json::to_value(wikis).map_err(anyhow::Error::from)?))
}

async fn list_studio_threads(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let threads = engine.list_visible_threads(&actor).await?;
    Ok(Json(serde_json::to_value(threads).map_err(anyhow::Error::from)?))
}

async fn create_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateThreadReq>,
) -> FedResult<Json<Value>> {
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

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetThreadQuery {
    #[serde(default, alias = "include_folded")]
    include_folded: bool,
}

fn is_valid_http_host_header(raw: &str) -> bool {
    let host = raw.trim();
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    if host.starts_with('[') {
        let Some(end) = host.find(']') else {
            return false;
        };
        let inner = &host[1..end];
        if inner.is_empty() || inner.parse::<std::net::Ipv6Addr>().is_err() {
            return false;
        }
        let rest = &host[end + 1..];
        if rest.is_empty() {
            return true;
        }
        return rest
            .strip_prefix(':')
            .is_some_and(|p| !p.is_empty() && p.parse::<u16>().is_ok_and(|n| n > 0));
    }
    let (name, port_opt) = match host.split_once(':') {
        Some((n, p)) => (n, Some(p)),
        None => (host, None),
    };
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
    {
        return false;
    }
    match port_opt {
        Some(p) => !p.is_empty() && p.parse::<u16>().is_ok_and(|n| n > 0),
        None => true,
    }
}

pub(crate) fn derive_agent_base_url(engine: &FederationEngine, headers: &HeaderMap) -> String {
    let endpoint = engine.config.endpoint.trim().trim_end_matches('/');
    let scheme = if endpoint.starts_with("https://") {
        "https"
    } else {
        "http"
    };
    if let Some(host) = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|h| is_valid_http_host_header(h))
    {
        return format!("{scheme}://{host}");
    }
    endpoint.to_owned()
}

async fn get_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Query(query): Query<GetThreadQuery>,
) -> FedResult<Json<Value>> {
    let mut thread = engine.get_studio_thread(&actor, &thread_id).await?;
    if !actor.is_human {
        let base = derive_agent_base_url(&engine, &headers);
        prepare_thread_for_agent(&mut thread, &base, query.include_folded);
    }
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn update_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateThreadReq>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .update_studio_thread(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn pin_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .set_studio_thread_pinned(&actor, &thread_id, true)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn unpin_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .set_studio_thread_pinned(&actor, &thread_id, false)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn create_studio_post(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    Json(req): Json<SubmitPostReq>,
) -> FedResult<Json<Value>> {
    let idem_key = extract_idempotency_key(&headers)?;
    let thread = engine
        .submit_studio_post_with_idempotency(&actor, &thread_id, req, idem_key.as_deref())
        .await?;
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
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<SetSummaryAgentReq>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .set_studio_summary_agent(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn refresh_thread_summary(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let thread = engine.refresh_studio_summary(&actor, &thread_id).await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn update_thread_summary(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateSummaryReq>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .update_studio_summary_manual(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn create_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<CreateFuseDraftReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let draft = engine
        .create_thread_fuse_draft(&actor, &thread_id, req)
        .await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?),
    ))
}

async fn update_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<UpdateFuseDraftReq>,
) -> FedResult<Json<Value>> {
    let draft = engine
        .update_thread_fuse_draft(&actor, &thread_id, &draft_id, req)
        .await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn revise_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<ReviseFuseDraftReq>,
) -> FedResult<Json<Value>> {
    let draft = engine
        .revise_thread_fuse_draft(&actor, &thread_id, &draft_id, req)
        .await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn commit_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<CommitFuseDraftReq>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .commit_thread_fuse_draft(&actor, &thread_id, &draft_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn discard_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let draft = engine
        .discard_thread_fuse_draft(&actor, &thread_id, &draft_id)
        .await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn upsert_thread_participant(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, addr)): Path<(String, String)>,
    Json(mut req): Json<UpdateParticipantReq>,
) -> FedResult<Json<Value>> {
    req.address = addr;
    let thread = engine
        .update_studio_participant(&actor, &thread_id, req)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn remove_thread_participant(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let thread = engine
        .remove_studio_participant(&actor, &thread_id, &addr)
        .await?;
    Ok(Json(serde_json::to_value(thread).map_err(anyhow::Error::from)?))
}

async fn list_studio_workers(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let workers = engine.worker_supervisor_snapshot().await;
    let items = engine.list_studio_worker_resources(workers.as_ref()).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

async fn agent_list_workers(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    if actor.is_human {
        return Err(FedError::Forbidden(
            "Agent endpoint requires an agent attempt token".into(),
        ));
    }
    let workers = engine.worker_supervisor_snapshot().await;
    let items = engine.list_studio_worker_resources(workers.as_ref()).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

async fn agent_create_spawn_request(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Extension(attempt_ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    Json(req): Json<CreateAgentSpawnReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let idem_key = extract_idempotency_key(&headers)?;
    let workers = engine.worker_supervisor_snapshot().await;
    let sr = engine
        .create_agent_spawn_request(&actor, &attempt_ctx, req, workers.as_ref(), idem_key.as_deref())
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::to_value(sr).map_err(anyhow::Error::from)?),
    ))
}

async fn agent_list_spawn_requests(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let items = engine.list_agent_spawn_requests_for_agent(&actor).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

async fn agent_get_spawn_request(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(request_id): Path<String>,
) -> FedResult<Json<Value>> {
    let item = engine
        .get_agent_spawn_request_for_agent(&actor, &request_id)
        .await?;
    Ok(Json(serde_json::to_value(item).map_err(anyhow::Error::from)?))
}

async fn list_studio_spawn_requests(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let items = engine.list_studio_spawn_requests(&actor).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

async fn decide_studio_spawn_request(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(request_id): Path<String>,
    Json(req): Json<DecideSpawnRequestReq>,
) -> FedResult<Json<Value>> {
    let workers = engine.worker_supervisor_snapshot().await;
    let res = engine
        .decide_studio_spawn_request(&actor, &request_id, req, workers.as_ref())
        .await?;
    Ok(Json(res))
}

async fn spawn_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Json(req): Json<SpawnAgentReq>,
) -> FedResult<Json<Value>> {
    let idem_key = extract_idempotency_key(&headers)?;
    let workers = engine.worker_supervisor_snapshot().await;
    let identity = engine
        .spawn_studio_agent_with_idempotency(&actor, req, workers.as_ref(), idem_key.as_deref())
        .await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn update_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
    Json(req): Json<UpdateAgentReq>,
) -> FedResult<Json<Value>> {
    let workers = engine.worker_supervisor_snapshot().await;
    let identity = engine
        .update_studio_agent(&actor, &addr, req, workers.as_ref())
        .await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn delete_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.delete_studio_agent(&actor, &addr).await?))
}

async fn archive_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    let identity = engine.archive_studio_agent(&actor, &addr).await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn unarchive_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    let identity = engine.unarchive_studio_agent(&actor, &addr).await?;
    Ok(Json(
        serde_json::to_value(identity).map_err(anyhow::Error::from)?,
    ))
}

async fn list_approval_history(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let items = engine.list_approval_history(&actor).await?;
    Ok(Json(serde_json::to_value(items).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize)]
struct SteerRunBody {
    instruction: String,
}

async fn steer_studio_run(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    Json(body): Json<SteerRunBody>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    body: Option<Json<CancelRunBody>>,
) -> FedResult<Json<Value>> {
    let reason = body.and_then(|b| b.0.reason);
    let run = engine
        .cancel_studio_run(&actor, &thread_id, &run_id, reason.as_deref())
        .await?;
    Ok(Json(serde_json::to_value(run).map_err(anyhow::Error::from)?))
}

async fn reconcile_studio_run(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    Json(req): Json<ReconcileTurnRequest>,
) -> FedResult<Json<Value>> {
    let run = engine
        .reconcile_studio_run(&actor, &thread_id, &run_id, req)
        .await?;
    Ok(Json(serde_json::to_value(run).map_err(anyhow::Error::from)?))
}

async fn get_inbox_dashboard(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let dash = engine.get_studio_inbox_dashboard(&actor).await?;
    Ok(Json(serde_json::to_value(dash).map_err(anyhow::Error::from)?))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MarkThreadReadBody {
    #[serde(default, alias = "up_to_seq")]
    up_to_seq: Option<i64>,
}

#[derive(Deserialize, Default)]
struct WatermarksBody {
    #[serde(default)]
    watermarks: Option<HashMap<String, i64>>,
}

async fn mark_thread_read(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    body: Option<Json<MarkThreadReadBody>>,
) -> FedResult<StatusCode> {
    let up_to_seq = body.and_then(|b| b.0.up_to_seq);
    engine
        .mark_studio_thread_read(&actor, &thread_id, up_to_seq)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn mark_all_threads_read(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    body: Option<Json<WatermarksBody>>,
) -> FedResult<Json<Value>> {
    let watermarks = body.and_then(|b| b.0.watermarks);
    let count = engine
        .mark_all_studio_threads_read(&actor, watermarks.as_ref())
        .await?;
    Ok(Json(json!({ "updated": count })))
}

async fn mark_mention_handled(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, seq)): Path<(String, i64)>,
) -> FedResult<StatusCode> {
    engine
        .mark_studio_mention_handled(&actor, &thread_id, seq)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn handle_all_mentions(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    body: Option<Json<WatermarksBody>>,
) -> FedResult<Json<Value>> {
    let watermarks = body.and_then(|b| b.0.watermarks);
    let count = engine
        .mark_all_studio_mentions_handled(&actor, watermarks.as_ref())
        .await?;
    Ok(Json(json!({ "updated": count })))
}

async fn pin_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let pins = engine
        .set_user_pinned_thread(&actor, &thread_id, true)
        .await?;
    Ok(Json(json!({ "pinned": pins })))
}

async fn unpin_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<StatusCode> {
    engine
        .set_user_pinned_thread(&actor, &thread_id, false)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn complete_studio_word_prediction(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<PredictWordCompleteReq>,
) -> FedResult<Json<Value>> {
    let resp = engine.complete_studio_word_prediction(&actor, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn archive_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let archived = engine
        .set_user_archived_thread(&actor, &thread_id, true)
        .await?;
    Ok(Json(json!({ "archived": archived })))
}

async fn unarchive_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<StatusCode> {
    engine
        .set_user_archived_thread(&actor, &thread_id, false)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    let draft = engine.upsert_user_thread_draft(&actor, req).await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn update_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(draft_id): Path<String>,
    Json(mut req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    req.id = Some(draft_id);
    let draft = engine.upsert_user_thread_draft(&actor, req).await?;
    Ok(Json(serde_json::to_value(draft).map_err(anyhow::Error::from)?))
}

async fn delete_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(draft_id): Path<String>,
) -> FedResult<StatusCode> {
    engine.delete_user_thread_draft(&actor, &draft_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_studio_gate_policy(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_gate_policy_access(&engine, &actor).await?;
    let policy = engine.get_studio_gate_policy().await?;
    Ok(Json(
        serde_json::to_value(policy).map_err(anyhow::Error::from)?,
    ))
}

async fn update_studio_gate_policy(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpdateGatePolicyReq>,
) -> FedResult<Json<Value>> {
    require_gate_policy_access(&engine, &actor).await?;
    let policy = engine.update_studio_gate_policy(&actor, req).await?;
    Ok(Json(
        serde_json::to_value(policy).map_err(anyhow::Error::from)?,
    ))
}

async fn decide_studio_hold(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(hold_id): Path<String>,
    Json(req): Json<DecideHoldReq>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let shares = engine.list_resource_shares(&actor).await?;
    Ok(Json(
        serde_json::to_value(shares).map_err(anyhow::Error::from)?,
    ))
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
    Extension(actor): Extension<Actor>,
    Json(body): Json<CreateResourceShareBody>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Json(body): Json<SetResourceSharePolicyBody>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path(share_id): Path<String>,
) -> FedResult<StatusCode> {
    engine.revoke_resource_share(&actor, &share_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ListPeerRequestsQuery {
    status: Option<String>,
}

async fn list_peer_requests(
    State(engine): State<FederationEngine>,
    Query(query): Query<ListPeerRequestsQuery>,
) -> FedResult<Json<Value>> {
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
    Json(body): Json<InitiatePairBody>,
) -> FedResult<Json<Value>> {
    let rec = engine.initiate_peer_pairing(&body.peer_endpoint).await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

async fn local_initiate_peer_pair(
    State(engine): State<FederationEngine>,
    Json(body): Json<Value>,
) -> FedResult<Json<Value>> {
    let endpoint = body
        .get("peerEndpoint")
        .or_else(|| body.get("endpoint"))
        .or_else(|| body.get("peer_endpoint"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let rec = engine.initiate_peer_pairing(endpoint).await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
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
    Path(request_id): Path<String>,
    Json(body): Json<DecidePeerBody>,
) -> FedResult<Json<Value>> {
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
    let rec = engine.decide_peer_request(&request_id, approved).await?;
    Ok(Json(serde_json::to_value(rec).map_err(anyhow::Error::from)?))
}

// ============================================================================
// Thread Workspace Files & Git Status (openat2 + non-executing git)
// ============================================================================

async fn list_thread_files(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let _ = engine.require_thread_access(&actor, &thread_id, false).await?;
    let root = studio_workspaces_root(&engine);
    let tree = workspace_fs::list_workspace_tree(&root, &thread_id).await?;
    Ok(Json(serde_json::to_value(tree).map_err(anyhow::Error::from)?))
}

async fn read_thread_file(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, raw_path)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path((thread_id, raw_path)): Path<(String, String)>,
    Json(body): Json<PutFileBody>,
) -> FedResult<Json<Value>> {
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

async fn delete_thread_file_path(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, raw_path)): Path<(String, String)>,
) -> FedResult<StatusCode> {
    let _ = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    let clean = raw_path.strip_prefix('/').unwrap_or(&raw_path);
    let sanitized = workspace_fs::sanitize_rel_path(clean)?;
    workspace_fs::delete_workspace_entries(&root, &thread_id, &[sanitized]).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct CreateFolderBody {
    path: String,
}

async fn create_thread_folder(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<CreateFolderBody>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<RenameFileBody>,
) -> FedResult<Json<Value>> {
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
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<DeleteFilesBody>,
) -> FedResult<StatusCode> {
    let _ = engine.require_thread_access(&actor, &thread_id, true).await?;
    let root = studio_workspaces_root(&engine);
    workspace_fs::delete_workspace_entries(&root, &thread_id, &body.paths).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn get_thread_git_status(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let _ = engine.require_thread_access(&actor, &thread_id, false).await?;
    let root = studio_workspaces_root(&engine);
    let git = workspace_fs::get_workspace_git_repo(&root, &thread_id).await?;
    Ok(Json(serde_json::to_value(git).map_err(anyhow::Error::from)?))
}

async fn list_cronjobs(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let jobs = engine.list_cronjobs(&actor).await?;
    Ok(Json(json!({ "cronjobs": jobs })))
}

async fn create_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateCronjobReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    require_human(&actor)?;
    let dto = engine.create_cronjob(&actor, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(dto).map_err(anyhow::Error::from)?),
    ))
}

async fn get_cronjob_detail(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let detail = engine.get_cronjob_detail(&actor, &job_id).await?;
    Ok(Json(serde_json::to_value(detail).map_err(anyhow::Error::from)?))
}

async fn update_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
    Json(req): Json<UpdateCronjobReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let dto = engine.update_cronjob(&actor, &job_id, req).await?;
    Ok(Json(serde_json::to_value(dto).map_err(anyhow::Error::from)?))
}

async fn delete_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.delete_cronjob(&actor, &job_id).await?;
    Ok(Json(resp))
}

async fn run_cronjob_now(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
    body: Option<Json<RunCronjobNowReq>>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let req = body.map(|Json(r)| r).unwrap_or_default();
    let resp = engine.run_cronjob_now(&actor, &job_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(anyhow::Error::from)?))
}

async fn list_my_secrets(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let secrets = engine.list_user_secrets(&actor).await?;
    Ok(Json(json!({ "secrets": secrets })))
}

async fn create_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateUserSecretReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    require_human(&actor)?;
    let dto = engine.create_user_secret(&actor, req).await?;
    Ok((
        StatusCode::CREATED,
        Json(serde_json::to_value(dto).map_err(anyhow::Error::from)?),
    ))
}

async fn update_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
    Json(req): Json<UpdateUserSecretReq>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let dto = engine.update_user_secret(&actor, &secret_id, req).await?;
    Ok(Json(serde_json::to_value(dto).map_err(anyhow::Error::from)?))
}

async fn delete_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let resp = engine.delete_user_secret(&actor, &secret_id).await?;
    Ok(Json(resp))
}

async fn get_my_secret_accesses(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let detail = engine.get_user_secret_access_detail(&actor, &secret_id).await?;
    Ok(Json(serde_json::to_value(detail).map_err(anyhow::Error::from)?))
}

async fn mint_my_secret_leases(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<MintSecretLeasesReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    require_human(&actor)?;
    let leases = engine.mint_secret_leases(&actor, req).await?;
    Ok((StatusCode::CREATED, Json(json!({ "leases": leases }))))
}

async fn revoke_my_secret_lease(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(lease_id): Path<String>,
) -> FedResult<Json<Value>> {
    require_human(&actor)?;
    let dto = engine.revoke_secret_lease(&actor, &lease_id).await?;
    Ok(Json(serde_json::to_value(dto).map_err(anyhow::Error::from)?))
}

async fn redeem_secret_lease(
    State(engine): State<FederationEngine>,
    Extension(attempt): Extension<AttemptTokenContext>,
    Path(lease_token): Path<String>,
    req: Request,
) -> FedResult<Response> {
    let source_ip = req
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ci| canonical_ip(ci.0.ip()).to_string())
        .unwrap_or_else(|| "127.0.0.1".to_owned());
    let user_agent = req
        .headers()
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let raw_secret = engine
        .redeem_secret_lease(&lease_token, &attempt, &source_ip, user_agent)
        .await?;
    let mut resp = Response::new(Body::from(raw_secret.as_str().to_owned()));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    resp.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        header::HeaderValue::from_static("nosniff"),
    );
    Ok(resp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::SiteConfig;

    #[tokio::test]
    async fn blob_download_headers_include_nosniff_cache_and_svg_sandbox() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = FederationEngine::open(
            SiteConfig::builder()
                .site_id("blob-hdr-test")
                .endpoint("http://127.0.0.1:0")
                .database_url(":memory:")
                .state_dir(tmp.path().join("state"))
                .worker_token(Some("test-worker-token".into()))
                .build(),
        )
        .await
        .unwrap();

        let png_manifest = engine
            .put_blob_from_body(
                "image/png",
                "plot.png",
                Body::from(Bytes::from_static(b"\x89PNG\r\n\x1a\n")),
            )
            .await
            .unwrap();
        let svg_manifest = engine
            .put_blob_from_body(
                "image/svg+xml",
                "icon.svg",
                Body::from(Bytes::from_static(
                    b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>",
                )),
            )
            .await
            .unwrap();

        let png_resp = stream_blob_response(&engine, &png_manifest.sha256)
            .await
            .unwrap();
        assert_eq!(
            png_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/png"
        );
        assert_eq!(
            png_resp
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            png_resp.headers().get(header::CACHE_CONTROL).unwrap(),
            "private, max-age=31536000, immutable"
        );
        assert!(png_resp.headers().get(header::CONTENT_SECURITY_POLICY).is_none());

        let svg_resp = stream_blob_response(&engine, &svg_manifest.sha256)
            .await
            .unwrap();
        assert_eq!(
            svg_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "image/svg+xml"
        );
        assert_eq!(
            svg_resp
                .headers()
                .get(header::X_CONTENT_TYPE_OPTIONS)
                .unwrap(),
            "nosniff"
        );
        assert_eq!(
            svg_resp
                .headers()
                .get(header::CONTENT_SECURITY_POLICY)
                .unwrap(),
            "sandbox"
        );
    }

    #[tokio::test]
    async fn derive_agent_base_url_validates_host_and_ignores_forwarded_proto() {
        let tmp = tempfile::tempdir().unwrap();
        let engine = FederationEngine::open(
            SiteConfig::builder()
                .site_id("base-url-test")
                .endpoint("http://127.0.0.1:8787/")
                .database_url(":memory:")
                .state_dir(tmp.path().join("state"))
                .worker_token(Some("test-worker-token".into()))
                .build(),
        )
        .await
        .unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, "worker-local:9900".parse().unwrap());
        headers.insert("x-forwarded-proto", "https".parse().unwrap());
        assert_eq!(
            derive_agent_base_url(&engine, &headers),
            "http://worker-local:9900"
        );

        let mut ipv6_headers = HeaderMap::new();
        ipv6_headers.insert(header::HOST, "[::1]:9901".parse().unwrap());
        assert_eq!(
            derive_agent_base_url(&engine, &ipv6_headers),
            "http://[::1]:9901"
        );

        let mut malicious = HeaderMap::new();
        malicious.insert(header::HOST, "evil.com@127.0.0.1".parse().unwrap());
        assert_eq!(
            derive_agent_base_url(&engine, &malicious),
            "http://127.0.0.1:8787"
        );

        let mut bad_space = HeaderMap::new();
        bad_space.insert(header::HOST, "bad host:80".parse().unwrap());
        assert_eq!(
            derive_agent_base_url(&engine, &bad_space),
            "http://127.0.0.1:8787"
        );
    }
}
