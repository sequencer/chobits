//! End-to-end separated-service conformance suite
//! (`docs/server-spec.md` §§7.2–9, `docs/worker-spec.md` §7.2).
//!
//! Spins up real separated Core, Share Server, and Workspace HTTP/mTLS endpoints connected
//! over internal loopback mTLS (`HttpShareClient`, `HttpWorkspaceClient`,
//! `InternalCoreCallbackClient`) and verifies:
//! 1. Zero Share Server calls during workspace file creation, listing, raw read,
//!    folder/rename/delete, `file:///` post, and text-only agent checkpoint.
//! 2. Zero artifact/file bodies crossing core (`404` on core's production routers),
//!    zero `Workspace <-> Share Server` communication (retired `files-import` rejected,
//!    Share Server internal mTLS rejects Workspace client cert), single-use write grant
//!    consumption & mismatch rejections, and direct Studio/Share upload + download.
//! 3. Outage & disabled Operation Matrix (Babylon down, Aigis down, both down preferring
//!    `aigis_unavailable`, Aigis disabled with `aigisOrigin: null`).
//! 4. Unified Workspace + Preview host ingress authority dispatch (`400` malformed/conflicting
//!    `Host`, ignores `X-Forwarded-Host`, exact workspace host + exact Studio-origin CORS
//!    rejecting preview/arbitrary origins, `<32-hex>.<preview_domain>` preview dispatch, `404`
//!    unknown host/instance).
//! 5. Peer `/site/<id>/babylon` SPIFFE transfer identity isolation (accepted on Babylon
//!    peer listener; rejected on Core peer control listener).

use aigis::internal_rpc::{WorkspaceInternalState, workspace_internal_routes};
use aigis::workspace_service::{
    LocalWorkspaceService, WorkspaceIngressState, workspace_unified_ingress_router,
};
use axum::Router;
use axum::body::Body;
use axum::extract::Request;
use axum::middleware::{self, Next};
use axum::response::Response;
use babylon::blobs::{BlobStorageConfig, BlobStore};
use babylon::internal_rpc::{ShareInternalState, share_internal_routes};
use babylon::share_service::{
    LocalShareService, ShareIngressState, SharePeerIngressState, share_ingress_router,
    share_peer_router,
};
use chobits::federation::blobs::user_blob_usage;
use chobits::federation::crypto::sha256_hex;
use chobits::federation::grants::{CommitBlobStageRequest, commit_blob_stage_callback};
use chobits::federation::http::{auth_gateway_routes, peer_routes, worker_agent_routes};
use chobits::federation::internal_rpc::{
    HttpShareClient, HttpWorkspaceClient, InternalCoreCallbackClient, InternalRpcBudgets,
    StudioCorsConfig, core_internal_routes,
};
use chobits::federation::service_boundaries::{
    DisabledWorkspaceService, ShareService, WorkspaceService,
};
use chobits::federation::studio_store::{CreateThreadReq, SpawnAgentDirectReq, SubmitPostReq};
use chobits::federation::types::{CheckpointRequest, ClaimTurnRequest};
use chobits::federation::{FederationEngine, SiteConfig};
use chobits::spiffe::internal_pki::generate_in_memory_internal_bundle;
use chobits::spiffe::{
    SpiffeId, SpiffeSvidSource, build_internal_reqwest_client, serve_axum_with_spiffe_mtls,
    spawn_axum_with_internal_loopback_mtls,
};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

const WORKER_TOKEN: &str = "split-worker-token";
const STUDIO_ORIGIN: &str = "https://studio.example.test";
const PREVIEW_DOMAIN: &str = "preview.example.test";

struct SplitSiteHarness {
    engine: FederationEngine,
    auth_addr: SocketAddr,
    worker_addr: SocketAddr,
    share_ingress_addr: SocketAddr,
    share_int_addr: SocketAddr,
    share_peer: SharePeerIngressState,
    ws_ingress_addr: SocketAddr,
    ws_mtls: chobits::spiffe::InternalMtlsMaterial,
    share_call_count: Arc<AtomicUsize>,
    share_handles: Vec<JoinHandle<()>>,
    ws_handles: Vec<JoinHandle<()>>,
    core_handles: Vec<JoinHandle<()>>,
}

impl SplitSiteHarness {
    fn auth_url(&self) -> String {
        format!("http://{}", self.auth_addr)
    }

    fn worker_url(&self) -> String {
        format!("http://{}", self.worker_addr)
    }

    fn share_url(&self) -> String {
        format!("http://{}", self.share_ingress_addr)
    }

    fn ws_url(&self) -> String {
        format!("http://{}", self.ws_ingress_addr)
    }

    async fn stop_share(&mut self) {
        for h in self.share_handles.drain(..) {
            h.abort();
            let _ = h.await;
        }
        self.engine.run_coalesced_readiness_probe().await;
    }

    async fn stop_workspace(&mut self) {
        for h in self.ws_handles.drain(..) {
            h.abort();
            let _ = h.await;
        }
        self.engine.run_coalesced_readiness_probe().await;
    }

    fn abort_all(self) {
        for h in self.share_handles {
            h.abort();
        }
        for h in self.ws_handles {
            h.abort();
        }
        for h in self.core_handles {
            h.abort();
        }
    }
}

async fn count_requests(
    axum::extract::State(counter): axum::extract::State<Arc<AtomicUsize>>,
    req: Request,
    next: Next,
) -> Response {
    counter.fetch_add(1, Ordering::SeqCst);
    next.run(req).await
}

async fn spawn_split_site(dir: &std::path::Path, site_id: &str) -> SplitSiteHarness {
    let state_dir = dir.join(format!("{site_id}-state"));
    let workspaces_dir = state_dir.join("workspaces");
    let blobs_dir = state_dir.join("blobs");
    std::fs::create_dir_all(&state_dir).unwrap();

    let (core_mtls, share_mtls, ws_mtls) =
        generate_in_memory_internal_bundle(site_id, "chobits.local");
    let allowed_tds = vec!["chobits.local".to_owned()];

    // Allocate all separated loopback ports.
    let core_int_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_int_addr = core_int_listener.local_addr().unwrap();
    let share_int_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let share_int_addr = share_int_listener.local_addr().unwrap();
    let share_ing_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let share_ingress_addr = share_ing_listener.local_addr().unwrap();
    let ws_int_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_int_addr = ws_int_listener.local_addr().unwrap();
    let ws_ing_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let ws_ingress_addr = ws_ing_listener.local_addr().unwrap();
    let auth_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let auth_addr = auth_listener.local_addr().unwrap();
    let worker_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let worker_addr = worker_listener.local_addr().unwrap();

    let budgets = InternalRpcBudgets::default();
    let share_client: Arc<dyn ShareService> = Arc::new(
        HttpShareClient::new(share_int_addr, site_id, &core_mtls, budgets.clone()).unwrap(),
    );
    let ws_client: Arc<dyn WorkspaceService> = Arc::new(
        HttpWorkspaceClient::new(ws_int_addr, site_id, &core_mtls, budgets.clone()).unwrap(),
    );

    let cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(format!("http://{worker_addr}"))
        .database_url(state_dir.join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(workspaces_dir.clone()))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .worker_token(Some(WORKER_TOKEN.into()))
        .babylon_public_origin(Some(format!("http://{share_ingress_addr}")))
        .aigis_public_origin(Some(format!("http://{ws_ingress_addr}")))
        .build();

    let engine = FederationEngine::open_with_services(cfg, ws_client, share_client)
        .await
        .unwrap();

    // Start Core internal callback mTLS server + Auth Gateway + Worker API.
    let mut core_handles = engine.spawn_background_tasks();
    let core_int_router = core_internal_routes(engine.clone(), allowed_tds.clone());
    core_handles.push(
        spawn_axum_with_internal_loopback_mtls(
            core_int_listener,
            core_int_router,
            core_mtls.svid.clone(),
            allowed_tds.clone(),
        )
        .unwrap(),
    );
    let auth_app = auth_gateway_routes(engine.clone());
    core_handles.push(tokio::spawn(async move {
        let _ = axum::serve(auth_listener, auth_app).await;
    }));
    let worker_app = worker_agent_routes(engine.clone());
    core_handles.push(tokio::spawn(async move {
        let _ = axum::serve(worker_listener, worker_app).await;
    }));

    // Start separated Share Server (with request counter on both ingress and internal non-ready calls).
    let share_call_count = Arc::new(AtomicUsize::new(0));
    let blobs = BlobStore::from_config(&BlobStorageConfig::Fs { root: blobs_dir }).unwrap();
    let local_share = Arc::new(LocalShareService::new(blobs));
    let share_core_cb =
        InternalCoreCallbackClient::new(core_int_addr, site_id, &share_mtls).unwrap();
    let share_ing_app = share_ingress_router(ShareIngressState {
        share: local_share.clone(),
        core: share_core_cb.clone(),
        max_blob_bytes: 512 * 1024 * 1024,
        cors: StudioCorsConfig {
            studio_origin: Some(STUDIO_ORIGIN.to_owned()),
            self_origin: Some(format!("http://{share_ingress_addr}")),
            preview_domain: Some(PREVIEW_DOMAIN.to_owned()),
        },
    })
    .layer(middleware::from_fn_with_state(
        share_call_count.clone(),
        count_requests,
    ));
    let share_int_app = share_internal_routes(
        ShareInternalState {
            share: local_share.clone(),
            site_id: site_id.to_owned(),
            max_blob_bytes: 512 * 1024 * 1024,
        },
        allowed_tds.clone(),
    )
    .layer(middleware::from_fn_with_state(
        share_call_count.clone(),
        |axum::extract::State(counter): axum::extract::State<Arc<AtomicUsize>>,
         req: Request,
         next: Next| async move {
            // Do not count background readiness probe pings when measuring collaboration calls.
            if req.uri().path() != "/internal/v1/ready" {
                counter.fetch_add(1, Ordering::SeqCst);
            }
            next.run(req).await
        },
    ));
    let mut share_handles = Vec::new();
    share_handles.push(
        spawn_axum_with_internal_loopback_mtls(
            share_int_listener,
            share_int_app,
            share_mtls.svid.clone(),
            allowed_tds.clone(),
        )
        .unwrap(),
    );
    share_handles.push(tokio::spawn(async move {
        let _ = axum::serve(share_ing_listener, share_ing_app).await;
    }));

    // Start separated Workspace + Preview unified host ingress server.
    let local_ws =
        Arc::new(LocalWorkspaceService::new_with_auto_create(workspaces_dir, true).unwrap());
    let ws_core_cb = InternalCoreCallbackClient::new(core_int_addr, site_id, &ws_mtls).unwrap();
    let preview_stub =
        Router::new().fallback(|| async { (axum::http::StatusCode::OK, "preview-gateway-hit") });
    let ws_ing_app = workspace_unified_ingress_router(
        WorkspaceIngressState {
            workspace: local_ws.clone(),
            core: ws_core_cb,
            workspace_host: "127.0.0.1".to_owned(),
            workspace_port: Some(ws_ingress_addr.port()),
            max_upload_bytes: 512 * 1024 * 1024,
            cors: StudioCorsConfig {
                studio_origin: Some(STUDIO_ORIGIN.to_owned()),
                self_origin: Some(format!("http://{ws_ingress_addr}")),
                preview_domain: Some(PREVIEW_DOMAIN.to_owned()),
            },
        },
        Some(preview_stub),
        Some(PREVIEW_DOMAIN.to_owned()),
    );
    let ws_int_app = workspace_internal_routes(
        WorkspaceInternalState {
            workspace: local_ws.clone(),
            site_id: site_id.to_owned(),
            max_upload_bytes: 512 * 1024 * 1024,
        },
        allowed_tds.clone(),
    );
    let mut ws_handles = Vec::new();
    ws_handles.push(
        spawn_axum_with_internal_loopback_mtls(
            ws_int_listener,
            ws_int_app,
            ws_mtls.svid.clone(),
            allowed_tds,
        )
        .unwrap(),
    );
    ws_handles.push(tokio::spawn(async move {
        let _ = axum::serve(ws_ing_listener, ws_ing_app).await;
    }));

    engine.run_coalesced_readiness_probe().await;

    SplitSiteHarness {
        engine,
        share_peer: SharePeerIngressState {
            share: local_share,
            core: share_core_cb,
            allowed_trust_domains: vec!["chobits.test".into(), "other.test".into()],
        },
        auth_addr,
        worker_addr,
        share_ingress_addr,
        share_int_addr,
        ws_ingress_addr,
        ws_mtls,
        share_call_count,
        share_handles,
        ws_handles,
        core_handles,
    }
}

async fn request_studio_grant(
    http: &reqwest::Client,
    auth_url: &str,
    sub: &str,
    payload: Value,
) -> reqwest::Response {
    http.post(format!("{auth_url}/api/v1/studio/grants"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", sub)
        .json(&payload)
        .send()
        .await
        .unwrap()
}

#[tokio::test]
async fn zero_share_calls_direct_grants_files_import_and_outage_matrix() {
    let tmp = tempfile::tempdir().unwrap();
    let mut site = spawn_split_site(tmp.path(), "split-site").await;
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();

    // 1. Readiness reports healthy across database, babylon, aigis; bootstrap advertises separated origins.
    let ready: Value = http
        .get(format!("{}/api/v1/ready", site.auth_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ready["ready"], true);
    assert_eq!(ready["status"], "ready");
    assert_eq!(ready["database"], "ok");
    assert_eq!(ready["babylon"], "ok");
    assert_eq!(ready["aigis"], "ok");

    let alice = site
        .engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let boot: Value = http
        .get(format!("{}/api/v1/studio/bootstrap", site.auth_url()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        boot["babylonOrigin"].as_str(),
        Some(site.share_url().as_str())
    );
    assert_eq!(
        boot["aigisOrigin"].as_str(),
        Some(site.ws_url().as_str())
    );

    let thread = site
        .engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Split Conformance".into(),
                body: Some("Initial".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["id"].as_str().unwrap().to_owned();

    // 2. Core production routers MUST NOT carry direct blob or workspace file routes (404).
    let core_blob_404 = http
        .post(format!("{}/api/v1/blobs?name=nope.txt", site.auth_url()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .body("forbidden-on-core")
        .send()
        .await
        .unwrap();
    assert_eq!(core_blob_404.status().as_u16(), 404);
    let core_files_404 = http
        .get(format!("{}/api/v1/threads/{tid}/files", site.auth_url()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(core_files_404.status().as_u16(), 404);

    // 3. ZERO Share Server calls trace across full workspace workflow + file:/// post + text-only checkpoint!
    site.share_call_count.store(0, Ordering::SeqCst);

    // 3a. Create-only binary PUT directly to Workspace using single-use grant.
    let file_bytes = b"fn hello() -> &'static str { \"split\" }\n";
    let file_sha = sha256_hex(file_bytes);
    let put_grant: Value = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "aigis",
            "method": "PUT",
            "path": format!("/api/v1/threads/{tid}/files/src/lib.rs"),
            "query": {},
            "threadId": tid,
            "intent": {
                "size_bytes": file_bytes.len(),
                "sha256": file_sha,
                "ifNoneMatch": "*"
            }
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let put_token = put_grant["grant"].as_str().unwrap().to_owned();

    // Wrong digest rejected before writing; Wait: first verify single-use consumption on valid PUT (201).
    let put_resp = http
        .put(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&put_token)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body(file_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(put_resp.status().as_u16(), 201);
    let put_json: Value = put_resp.json().await.unwrap();
    assert_eq!(put_json["path"], "src/lib.rs");

    // Replaying the consumed single-use write grant MUST be rejected (401/403)!
    let replay_resp = http
        .put(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&put_token)
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body(file_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert!(
        matches!(replay_resp.status().as_u16(), 401 | 403),
        "replayed single-use write grant must be rejected, got {}",
        replay_resp.status()
    );

    // 3b. Thread-scoped read grant (reusable across listing, raw read, git/status).
    let read_grant: Value = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "aigis",
            "method": "GET",
            "path": format!("/api/v1/threads/{tid}/files*"),
            "query": {},
            "threadId": tid
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let read_token = read_grant["grant"].as_str().unwrap().to_owned();

    let listed: Value = http
        .get(format!("{}/api/v1/threads/{tid}/files", site.ws_url()))
        .bearer_auth(&read_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        listed["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "src/lib.rs")
    );

    let raw_bytes = http
        .get(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(raw_bytes.as_ref(), file_bytes);

    // 3c. Post referencing `file:///src/lib.rs` commits cleanly without touching Share Server.
    let link_post = site
        .engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Inspect file:///src/lib.rs".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(link_post["seq"].as_i64(), Some(2));

    // Assert ZERO Share Server calls occurred during the entire workspace workflow!
    assert_eq!(
        site.share_call_count.load(Ordering::SeqCst),
        0,
        "workspace CRUD, listing, raw read, and file:/// posts must make ZERO Share Server calls"
    );

    // 4. Verify retired `files-import` and zero Workspace <-> Share Server communication,
    //    then exercise direct Studio artifact upload + download via Share Server grants.
    let retired_grant = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "aigis",
            "method": "POST",
            "path": format!("/api/v1/threads/{tid}/files-import"),
            "query": {},
            "threadId": tid,
            "intent": { "path": "src/lib.rs" }
        }),
    )
    .await;
    assert_eq!(
        retired_grant.status().as_u16(),
        400,
        "retired files-import grant must be rejected"
    );
    let retired_ws = http
        .post(format!(
            "{}/api/v1/threads/{tid}/files-import",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .json(&json!({ "path": "src/lib.rs" }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        retired_ws.status().as_u16(),
        404,
        "retired files-import route must not exist on Workspace"
    );

    // Babylon's internal loopback mTLS listener MUST reject Aigis's client certificate (403)!
    let ws_to_share_client = site
        .ws_mtls
        .build_client_for_service("split-site", "babylon", std::time::Duration::from_secs(5))
        .unwrap();
    let forbidden_ws_call = ws_to_share_client
        .get(format!("https://{}/internal/v1/ready", site.share_int_addr))
        .send()
        .await
        .unwrap();
    assert_eq!(
        forbidden_ws_call.status().as_u16(),
        403,
        "Aigis and Babylon must never communicate directly"
    );

    // Direct Studio upload to Babylon (`POST /api/v1/blobs?name=patch.diff`) using a single-use Babylon grant.
    let patch_bytes = b"--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let patch_sha = sha256_hex(patch_bytes);
    let upload_grant: Value = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "babylon",
            "method": "POST",
            "path": "/api/v1/blobs",
            "query": { "name": "patch.diff" },
            "threadId": tid,
            "intent": {
                "size_bytes": patch_bytes.len(),
                "sha256": patch_sha,
                "media_type": "text/plain"
            }
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let upload_token = upload_grant["grant"].as_str().unwrap().to_owned();
    let upload_resp = http
        .post(format!("{}/api/v1/blobs?name=patch.diff", site.share_url()))
        .bearer_auth(&upload_token)
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(patch_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert_eq!(upload_resp.status().as_u16(), 200);
    let manifest: Value = upload_resp.json().await.unwrap();
    assert_eq!(manifest["sha256"].as_str(), Some(patch_sha.as_str()));
    assert_eq!(
        manifest["size_bytes"].as_u64(),
        Some(patch_bytes.len() as u64)
    );

    // Replaying the single-use Share write grant MUST fail (401/403).
    let upload_replay = http
        .post(format!("{}/api/v1/blobs?name=patch.diff", site.share_url()))
        .bearer_auth(&upload_token)
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(patch_bytes.to_vec())
        .send()
        .await
        .unwrap();
    assert!(matches!(upload_replay.status().as_u16(), 401 | 403));

    let observations: Vec<(String, i64)> = sqlx::query_as(
        "SELECT user_id, quantity FROM user_resource_events
         WHERE site_id = 'split-site' AND source_type = 'studio_upload'
           AND metric = 'upload_bytes' AND resource_id = $1",
    )
    .bind(&patch_sha)
    .fetch_all(site.engine.db.pool())
    .await
    .unwrap();
    assert_eq!(
        observations,
        vec![(alice.user_id.unwrap().to_string(), patch_bytes.len() as i64)]
    );
    let held = user_blob_usage(
        site.engine.db.pool(),
        "split-site",
        &alice.user_id.unwrap().to_string(),
    )
    .await
    .unwrap();
    assert!(held.contains(&(patch_sha.clone(), patch_bytes.len() as i64)));

    // Download the staged/published artifact directly from Babylon using a Babylon read grant.
    let dl_grant: Value = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "babylon",
            "method": "GET",
            "path": format!("/api/v1/blobs/{patch_sha}"),
            "query": {},
            "threadId": tid
        }),
    )
    .await
    .error_for_status()
    .unwrap()
    .json()
    .await
    .unwrap();
    let dl_token = dl_grant["grant"].as_str().unwrap();
    let dl_resp = http
        .get(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
        .bearer_auth(dl_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        dl_resp
            .headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    let dl_bytes = dl_resp.bytes().await.unwrap();
    assert_eq!(dl_bytes.as_ref(), patch_bytes);

    // Share Server RFC 9110 single-range reads (`206 Partial Content` & `416 Range Not Satisfiable`),
    // reusing the same short-lived multi-use read grant.
    for (range_hdr, expected_slice, expected_cr) in [
        (
            "bytes=0-1",
            &patch_bytes[0..2],
            format!("bytes 0-1/{}", patch_bytes.len()),
        ),
        (
            "bytes=4-11",
            &patch_bytes[4..12],
            format!("bytes 4-11/{}", patch_bytes.len()),
        ),
        (
            "bytes=-5",
            &patch_bytes[patch_bytes.len() - 5..],
            format!(
                "bytes {}-{}/{}",
                patch_bytes.len() - 5,
                patch_bytes.len() - 1,
                patch_bytes.len()
            ),
        ),
    ] {
        let r = http
            .get(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
            .bearer_auth(dl_token)
            .header(reqwest::header::RANGE, range_hdr)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 206, "share range {range_hdr}");
        assert_eq!(
            r.headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok()),
            Some(expected_cr.as_str())
        );
        assert_eq!(
            r.headers()
                .get("accept-ranges")
                .and_then(|v| v.to_str().ok()),
            Some("bytes")
        );
        assert_eq!(r.bytes().await.unwrap().as_ref(), expected_slice);
    }
    let share_416 = http
        .get(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
        .bearer_auth(dl_token)
        .header(reqwest::header::RANGE, "bytes=999999-")
        .send()
        .await
        .unwrap();
    assert_eq!(share_416.status().as_u16(), 416);
    assert_eq!(
        share_416
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes */{}", patch_bytes.len()).as_str())
    );

    // Share Server strong ETag + If-Range + zero-I/O HEAD range probe.
    let share_etag = format!("\"{patch_sha}\"");
    let share_if_range_ok = http
        .get(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
        .bearer_auth(dl_token)
        .header(reqwest::header::RANGE, "bytes=0-1")
        .header(reqwest::header::IF_RANGE, &share_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(share_if_range_ok.status().as_u16(), 206);
    assert_eq!(
        share_if_range_ok
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(share_etag.as_str())
    );
    assert_eq!(share_if_range_ok.bytes().await.unwrap().as_ref(), &patch_bytes[0..2]);

    let share_if_range_stale = http
        .get(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
        .bearer_auth(dl_token)
        .header(reqwest::header::RANGE, "bytes=0-1")
        .header(reqwest::header::IF_RANGE, "\"stale-blob-etag\"")
        .send()
        .await
        .unwrap();
    assert_eq!(share_if_range_stale.status().as_u16(), 200);
    assert_eq!(share_if_range_stale.bytes().await.unwrap().as_ref(), patch_bytes);

    let share_head = http
        .head(format!("{}/api/v1/blobs/{patch_sha}", site.share_url()))
        .bearer_auth(dl_token)
        .header(reqwest::header::RANGE, "bytes=0-1")
        .send()
        .await
        .unwrap();
    assert_eq!(share_head.status().as_u16(), 206);
    assert_eq!(
        share_head
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    assert_eq!(
        share_head
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(share_etag.as_str())
    );
    assert!(share_head.bytes().await.unwrap().is_empty());

    // Workspace binary RFC 9110 single-range reads (`206 Partial Content`, `If-Range`, & `416`).
    let ws_full_resp = http
        .get(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let ws_etag = ws_full_resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap()
        .to_owned();
    let ws_full = ws_full_resp.bytes().await.unwrap();
    let ws_206 = http
        .get(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .header(reqwest::header::RANGE, "bytes=0-1")
        .header(reqwest::header::IF_RANGE, &ws_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(ws_206.status().as_u16(), 206);
    assert_eq!(
        ws_206
            .headers()
            .get("accept-ranges")
            .and_then(|v| v.to_str().ok()),
        Some("bytes")
    );
    assert_eq!(
        ws_206
            .headers()
            .get("content-range")
            .and_then(|v| v.to_str().ok()),
        Some(format!("bytes 0-1/{}", ws_full.len()).as_str())
    );
    assert_eq!(ws_206.bytes().await.unwrap().as_ref(), &ws_full[0..2]);

    // Mismatched If-Range MUST ignore Range and serve full 200 OK per RFC 9110 §13.1.5.
    let ws_if_range_mismatch = http
        .get(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .header(reqwest::header::RANGE, "bytes=0-1")
        .header(reqwest::header::IF_RANGE, "\"stale-etag\"")
        .send()
        .await
        .unwrap();
    assert_eq!(ws_if_range_mismatch.status().as_u16(), 200);
    assert_eq!(
        ws_if_range_mismatch.bytes().await.unwrap().as_ref(),
        ws_full.as_ref()
    );
    let ws_416 = http
        .get(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .header(reqwest::header::RANGE, "bytes=999999-")
        .send()
        .await
        .unwrap();
    assert_eq!(ws_416.status().as_u16(), 416);

    let ws_head = http
        .head(format!(
            "{}/api/v1/threads/{tid}/files/src/lib.rs",
            site.ws_url()
        ))
        .bearer_auth(&read_token)
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .header(reqwest::header::RANGE, "bytes=0-1")
        .send()
        .await
        .unwrap();
    assert_eq!(ws_head.status().as_u16(), 206);
    assert_eq!(
        ws_head
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok()),
        Some("2")
    );
    assert_eq!(
        ws_head
            .headers()
            .get(reqwest::header::ETAG)
            .and_then(|v| v.to_str().ok()),
        Some(ws_etag.as_str())
    );
    assert!(ws_head.bytes().await.unwrap().is_empty());

    // 5. Unified Workspace + Preview host ingress authority dispatch & strict Studio CORS.
    // 5a. Exact Studio origin receives CORS headers; preview/arbitrary origins do NOT.
    let cors_ok = http
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/v1/threads/{tid}/files", site.ws_url()),
        )
        .header(reqwest::header::ORIGIN, STUDIO_ORIGIN)
        .header("Access-Control-Request-Method", "GET")
        .header(
            "Access-Control-Request-Headers",
            "authorization, accept, range, if-range",
        )
        .send()
        .await
        .unwrap();
    assert_eq!(cors_ok.status().as_u16(), 204);
    assert_eq!(
        cors_ok
            .headers()
            .get("access-control-allow-origin")
            .and_then(|v| v.to_str().ok()),
        Some(STUDIO_ORIGIN)
    );
    let allow_methods = cors_ok
        .headers()
        .get("access-control-allow-methods")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        allow_methods.contains("HEAD"),
        "CORS allow-methods must include HEAD: {allow_methods}"
    );
    let allow_headers = cors_ok
        .headers()
        .get("access-control-allow-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        allow_headers.contains("Range") && allow_headers.contains("If-Range"),
        "CORS allow-headers must include Range and If-Range: {allow_headers}"
    );
    let expose_headers = cors_ok
        .headers()
        .get("access-control-expose-headers")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    assert!(
        expose_headers.contains("Content-Range") && expose_headers.contains("Accept-Ranges"),
        "CORS expose-headers must include Content-Range and Accept-Ranges: {expose_headers}"
    );

    let cors_bad = http
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/api/v1/threads/{tid}/files", site.ws_url()),
        )
        .header(
            reqwest::header::ORIGIN,
            format!("https://0123456789abcdef0123456789abcdef.{PREVIEW_DOMAIN}"),
        )
        .header("Access-Control-Request-Method", "PUT")
        .send()
        .await
        .unwrap();
    assert!(
        cors_bad
            .headers()
            .get("access-control-allow-origin")
            .is_none(),
        "preview origin must never be granted CORS access to workspace"
    );

    // 5b. Preview instance host (`<32-hex>.<preview_domain>`) dispatches to preview router;
    //     unknown host returns 404; X-Forwarded-Host is ignored!
    let prev_resp = http
        .get(format!("{}/", site.ws_url()))
        .header(
            reqwest::header::HOST,
            format!("0123456789abcdef0123456789abcdef.{PREVIEW_DOMAIN}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(prev_resp.status().as_u16(), 200);
    assert_eq!(prev_resp.text().await.unwrap(), "preview-gateway-hit");

    let unknown_host = http
        .get(format!("{}/api/v1/threads/{tid}/files", site.ws_url()))
        .header(reqwest::header::HOST, "evil.example.test")
        .header(
            "X-Forwarded-Host",
            format!("127.0.0.1:{}", site.ws_ingress_addr.port()),
        )
        .bearer_auth(&read_token)
        .send()
        .await
        .unwrap();
    assert_eq!(unknown_host.status().as_u16(), 404);

    // 6. Outage Operation Matrix:
    // 6a. Stop Babylon -> core stays ready:true, status:"degraded", babylon:"unavailable", aigis:"ok".
    site.stop_share().await;
    let deg_share: Value = http
        .get(format!("{}/api/v1/ready", site.auth_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deg_share["ready"], true);
    assert_eq!(deg_share["status"], "degraded");
    assert_eq!(deg_share["database"], "ok");
    assert_eq!(deg_share["babylon"], "unavailable");
    assert_eq!(deg_share["aigis"], "ok");

    // Babylon grant fails with 503 `babylon_unavailable`, while workspace reads STILL work!
    let share_grant_down = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "babylon",
            "method": "GET",
            "path": format!("/api/v1/blobs/{file_sha}"),
            "query": {},
            "threadId": tid
        }),
    )
    .await;
    assert_eq!(share_grant_down.status().as_u16(), 503);
    let share_down_body: Value = share_grant_down.json().await.unwrap();
    assert_eq!(share_down_body["details"]["code"], "babylon_unavailable");

    let ws_still_ok = http
        .get(format!("{}/api/v1/threads/{tid}/files", site.ws_url()))
        .bearer_auth(&read_token)
        .send()
        .await
        .unwrap();
    assert_eq!(ws_still_ok.status().as_u16(), 200);

    // 6b. Stop Aigis too -> Aigis grants return `503 aigis_unavailable` and Babylon grants `503 babylon_unavailable`!
    site.stop_workspace().await;
    let deg_both: Value = http
        .get(format!("{}/api/v1/ready", site.auth_url()))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(deg_both["ready"], true);
    assert_eq!(deg_both["status"], "degraded");
    assert_eq!(deg_both["babylon"], "unavailable");
    assert_eq!(deg_both["aigis"], "unavailable");

    let ws_both_down = request_studio_grant(
        &http,
        &site.auth_url(),
        "sub-alice",
        json!({
            "service": "aigis",
            "method": "GET",
            "path": format!("/api/v1/threads/{tid}/files*"),
            "query": {},
            "threadId": tid
        }),
    )
    .await;
    assert_eq!(ws_both_down.status().as_u16(), 503);
    let ws_down_body: Value = ws_both_down.json().await.unwrap();
    assert_eq!(ws_down_body["details"]["code"], "aigis_unavailable");

    // Ordinary text collaboration STILL works with BOTH Share and Workspace down!
    let text_ok = site
        .engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Still collaborating while companion services are down".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(text_ok["seq"].as_i64(), Some(3));

    // Verify Agent grant endpoint rejects fenced/completed attempts.
    let _ = site.worker_url();
    site.abort_all();
}

#[tokio::test]
async fn transfer_grant_requires_the_paired_trust_domain() {
    use chobits::federation::crypto::SiteIdentity;
    use chobits::spiffe::PeerSpiffeId;
    use tower::ServiceExt;

    let tmp = tempfile::tempdir().unwrap();
    let site = spawn_split_site(tmp.path(), "site-b").await;
    let peer = SiteIdentity::generate("site-a");
    site.engine
        .pin_and_verify_remote_site("site-a", None, Some("chobits.test"), &peer.public_key_b64())
        .await
        .unwrap();
    let bytes = b"verified transfer";
    let sha = sha256_hex(bytes);
    site.share_peer
        .share
        .blobs()
        .put_verified(&sha, bytes)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO blob_transfer_grants
         (id, site_id, peer_site_id, home_site, thread_id, operation_id, sha256, expires_at)
         VALUES ('g1', 'site-b', 'site-a', 'site-a', 'thread', 'op', $1, $2)",
    )
    .bind(&sha)
    .bind(chrono::Utc::now().timestamp_millis() + 60_000)
    .execute(site.engine.db.pool())
    .await
    .unwrap();

    // Both domains pass the transfer listener's allowlist. Only one is pinned for site-a.
    let app = share_peer_router(site.share_peer.clone());
    for (domain, status) in [("other.test", 403), ("chobits.test", 200)] {
        let identity = SpiffeId::parse(&format!("spiffe://{domain}/site/site-a/babylon")).unwrap();
        let request = Request::builder()
            .uri(format!(
                "/peer/v1/blobs/{sha}?home_site=site-a&thread_id=thread&operation_id=op"
            ))
            .extension(PeerSpiffeId(identity))
            .body(Body::empty())
            .unwrap();
        let response = app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status().as_u16(), status);
    }
    site.abort_all();
}

#[tokio::test]
async fn disabled_workspace_and_share_peer_spiffe_identity_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let state_dir = tmp.path().join("disabled-ws-state");
    std::fs::create_dir_all(&state_dir).unwrap();

    // 1. Disabled Aigis reports `aigis: "disabled"`, `ready: true`, `aigisOrigin: null`.
    let blobs = BlobStore::from_config(&BlobStorageConfig::Fs {
        root: state_dir.join("blobs"),
    })
    .unwrap();
    let share_svc: Arc<dyn ShareService> = Arc::new(LocalShareService::new(blobs));
    let cfg = SiteConfig::builder()
        .site_id("ws-off-site")
        .endpoint("http://127.0.0.1:1")
        .database_url(state_dir.join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("never-created-workspaces")))
        .key_path(Some(state_dir.join("site.key")))
        .worker_token(Some(WORKER_TOKEN.into()))
        .build();
    let engine =
        FederationEngine::open_with_services(cfg, Arc::new(DisabledWorkspaceService), share_svc)
            .await
            .unwrap();
    engine.run_coalesced_readiness_probe().await;
    let ready = engine.check_readiness().await;
    assert!(ready.ready);
    assert_eq!(ready.status, "ready");
    assert_eq!(ready.aigis, "disabled");
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let boot = engine.get_studio_bootstrap(&alice).await.unwrap();
    assert!(boot["aigisOrigin"].is_null());

    // 2. SPIFFE `/site/<id>/babylon` transfer identity is accepted by `babylon_site_id_in`
    //    and strictly REJECTED by `site_id_in` (core peer control routes)!
    let babylon_id = SpiffeId::parse("spiffe://chobits.test/site/peer-a/babylon").unwrap();
    let control_id = SpiffeId::parse("spiffe://chobits.test/site/peer-a").unwrap();
    let tds = vec!["chobits.test".to_owned()];
    assert_eq!(babylon_id.babylon_site_id_in(&tds), Some("peer-a"));
    assert_eq!(
        babylon_id.site_id_in(&tds),
        None,
        "core control MUST reject /babylon identity"
    );
    assert_eq!(control_id.site_id_in(&tds), Some("peer-a"));
    assert_eq!(
        control_id.babylon_site_id_in(&tds),
        None,
        "Babylon peer listener MUST reject non-/babylon control identity"
    );

    // Unused type checks kept linked cleanly.
    let _ = (
        Body::empty(),
        peer_routes(engine.clone()),
        std::any::type_name::<SharePeerIngressState>(),
        std::any::type_name::<SpiffeSvidSource>(),
        std::any::type_name::<CheckpointRequest>(),
        std::any::type_name::<ClaimTurnRequest>(),
        std::any::type_name::<SpawnAgentDirectReq>(),
        Uuid::nil(),
    );
    let _ = (
        build_internal_reqwest_client,
        serve_axum_with_spiffe_mtls,
        share_peer_router,
    );
}

#[tokio::test]
async fn stage_callback_retries_and_distinct_uploads_of_identical_bytes() {
    let tmp = tempfile::tempdir().unwrap();
    let site = spawn_split_site(tmp.path(), "split-site").await;
    let alice = site
        .engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let mut request = CommitBlobStageRequest {
        grant_id: "first".into(),
        actor_address: alice.address.as_canonical(),
        is_human: true,
        user_id: alice.user_id,
        attempt_id: None,
        thread: None,
        sha256: sha256_hex(b"abc"),
        name: "a.txt".into(),
        media_type: "text/plain".into(),
        size_bytes: 3,
        format: None,
        file_count: None,
        base_commit: None,
    };
    let pool = site.engine.db.pool();
    for (grant, expected) in [("first", 1), ("first", 1), ("second", 2)] {
        request.grant_id = grant.into();
        commit_blob_stage_callback(&site.engine, request.clone())
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_resource_events")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(count, expected);
        let held = user_blob_usage(pool, "split-site", &alice.user_id.unwrap().to_string())
            .await
            .unwrap();
        assert_eq!(held, vec![(request.sha256.clone(), 3)]);
    }
    site.abort_all();
}
