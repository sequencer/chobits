//! Clean-cut Chobits v3 Studio backend E2E tests (`docs/architecture.md`, `docs/server-spec.md`):
//! - Projects, wikis, RBAC, unassigned thread privacy, one-time drafts, closed thread guard.
//! - Thread workspaces (UUIDv4, `openat2`, non-executing Git, ETag/`If-Match`, blob staging).
//! - Context window cap (50 posts / 64 KiB), Execution Gate holds (`execution_holds`),
//!   `[NO_REPLY]` opt-out, participant eviction cancellation, and `max_agent_hop_depth`.
//! - Live Studio SSE (`hello`, replay cursor, `Last-Event-ID`, reboot `boot_changed`, `lagged`).
//! - `@name@site` mentions (ignoring emails/bare tokens) and worker status/usage events.
//! - Summary refresh (`summary_refresh` not consuming agent cursor).
//! - Fuse review/revise/commit, overlapping draft superseding, and folded isolation.
//! - Cronjobs & conditional ETag / `json_match` URL polling with background scheduler.
//! - Encrypted `user_secrets`, leased capability redemption (`agent_token`), and audit logs.
//! - Bounded `session_lost` recovery resetting cursor and redelivering thread history.
//! - Agent spawn requests (`Idempotency-Key`, approval with initial post, rejection) & discover filtering.

use chobits::config::ManagedWorkerSpec;
use chobits::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use chobits::federation::studio_store::{CreateThreadReq, SpawnAgentDirectReq, SubmitPostReq};
use chobits::federation::types::{
    Address, AgentPolicyRule, CheckpointRequest, ClaimTurnRequest, ClaimedTurn, HarnessBinding,
    ResourceKind, WorkerRunUsage, WorkerStatusEvent,
};
use chobits::federation::worker_api::TurnFramesResponse;
use chobits::federation::{FederationEngine, SiteConfig};
use chobits::worker::{WorkerClient, build_turn_prompt};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use uuid::Uuid;

const WORKER_TOKEN: &str = "worker-secret";

fn worker_spec(harness: &str, perm: &str) -> ManagedWorkerSpec {
    ManagedWorkerSpec {
        name: harness.into(),
        harness: Some(harness.into()),
        permission: Some(perm.into()),
        enabled: Some(true),
        ..Default::default()
    }
}

async fn spawn_local_site(
    dir: &Path,
    site_id: &str,
    mutate: impl FnOnce(&mut SiteConfig),
) -> (FederationEngine, String, Vec<tokio::task::JoinHandle<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let state_dir = dir.join(format!("{site_id}-state"));
    let mut cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(endpoint.clone())
        .database_url(dir.join(format!("{site_id}.db")).to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .worker_token(Some(WORKER_TOKEN.into()))
        .build();
    mutate(&mut cfg);
    let engine = FederationEngine::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = chobits::federation::http::routes(engine.clone());
    handles.push(tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    }));
    (engine, endpoint, handles)
}

async fn map_user(
    http: &reqwest::Client,
    url: &str,
    issuer: &str,
    subject: &str,
    name: &str,
) -> Address {
    let v: Value = http
        .post(format!("{url}/fed/v1/users/map"))
        .header("x-auth-issuer", issuer)
        .header("x-auth-subject", subject)
        .json(&json!({ "name": name, "displayName": name }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    v["address"].as_str().unwrap().parse::<Address>().unwrap()
}

async fn complete_turn(
    worker_client: &WorkerClient,
    claimed: &ClaimedTurn,
    session_id: &str,
    final_text: &str,
    summary: &str,
) {
    let start_seq = 0;
    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: start_seq,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: claimed.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: start_seq + 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: session_id.into(),
                    harness: claimed.harness_binding.harness.clone(),
                    worker_id: "w".into(),
                    permission: claimed.input_snapshot.permission_auth.authorized_perm.clone(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: final_text.into(),
                summary: summary.into(),
            },
        )
        .await
        .unwrap();
}

// ============================================================================
// Test 1: Projects, Wikis, RBAC, Drafts, Unassigned Privacy & Closed Threads
// ============================================================================

#[tokio::test]
async fn e2e_studio_projects_wikis_rbac_unassigned_threads_and_closed_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "studio-a", |_| {}).await;
    let http = reqwest::Client::new();

    let admin = map_user(&http, &url, "idp", "sub-admin", "admin").await;
    engine
        .grant_console_admin(&admin.as_canonical())
        .await
        .unwrap();
    let alice = map_user(&http, &url, "idp", "sub-alice", "alice").await;
    let bob = map_user(&http, &url, "idp", "sub-bob", "bob").await;

    // 1. Alice creates a project with custom icon/color, adds Bob as `read`, creates a Wiki page.
    let proj_resp: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Chip Core",
            "description": "RISC-V verification",
            "icon": "cpu",
            "color": "blue"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proj_resp["icon"].as_str(), Some("cpu"));
    assert_eq!(proj_resp["color"].as_str(), Some("blue"));
    let proj_id = proj_resp["id"].as_str().unwrap().to_owned();

    http.post(format!("{url}/fed/v1/projects/{proj_id}/members"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "address": bob.as_canonical(), "permission": "read" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let updated_proj: Value = http
        .patch(format!("{url}/fed/v1/projects/{proj_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "icon": "flame" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_proj["icon"].as_str(), Some("flame"));

    http.put(format!("{url}/fed/v1/projects/{proj_id}/wiki/arch"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "groupName": "Design", "title": "Architecture", "body": "# Arch" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let wiki_list: Value = http
        .get(format!("{url}/fed/v1/projects/{proj_id}/wiki"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wiki_list.as_array().unwrap().len(), 1);
    assert_eq!(wiki_list[0]["slug"], "arch");

    // Personal draft CRUD (`user_thread_drafts`).
    let draft: Value = http
        .post(format!("{url}/fed/v1/me/thread-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Draft 1",
            "prompt": "Buffered prompt",
            "projectId": proj_id
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let draft_id = draft["id"].as_str().unwrap().to_owned();
    http.delete(format!("{url}/fed/v1/me/thread-drafts/{draft_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 2. Bob (`read` project member) can read project thread but CANNOT post (403).
    let th_proj: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Project thread",
            "body": "Initial post",
            "projectId": proj_id
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_proj_id = th_proj["id"].as_str().unwrap().to_owned();
    assert_eq!(
        http.get(format!("{url}/fed/v1/threads/{th_proj_id}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.post(format!("{url}/fed/v1/threads/{th_proj_id}/posts"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
            .json(&json!({ "body": "read-only cannot post" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );

    // 3. Unassigned thread (`projectId: null`) is private to creator/members/site_admin.
    let th_priv: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "title": "Private thread", "body": "Private" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_priv_id = th_priv["id"].as_str().unwrap().to_owned();
    assert_eq!(
        http.get(format!("{url}/fed/v1/threads/{th_priv_id}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        http.get(format!("{url}/fed/v1/threads/{th_priv_id}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-admin")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // 4. Closed thread rejects new posts (409 Conflict).
    http.patch(format!("{url}/fed/v1/threads/{th_priv_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "status": "closed" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        http.post(format!("{url}/fed/v1/threads/{th_priv_id}/posts"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({ "body": "closed!" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );

    let _ = alice;
    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 2: Workspace `openat2`, UUIDv4 path, ETag/If-Match, Git & Blob Staging
// ============================================================================

#[tokio::test]
async fn e2e_studio_workspace_openat2_non_executing_git_etag_and_blob_staging() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "laptop", |_| {}).await;
    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "title": "Workspace FS", "body": "Start" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    let ws_id = th["workspaceId"].as_str().unwrap().to_owned();
    assert!(Uuid::parse_str(&ws_id).is_ok());

    // Write valid workspace file and capture ETag.
    let put1 = http
        .put(format!("{url}/fed/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "content": "pub fn answer() -> u32 { 42 }\n" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let etag1 = put1
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();

    // Stale If-Match -> 409 Conflict.
    let stale_put = http
        .put(format!("{url}/fed/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::IF_MATCH, "\"0000000000000000\"")
        .json(&json!({ "content": "overwrite" }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_put.status().as_u16(), 409);

    // Matching If-Match -> 200 OK with updated ETag.
    let ok_put = http
        .put(format!("{url}/fed/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::IF_MATCH, &etag1)
        .json(&json!({ "content": "pub fn answer() -> u32 { 43 }\n" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let etag2 = ok_put
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    assert_ne!(etag1, etag2);

    // Reject path traversal & `.git` paths (400).
    assert_eq!(
        http.put(format!(
            "{url}/fed/v1/threads/{thread_id}/files/..%2Fescape.txt"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "content": "bad" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        http.put(format!(
            "{url}/fed/v1/threads/{thread_id}/files/.git%2Fconfig"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "content": "bad" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // Real git repo vs symlinked `.git` dir under `<workspaces_dir>/<workspaceId>`.
    let ws_root = engine.config.effective_workspaces_dir().join(&ws_id);
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&ws_root)
            .status()
            .unwrap()
            .success()
    );
    let git_real: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}/git/status"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(git_real["isGitRepo"], true);

    #[cfg(unix)]
    {
        let th_sym: Value = http
            .post(format!("{url}/fed/v1/threads"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-owner")
            .json(&json!({ "title": "Symlink git", "body": "Start" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let sym_id = th_sym["id"].as_str().unwrap().to_owned();
        let sym_ws_id = th_sym["workspaceId"].as_str().unwrap().to_owned();
        let sym_ws = engine.config.effective_workspaces_dir().join(&sym_ws_id);
        fs::create_dir_all(&sym_ws).unwrap();
        std::os::unix::fs::symlink(ws_root.join(".git"), sym_ws.join(".git")).unwrap();
        let git_sym: Value = http
            .get(format!("{url}/fed/v1/threads/{sym_id}/git/status"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-owner")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(git_sym["isGitRepo"], false);
    }

    // Upload blob staged for this thread and attach via `attachRefs`.
    let uploaded: Value = http
        .post(format!("{url}/fed/v1/blobs?name=notes.txt&thread_id={thread_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body("artifact body bytes")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let blob_ref = uploaded["ref"].as_str().unwrap().to_owned();
    let blob_sha = uploaded["sha256"].as_str().unwrap().to_owned();
    assert!(blob_ref.starts_with("chobits-blob://sha256/"));

    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "body": "Attached notes",
            "attachRefs": [blob_ref],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let downloaded = http
        .get(format!("{url}/fed/v1/blobs/{blob_sha}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(downloaded, "artifact body bytes");

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 3: Context Cap, Execution Holds, [NO_REPLY], Eviction & Hop Depth
// ============================================================================

#[tokio::test]
async fn e2e_studio_thread_context_cap_execution_holds_eviction_and_hop_depth() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "ctx-site", |cfg| {
        cfg.max_agent_hop_depth = 2;
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let admin = engine
        .ensure_human_user("idp", "sub-admin", "admin", "Admin")
        .await
        .unwrap();
    engine
        .grant_console_admin(&admin.address.as_canonical())
        .await
        .unwrap();
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob_hold = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    let worker_addr = Address::new("codex", "ctx-site").unwrap();
    engine
        .publish_local_resource(
            &worker_addr,
            ResourceKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let proj: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "name": "Context Proj" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let proj_id = proj["id"].as_str().unwrap().to_owned();
    http.post(format!("{url}/fed/v1/projects/{proj_id}/members"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "address": bob_hold.address.as_canonical(), "permission": "talk" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Context & Holds".into(),
                project_id: Some(proj_id.clone()),
                body: Some("Initial setup".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();

    let helper = engine
        .spawn_direct_agent(
            &admin,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some(worker_addr.as_canonical()),
                harness: Some("codex".into()),
                name: Some("helper".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let helper_addr: Address = helper["address"].as_str().unwrap().parse().unwrap();

    // Policy: allow Alice, hold Bob.
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: helper_addr.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![alice.address.as_canonical()],
            hold: vec![bob_hold.address.as_canonical()],
            approvers: vec![admin.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();

    // 1. Alice mentions @helper -> worker replies [NO_REPLY] (produces zero new posts!).
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{} start", helper_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst = Uuid::new_v4();
    let c1 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    complete_turn(&worker_client, &c1, "s-ctx-1", "[NO_REPLY]", "[NO_REPLY]").await;

    let th_after_nr = engine
        .get_studio_thread_detail(&alice, &thread_id, false)
        .await
        .unwrap();
    assert_eq!(th_after_nr["posts"].as_array().unwrap().len(), 2);

    // 2. Alice posts 55 unseen notes (> 50 cap), then mentions @helper -> thread_context capped at 50!
    for i in 0..55 {
        engine
            .submit_studio_post(
                &alice,
                &thread_id,
                SubmitPostReq {
                    body: Some(format!("Delta note {i}")),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();
    }
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{} review notes", helper_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let c2 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("helper claim");
    assert_eq!(c2.input_snapshot.thread_context.len(), 50);
    assert!(c2.input_snapshot.omitted_thread_context_count >= 5);
    complete_turn(&worker_client, &c2, "s-ctx-1", "Reviewed.", "Done").await;

    // 3. Bob (hold-tier) mentions @helper -> creates pending hold in `execution_holds` -> admin releases!
    engine
        .submit_studio_post(
            &bob_hold,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{} from bob (held)", helper_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let pending = engine
        .list_execution_holds(&admin, Some("pending"))
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let h = &pending[0];
    engine
        .decide_execution_hold(
            &admin,
            h.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: Some(h.wake_id),
                authorized_input_hash: Some(h.authorized_input_hash.clone()),
                permission_ceiling: Some(h.permission_ceiling.clone()),
                grant_policy: None,
                confirm_related_holds: false,
                confirmed_related_holds: vec![],
                reason: Some("approved".into()),
            },
        )
        .await
        .unwrap();

    let c3 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("released hold should admit wake");
    complete_turn(&worker_client, &c3, "s-ctx-1", "Done for bob.", "Done").await;

    // 4. Evicting helper cancels its queued turn cleanly.
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{} before eviction", helper_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine
        .remove_thread_participant(&admin, &thread_id, &helper_addr.as_canonical())
        .await
        .unwrap();
    assert!(
        worker_client
            .claim(&ClaimTurnRequest {
                worker_id: "w".into(),
                worker_instance_id: inst,
                harness: "codex".into(),
                supports_steer: false,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .await
            .unwrap()
            .is_none(),
        "evicted participant turn must be cancelled"
    );

    // 5. max_agent_hop_depth = 2 stops infinite auto-chaining and logs `hop_depth_paused`.
    let th_hop = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Hop depth".into(),
                project_id: Some(proj_id),
                body: Some("Start hop chain".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let th_hop_id = th_hop["id"].as_str().unwrap().to_owned();
    let a1 = engine
        .spawn_direct_agent(
            &admin,
            SpawnAgentDirectReq {
                thread_id: th_hop_id.clone(),
                worker_address: Some(worker_addr.as_canonical()),
                harness: Some("codex".into()),
                name: Some("hop-a".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                account_slot_id: None,
            },
        )
        .await
        .unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();
    let a2 = engine
        .spawn_direct_agent(
            &admin,
            SpawnAgentDirectReq {
                thread_id: th_hop_id.clone(),
                worker_address: Some(worker_addr.as_canonical()),
                harness: Some("codex".into()),
                name: Some("hop-b".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                account_slot_id: None,
            },
        )
        .await
        .unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();

    for addr in [&a1, &a2] {
        engine
            .upsert_thread_participant(
                &alice,
                &th_hop_id,
                addr,
                chobits::federation::studio_store::UpdateParticipantReq {
                    role: None,
                    trigger_policy: Some("auto".into()),
                    subscribed: None,
                },
            )
            .await
            .unwrap();
    }
    engine
        .submit_studio_post(
            &alice,
            &th_hop_id,
            SubmitPostReq {
                body: Some(format!("@{a1} start chain")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let mut executed = 0usize;
    for _ in 0..10 {
        let Some(c) = worker_client
            .claim(&ClaimTurnRequest {
                worker_id: "w".into(),
                worker_instance_id: inst,
                harness: "codex".into(),
                supports_steer: false,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .await
            .unwrap()
        else {
            break;
        };
        executed += 1;
        let sid = format!("s-hop-{}", c.conversation_address.short_name());
        complete_turn(&worker_client, &c, &sid, &format!("Hop reply #{executed}"), "Hop").await;
    }
    assert!(
        executed <= 6,
        "hop ceiling must stop infinite auto chaining (executed {executed})"
    );
    let paused_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_events
         WHERE site_id = $1 AND thread_id = $2 AND action = 'hop_depth_paused'",
    )
    .bind(engine.site_id())
    .bind(&th_hop_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(paused_count >= 1, "expected hop_depth_paused event");

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 4: SSE Replay / Cursor / Reboot / Lag
// ============================================================================

#[tokio::test]
async fn e2e_studio_sse_replay_cursor_reboot_and_lag() {
    use axum::body::{Body, BodyDataStream, to_bytes};
    use axum::http::Request;
    use tokio_stream::StreamExt;
    use tower::ServiceExt;

    async fn next_event(stream: &mut BodyDataStream) -> String {
        let chunk = tokio::time::timeout(Duration::from_secs(3), stream.next())
            .await
            .expect("SSE event timeout")
            .unwrap()
            .unwrap();
        String::from_utf8(chunk.to_vec()).unwrap()
    }

    let tmp = tempfile::tempdir().unwrap();
    let (engine, _, handles) = spawn_local_site(tmp.path(), "replay", |_| {}).await;
    engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let router = chobits::federation::http::routes(engine.clone());
    let get = |path: &str| {
        Request::builder()
            .uri(path)
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
    };
    let bootstrap = router
        .clone()
        .oneshot(get("/fed/v1/studio/bootstrap").body(Body::empty()).unwrap())
        .await
        .unwrap();
    let value: Value =
        serde_json::from_slice(&to_bytes(bootstrap.into_body(), usize::MAX).await.unwrap())
            .unwrap();
    let boot = engine.boot_id();
    let seq = engine.current_studio_event_seq();
    assert_eq!(value["bootId"], boot.to_string());
    assert_eq!(value["eventSeq"], seq);

    let subscribe = |last_id: Option<String>| {
        let mut req = get(&format!("/fed/v1/studio/events?after={boot}:{seq}"));
        if let Some(last_id) = last_id {
            req = req.header("last-event-id", last_id);
        }
        router.clone().oneshot(req.body(Body::empty()).unwrap())
    };
    let publish = |payload: &str| {
        engine.publish_studio_event_with_audience(
            "run_updated",
            None,
            None,
            &json!(payload),
            chobits::federation::EventAudience::PublicSite,
        )
    };

    publish("first");
    publish("second");
    // Fail-closed SiteAdmins event MUST NOT leak to non-admin Bob (Finding 4).
    engine.publish_studio_event("admin_secret_event", None, None, &json!("top-secret"));
    let mut stream = subscribe(None)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let hello = next_event(&mut stream).await;
    assert!(hello.contains("\"resume\":\"replayed\""), "{hello}");
    let first = next_event(&mut stream).await;
    assert!(first.contains("first"), "{first}");
    assert!(!first.contains("top-secret"));
    drop(stream);

    // Reconnect prefers Last-Event-ID over query cursor.
    let mut stream = subscribe(Some(format!("{boot}:{}", seq + 1)))
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let _hello2 = next_event(&mut stream).await;
    publish("live");
    let ev2 = next_event(&mut stream).await;
    assert!(ev2.contains("second"), "{ev2}");
    assert!(!ev2.contains("top-secret"));
    let ev_live = next_event(&mut stream).await;
    assert!(ev_live.contains("live"), "{ev_live}");
    assert!(!ev_live.contains("top-secret"));
    drop(stream);

    // Earlier bootId triggers resync_required with boot_changed.
    let mut stream = subscribe(Some(format!("{}:0", Uuid::new_v4())))
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert!(next_event(&mut stream).await.contains("\"resume\":\"resync\""));
    let resync = next_event(&mut stream).await;
    assert!(resync.contains("event: resync_required"), "{resync}");
    assert!(resync.contains("boot_changed"), "{resync}");

    // Overflow broadcast channel -> lagged resync_required -> recovers live.
    for _ in 0..300 {
        publish("discarded");
    }
    let mut saw_lagged = false;
    for _ in 0..4 {
        let ev = next_event(&mut stream).await;
        if ev.contains("lagged") {
            saw_lagged = true;
            break;
        }
    }
    assert!(saw_lagged, "expected lagged resync_required after overflow");
    publish("recovered");
    assert!(next_event(&mut stream).await.contains("recovered"));

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 5: `@name@site` Mentions (Ignoring Emails / Bare Addresses)
// ============================================================================

#[tokio::test]
async fn e2e_studio_name_at_site_mention_wakes_agent_and_ignores_emails() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "local").unwrap();

    let th = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Mentions".into(),
                body: Some("Contact user@example.com or agy-delta-302@local without leading @".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    assert!(th["posts"][0]["mentions"].as_array().unwrap().is_empty());
    assert!(th["runs"].as_array().unwrap().is_empty());

    let agent = engine
        .spawn_direct_agent(
            &owner,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some(worker_addr.as_canonical()),
                harness: Some("codex".into()),
                name: Some("agy-delta-302".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let agent_addr = agent["address"].as_str().unwrap().to_owned();

    // Plain email / address without leading `@` still produces zero mentions & zero wakes.
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "body": "Email alice@example.com or agy-delta-302@local" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let th_mid = engine
        .get_studio_thread_detail(&owner, &thread_id, false)
        .await
        .unwrap();
    assert!(th_mid["posts"][1]["mentions"].as_array().unwrap().is_empty());
    assert!(th_mid["runs"].as_array().unwrap().is_empty());

    // `@<name>@<site>` resolves to canonical address and queues a wake/run.
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "body": "Please review @agy-delta-302@local" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let th_after = engine
        .get_studio_thread_detail(&owner, &thread_id, false)
        .await
        .unwrap();
    assert_eq!(th_after["posts"][2]["mentions"], json!([agent_addr]));
    assert_eq!(th_after["runs"].as_array().unwrap().len(), 1);
    assert_eq!(th_after["runs"][0]["agent"], agent_addr);

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 6: Worker Status Events, Frames & Usage Telemetry
// ============================================================================

#[tokio::test]
async fn e2e_studio_worker_status_events_stream_and_settle() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |cfg| {
        cfg.worker_entries = vec![worker_spec("agy", "full-access")];
    })
    .await;
    let http = reqwest::Client::new();
    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();

    let th = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Status ABI test".into(),
                body: Some("init".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    let agent = engine
        .spawn_direct_agent(
            &owner,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("agy@local".into()),
                harness: Some("agy".into()),
                name: Some("agy-status".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("full-access".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let agent_addr = agent["address"].as_str().unwrap().to_owned();

    engine
        .submit_studio_post(
            &owner,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{agent_addr} run status check")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let claimed = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-agy".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "agy".into(),
            supports_steer: false,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("claimed turn");

    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    let batch = CheckpointRequest::Running {
        checkpoint_seq: 1,
        lease_seconds: 30,
        acked_steer_seq: 0,
        session_id: "sid-status-1".into(),
        raw_frames: (1..=5).map(|i| format!(r#"{{"line":{i}}}"#)).collect(),
        status_events: vec![WorkerStatusEvent {
            id: Some("agy-step-1".into()),
            kind: "tool".into(),
            status: Some("running".into()),
            label: "run_command".into(),
            detail: "cargo test".into(),
            time: "2026-12-25T12:00:01Z".into(),
            duration_ms: None,
        }],
        usage: Some(WorkerRunUsage {
            input_tokens: Some(1_200),
            cached_input_tokens: Some(600),
            output_tokens: Some(180),
            reasoning_tokens: Some(40),
            context_used_tokens: Some(1_800),
            context_limit_tokens: Some(200_000),
            cost_micros_usd: Some(4_500),
        }),
    };
    // Exact duplicate replay at same seq must succeed without duplicating frames.
    for _ in 0..2 {
        worker_client
            .checkpoint(claimed.attempt_id, &batch)
            .await
            .unwrap();
    }

    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 2,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-status-1".into(),
                    harness: "agy".into(),
                    worker_id: "w-agy".into(),
                    permission: "full-access".into(),
                },
                raw_frames: vec![],
                status_events: vec![WorkerStatusEvent {
                    id: Some("agy-step-1".into()),
                    kind: "tool".into(),
                    status: Some("done".into()),
                    label: "run_command".into(),
                    detail: "cargo test".into(),
                    time: String::new(),
                    duration_ms: Some(512),
                }],
                usage: Some(WorkerRunUsage {
                    input_tokens: Some(1_500),
                    output_tokens: Some(320),
                    cost_micros_usd: Some(6_250),
                    ..Default::default()
                }),
                final_text: "All tests passed.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    let frames: TurnFramesResponse = http
        .get(format!("{url}/fed/v1/turns/{}/frames", claimed.turn_id))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(frames.last_frame_seq, 5);
    assert_eq!(frames.frames.len(), 5);
    assert_eq!(frames.frames[4].raw_json, r#"{"line":5}"#);

    let activities: Value = http
        .get(format!("{url}/fed/v1/turns/{}/activities", claimed.turn_id))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!activities.as_array().unwrap().is_empty());

    let th_after = engine
        .get_studio_thread_detail(&owner, &thread_id, false)
        .await
        .unwrap();
    assert_eq!(th_after["runs"][0]["status"], "completed");

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 7: Summary Refresh (`btw` read-only, does NOT consume cursor)
// ============================================================================

#[tokio::test]
async fn e2e_summary_refresh_sees_latest_post_and_does_not_consume_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "sum-btw-site", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Summary Cursor Check".into(),
                body: Some("Initial context".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    let coder = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("codex@sum-btw-site".into()),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let coder_addr = coder["address"].as_str().unwrap().to_owned();

    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{coder_addr} initial task")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst = Uuid::new_v4();
    let c1 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    complete_turn(&worker_client, &c1, "sid-sum-1", "[NO_REPLY]", "[NO_REPLY]").await;

    // Assign summaryAgent and add unseen post #3 without mentioning @coder.
    http.put(format!("{url}/fed/v1/threads/{thread_id}/summary-agent"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "summaryAgent": coder_addr }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("Important unseen requirement #3".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let ref_resp: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/summary/refresh"))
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
    assert_eq!(ref_resp["status"], "queued");

    let c_sum = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected summary_refresh turn");
    assert_eq!(
        c_sum.input_snapshot.permission_auth.authorized_perm,
        "read-only"
    );
    assert_eq!(
        c_sum.input_snapshot.payload.metadata["wake_mode"],
        "summary_refresh"
    );
    complete_turn(
        &worker_client,
        &c_sum,
        "sid-sum-1",
        "**Goal:** Updated summary",
        "Summary updated",
    )
    .await;

    // Mention @coder on post #4 -> unseen post #3 MUST still be delivered in thread_context!
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{coder_addr} implement #3 now")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let c_real = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected real turn for #4");
    assert_eq!(
        c_real
            .input_snapshot
            .thread_context
            .iter()
            .map(|p| p.seq)
            .collect::<Vec<_>>(),
        vec![3],
        "summary_refresh must NOT consume post #3 from main session cursor"
    );

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 8: Fuse Review / Revise / Commit & Folded Isolation
// ============================================================================

#[tokio::test]
async fn e2e_thread_fuse_review_revise_commit_and_folded_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "fuse-site", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Thread Fuse Lifecycle".into(),
                body: Some("Start architecture discussion".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();

    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("Proposal: use SQLite WAL mode.".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("Agreed, also set busy_timeout=5000.".into()),
                in_reply_to: Some(2),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // 1. Create Fuse draft on [2, 3] and an overlapping draft B that must become `superseded`.
    let draft_a: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "sourceSeqs": [2, 3],
            "draftMarkdown": "### Agreement v1\n- Use SQLite WAL"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let draft_a_id = draft_a["id"].as_str().unwrap().to_owned();
    assert_eq!(draft_a["version"], 1);
    assert_eq!(draft_a["status"], "reviewing");

    let draft_b: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "sourceSeqs": [2, 3] }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let draft_b_id = draft_b["id"].as_str().unwrap().to_owned();

    // Stale expectedVersion -> 409 Conflict.
    let stale_patch = http
        .patch(format!(
            "{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "draftMarkdown": "stale", "expectedVersion": 99 }))
        .send()
        .await
        .unwrap();
    assert_eq!(stale_patch.status().as_u16(), 409);

    // Revise with comment -> bumps version & round.
    let rev_res: Value = http
        .post(format!(
            "{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}/revise"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "comment": "Specify busy_timeout=5000", "expectedVersion": 1 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_res["round"], 2);
    assert_eq!(rev_res["version"], 2);

    // Update draft Markdown then commit agreement #4.
    let upd_res: Value = http
        .patch(format!(
            "{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "draftMarkdown": "### Agreement v2\n- Use SQLite WAL with busy_timeout=5000",
            "expectedVersion": 2
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_res["version"], 3);

    let commit_res: Value = http
        .post(format!(
            "{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}/commit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "expectedVersion": 3 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(commit_res["status"], "committed");
    assert_eq!(commit_res["committedPostSeq"], 4);

    // Overlapping draft_b is marked `superseded`.
    let b_status: String = sqlx::query_scalar(
        "SELECT status FROM thread_fuse_drafts WHERE id = $1",
    )
    .bind(&draft_b_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(b_status, "superseded");

    // Default view hides folded #2/#3; include_folded=true shows all [1, 2, 3, 4].
    let compact = engine
        .get_studio_thread_detail(&alice, &thread_id, false)
        .await
        .unwrap();
    let compact_seqs: Vec<i64> = compact["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(compact_seqs, vec![1, 4]);
    assert_eq!(compact["posts"][1]["isAgreement"], true);
    assert_eq!(compact["posts"][1]["fusedSourceSeqs"], json!([2, 3]));

    let expanded = engine
        .get_studio_thread_detail(&alice, &thread_id, true)
        .await
        .unwrap();
    let expanded_seqs: Vec<i64> = expanded["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(expanded_seqs, vec![1, 2, 3, 4]);
    assert_eq!(expanded["posts"][1]["fusedIntoSeq"], 4);
    assert_eq!(expanded["posts"][2]["fusedIntoSeq"], 4);

    // New @reviewer sees [1, 4] and unseen_agreement_seqs == [4]; agent bridge hides folded by default.
    let reviewer = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("codex@fuse-site".into()),
                harness: Some("codex".into()),
                name: Some("reviewer".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let reviewer_addr = reviewer["address"].as_str().unwrap().to_owned();
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{reviewer_addr} review agreement")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let c_rev = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        c_rev
            .input_snapshot
            .thread_context
            .iter()
            .map(|p| p.seq)
            .collect::<Vec<_>>(),
        vec![1, 4]
    );
    assert_eq!(c_rev.input_snapshot.unseen_agreement_seqs, vec![4]);

    let agent_default: Value = http
        .get(format!("{url}/fed/v1/agent/thread"))
        .bearer_auth(&c_rev.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let default_seqs: Vec<i64> = agent_default["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(default_seqs, vec![1, 4, 5]);

    let agent_folded: Value = http
        .get(format!("{url}/fed/v1/agent/thread?include_folded=true"))
        .bearer_auth(&c_rev.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let folded_seqs: Vec<i64> = agent_folded["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(folded_seqs, vec![1, 2, 3, 4, 5]);

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 9: Cronjobs & URL Polling (ETag 304, json_match, background scheduler)
// ============================================================================

#[tokio::test]
async fn e2e_cronjobs_and_url_polling_cover_cron_conditional_etag_json_match_and_scheduler() {
    use axum::{
        Router,
        extract::State,
        http::{HeaderMap, StatusCode, header},
        response::IntoResponse,
        routing::get,
    };

    #[derive(Clone, Default)]
    struct MockUpstreamState {
        etag: Arc<Mutex<String>>,
        body: Arc<Mutex<String>>,
        last_auth: Arc<Mutex<Option<String>>>,
        saw_if_none_match: Arc<Mutex<Option<String>>>,
        alert_json: Arc<Mutex<String>>,
    }

    let upstream_state = MockUpstreamState {
        etag: Arc::new(Mutex::new("\"v1\"".to_owned())),
        body: Arc::new(Mutex::new("{\"release\":\"1.0.0\"}".to_owned())),
        last_auth: Arc::new(Mutex::new(None)),
        saw_if_none_match: Arc::new(Mutex::new(None)),
        alert_json: Arc::new(Mutex::new(
            "{\"alerts\":[{\"severity\":\"low\",\"msg\":\"nominal\"}]}".to_owned(),
        )),
    };

    let upstream_app = Router::new()
        .route(
            "/release",
            get(
                |State(st): State<MockUpstreamState>, headers: HeaderMap| async move {
                    *st.last_auth.lock().unwrap() = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let inm = headers
                        .get(header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *st.saw_if_none_match.lock().unwrap() = inm.clone();
                    let cur_etag = st.etag.lock().unwrap().clone();
                    if inm.as_deref() == Some(cur_etag.as_str()) {
                        return (
                            StatusCode::NOT_MODIFIED,
                            [(header::ETAG, cur_etag)],
                            String::new(),
                        )
                            .into_response();
                    }
                    let body = st.body.lock().unwrap().clone();
                    (
                        StatusCode::OK,
                        [
                            (header::ETAG, cur_etag),
                            (header::CONTENT_TYPE, "application/json".to_owned()),
                        ],
                        body,
                    )
                        .into_response()
                },
            ),
        )
        .route(
            "/alerts",
            get(|State(st): State<MockUpstreamState>| async move {
                let body = st.alert_json.lock().unwrap().clone();
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "application/json".to_owned())],
                    body,
                )
            }),
        )
        .with_state(upstream_state.clone());

    let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let upstream_base = format!("http://{}", upstream_listener.local_addr().unwrap());
    let upstream_handle = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "cron-site", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Ops Stream".into(),
                body: Some("Initialize ops monitoring thread".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();

    let sentinel = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("codex@cron-site".into()),
                harness: Some("codex".into()),
                name: Some("sentinel".into()),
                model: Some("gpt-5".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let sentinel_addr = sentinel["address"].as_str().unwrap().to_owned();

    // 1. Invalid cron expression -> 400.
    let bad_cron = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Bad Cron",
            "triggerKind": "cron",
            "cronExpr": "99 * * * *",
            "targetMode": "existing_thread",
            "threadId": thread_id,
            "promptTemplate": "Hello"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_cron.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Valid cronjob + RBAC isolation + manual trigger.
    let cron_job: Value = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Morning Standup",
            "enabled": true,
            "triggerKind": "cron",
            "cronExpr": "0 9 * * MON-FRI",
            "timezone": "+08:00",
            "targetMode": "existing_thread",
            "threadId": thread_id,
            "agentAddress": sentinel_addr,
            "promptTemplate": "Run daily health check for {{job_name}}"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let cron_job_id = cron_job["id"].as_str().unwrap().to_owned();
    assert!(cron_job["nextRunAt"].as_str().is_some());

    let bob_list: Value = http
        .get(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bob_list.as_array().unwrap().is_empty());

    let bob_run = http
        .post(format!("{url}/fed/v1/cronjobs/{cron_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_run.status(), reqwest::StatusCode::FORBIDDEN);

    let run_cron: Value = http
        .post(format!("{url}/fed/v1/cronjobs/{cron_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(run_cron["run"]["outcome"], "triggered");
    assert_eq!(run_cron["job"]["triggerCount"], 1);

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let claimed_cron = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected queued turn from cronjob");
    let cron_prompt = build_turn_prompt(&url, &claimed_cron);
    assert!(cron_prompt.contains("Run daily health check for Morning Standup"));
    complete_turn(&worker_client, &claimed_cron, "codex-sess-1", "Green.", "Done").await;

    // 3. on_change URL poller with masked Authorization header, baseline noop, 304 noop, and change trigger.
    let poll_job: Value = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Release Watcher",
            "enabled": false,
            "triggerKind": "url_poll",
            "intervalSecs": 60,
            "targetMode": "existing_thread",
            "threadId": thread_id,
            "agentAddress": sentinel_addr,
            "pollUrl": format!("{upstream_base}/release"),
            "pollMethod": "GET",
            "pollHeaders": {
                "Authorization": "Bearer secret-release-token",
                "Accept": "application/json"
            },
            "pollCondition": "on_change",
            "pollFireOnInitial": false,
            "promptTemplate": "Release changed (HTTP {{status}}): {{response}}"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let poll_job_id = poll_job["id"].as_str().unwrap().to_owned();
    assert_eq!(poll_job["pollHeaders"]["Authorization"], "••••••••");

    let poll_1: Value = http
        .post(format!("{url}/fed/v1/cronjobs/{poll_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "forcePrompt": false }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll_1["run"]["outcome"], "polled_noop");
    assert_eq!(
        upstream_state.last_auth.lock().unwrap().as_deref(),
        Some("Bearer secret-release-token")
    );

    let poll_2: Value = http
        .post(format!("{url}/fed/v1/cronjobs/{poll_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "forcePrompt": false }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll_2["run"]["outcome"], "polled_noop");
    assert_eq!(poll_2["run"]["httpStatus"], 304);
    assert_eq!(
        upstream_state.saw_if_none_match.lock().unwrap().as_deref(),
        Some("\"v1\"")
    );

    *upstream_state.etag.lock().unwrap() = "\"v2\"".to_owned();
    *upstream_state.body.lock().unwrap() = "{\"release\":\"2.0.0\"}".to_owned();
    let poll_3: Value = http
        .post(format!("{url}/fed/v1/cronjobs/{poll_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "forcePrompt": false }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll_3["run"]["outcome"], "triggered");
    assert_eq!(poll_3["job"]["triggerCount"], 1);

    // Delete job -> 404.
    http.delete(format!("{url}/fed/v1/cronjobs/{poll_job_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_del = http
        .get(format!("{url}/fed/v1/cronjobs/{poll_job_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(after_del.status(), reqwest::StatusCode::NOT_FOUND);

    upstream_handle.abort();
    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 10: User Secrets CRUD, Leased Capability Redemption & Audit Logs
// ============================================================================

#[tokio::test]
async fn user_secrets_crud_leased_capability_redemption_and_audit_e2e() {
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "secrets-site", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;

    let agent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent_base = format!("http://{}", agent_listener.local_addr().unwrap());
    let agent_app = chobits::federation::http::worker_agent_routes(engine.clone());
    let agent_srv = tokio::spawn(async move {
        let _ = axum::serve(
            agent_listener,
            agent_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let http = reqwest::Client::new();
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    // 1. Create encrypted secrets for Alice; verify ciphertext at rest in `user_secrets`.
    let gitea_sec: Value = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "GITEA_TOKEN",
            "description": "Private Gitea clone token",
            "value": "gitea_pat_super_secret_value_999"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let gitea_id = gitea_sec["id"].as_str().unwrap().to_owned();
    assert!(gitea_sec.get("value").is_none());

    let npm_sec: Value = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "NPM_TOKEN",
            "description": "Registry token",
            "value": "npm_secret_xyz"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let npm_id = npm_sec["id"].as_str().unwrap().to_owned();

    let dup_res = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "name": "GITEA_TOKEN", "value": "another" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_res.status(), reqwest::StatusCode::CONFLICT);

    let raw_ct: String = sqlx::query_scalar(
        "SELECT value_ciphertext_b64 FROM user_secrets WHERE id = $1",
    )
    .bind(&gitea_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(!raw_ct.contains("gitea_pat_super_secret_value_999"));

    // Bob isolation.
    let bob_list: Value = http
        .get(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(bob_list.as_array().unwrap().is_empty());
    let bob_detail = http
        .get(format!("{url}/fed/v1/me/secrets/{gitea_id}/accesses"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_detail.status(), reqwest::StatusCode::NOT_FOUND);

    // 2. Create thread & agent first so secret leases can be strictly bound (Finding 5).
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Clone Private Repo".into(),
                body: Some("Setup".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    let coder = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("codex@secrets-site".into()),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let coder_addr = coder["address"].as_str().unwrap().to_owned();

    // Reject ISO `P1M` TTL.
    let bad_ttl = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "secretIds": [gitea_id], "ttl": "P1M", "maxUses": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ttl.status(), reqwest::StatusCode::BAD_REQUEST);

    // Mint multi-select leases bound to this thread + target agent; URI must NOT leak raw token.
    let minted: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "secretIds": [gitea_id, npm_id],
            "ttl": "1mo1w1d1h30m",
            "maxUses": 2,
            "threadId": thread_id,
            "targetAgentAddress": coder_addr,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let leases = minted.as_array().unwrap();
    assert_eq!(leases.len(), 2);
    let gitea_lease_id = leases[0]["leaseId"].as_str().unwrap().to_owned();
    let npm_lease_id = leases[1]["leaseId"].as_str().unwrap().to_owned();
    assert_eq!(leases[0]["uri"].as_str().unwrap(), "chobits-secret-ref://GITEA_TOKEN");
    assert_eq!(leases[1]["uri"].as_str().unwrap(), "chobits-secret-ref://NPM_TOKEN");

    // Raw chobits-secret:// capability URI in post body MUST be rejected (Finding 5).
    let raw_uri_err = engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("bad chobits-secret://{}/GITEA_TOKEN", "a".repeat(32))),
                ..Default::default()
            },
            None,
            0,
        )
        .await;
    assert!(raw_uri_err.is_err());

    // Safe placeholder post with out-of-band secretLeaseIds binding.
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("Hi @{coder_addr}, clone using 🔒$GITEA_TOKEN and 🔒$NPM_TOKEN.")),
                secret_lease_ids: vec![gitea_lease_id.clone(), npm_lease_id.clone()],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&agent_base, Some(WORKER_TOKEN.into())).unwrap();
    let claimed = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected turn for @coder");

    assert!(claimed.secret_leases.contains_key("GITEA_TOKEN"));
    assert!(claimed.secret_leases.contains_key("NPM_TOKEN"));

    let prompt = build_turn_prompt(&agent_base, &claimed);
    assert!(!prompt.contains("chobits-secret://"), "{prompt}");
    assert!(!prompt.contains(&claimed.agent_token), "{prompt}");

    let redeem_gitea_url = format!("{agent_base}/fed/v1/agent/secrets/GITEA_TOKEN");
    let redeem_npm_url = format!("{agent_base}/fed/v1/agent/secrets/NPM_TOKEN");
    // Unauth and human x-auth-* fail 401 without consuming uses.
    assert_eq!(http.get(&redeem_gitea_url).send().await.unwrap().status(), 401);
    assert_eq!(
        http.get(&redeem_gitea_url)
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );

    // Redeem twice with active bound agent_token -> 200 OK; 3rd -> 404/410 (exhausted).
    for _ in 0..2 {
        let resp = http
            .get(&redeem_gitea_url)
            .bearer_auth(&claimed.agent_token)
            .header(reqwest::header::USER_AGENT, "curl/8.11.0")
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), reqwest::StatusCode::OK);
        assert_eq!(resp.text().await.unwrap(), "gitea_pat_super_secret_value_999");
    }
    let third_status = http
        .get(&redeem_gitea_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        matches!(
            third_status,
            reqwest::StatusCode::GONE | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::FORBIDDEN
        ),
        "unexpected status {third_status}"
    );

    // Revoke NPM lease -> denied.
    http.post(format!("{url}/fed/v1/me/secret-leases/{npm_lease_id}/revoke"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let npm_status = http
        .get(&redeem_npm_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        matches!(
            npm_status,
            reqwest::StatusCode::GONE | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::FORBIDDEN
        ),
        "unexpected status {npm_status}"
    );

    // Short TTL lease expires cleanly -> denied.
    let short_lease: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "secretIds": [gitea_id],
            "ttl": "40ms",
            "maxUses": 5,
            "threadId": thread_id,
            "targetAgentAddress": coder_addr,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(short_lease[0]["uri"].as_str().unwrap(), "chobits-secret-ref://GITEA_TOKEN");
    tokio::time::sleep(Duration::from_millis(80)).await;
    let exp_status = http
        .get(&redeem_gitea_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .status();
    assert!(
        matches!(
            exp_status,
            reqwest::StatusCode::GONE | reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::FORBIDDEN
        ),
        "unexpected status {exp_status}"
    );

    let audit: Value = http
        .get(format!("{url}/fed/v1/me/secrets/{gitea_id}/accesses"))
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
    let accesses = audit["accesses"].as_array().unwrap();
    assert_eq!(accesses.len(), 2);
    assert_eq!(accesses[0]["workerId"], "w-codex");
    assert_eq!(accesses[0]["harness"], "codex");
    assert_eq!(accesses[0]["agentAddress"], coder_addr);
    assert_eq!(accesses[0]["sourceIp"], "127.0.0.1");
    assert_eq!(accesses[0]["userAgent"], "curl/8.11.0");
    assert_eq!(accesses[0]["turnId"], claimed.turn_id.hyphenated().to_string());
    assert_eq!(accesses[0]["leaseUsedCount"], 2);
    assert_eq!(accesses[0]["leaseMaxUses"], 2);

    complete_turn(&worker_client, &claimed, "codex-sec-1", "Done.", "Done").await;
    agent_srv.abort();
    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 11: Bounded `session_lost` Recovery & Cursor Reset
// ============================================================================

#[tokio::test]
async fn e2e_session_lost_resets_thread_cursor_and_redelivers_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "sl-cursor-site", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Session Lost History Reset".into(),
                body: Some("step one context".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_id = th["id"].as_str().unwrap().to_owned();
    let coder = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_id.clone(),
                worker_address: Some("codex@sl-cursor-site".into()),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let coder_addr = coder["address"].as_str().unwrap().to_owned();

    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{coder_addr} step one")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst = Uuid::new_v4();
    let c1 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    complete_turn(&worker_client, &c1, "sid-before-loss", "Completed step one.", "Completed").await;

    // Silent post #4, wake post #5 -> report SessionLost at seq=1 with exact lost_session_id.
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("Silent background context before step two".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some(format!("@{coder_addr} step two please")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let c2 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    worker_client
        .checkpoint(
            c2.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-before-loss".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c2.attempt_id,
            &CheckpointRequest::SessionLost {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                lost_session_id: "sid-before-loss".into(),
                summary: "Upstream session evicted".into(),
            },
        )
        .await
        .unwrap();

    // Server retires old agent, provisions replacement with fresh UUIDv4, resets cursor, re-delivers history!
    let c3 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected re-queued turn after session_lost");
    assert_ne!(c3.conversation_address, c1.conversation_address);
    assert_eq!(c3.input_snapshot.session_recovery_count, 1);
    let ctx_seqs: Vec<u64> = c3
        .input_snapshot
        .thread_context
        .iter()
        .map(|p| p.seq)
        .collect();
    assert_eq!(ctx_seqs, vec![1, 2, 3, 4]);

    let old_retired: i64 = sqlx::query_scalar(
        "SELECT retired FROM agents WHERE site_id = $1 AND address = $2",
    )
    .bind(engine.site_id())
    .bind(c1.conversation_address.as_canonical())
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(old_retired, 1);

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 12: Agent Spawn Requests, Idempotency-Key & Discover Filtering
// ============================================================================

#[tokio::test]
async fn e2e_agent_spawn_requests_and_discover_filtering() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "iso-spawn", |cfg| {
        cfg.worker_entries = vec![worker_spec("codex", "workspace-write")];
    })
    .await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();

    // Populate loaded model catalog so spawn requests pass `models_loading` / `invalid_model`.
    http.post(format!("{url}/fed/v1/worker/models"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-codex",
            "harness": "codex",
            "default_model": "gpt-5.4",
            "models": [{
                "id": "gpt-5.4",
                "displayName": "GPT-5.4",
                "isDefault": true,
                "reasoningEfforts": ["medium", "high"],
                "defaultReasoningEffort": "medium"
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Publish a service resource for human discovery.
    let svc_addr = Address::new("codex", "iso-spawn").unwrap();
    engine
        .publish_local_resource(
            &svc_addr,
            ResourceKind::Service,
            "Codex worker",
            json!({ "harness": "codex" }),
            true,
            false,
        )
        .await
        .unwrap();

    let th_a = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Thread Alpha".into(),
                body: Some("Kick off thread alpha".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_a = th_a["id"].as_str().unwrap().to_owned();
    let alpha = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_a.clone(),
                worker_address: Some("codex@iso-spawn".into()),
                harness: Some("codex".into()),
                name: Some("alpha-agent".into()),
                model: Some("gpt-5.4".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("workspace-write".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let alpha_addr = alpha["address"].as_str().unwrap().to_owned();

    let th_b = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Thread Beta".into(),
                body: Some("Kick off thread beta".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let thread_b = th_b["id"].as_str().unwrap().to_owned();
    let beta = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: thread_b.clone(),
                worker_address: Some("codex@iso-spawn".into()),
                harness: Some("codex".into()),
                name: Some("beta-agent".into()),
                model: Some("gpt-5.4".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("read-only".into()),
                account_slot_id: None,
            },
        )
        .await
        .unwrap();
    let beta_addr = beta["address"].as_str().unwrap().to_owned();

    engine
        .submit_studio_post(
            &alice,
            &thread_a,
            SubmitPostReq {
                body: Some(format!("@{alpha_addr} work")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &thread_b,
            SubmitPostReq {
                body: Some(format!("@{beta_addr} inspect")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst = Uuid::new_v4();
    let c1 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    let c2 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    let (alpha_claim, beta_claim) = if c1.conversation_address.as_canonical() == alpha_addr {
        (c1, c2)
    } else {
        (c2, c1)
    };

    // 1. `/fed/v1/discover`: humans see directory resources; agent_token sees thread participants only.
    let human_disc: Value = http
        .get(format!("{url}/fed/v1/discover"))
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
    assert!(
        human_disc
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["kind"] == "service")
    );

    let agent_disc: Value = http
        .get(format!("{url}/fed/v1/discover"))
        .bearer_auth(&alpha_claim.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_entries = agent_disc.as_array().unwrap();
    assert!(agent_entries.iter().any(|e| e["address"] == alpha_addr));
    assert!(!agent_entries.iter().any(|e| e["address"] == beta_addr));

    // 2. `/fed/v1/agent/workers` returns loaded catalog.
    let catalog: Value = http
        .get(format!("{url}/fed/v1/agent/workers"))
        .bearer_auth(&alpha_claim.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(catalog[0]["harness"], "codex");
    assert_eq!(catalog[0]["modelsLoading"], false);
    assert_eq!(catalog[0]["defaultModel"], "gpt-5.4");

    // 3. Read-only agent cannot submit spawn request (403).
    let ro_resp = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&beta_claim.agent_token)
        .json(&json!({ "harness": "codex", "reason": "forbidden" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status().as_u16(), 403);

    // 4. Writable agent submits with Idempotency-Key -> 202 Accepted; exact replay returns same ID; conflict -> 409.
    let body1 = json!({
        "harness": "codex",
        "model": "gpt-5.4",
        "reasoningEffort": "high",
        "sandboxMode": "workspace-write",
        "name": "auditor-one",
        "reason": "Audit auth flow",
        "initialPrompt": "Please inspect src/auth.rs"
    });
    let r1_resp = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1_resp.status().as_u16(), 202);
    let req1: Value = r1_resp.json().await.unwrap();
    let req1_id = req1["id"].as_str().unwrap().to_owned();
    assert_eq!(req1["status"], "pending");

    let r1_replay: Value = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1_replay["id"], req1_id);

    let r1_conflict = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&json!({ "harness": "codex", "name": "different-name" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1_conflict.status().as_u16(), 409);

    let req2: Value = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .json(&json!({
            "harness": "codex",
            "name": "rejected-two",
            "reason": "Not needed"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let req2_id = req2["id"].as_str().unwrap().to_owned();

    complete_turn(&worker_client, &alpha_claim, "sid-a", "Done", "Done").await;
    complete_turn(&worker_client, &beta_claim, "sid-b", "Done", "Done").await;

    // 5. Approve req1 -> spawns auditor-one & publishes initial post waking it.
    let dec1: Value = http
        .post(format!("{url}/fed/v1/studio/spawn-requests/{req1_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "decision": "approve" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec1["status"], "approved");
    let spawned1 = dec1["spawnedAgentAddress"].as_str().unwrap().to_owned();
    assert!(dec1["initialPostSeq"].as_i64().is_some());

    let child_claim = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("spawned child with initialPrompt must wake");
    assert_eq!(child_claim.conversation_address.as_canonical(), spawned1);

    // 6. Reject req2 -> marked rejected without waking requester.
    let dec2: Value = http
        .post(format!("{url}/fed/v1/studio/spawn-requests/{req2_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "decision": "reject", "decisionNote": "use existing worker" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec2["status"], "rejected");
    assert_eq!(dec2["decisionNote"], "use existing worker");
    assert!(
        worker_client
            .claim(&ClaimTurnRequest {
                worker_id: "w-codex".into(),
                worker_instance_id: inst,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 60,
                wait_ms: 0,
            })
            .await
            .unwrap()
            .is_none(),
        "spawn decision itself must never wake the requester"
    );

    // 7. Archive / unarchive / delete lifecycle.
    let arch = http
        .post(format!("{url}/fed/v1/studio/agents/{spawned1}/archive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(arch.status().as_u16(), 200);

    let unarch: Value = http
        .post(format!("{url}/fed/v1/studio/agents/{spawned1}/unarchive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unarch["archived"], false);

    let del = http
        .delete(format!("{url}/fed/v1/studio/agents/{spawned1}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert!(del.status().is_success());

    for h in handles {
        h.abort();
    }
}
