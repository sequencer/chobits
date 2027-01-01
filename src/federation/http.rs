//! Clean-cut Chobits v3 HTTP API routers (`/api/v1/*`, `/worker/v1/*`, `/agent/v1/*`, `/peer/v1/*`, `/admin/v1/*`).
//!
//! Listener isolation (`docs/server-spec.md` §2.1):
//! - Studio static (`site.studio_static`): unauthenticated SPA assets only (no DB/engine state).
//! - Auth gateway (TCP with `trusted_ips` or Unix socket): `/api/v1/*` human APIs only.
//! - Worker TCP: `/worker/v1/*` (worker bearer token) + `/agent/v1/*` attempt-scoped agent bridge routes.
//! - Peer mTLS: `/peer/v1/pair*`, `/peer/v1/threads/*`, `/peer/v1/worker-accounts/sync`.
//! - Admin Unix console: `/admin/v1/peers/*`, `/admin/v1/persons`, `/admin/v1/blobs/gc`.
//! Zero retired v1/v2 mail, mailbox, envelope, or sender-pause routes exist.

use crate::config::is_trusted_gateway_peer;
use ipnet::IpNet;
use crate::federation::FederationEngine;
use crate::federation::account_pool::{
    BorrowWorkerAccountReq, CreateTeamReq, StartLoginSessionReq, SubmitLoginSessionReq,
    UpdateTeamReq, UpdateWorkerAccountReq, UpsertTeamMemberReq, WorkerAccountPollRequest,
    WorkerBalanceBatchRequest, WorkerLoginCompleteRequest, WorkerLoginSnapshotRequest,
    WorkerLogoutAckRequest,
};
use crate::federation::cronjob::{CreateCronjobReq, RunCronjobNowReq, UpdateCronjobReq};
use crate::federation::site_registry::{PublishResourceRequest, UpsertSiteResource};
use crate::federation::gate::HoldDecisionRequest;
use crate::federation::secrets::{CreateUserSecretReq, MintSecretLeasesReq, UpdateUserSecretReq};
use crate::federation::studio_replay::{Delivery, Resume, StudioSubscription};
use crate::federation::studio_store::{
    CommitFuseDraftReq, CreateFuseDraftReq, CreateInvitationReq, CreateProjectReq,
    CreateThreadReq, DecideInvitationReq, EditPostReq, ReserveAgentReq, ReviseFuseDraftReq,
    SetSummaryAgentReq, SpawnAgentDirectReq, SubmitPostReq, UpdateFuseDraftReq,
    UpdateParticipantReq, UpdatePreferencesReq, UpdateProjectReq, UpdateSummaryReq,
    UpdateThreadReq, UpsertDraftReq, UpsertMemberReq, UpsertWikiPageReq,
    validate_idempotency_key_header,
};
use crate::federation::thread_sync::verify_incoming_thread_op;
use crate::federation::types::{
    Actor, Address, CheckpointRequest, ClaimTurnRequest, FedError, FedResult,
};
use crate::federation::worker_api::AttemptTokenContext;
use crate::spiffe::PeerSpiffeId;
use axum::{
    Extension, Json, Router,
    body::{Body, Bytes},
    extract::{ConnectInfo, DefaultBodyLimit, Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    middleware::{self, Next},
    response::{
        IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{any, delete, get, patch, post, put},
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tower_http::services::{ServeDir, ServeFile};
use uuid::Uuid;

async fn unmounted_studio_root() -> impl IntoResponse {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Chobits Studio — Chobits Console</title></head><body>Chobits Studio bundle not mounted; build studio/dist.</body></html>",
    )
}

async fn static_surface_not_found() -> impl IntoResponse {
    StatusCode::NOT_FOUND
}

// Vite's default output is <name>-<8 base64url characters>.<extension>.
// The hash itself can contain dashes.
fn is_hashed_studio_asset(path: &str) -> bool {
    let Some((stem, _)) = path
        .strip_prefix("/assets/")
        .and_then(|p| p.rsplit_once('.'))
    else {
        return false;
    };
    let bytes = stem.as_bytes();
    bytes.len() > 9
        && bytes[bytes.len() - 9] == b'-'
        && bytes[bytes.len() - 8..]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

async fn studio_cache_policy(mut request: Request, next: Next) -> Response {
    // Nix normalizes mtimes across releases. Discard even old validators sent
    // before the browser first receives no-store, including on SPA deep links.
    request.headers_mut().remove(header::IF_MODIFIED_SINCE);
    let hashed = is_hashed_studio_asset(request.uri().path());
    let mut response = next.run(request).await;
    let headers = response.headers_mut();
    headers.remove(header::LAST_MODIFIED);
    if headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"text/html"))
    {
        headers.insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("no-store"),
        );
    } else if hashed && response.status().is_success() {
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            header::HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }
    response
}

/// Public static asset router for `site.studio_static`.
/// Holds zero `FederationEngine` or database state and refuses all API/protocol
/// prefixes with a plain 404 instead of SPA `index.html` fallback.
pub fn studio_static_routes(
    studio_dist: Option<(PathBuf, PathBuf)>,
    studio_banner: Option<String>,
) -> Router {
    let mut router = Router::new()
        .route(
            "/studio-banner.json",
            get(move || async move { Json(json!({ "studioBanner": studio_banner })) }),
        )
        .route("/api", any(static_surface_not_found))
        .route("/api/{*rest}", any(static_surface_not_found))
        .route("/oauth2", any(static_surface_not_found))
        .route("/oauth2/{*rest}", any(static_surface_not_found))
        .route("/worker", any(static_surface_not_found))
        .route("/worker/{*rest}", any(static_surface_not_found))
        .route("/agent", any(static_surface_not_found))
        .route("/agent/{*rest}", any(static_surface_not_found))
        .route("/peer", any(static_surface_not_found))
        .route("/peer/{*rest}", any(static_surface_not_found))
        .route("/admin", any(static_surface_not_found))
        .route("/admin/{*rest}", any(static_surface_not_found))
        .route("/internal", any(static_surface_not_found))
        .route("/internal/{*rest}", any(static_surface_not_found));
    match studio_dist {
        Some((dir, index)) => router
            .nest_service(
                "/assets",
                ServeDir::new(dir.join("assets")).append_index_html_on_directories(false),
            )
            .fallback_service(ServeDir::new(dir).fallback(ServeFile::new(index)))
            .layer(middleware::from_fn(studio_cache_policy)),
        None => {
            router = router.route("/", get(unmounted_studio_root));
            router
        }
    }
}

fn prefixed_probe_routes(prefix: &str, include_root_aliases: bool) -> Router<FederationEngine> {
    let mut router = Router::new()
        .route(&format!("/{prefix}/v1/health"), get(health_info))
        .route(&format!("/{prefix}/v1/ready"), get(readiness_info))
        .route(&format!("/{prefix}/v1/version"), get(version_info))
        .route(&format!("/{prefix}/v1/site"), get(site_info));
    if include_root_aliases {
        router = router
            .route("/healthz", get(health_info))
            .route("/readyz", get(readiness_info))
            .route("/version", get(version_info));
    }
    router
}

#[cfg(any(test, feature = "test-fixtures"))]
pub mod fixtures;

pub fn auth_gateway_routes(engine: FederationEngine) -> Router {
    let authed = human_routes_inner().route_layer(middleware::from_fn_with_state(
        engine.clone(),
        authenticate_proxy_middleware,
    ));
    Router::new()
        .merge(prefixed_probe_routes("api", false))
        .route("/api/v1/users/map", post(map_human_user))
        .merge(authed)
        .route("/", any(api_not_found))
        .route("/{*rest}", any(api_not_found))
        .with_state(engine)
}

pub fn restrict_gateway_peers(app: Router, trusted_ips: Vec<IpNet>) -> Router {
    let allowlist = Arc::new(trusted_ips);
    app.layer(middleware::from_fn_with_state(
        allowlist,
        verify_gateway_peer_middleware,
    ))
}

pub fn worker_agent_routes(engine: FederationEngine) -> Router {
    let worker = worker_routes_inner(engine.clone());
    let agent = agent_routes_inner(engine.clone());
    Router::new()
        .merge(prefixed_probe_routes("worker", true))
        .merge(worker)
        .merge(agent)
        .route("/", any(api_not_found))
        .route("/{*rest}", any(api_not_found))
        .with_state(engine)
}

pub fn peer_routes(engine: FederationEngine) -> Router {
    Router::new()
        .merge(prefixed_probe_routes("peer", true))
        .with_state(engine.clone())
        .merge(peer_only_routes(engine))
        .route("/", any(api_not_found))
        .route("/{*rest}", any(api_not_found))
}

pub fn admin_console_routes(engine: FederationEngine) -> Router {
    Router::new()
        .merge(prefixed_probe_routes("admin", true))
        .route(
            "/admin/v1/peers/requests",
            get(list_peer_requests).post(initiate_peer_pairing_req),
        )
        .route("/admin/v1/persons", get(list_people).post(update_person))
        .route("/admin/v1/blobs/gc", post(admin_run_offline_gc))
        .route("/admin/v1/peers/requests/{request_id}", get(get_peer_request))
        .route("/admin/v1/peers/pair", post(local_initiate_peer_pair))
        .route(
            "/admin/v1/peers/requests/{request_id}/decision",
            post(decide_peer_request),
        )
        .with_state(engine)
        .route("/", any(api_not_found))
        .route("/{*rest}", any(api_not_found))
}

fn worker_routes_inner(engine: FederationEngine) -> Router<FederationEngine> {
    Router::new()
        .route("/worker/v1/claim", post(worker_claim))
        .route(
            "/worker/v1/attempts/{attempt_id}/checkpoint",
            post(worker_checkpoint).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route("/worker/v1/accounts/poll", post(worker_accounts_poll))
        .route(
            "/worker/v1/accounts/login/{login_id}/snapshot",
            post(worker_login_snapshot),
        )
        .route(
            "/worker/v1/accounts/login/{login_id}/complete",
            post(worker_login_complete),
        )
        .route(
            "/worker/v1/accounts/logout/{slot_id}/ack",
            post(worker_logout_ack),
        )
        .route("/worker/v1/accounts/balance", post(worker_accounts_balance))
        .route("/worker/v1/resources", post(worker_report_resources))
        .route("/worker/v1/models", post(worker_report_models))
        .route_layer(middleware::from_fn_with_state(
            engine,
            verify_worker_token_middleware,
        ))
}

fn agent_only_routes_inner(engine: FederationEngine) -> Router<FederationEngine> {
    Router::new()
        .route("/agent/v1/grants", post(issue_agent_grant_http))
        .route("/agent/v1/thread", get(agent_get_thread))
        .route("/agent/v1/thread/status", get(agent_get_thread_status))
        .route("/agent/v1/posts/{seq}", get(agent_get_post))
        .route("/agent/v1/reply", post(agent_submit_reply))
        .route("/agent/v1/secrets/{name}", get(agent_redeem_secret_by_name))
        .route("/agent/v1/workers", get(agent_list_workers))
        .route("/agent/v1/spawn", post(agent_spawn_reserve))
        .route(
            "/agent/v1/git/repos",
            get(super::repositories::agent_list_git_repos),
        )
        .route(
            "/agent/v1/git/clone",
            post(super::repositories::agent_git_clone),
        )
        .route(
            "/agent/v1/git/fetch",
            post(super::repositories::agent_git_fetch),
        )
        .route(
            "/agent/v1/git/push",
            post(super::repositories::agent_git_push),
        )
        .route_layer(middleware::from_fn_with_state(
            engine,
            authenticate_agent_middleware,
        ))
}

fn agent_routes_inner(engine: FederationEngine) -> Router<FederationEngine> {
    Router::new()
        .route("/agent/v1/discover", get(discover))
        .route_layer(middleware::from_fn_with_state(
            engine.clone(),
            authenticate_agent_middleware,
        ))
        .merge(agent_only_routes_inner(engine))
}

fn human_routes_inner() -> Router<FederationEngine> {
    Router::new()
        .merge(super::preview::routes())
        // Studio bootstrap, grants, live SSE, personal preferences & activity dashboard
        .route("/api/v1/studio/bootstrap", get(studio_bootstrap))
        .route("/api/v1/studio/grants", post(issue_studio_grant_http))
        .route("/api/v1/studio/project-activity", get(project_activity))
        .route(
            "/api/v1/projects/{project_id}/threads/{thread_id}/plan",
            put(update_thread_plan),
        )
        .route("/api/v1/studio/events", get(studio_events_sse))
        .route("/api/v1/studio/predict/complete", post(studio_predict_complete))
        .route("/api/v1/studio/predict/provider", get(super::completion::settings).patch(super::completion::configure))
        .route("/api/v1/studio/predict/continue", post(super::completion::suggest))
        .route("/api/v1/me/preferences", patch(update_my_preferences))
        .route("/api/v1/me/approval-history", get(list_approval_history))
        .route("/api/v1/inbox/dashboard", get(get_activity_dashboard))
        .route(
            "/api/v1/me/pinned-threads/{thread_id}",
            put(pin_user_thread).delete(unpin_user_thread),
        )
        .route("/api/v1/me/thread-drafts", post(create_thread_draft))
        .route(
            "/api/v1/me/thread-drafts/{draft_id}",
            put(update_thread_draft).delete(delete_thread_draft),
        )
        .route(
            "/api/v1/me/git/test",
            post(super::repositories::test_git_repository),
        )
        .route(
            "/api/v1/me/git-history",
            get(super::repositories::list_my_git_history)
                .delete(super::repositories::delete_my_git_history),
        )
        // Discovery, peers & site resources
        .route("/api/v1/discover", get(discover))
        .route("/api/v1/site/peers", get(list_site_peers))
        .route("/api/v1/site/resources/publish", post(publish_resource))
        .route(
            "/api/v1/site/resources",
            get(list_site_resources).post(upsert_site_resource),
        )
        .route("/api/v1/peers/{site_id}/health", get(peer_health))
        // Projects & wikis (home-only)
        .route(
            "/api/v1/projects",
            get(list_studio_projects).post(create_studio_project),
        )
        .route(
            "/api/v1/projects/{project_id}",
            get(get_studio_project)
                .patch(update_studio_project)
                .delete(delete_studio_project),
        )
        .route(
            "/api/v1/projects/{project_id}/members",
            get(list_studio_project_members).post(upsert_studio_project_member),
        )
        .route(
            "/api/v1/projects/{project_id}/members/{addr}",
            patch(update_studio_project_member).delete(delete_studio_project_member),
        )
        .route(
            "/api/v1/projects/{project_id}/wiki",
            get(list_project_wiki).post(create_project_wiki),
        )
        .route(
            "/api/v1/projects/{project_id}/wiki/{slug}",
            put(upsert_project_wiki).delete(delete_project_wiki),
        )
        .route("/api/v1/wikis", get(list_global_wikis))
        // Threads, invitations, memberships, posts, Fuse, summary, runs
        .route(
            "/api/v1/threads",
            get(list_studio_threads).post(create_studio_thread),
        )
        .route(
            "/api/v1/threads/{thread_id}",
            get(get_studio_thread).patch(update_studio_thread),
        )
        .route(
            "/api/v1/threads/{thread_id}/repositories",
            get(super::repositories::list_thread_repositories)
                .post(super::repositories::add_thread_repository),
        )
        .route(
            "/api/v1/threads/{thread_id}/repositories/{dir}",
            patch(super::repositories::update_thread_repository)
                .delete(super::repositories::remove_thread_repository),
        )
        .route(
            "/api/v1/threads/{thread_id}/repositories/{dir}/clone",
            post(super::repositories::clone_thread_repository),
        )
        .route(
            "/api/v1/threads/{thread_id}/repositories/{dir}/fetch",
            post(super::repositories::fetch_thread_repository),
        )
        .route(
            "/api/v1/threads/{thread_id}/pin",
            put(set_project_thread_pin).delete(set_project_thread_pin),
        )
        .route("/api/v1/threads/{thread_id}/read", post(mark_thread_read))
        .route(
            "/api/v1/threads/{thread_id}/posts/{seq}/mention-handled",
            post(mark_mention_handled),
        )
        .route("/api/v1/inbox/read-all", post(mark_all_threads_read))
        .route("/api/v1/inbox/mentions/handle-all", post(handle_all_mentions))
        .route(
            "/api/v1/threads/{thread_id}/invitations",
            get(list_thread_invitations).post(create_thread_invitation),
        )
        .route(
            "/api/v1/threads/{thread_id}/invitations/{invitation_id}",
            delete(withdraw_thread_invitation),
        )
        .route(
            "/api/v1/threads/{thread_id}/invitations/{invitation_id}/decide",
            post(decide_thread_invitation),
        )
        .route("/api/v1/invitations", get(list_my_invitations))
        .route(
            "/api/v1/invitations/{invitation_id}/decide",
            post(decide_my_invitation),
        )
        .route(
            "/api/v1/threads/{thread_id}/participants/{addr}",
            put(upsert_thread_participant).delete(remove_thread_participant),
        )
        .route(
            "/api/v1/threads/{thread_id}/posts",
            get(list_studio_posts).post(create_studio_post),
        )
        .route(
            "/api/v1/threads/{thread_id}/posts/{seq}",
            get(get_studio_post).patch(edit_studio_post),
        )
        .route(
            "/api/v1/threads/{thread_id}/fuse-drafts",
            get(list_thread_fuse_drafts).post(create_thread_fuse_draft),
        )
        .route(
            "/api/v1/threads/{thread_id}/fuse-drafts/{draft_id}",
            patch(update_thread_fuse_draft),
        )
        .route(
            "/api/v1/threads/{thread_id}/fuse-drafts/{draft_id}/revise",
            post(revise_thread_fuse_draft),
        )
        .route(
            "/api/v1/threads/{thread_id}/fuse-drafts/{draft_id}/commit",
            post(commit_thread_fuse_draft),
        )
        .route(
            "/api/v1/threads/{thread_id}/fuse-drafts/{draft_id}/discard",
            post(discard_thread_fuse_draft),
        )
        .route(
            "/api/v1/threads/{thread_id}/summary",
            put(update_thread_summary),
        )
        .route(
            "/api/v1/threads/{thread_id}/summary/refresh",
            post(refresh_thread_summary),
        )
        .route(
            "/api/v1/threads/{thread_id}/summary-agent",
            put(set_thread_summary_agent),
        )
        .route(
            "/api/v1/threads/{thread_id}/runs/{run_id}/steer",
            post(steer_studio_run),
        )
        .route(
            "/api/v1/threads/{thread_id}/runs/{run_id}/cancel",
            post(cancel_studio_run),
        )
        .route(
            "/api/v1/threads/{thread_id}/runs/{run_id}/reconcile",
            post(reconcile_studio_run),
        )
        // Workers, agents, spawn requests
        .route("/api/v1/studio/threads/{thread_id}/workers", get(list_thread_workers))
        .route("/api/v1/studio/workers", get(list_studio_workers))
        .route("/api/v1/studio/agents", post(spawn_studio_agent))
        .route(
            "/api/v1/studio/agents/{addr}/archive",
            post(archive_studio_agent),
        )
        .route(
            "/api/v1/studio/agents/{addr}/unarchive",
            post(unarchive_studio_agent),
        )
        .route(
            "/api/v1/studio/agents/{addr}",
            patch(update_studio_agent).delete(delete_studio_agent),
        )
        .route("/api/v1/turns/{turn_id}/frames", get(get_turn_frames_http))
        .route(
            "/api/v1/turns/{turn_id}/activities",
            get(get_turn_activities_http),
        )
        // Execution Gate & standing resource shares
        .route("/api/v1/gate/holds", get(list_holds))
        .route("/api/v1/gate/holds/{hold_id}/decision", post(decide_hold))
        .route(
            "/api/v1/gate/policy",
            get(get_studio_gate_policy).patch(update_studio_gate_policy),
        )
        .route(
            "/api/v1/resources/shares",
            get(list_resource_shares).post(create_resource_share),
        )
        .route(
            "/api/v1/resources/shares/policy",
            put(set_resource_share_policy),
        )
        .route(
            "/api/v1/resources/shares/{share_id}",
            delete(delete_resource_share),
        )
        // Worker accounts & teams
        .route(
            "/api/v1/studio/worker-accounts",
            get(list_studio_worker_accounts),
        )
        .route(
            "/api/v1/studio/worker-accounts/login-sessions",
            post(start_studio_worker_login_session),
        )
        .route(
            "/api/v1/studio/worker-accounts/login-sessions/{login_id}",
            get(get_studio_worker_login_session),
        )
        .route(
            "/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit",
            post(submit_studio_worker_login_session),
        )
        .route(
            "/api/v1/studio/worker-accounts/login-sessions/{login_id}/cancel",
            post(cancel_studio_worker_login_session),
        )
        .route(
            "/api/v1/studio/worker-accounts/{slot_id}",
            patch(update_studio_worker_account),
        )
        .route(
            "/api/v1/studio/worker-accounts/{slot_id}/logout",
            post(logout_studio_worker_account),
        )
        .route(
            "/api/v1/studio/worker-accounts/{slot_id}/probe",
            post(probe_studio_worker_account),
        )
        .route(
            "/api/v1/studio/worker-accounts/{slot_id}/borrow",
            post(borrow_studio_worker_account),
        )
        .route(
            "/api/v1/studio/teams",
            get(list_studio_teams).post(create_studio_team),
        )
        .route(
            "/api/v1/studio/teams/{team_id}",
            patch(update_studio_team).delete(delete_studio_team),
        )
        .route(
            "/api/v1/studio/teams/{team_id}/members",
            post(upsert_studio_team_member),
        )
        .route(
            "/api/v1/studio/teams/{team_id}/members/{addr}",
            delete(remove_studio_team_member),
        )
        // Cronjobs & encrypted user secrets
        .route("/api/v1/cronjobs", get(list_cronjobs).post(create_cronjob))
        .route(
            "/api/v1/cronjobs/{job_id}",
            get(get_cronjob_detail)
                .patch(update_cronjob)
                .delete(delete_cronjob),
        )
        .route("/api/v1/cronjobs/{job_id}/run", post(run_cronjob_now))
        .route(
            "/api/v1/me/secrets",
            get(list_my_secrets).post(create_my_secret),
        )
        .route("/api/v1/me/secrets/leases", post(mint_my_secret_leases))
        .route("/api/v1/threads/{thread_id}/secret-grants", get(thread_secret_grants))
        .route("/api/v1/me/secret-leases/{lease_id}/sites", put(set_secret_sites))
        .route(
            "/api/v1/me/secrets/{secret_id}",
            patch(update_my_secret).delete(delete_my_secret),
        )
        .route(
            "/api/v1/me/secrets/{secret_id}/accesses",
            get(get_my_secret_accesses),
        )
        .route(
            "/api/v1/me/secret-leases/{lease_id}/revoke",
            post(revoke_my_secret_lease),
        )
}

fn peer_only_routes(engine: FederationEngine) -> Router {
    Router::new()
        .route("/peer/v1/pair", post(peer_pair_receive))
        .route("/peer/v1/threads/secret", post(peer_thread_secret).layer(DefaultBodyLimit::max(32 * 1024)))
        .route("/peer/v1/pair/ack", post(peer_pair_ack))
        .route(
            "/peer/v1/threads/withdraw",
            post(peer_thread_invite).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/invite",
            post(peer_thread_invite).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/decide",
            post(peer_thread_decide).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/submit",
            post(peer_thread_submit).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/changes",
            post(peer_thread_changes).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/sync",
            post(peer_thread_sync).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/workers",
            post(peer_thread_workers).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/provision",
            post(peer_thread_provision).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/control",
            post(peer_thread_control).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/wake",
            post(peer_thread_wake).layer(DefaultBodyLimit::max(4 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/threads/run",
            post(peer_thread_run).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route(
            "/peer/v1/worker-accounts/sync",
            post(peer_worker_accounts_sync),
        )
        .route_layer(middleware::from_fn_with_state(
            engine.clone(),
            verify_peer_spiffe_layer,
        ))
        .with_state(engine)
}

// ---------------------------------------------------------------------------
// Middleware
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct VerifiedPeerInfo {
    site_id: String,
    spiffe_id: String,
    trust_domain: String,
}

async fn verify_gateway_peer_middleware(
    State(allowlist): State<Arc<Vec<IpNet>>>,
    req: Request,
    next: Next,
) -> Response {
    let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() else {
        return FedError::Forbidden("Forbidden".into()).into_response();
    };
    if !is_trusted_gateway_peer(&allowlist, addr.ip()) {
        return FedError::Forbidden("Forbidden".into()).into_response();
    }
    next.run(req).await
}

fn validate_single_header<'a>(headers: &'a HeaderMap, name: &str) -> FedResult<Option<&'a str>> {
    let values: Vec<_> = headers.get_all(name).iter().collect();
    if values.len() > 1 {
        return Err(FedError::BadRequest(format!("Duplicate header '{name}'")));
    }
    let Some(v) = values.first() else {
        return Ok(None);
    };
    let s = v
        .to_str()
        .map_err(|_| FedError::BadRequest(format!("Invalid UTF-8 in header '{name}'")))?;
    if s.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(FedError::BadRequest(format!(
            "Control characters forbidden in header '{name}'"
        )));
    }
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(format!("Header '{name}' must not be empty")));
    }
    Ok(Some(trimmed))
}

fn extract_proxy_identity(headers: &HeaderMap) -> FedResult<(String, String)> {
    if headers.contains_key("x-chobits-actor") {
        return Err(FedError::BadRequest(
            "Header 'X-Chobits-Actor' is forbidden on proxy routes".into(),
        ));
    }
    for conn in headers.get_all(header::CONNECTION) {
        if let Ok(val) = conn.to_str() {
            for tok in val.split(',').map(|t| t.trim().to_ascii_lowercase()) {
                if tok.starts_with("x-auth-") || tok == "x-chobits-actor" {
                    return Err(FedError::BadRequest(format!(
                        "Hop-by-hop Connection header must not nominate '{tok}'"
                    )));
                }
            }
        }
    }
    let issuer = validate_single_header(headers, "x-auth-issuer")?;
    let subject = validate_single_header(headers, "x-auth-subject")?;
    match (issuer, subject) {
        (Some(i), Some(s)) => Ok((i.to_owned(), s.to_owned())),
        (None, None) => Err(FedError::Unauthorized("Missing X-Auth-Issuer / X-Auth-Subject".into())),
        _ => Err(FedError::BadRequest(
            "Both X-Auth-Issuer and X-Auth-Subject must be provided together".into(),
        )),
    }
}

async fn authenticate_proxy_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(origin)=&engine.config.preview_studio_origin
        && !matches!(*req.method(),axum::http::Method::GET|axum::http::Method::HEAD)
        && !super::preview::permits_studio_mutation(origin,req.headers())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let (issuer, subject) = match extract_proxy_identity(req.headers()) {
        Ok(pair) => pair,
        Err(e) => return e.into_response(),
    };
    match engine.resolve_human_identity(&issuer, &subject).await {
        Ok(Some(actor)) => {
            engine.touch_human_last_seen(&actor.address.as_canonical()).await;
            req.extensions_mut().insert(actor);
            next.run(req).await
        }
        Ok(None) => FedError::unauthorized_with_details(
            "User identity not yet mapped; call POST /api/v1/users/map",
            json!({ "code": "unmapped_user" }),
        )
        .into_response(),
        Err(e) => e.into_response(),
    }
}

async fn verify_worker_token_middleware(
    State(engine): State<FederationEngine>,
    req: Request,
    next: Next,
) -> Response {
    if req.headers().contains_key("x-auth-issuer")
        || req.headers().contains_key("x-auth-subject")
    {
        return FedError::BadRequest("Proxy identity headers rejected on worker routes".into())
            .into_response();
    }
    let Some(expected) = engine.config.worker_token.as_deref() else {
        return FedError::Unauthorized("Worker token not configured".into()).into_response();
    };
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);
    if provided != Some(expected) {
        return FedError::Unauthorized("Invalid worker bearer token".into()).into_response();
    }
    next.run(req).await
}

async fn authenticate_agent_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim);
    let Some(tok) = bearer else {
        return FedError::Unauthorized("Missing attempt bearer token".into()).into_response();
    };
    match engine.resolve_attempt_token(tok).await {
        Ok(ctx) => {
            req.extensions_mut().insert(ctx);
            next.run(req).await
        }
        Err(e) => e.into_response(),
    }
}

async fn verify_peer_spiffe_layer(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    let peer_site_hdr = req
        .headers()
        .get("x-chobits-peer-site")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned());
    if let Some(peer_svid) = req.extensions().get::<PeerSpiffeId>().cloned() {
        let Some(site_id) = peer_svid.0.site_id_in(&engine.config.spiffe_trust_domains) else {
            return FedError::Forbidden("SPIFFE ID not authorized for peer routes".into())
                .into_response();
        };
        if let Some(ref hdr) = peer_site_hdr
            && hdr != site_id
        {
            return FedError::Forbidden("x-chobits-peer-site conflicts with SPIFFE SAN".into())
                .into_response();
        }
        req.extensions_mut().insert(VerifiedPeerInfo {
            site_id: site_id.to_owned(),
            spiffe_id: peer_svid.0.to_string(),
            trust_domain: peer_svid.0.trust_domain().to_owned(),
        });
    } else if engine.config.require_spiffe_peers {
        return FedError::Forbidden("Verified SPIFFE mTLS peer certificate required".into())
            .into_response();
    } else if let Some(hdr) = peer_site_hdr {
        req.extensions_mut().insert(VerifiedPeerInfo {
            site_id: hdr,
            spiffe_id: String::new(),
            trust_domain: String::new(),
        });
    }
    next.run(req).await
}

// ---------------------------------------------------------------------------
// Probes & Site Info
// ---------------------------------------------------------------------------

async fn api_not_found() -> Response {
    FedError::NotFound("Unknown Chobits v3 API endpoint".into()).into_response()
}

async fn health_info(State(engine): State<FederationEngine>) -> Response {
    let shutting_down = engine.is_shutting_down();
    let status = if shutting_down {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::OK
    };
    (
        status,
        Json(json!({
            "ok": !shutting_down,
            "status": if shutting_down { "shutting_down" } else { "ok" },
            "site_id": engine.site_id(),
            "version": env!("CARGO_PKG_VERSION"),
            "protocol_version": 3,
        })),
    )
        .into_response()
}

async fn readiness_info(State(engine): State<FederationEngine>) -> Response {
    let report = engine.check_readiness().await;
    let status = if report.ready {
        StatusCode::OK
    } else {
        StatusCode::SERVICE_UNAVAILABLE
    };
    (
        status,
        Json(json!({
            "ready": report.ready,
            "status": report.status,
            "database": report.database,
            "babylon": report.babylon,
            "aigis": report.aigis,
        })),
    )
        .into_response()
}

async fn version_info() -> Json<Value> {
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "revision": option_env!("CHOBITS_GIT_REV").unwrap_or("dev"),
        "protocol_version": 3,
        "api_version": "v1",
    }))
}

async fn site_info(State(engine): State<FederationEngine>) -> Json<Value> {
    let mut features = engine.config.features.clone();
    if features.protocol_version.is_none() {
        features.protocol_version = Some(3);
    }
    let mut info = json!({
        "site_id": engine.site_id(),
        "site_uuid": engine.identity.site_uuid(),
        "public_key_b64": engine.public_key_b64(),
        "endpoint": engine.config.endpoint,
        "description": engine.config.description,
        "features": features,
        "protocol_version": 3,
    });
    // A synchronously approved pairing has no later acknowledgment to supply
    // the domain that Core pins and Babylon checks on peer transfers.
    if let Some(source) = &engine.config.spiffe_svid {
        let id = source.current_spiffe_id();
        info["trust_domain"] = json!(id.trust_domain());
        info["spiffe_id"] = json!(id.as_str());
    }
    Json(info)
}

async fn issue_studio_grant_http(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<crate::federation::grants::GrantRequest>,
) -> FedResult<Json<crate::federation::grants::GrantResponse>> {
    Ok(Json(
        crate::federation::grants::issue_studio_grant(&engine, &actor, req).await?,
    ))
}

async fn issue_agent_grant_http(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Json(req): Json<crate::federation::grants::GrantRequest>,
) -> FedResult<Json<crate::federation::grants::GrantResponse>> {
    Ok(Json(
        crate::federation::grants::issue_agent_grant(&engine, &ctx, req).await?,
    ))
}

// ---------------------------------------------------------------------------
// Identity Mapping
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MapUserReq {
    #[serde(default, alias = "local_name")]
    name: Option<String>,
    #[serde(default, alias = "display_name")]
    display_name: Option<String>,
}

async fn map_human_user(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    body: Option<Json<MapUserReq>>,
) -> FedResult<Json<Value>> {
    let (issuer, subject) = extract_proxy_identity(&headers)?;
    let req = body.map(|Json(b)| b).unwrap_or(MapUserReq {
        name: None,
        display_name: None,
    });
    let raw_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&subject);
    let local_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    let local_name = if local_name.is_empty() {
        "user".to_owned()
    } else {
        local_name
    };
    let display = req
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&local_name);
    let actor = engine
        .ensure_human_user(&issuer, &subject, &local_name, display)
        .await?;
    Ok(Json(json!({
        "address": actor.address.as_canonical(),
        "userId": actor.user_id,
        "siteId": engine.site_id(),
    })))
}

// ---------------------------------------------------------------------------
// Worker Endpoints
// ---------------------------------------------------------------------------

async fn worker_claim(
    State(engine): State<FederationEngine>,
    Json(req): Json<ClaimTurnRequest>,
) -> FedResult<Response> {
    match engine.claim_turn(req).await? {
        Some(turn) => Ok((StatusCode::OK, Json(turn)).into_response()),
        None => Ok(StatusCode::NO_CONTENT.into_response()),
    }
}

async fn worker_checkpoint(
    State(engine): State<FederationEngine>,
    Path(attempt_id): Path<Uuid>,
    Json(req): Json<CheckpointRequest>,
) -> FedResult<Json<Value>> {
    let resp = engine.process_checkpoint(attempt_id, req).await?;
    Ok(Json(serde_json::to_value(resp).map_err(|e| FedError::Internal(e.into()))?))
}

async fn worker_accounts_poll(
    State(engine): State<FederationEngine>,
    Json(req): Json<WorkerAccountPollRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.worker_poll_account_commands(req).await?,
    )?))
}

async fn worker_login_snapshot(
    State(engine): State<FederationEngine>,
    Path(login_id): Path<String>,
    Json(req): Json<WorkerLoginSnapshotRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.worker_post_login_snapshot(&login_id, req).await?,
    )?))
}

async fn worker_login_complete(
    State(engine): State<FederationEngine>,
    Path(login_id): Path<String>,
    Json(req): Json<WorkerLoginCompleteRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.worker_complete_login_session(&login_id, req).await?,
    )?))
}

async fn worker_logout_ack(
    State(engine): State<FederationEngine>,
    Path(slot_id): Path<String>,
    Json(req): Json<WorkerLogoutAckRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.worker_ack_logout(&slot_id, req).await?,
    )?))
}

async fn worker_accounts_balance(
    State(engine): State<FederationEngine>,
    Json(req): Json<WorkerBalanceBatchRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.worker_report_balances(req).await?,
    )?))
}

async fn worker_report_resources(
    State(engine): State<FederationEngine>,
    Json(report): Json<super::worker_resources::ResourceReport>,
) -> FedResult<StatusCode> {
    engine.worker_resources.record(report, chrono::Utc::now())?;
    Ok(StatusCode::NO_CONTENT)
}

async fn worker_report_models(
    State(engine): State<FederationEngine>,
    Json(req): Json<crate::federation::account_pool::WorkerModelsReportRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.worker_report_models(req).await?))
}

// ---------------------------------------------------------------------------
// Agent Bridge Endpoints (attempt bearer token)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AgentThreadQuery {
    before: Option<i64>,
    limit: Option<i64>,
    #[serde(default)]
    include_folded: bool,
}

async fn agent_get_thread(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Query(q): Query<AgentThreadQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine
            .get_agent_thread_view(&ctx.thread, q.before, q.limit.unwrap_or(20), q.include_folded)
            .await?,
    ))
}

#[derive(Deserialize)]
struct AgentPostQuery {
    #[serde(default)]
    chain: bool,
    #[serde(default)]
    replies: bool,
    #[serde(default)]
    include_folded: bool,
}

async fn agent_get_post(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Path(seq): Path<i64>,
    Query(q): Query<AgentPostQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine
            .get_agent_post_view(&ctx.thread, seq, q.chain, q.replies, q.include_folded)
            .await?,
    ))
}

async fn agent_submit_reply(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    Json(req): Json<SubmitPostReq>,
) -> FedResult<Json<Value>> {
    if ctx.read_only {
        return Err(FedError::Forbidden(
            "Explicit replies are disabled on read-only or side-query attempts".into(),
        ));
    }
    let ikey = validate_idempotency_key_header(
        headers.get("idempotency-key").and_then(|v| v.to_str().ok()),
    )?;
    let actor = Actor {
        address: ctx.conversation_address.clone(),
        is_human: false,
        user_id: None,
    };
    let (local_id, _) = engine.resolve_thread_ref(&ctx.thread.uri(None)).await?;
    let mut res = engine
        .submit_studio_post_idempotent(
            &actor,
            &local_id,
            req,
            Some(&ctx.wake_id.hyphenated().to_string()),
            ctx.hop_depth + 1,
            ikey.as_deref(),
        )
        .await?;
    if let Some(obj) = res.as_object_mut()
        && let Some(seq) = obj.get("seq").cloned()
    {
        obj.entry("post_seq").or_insert(seq);
    }
    Ok(Json(res))
}

async fn agent_redeem_secret_by_name(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> FedResult<Response> {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let val = engine.resolve_agent_secret(&name, &ctx, ua).await?;
    Ok(secret_response(val))
}

#[derive(Deserialize)]
struct SiteQuery {
    site: Option<String>,
}

async fn agent_list_workers(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Query(q): Query<SiteQuery>,
) -> FedResult<Json<Value>> {
    let entries = engine
        .list_agent_workers(&ctx.conversation_address, &ctx.thread, q.site.as_deref())
        .await?;
    Ok(Json(serde_json::to_value(entries)?))
}

async fn agent_get_thread_status(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.get_agent_thread_status(&ctx.thread).await?))
}

async fn agent_spawn_reserve(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    Json(req): Json<ReserveAgentReq>,
) -> FedResult<(StatusCode, Json<Value>)> {
    let ikey = validate_idempotency_key_header(
        headers.get("idempotency-key").and_then(|v| v.to_str().ok()),
    )?;
    let actor = Actor {
        address: ctx.conversation_address.clone(),
        is_human: false,
        user_id: None,
    };
    let created = engine
        .reserve_agent_for_thread(
            &actor,
            &ctx.thread,
            ctx.post_seq,
            Some(ctx.wake_id.hyphenated().to_string()),
            ctx.hop_depth,
            ctx.read_only,
            ikey.as_deref(),
            req,
        )
        .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

// ---------------------------------------------------------------------------
// Peer v3 Endpoints (`/peer/v1/*`)
// ---------------------------------------------------------------------------

async fn peer_pair_receive(
    State(engine): State<FederationEngine>,
    peer: Option<Extension<VerifiedPeerInfo>>,
    body: String,
) -> FedResult<Json<Value>> {
    let p_site = peer.as_ref().map(|Extension(p)| p.site_id.as_str());
    let p_spiffe = peer.as_ref().map(|Extension(p)| p.spiffe_id.as_str());
    let p_td = peer.as_ref().map(|Extension(p)| p.trust_domain.as_str());
    let rec = engine
        .receive_peer_pair_request_raw(body.as_bytes(), p_site, p_spiffe, p_td)
        .await?;
    Ok(Json(serde_json::to_value(rec)?))
}

async fn peer_pair_ack(
    State(engine): State<FederationEngine>,
    peer: Option<Extension<VerifiedPeerInfo>>,
    body: String,
) -> FedResult<Json<Value>> {
    let p_site = peer.as_ref().map(|Extension(p)| p.site_id.as_str());
    let p_td = peer.as_ref().map(|Extension(p)| p.trust_domain.as_str());
    let rec = engine
        .apply_peer_pair_ack_raw(body.as_bytes(), p_site, p_td)
        .await?;
    Ok(Json(serde_json::to_value(rec)?))
}

macro_rules! peer_thread_handler {
    ($fn_name:ident, $method:ident) => {
        async fn $fn_name(
            State(engine): State<FederationEngine>,
            peer: Option<Extension<VerifiedPeerInfo>>,
            body: String,
        ) -> FedResult<Json<Value>> {
            let p_site = peer
                .as_ref()
                .map(|Extension(p)| p.site_id.as_str())
                .filter(|s| !s.is_empty());
            let (op, req_hash) = verify_incoming_thread_op(&engine, &body, p_site).await?;
            let receipt = engine.$method(op, &req_hash).await?;
            Ok(Json(serde_json::to_value(receipt)?))
        }
    };
}

peer_thread_handler!(peer_thread_invite, handle_peer_thread_invite);
peer_thread_handler!(peer_thread_decide, handle_peer_thread_decide);
peer_thread_handler!(peer_thread_submit, handle_peer_thread_submit);
peer_thread_handler!(peer_thread_changes, handle_peer_thread_changes);
peer_thread_handler!(peer_thread_sync, handle_peer_thread_sync);
peer_thread_handler!(peer_thread_workers, handle_peer_thread_workers);
peer_thread_handler!(peer_thread_provision, handle_peer_thread_provision);
peer_thread_handler!(peer_thread_control, handle_peer_thread_control);
peer_thread_handler!(peer_thread_wake, handle_peer_thread_wake);
peer_thread_handler!(peer_thread_run, handle_peer_thread_run);

async fn peer_worker_accounts_sync(
    State(engine): State<FederationEngine>,
    peer: Option<Extension<VerifiedPeerInfo>>,
    body: Bytes,
) -> FedResult<Json<Value>> {
    let p_site = peer.as_ref().map(|Extension(p)| p.site_id.as_str());
    Ok(Json(engine.receive_peer_slot_sync_raw(p_site, &body).await?))
}

// ---------------------------------------------------------------------------
// Admin Console Routes (`/admin/v1/*`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PeerReqFilter {
    status: Option<String>,
}

#[derive(Deserialize)]
struct PersonQuery {
    #[serde(default)]
    all: bool,
}

async fn list_people(
    State(engine): State<FederationEngine>,
    Query(query): Query<PersonQuery>,
) -> FedResult<Json<super::people::PersonList>> {
    super::people::list(&engine.db, engine.site_id(), query.all)
        .await
        .map(Json)
        .map_err(FedError::Internal)
}

async fn update_person(
    State(engine): State<FederationEngine>,
    Json(action): Json<super::people::PersonUpdate>,
) -> FedResult<Json<super::people::PersonChange>> {
    super::people::update(&engine.db, engine.site_id(), action)
        .await
        .map(Json)
        .map_err(|err| {
            if err.is::<sqlx::Error>() {
                FedError::Internal(err)
            } else {
                FedError::BadRequest(err.to_string())
            }
        })
}

async fn get_peer_request(
    State(engine): State<FederationEngine>,
    Path(request_id): Path<String>,
) -> FedResult<Json<super::peering::PeerRequestRecord>> {
    Ok(Json(engine.peer_request(&request_id).await?))
}

async fn list_peer_requests(
    State(engine): State<FederationEngine>,
    Query(q): Query<PeerReqFilter>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.list_peer_requests(q.status.as_deref()).await?,
    )?))
}

#[derive(Deserialize)]
struct PairReqBody {
    endpoint: String,
}

async fn local_initiate_peer_pair(
    State(engine): State<FederationEngine>,
    Json(body): Json<PairReqBody>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.initiate_peer_pairing(&body.endpoint).await?,
    )?))
}

async fn initiate_peer_pairing_req(
    State(engine): State<FederationEngine>,
    Json(body): Json<PairReqBody>,
) -> FedResult<Json<Value>> {
    local_initiate_peer_pair(State(engine), Json(body)).await
}

#[derive(Deserialize)]
struct PeerDecisionBody {
    approve: bool,
}

async fn decide_peer_request(
    State(engine): State<FederationEngine>,
    Path(request_id): Path<String>,
    Json(body): Json<PeerDecisionBody>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine
            .decide_peer_request(&request_id, body.approve)
            .await?,
    )?))
}

// ---------------------------------------------------------------------------
// Human Studio Handlers
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ActivityQuery {
    project_id: Option<String>,
}

async fn project_activity(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(query): Query<ActivityQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.project_activity(&actor, query.project_id.as_deref()).await?))
}

async fn update_thread_plan(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, thread_id)): Path<(String, String)>,
    Json(plan): Json<super::project_dashboard::ThreadPlan>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_thread_plan(&actor, &project_id, &thread_id, plan).await?))
}

async fn studio_bootstrap(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.get_studio_bootstrap(&actor).await?))
}

#[derive(Deserialize)]
struct SseQuery {
    after: Option<String>,
}

async fn studio_events_sse(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Query(q): Query<SseQuery>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let cursor = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .or(q.after.as_deref());
    let mut sub = StudioSubscription::open(&engine, cursor);
    let boot_id = engine.boot_id().to_string();
    let head = sub.head;
    let hello_seq = match sub.resume {
        Resume::Replay(seq) => seq,
        _ => head,
    };
    let resume_str = match sub.resume {
        Resume::Fresh => "fresh",
        Resume::Replay(_) => "replayed",
        Resume::Resync(_) => "resync",
    };
    let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(64);
    let eng_clone = engine.clone();
    let addr = actor.address.as_canonical();

    tokio::spawn(async move {
        eng_clone.record_human_sse_connect(&addr);
        // Subscribe before sampling so transitions during the handshake cannot be missed.
        let mut presence = eng_clone.subscribe_presence_events();
        let hello = Event::default()
            .event("hello")
            .id(format!("{boot_id}:{hello_seq}"))
            .data(
                json!({
                    "bootId": boot_id, "currentSeq": head, "resume": resume_str,
                    "onlineHumans": eng_clone.online_humans(),
                })
                .to_string(),
            );
        if tx.send(Ok(hello)).await.is_err() {
            eng_clone.record_human_sse_disconnect(&addr);
            return;
        }
        loop {
            let next_item = tokio::select! {
                _ = tx.closed() => break,
                update = presence.recv() => {
                    // Reconnect on overflow for a fresh presence snapshot and replay cursor.
                    let Ok((address, status)) = update else { break };
                    let event = Event::default()
                        .event("presence_updated")
                        .data(json!({ "address": address, "status": status }).to_string());
                    if tx.send(Ok(event)).await.is_err() {
                        break;
                    }
                    continue;
                }
                item = sub.next(&eng_clone) => item,
            };
            match next_item {
                Some(Delivery::Event(ev, audience)) => {
                    // Recheck current viewer rights before every delivery, including replay (Finding 4).
                    if !eng_clone.is_actor_authorized_for_event(&actor, &audience).await {
                        continue;
                    }
                    let sse = Event::default()
                        .event(&ev.kind)
                        .id(format!("{boot_id}:{}", ev.seq))
                        .data(serde_json::to_string(&ev).unwrap_or_else(|_| "{}".into()));
                    if tx.send(Ok(sse)).await.is_err() {
                        break;
                    }
                }
                Some(Delivery::Resync(reason)) => {
                    let cur_seq = sub.head;
                    let ev = Event::default()
                        .event("resync_required")
                        .id(format!("{boot_id}:{cur_seq}"))
                        .data(json!({
                            "reason": reason,
                            "bootId": boot_id,
                            "currentSeq": cur_seq,
                        }).to_string());
                    if tx.send(Ok(ev)).await.is_err() {
                        break;
                    }
                }
                None => break,
            }
        }
        eng_clone.record_human_sse_disconnect(&addr);
    });

    Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PredictCompleteReq {
    #[serde(default)]
    before: String,
    #[serde(default)]
    prefix: String,
}

async fn studio_predict_complete(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<PredictCompleteReq>,
) -> FedResult<Json<Value>> {
    let suggestion = engine
        .user_predict
        .complete(&actor.address.as_canonical(), &req.before, &req.prefix);
    match suggestion {
        Some(s) => Ok(Json(json!({ "suffix": s.suffix, "confidence": s.confidence }))),
        None => Ok(Json(json!({ "suffix": null, "confidence": 0.0 }))),
    }
}

async fn update_my_preferences(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpdatePreferencesReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_preferences(&actor, req).await?))
}

async fn list_approval_history(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_approval_history(&actor).await?)))
}

async fn get_activity_dashboard(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.get_activity_dashboard(&actor).await?))
}

async fn set_project_thread_pin(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(local_id): Path<String>,
    method: axum::http::Method,
) -> FedResult<Json<Value>> {
    let pinned = method == axum::http::Method::PUT;
    let mut tx = engine.db.begin_write().await?;
    let project_id = sqlx::query_scalar::<_, String>(
        "SELECT project_id FROM threads WHERE site_id = $1 AND home_site = $1
         AND local_id = $2 AND project_id IS NOT NULL",
    )
    .bind(engine.site_id())
    .bind(&local_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| FedError::NotFound("Project thread not found".into()))?;
    if !engine.get_project_permission_tx(&mut tx, &project_id, &actor).await?
        .is_some_and(|role| role.can_admin())
    {
        return Err(FedError::Forbidden("Project admin permission required".into()));
    }
    sqlx::query("UPDATE threads SET pinned = $2, pinned_at = $3, pinned_by = $4 WHERE local_id = $1")
        .bind(&local_id)
        .bind(pinned)
        .bind(pinned.then(|| chrono::Utc::now().to_rfc3339()))
        .bind(pinned.then(|| actor.address.as_canonical()))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    engine.publish_studio_event_with_audience(
        "thread_pinned", Some(&local_id), Some(&project_id), &json!({ "pinned": pinned }),
        super::EventAudience::Project(project_id.clone()),
    );
    Ok(Json(json!({ "pinned": pinned })))
}

async fn pin_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(tid): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.set_user_thread_pin(&actor, &tid, true).await?))
}

async fn unpin_user_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(tid): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.set_user_thread_pin(&actor, &tid, false).await?))
}

async fn create_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.upsert_thread_draft(&actor, None, req).await?))
}

async fn update_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(draft_id): Path<String>,
    Json(req): Json<UpsertDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.upsert_thread_draft(&actor, Some(&draft_id), req).await?))
}

#[derive(Deserialize)]
struct DraftVersionQuery {
    version: i64,
}

async fn delete_thread_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(draft_id): Path<String>,
    Query(query): Query<DraftVersionQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.delete_thread_draft(&actor, &draft_id, query.version).await?))
}

#[derive(Deserialize)]
struct DiscoverQuery {
    #[serde(default)]
    q: String,
}

async fn discover(
    State(engine): State<FederationEngine>,
    agent_ctx: Option<Extension<AttemptTokenContext>>,
    Query(q): Query<DiscoverQuery>,
) -> FedResult<Json<Value>> {
    if let Some(Extension(ctx)) = agent_ctx {
        return Ok(Json(Value::Array(
            engine.discover_participants_for_agent(&ctx.thread, &q.q).await?,
        )));
    }
    Ok(Json(serde_json::to_value(
        engine.discover(Some(q.q.as_str()).filter(|s| !s.trim().is_empty())).await?,
    )?))
}

async fn list_site_peers(State(engine): State<FederationEngine>) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.discover_sites(None).await?)?))
}

async fn publish_resource(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<PublishResourceRequest>,
) -> FedResult<Json<Value>> {
    if !engine.is_site_admin_async(&actor).await? {
        return Err(FedError::Forbidden("Site admin authority required".into()));
    }
    let rec = engine
        .publish_local_resource(
            &req.address,
            req.kind,
            &req.description,
            req.capabilities,
            true,
            req.hold_inbound,
        )
        .await?;
    Ok(Json(serde_json::to_value(rec)?))
}

async fn list_site_resources(State(engine): State<FederationEngine>) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.discover(None).await?)?))
}

async fn upsert_site_resource(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<UpsertSiteResource>,
) -> FedResult<Json<Value>> {
    if !engine.is_site_admin_async(&actor).await? {
        return Err(FedError::Forbidden("Site admin authority required".into()));
    }
    Ok(Json(serde_json::to_value(engine.upsert_site_resource(&req).await?)?))
}

async fn peer_health(
    State(engine): State<FederationEngine>,
    Path(site_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.check_site_health(&site_id).await)?))
}

// Projects & wikis
async fn list_studio_projects(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_projects(&actor).await?)))
}

async fn create_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateProjectReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.create_project(&actor, req).await?))
}

async fn get_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.get_project(&actor, &project_id).await?))
}

async fn update_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpdateProjectReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_project(&actor, &project_id, req).await?))
}

async fn list_studio_project_members(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_project_members(&actor, &project_id).await?)))
}

async fn upsert_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertMemberReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.upsert_project_member(&actor, &project_id, req).await?))
}

async fn list_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_project_wiki(&actor, Some(&project_id)).await?)))
}

async fn create_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
    Json(req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    let slug = req
        .slug
        .clone()
        .unwrap_or_else(|| req.title.to_ascii_lowercase().replace(' ', "-"));
    Ok(Json(engine.upsert_wiki_page(&actor, &project_id, &slug, req).await?))
}

async fn upsert_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, slug)): Path<(String, String)>,
    Json(req): Json<UpsertWikiPageReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.upsert_wiki_page(&actor, &project_id, &slug, req).await?))
}

async fn list_global_wikis(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_project_wiki(&actor, None).await?)))
}

// Threads
async fn list_studio_threads(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_studio_threads(&actor).await?)))
}

async fn create_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Json(req): Json<CreateThreadReq>,
) -> FedResult<Json<Value>> {
    let ikey = validate_idempotency_key_header(
        headers.get("idempotency-key").and_then(|v| v.to_str().ok()),
    )?;
    Ok(Json(
        engine
            .create_studio_thread_idempotent(&actor, req, ikey.as_deref())
            .await?,
    ))
}

#[derive(Deserialize)]
struct ThreadDetailQuery {
    #[serde(default)]
    include_folded: bool,
    before: Option<i64>,
    after: Option<i64>,
    limit: Option<i64>,
}

async fn get_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Query(q): Query<ThreadDetailQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine
            .get_studio_thread_detail(&actor, &thread_id, q.include_folded)
            .await?,
    ))
}

async fn update_studio_thread(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateThreadReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_studio_thread(&actor, &thread_id, req).await?))
}

async fn list_thread_invitations(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&tref, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let rows = sqlx::query(
        "SELECT invitation_id, invitee_address, inviter_address, role, status, expires_at, created_at
         FROM thread_invitations WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
         ORDER BY created_at DESC",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_all(engine.db.pool())
    .await?;
    let list: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            json!({
                "invitationId": r.get::<String, _>(0),
                "invitee": r.get::<String, _>(1),
                "inviter": r.get::<String, _>(2),
                "role": r.get::<String, _>(3),
                "status": r.get::<String, _>(4),
                "expiresAt": r.get::<Option<String>, _>(5),
                "createdAt": r.get::<String, _>(6),
            })
        })
        .collect();
    Ok(Json(Value::Array(list)))
}

async fn create_thread_invitation(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<CreateInvitationReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.create_invitation(&actor, &thread_id, req).await?))
}

async fn decide_thread_invitation(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, inv_id)): Path<(String, String)>,
    Json(req): Json<DecideInvitationReq>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    Ok(Json(
        engine
            .decide_invitation_scoped(&actor, Some(&tref), &inv_id, &req.decision)
            .await?,
    ))
}

async fn list_my_invitations(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.list_invitations_for_actor(&actor).await?)))
}

async fn decide_my_invitation(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(inv_id): Path<String>,
    Json(req): Json<DecideInvitationReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.decide_invitation(&actor, &inv_id, &req.decision).await?))
}

async fn upsert_thread_participant(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, addr)): Path<(String, String)>,
    Json(req): Json<UpdateParticipantReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.upsert_thread_participant(&actor, &thread_id, &addr, req).await?))
}

async fn remove_thread_participant(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.remove_thread_participant(&actor, &thread_id, &addr).await?))
}

async fn list_studio_posts(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Query(q): Query<ThreadDetailQuery>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&tref, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let mut posts = engine
        .studio_post_page(&tref, q.before, q.after, q.limit.unwrap_or(50), q.include_folded)
        .await?;
    engine
        .decorate_posts_with_viewer_receipts(&tref, &actor.address, &mut posts)
        .await?;
    Ok(Json(serde_json::to_value(posts)?))
}

#[derive(Deserialize, Default)]
struct StudioPostQuery {
    #[serde(default)]
    chain: bool,
    #[serde(default)]
    replies: bool,
    #[serde(default, alias = "includeFolded")]
    include_folded: bool,
}

async fn get_studio_post(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, seq)): Path<(String, i64)>,
    Query(q): Query<StudioPostQuery>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&tref, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let view = engine
        .get_agent_post_view(&tref, seq, q.chain, q.replies, q.include_folded)
        .await?;
    Ok(Json(view))
}

async fn list_thread_fuse_drafts(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.list_fuse_drafts(&actor, &thread_id).await?,
    )?))
}

async fn create_studio_post(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<SubmitPostReq>,
) -> FedResult<Json<Value>> {
    let ikey = validate_idempotency_key_header(
        headers.get("idempotency-key").and_then(|v| v.to_str().ok()),
    )?;
    Ok(Json(
        engine
            .submit_studio_post_idempotent(&actor, &thread_id, req, None, 0, ikey.as_deref())
            .await?,
    ))
}

async fn edit_studio_post(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, seq)): Path<(String, i64)>,
    headers: HeaderMap,
    Json(req): Json<EditPostReq>,
) -> FedResult<Json<Value>> {
    let ikey = validate_idempotency_key_header(
        headers.get("idempotency-key").and_then(|v| v.to_str().ok()),
    )?;
    Ok(Json(
        engine
            .edit_studio_post_idempotent(&actor, &thread_id, seq, req, ikey.as_deref())
            .await?,
    ))
}

async fn create_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<CreateFuseDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.create_fuse_draft(&actor, &thread_id, req).await?))
}

async fn update_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<UpdateFuseDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_fuse_draft(&actor, &thread_id, &draft_id, req).await?))
}

async fn revise_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<ReviseFuseDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.revise_fuse_draft(&actor, &thread_id, &draft_id, req).await?))
}

async fn commit_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
    Json(req): Json<CommitFuseDraftReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.commit_fuse_draft(&actor, &thread_id, &draft_id, req).await?))
}

async fn discard_thread_fuse_draft(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, draft_id)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.discard_fuse_draft(&actor, &thread_id, &draft_id).await?))
}

async fn update_thread_summary(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<UpdateSummaryReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_thread_summary(&actor, &thread_id, req).await?))
}

async fn refresh_thread_summary(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.refresh_thread_summary(&actor, &thread_id).await?))
}

async fn set_thread_summary_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<SetSummaryAgentReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.set_thread_summary_agent(&actor, &thread_id, req).await?))
}

#[derive(Deserialize)]
struct SteerRunBody {
    #[serde(alias = "postSeq")]
    post_seq: u64,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct CancelRunBody {
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Deserialize, Default)]
struct ReconcileRunBody {
    #[serde(default)]
    outcome: Option<crate::federation::types::TurnOutcome>,
    #[serde(default, alias = "reason")]
    summary: Option<String>,
}

async fn steer_studio_run(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    Json(body): Json<SteerRunBody>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine
            .control_thread_run_with_outcome(
                &actor,
                &thread_id,
                &run_id,
                "steer",
                Some(body.post_seq),
                body.reason.as_deref(),
                None,
            )
            .await?,
    ))
}

async fn cancel_studio_run(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    body: Option<Json<CancelRunBody>>,
) -> FedResult<Json<Value>> {
    let reason = body.and_then(|Json(b)| b.reason);
    Ok(Json(
        engine
            .control_thread_run_with_outcome(
                &actor,
                &thread_id,
                &run_id,
                "cancel",
                None,
                reason.as_deref(),
                None,
            )
            .await?,
    ))
}

async fn reconcile_studio_run(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, run_id)): Path<(String, String)>,
    body: Option<Json<ReconcileRunBody>>,
) -> FedResult<Json<Value>> {
    let (outcome, summary) = match body {
        Some(Json(b)) => (b.outcome, b.summary),
        None => (None, None),
    };
    Ok(Json(
        engine
            .control_thread_run_with_outcome(
                &actor,
                &thread_id,
                &run_id,
                "reconcile",
                None,
                summary.as_deref(),
                outcome,
            )
            .await?,
    ))
}

// Workers, agents, spawn requests
async fn list_thread_workers(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let (_, thread) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&thread, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let workers = engine.list_agent_workers(&actor.address, &thread, None).await?;
    Ok(Json(serde_json::to_value(workers)?))
}

async fn list_studio_workers(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(Value::Array(engine.studio_worker_catalog(&actor).await?)))
}

async fn spawn_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<SpawnAgentDirectReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.spawn_direct_agent(&actor, req).await?))
}

async fn archive_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.archive_or_delete_agent(&actor, &addr, true, false).await?))
}

async fn unarchive_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.archive_or_delete_agent(&actor, &addr, false, false).await?))
}

async fn delete_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.archive_or_delete_agent(&actor, &addr, true, true).await?))
}

// Execution Gate & shares
#[derive(Deserialize)]
struct HoldsQuery {
    status: Option<String>,
}

async fn list_holds(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<HoldsQuery>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.list_execution_holds(&actor, q.status.as_deref()).await?,
    )?))
}

async fn decide_hold(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(hold_id): Path<Uuid>,
    Json(req): Json<HoldDecisionRequest>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.decide_execution_hold(&actor, hold_id, req).await?,
    )?))
}

async fn get_studio_gate_policy(State(engine): State<FederationEngine>) -> FedResult<Json<Value>> {
    Ok(Json(engine.get_gate_policy().await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GatePolicyPatch {
    gate_cross_harness: Option<bool>,
    gate_cross_site: Option<bool>,
}

async fn update_studio_gate_policy(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<GatePolicyPatch>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine
            .update_gate_policy(&actor, req.gate_cross_harness, req.gate_cross_site)
            .await?,
    ))
}

async fn list_resource_shares(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.list_resource_shares(&actor).await?,
    )?))
}

async fn create_resource_share(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<Value>,
) -> FedResult<Json<Value>> {
    let resource = Address::from_str(
        body.get("resourceAddress")
            .or_else(|| body.get("resource_address"))
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing resourceAddress".into()))?,
    )?;
    let grantee = Address::from_str(
        body.get("granteeAddress")
            .or_else(|| body.get("grantee_address"))
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::BadRequest("Missing granteeAddress".into()))?,
    )?;
    let policy = body.get("policy").and_then(Value::as_str).unwrap_or("always_ask");
    Ok(Json(serde_json::to_value(
        engine.set_resource_share_policy(&actor, &resource, &grantee, policy).await?,
    )?))
}

async fn set_resource_share_policy(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(body): Json<Value>,
) -> FedResult<Json<Value>> {
    create_resource_share(State(engine), Extension(actor), Json(body)).await
}

async fn delete_resource_share(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(share_id): Path<String>,
) -> FedResult<Json<Value>> {
    engine.revoke_resource_share(&actor, &share_id).await?;
    Ok(Json(json!({ "deleted": true })))
}

// Local thread workspace files (authorized BEFORE workspace allocation; UUIDv4 + openat2 + serialized Git/ETag)
async fn admin_run_offline_gc(State(engine): State<FederationEngine>) -> FedResult<Json<Value>> {
    let report = engine.run_offline_gc().await?;
    Ok(Json(
        serde_json::to_value(report).map_err(|e| FedError::Internal(e.into()))?,
    ))
}

async fn delete_studio_project(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project_id): Path<String>,
) -> FedResult<Json<Value>> {
    let mut tx = engine.db.begin_write().await?;
    let creator: Option<String> = sqlx::query_scalar(
        "SELECT creator FROM projects WHERE site_id = $1 AND id = $2",
    )
    .bind(engine.site_id())
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let creator = creator.ok_or_else(|| FedError::NotFound(format!("Project '{project_id}' not found")))?;
    let is_admin = engine.is_site_admin_tx(&mut tx, &actor).await?;
    if !creator.eq_ignore_ascii_case(&actor.address.as_canonical()) && !is_admin {
        return Err(FedError::Forbidden("Only project owner or admin may delete project".into()));
    }
    sqlx::query(
        "UPDATE threads SET project_id = NULL, pinned = 0, pinned_at = NULL, pinned_by = NULL
         WHERE site_id = $1 AND home_site = $1 AND project_id = $2",
    )
    .bind(engine.site_id())
    .bind(&project_id)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM projects WHERE site_id = $1 AND id = $2")
        .bind(engine.site_id())
        .bind(&project_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
struct ProjectMemberPatch {
    permission: String,
}

async fn update_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, addr)): Path<(String, String)>,
    Json(patch): Json<ProjectMemberPatch>,
) -> FedResult<Json<Value>> {
    let req = UpsertMemberReq { address: addr, permission: patch.permission };
    upsert_studio_project_member(State(engine), Extension(actor), Path(project_id), Json(req)).await
}

async fn delete_studio_project_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let mut tx = engine.db.begin_write().await?;
    let creator: Option<String> = sqlx::query_scalar(
        "SELECT creator FROM projects WHERE site_id = $1 AND id = $2",
    )
    .bind(engine.site_id())
    .bind(&project_id)
    .fetch_optional(&mut *tx)
    .await?;
    let creator = creator.ok_or_else(|| FedError::NotFound(format!("Project '{project_id}' not found")))?;
    if creator.eq_ignore_ascii_case(&addr) {
        return Err(FedError::Forbidden("Cannot remove project creator".into()));
    }
    let perm = engine
        .get_project_permission_tx(&mut *tx, &project_id, &actor)
        .await?;
    let authorized = perm.is_some_and(|r| r.can_admin())
        || addr.eq_ignore_ascii_case(&actor.address.as_canonical());
    if !authorized {
        return Err(FedError::Forbidden(
            "Only project owner, project admin, site admin, or the member may remove membership".into(),
        ));
    }
    sqlx::query(
        "DELETE FROM project_members WHERE project_id = $1 AND LOWER(address) = LOWER($2)",
    )
    .bind(&project_id)
    .bind(&addr)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE project_thread_plans SET owner = NULL
         WHERE project_id = $1 AND lower(owner) = lower($2)",
    )
    .bind(&project_id)
    .bind(&addr)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    engine.publish_studio_event_with_audience(
        "project_member_updated", None, Some(&project_id), &json!({}),
        super::EventAudience::Project(project_id.clone()),
    );
    Ok(Json(json!({ "deleted": true })))
}

async fn delete_project_wiki(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((project_id, slug)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let mut conn = engine.db.pool().acquire().await?;
    let creator: Option<String> = sqlx::query_scalar(
        "SELECT creator FROM projects WHERE site_id = $1 AND id = $2",
    )
    .bind(engine.site_id())
    .bind(&project_id)
    .fetch_optional(&mut *conn)
    .await?;
    let creator = creator.ok_or_else(|| FedError::NotFound(format!("Project '{project_id}' not found")))?;
    let member_perm: Option<String> = sqlx::query_scalar(
        "SELECT permission FROM project_members WHERE project_id = $1 AND LOWER(address) = LOWER($2)",
    )
    .bind(&project_id)
    .bind(actor.address.as_canonical())
    .fetch_optional(&mut *conn)
    .await?;
    drop(conn);
    let is_admin = engine.is_site_admin_async(&actor).await?;
    let authorized = is_admin
        || creator.eq_ignore_ascii_case(&actor.address.as_canonical())
        || matches!(member_perm.as_deref(), Some("admin") | Some("talk"));
    if !authorized {
        return Err(FedError::Forbidden(
            "Only project owner, admin/talk member, or site admin may delete wiki pages".into(),
        ));
    }
    sqlx::query(
        "DELETE FROM project_wiki WHERE project_id = $1 AND slug = $2",
    )
    .bind(&project_id)
    .bind(&slug)
    .execute(engine.db.pool())
    .await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn withdraw_thread_invitation(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, invitation_id)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let mut tx = engine.db.begin_write().await?;
    let role = engine.get_actor_thread_role_tx(&mut tx, &tref, &actor).await?;
    if tref.home_site != engine.site_id() {
        let (mid, _) = role.filter(|(_, r)| r.can_admin())
            .ok_or_else(|| FedError::Forbidden("Thread admin required".into()))?;
        let op = super::types::ThreadOpPayload {
            version: super::types::PROTOCOL_VERSION,
            operation_id: super::types::new_uuid_v4(),
            origin_site: engine.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref,
            actor: Some(actor.address),
            membership_id: Some(super::db::parse_uuid(&mid)?),
            kind: "invitation_withdraw".into(),
            issued_at: chrono::Utc::now(),
            body: json!({ "invitation_id": invitation_id }),
        };
        let signed = engine.enqueue_peer_op_tx(&mut tx, "/threads/submit", op).await?;
        tx.commit().await?;
        let receipt = engine.send_signed_peer_op("/threads/submit", &signed).await?;
        if receipt.payload.status != "committed" {
            return Err(FedError::conflict("Withdrawal not confirmed by home"));
        }
        return Ok(Json(json!({ "deleted": true })));
    }
    let inviter: String = sqlx::query_scalar(
        "SELECT inviter_address FROM thread_invitations
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(&invitation_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| FedError::NotFound(format!("Invitation '{invitation_id}' not found")))?;
    if !role.is_some_and(|(_, r)| r.can_admin())
        && !inviter.eq_ignore_ascii_case(&actor.address.as_canonical())
        && !engine.is_site_admin_tx(&mut tx, &actor).await?
    {
        return Err(FedError::Forbidden("Invitation withdrawal requires admin or inviter authority".into()));
    }
    let mut pending = super::post_commit::PostCommitEffects::default();
    engine.withdraw_invitation_tx(&mut tx, &mut pending, &tref, &invitation_id).await?;
    pending.commit(&engine, tx).await?;
    engine.notify_outbox();
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize, Default)]
struct MarkReadBody {
    #[serde(default, alias = "upToSeq")]
    up_to_seq: Option<i64>,
}

async fn write_read_watermark(
    tx: &mut sqlx::SqliteConnection,
    site: &str,
    home_site: &str,
    thread_id: &str,
    viewer_lc: &str,
    up_to: i64,
    now: &str,
) -> FedResult<()> {
    sqlx::query(
        "INSERT INTO user_thread_read_watermarks (site_id, home_site, thread_id, viewer_address, read_up_to_seq, updated_at)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (site_id, home_site, thread_id, viewer_address)
         DO UPDATE SET read_up_to_seq = MAX(read_up_to_seq, excluded.read_up_to_seq), updated_at = excluded.updated_at",
    )
    .bind(site)
    .bind(home_site)
    .bind(thread_id)
    .bind(viewer_lc)
    .bind(up_to)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE user_post_receipts SET unread = 0, read_at = $5
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
           AND LOWER(viewer_address) = $4 AND post_seq <= $6",
    )
    .bind(site)
    .bind(home_site)
    .bind(thread_id)
    .bind(viewer_lc)
    .bind(now)
    .bind(up_to)
    .execute(&mut *tx)
    .await?;
    Ok(())
}

async fn mark_thread_read(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    body: Option<Json<MarkReadBody>>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&tref, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let cur_seq: i64 = sqlx::query_scalar(
        "SELECT current_seq FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_optional(engine.db.pool())
    .await?
    .unwrap_or(0);
    let up_to = body
        .and_then(|Json(b)| b.up_to_seq)
        .map(|s| s.max(0).min(cur_seq))
        .unwrap_or(cur_seq);
    let mut tx = engine.db.begin_write().await?;
    write_read_watermark(
        &mut tx, engine.site_id(), &tref.home_site, &tref.thread_id,
        &actor.address.as_canonical().to_ascii_lowercase(), up_to, &chrono::Utc::now().to_rfc3339(),
    ).await?;
    tx.commit().await?;
    Ok(Json(json!({ "ok": true, "readUpToSeq": up_to })))
}

async fn mark_mention_handled(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, seq)): Path<(String, i64)>,
) -> FedResult<Json<Value>> {
    let (_lid, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine.get_actor_thread_role_pool(&tref, &actor).await?.is_none() {
        return Err(FedError::Forbidden("Not a member of this thread".into()));
    }
    let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO user_post_receipts (site_id, home_site, thread_id, post_seq, viewer_address, unread, unhandled_mention, read_at, mention_handled_at)
         VALUES ($1, $2, $3, $4, $5, 0, 0, $6, $6)
         ON CONFLICT (site_id, home_site, thread_id, post_seq, viewer_address)
         DO UPDATE SET unread = 0, read_at = COALESCE(read_at, $6), unhandled_mention = 0, mention_handled_at = $6",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(seq)
    .bind(&viewer_lc)
    .bind(&now)
    .execute(engine.db.pool())
    .await?;
    Ok(Json(json!({ "ok": true, "seq": seq })))
}

#[derive(Deserialize, Default)]
struct MarkAllReadBody {
    #[serde(default)]
    watermarks: Option<std::collections::HashMap<String, i64>>,
}

async fn mark_all_threads_read(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    body: Option<Json<MarkAllReadBody>>,
) -> FedResult<Json<Value>> {
    let watermarks = body.and_then(|Json(b)| b.watermarks);
    let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
    let now = chrono::Utc::now().to_rfc3339();
    let threads = engine.list_studio_threads(&actor).await?;
    let mut tx = engine.db.begin_write().await?;
    for th in threads {
        let (Some(lid), Some(hs), Some(tid), Some(cur_seq)) = (
            th.get("id").and_then(Value::as_str),
            th.get("homeSite").and_then(Value::as_str),
            th.get("threadId").and_then(Value::as_str),
            th.get("currentSeq").and_then(Value::as_i64),
        ) else {
            continue;
        };
        let up_to = match &watermarks {
            None => cur_seq,
            Some(bounds) => match bounds.get(lid) {
                Some(seq) => (*seq).clamp(0, cur_seq),
                None => continue,
            },
        };
        if up_to > 0 {
            write_read_watermark(&mut tx, engine.site_id(), hs, tid, &viewer_lc, up_to, &now).await?;
        }
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn handle_all_mentions(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    body: Option<Json<MarkAllReadBody>>,
) -> FedResult<Json<Value>> {
    let watermarks = body.and_then(|Json(b)| b.watermarks);
    let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
    let now = chrono::Utc::now().to_rfc3339();
    let threads = engine.list_studio_threads(&actor).await?;
    let mut tx = engine.db.begin_write().await?;
    for th in threads {
        let (Some(lid), Some(hs), Some(tid), Some(cur_seq)) = (
            th.get("id").and_then(Value::as_str),
            th.get("homeSite").and_then(Value::as_str),
            th.get("threadId").and_then(Value::as_str),
            th.get("currentSeq").and_then(Value::as_i64),
        ) else {
            continue;
        };
        let up_to = match &watermarks {
            None => cur_seq,
            Some(bounds) => match bounds.get(lid) {
                Some(seq) => (*seq).clamp(0, cur_seq),
                None => continue,
            },
        };
        if let Some(arr) = th.get("unhandledMentionSeqs").and_then(Value::as_array) {
            for seq_val in arr {
                if let Some(seq) = seq_val.as_i64().filter(|seq| *seq <= up_to) {
                    sqlx::query(
                        "INSERT INTO user_post_receipts (site_id, home_site, thread_id, post_seq, viewer_address, unread, unhandled_mention, read_at, mention_handled_at)
                         VALUES ($1, $2, $3, $4, $5, 0, 0, $6, $6)
                         ON CONFLICT (site_id, home_site, thread_id, post_seq, viewer_address)
                         DO UPDATE SET unread = 0, read_at = COALESCE(read_at, $6), unhandled_mention = 0, mention_handled_at = $6",
                    )
                    .bind(engine.site_id())
                    .bind(hs)
                    .bind(tid)
                    .bind(seq)
                    .bind(&viewer_lc)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
    }
    tx.commit().await?;
    Ok(Json(json!({ "ok": true })))
}

async fn update_studio_agent(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(addr): Path<String>,
    Json(body): Json<Value>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.update_studio_agent(&actor, &addr, body).await?))
}

#[derive(Deserialize)]
struct FramesQuery {
    attempt_id: Option<uuid::Uuid>,
    #[serde(default)]
    after_seq: u64,
}

async fn check_turn_viewer_access(
    engine: &FederationEngine,
    actor: &Actor,
    turn_id: uuid::Uuid,
) -> FedResult<()> {
    let row = sqlx::query(
        "SELECT home_site, thread_id FROM turns WHERE site_id = $1 AND id = $2",
    )
    .bind(engine.site_id())
    .bind(turn_id.hyphenated().to_string())
    .fetch_optional(engine.db.pool())
    .await?
    .ok_or_else(|| FedError::NotFound(format!("Turn '{turn_id}' not found")))?;
    let tref = crate::federation::types::ThreadRef {
        home_site: row.get(0),
        thread_id: row.get(1),
    };
    if engine.get_actor_thread_role_pool(&tref, actor).await?.is_none() {
        return Err(FedError::Forbidden(
            "Not authorized to inspect this turn's debug frames or activities".into(),
        ));
    }
    Ok(())
}

async fn get_turn_frames_http(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<uuid::Uuid>,
    Query(q): Query<FramesQuery>,
) -> FedResult<Json<Value>> {
    check_turn_viewer_access(&engine, &actor, turn_id).await?;
    Ok(Json(serde_json::to_value(
        engine.get_attempt_frames(turn_id, q.attempt_id, q.after_seq).await?,
    )?))
}

async fn get_turn_activities_http(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(turn_id): Path<uuid::Uuid>,
) -> FedResult<Json<Value>> {
    check_turn_viewer_access(&engine, &actor, turn_id).await?;
    Ok(Json(Value::Array(
        engine.get_turn_activities(turn_id).await?,
    )))
}


// Worker accounts & teams
async fn list_studio_worker_accounts(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.list_worker_account_slots(&actor).await?,
    )?))
}

async fn start_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<StartLoginSessionReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.start_worker_login_session(&actor, req).await?,
    )?))
}

async fn get_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.get_worker_login_session(&actor, &login_id).await?,
    )?))
}

async fn submit_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
    Json(req): Json<SubmitLoginSessionReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.submit_worker_login_session(&actor, &login_id, req).await?,
    )?))
}

async fn cancel_studio_worker_login_session(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(login_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.cancel_worker_login_session(&actor, &login_id).await?,
    )?))
}

async fn update_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
    Json(req): Json<UpdateWorkerAccountReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.update_worker_account_slot(&actor, &slot_id, req).await?,
    )?))
}

async fn logout_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.logout_worker_account_slot(&actor, &slot_id).await?,
    )?))
}

async fn probe_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(engine.probe_worker_account_slot(&actor, &slot_id).await?))
}

async fn borrow_studio_worker_account(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(slot_id): Path<String>,
    Json(req): Json<BorrowWorkerAccountReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(
        engine.request_borrow_worker_account_slot(&actor, &slot_id, req).await?,
    ))
}

async fn list_studio_teams(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.list_studio_teams(&actor).await?)?))
}

async fn create_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateTeamReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.create_studio_team(&actor, req).await?)?))
}

async fn update_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
    Json(req): Json<UpdateTeamReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.update_studio_team(&actor, &team_id, req).await?,
    )?))
}

async fn delete_studio_team(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
) -> FedResult<Json<Value>> {
    engine.delete_studio_team(&actor, &team_id).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn upsert_studio_team_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(team_id): Path<String>,
    Json(req): Json<UpsertTeamMemberReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.upsert_studio_team_member(&actor, &team_id, req).await?,
    )?))
}

async fn remove_studio_team_member(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((team_id, addr)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.remove_studio_team_member(&actor, &team_id, &addr).await?,
    )?))
}

// Cronjobs & secrets
async fn list_cronjobs(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.list_cronjobs(&actor).await?)?))
}

async fn create_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateCronjobReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.create_cronjob(&actor, req).await?)?))
}

async fn get_cronjob_detail(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.get_cronjob_detail(&actor, &job_id).await?)?))
}

async fn update_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
    Json(req): Json<UpdateCronjobReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.update_cronjob(&actor, &job_id, req).await?)?))
}

async fn delete_cronjob(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
) -> FedResult<Json<Value>> {
    engine.delete_cronjob(&actor, &job_id).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn run_cronjob_now(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(job_id): Path<String>,
    body: Option<Json<RunCronjobNowReq>>,
) -> FedResult<Json<Value>> {
    let req = body.map(|Json(b)| b).unwrap_or_default();
    Ok(Json(serde_json::to_value(engine.run_cronjob_now(&actor, &job_id, req).await?)?))
}

async fn list_my_secrets(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.list_user_secrets(&actor).await?)?))
}

async fn create_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<CreateUserSecretReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.create_user_secret(&actor, req).await?)?))
}

async fn update_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
    Json(req): Json<UpdateUserSecretReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.update_user_secret(&actor, &secret_id, req).await?,
    )?))
}

async fn delete_my_secret(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
) -> FedResult<Json<Value>> {
    engine.delete_user_secret(&actor, &secret_id).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn mint_my_secret_leases(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<MintSecretLeasesReq>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.mint_secret_leases(&actor, req).await?)?))
}

async fn get_my_secret_accesses(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(secret_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(
        engine.get_user_secret_access_detail(&actor, &secret_id).await?,
    )?))
}

async fn revoke_my_secret_lease(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(lease_id): Path<String>,
) -> FedResult<Json<Value>> {
    Ok(Json(serde_json::to_value(engine.revoke_secret_lease(&actor, &lease_id).await?)?))
}

async fn thread_secret_grants(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Vec<Value>>> {
    Ok(Json(engine.list_thread_secret_grants(&actor, &thread_id).await?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SecretSites {
    expected_secret_version: i64,
    allowed_sites: Vec<String>,
    #[serde(default)]
    expected_allowed_sites: Vec<String>,
}

async fn set_secret_sites(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(id): Path<String>,
    Json(input): Json<SecretSites>,
) -> FedResult<StatusCode> {
    engine.set_secret_sites(
        &actor, &id, input.allowed_sites, input.expected_allowed_sites, input.expected_secret_version,
    ).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn peer_thread_secret(
    State(engine): State<FederationEngine>,
    peer: Option<Extension<VerifiedPeerInfo>>,
    body: String,
) -> FedResult<Response> {
    let Extension(peer) = peer.filter(|p| !p.spiffe_id.is_empty())
        .ok_or_else(|| FedError::Forbidden("Verified SPIFFE mTLS peer required".into()))?;
    let (op, hash) = verify_incoming_thread_op(&engine, &body, Some(&peer.site_id)).await?;
    let val = engine.redeem_peer_secret(op, &hash, &peer.trust_domain).await?;
    Ok(secret_response(val))
}

fn secret_response(mut value: zeroize::Zeroizing<String>) -> Response {
    Response::builder()
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .body(Body::from(std::mem::take(&mut *value)))
        .unwrap()
}
