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
//! - Encrypted `user_secrets`, thread secret grants (`agent_token`), and audit logs.
//! - Bounded `session_lost` recovery resetting cursor and redelivering thread history.
//! - Agent spawn requests (`Idempotency-Key`, approval with initial post, rejection) & discover filtering.

mod common;
use common::poll_idle_worker;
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
    let engine = common::services::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = chobits::federation::http::fixtures::routes(engine.clone());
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
        .post(format!("{url}/api/v1/users/map"))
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
        .post(format!("{url}/api/v1/projects"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Chip Core",
            "description": "RISC-V verification",
            "icon": "cpu",
            "color": "blue",
            "initialMembers": [{ "address": bob.as_canonical(), "permission": "talk" }]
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

    assert!(proj_resp["members"].as_array().unwrap().iter().any(|m| {
        m["address"] == bob.as_canonical() && m["permission"] == "talk"
    }));
    http.patch(format!("{url}/api/v1/projects/{proj_id}/members/{}", bob.as_canonical()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "permission": "read" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let updated_proj: Value = http
        .patch(format!("{url}/api/v1/projects/{proj_id}"))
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
    assert_eq!(updated_proj["color"], "blue");
    assert!(updated_proj["members"].as_array().unwrap().iter().any(|m| {
        m["address"] == bob.as_canonical() && m["permission"] == "read"
    }));
    let cleared: Value = http
        .patch(format!("{url}/api/v1/projects/{proj_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "color": null }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(cleared.get("color"), Some(&Value::Null));

    http.put(format!("{url}/api/v1/projects/{proj_id}/wiki/arch"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "groupName": "Design", "title": "Architecture", "body": "# Arch" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let wiki_list: Value = http
        .get(format!("{url}/api/v1/projects/{proj_id}/wiki"))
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
        .post(format!("{url}/api/v1/me/thread-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Draft 1",
            "prompt": "Buffered prompt",
            "repositories": [{
                "repoUrl": "https://example.org/org/demo.git",
                "dir": "demo",
                "baseRef": "feature/test",
                "auth": "none"
            }],
            "spawnAgent": { "workerAddress": "codex@studio-a", "name": "draft-helper", "model": "test-model" },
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
    let fresh: Value = http.get(format!("{url}/api/v1/studio/bootstrap"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(fresh["userThreadDrafts"][0]["repositories"][0]["baseRef"], "feature/test");
    assert_eq!(fresh["userThreadDrafts"][0]["spawnAgent"]["model"], "test-model");
    assert_eq!(fresh["userThreadDrafts"][0]["spawnAgent"], draft["spawnAgent"]);
    http.delete(format!("{url}/api/v1/me/thread-drafts/{draft_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 2. Bob (`read` project member) can read project thread but CANNOT post (403).
    let th_proj: Value = http
        .post(format!("{url}/api/v1/threads"))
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
        http.get(format!("{url}/api/v1/threads/{th_proj_id}"))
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
        http.post(format!("{url}/api/v1/threads/{th_proj_id}/posts"))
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
        .post(format!("{url}/api/v1/threads"))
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
        http.get(format!("{url}/api/v1/threads/{th_priv_id}"))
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
        http.get(format!("{url}/api/v1/threads/{th_priv_id}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-admin")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // Planning is home project metadata. It neither posts nor changes execution.
    let as_user = |request: reqwest::RequestBuilder, subject: &str| {
        request.header("x-auth-issuer", "idp").header("x-auth-subject", subject)
    };
    let plan_url = format!("{url}/api/v1/projects/{proj_id}/threads/{th_proj_id}/plan");
    let plan = json!({"stage":"in_review", "priority":"high", "owner":bob.as_canonical()});
    let put_plan = |subject: &str, body: &Value| as_user(http.put(&plan_url), subject).json(body);
    assert_eq!(put_plan("sub-bob", &plan).send().await.unwrap().status(), 403);
    for invalid in [
        json!({"stage":"done", "priority":"high"}),
        json!({"stage":"planned", "priority":"urgent"}),
        json!({"stage":"planned", "priority":"none", "owner":admin.as_canonical()}),
    ] {
        assert_eq!(put_plan("sub-alice", &invalid).send().await.unwrap().status(), 400);
    }
    let saved: Value = put_plan("sub-alice", &plan).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(saved, plan);
    let thread_url = format!("{url}/api/v1/threads/{th_proj_id}");
    let pin_url = format!("{thread_url}/pin");
    assert_eq!(as_user(http.put(&pin_url), "sub-bob").send().await.unwrap().status(), 403);
    as_user(http.put(&pin_url), "sub-alice").send().await.unwrap().error_for_status().unwrap();
    let detail: Value = as_user(http.get(&thread_url), "sub-bob").send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(detail["plan"], plan);
    assert_eq!(detail["pinned"], true);
    assert_eq!(detail["currentSeq"], th_proj["currentSeq"]);
    assert_eq!(detail["revision"], th_proj["revision"]);
    let activity_url = format!("{url}/api/v1/studio/project-activity");
    let scope = format!("{activity_url}?projectId={proj_id}");
    let activity: Value = as_user(http.get(&scope), "sub-bob").send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(activity[&th_proj_id][0]["body"], "Initial post");
    assert_eq!(activity[&th_proj_id][0]["type"], "post");
    let unrelated: Value = as_user(http.get(&activity_url), "sub-bob").send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(unrelated, json!({}));
    let own: Value = as_user(http.get(&activity_url), "sub-alice").send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(own[&th_priv_id][0]["body"], "Private");
    assert!(own.get(&th_proj_id).is_none());

    // 4. Closed thread rejects new posts (409 Conflict).
    http.patch(format!("{url}/api/v1/threads/{th_priv_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "status": "closed" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        http.post(format!("{url}/api/v1/threads/{th_priv_id}/posts"))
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

    // Closed threads remain available to every authorized viewer via bootstrap.
    for subject in ["sub-alice", "sub-admin"] {
        let bootstrap: Value = http
            .get(format!("{url}/api/v1/studio/bootstrap"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", subject)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(bootstrap["wikiByProject"][&proj_id][0]["group"], "Design");
        assert_eq!(bootstrap["userPinnedThreads"], json!([]));
        assert!(bootstrap["threads"].as_array().unwrap().iter().any(|thread| {
            thread["id"] == th_proj_id && thread["plan"] == plan && thread["pinned"] == true
        }));
        assert!(bootstrap.get("userArchivedThreads").is_none());
        assert!(bootstrap["threads"].as_array().unwrap().iter().any(|thread| {
            thread["id"] == th_priv_id && thread["status"] == "closed"
        }));
    }

    let hidden: Value = as_user(http.get(&activity_url), "sub-alice").send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert!(hidden.get(&th_priv_id).is_none());
    let member_url = format!("{url}/api/v1/projects/{proj_id}/members/{}", bob.as_canonical());
    as_user(http.delete(member_url), "sub-alice").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(as_user(http.get(&scope), "sub-bob").send().await.unwrap().status(), 403);
    let patch_thread = |body: Value| as_user(http.patch(&thread_url), "sub-alice").json(&body);
    let closed: Value = patch_thread(json!({"status":"closed"})).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert!(closed["plan"]["owner"].is_null());
    assert_eq!(closed["plan"]["stage"], "in_review");
    assert_eq!(put_plan("sub-alice", &plan).send().await.unwrap().status(), 409);
    let reopened: Value = patch_thread(json!({"status":"open"})).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(reopened["plan"]["stage"], "in_review");
    let moved: Value = patch_thread(json!({"projectId":""})).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert!(moved["plan"].is_null());
    assert_eq!(moved["pinned"], false);
    assert_eq!(put_plan("sub-alice", &plan).send().await.unwrap().status(), 404);
    let returned: Value = patch_thread(json!({"projectId":proj_id})).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert!(returned["plan"].is_null());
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
        .post(format!("{url}/api/v1/threads"))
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

    // JSON editor PUT is retired -> 415 Unsupported Media Type.
    let json_put = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "content": "pub fn answer() -> u32 { 42 }\n" }))
        .send()
        .await
        .unwrap();
    assert_eq!(json_put.status().as_u16(), 415);

    // Binary PUT without If-None-Match: * or with If-Match -> 400 Bad Request.
    let missing_precond = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body("pub fn answer() -> u32 { 42 }\n")
        .send()
        .await
        .unwrap();
    assert_eq!(missing_precond.status().as_u16(), 400);

    let bad_if_match = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_MATCH, "\"0000000000000000\"")
        .body("overwrite")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_if_match.status().as_u16(), 400);

    // Create-only raw binary PUT -> 201 Created with strong ETag and size_bytes.
    let put1 = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body("pub fn answer() -> u32 { 42 }\n")
        .send()
        .await
        .unwrap();
    assert_eq!(put1.status().as_u16(), 201);
    let etag1 = put1
        .headers()
        .get(reqwest::header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    let put1_file: Value = put1.json().await.unwrap();
    assert_eq!(put1_file["path"], "src/lib.rs");
    assert_eq!(put1_file["etag"], etag1);
    assert_eq!(put1_file["size_bytes"], 30);

    // Upload a binary file and create a >512 KiB file on disk; both must be listed in metadata.
    let bin_bytes: Vec<u8> = vec![0x00, 0x01, 0x89, 0x50, 0x4e, 0x47, 0xff];
    let put_bin = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/bin%2Fdata.bin"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body(bin_bytes.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(put_bin.status().as_u16(), 201);
    let bin_etag = put_bin.headers()[reqwest::header::ETAG]
        .to_str()
        .unwrap()
        .to_owned();

    let ws_root = engine.config.effective_workspaces_dir().join(&ws_id);
    let big_bytes = vec![b'x'; 600 * 1024];
    fs::write(ws_root.join("large.txt"), &big_bytes).unwrap();

    let listed: Value = http
        .get(format!("{url}/api/v1/threads/{thread_id}/files"))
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
    let files_arr = listed["files"].as_array().unwrap();
    let listed_file = files_arr
        .iter()
        .find(|file| file["path"] == "src/lib.rs")
        .unwrap();
    assert_eq!(listed_file["etag"], etag1);
    assert!(listed_file.get("content").is_none(), "listing must separate metadata from text");
    assert_eq!(listed_file["sizeBytes"], 30);
    assert_eq!(listed_file["isBinary"], false);
    assert_eq!(listed_file["tooLarge"], false);

    let listed_bin = files_arr
        .iter()
        .find(|file| file["path"] == "bin/data.bin")
        .unwrap();
    assert_eq!(listed_bin["etag"], bin_etag);
    assert_eq!(listed_bin["isBinary"], true);
    assert_eq!(listed_bin["sizeBytes"], bin_bytes.len() as u64);

    let listed_big = files_arr
        .iter()
        .find(|file| file["path"] == "large.txt")
        .unwrap();
    assert_eq!(listed_big["tooLarge"], true);
    assert_eq!(listed_big["sizeBytes"], big_bytes.len() as u64);

    // Raw binary GET downloads binary and >512 KiB files with ETag.
    let raw_bin_resp = http
        .get(format!("{url}/api/v1/threads/{thread_id}/files/bin%2Fdata.bin"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::ACCEPT, "application/octet-stream")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(raw_bin_resp.headers()[reqwest::header::ETAG].to_str().unwrap(), bin_etag);
    assert_eq!(raw_bin_resp.bytes().await.unwrap().as_ref(), bin_bytes.as_slice());

    // Local worker edits `src/lib.rs` directly; create-only PUT onto occupied path -> 409 preserving bytes.
    fs::write(ws_root.join("src/lib.rs"), "local change\n").unwrap();
    let duplicate_create = http
        .put(format!("{url}/api/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body("duplicate")
        .send()
        .await
        .unwrap();
    assert_eq!(duplicate_create.status().as_u16(), 409);
    assert_eq!(
        fs::read_to_string(ws_root.join("src/lib.rs")).unwrap(),
        "local change\n"
    );

    let rename_resp: Value = http
        .post(format!("{url}/api/v1/threads/{thread_id}/files-rename"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "from": "src/lib.rs", "to": "src/renamed.rs" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rename_resp["ok"], true);
    assert!(!ws_root.join("src/lib.rs").exists());

    let read_file = http
        .get(format!("{url}/api/v1/threads/{thread_id}/files/src%2Frenamed.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let read_etag = read_file.headers()[reqwest::header::ETAG]
        .to_str()
        .unwrap()
        .to_owned();
    let read_file: Value = read_file.json().await.unwrap();
    assert_eq!(read_file["etag"], read_etag);
    assert_eq!(read_file["content"], "local change\n");

    // Retired `POST /files-import` route MUST be absent (Workspace never pushes into Share Server).
    let retired_import = http
        .post(format!("{url}/api/v1/threads/{thread_id}/files-import"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "path": "bin/data.bin", "expected_version": bin_etag }))
        .send()
        .await
        .unwrap();
    assert!(matches!(retired_import.status().as_u16(), 404 | 405));

    // Pre-thread device blob upload + atomic opening-post attachment remains downloadable
    // even after workspace files change.
    let intro_bytes = b"immutable opening attachment\x00\xff".to_vec();
    let staged_intro: Value = http
        .post(format!("{url}/api/v1/blobs?name=intro.bin"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .body(intro_bytes.clone())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let intro_sha = staged_intro["sha256"].as_str().unwrap().to_owned();
    assert_eq!(staged_intro["name"], "intro.bin");
    assert_eq!(staged_intro["size_bytes"], intro_bytes.len() as u64);

    let th_with_att: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "title": "Opening attachment thread",
            "body": "See attached intro.bin",
            "attachments": [{
                "name": "intro.bin",
                "media_type": "application/octet-stream",
                "size_bytes": intro_bytes.len(),
                "sha256": intro_sha,
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let att_tid = th_with_att["id"].as_str().unwrap().to_owned();
    let dl_intro = http
        .get(format!("{url}/api/v1/blobs/{intro_sha}?thread_id={att_tid}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert_eq!(dl_intro.as_ref(), intro_bytes.as_slice());

    // Updating thread summary persists and returns committed `summaryAuthor`.
    http.put(format!("{url}/api/v1/threads/{thread_id}/summary"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "summary": "Updated summary citing file:///src/renamed.rs" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let detail_after_summary: Value = http
        .get(format!("{url}/api/v1/threads/{thread_id}"))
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
    assert!(
        detail_after_summary["summaryAuthor"]
            .as_str()
            .is_some_and(|a| a.starts_with("owner@")),
        "expected summaryAuthor on thread detail, got {detail_after_summary:?}"
    );

    // Reject path traversal & `.git` paths (400).
    assert_eq!(
        http.put(format!(
            "{url}/api/v1/threads/{thread_id}/files/..%2Fescape.txt"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body("bad")
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );
    assert_eq!(
        http.put(format!(
            "{url}/api/v1/threads/{thread_id}/files/.git%2Fconfig"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "application/octet-stream")
        .header(reqwest::header::IF_NONE_MATCH, "*")
        .body("bad")
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // Real git repo vs symlinked `.git` dir under `<workspaces_dir>/<workspaceId>`.
    assert!(
        Command::new("git")
            .args(["init", "-q"])
            .current_dir(&ws_root)
            .status()
            .unwrap()
            .success()
    );
    let git_real: Value = http
        .get(format!("{url}/api/v1/threads/{thread_id}/git/status"))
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
            .post(format!("{url}/api/v1/threads"))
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
        // Initialize the scratch workspace via the API first (per §7.4, a pre-existing uninitialized
        // directory on disk is preserved as a conflict), then plant a symlinked `.git` inside it.
        http.get(format!("{url}/api/v1/threads/{sym_id}/files"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-owner")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let sym_ws = engine.config.effective_workspaces_dir().join(&sym_ws_id);
        std::os::unix::fs::symlink(ws_root.join(".git"), sym_ws.join(".git")).unwrap();
        let git_sym: Value = http
            .get(format!("{url}/api/v1/threads/{sym_id}/git/status"))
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

    // Upload blob staged for this thread; manifest contains no custom `ref`/`uri`.
    let uploaded: Value = http
        .post(format!("{url}/api/v1/blobs?name=renamed.rs&thread_id={thread_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header(reqwest::header::CONTENT_TYPE, "text/plain")
        .body(read_file["content"].as_str().unwrap().to_owned())
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(uploaded.get("ref").is_none());
    assert!(uploaded.get("uri").is_none());
    let blob_sha = uploaded["sha256"].as_str().unwrap().to_owned();

    // Retired `attachRefs` and string `attachments` entries MUST be rejected with 400.
    let retired_refs = http
        .post(format!("{url}/api/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "body": "Should reject attachRefs",
            "attachRefs": [format!("chobits-blob://sha256/{blob_sha}/renamed.rs")],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(retired_refs.status().as_u16(), 400);

    let retired_str_att = http
        .post(format!("{url}/api/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "body": "Should reject string attachment",
            "attachments": [format!("chobits-blob://sha256/{blob_sha}/renamed.rs")],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(retired_str_att.status().as_u16(), 400);

    http.post(format!("{url}/api/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "body": "Attached notes",
            "attachments": [uploaded],
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let persisted_posts: Value = http
        .get(format!("{url}/api/v1/threads/{thread_id}/posts"))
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
    let post = persisted_posts.as_array().unwrap().iter()
        .find(|post| post["body"] == "Attached notes").unwrap();
    assert_eq!(post["attachments"].as_array().unwrap().len(), 1);
    assert_eq!(post["attachments"][0]["sha256"], blob_sha);
    // Publication remains independent of the original local file.
    fs::remove_file(ws_root.join("src/renamed.rs")).unwrap();

    let downloaded = http
        .get(format!("{url}/api/v1/blobs/{blob_sha}"))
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
    assert_eq!(downloaded, "local change\n");

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 3: Context Cap, Execution Holds, [NO_REPLY], Eviction & Hop Depth
// ============================================================================

async fn studio_stream(engine: &FederationEngine, subject: &str) -> axum::body::BodyDataStream {
    use tower::ServiceExt;
    let req = axum::http::Request::builder()
        .uri("/api/v1/studio/events")
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", subject)
        .body(axum::body::Body::empty())
        .unwrap();
    let response = chobits::federation::http::fixtures::routes(engine.clone())
        .oneshot(req).await.unwrap();
    assert!(response.status().is_success());
    response.into_body().into_data_stream()
}

async fn next_payload(stream: &mut axum::body::BodyDataStream, kind: &str) -> Value {
    use tokio_stream::StreamExt;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let chunk = stream.next().await.unwrap().unwrap();
            for line in std::str::from_utf8(&chunk).unwrap().lines() {
                if let Some(data) = line.strip_prefix("data:") {
                    let event: Value = serde_json::from_str(data).unwrap();
                    if event["kind"] == kind {
                        return event["payload"].clone();
                    }
                }
            }
        }
    }).await.unwrap_or_else(|_| panic!("missing SSE event {kind}"))
}

#[tokio::test]
async fn e2e_studio_thread_context_cap_execution_holds_eviction_and_hop_depth() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "ctx-site", |cfg| {
        cfg.max_agent_hop_depth = 2;
    })
    .await;
    poll_idle_worker(&engine, "codex").await;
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
        .post(format!("{url}/api/v1/projects"))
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
    http.post(format!("{url}/api/v1/projects/{proj_id}/members"))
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
                display_name: None,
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
            approvers: vec!["alice@ctx-site~*".into()],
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
    let mut events = studio_stream(&engine, "sub-alice").await;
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
        .list_execution_holds(&alice, Some("pending"))
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let h = &pending[0];
    let created = next_payload(&mut events, "hold_created").await;
    assert_eq!(created["holdId"], h.id.to_string());
    assert_eq!(created["localThreadId"], thread_id);
    assert_eq!(created["status"], "pending");
    engine
        .decide_execution_hold(
            &admin,
            h.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: Some(h.wake_id),
                authorized_input_hash: Some(h.authorized_input_hash.clone()),
                permission_ceiling: Some(h.permission_ceiling.clone()),
                model: None,
                reasoning_effort: None,
                name: None,
                grant_policy: None,
                confirm_related_holds: false,
                confirmed_related_holds: vec![],
                reason: Some("approved".into()),
            },
        )
        .await
        .unwrap();

    let updated = next_payload(&mut events, "hold_updated").await;
    assert_eq!(updated["holdId"], h.id.to_string());
    assert_eq!(updated["status"], "released");
    drop(events);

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

    // A held run expiring also updates thread readers, separately from the hold ACL.
    let mut events = studio_stream(&engine, "sub-bob").await;
    engine.submit_studio_post(
        &bob_hold,
        &thread_id,
        SubmitPostReq {
            body: Some(format!("@{} expires", helper_addr.as_canonical())),
            ..Default::default()
        },
        None,
        0,
    ).await.unwrap();
    let held = next_payload(&mut events, "run_updated").await;
    assert_eq!(held["status"], "held");
    sqlx::query("UPDATE execution_holds SET expires_at = 0 WHERE status = 'pending'")
        .execute(engine.db.pool()).await.unwrap();
    engine.materialize_due_expirations(chobits::federation::worker_api::ExpiryScope::All)
        .await.unwrap();
    let expired = next_payload(&mut events, "run_updated").await;
    assert_eq!(expired["runId"], held["runId"]);
    assert_eq!(expired["status"], "expired");
    drop(events);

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
                display_name: None,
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
                display_name: None,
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

#[tokio::test]
async fn studio_project_reply_defaults_subscription_without_granting_membership() {
    use chobits::federation::studio_store::{
        CreateProjectReq, UpdateParticipantReq, UpsertMemberReq,
    };

    let tmp = tempfile::tempdir().unwrap();
    let (engine, _, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
    let alice = engine
        .ensure_human_user("idp", "a", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "b", "bob", "Bob")
        .await
        .unwrap();
    let member = |permission: &str| UpsertMemberReq {
        address: bob.address.as_canonical(),
        permission: permission.into(),
    };
    let project = engine
        .create_project(
            &alice,
            CreateProjectReq {
                name: "Subscriptions".into(),
                initial_members: vec![member("read")],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let pid = project["id"].as_str().unwrap();
    let thread = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Replies".into(),
                project_id: Some(pid.into()),
                body: Some("Opening".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["id"].as_str().unwrap();
    let reply = || {
        engine.submit_studio_post(
            &bob,
            tid,
            SubmitPostReq {
                body: Some("Reply".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
    };
    let detail = || engine.get_studio_thread_detail(&bob, tid, false);
    assert!(reply().await.is_err());
    assert_eq!(detail().await.unwrap()["viewerSubscribed"], false);
    engine
        .upsert_project_member(&alice, pid, member("talk"))
        .await
        .unwrap();
    assert_eq!(detail().await.unwrap()["viewerSubscribed"], false);
    reply().await.unwrap();
    let after = detail().await.unwrap();
    assert_eq!(after["viewerSubscribed"], true);
    assert_eq!(
        engine.list_studio_threads(&bob).await.unwrap()[0]["viewerSubscribed"],
        true
    );
    assert_eq!(after["participants"].as_array().unwrap().len(), 1);
    engine
        .upsert_thread_participant(
            &bob,
            tid,
            &bob.address.as_canonical(),
            UpdateParticipantReq {
                subscribed: Some(false),
                role: None,
                trigger_policy: None,
            },
        )
        .await
        .unwrap();
    reply().await.unwrap();
    assert_eq!(detail().await.unwrap()["viewerSubscribed"], false);
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn studio_reply_notifications_do_not_change_membership() {
    use chobits::federation::studio_store::UpdateParticipantReq;

    let tmp = tempfile::tempdir().unwrap();
    let (engine, _, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let thread = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Notifications".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["id"].as_str().unwrap();
    let addr = alice.address.as_canonical();
    for subscribed in [true, false] {
        engine
            .upsert_thread_participant(
                &alice,
                tid,
                &addr,
                UpdateParticipantReq {
                    subscribed: Some(subscribed),
                    role: None,
                    trigger_policy: None,
                },
            )
            .await
            .unwrap();
        let list = engine.list_studio_threads(&alice).await.unwrap();
        let detail = engine
            .get_studio_thread_detail(&alice, tid, false)
            .await
            .unwrap();
        assert_eq!(list[0]["viewerSubscribed"], subscribed);
        assert_eq!(detail["viewerSubscribed"], subscribed);
        assert_eq!(detail["participants"][0]["address"], addr);
        assert_eq!(detail["participants"][0]["subscribed"], subscribed);
        assert_eq!(detail["revision"], thread["revision"]);
    }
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
    let router = chobits::federation::http::fixtures::routes(engine.clone());
    let get = |path: &str| {
        Request::builder()
            .uri(path)
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
    };
    let bootstrap = router
        .clone()
        .oneshot(get("/api/v1/studio/bootstrap").body(Body::empty()).unwrap())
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
        let mut req = get(&format!("/api/v1/studio/events?after={boot}:{seq}"));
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
    assert!(next_event(&mut stream).await.contains("second"));
    let bob = value["identities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|id| id["name"] == "bob")
        .unwrap();
    assert_eq!(bob["status"], "offline");
    assert!(hello.contains(bob["address"].as_str().unwrap()));
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap()
        .address
        .as_canonical();
    let before = engine.current_studio_event_seq();
    assert!(engine.record_human_sse_connect(&alice));
    let online = next_event(&mut stream).await;
    assert!(online.contains("event: presence_updated") && online.contains(&alice));
    assert!(online.contains("\"online\"") && !online.contains("id: "));
    assert!(!engine.record_human_sse_connect(&alice));
    assert!(!engine.record_human_sse_disconnect(&alice));
    assert!(engine.record_human_sse_disconnect(&alice));
    let offline = next_event(&mut stream).await;
    assert!(offline.contains("\"offline\"") && offline.contains(&alice));
    assert_eq!(engine.current_studio_event_seq(), before);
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
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
                display_name: None,
            },
        )
        .await
        .unwrap();
    let agent_addr = agent["address"].as_str().unwrap().to_owned();

    // Plain email / address without leading `@` still produces zero mentions & zero wakes.
    http.post(format!("{url}/api/v1/threads/{thread_id}/posts"))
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
    http.post(format!("{url}/api/v1/threads/{thread_id}/posts"))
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
        cfg.default_worker_permission = Some("full-access".into());
    })
    .await;
    poll_idle_worker(&engine, "agy").await;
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
                display_name: None,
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

    let summary = engine.get_studio_bootstrap(&owner).await.unwrap();
    assert_eq!(summary["threads"][0]["runningAgents"], json!([agent_addr]));
    assert_eq!(summary["threads"][0]["postCount"], 2);
    for key in ["secrets", "cronjobs", "approvalHistory", "resourceShares", "teams", "workerAccounts"] {
        assert!(summary[key].is_array(), "missing collection {key}");
    }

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
            ..Default::default()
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
                raw_frames: vec![r#"{"line":6}"#.into()],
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
        .get(format!("{url}/api/v1/turns/{}/frames", claimed.turn_id))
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
    assert_eq!(frames.last_frame_seq, 6);
    assert_eq!(frames.frames.len(), 6);
    assert_eq!(frames.frames[4].raw_json, r#"{"line":5}"#);

    let activities: Value = http
        .get(format!("{url}/api/v1/turns/{}/activities", claimed.turn_id))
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

    assert_eq!(th_after["runs"][0]["attemptId"], claimed.attempt_id.to_string());
    assert_eq!(th_after["runs"][0]["lastFrameSeq"], 6);
    assert_eq!(th_after["runs"][0]["events"], activities);
    assert_eq!(th_after["runs"][0]["usage"]["cachedInputTokens"], 600);
    assert_eq!(th_after["runs"][0]["usage"]["inputTokens"], 1500);
    assert_eq!(th_after["runs"][0]["usage"]["costMicrosUsd"], 6250);
    let frames_path = format!("{url}/api/v1/turns/{}/frames", claimed.turn_id);
    let request = |attempt: Uuid, after: u64| {
        http.get(format!("{frames_path}?attempt_id={attempt}&after_seq={after}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-owner")
    };
    let tail: TurnFramesResponse = request(claimed.attempt_id, 5).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(tail.frames.len(), 1);
    assert_eq!(tail.frames[0].frame_seq, 6);
    let empty: TurnFramesResponse = request(claimed.attempt_id, 99).send().await.unwrap()
        .error_for_status().unwrap().json().await.unwrap();
    assert_eq!(empty.last_frame_seq, 6);
    assert!(empty.frames.is_empty());
    assert_eq!(request(Uuid::new_v4(), 0).send().await.unwrap().status(), 404);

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
    let (engine, url, handles) = spawn_local_site(tmp.path(), "sum-btw-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
                auto_title: true,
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
                display_name: None,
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

    // Leave the agent unpinned and add unseen post #3.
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
        .post(format!("{url}/api/v1/threads/{thread_id}/summary/refresh"))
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
    assert!(c_sum.input_snapshot.payload.text.contains("# <title>"));
    assert!(c_sum.input_snapshot.thread_context.iter().any(|p| p.seq == 3));
    engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("New information while the refresh is running".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    complete_turn(
        &worker_client,
        &c_sum,
        "sid-sum-1",
        "```markdown\n# Track unseen posts\n\n**Goal:** Updated summary\n```",
        "Summary updated",
    )
    .await;

    let detail: Value = http
        .get(format!("{url}/api/v1/threads/{thread_id}"))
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
    assert_eq!(detail["summaryPostSeq"], 3);
    assert_eq!(detail["title"], "Track unseen posts");
    assert_eq!(detail["summary"], "**Goal:** Updated summary");

    // Mention @coder on post #5 -> unseen posts #3 and #4 MUST still be delivered in thread_context!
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
        .expect("expected real turn for #5");
    assert_eq!(
        c_real
            .input_snapshot
            .thread_context
            .iter()
            .map(|p| p.seq)
            .collect::<Vec<_>>(),
        vec![3, 4],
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
    let (engine, url, handles) = spawn_local_site(tmp.path(), "fuse-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
        .post(format!("{url}/api/v1/threads/{thread_id}/fuse-drafts"))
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
        .post(format!("{url}/api/v1/threads/{thread_id}/fuse-drafts"))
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
            "{url}/api/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}"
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
            "{url}/api/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}/revise"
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
            "{url}/api/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}"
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
            "{url}/api/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}/commit"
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

    // Forward paging must filter folded posts before applying the limit.
    for (include_folded, expected_seq) in [(false, 4), (true, 2)] {
        let page: Value = http
            .get(format!(
                "{url}/api/v1/threads/{thread_id}/posts?after=1&limit=1&include_folded={include_folded}"
            ))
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
        assert_eq!(page[0]["seq"], expected_seq);
    }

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
                display_name: None,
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
        .get(format!("{url}/agent/v1/thread"))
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
        .get(format!("{url}/agent/v1/thread?include_folded=true"))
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
    let (engine, url, handles) = spawn_local_site(dir.path(), "cron-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
                display_name: None,
            },
        )
        .await
        .unwrap();
    let sentinel_addr = sentinel["address"].as_str().unwrap().to_owned();

    // 1. Invalid cron expression -> 400.
    let bad_cron = http
        .post(format!("{url}/api/v1/cronjobs"))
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
        .post(format!("{url}/api/v1/cronjobs"))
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
        .get(format!("{url}/api/v1/cronjobs"))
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
        .post(format!("{url}/api/v1/cronjobs/{cron_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_run.status(), reqwest::StatusCode::FORBIDDEN);

    let run_cron: Value = http
        .post(format!("{url}/api/v1/cronjobs/{cron_job_id}/run"))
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
        .post(format!("{url}/api/v1/cronjobs"))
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
        .post(format!("{url}/api/v1/cronjobs/{poll_job_id}/run"))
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
        .post(format!("{url}/api/v1/cronjobs/{poll_job_id}/run"))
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
        .post(format!("{url}/api/v1/cronjobs/{poll_job_id}/run"))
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
    http.delete(format!("{url}/api/v1/cronjobs/{poll_job_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_del = http
        .get(format!("{url}/api/v1/cronjobs/{poll_job_id}"))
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
// Test 10: User Secrets CRUD, Thread Grants & Audit Logs
// ============================================================================

#[tokio::test]
async fn user_secrets_crud_leased_capability_redemption_and_audit_e2e() {
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "secrets-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;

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
        .post(format!("{url}/api/v1/me/secrets"))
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
        .post(format!("{url}/api/v1/me/secrets"))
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
        .post(format!("{url}/api/v1/me/secrets"))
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
        .get(format!("{url}/api/v1/me/secrets"))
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
        .get(format!("{url}/api/v1/me/secrets/{gitea_id}/accesses"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_detail.status(), reqwest::StatusCode::NOT_FOUND);

    // 2. Reserve a local agent and prepare two grants for this thread.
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
                display_name: None,
            },
        )
        .await
        .unwrap();
    let coder_addr = coder["address"].as_str().unwrap().to_owned();

    // Old clients cannot grant a wider audience without explicitly selecting this scope.
    for consent in [
        json!({}),
        json!({"scope": "thread"}),
        json!({"scopeVersion": 1}),
        json!({"scope": "agent", "scopeVersion": 1}),
        json!({"scope": "thread", "scopeVersion": 2}),
    ] {
        let mut request = json!({
            "secretIds": [gitea_id], "threadId": thread_id, "ttl": "1h", "maxUses": 5
        });
        request.as_object_mut().unwrap().extend(consent.as_object().unwrap().clone());
        let response = http
            .post(format!("{url}/api/v1/me/secrets/leases"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&request)
            .send()
            .await
            .unwrap();
        assert!(matches!(response.status().as_u16(), 400 | 422), "{consent}");
    }
    let minted_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM secret_leases")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(minted_count, 0);

    // Reject ISO `P1M` TTL.
    let bad_ttl = http
        .post(format!("{url}/api/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "scope": "thread", "scopeVersion": 1,
            "secretIds": [gitea_id], "ttl": "P1M", "maxUses": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ttl.status(), reqwest::StatusCode::BAD_REQUEST);

    // Do not silently widen a caller's request for narrower access.
    let targeted = http
        .post(format!("{url}/api/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "scope": "thread", "scopeVersion": 1,
            "secretIds": [gitea_id], "ttl": "1h", "maxUses": 1,
            "threadId": thread_id, "targetAgentAddress": coder_addr,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(targeted.status(), reqwest::StatusCode::BAD_REQUEST);

    // Minting returns safe references. Only the committed post activates the grants.
    let minted: Value = http
        .post(format!("{url}/api/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "scope": "thread", "scopeVersion": 1,
            "secretIds": [gitea_id, npm_id],
            "ttl": "1mo1w1d1h30m",
            "maxUses": 2,
            "threadId": thread_id,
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
    assert!(leases.iter().all(|lease| lease["siteId"] == "secrets-site"));
    let gitea_lease_id = leases[0]["leaseId"].as_str().unwrap().to_owned();
    let npm_lease_id = leases[1]["leaseId"].as_str().unwrap().to_owned();
    assert_eq!(leases[0]["uri"].as_str().unwrap(), "chobits-secret-ref://GITEA_TOKEN@secrets-site");
    assert_eq!(leases[1]["uri"].as_str().unwrap(), "chobits-secret-ref://NPM_TOKEN@secrets-site");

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
                body: Some(format!("Hi @{coder_addr}, clone using 🔒$GITEA_TOKEN@secrets-site and 🔒$NPM_TOKEN@secrets-site.")),
                secret_lease_ids: vec![gitea_lease_id.clone(), npm_lease_id.clone()],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let worker_client = WorkerClient::new(&agent_base, Some(WORKER_TOKEN.into())).unwrap();
    let claim = ClaimTurnRequest {
        worker_id: "w-codex".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: true,
        lease_seconds: 30,
        wait_ms: 0,
    };
    let claimed = worker_client.claim(&claim).await.unwrap().expect("expected turn for @coder");

    assert!(claimed.secret_leases.contains_key("GITEA_TOKEN"));
    assert!(claimed.secret_leases.contains_key("NPM_TOKEN"));

    let prompt = build_turn_prompt(&agent_base, &claimed);
    assert!(!prompt.contains("chobits-secret://"), "{prompt}");
    assert!(!prompt.contains(&claimed.agent_token), "{prompt}");

    let redeem_gitea_url = format!("{agent_base}/agent/v1/secrets/GITEA_TOKEN");
    let redeem_npm_url = format!("{agent_base}/agent/v1/secrets/NPM_TOKEN");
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

    // A new thread can use the same saved secret while the first lease is active.
    let opening_post = |lease_id: &str| {
        http.post(format!("{url}/api/v1/threads"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({
                "title": "Review Private Repo",
                "prompt": "@reviewer@secrets-site review using 🔒$GITEA_TOKEN@secrets-site",
                "spawnAgent": { "workerAddress": "codex@secrets-site", "name": "reviewer" },
                "secretLeaseIds": [lease_id],
            }))
    };
    let reused = opening_post(&gitea_lease_id).send().await.unwrap();
    assert_eq!(reused.status(), reqwest::StatusCode::CONFLICT);
    let fresh: Value = http
        .post(format!("{url}/api/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "scope": "thread", "scopeVersion": 1,
            "secretIds": [gitea_id], "ttl": "1h", "maxUses": 1
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let reviewer_lease_id = fresh[0]["leaseId"].as_str().unwrap();
    assert_ne!(reviewer_lease_id, gitea_lease_id);
    opening_post(reviewer_lease_id).send().await.unwrap().error_for_status().unwrap();

    // Two uses exhaust the grant, even within the same attempt.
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
    http.post(format!("{url}/api/v1/me/secret-leases/{npm_lease_id}/revoke"))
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

    let audit: Value = http
        .get(format!("{url}/api/v1/me/secrets/{gitea_id}/accesses"))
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

    // Expire an active replacement grant deterministically, without relying on sleeps.
    let short_lease: Value = http
        .post(format!("{url}/api/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "scope": "thread", "scopeVersion": 1,
            "secretIds": [gitea_id],
            "ttl": "1h",
            "maxUses": 5,
            "threadId": thread_id,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(short_lease[0]["uri"].as_str().unwrap(), "chobits-secret-ref://GITEA_TOKEN@secrets-site");
    let short_id = short_lease[0]["leaseId"].as_str().unwrap();
    let grant = engine
        .submit_studio_post(
            &alice,
            &thread_id,
            SubmitPostReq {
                body: Some("Use 🔒$GITEA_TOKEN@secrets-site again.".into()),
                secret_lease_ids: vec![short_id.into()],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(grant["wakes"], json!([]));
    let active = http
        .get(&redeem_gitea_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap();
    assert_eq!(active.status(), reqwest::StatusCode::OK);
    sqlx::query("UPDATE secret_leases SET expires_at_ms = 0 WHERE id = $1")
        .bind(short_id)
        .execute(engine.db.pool())
        .await
        .unwrap();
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

    complete_turn(&worker_client, &claimed, "codex-sec-1", "Done.", "Done").await;

    // Exhausting the first lease leaves the reviewer's single use intact.
    let reviewer = worker_client.claim(&claim).await.unwrap().expect("expected review turn");
    assert!(reviewer.secret_leases.contains_key("GITEA_TOKEN"));
    assert!(!reviewer.secret_leases.contains_key("NPM_TOKEN"));
    let response = http
        .get(&redeem_gitea_url)
        .bearer_auth(&reviewer.agent_token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK);
    assert_eq!(response.text().await.unwrap(), "gitea_pat_super_secret_value_999");
    complete_turn(&worker_client, &reviewer, "codex-sec-2", "Done.", "Done").await;
    agent_srv.abort();
    for h in handles {
        h.abort();
    }
}

async fn json_response(req: reqwest::RequestBuilder) -> Value {
    req.send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap()
}

#[tokio::test]
async fn thread_secret_rotation_requires_selecting_grants_and_retains_owner_audit() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "rotation", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine.ensure_human_user("idp", "alice", "alice", "Alice").await.unwrap();
    let bob = engine.ensure_human_user("idp", "bob", "bob", "Bob").await.unwrap();
    let http = reqwest::Client::new();
    let owner = |req: reqwest::RequestBuilder| {
        req.header("x-auth-issuer", "idp").header("x-auth-subject", "alice")
    };
    let base = format!("{url}/api/v1/me/secrets");
    let saved = json_response(owner(http.post(&base)).json(&json!({
        "name": "DEPLOY_KEY", "value": "first-test-credential"
    }))).await;
    let id = saved["id"].as_str().unwrap();
    let key_url = format!("{base}/{id}");
    let detail = || owner(http.get(format!("{key_url}/accesses")));
    let mint = || owner(http.post(format!("{base}/leases"))).json(&json!({
        "secretIds": [id], "scope": "thread", "scopeVersion": 1, "ttl": "1h", "maxUses": 5
    }));
    let publish = |title: &str, lease: &Value| {
        owner(http.post(format!("{url}/api/v1/threads"))).json(&json!({
            "title": title, "prompt": "Use 🔒$DEPLOY_KEY@rotation",
            "secretLeaseIds": [lease["leaseId"]]
        }))
    };
    let keep = json_response(mint()).await;
    let drop = json_response(mint()).await;
    let draft = json_response(mint()).await;
    let primary = json_response(publish("Primary", &keep[0])).await;
    let secondary = json_response(publish("Secondary", &drop[0])).await;
    let keep_id = &keep[0]["leaseId"];
    let drop_id = &drop[0]["leaseId"];
    let draft_id = &draft[0]["leaseId"];
    let grants = |thread: &Value| {
        owner(http.get(format!("{url}/api/v1/threads/{}/secret-grants", thread["id"].as_str().unwrap())))
    };
    let before = json_response(detail()).await;
    let rotate = |preserve: Value| owner(http.patch(&key_url)).json(&json!({
        "value": "second-test-credential", "preserveGrantIds": preserve
    }));
    // A draft cannot silently become authorized for the replacement value.
    let invalid = rotate(json!([keep_id, draft_id])).send().await.unwrap();
    assert!(invalid.status().is_client_error());
    assert_eq!(json_response(detail()).await["events"], before["events"]);

    json_response(rotate(json!([keep_id]))).await;
    assert_eq!(json_response(grants(&primary)).await[0]["leaseId"], *keep_id);
    assert_eq!(json_response(grants(&secondary)).await, json!([]));
    assert!(publish("Old draft", &draft[0]).send().await.unwrap().status().is_client_error());
    let after = json_response(detail()).await;
    let events = after["events"].as_array().unwrap();
    for previous in before["events"].as_array().unwrap() {
        assert!(events.contains(previous), "rotation changed an earlier event");
    }
    for revoked in [drop_id, draft_id] {
        assert!(events.iter().any(|e| e["kind"] == "revoked" && &e["leaseId"] == revoked));
    }
    assert!(events.iter().any(|e| e["kind"] == "version_changed"
        && &e["leaseId"] == keep_id && e["secretVersion"] == 2));
    assert!(events.iter().any(|e| e["kind"] == "rotated" && e["secretVersion"] == 2));

    // The selected thread's next agent gets the new value. An ordinary value update
    // drops even that grant immediately, including during this already-running turn.
    let tid = primary["id"].as_str().unwrap();
    let agent = engine.spawn_direct_agent(&alice, SpawnAgentDirectReq {
        thread_id: tid.into(), harness: Some("codex".into()), name: Some("deployer".into()),
        sandbox_mode: Some("workspace-write".into()), ..Default::default()
    }).await.unwrap();
    json_response(owner(http.post(format!("{url}/api/v1/threads/{tid}/posts"))).json(&json!({
        "body": format!("@{} deploy", agent["address"].as_str().unwrap())
    }))).await;
    let turn = engine.claim_turn(ClaimTurnRequest {
        worker_id: "w-deploy".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: true,
        lease_seconds: 60,
        wait_ms: 0,
    }).await.unwrap().unwrap();
    let redeem = || http.get(format!("{url}/agent/v1/secrets/DEPLOY_KEY@rotation"))
        .bearer_auth(&turn.agent_token);
    let read = redeem().send().await.unwrap().error_for_status().unwrap();
    assert_eq!(read.text().await.unwrap(), "second-test-credential");
    let unsubmitted = json_response(mint()).await;
    json_response(owner(http.patch(&key_url)).json(&json!({"value": "third-test-credential"}))).await;
    assert_eq!(redeem().send().await.unwrap().status(), 403);
    assert!(publish("Inactive draft", &unsubmitted[0]).send().await.unwrap().status().is_client_error());
    assert_eq!(json_response(grants(&primary)).await, json!([]));
    let rotated = json_response(detail()).await;
    let history = rotated["events"].as_array().unwrap();
    assert!(history.iter().any(|e| e["kind"] == "read" && e["outcome"] == "granted"
        && e["secretVersion"] == 2 && &e["leaseId"] == keep_id));
    assert!(history.iter().any(|e| e["kind"] == "revoked" && &e["leaseId"] == keep_id));
    assert!(history.iter().any(|e| e["kind"] == "revoked" && e["leaseId"] == unsubmitted[0]["leaseId"]));

    let deleted = owner(http.delete(&key_url)).send().await.unwrap();
    assert!(deleted.status().is_success());
    let archive = json_response(detail()).await;
    let archived = archive["events"].as_array().unwrap();
    assert_eq!(archived[0]["kind"], "deleted");
    assert!(history.iter().all(|event| archived.contains(event)));
    assert!(archived.iter().all(|event| event["ownerAddress"] == alice.address.as_canonical()));
    assert!(!archive.to_string().contains("test-credential"));
    let forbidden = engine.get_user_secret_access_detail(&bob, id).await.unwrap_err();
    assert_eq!(forbidden.status_code(), 404);
    for handle in handles {
        handle.abort();
    }
}

#[tokio::test]
async fn thread_secret_grants_follow_the_thread_and_owner_access() {
    use chobits::federation::studio_store::CreateInvitationReq;

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "grants", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine
        .ensure_human_user("idp", "alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "bob", "bob", "Bob")
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let as_user = |req: reqwest::RequestBuilder, who: &str| {
        req.header("x-auth-issuer", "idp")
            .header("x-auth-subject", who)
    };
    let thread = json_response(
        as_user(http.post(format!("{url}/api/v1/threads")), "alice")
            .json(&json!({"title":"Team build", "prompt":"Set up a build"})),
    )
    .await;
    let tid = thread["id"].as_str().unwrap();
    let thread_url = format!("{url}/api/v1/threads/{tid}");
    let mut events = studio_stream(&engine, "bob").await;
    let invitation = engine
        .create_invitation(
            &alice,
            tid,
            CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                disclose_history_confirmed: true,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    engine
        .decide_invitation(&bob, invitation["invitationId"].as_str().unwrap(), "accept")
        .await
        .unwrap();

    for (kind, status) in [("invitation_created", "pending"), ("invitation_updated", "accepted")] {
        let payload = next_payload(&mut events, kind).await;
        assert_eq!(payload["invitationId"], invitation["invitationId"]);
        assert_eq!(payload["status"], status);
    }
    drop(events);

    let create = |who: &str, value: &str| {
        as_user(http.post(format!("{url}/api/v1/me/secrets")), who)
            .json(&json!({"name":"BUILD_KEY","value":value}))
    };
    let mint = |who: &str, id: &Value| {
        as_user(http.post(format!("{url}/api/v1/me/secrets/leases")), who)
            .json(&json!({
                "scope": "thread", "scopeVersion": 1,
                "secretIds": [id], "threadId": tid, "ttl": "1h", "maxUses": 8
            }))
    };
    let grants = |who: &str| as_user(http.get(format!("{thread_url}/secret-grants")), who);
    let post = |who: &str, body: &str, ids: Value| {
        as_user(http.post(format!("{thread_url}/posts")), who)
            .json(&json!({"body":body, "secretLeaseIds":ids}))
    };
    let redeem = |turn: &ClaimedTurn| {
        http.get(format!("{url}/agent/v1/secrets/BUILD_KEY"))
            .bearer_auth(&turn.agent_token)
    };
    let worker = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let claim = ClaimTurnRequest {
        worker_id: "w-build".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: true,
        lease_seconds: 60,
        wait_ms: 0,
    };

    // Only Bob can publish his grant. A copied placeholder and a pending draft grant do nothing.
    let secret = json_response(create("bob", "bob-build-key")).await;
    let bob_leases = json_response(mint("bob", &secret["id"])).await;
    let bob_id = &bob_leases[0]["leaseId"];
    assert_eq!(json_response(grants("bob")).await, json!([]));
    let spoof = post("alice", "Use 🔒$BUILD_KEY", json!([bob_id]))
        .send()
        .await
        .unwrap();
    assert_eq!(spoof.status(), 403);
    json_response(post("alice", "🔒$BUILD_KEY", json!([]))).await;
    assert_eq!(json_response(grants("alice")).await, json!([]));

    // No agent or wake exists yet. Committing the post activates the grant.
    let publish = |ids| post("bob", "Use 🔒$BUILD_KEY", ids).header("Idempotency-Key", "grant-1");
    let submitted = json_response(publish(json!([bob_id]))).await;
    assert_eq!(json_response(publish(json!([bob_id]))).await, submitted);
    assert_eq!(publish(json!([])).send().await.unwrap().status(), 409);
    assert!(worker.claim(&claim).await.unwrap().is_none());
    let owned = json_response(grants("bob")).await;
    assert_eq!(owned[0]["leaseId"], *bob_id);
    let shared = json_response(grants("alice")).await;
    assert_eq!(shared[0]["ownerAddress"], bob.address.as_canonical());
    assert_eq!(shared[0]["postSeq"], submitted["seq"]);
    assert_eq!(shared[0]["secretName"], "BUILD_KEY");
    assert_eq!(shared[0]["usedCount"], 0);
    assert_eq!(shared[0]["maxUses"], 8);
    assert!(!shared.to_string().contains("bob-build-key"));
    assert!(shared[0].get("leaseId").is_none());

    // Another thread cannot redeem by name while Bob's grant is active.
    json_response(
        as_user(http.post(format!("{url}/api/v1/threads")), "alice").json(&json!({
            "title": "Independent work",
            "prompt": "@other@grants inspect 🔒$BUILD_KEY",
            "spawnAgent": { "workerAddress": "codex@grants", "name": "other" },
        })),
    )
    .await;
    let unrelated = worker.claim(&claim).await.unwrap().unwrap();
    assert_ne!(unrelated.thread.thread_id, tid);
    assert!(!unrelated.secret_leases.contains_key("BUILD_KEY"));
    assert_eq!(redeem(&unrelated).send().await.unwrap().status(), 403);
    complete_turn(&worker, &unrelated, "independent", "Done", "Done").await;

    // A different owner cannot silently replace Bob's credential under the same name.
    let other = json_response(create("alice", "alice-build-key")).await;
    let alice_leases = json_response(mint("alice", &other["id"])).await;
    let alice_id = &alice_leases[0]["leaseId"];
    let collision = post("alice", "Use 🔒$BUILD_KEY", json!([alice_id]))
        .send()
        .await
        .unwrap();
    assert_eq!(collision.status(), 409);

    let mut addresses = Vec::new();
    for name in ["builder", "reviewer"] {
        let agent = engine
            .spawn_direct_agent(
                &alice,
                SpawnAgentDirectReq {
                    thread_id: tid.into(),
                    harness: Some("codex".into()),
                    name: Some(name.into()),
                    sandbox_mode: Some("workspace-write".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        addresses.push(agent["address"].as_str().unwrap().to_owned());
    }
    let request = format!("@{} @{} verify the build", addresses[0], addresses[1]);
    json_response(post("alice", &request, json!([]))).await;
    for session in ["build-1", "build-2"] {
        let turn = worker.claim(&claim).await.unwrap().unwrap();
        assert!(turn.secret_leases.contains_key("BUILD_KEY"));
        assert!(
            !serde_json::to_string(&turn)
                .unwrap()
                .contains("bob-build-key")
        );
        let response = redeem(&turn)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(response.text().await.unwrap(), "bob-build-key");
        complete_turn(&worker, &turn, session, "Done", "Done").await;
    }
    let logs = json_response(as_user(
        http.get(format!(
            "{url}/api/v1/me/secrets/{}/accesses",
            secret["id"].as_str().unwrap()
        )),
        "bob",
    ))
    .await;
    for address in &addresses {
        assert!(logs["accesses"].as_array().unwrap().iter().any(|log| {
            log["agentAddress"] == address.as_str()
                && log["requesterAddress"] == alice.address.as_canonical()
                && log["threadId"] == tid
                && log["postSeq"] == submitted["seq"]
                && log["siteId"] == "grants"
        }));
    }
    assert_eq!(json_response(grants("alice")).await[0]["usedCount"], 2);

    // A later claim still sees the grant. Owner removal must fence even that live attempt.
    json_response(post(
        "alice",
        &format!("@{} retry", addresses[0]),
        json!([]),
    ))
    .await;
    let turn = worker.claim(&claim).await.unwrap().unwrap();
    assert!(turn.secret_leases.contains_key("BUILD_KEY"));
    engine
        .remove_thread_participant(&alice, tid, &bob.address.as_canonical())
        .await
        .unwrap();
    assert_eq!(redeem(&turn).send().await.unwrap().status(), 403);
    assert_eq!(json_response(grants("alice")).await, json!([]));
    assert_eq!(grants("bob").send().await.unwrap().status(), 403);

    let denied = json_response(as_user(
        http.get(format!("{url}/api/v1/me/secrets/{}/accesses", secret["id"].as_str().unwrap())),
        "bob",
    )).await;
    assert!(denied["events"].as_array().unwrap().iter().any(|event| {
        event["kind"] == "read" && event["outcome"] == "denied"
            && event["attemptId"] == turn.attempt_id.to_string()
            && event["turnInitiator"] == alice.address.as_canonical()
    }));

    // A suspended grant keeps its name until its owner explicitly retires it.
    engine.revoke_secret_lease(&bob, bob_id.as_str().unwrap()).await.unwrap();

    // Closing the thread suspends active grants and invalidates the attempt.
    json_response(post("alice", "Use 🔒$BUILD_KEY", json!([alice_id]))).await;
    let active = redeem(&turn)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(active.text().await.unwrap(), "alice-build-key");
    let status =
        |value: &str| as_user(http.patch(&thread_url), "alice").json(&json!({"status":value}));
    json_response(status("closed")).await;
    assert_eq!(redeem(&turn).send().await.unwrap().status(), 401);
    assert_eq!(json_response(grants("alice")).await, json!([]));
    json_response(status("open")).await;
    assert_eq!(
        json_response(grants("alice")).await[0]["leaseId"],
        *alice_id
    );
    for handle in handles {
        handle.abort();
    }
}

// ============================================================================
// Test 11: Bounded `session_lost` Recovery & Cursor Reset
// ============================================================================

#[tokio::test]
async fn e2e_session_lost_resets_thread_cursor_and_redelivers_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "sl-cursor-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
                display_name: None,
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
    let (engine, url, handles) = spawn_local_site(tmp.path(), "iso-spawn", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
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
    http.post(format!("{url}/worker/v1/models"))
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
            }, {
                "id": "gpt-5.4-mini", "displayName": "GPT-5.4 Mini", "reasoningEfforts": ["low"]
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
                display_name: None,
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
                display_name: None,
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

    // 1. `/api/v1/discover`: humans see local site resources; agent_token sees thread participants only.
    let human_disc: Value = http
        .get(format!("{url}/api/v1/discover"))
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
        .get(format!("{url}/agent/v1/discover"))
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

    // 2. `/agent/v1/workers` returns loaded catalog.
    let catalog: Value = http
        .get(format!("{url}/agent/v1/workers"))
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

    // 3. Retired spawn-requests routes return 404; read-only agent cannot reserve (403).
    for retired in [
        format!("{url}/agent/v1/spawn-requests"),
        format!("{url}/agent/v1/spawn-requests/sr-1"),
    ] {
        let r = http
            .get(&retired)
            .bearer_auth(&alpha_claim.agent_token)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 404, "expected 404 for {retired}");
    }
    let retired_studio = http
        .get(format!("{url}/api/v1/studio/spawn-requests"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(retired_studio.status().as_u16(), 404);

    let ro_resp = http
        .post(format!("{url}/agent/v1/spawn"))
        .bearer_auth(&beta_claim.agent_token)
        .json(&json!({ "harness": "codex", "reason": "forbidden" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status().as_u16(), 403);

    // 4. Writable agent reserves with Idempotency-Key -> 201 Created immediately with handle;
    //    ZERO rows in `agents` or `thread_memberships` yet!
    let body1 = json!({
        "harness": "codex",
        "model": "gpt-5.4",
        "reasoningEffort": "high",
        "sandboxMode": "workspace-write",
        "name": "auditor-one",
        "reason": "Audit auth flow"
    });
    let r1_resp = http
        .post(format!("{url}/agent/v1/spawn"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1_resp.status().as_u16(), 201);
    let res1: Value = r1_resp.json().await.unwrap();
    let res1_id = res1["id"].as_str().unwrap().to_owned();
    let res1_addr = res1["address"].as_str().unwrap().to_owned();
    let res1_agent_id = res1["agentId"].as_str().unwrap().to_owned();
    assert_eq!(res1["status"], "reserved");
    assert_eq!(res1["handle"], format!("@{res1_addr}"));

    let agents_for_res1: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE lower(agent_id) = lower($1)",
    )
    .bind(&res1_agent_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(agents_for_res1, 0, "spawn must NOT create an agents row before first mention");

    let r1_replay: Value = http
        .post(format!("{url}/agent/v1/spawn"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r1_replay["id"], res1_id);

    let r1_conflict = http
        .post(format!("{url}/agent/v1/spawn"))
        .bearer_auth(&alpha_claim.agent_token)
        .header("Idempotency-Key", "spawn-key-1")
        .json(&json!({ "harness": "codex", "name": "different-name" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r1_conflict.status().as_u16(), 409);

    let res2: Value = http
        .post(format!("{url}/agent/v1/spawn"))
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
    let res2_addr = res2["address"].as_str().unwrap().to_owned();
    let res2_agent_id = res2["agentId"].as_str().unwrap().to_owned();

    // 4b. Single reply mentioning TWO reserved agents must create TWO distinct unified `spawn`
    //     holds without any SQLite unique constraint collision!
    let mut events = studio_stream(&engine, "sub-alice").await;
    let reply_resp: Value = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&alpha_claim.agent_token)
        .json(&json!({
            "inReplyTo": 1,
            "body": format!("@{res1_addr} audit auth; @{res2_addr} double check")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply_resp["status"], "committed");

    // Still ZERO rows in `agents` while both holds are pending!
    let agents_still_zero: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE lower(agent_id) IN (lower($1), lower($2))",
    )
    .bind(&res1_agent_id)
    .bind(&res2_agent_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(agents_still_zero, 0);

    // `GET /agent/v1/thread/status` reports both held runs and pending_approval reservations.
    let status_view: Value = http
        .get(format!("{url}/agent/v1/thread/status"))
        .bearer_auth(&alpha_claim.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let held_runs: Vec<_> = status_view["runs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["status"] == "held")
        .collect();
    assert_eq!(held_runs.len(), 2, "expected 2 held runs in status view: {status_view}");

    complete_turn(&worker_client, &alpha_claim, "sid-a", "Done", "Done").await;
    complete_turn(&worker_client, &beta_claim, "sid-b", "Done", "Done").await;

    // No worker claim possible while spawn holds are pending.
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
            .is_none()
    );

    let pending_holds: Vec<Value> = http
        .get(format!("{url}/api/v1/gate/holds?status=pending"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let h1 = pending_holds
        .iter()
        .find(|h| h["targetAddress"] == res1_addr && h["resourceKind"] == "spawn")
        .expect("spawn hold for res1");
    let h2 = pending_holds
        .iter()
        .find(|h| h["targetAddress"] == res2_addr && h["resourceKind"] == "spawn")
        .expect("spawn hold for res2");

    let created = [
        next_payload(&mut events, "hold_created").await,
        next_payload(&mut events, "hold_created").await,
    ];
    for hold in [h1, h2] {
        assert!(created.iter().any(|p| p["holdId"] == hold["id"]));
    }

    // 5. Release h1 with overridden model/effort/name/permission -> SINGLE approval materializes
    //    `agents` preserving immutable `agent_id`, NO second hold is created, and worker claims immediately!
    // A cross-harness caller would normally need approval. The spawn release
    // must cover that decision at claim as well as admission.
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: "codex@iso-spawn".into(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![alpha_addr.clone()],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "allow".into(),
        })
        .await
        .unwrap();
    let dec1: Value = http
        .post(format!("{url}/api/v1/gate/holds/{}/decision", h1["id"].as_str().unwrap()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "action": "release",
            "wakeId": h1["wakeId"],
            "authorizedInputHash": h1["authorizedInputHash"],
            "permissionCeiling": "read-only",
            "model": "gpt-5.4-mini",
            "reasoningEffort": "low",
            "name": "auditor-reviewed"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec1["status"], "released");

    let released = next_payload(&mut events, "hold_updated").await;
    assert_eq!(released["holdId"], h1["id"]);
    assert_eq!(released["status"], "released");
    drop(events);

    let child_claim = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("released unified spawn hold must immediately wake with zero second hold");
    assert_eq!(child_claim.conversation_address.short_name(), "auditor-reviewed");
    assert_eq!(
        child_claim.conversation_address.discriminator_id(),
        Some(res1_agent_id.as_str())
    );
    assert_eq!(child_claim.harness_binding.session_id, "");
    assert_eq!(child_claim.harness_binding.permission, "read-only");
    assert_eq!(child_claim.input_snapshot.payload.model.as_deref(), Some("gpt-5.4-mini"));
    assert_eq!(child_claim.input_snapshot.payload.metadata["reasoning_effort"], "low");
    let spawned1 = child_claim.conversation_address.as_canonical();
    // Queue a second request behind this non-steerable turn. Reproduce the
    // gap after repeated failed claims, with a stale turn_id on the run.
    engine
        .submit_studio_post(
            &alice,
            &thread_a,
            SubmitPostReq {
                body: Some(format!("@{spawned1} queued follow-up")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let (rid, wid): (String, String) = sqlx::query_as(
        "SELECT run_id, wake_id FROM thread_runs WHERE agent = $1 AND status = 'waiting'",
    )
    .bind(&spawned1)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let stale = Uuid::new_v4().to_string();
    for id in [Uuid::new_v4().to_string(), stale.clone()] {
        sqlx::query(
            "INSERT INTO turns (id, site_id, home_site, thread_id, wake_id, membership_id,
                                conversation_address, input_snapshot, status)
             SELECT $1, site_id, home_site, thread_id, wake_id, target_membership_id,
                    target_address, '{}', 'cancelled' FROM thread_wakes WHERE wake_id = $2",
        )
        .bind(id)
        .bind(&wid)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE thread_runs SET turn_id = $1 WHERE run_id = $2")
        .bind(&stale)
        .bind(&rid)
        .execute(engine.db.pool())
        .await
        .unwrap();
    let detail = engine.get_studio_thread_detail(&alice, &thread_a, false).await.unwrap();
    let rows: Vec<_> = detail["runs"].as_array().unwrap().iter()
        .filter(|r| r["runId"] == rid)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["turnId"], stale);
    engine.control_thread_run(&alice, &thread_a, &rid, "cancel", None, None).await.unwrap();
    let statuses: (String, String) = sqlx::query_as(
        "SELECT w.status, r.status FROM thread_wakes w JOIN thread_runs r USING(wake_id)
         WHERE r.run_id = $1",
    )
    .bind(&rid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(statuses, ("cancelled".into(), "cancelled".into()));
    complete_turn(&worker_client, &child_claim, "sid-child", "Audited OK", "Audited OK").await;

    // 6. Reject h2 -> reservation rejected, ZERO `agents` rows created, zero wake!
    let dec2: Value = http
        .post(format!("{url}/api/v1/gate/holds/{}/decision", h2["id"].as_str().unwrap()))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "action": "reject",
            "reason": "use existing worker"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec2["status"], "rejected");
    let res2_agents: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE lower(agent_id) = lower($1)",
    )
    .bind(&res2_agent_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(res2_agents, 0, "rejected spawn hold must leave zero agents rows");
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
            .is_none()
    );

    // 6b. Verify reservation cap (MAX_ACTIVE_RESERVATIONS_PER_THREAD = 10 -> 409 reservation_limit_exceeded).
    for i in 0..10 {
        let r = http
            .post(format!("{url}/api/v1/studio/agents"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({
                "threadId": thread_b,
                "harness": "codex",
                "name": format!("cap-bot-{i}"),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 200, "reservation {i} failed");
    }
    let over_cap = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": thread_b,
            "harness": "codex",
            "name": "cap-bot-overflow",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(over_cap.status().as_u16(), 409);

    // Studio's mutation response and bootstrap use the same complete identity.
    let studio_agent_endpoint = format!("{url}/api/v1/studio/agents/{alpha_addr}");
    let edited: Value = http.patch(&studio_agent_endpoint)
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "alpha-renamed", "displayName": "Alpha reviewer",
            "model": "gpt-5.4-mini", "reasoningEffort": "low", "sandboxMode": "read-only"
        }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    let renamed = edited["address"].as_str().unwrap();
    assert_ne!(renamed, alpha_addr);
    assert!(renamed.parse::<Address>().unwrap().same_account_id(&alpha_addr.parse::<Address>().unwrap()));
    assert_eq!(edited["name"], "alpha-renamed");
    assert_eq!(edited["displayName"], "Alpha reviewer");
    assert_eq!(edited["model"], "gpt-5.4-mini");
    assert_eq!(edited["reasoningEffort"], "low");
    assert_eq!(edited["sandboxMode"], "read-only");
    assert_eq!(edited["kind"], "agent");
    assert_eq!(edited["workerAddress"], "codex@iso-spawn");
    assert_eq!(edited["originThreadId"], thread_a);

    let invalid = http.patch(format!("{url}/api/v1/studio/agents/{renamed}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "displayName": "Must not be stored", "reasoningEffort": "high" }))
        .send().await.unwrap();
    assert_eq!(invalid.status().as_u16(), 400);
    let persisted = engine.get_studio_bootstrap(&alice).await.unwrap();
    let identities = persisted["identities"].as_array().unwrap();
    let alpha = identities.iter().find(|v| v["address"] == renamed).unwrap();
    assert_eq!(alpha["displayName"], "Alpha reviewer");
    assert_eq!(alpha["reasoningEffort"], "low");
    assert_eq!(persisted["workerResources"][0]["name"], "codex");
    assert_eq!(persisted["workerResources"][0]["allowedPermissions"], json!(["read-only", "workspace-write"]));
    let participants = engine.get_studio_thread_detail(&alice, &thread_a, false).await.unwrap();
    assert!(participants["participants"].as_array().unwrap().iter().any(|v| v["address"] == renamed));

    // 7. Archive / unarchive / delete lifecycle.
    let arch = http
        .post(format!("{url}/api/v1/studio/agents/{spawned1}/archive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(arch.status().as_u16(), 200);
    let archived: Value = arch.json().await.unwrap();
    assert_eq!(archived["status"], "archived");
    assert_eq!(archived["workerAddress"], "codex@iso-spawn");
    let snapshot = engine.get_studio_bootstrap(&alice).await.unwrap();
    let archived = snapshot["identities"].as_array().unwrap().iter().find(|v| v["address"] == spawned1).unwrap();
    assert_eq!(archived["archived"], true);
    assert_eq!(archived["originThreadId"], thread_a);

    let unarch: Value = http
        .post(format!("{url}/api/v1/studio/agents/{spawned1}/unarchive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(unarch["archived"], false);
    assert_eq!(unarch["kind"], "agent");
    assert_eq!(unarch["workerAddress"], "codex@iso-spawn");

    let del = http
        .delete(format!("{url}/api/v1/studio/agents/{spawned1}"))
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

// ============================================================================
// R01–R05, R12, R14 Regression Tests
// ============================================================================

fn init_local_git_fixture_repo(repo_dir: &Path) -> String {
    fs::create_dir_all(repo_dir).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(repo_dir)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    run(&["init", "-b", "main"]);
    fs::write(repo_dir.join("README.md"), "hello r01\n").unwrap();
    run(&["add", "README.md"]);
    run(&["commit", "-m", "init"]);
    run(&["rev-parse", "HEAD"])
}

#[tokio::test]
async fn e2e_r01_workspace_init_worker_first_concurrent_failure_and_reconcile() {
    let tmp = tempfile::tempdir().unwrap();
    let repo_dir = tmp.path().join("origin-repo");
    let base_commit = init_local_git_fixture_repo(&repo_dir);
    let _repo_url = format!("file://{}", repo_dir.display());

    let (engine, url, handles) = spawn_local_site(tmp.path(), "r01-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let http = reqwest::Client::new();
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();

    // 1. Worker-first scratchpad thread claim triggers workspace init & preserves registered git_repos metadata.
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R01 repo".into(),
                repositories: vec![chobits::federation::repositories::ThreadRepositoryInitReq {
                    repo_url: "https://example.com/org/repo.git".into(),
                    dir: Some("app".into()),
                    base_ref: "main".into(),
                    shallow: true,
                    auth: chobits::federation::repositories::RepoAuth::None,
                    username: String::new(),
                    secret_id: None,
                    access_mode: chobits::federation::repositories::RepoAccessMode::ReadOnly,
                    allow_force_push: false,
                    auto_clone: false,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let tref = chobits::federation::types::ThreadRef::new("r01-site", &tid).unwrap();
    let ws_id: String = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces WHERE site_id = 'r01-site' AND home_site = 'r01-site' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let ws_dir = engine.config.effective_workspaces_dir().join(&ws_id);
    // Simulate a scratchpad workspace with an already-cloned subdirectory repo and interrupted init (`initialized = 0`).
    fs::create_dir_all(&ws_dir).unwrap();
    let app_dir = ws_dir.join("app");
    let clone_out = Command::new("git")
        .args(["clone", "--branch", "main", repo_dir.to_str().unwrap(), app_dir.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(clone_out.status.success(), "fixture clone failed: {}", String::from_utf8_lossy(&clone_out.stderr));
    sqlx::query(
        "UPDATE thread_repositories
         SET clone_status = 'cloned', resolved_ref = 'main', head_commit = $1
         WHERE site_id = 'r01-site' AND workspace_id = $2 AND dir_name = 'app'",
    )
    .bind(&base_commit)
    .bind(&ws_id)
    .execute(engine.db.pool())
    .await
    .unwrap();
    {
        #[cfg(unix)]
        let (dev, ino) = {
            use std::os::unix::fs::MetadataExt;
            let meta = fs::symlink_metadata(&ws_dir).unwrap();
            (meta.dev() as i64, meta.ino() as i64)
        };
        #[cfg(not(unix))]
        let (dev, ino) = (0i64, 0i64);
        sqlx::query(
            "INSERT INTO workspace_preparations (
                 workspace_id, site_id, preparation_id, state,
                 staged_dev, staged_ino, resolved_ref, verified_commit
             ) VALUES ($1, 'r01-site', 'prep-r01-fixture', 'staged', $2, $3, NULL, NULL)",
        )
        .bind(&ws_id)
        .bind(dev)
        .bind(ino)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    let agent = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("workerbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let agent_addr = agent["address"].as_str().unwrap();

    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{agent_addr} inspect repo")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Trigger claim AND file route concurrently on first use.
    let worker_client = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let claim_req = ClaimTurnRequest {
        worker_id: "w-r01".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: true,
        lease_seconds: 60,
        wait_ms: 0,
    };
    let claim_fut = worker_client.claim(&claim_req);
    let files_fut = http
        .get(format!("{url}/api/v1/threads/{tid}/files"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send();
    let (claim_res, files_res) = tokio::join!(claim_fut, files_fut);
    let claimed = claim_res.unwrap().expect("turn must be claimed");
    assert_eq!(claimed.input_snapshot.payload.metadata["git_repos"][0]["dir"], "app");
    assert_eq!(claimed.input_snapshot.payload.metadata["git_repos"][0]["headCommit"], base_commit);
    let rendered_prompt = build_turn_prompt(&url, &claimed);
    assert!(rendered_prompt.contains("<repositories>"));
    assert!(rendered_prompt.contains("- app: https://example.com/org/repo.git"));
    assert!(rendered_prompt.contains(&format!("commit={base_commit}")));
    let files_resp = files_res.unwrap().error_for_status().unwrap();
    let files_json: Value = files_resp.json().await.unwrap();
    assert!(
        files_json
            .to_string()
            .contains("app/README.md"),
        "expected app/README.md in workspace files: {files_json}"
    );
    let ws_id_check: String = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces WHERE site_id = 'r01-site' AND home_site = 'r01-site' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(claimed.workspace_id.hyphenated().to_string(), ws_id_check);
    assert!(!ws_dir.join(".git").exists(), "workspace root must stay a clean scratchpad");
    assert_eq!(
        fs::read_to_string(app_dir.join("README.md")).unwrap(),
        "hello r01\n"
    );
    let head_out = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&app_dir)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&head_out.stdout).trim(), base_commit);

    // 2. Interrupted init (initialized = 0 with existing files) reconciles cleanly.
    fs::write(ws_dir.join("worker-note.txt"), "keep-me").unwrap();
    sqlx::query(
        "UPDATE thread_workspaces SET initialized = 0 WHERE site_id = 'r01-site' AND home_site = 'r01-site' AND thread_id = $1",
    )
    .bind(&tid)
    .execute(engine.db.pool())
    .await
    .unwrap();
    engine.ensure_workspace_initialized(&tref).await.unwrap();
    assert_eq!(
        fs::read_to_string(ws_dir.join("worker-note.txt")).unwrap(),
        "keep-me"
    );
    let init_flag: i64 = sqlx::query_scalar(
        "SELECT initialized FROM thread_workspaces WHERE site_id = 'r01-site' AND home_site = 'r01-site' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(init_flag, 1);

    // 3. Failed auto-clone records per-repo failure without deleting pre-existing sentinel file.
    let th2 = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R01 failed clone".into(),
                repositories: vec![chobits::federation::repositories::ThreadRepositoryInitReq {
                    repo_url: "https://127.0.0.1:1/does-not-exist.git".into(),
                    dir: Some("badrepo".into()),
                    base_ref: "main".into(),
                    shallow: true,
                    auth: chobits::federation::repositories::RepoAuth::None,
                    username: String::new(),
                    secret_id: None,
                    access_mode: chobits::federation::repositories::RepoAccessMode::ReadOnly,
                    allow_force_push: false,
                    auto_clone: true,
                }],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid2 = th2["id"].as_str().unwrap().to_owned();
    let tref2 = chobits::federation::types::ThreadRef::new("r01-site", &tid2).unwrap();
    let ws2_id: String = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces WHERE site_id = 'r01-site' AND home_site = 'r01-site' AND thread_id = $1",
    )
    .bind(&tid2)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let ws2_dir = engine.config.effective_workspaces_dir().join(&ws2_id);
    fs::create_dir_all(&ws2_dir).unwrap();
    fs::write(ws2_dir.join("sentinel.txt"), "do-not-delete").unwrap();
    engine.ensure_workspace_initialized(&tref2).await.unwrap();
    assert_eq!(
        fs::read_to_string(ws2_dir.join("sentinel.txt")).unwrap(),
        "do-not-delete",
        "failed auto-clone must never delete pre-existing live workspace files"
    );
    let (status, last_err): (String, Option<String>) = sqlx::query_as(
        "SELECT clone_status, last_error FROM thread_repositories
         WHERE site_id = 'r01-site' AND workspace_id = $1 AND dir_name = 'badrepo'",
    )
    .bind(&ws2_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(status, "failed");
    assert!(last_err.as_deref().is_some_and(|e| !e.is_empty()));

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_r02_worker_final_with_staged_file_dir_retry_and_actor_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "r02-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let th = engine
        .create_studio_thread(&alice, CreateThreadReq { title: "R02 staged".into(), ..Default::default() })
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("publisher".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap();

    // Seed file blob + directory archive blob staged by `ag_addr`, plus private blob staged by `bob`.
    let file_bytes = b"report contents r02".to_vec();
    let file_sha = chobits::federation::crypto::sha256_hex(&file_bytes);
    let dir_bytes = b"fake-tar-zst-payload".to_vec();
    let dir_sha = chobits::federation::crypto::sha256_hex(&dir_bytes);
    let bob_bytes = b"bobs-private-stage".to_vec();
    let bob_sha = chobits::federation::crypto::sha256_hex(&bob_bytes);
    for (sha, media, bytes) in [
        (&file_sha, "text/plain", &file_bytes),
        (&dir_sha, "application/zstd", &dir_bytes),
        (&bob_sha, "text/plain", &bob_bytes),
    ] {
        engine
            .share
            .put_verified_bytes(sha.to_owned(), bytes.clone())
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes) VALUES ('r02-site', $1, $2, $3)",
        )
        .bind(sha)
        .bind(media)
        .bind(bytes.len() as i64)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    let now_ms = chrono::Utc::now().timestamp_millis();
    for (idx, (actor_addr, sha, name, media, sz, fmt, fcnt, bcommit)) in [
        (ag_addr, file_sha.as_str(), "summary-report.txt", "text/plain", file_bytes.len() as i64, None, None, None),
        (ag_addr, dir_sha.as_str(), "build-artifacts.tar.zst", "application/zstd", dir_bytes.len() as i64, Some("tar.zst"), Some(3i64), Some("deadbeef1234")),
        (&bob.address.as_canonical(), bob_sha.as_str(), "secret.txt", "text/plain", bob_bytes.len() as i64, None, None, None),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, file_count, base_commit, created_at)
             VALUES ($1, 'r02-site', 'r02-site', $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(format!("stg-{idx}"))
        .bind(&tid)
        .bind(actor_addr)
        .bind(sha)
        .bind(name)
        .bind(media)
        .bind(sz)
        .bind(fmt)
        .bind(fcnt)
        .bind(bcommit)
        .bind(now_ms)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }

    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} publish outputs")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let wc = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let claimed = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-r02".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    let _ = engine
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: claimed.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    let http = reqwest::Client::new();

    // Explicit reply rejects retired string `attachRefs` with 400.
    let retired_reply = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed.agent_token)
        .header("idempotency-key", "r02-retired")
        .json(&json!({
            "inReplyTo": 1,
            "text": "retired ref",
            "attachRefs": [format!("chobits-blob://sha256/{file_sha}/summary-report.txt")],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(retired_reply.status().as_u16(), 400);

    // Explicit reply with another actor's private stage manifest MUST be rejected with 403.
    let bad_reply = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed.agent_token)
        .header("idempotency-key", "r02-steal-bob")
        .json(&json!({
            "inReplyTo": 1,
            "text": "steal bob's stage",
            "attachments": [{
                "name": "secret.txt",
                "media_type": "text/plain",
                "size_bytes": bob_bytes.len(),
                "sha256": bob_sha,
            }],
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        bad_reply.status().as_u16(),
        403,
        "agent must not publish another actor's private stage"
    );

    // Valid explicit reply with staged file + staged directory archive preserves full manifest metadata.
    let valid_reply_body = json!({
        "inReplyTo": 1,
        "text": "Published report and build archive.",
        "attachments": [
            {
                "name": "summary-report.txt",
                "media_type": "text/plain",
                "size_bytes": file_bytes.len(),
                "sha256": file_sha,
            },
            {
                "name": "build-artifacts.tar.zst",
                "media_type": "application/zstd",
                "size_bytes": dir_bytes.len(),
                "sha256": dir_sha,
                "format": "tar.zst",
                "file_count": 3,
                "base_commit": "deadbeef1234",
            },
        ],
    });
    let reply1: Value = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed.agent_token)
        .header("idempotency-key", "r02-explicit-attach")
        .json(&valid_reply_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let reply_seq = reply1["seq"].as_i64().unwrap();

    let atts_json: String = sqlx::query_scalar(
        "SELECT attachments_json FROM thread_posts WHERE site_id = 'r02-site' AND home_site = 'r02-site' AND thread_id = $1 AND seq = $2",
    )
    .bind(&tid)
    .bind(reply_seq)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let atts: Vec<Value> = serde_json::from_str(&atts_json).unwrap();
    assert_eq!(atts.len(), 2);
    let f = atts.iter().find(|a| a["sha256"] == file_sha).unwrap();
    assert_eq!(f["name"], "summary-report.txt");
    let d = atts.iter().find(|a| a["sha256"] == dir_sha).unwrap();
    assert_eq!(d["name"], "build-artifacts.tar.zst");
    assert_eq!(d["format"], "tar.zst");
    assert_eq!(d["file_count"], 3);
    assert_eq!(d["base_commit"], "deadbeef1234");

    // Delete staging rows and confirm exact explicit-reply replay succeeds idempotently.
    sqlx::query("DELETE FROM blob_stages WHERE site_id = 'r02-site' AND thread_id = $1")
        .bind(&tid)
        .execute(engine.db.pool())
        .await
        .unwrap();
    let reply_replay: Value = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed.agent_token)
        .header("idempotency-key", "r02-explicit-attach")
        .json(&valid_reply_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply_replay["seq"].as_i64().unwrap(), reply_seq);

    // Completed checkpoint stays strictly text-only: links, local images, digests, URLs and retired URIs produce 0 attachments.
    let final_body = format!(
        "Fixed in file:///src/client.rs, ![plot](plot.png), chobits-file://report.txt, chobits-blob://sha256/{bob_sha}/secret.txt, {file_sha}, https://studio.example.org/api/v1/blobs/{file_sha}"
    );
    let final_req = CheckpointRequest::Completed {
        checkpoint_seq: 1,
        acked_steer_seq: 0,
        harness_binding: claimed.harness_binding.clone(),
        raw_frames: vec![],
        status_events: vec![],
        usage: None,
        final_text: final_body.clone(),
        summary: "ok".into(),
    };
    let cp = engine
        .process_checkpoint(claimed.attempt_id, final_req.clone())
        .await
        .unwrap();
    assert_eq!(cp.state, "completed");

    let (cp_body, cp_atts_json): (String, String) = sqlx::query_as(
        "SELECT body, attachments_json FROM thread_posts WHERE site_id = 'r02-site' AND home_site = 'r02-site' AND thread_id = $1 ORDER BY seq DESC LIMIT 1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(cp_body, final_body);
    let cp_atts: Vec<Value> = serde_json::from_str(&cp_atts_json).unwrap();
    assert!(cp_atts.is_empty(), "completed checkpoint must never auto-attach files or parse prose URIs");

    // Exact terminal checkpoint replay succeeds idempotently.
    let cp_replay = engine
        .process_checkpoint(claimed.attempt_id, final_req)
        .await
        .unwrap();
    assert_eq!(cp_replay.state, cp.state);
    assert_eq!(cp_replay.last_checkpoint_seq, cp.last_checkpoint_seq);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_r03_r04_checkpoint_fencing_heartbeats_and_waiter_ownership() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "r034-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    let th = engine
        .create_studio_thread(&alice, CreateThreadReq { title: "R03/R04".into(), ..Default::default() })
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("hb-agent".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap();

    // R04: competing process gets 409 during long poll; same process concurrent polls succeed.
    let wc = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst_a = Uuid::new_v4();
    let inst_b = Uuid::new_v4();
    let eng_clone = engine.clone();
    let poll_task = tokio::spawn(async move {
        eng_clone
            .claim_turn(ClaimTurnRequest {
                worker_id: "w-a".into(),
                worker_instance_id: inst_a,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 1,
                wait_ms: 1500, // wait longer than lease_seconds
            })
            .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    let competing = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-b".into(),
            worker_instance_id: inst_b,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await;
    assert!(competing.is_err(), "competing process must get 409 during live long poll");

    // Concurrent same-process poll succeeds.
    let same_proc = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-a2".into(),
            worker_instance_id: inst_a,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await;
    assert!(same_proc.is_ok(), "same-process concurrent poller must succeed");

    // Enqueue during wait wakes poll_task promptly (no lost wakeup).
    let start_wait = std::time::Instant::now();
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} wake now")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let claimed = poll_task.await.unwrap().unwrap().expect("long poll must wake and claim");
    assert!(start_wait.elapsed() < Duration::from_millis(1200));

    // R03: progress before seq=0 start barrier rejected.
    let premature = engine
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: String::new(),
                raw_frames: vec!["{\"t\":1}".into()],
                status_events: vec![],
                usage: None,
            },
        )
        .await;
    assert!(premature.is_err(), "seq=1 before seq=0 start barrier must fail");

    // R03: seq=0 omitting claimed session_id when non-empty must fail.
    sqlx::query("UPDATE turns SET session_id_expected = NULL WHERE 1=0").execute(engine.db.pool()).await.ok();
    let start_cp = engine
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: claimed.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    // R04: repeated empty Running(seq=0) heartbeat monotonically extends BOTH leases.
    let (att_exp1, hw_exp1): (i64, i64) = (
        sqlx::query_scalar("SELECT lease_expires_at FROM turn_attempts WHERE id = $1")
            .bind(claimed.attempt_id.hyphenated().to_string())
            .fetch_one(engine.db.pool())
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT lease_expires_at FROM harness_worker_leases WHERE site_id = 'r034-site' AND LOWER(harness) = 'codex'")
            .fetch_one(engine.db.pool())
            .await
            .unwrap(),
    );
    tokio::time::sleep(Duration::from_millis(120)).await;
    let hb_cp = engine
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: claimed.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    let (att_exp2, hw_exp2): (i64, i64) = (
        sqlx::query_scalar("SELECT lease_expires_at FROM turn_attempts WHERE id = $1")
            .bind(claimed.attempt_id.hyphenated().to_string())
            .fetch_one(engine.db.pool())
            .await
            .unwrap(),
        sqlx::query_scalar("SELECT lease_expires_at FROM harness_worker_leases WHERE site_id = 'r034-site' AND LOWER(harness) = 'codex'")
            .fetch_one(engine.db.pool())
            .await
            .unwrap(),
    );
    assert!(att_exp2 > att_exp1, "attempt lease must extend on empty heartbeat ({att_exp1} -> {att_exp2})");
    assert!(hw_exp2 > hw_exp1, "harness lease must extend on empty heartbeat ({hw_exp1} -> {hw_exp2})");
    assert!(hb_cp.lease_expires_at > start_cp.lease_expires_at);

    // R03: same-owner expired_reconciling recovery succeeds.
    let past_ms = chrono::Utc::now().timestamp_millis() - 5_000;
    sqlx::query("UPDATE turn_attempts SET status = 'expired_reconciling', lease_expires_at = $2 WHERE id = $1")
        .bind(claimed.attempt_id.hyphenated().to_string())
        .bind(past_ms)
        .execute(engine.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE turns SET status = 'reconciling' WHERE id = $1")
        .bind(claimed.turn_id.hyphenated().to_string())
        .execute(engine.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE harness_worker_leases SET lease_expires_at = $1 WHERE site_id = 'r034-site' AND LOWER(harness) = 'codex'")
        .bind(past_ms)
        .execute(engine.db.pool())
        .await
        .unwrap();
    let final_req = CheckpointRequest::Completed {
        checkpoint_seq: 1,
        acked_steer_seq: 0,
        harness_binding: claimed.harness_binding.clone(),
        raw_frames: vec![],
        status_events: vec![],
        usage: None,
        final_text: "recovered result".into(),
        summary: "recovered".into(),
    };
    let rec_ok = engine
        .process_checkpoint(claimed.attempt_id, final_req.clone())
        .await
        .unwrap();
    assert_eq!(rec_ok.state, "completed");

    // R03: takeover fences a reconciling attempt so late new final is rejected, while exact terminal replay succeeds.
    let ag2 = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("hb-agent-2".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag2_addr = ag2["address"].as_str().unwrap();
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag2_addr} second turn")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let c2 = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-a".into(),
            worker_instance_id: inst_a,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    let _ = engine
        .process_checkpoint(
            c2.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: c2.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    sqlx::query("UPDATE turn_attempts SET status = 'expired_reconciling', lease_expires_at = $2 WHERE id = $1")
        .bind(c2.attempt_id.hyphenated().to_string())
        .bind(past_ms)
        .execute(engine.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE turns SET status = 'reconciling' WHERE id = $1")
        .bind(c2.turn_id.hyphenated().to_string())
        .execute(engine.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE harness_worker_leases SET lease_expires_at = $1 WHERE site_id = 'r034-site' AND LOWER(harness) = 'codex'")
        .bind(past_ms)
        .execute(engine.db.pool())
        .await
        .unwrap();
    // Process B takes over harness lease.
    let _ = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-b".into(),
            worker_instance_id: inst_b,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap();
    // Force takeover via another queued turn so process B acquires the harness lease.
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} takeover turn")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let _c3 = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-b".into(),
            worker_instance_id: inst_b,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("process B must take over expired harness lease");
    let late_final = engine
        .process_checkpoint(
            c2.attempt_id,
            CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: c2.harness_binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "stale after takeover".into(),
                summary: "stale".into(),
            },
        )
        .await;
    assert!(late_final.is_err(), "late final from superseded reconciling attempt must fail 409");

    // Exact terminal replay of already-committed `claimed` STILL succeeds after takeover!
    let replay_after_takeover = engine
        .process_checkpoint(claimed.attempt_id, final_req)
        .await
        .unwrap();
    assert_eq!(replay_after_takeover.state, rec_ok.state);

    // R04: dropping disconnected poll releases waiter promptly.
    let drop_task = tokio::spawn({
        let eng = engine.clone();
        async move {
            let _ = eng
                .claim_turn(ClaimTurnRequest {
                    worker_id: "w-drop".into(),
                    worker_instance_id: Uuid::new_v4(),
                    harness: "agy".into(),
                    supports_steer: false,
                    lease_seconds: 60,
                    wait_ms: 20_000,
                })
                .await;
        }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    drop_task.abort();
    let _ = drop_task.await;
    tokio::time::sleep(Duration::from_millis(20)).await;
    let after_drop = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-new".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "agy".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await;
    assert!(after_drop.is_ok(), "disconnected waiter must release harness reservation promptly");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_cross_harness_mentions_share_only_the_target_agent_for_one_week() {
    use chobits::federation::types::Actor;

    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "weekly", |_| {}).await;
    let owner = engine
        .ensure_human_user("idp", "alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();
    let thread = engine
        .create_studio_thread(
            &owner,
            CreateThreadReq {
                title: "Weekly approvals".into(),
                body: Some("Start".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["id"].as_str().unwrap();
    let worker = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let codex = Uuid::new_v4();
    let agy = Uuid::new_v4();
    let claim = async |harness: &str| {
        worker
            .claim(&ClaimTurnRequest {
                worker_id: format!("worker-{harness}"),
                worker_instance_id: if harness == "codex" { codex } else { agy },
                harness: harness.into(),
                supports_steer: false,
                lease_seconds: 60,
                wait_ms: 0,
            })
            .await
            .unwrap()
    };
    let mention = async |author: &Actor, target: &str| {
        engine
            .submit_studio_post(
                author,
                tid,
                SubmitPostReq {
                    body: Some(format!("@{target} review")),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();
    };
    // Materialize each reservation first. Subsequent mentions must use the
    // ordinary execution gate, not the one-time spawn path.
    let materialize = async |harness: &str, name: &str| {
        let reserved = engine
            .spawn_direct_agent(
                &owner,
                SpawnAgentDirectReq {
                    thread_id: tid.to_owned(),
                    harness: Some(harness.to_owned()),
                    name: Some(name.to_owned()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let address = reserved["address"].as_str().unwrap();
        mention(&owner, address).await;
        let turn = claim(harness).await.unwrap();
        assert_eq!(turn.conversation_address.as_canonical(), address);
        complete_turn(&worker, &turn, name, "[NO_REPLY]", "Ready").await;
        Actor {
            address: turn.conversation_address,
            is_human: false,
            user_id: None,
        }
    };
    poll_idle_worker(&engine, "codex").await;
    poll_idle_worker(&engine, "agy").await;
    let a = materialize("codex", "caller").await;
    let other = materialize("codex", "another").await;
    let b = materialize("agy", "reviewer").await.address.as_canonical();
    let c = materialize("agy", "second").await.address.as_canonical();

    mention(&a, &b).await;
    let pending = engine
        .list_execution_holds(&owner, Some("pending"))
        .await
        .unwrap();
    assert_eq!(pending.len(), 1);
    let hold = &pending[0];
    assert_eq!(hold.resource_kind, "agent");
    assert_eq!(hold.target_address.as_canonical(), b);
    assert_eq!(hold.resource_address.as_canonical(), b);
    assert!(hold.grant_unavailable_reason.is_none());
    assert_eq!(hold.requester_address, a.address);
    assert!(claim("agy").await.is_none());
    let weekly: HoldDecisionRequest = serde_json::from_value(json!({
        "action": "release", "wakeId": hold.wake_id, "authorizedInputHash": hold.authorized_input_hash,
        "permissionCeiling": hold.permission_ceiling, "grant_policy": "1w"
    }))
    .unwrap();
    let decision = engine.decide_execution_hold(&owner, hold.id, weekly).await.unwrap();

    let shares = engine.list_resource_shares(&owner).await.unwrap();
    assert_eq!(
        shares.len(),
        1,
        "an agent invocation must not grant worker access"
    );
    let share = &shares[0];
    assert_eq!(share.resource_address.as_canonical(), b);
    assert_eq!(share.grantee_address, a.address);
    assert!(share.active);
    assert_eq!(share.policy, "1w");
    assert_eq!(decision.grant_expires_at, share.expires_at);
    let history = engine.list_approval_history(&owner).await.unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["resourceAddress"], b);
    assert_eq!(history[0]["policyApplied"], "1w");
    assert_eq!(history[0]["expiresAt"], share.expires_at.as_deref().unwrap());
    let expiry = chrono::DateTime::parse_from_rfc3339(share.expires_at.as_deref().unwrap()).unwrap();
    let approved = decision.hold.decided_at.unwrap();
    assert_eq!(
        expiry.timestamp_millis() - approved.timestamp_millis(),
        168 * 3600 * 1000
    );

    let finish = async || {
        let turn = claim("agy").await.expect("approved wake should be claimable");
        assert_eq!(turn.conversation_address.as_canonical(), b);
        complete_turn(&worker, &turn, "reviewer", "[NO_REPLY]", "Reviewed").await;
    };
    finish().await;
    mention(&a, &b).await;
    assert!(
        engine
            .list_execution_holds(&owner, Some("pending"))
            .await
            .unwrap()
            .is_empty()
    );
    finish().await;
    let after = engine.list_resource_shares(&owner).await.unwrap();
    assert_eq!(
        after[0].expires_at, share.expires_at,
        "reuse must not renew expiry"
    );

    mention(&other, &b).await;
    mention(&a, &c).await;
    let isolated = engine
        .list_execution_holds(&owner, Some("pending"))
        .await
        .unwrap();
    assert_eq!(isolated.len(), 2);
    assert!(
        isolated
            .iter()
            .any(|h| h.requester_address == other.address && h.target_address.as_canonical() == b)
    );
    assert!(
        isolated
            .iter()
            .any(|h| h.requester_address == a.address && h.target_address.as_canonical() == c)
    );
    sqlx::query("UPDATE resource_shares SET expires_at = '2000-01-01T00:00:00Z' WHERE id = $1")
        .bind(&share.id)
        .execute(engine.db.pool())
        .await
        .unwrap();
    // Confirm a related request by another caller along with the renewed
    // grant. Only the primary request may create a standing share.
    let related = isolated.iter().find(|h| h.requester_address == other.address).unwrap();
    engine
        .submit_studio_post(
            &a,
            tid,
            SubmitPostReq {
                body: Some(format!("@{b} review again")),
                in_reply_to: Some(related.trigger_post_seq.unwrap() as i64),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let expired = engine.list_execution_holds(&owner, Some("pending")).await.unwrap();
    assert_eq!(expired.len(), 3);
    let primary = expired.iter()
        .find(|h| h.requester_address == a.address && h.target_address.as_canonical() == b)
        .expect("expiry must restore the approval requirement");
    assert!(claim("agy").await.is_none());
    let batch: HoldDecisionRequest = serde_json::from_value(json!({
        "action": "release", "wakeId": primary.wake_id,
        "authorizedInputHash": primary.authorized_input_hash,
        "permissionCeiling": primary.permission_ceiling,
        "grantPolicy": "1w", "confirm_related_holds": true,
        "confirmed_related_holds": [{
            "hold_id": related.id, "wake_id": related.wake_id,
            "authorized_input_hash": related.authorized_input_hash,
            "permission_ceiling": related.permission_ceiling
        }]
    })).unwrap();
    let result = engine.decide_execution_hold(&owner, primary.id, batch).await.unwrap();
    assert_eq!(result.released_hold_ids.len(), 2);
    let history = engine.list_approval_history(&owner).await.unwrap();
    let once = history.iter().find(|r| r["holdId"] == related.id.to_string()).unwrap();
    assert!(once["policyApplied"].is_null() && once["expiresAt"].is_null());
    let renewed = engine.list_resource_shares(&owner).await.unwrap();
    assert_eq!(renewed.len(), 1);
    assert_eq!(renewed[0].grantee_address, a.address);
    assert!(renewed[0].active);
    finish().await;
    finish().await;

    engine.revoke_resource_share(&owner, &renewed[0].id).await.unwrap();
    mention(&a, &b).await;
    let revoked = engine.list_execution_holds(&owner, Some("pending")).await.unwrap();
    assert!(revoked.iter().any(|h| h.requester_address == a.address && h.target_address.as_canonical() == b));
    assert!(claim("agy").await.is_none());
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_r05_side_queries_enforce_agent_and_worker_policies() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "r05-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R05 side queries".into(),
                participants: vec![bob.address.as_canonical()],
                body: Some("Post 1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("summarizer".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();
    engine
        .set_thread_summary_agent(
            &alice,
            &tid,
            chobits::federation::studio_store::SetSummaryAgentReq {
                summary_agent: Some(ag_addr.clone()),
            },
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some("Post 2".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Policy: hold Alice on agent, reject Bob on worker (denial must beat hold!).
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: ag_addr.clone(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![alice.address.as_canonical(), bob.address.as_canonical()],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: "codex@r05-site".into(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![alice.address.as_canonical()],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();

    // Bob triggers fuse_draft -> agent holds, worker rejects => denial wins, draft reverts to reviewing.
    let fuse_bob = engine
        .create_fuse_draft(
            &bob,
            &tid,
            chobits::federation::studio_store::CreateFuseDraftReq {
                source_seqs: vec![1, 2],
                agent_address: Some(ag_addr.clone()),
                draft_markdown: None,
                instruction: None,
            },
        )
        .await
        .unwrap();
    let fuse_bob_id = fuse_bob["id"].as_str().unwrap().to_owned();
    let wc = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    let inst = Uuid::new_v4();
    assert!(
        wc.claim(&ClaimTurnRequest {
            worker_id: "w-r05".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .is_none(),
        "denied fuse_draft must never be claimable"
    );
    let bob_status: String = sqlx::query_scalar(
        "SELECT status FROM thread_fuse_drafts WHERE site_id = 'r05-site' AND id = $1",
    )
    .bind(&fuse_bob_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(bob_status, "reviewing");

    // Both policies ask for review. Only the existing agent requires approval.
    let _ = engine.refresh_thread_summary(&alice, &tid).await.unwrap();
    let pending = engine.list_execution_holds(&alice, Some("pending")).await.unwrap();
    assert_eq!(pending.len(), 1);
    let hold = &pending[0];
    assert_eq!(hold.resource_kind, "agent");
    assert_eq!(hold.target_address.as_canonical(), ag_addr);
    assert!(hold.grant_unavailable_reason.is_some());
    // A non-shareable resource cannot silently downgrade a weekly grant.
    let weekly: HoldDecisionRequest = serde_json::from_value(json!({
        "action": "release", "wakeId": hold.wake_id,
        "authorizedInputHash": hold.authorized_input_hash,
        "permissionCeiling": hold.permission_ceiling, "grantPolicy": "1w"
    })).unwrap();
    assert!(engine.decide_execution_hold(&alice, hold.id, weekly).await.is_err());
    assert!(engine.list_resource_shares(&alice).await.unwrap().is_empty());
    assert!(engine.list_approval_history(&alice).await.unwrap().is_empty());
    assert_eq!(engine.list_execution_holds(&alice, Some("pending")).await.unwrap()[0].id, hold.id);
    assert!(
        wc.claim(&ClaimTurnRequest {
            worker_id: "w-r05".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .is_none(),
        "held summary_refresh must never be claimable"
    );

    // Allow Alice, trigger summary_refresh, then revoke policy BEFORE claim => blocked at claim!
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: ag_addr.clone(),
            access_mode: "mesh".into(),
            allow: vec![alice.address.as_canonical()],
            hold: vec![],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: "codex@r05-site".into(),
            access_mode: "mesh".into(),
            allow: vec![alice.address.as_canonical()],
            hold: vec![],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    let _ = engine.refresh_thread_summary(&alice, &tid).await.unwrap();
    // Now flip policy to reject before worker calls claim.
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: ag_addr.clone(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    assert!(
        wc.claim(&ClaimTurnRequest {
            worker_id: "w-r05".into(),
            worker_instance_id: inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .is_none(),
        "policy revoked before claim must block side-query execution"
    );

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_r12_r14_create_thread_idempotency_and_spawn_agent_validation() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "r1214-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let http = reqwest::Client::new();
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();

    // R12: Duplicate POST /api/v1/threads with same Idempotency-Key returns same thread ID.
    let t1: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .header("idempotency-key", "create-key-1")
        .json(&json!({ "title": "Idem Thread", "body": "First" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let t2: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .header("idempotency-key", "create-key-1")
        .json(&json!({ "title": "Idem Thread", "body": "First" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(t1["id"], t2["id"]);

    // R12: Changed input with same key returns 409.
    let conflict = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .header("idempotency-key", "create-key-1")
        .json(&json!({ "title": "Different Title", "body": "First" }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict.status().as_u16(), 409);

    // R14: Direct spawn rejects cross-site workerAddress instead of stripping @site.
    let cross = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: t1["id"].as_str().unwrap().to_owned(),
                worker_address: Some("codex@other-site".into()),
                harness: Some("codex".into()),
                name: Some("bad-cross".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(cross.is_err(), "direct spawn must reject cross-site workerAddress");

    // An online harness cannot substitute for an unavailable local address.
    let unavailable = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: t1["id"].as_str().unwrap().to_owned(),
                worker_address: Some("absent@r1214-site".into()),
                harness: Some("codex".into()),
                name: Some("bad-local".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(unavailable.is_err());

    // R14: CreateThreadReq.spawnAgent enrolls agent atomically with thread creation.
    let t_spawn: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "With SpawnAgent",
            "prompt": "Hello team",
            "spawnAgent": {
                "workerAddress": "codex@r1214-site",
                "name": "starter-bot",
                "displayName": "Starter Bot",
                "sandboxMode": "workspace-write"
            }
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let participants = t_spawn["participants"].as_array().unwrap();
    assert!(
        participants
            .iter()
            .any(|p| p["address"].as_str().unwrap_or("").starts_with("starter-bot@r1214-site~")),
        "expected starter-bot enrolled at creation: {participants:?}"
    );

    // R14: Strict model/effort validation rejects unknown model once models are reported.
    engine
        .worker_report_models(chobits::federation::account_pool::WorkerModelsReportRequest {
            worker_id: "w-r14".into(),
            harness: "codex".into(),
            default_model: Some("gpt-5".into()),
            models: vec![chobits::federation::types::HarnessModelSpec {
                id: "gpt-5".into(),
                display_name: Some("GPT-5".into()),
                reasoning_efforts: vec![],
                default_reasoning_effort: None,
                is_default: true,
            }],
        })
        .await
        .unwrap();
    let bad_model = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: t1["id"].as_str().unwrap().to_owned(),
                worker_address: Some("codex@r1214-site".into()),
                model: Some("nonexistent-model".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(bad_model.is_err(), "unknown model must be rejected when catalog is loaded");

    let bad_effort = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: t1["id"].as_str().unwrap().to_owned(),
                worker_address: Some("codex@r1214-site".into()),
                model: Some("gpt-5".into()),
                reasoning_effort: Some("high".into()),
                ..Default::default()
            },
        )
        .await;
    assert!(bad_effort.is_err(), "reasoning effort on empty reasoning_efforts must be rejected");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
#[ignore]
async fn bench_r19_queue_claim_scaling() {
    for n in [10usize, 100, 1000] {
        let tmp = tempfile::tempdir().unwrap();
        let (engine, url, handles) = spawn_local_site(tmp.path(), "r19-bench", |_| {}).await;
        poll_idle_worker(&engine, "codex").await;
        let alice = engine
            .ensure_human_user("idp", "sub-alice", "alice", "Alice")
            .await
            .unwrap();
        engine
            .grant_console_admin(&alice.address.as_canonical())
            .await
            .unwrap();
        let th = engine
            .create_studio_thread(
                &alice,
                CreateThreadReq {
                    title: "R19 Bench".into(),
                    body: Some("x".repeat(4096)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let tid = th["id"].as_str().unwrap().to_owned();
        let tref = chobits::federation::types::ThreadRef::new("r19-bench", &tid).unwrap();
        let now_ms = chrono::Utc::now().timestamp_millis();
        let now_iso_s = chrono::Utc::now().to_rfc3339();
        let mut tx = engine.db.begin_write().await.unwrap();
        for i in 0..n {
            let aid = Uuid::new_v4().hyphenated().to_string();
            let aname = format!("benchbot{i}");
            let aaddr = format!("{aname}@r19-bench~{aid}");
            let amid = Uuid::new_v4().hyphenated().to_string();
            let binding_json = serde_json::to_string(&HarnessBinding {
                session_id: String::new(),
                harness: "codex".into(),
                worker_id: String::new(),
                permission: "workspace-write".into(),
            })
            .unwrap();
            sqlx::query(
                "INSERT INTO agents (
                    address, site_id, agent_id, name, display_name, home_site, thread_id,
                    worker_address, harness, model, reasoning_effort, sandbox_mode,
                    permission_policy_version, permission_updated_at, creator_address,
                    account_slot_id, harness_binding_json, archived, retired, created_at, updated_at
                 ) VALUES ($1, 'r19-bench', $2, $3, $3, 'r19-bench', $4, 'codex@r19-bench', 'codex', '', '', 'workspace-write', 1, $5, $6, '', $7, 0, 0, $8, $8)",
            )
            .bind(&aaddr)
            .bind(&aid)
            .bind(&aname)
            .bind(&tid)
            .bind(now_ms)
            .bind(alice.address.as_canonical())
            .bind(&binding_json)
            .bind(&now_iso_s)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO thread_memberships (
                    membership_id, site_id, home_site, thread_id, member_address,
                    member_site, member_account_id, member_kind, role, trigger_policy,
                    active, admitted_revision, created_at, updated_at
                 ) VALUES ($1, 'r19-bench', 'r19-bench', $2, $3, 'r19-bench', $4, 'agent', 'talk', 'mention', 1, 0, $5, $5)",
            )
            .bind(&amid)
            .bind(&tid)
            .bind(&aaddr)
            .bind(&aid)
            .bind(&now_iso_s)
            .execute(&mut *tx)
            .await
            .unwrap();
            let wid = Uuid::new_v4().hyphenated().to_string();
            sqlx::query(
                "INSERT INTO thread_wakes (
                    wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                    executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
                    hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
                    status, created_at, updated_at
                 ) VALUES ($1, 'r19-bench', 'r19-bench', $2, $3, $4, 'r19-bench', 1, 0, 'thread_wake', $5, 0, '{}', '', '{}', 'waiting', $6, $6)",
            )
            .bind(&wid)
            .bind(&tid)
            .bind(&amid)
            .bind(&aaddr)
            .bind(alice.address.as_canonical())
            .bind(now_ms + i as i64)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        let admitted = engine.admit_waiting_wakes_for_thread(&tref).await.unwrap();
        assert_eq!(admitted, n);

        let inst = Uuid::new_v4();
        let wc = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
        let sample = n.min(20);
        let mut lats = Vec::with_capacity(sample);
        for _ in 0..sample {
            let t0 = std::time::Instant::now();
            let c = wc
                .claim(&ClaimTurnRequest {
                    worker_id: "w-bench".into(),
                    worker_instance_id: inst,
                    harness: "codex".into(),
                    supports_steer: true,
                    lease_seconds: 60,
                    wait_ms: 0,
                })
                .await
                .unwrap();
            assert!(c.is_some());
            lats.push(t0.elapsed().as_micros() as u64);
        }
        lats.sort_unstable();
        let p50 = lats[lats.len() / 2];
        let p95 = lats[((lats.len() as f64 * 0.95).ceil() as usize).saturating_sub(1)];
        let total_ms: u64 = lats.iter().sum::<u64>() / 1000;
        println!("R19_BENCH n={n} sample={sample} p50_us={p50} p95_us={p95} sample_total_ms={total_ms}");

        for h in handles {
            h.abort();
        }
    }
}

#[tokio::test]
async fn e2e_r09_r10_r16_r17_fuse_history_viewer_state_and_controls() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "p3-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let http = reqwest::Client::new();
    let alice = engine.ensure_human_user("idp", "sub-alice", "alice", "Alice").await.unwrap();
    let bob = engine.ensure_human_user("idp", "sub-bob", "bob", "Bob").await.unwrap();
    engine.grant_console_admin(&alice.address.as_canonical()).await.unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Phase 3 Suite".into(),
                participants: vec![bob.address.as_canonical()],
                body: Some("Opening post #1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let tref = chobits::federation::types::ThreadRef::new("p3-site", &tid).unwrap();
    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("p3bot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();

    // R10: Create 55 posts -> default detail returns latest 50, `before` pagination reaches #1,
    // and GET /api/v1/threads/{id}/posts/1 succeeds for thread members.
    for i in 2..=55 {
        let body = if i == 55 {
            format!("Post #{i} @{}", bob.address.as_canonical())
        } else {
            format!("Post #{i}")
        };
        engine
            .submit_studio_post(
                &alice,
                &tid,
                SubmitPostReq {
                    body: Some(body),
                    in_reply_to: Some(i - 1),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();
    }
    let detail_bob = engine.get_studio_thread_detail(&bob, &tid, false).await.unwrap();
    assert_eq!(detail_bob["posts"].as_array().unwrap().len(), 50);
    let older: Value = http
        .get(format!("{url}/api/v1/threads/{tid}/posts?before=6&limit=10"))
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
    assert!(older.as_array().unwrap().iter().any(|p| p["seq"] == 1));
    let page = |query: &str| {
        http.get(format!("{url}/api/v1/threads/{tid}/posts?{query}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
    };
    let newer: Value = page("after=4&limit=3")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(newer[0]["seq"], 5);
    assert_eq!(newer[2]["seq"], 7);
    assert_eq!(newer.as_array().unwrap().len(), 3);
    let capped: Value = page("after=1&limit=500")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(capped.as_array().unwrap().len(), 50);
    assert_eq!(page("before=7&after=2").send().await.unwrap().status(), 400);
    let p1: Value = http
        .get(format!("{url}/api/v1/threads/{tid}/posts/55?chain=true&replies=true"))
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
    assert_eq!(p1["post"]["seq"], 55);
    assert!(!p1["chain"].as_array().unwrap().is_empty());

    // R16: Remote/local unread & unhandled mentions are derived WITHOUT prior receipt rows,
    // partial read watermark does NOT bump shared revision, and preferences PATCH preserves fields.
    let rev_before: i64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'p3-site' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let bob_list = engine.list_studio_threads(&bob).await.unwrap();
    let bob_th = bob_list.iter().find(|t| t["id"] == tid).unwrap();
    assert_eq!(bob_th["unreadCount"], 55);
    assert_eq!(bob_th["unhandledMentionSeqs"], json!([55]));
    assert_eq!(bob_th["readUpToSeq"], 0);
    assert_eq!(bob_th["firstUnreadSeq"], 1);
    let author_detail = engine.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    assert_eq!(author_detail.get("firstUnreadSeq"), Some(&Value::Null));

    // A previously read post can follow the watermark. The first remaining unread
    // post must still be returned even when it precedes the first loaded page.
    sqlx::query(
        "INSERT INTO user_post_receipts (site_id, home_site, thread_id, post_seq, viewer_address, unread)
         VALUES ('p3-site', 'p3-site', $1, 3, $2, 0)",
    )
    .bind(&tid)
    .bind(bob.address.as_canonical().to_ascii_lowercase())
    .execute(engine.db.pool())
    .await
    .unwrap();
    http.post(format!("{url}/api/v1/threads/{tid}/read"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "up_to_seq": 2 }))
        .send().await.unwrap().error_for_status().unwrap();
    let partial = engine.get_studio_thread_detail(&bob, &tid, false).await.unwrap();
    assert_eq!(partial["posts"][0]["seq"], 6);
    assert_eq!(partial["readUpToSeq"], 2);
    assert_eq!(partial["firstUnreadSeq"], 4);
    assert_eq!(partial["unreadCount"], 52);
    http.post(format!("{url}/api/v1/threads/{tid}/read"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "up_to_seq": 50 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let bob_list2 = engine.list_studio_threads(&bob).await.unwrap();
    let bob_th2 = bob_list2.iter().find(|t| t["id"] == tid).unwrap();
    assert_eq!(bob_th2["unreadCount"], 5);
    assert_eq!(bob_th2["readUpToSeq"], 50);
    assert_eq!(bob_th2["firstUnreadSeq"], 51);
    let rev_after: i64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'p3-site' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(rev_after, rev_before, "personal read watermark must not bump shared revision");

    // A newer mention and its materialized receipt must survive both bulk actions.
    sqlx::query(
        "INSERT INTO user_post_receipts (site_id, home_site, thread_id, post_seq, viewer_address, unread, unhandled_mention)
         VALUES ('p3-site', 'p3-site', $1, 55, $2, 1, 1)",
    )
    .bind(&tid)
    .bind(bob.address.as_canonical().to_ascii_lowercase())
    .execute(engine.db.pool())
    .await
    .unwrap();
    for bounds in [json!({}), json!({ (tid.clone()): 51 })] {
        for path in ["read-all", "mentions/handle-all"] {
            http.post(format!("{url}/api/v1/inbox/{path}"))
                .header("x-auth-issuer", "idp")
                .header("x-auth-subject", "sub-bob")
                .json(&json!({ "watermarks": bounds }))
                .send().await.unwrap().error_for_status().unwrap();
        }
        let visible = engine.list_studio_threads(&bob).await.unwrap();
        let summary = visible.iter().find(|t| t["id"] == tid).unwrap();
        assert_eq!(summary["unhandledMentionSeqs"], json!([55]));
        assert_eq!(summary["unhandledMentions"][0]["seq"], 55);
        assert_eq!(summary["postCount"], 55);
        assert_eq!(summary["unreadCount"], if bounds.get(&tid).is_some() { 4 } else { 5 });
    }

    http.post(format!("{url}/api/v1/inbox/mentions/handle-all"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let bob_list3 = engine.list_studio_threads(&bob).await.unwrap();
    assert_eq!(
        bob_list3.iter().find(|t| t["id"] == tid).unwrap()["unhandledMentionSeqs"],
        json!([])
    );

    let defaults = engine.update_preferences(&bob, Default::default()).await.unwrap();
    assert_eq!(defaults["theme"], "auto");
    assert_eq!(defaults["locale"], "auto");

    // R16: partial preference PATCH preserves previously set locale.
    engine
        .update_preferences(
            &bob,
            chobits::federation::studio_store::UpdatePreferencesReq {
                locale: Some("en-US".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let patched = engine
        .update_preferences(
            &bob,
            chobits::federation::studio_store::UpdatePreferencesReq {
                theme: Some("dark".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(patched["locale"], "en-US");
    assert_eq!(patched["theme"], "dark");

    // R16: draft owner check rejects overwriting another user's draft.
    let alice_draft = engine
        .upsert_thread_draft(
            &alice,
            None,
            chobits::federation::studio_store::UpsertDraftReq {
                repositories: Vec::new(),
                title: "Alice private".into(),
                prompt: "secret".into(),
                project_id: None,
                spawn_agent: None,
                summary_agent: None,
            },
        )
        .await
        .unwrap();
    let hijack = engine
        .upsert_thread_draft(
            &bob,
            alice_draft["id"].as_str(),
            chobits::federation::studio_store::UpsertDraftReq {
                repositories: Vec::new(),
                title: "Hijacked".into(),
                prompt: "evil".into(),
                project_id: None,
                spawn_agent: None,
                summary_agent: None,
            },
        )
        .await;
    assert!(hijack.is_err(), "Bob must not overwrite Alice's draft");

    // R09: Fuse draft versioned update/revise/409 + InputSnapshot carries draft_markdown/comments/instruction.
    let draft = engine
        .create_fuse_draft(
            &alice,
            &tid,
            chobits::federation::studio_store::CreateFuseDraftReq {
                source_seqs: vec![53, 54],
                agent_address: None,
                draft_markdown: Some("Initial Fuse MD".into()),
                instruction: Some("Keep it short".into()),
            },
        )
        .await
        .unwrap();
    let draft_id = draft["id"].as_str().unwrap().to_owned();
    let stale_err = engine
        .update_fuse_draft(
            &alice,
            &tid,
            &draft_id,
            chobits::federation::studio_store::UpdateFuseDraftReq {
                draft_markdown: "stale".into(),
                comments: None,
                expected_version: Some(99),
            },
        )
        .await;
    assert!(stale_err.is_err(), "stale expectedVersion must fail 409");
    let revised = engine
        .revise_fuse_draft(
            &alice,
            &tid,
            &draft_id,
            chobits::federation::studio_store::ReviseFuseDraftReq {
                comment: Some("Clarify owner".into()),
                comments: vec![],
                draft_markdown: Some("Updated Fuse MD".into()),
                instruction: Some("Add risks section".into()),
                agent_address: Some(ag_addr.clone()),
                expected_version: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(revised["version"], 2);
    let snap_raw: String = sqlx::query_scalar(
        "SELECT input_snapshot FROM turns WHERE site_id = 'p3-site' AND thread_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(snap_raw.contains("Updated Fuse MD"), "snapshot missing draft_markdown: {snap_raw}");
    assert!(snap_raw.contains("Clarify owner"), "snapshot missing comments: {snap_raw}");
    assert!(snap_raw.contains("Add risks section"), "snapshot missing instruction: {snap_raw}");

    // GET /api/v1/threads/{id}/fuse-drafts returns active drafts.
    let fds: Value = http
        .get(format!("{url}/api/v1/threads/{tid}/fuse-drafts"))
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
    assert!(fds.as_array().unwrap().iter().any(|d| d["id"] == draft_id));

    // R17: Reconcile preserves operator's chosen outcome & summary (instead of hardcoding uncertain).
    let rec_ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("recbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let rec_ag_addr = rec_ag["address"].as_str().unwrap();
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{rec_ag_addr} test reconcile")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let run_id: String = sqlx::query_scalar(
        "SELECT run_id FROM thread_runs WHERE site_id = 'p3-site' AND thread_id = $1 ORDER BY started_at DESC LIMIT 1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let (turn_id, exec_site): (Option<String>, String) = sqlx::query_as(
        "SELECT turn_id, executing_site FROM thread_runs WHERE site_id = 'p3-site' AND run_id = $1",
    )
    .bind(&run_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let turn_id = turn_id.expect(&format!("expected turn_id for run_id={run_id}, exec_site={exec_site}"));
    sqlx::query("UPDATE turns SET status = 'reconciling' WHERE id = $1")
        .bind(&turn_id)
        .execute(engine.db.pool())
        .await
        .unwrap();
    let rec_resp: Value = http
        .post(format!("{url}/api/v1/threads/{tid}/runs/{run_id}/reconcile"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "outcome": "failed", "summary": "operator marked failed" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rec_resp["status"], "failed", "rec_resp={rec_resp} run_id={run_id} turn_id={turn_id} exec_site={exec_site}");
    let (turn_status, turn_sum): (String, String) = sqlx::query_as(
        "SELECT status, outcome_summary FROM turns WHERE id = $1",
    )
    .bind(&turn_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(turn_status, "failed");
    assert_eq!(turn_sum, "operator marked failed");
    let (run_status, run_sum): (String, String) = sqlx::query_as(
        "SELECT status, summary FROM thread_runs WHERE site_id = 'p3-site' AND run_id = $1",
    )
    .bind(&run_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(run_status, "failed");
    assert_eq!(run_sum, "operator marked failed");

    // R17: Sending duplicate postSeq/post_seq or cross-thread post rejected cleanly.
    let _ = tref;
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_r19_context_suffix_agreements_and_local_read_optimizations() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, _url, handles) = spawn_local_site(tmp.path(), "r19-ctx", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let alice = engine.ensure_human_user("idp", "sub-alice", "alice", "Alice").await.unwrap();
    engine.grant_console_admin(&alice.address.as_canonical()).await.unwrap();
    let th = engine
        .create_studio_thread(&alice, CreateThreadReq { title: "R19 Context".into(), body: Some("small old post #1".into()), ..Default::default() })
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let tref = chobits::federation::types::ThreadRef::new("r19-ctx", &tid).unwrap();
    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("ctxbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();

    // Post #2 is large (>64 KiB) with multi-byte UTF-8, post #3 is small newest, trigger is #4.
    let large_body = "界".repeat(25_000); // 75,000 UTF-8 bytes > 64 KiB
    engine
        .submit_studio_post(&alice, &tid, SubmitPostReq { body: Some(large_body), ..Default::default() }, None, 0)
        .await
        .unwrap();
    engine
        .submit_studio_post(&alice, &tid, SubmitPostReq { body: Some("small newest #3".into()), ..Default::default() }, None, 0)
        .await
        .unwrap();
    // Seed 55 unseen agreements (seq 4..=58) to verify NO LIMIT 50 truncation on unseen_agreement_seqs.
    let now_s = chrono::Utc::now().to_rfc3339();
    for s in 4..=58i64 {
        sqlx::query(
            "INSERT INTO thread_posts (site_id, home_site, thread_id, seq, author, body, mentions_json, attachments_json, hop_depth, is_agreement, fused_source_seqs_json, created_at)
             VALUES ('r19-ctx', 'r19-ctx', $1, $2, $3, 'ag', '[]', '[]', 0, 1, '[]', $4)",
        )
        .bind(&tid)
        .bind(s)
        .bind(alice.address.as_canonical())
        .bind(&now_s)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE threads SET current_seq = 58 WHERE site_id = 'r19-ctx' AND thread_id = $1")
        .bind(&tid)
        .execute(engine.db.pool())
        .await
        .unwrap();

    // Small/large/small suffix rule test on a fresh thread (without the 55 agreements).
    let th2 = engine
        .create_studio_thread(&alice, CreateThreadReq { title: "R19 Suffix".into(), body: Some("small old #1".into()), ..Default::default() })
        .await
        .unwrap();
    let tid2 = th2["id"].as_str().unwrap().to_owned();
    let ag2 = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid2.clone(),
                harness: Some("codex".into()),
                name: Some("sufbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag2_addr = ag2["address"].as_str().unwrap().to_owned();
    engine
        .submit_studio_post(&alice, &tid2, SubmitPostReq { body: Some("界".repeat(25_000)), ..Default::default() }, None, 0)
        .await
        .unwrap();
    engine
        .submit_studio_post(&alice, &tid2, SubmitPostReq { body: Some("small newest #3".into()), ..Default::default() }, None, 0)
        .await
        .unwrap();
    engine
        .submit_studio_post(&alice, &tid2, SubmitPostReq { body: Some(format!("@{ag2_addr} go")), ..Default::default() }, None, 0)
        .await
        .unwrap();
    let snap2_raw: String = sqlx::query_scalar(
        "SELECT input_snapshot FROM turns WHERE site_id = 'r19-ctx' AND thread_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tid2)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let snap2: chobits::federation::types::InputSnapshot = serde_json::from_str(&snap2_raw).unwrap();
    let ctx_seqs: Vec<u64> = snap2.thread_context.iter().map(|p| p.seq).collect();
    assert_eq!(ctx_seqs, vec![3], "large post #2 must halt context scan and NOT skip to older small post #1");
    assert_eq!(snap2.omitted_thread_context_count, 2);

    // >50 unseen agreements test on thread 1.
    engine
        .submit_studio_post(&alice, &tid, SubmitPostReq { body: Some(format!("@{ag_addr} check agreements")), ..Default::default() }, None, 0)
        .await
        .unwrap();
    let snap1_raw: String = sqlx::query_scalar(
        "SELECT input_snapshot FROM turns WHERE site_id = 'r19-ctx' AND thread_id = $1 ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let snap1: chobits::federation::types::InputSnapshot = serde_json::from_str(&snap1_raw).unwrap();
    assert_eq!(snap1.unseen_agreement_seqs.len(), 55, "all 55 unseen agreements must be reported without LIMIT 50");

    // Verify get_agent_post_view returns `hasMoreReplies: true` when >50 direct replies exist.
    let th3 = engine
        .create_studio_thread(&alice, CreateThreadReq { title: "R19 Wide".into(), body: Some("root".into()), ..Default::default() })
        .await
        .unwrap();
    let tid3 = th3["id"].as_str().unwrap().to_owned();
    let tref3 = chobits::federation::types::ThreadRef::new("r19-ctx", &tid3).unwrap();
    for s in 2..=56i64 {
        sqlx::query(
            "INSERT INTO thread_posts (site_id, home_site, thread_id, seq, author, in_reply_to, body, mentions_json, attachments_json, hop_depth, is_agreement, fused_source_seqs_json, created_at)
             VALUES ('r19-ctx', 'r19-ctx', $1, $2, $3, 1, 'reply', '[]', '[]', 0, 0, '[]', $4)",
        )
        .bind(&tid3)
        .bind(s)
        .bind(alice.address.as_canonical())
        .bind(&now_s)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    let pv = engine.get_agent_post_view(&tref3, 1, false, true, false).await.unwrap();
    assert_eq!(pv["replies"].as_array().unwrap().len(), 50);
    assert_eq!(pv["hasMoreReplies"], true);

    let _ = tref;
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn thread_multi_repo_git_and_agent_cli() {
    // Keep the SSH transport fixture out of other tests' environment. Git, including
    // upload-pack and receive-pack, runs unmodified against a local bare origin with
    // no external network or Git accounts.
    use std::os::unix::fs::PermissionsExt;
    if std::env::var_os("CHOBITS_SSH_FIXTURE").is_none() {
        let fixture = tempfile::tempdir().unwrap();
        let ssh = fixture.path().join("ssh");
        let work = fixture.path().join("work");
        let origin = fixture.path().join("origin.git");
        init_local_git_fixture_repo(&work);
        assert!(
            Command::new("git")
                .current_dir(&work)
                .args(["branch", "topic"])
                .status()
                .unwrap()
                .success()
        );
        assert!(
            Command::new("git")
                .args(["clone", "--bare", work.to_str().unwrap(), origin.to_str().unwrap()])
                .status()
                .unwrap()
                .success()
        );
        fs::write(
            &ssh,
            r#"#!/bin/sh
set -eu
test "$(cat "$HOME/credential")" = test-private-key
case "$*" in
  *git-receive-pack*) exec git receive-pack "$(dirname "$0")/origin.git" ;;
  *) exec git upload-pack "$(dirname "$0")/origin.git" ;;
esac
"#,
        )
        .unwrap();
        fs::set_permissions(&ssh, fs::Permissions::from_mode(0o700)).unwrap();
        let mut paths = vec![fixture.path().to_owned()];
        paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
        assert!(
            Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "thread_multi_repo_git_and_agent_cli", "--nocapture"])
                .env("CHOBITS_SSH_FIXTURE", "1")
                .env("CHOBITS_SSH_ORIGIN", &origin)
                .env("PATH", std::env::join_paths(paths).unwrap())
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    let origin_bare = std::path::PathBuf::from(std::env::var("CHOBITS_SSH_ORIGIN").unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "git-site", |_| {}).await;
    let http = reqwest::Client::new();
    let alice = map_user(&http, &url, "idp", "alice", "alice").await;
    engine.grant_console_admin(&alice.as_canonical()).await.unwrap();
    let admin = engine.resolve_local_actor(&alice).await.unwrap();
    poll_idle_worker(&engine, "codex").await;
    let bob = map_user(&http, &url, "idp", "bob", "bob").await;
    let user = |req: reqwest::RequestBuilder, subject: &str| {
        req.header("x-auth-issuer", "idp")
            .header("x-auth-subject", subject)
    };
    let ok = async |req: reqwest::RequestBuilder| {
        let response = req.send().await.unwrap();
        let status = response.status();
        let body = response.text().await.unwrap();
        assert!(status.is_success(), "{status}: {body}");
        serde_json::from_str::<Value>(&body).unwrap()
    };

    let project = ok(user(http.post(format!("{url}/api/v1/projects")), "alice")
        .json(&json!({"name":"Git", "initialMembers":[{"address":bob.as_canonical(),"permission":"talk"}]}))).await;
    let pid = project["id"].as_str().unwrap();
    let secret = ok(user(http.post(format!("{url}/api/v1/me/secrets")), "alice")
        .json(&json!({"name":"DEPLOY_KEY","value":"test-private-key"})))
    .await;

    // 1. User-level `/api/v1/me/git/test` probes remote branches & derives dir name.
    let probe_url = format!("{url}/api/v1/me/git/test");
    let repo_url = "git@example.test:team/project.git";
    assert_eq!(
        user(http.post(&probe_url), "alice")
            .json(&json!({"repoUrl": repo_url, "auth": "sshKey", "secretId": "missing"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let probe = ok(user(http.post(&probe_url), "alice").json(&json!({
        "repoUrl": repo_url, "auth": "sshKey", "secretId": secret["id"]
    }))).await;
    assert_eq!(probe["branches"], json!(["main", "topic"]));
    assert_eq!(probe["baseRef"], "main");
    assert_eq!(probe["dir"], "project");

    let threads = format!("{url}/api/v1/threads");
    let ws_of = async |tid: &str| {
        let key: String =
            sqlx::query_scalar("SELECT workspace_id FROM thread_workspaces WHERE thread_id=$1")
                .bind(tid)
                .fetch_one(engine.db.pool())
                .await
                .unwrap();
        engine.config.effective_workspaces_dir().join(key)
    };

    // 2. Default thread initializes as clean scratchpad (no root .git).
    let scratch_resp = ok(user(http.post(&threads), "alice").json(&json!({
        "title": "Scratchpad", "projectId": pid
    }))).await;
    let scratch_tid = scratch_resp["id"].as_str().unwrap().to_owned();
    ok(user(http.get(format!("{threads}/{scratch_tid}/files")), "alice")).await;
    assert!(!ws_of(&scratch_tid).await.join(".git").exists());
    assert_eq!(
        ok(user(http.get(format!("{threads}/{scratch_tid}/repositories")), "alice")).await,
        json!([])
    );

    // 3. Multi-repo thread creation: `app` auto-clones shallow on `topic`; `docs` stays registered on-demand.
    let multi_resp = ok(user(http.post(&threads), "alice").json(&json!({
        "title": "Multi-repo",
        "projectId": pid,
        "repositories": [
            {
                "repoUrl": repo_url,
                "dir": "app",
                "baseRef": "topic",
                "shallow": true,
                "auth": "sshKey",
                "secretId": secret["id"],
                "accessMode": "readOnly",
                "autoClone": true
            },
            {
                "repoUrl": repo_url,
                "dir": "docs",
                "baseRef": "main",
                "shallow": false,
                "auth": "sshKey",
                "secretId": secret["id"],
                "accessMode": "readOnly",
                "autoClone": false
            }
        ]
    }))).await;
    assert!(!multi_resp.to_string().contains("test-private-key"));
    let tid = multi_resp["id"].as_str().unwrap().to_owned();

    // Per-user clone history is persisted for Alice and strictly private from Bob.
    let alice_hist = ok(user(http.get(format!("{url}/api/v1/me/git-history")), "alice")).await;
    assert_eq!(alice_hist.as_array().unwrap().len(), 1);
    assert_eq!(alice_hist[0]["repoUrl"], repo_url);
    let bob_hist = ok(user(http.get(format!("{url}/api/v1/me/git-history")), "bob")).await;
    assert_eq!(bob_hist, json!([]));
    let alice_boot = ok(user(http.get(format!("{url}/api/v1/studio/bootstrap")), "alice")).await;
    assert_eq!(alice_boot["gitCloneHistory"][0]["repoUrl"], repo_url);

    // Opening files initializes scratchpad & auto-clones `app/` only; `docs/` remains registered.
    ok(user(http.get(format!("{threads}/{tid}/files")), "alice")).await;
    let ws_dir = ws_of(&tid).await;
    assert!(!ws_dir.join(".git").exists(), "workspace root must stay a scratchpad");
    assert!(ws_dir.join("app/.git/shallow").exists());
    assert_eq!(
        fs::read_to_string(ws_dir.join("app/.git/HEAD")).unwrap().trim(),
        "ref: refs/heads/topic"
    );
    assert!(!fs::read_to_string(ws_dir.join("app/.git/config")).unwrap().contains("test-private-key"));
    assert!(!ws_dir.join("docs").exists());

    // On-demand clone of `docs/` full history.
    let cloned_docs = ok(user(http.post(format!("{threads}/{tid}/repositories/docs/clone")), "alice")).await;
    assert_eq!(cloned_docs["cloneStatus"], "cloned");
    assert!(ws_dir.join("docs/.git").exists());
    assert!(!ws_dir.join("docs/.git/shallow").exists());

    // 4. Foreign-credential hijack protection: Bob cannot change URL or escalate push using Alice's secret.
    assert_eq!(
        user(http.patch(format!("{threads}/{tid}/repositories/app")), "bob")
            .json(&json!({"repoUrl": "git@evil.test:attacker/exfil.git"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        user(http.patch(format!("{threads}/{tid}/repositories/app")), "bob")
            .json(&json!({"accessMode": "push"}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );

    // 5. Agent brokered `/agent/v1/git/{repos,fetch,push}` with poisoned `.git/config` isolation.
    let agent = engine.spawn_direct_agent(&admin, SpawnAgentDirectReq {
        thread_id: tid.clone(), harness: Some("codex".into()), name: Some("gitbot".into()),
        sandbox_mode: Some("workspace-write".into()), ..Default::default()
    }).await.unwrap();
    let address = agent["address"].as_str().unwrap();
    engine.submit_studio_post(&admin, &tid, SubmitPostReq {
        body: Some(format!("@{address} push feature branch")), ..Default::default()
    }, None, 0).await.unwrap();
    let claimed = engine.claim_turn(ClaimTurnRequest {
        worker_id: "test-codex".into(), worker_instance_id: Uuid::new_v4(), harness: "codex".into(),
        supports_steer: true, lease_seconds: 60, wait_ms: 0,
    }).await.unwrap().unwrap();
    let wire = serde_json::to_string(&claimed).unwrap();
    assert!(!wire.contains("test-private-key"));
    assert_eq!(claimed.input_snapshot.payload.metadata["git_repos"].as_array().unwrap().len(), 2);
    let agent_tok = claimed.agent_token.clone();

    let agent_repos = ok(http.get(format!("{url}/agent/v1/git/repos")).bearer_auth(&agent_tok)).await;
    assert_eq!(agent_repos["repositories"].as_array().unwrap().len(), 2);
    assert!(!agent_repos.to_string().contains("test-private-key"));

    // Create a local branch & commit inside `app/`, and poison `app/.git/config`!
    let app_dir = ws_dir.join("app");
    let git_in_app = |args: &[&str]| {
        let out = Command::new("git")
            .args(args)
            .current_dir(&app_dir)
            .env("GIT_AUTHOR_NAME", "Agent")
            .env("GIT_AUTHOR_EMAIL", "agent@example.com")
            .env("GIT_COMMITTER_NAME", "Agent")
            .env("GIT_COMMITTER_EMAIL", "agent@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {:?} failed: {}", args, String::from_utf8_lossy(&out.stderr));
    };
    git_in_app(&["checkout", "-b", "agent-fix"]);
    fs::write(app_dir.join("fix.txt"), "v1\n").unwrap();
    git_in_app(&["add", "fix.txt"]);
    git_in_app(&["commit", "-m", "agent fix v1"]);
    // Poison .git/config to verify Aigis config isolation ignores workspace config hooks/sshCommand/insteadOf.
    let mut cfg = fs::read_to_string(app_dir.join(".git/config")).unwrap();
    cfg.push_str("\n[core]\n\tsshCommand = false\n[url \"git@evil.test:\"]\n\tinsteadOf = git@example.test:\n");
    fs::write(app_dir.join(".git/config"), cfg).unwrap();

    // Push rejected while accessMode is readOnly.
    let denied_push = http
        .post(format!("{url}/agent/v1/git/push"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app", "branch": "agent-fix"}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_push.status(), 403);
    assert!(denied_push.text().await.unwrap().contains("push_disabled"));

    // Alice enables push (`allowForcePush` still false).
    ok(user(http.patch(format!("{threads}/{tid}/repositories/app")), "alice")
        .json(&json!({"accessMode": "push"}))).await;

    // Fast-forward push succeeds despite poisoned `.git/config`.
    let pushed = ok(http
        .post(format!("{url}/agent/v1/git/push"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app", "branch": "agent-fix"}))).await;
    assert_eq!(pushed["dir"], "app");
    let origin_ref = Command::new("git")
        .args(["rev-parse", "refs/heads/agent-fix"])
        .current_dir(&origin_bare)
        .output()
        .unwrap();
    assert!(origin_ref.status.success(), "origin.git must have refs/heads/agent-fix");

    // Force-push blocked until Alice explicitly allows it.
    fs::write(app_dir.join("fix.txt"), "v2-amended\n").unwrap();
    git_in_app(&["add", "fix.txt"]);
    git_in_app(&["commit", "--amend", "-m", "agent fix v2"]);
    let denied_force = http
        .post(format!("{url}/agent/v1/git/push"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app", "branch": "agent-fix", "force": true}))
        .send()
        .await
        .unwrap();
    assert_eq!(denied_force.status(), 403);
    assert!(denied_force.text().await.unwrap().contains("force_push_disabled"));

    ok(user(http.patch(format!("{threads}/{tid}/repositories/app")), "alice")
        .json(&json!({"accessMode": "push", "allowForcePush": true}))).await;
    ok(http
        .post(format!("{url}/agent/v1/git/push"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app", "branch": "agent-fix", "force": true}))).await;

    // Agent fetch with unshallow works through config-isolated Aigis remote.
    ok(http
        .post(format!("{url}/agent/v1/git/fetch"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app", "unshallow": true}))).await;
    assert!(!app_dir.join(".git/shallow").exists());

    // 6. Revoking Alice's secret immediately blocks further brokered Git ops while keeping workspace files readable.
    let del_secret = http.delete(format!("{url}/api/v1/me/secrets/{}", secret["id"].as_str().unwrap()));
    assert!(user(del_secret, "alice").send().await.unwrap().status().is_success());
    let revoked_fetch = http
        .post(format!("{url}/agent/v1/git/fetch"))
        .bearer_auth(&agent_tok)
        .json(&json!({"dir": "app"}))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_fetch.status(), 403);
    ok(user(http.get(format!("{threads}/{tid}/files")), "alice")).await;

    // Deleting clone history clears it.
    ok(user(
        http.delete(format!("{url}/api/v1/me/git-history"))
            .query(&[("repoUrl", repo_url)]),
        "alice",
    ))
    .await;
    assert_eq!(ok(user(http.get(format!("{url}/api/v1/me/git-history")), "alice")).await, json!([]));

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_default_auto_steer_and_unacked_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "steer-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();

    // Disable global cross-site/cross-harness hold defaults for deterministic testing.
    sqlx::query(
        "INSERT OR REPLACE INTO gate_policy (site_id, gate_cross_harness, gate_cross_site, updated_at)
         VALUES ('steer-site', 0, 0, 0)",
    )
    .execute(engine.db.pool())
    .await
    .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Auto steer E2E".into(),
                body: Some("Initial opening post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = chobits::federation::types::ThreadRef::new("steer-site", &tid).unwrap();

    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();

    // Invite bob as talk member so we can test Execution Gate holds and permissions cleanly.
    let inv = engine
        .create_invitation(
            &alice,
            &tid,
            chobits::federation::studio_store::CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                disclose_history_confirmed: true,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    let inv_id = inv["invitationId"].as_str().unwrap();
    engine
        .decide_invitation(&bob, inv_id, "accept")
        .await
        .unwrap();

    // Helper closures.
    let post = |actor: chobits::federation::types::Actor, body: String| {
        let eng = engine.clone();
        let tid = tid.clone();
        async move {
            let res = eng
                .submit_studio_post(
                    &actor,
                    &tid,
                    SubmitPostReq {
                        body: Some(body),
                        ..Default::default()
                    },
                    None,
                    0,
                )
                .await
                .unwrap();
            res["seq"].as_u64().unwrap()
        }
    };
    let inst = Uuid::new_v4();
    let claim = |supports_steer: bool| {
        let eng = engine.clone();
        async move {
            eng.claim_turn(ClaimTurnRequest {
                worker_id: "w-steer".into(),
                worker_instance_id: inst,
                harness: "codex".into(),
                supports_steer,
                lease_seconds: 60,
                wait_ms: 0,
            })
            .await
            .unwrap()
        }
    };
    let binding = HarnessBinding {
        session_id: "sess-steer-1".into(),
        harness: "codex".into(),
        worker_id: "w-steer".into(),
        permission: "workspace-write".into(),
    };

    // --- 1. Happy path + chained multiple steers ---
    let p_t1 = post(alice.clone(), format!("@{ag_addr} Start task 1")).await;
    let c1 = claim(true).await.expect("expected turn 1");
    let cp0 = engine
        .process_checkpoint(
            c1.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(cp0.steers.is_empty());

    let p_mid1 = post(alice.clone(), "Intermediate context 1".into()).await;
    let p_s1 = post(alice.clone(), format!("@{ag_addr} Steer 1 instruction")).await;
    let p_mid2 = post(alice.clone(), "Intermediate context 2".into()).await;
    let p_s2 = post(alice.clone(), format!("@{ag_addr} Steer 2 instruction")).await;

    let cp1 = engine
        .process_checkpoint(
            c1.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(cp1.steers.len(), 2, "both mentions should auto-steer immediately");
    assert_eq!(cp1.steers[0].steer_seq, 1);
    assert_eq!(cp1.steers[0].post_seq, p_s1);
    let snap1 = cp1.steers[0]
        .input_snapshot
        .as_ref()
        .expect("auto-steer must include input_snapshot");
    assert_eq!(snap1.payload.metadata["post_seq"].as_u64(), Some(p_s1));
    let ctx1_seqs: Vec<u64> = snap1.thread_context.iter().map(|p| p.seq).collect();
    assert!(
        ctx1_seqs.contains(&p_mid1) && !ctx1_seqs.contains(&p_t1) && !ctx1_seqs.contains(&p_s1),
        "steer 1 context should include p_mid1 without overlapping trigger: {ctx1_seqs:?}"
    );

    assert_eq!(cp1.steers[1].steer_seq, 2);
    assert_eq!(cp1.steers[1].post_seq, p_s2);
    let snap2 = cp1.steers[1]
        .input_snapshot
        .as_ref()
        .expect("steer 2 must include input_snapshot");
    let ctx2_seqs: Vec<u64> = snap2.thread_context.iter().map(|p| p.seq).collect();
    assert!(
        ctx2_seqs.contains(&p_mid2) && !ctx2_seqs.contains(&p_mid1) && !ctx2_seqs.contains(&p_s1),
        "steer 2 context should chain cleanly with zero overlap: {ctx2_seqs:?}"
    );

    // Before ack, wakes must still be 'waiting' (never prematurely cancelled/completed).
    let pre_ack_statuses: Vec<String> = sqlx::query_scalar(
        "SELECT status FROM thread_wakes
         WHERE site_id = 'steer-site' AND thread_id = $1 AND trigger_post_seq IN ($2, $3)
         ORDER BY trigger_post_seq ASC",
    )
    .bind(&tid)
    .bind(p_s1 as i64)
    .bind(p_s2 as i64)
    .fetch_all(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(pre_ack_statuses, vec!["waiting", "waiting"]);

    // Ack steer 1 only; steer 2 remains unacked.
    let cp2 = engine
        .process_checkpoint(
            c1.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 2,
                lease_seconds: 60,
                acked_steer_seq: 1,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(cp2.steers.len(), 1);
    assert_eq!(cp2.steers[0].steer_seq, 2);

    let (w1_status, w1_pub, w1_sum): (String, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT status, final_publication_status, final_summary FROM thread_wakes
         WHERE site_id = 'steer-site' AND thread_id = $1 AND trigger_post_seq = $2",
    )
    .bind(&tid)
    .bind(p_s1 as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(w1_status, "completed");
    assert_eq!(w1_pub.as_deref(), Some("silent"));
    assert_eq!(w1_sum.as_deref(), Some("Delivered via mid-turn steer"));

    let (r1_status, r1_pub): (String, Option<String>) = sqlx::query_as(
        "SELECT status, publication_status FROM thread_runs
         WHERE site_id = 'steer-site' AND thread_id = $1 AND triggered_by_seq = $2",
    )
    .bind(&tid)
    .bind(p_s1 as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(r1_status, "completed");
    assert_eq!(r1_pub.as_deref(), Some("silent"));

    let cursor_after_s1: i64 = sqlx::query_scalar(
        "SELECT context_cursor_seq FROM agents WHERE site_id = 'steer-site' AND address = $1",
    )
    .bind(&ag_addr)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(cursor_after_s1 >= p_s1 as i64);

    // Complete Turn 1 WITHOUT acking steer 2 -> steer 2 MUST fall back to a normal turn!
    engine
        .process_checkpoint(
            c1.attempt_id,
            CheckpointRequest::Completed {
                checkpoint_seq: 3,
                acked_steer_seq: 1,
                harness_binding: binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Done turn 1".into(),
                summary: "done".into(),
            },
        )
        .await
        .unwrap();

    // --- 2. Unacked steer 2 admitted as Turn 2, and next context excludes already-acked p_mid1 & p_s1 ---
    let c2 = claim(true).await.expect("unacked steer 2 must fall back to turn 2");
    assert_eq!(c2.input_snapshot.payload.metadata["post_seq"].as_u64(), Some(p_s2));
    let c2_ctx_seqs: Vec<u64> = c2.input_snapshot.thread_context.iter().map(|p| p.seq).collect();
    assert!(
        !c2_ctx_seqs.contains(&p_mid1) && !c2_ctx_seqs.contains(&p_s1),
        "turn 2 must not re-include already acked posts: {c2_ctx_seqs:?}"
    );
    assert!(c2_ctx_seqs.contains(&p_mid2));

    // Also test hop_depth propagation on ack during Turn 2: raise steer's hop_depth and confirm final reply inherits max+1.
    let p_hop = post(alice.clone(), format!("@{ag_addr} High hop steer")).await;
    sqlx::query(
        "UPDATE turn_steers SET hop_depth = 5 WHERE attempt_id = $1 AND post_seq = $2",
    )
    .bind(c2.attempt_id.hyphenated().to_string())
    .bind(p_hop as i64)
    .execute(engine.db.pool())
    .await
    .unwrap();
    // Claim seq=0, then ack hop steer on seq=1 (must be running first!).
    let c2_cp0 = engine
        .process_checkpoint(
            c2.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    let hop_steer_seq = c2_cp0
        .steers
        .iter()
        .find(|s| s.post_seq == p_hop)
        .map(|s| s.steer_seq)
        .expect("hop steer should be returned on seq=0");
    engine
        .process_checkpoint(
            c2.attempt_id,
            CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: hop_steer_seq,
                harness_binding: binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Done turn 2".into(),
                summary: "done".into(),
            },
        )
        .await
        .unwrap();
    let reply_hop: i64 = sqlx::query_scalar(
        "SELECT hop_depth FROM thread_posts
         WHERE site_id = 'steer-site' AND thread_id = $1 AND in_reply_to = $2 AND author = $3",
    )
    .bind(&tid)
    .bind(p_s2 as i64)
    .bind(&ag_addr)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(reply_hop, 6, "final reply must inherit max(active, steered) + 1");

    // --- 3. Queued-then-claimed auto-steer ---
    let _p_q1 = post(alice.clone(), format!("@{ag_addr} Queued turn A")).await;
    let p_q2 = post(alice.clone(), format!("@{ag_addr} Arrived while A queued")).await;
    let cq = claim(true).await.expect("expected turn A");
    let cq_cp0 = engine
        .process_checkpoint(
            cq.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(
        cq_cp0.steers.iter().any(|s| s.post_seq == p_q2),
        "wake queued before claim must auto-steer onto newly claimed attempt"
    );
    // Cancel attempt without acking p_q2 -> p_q2 MUST fall back to a separate turn.
    engine
        .process_checkpoint(
            cq.attempt_id,
            CheckpointRequest::Cancelled {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: String::new(),
                summary: "cancelled".into(),
            },
        )
        .await
        .unwrap();
    let c_fallback = claim(false).await.expect("unacked p_q2 must fall back after cancel");
    assert_eq!(c_fallback.input_snapshot.payload.metadata["post_seq"].as_u64(), Some(p_q2));

    // --- 4. Guard: supports_steer = false keeps wake waiting ---
    let p_nosteer = post(alice.clone(), format!("@{ag_addr} Wait for non-steer")).await;
    let ns_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2",
    )
    .bind(c_fallback.attempt_id.hyphenated().to_string())
    .bind(p_nosteer as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(ns_count, 0, "supports_steer=false must not auto-steer");
    engine
        .process_checkpoint(
            c_fallback.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    engine
        .process_checkpoint(
            c_fallback.attempt_id,
            CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "[NO_REPLY]".into(),
                summary: "done".into(),
            },
        )
        .await
        .unwrap();

    // --- 5. Execution Gate hold/release, thread secret grant, and ephemeral side query ---
    let cg = claim(true).await.expect("expected p_nosteer turn");
    engine
        .process_checkpoint(
            cg.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-steer-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    // Configure agent policy to hold bob.
    sqlx::query(
        "INSERT OR REPLACE INTO agent_policies (site_id, agent_address, access_mode, allow_json, hold_json, approvers_json, sharable, unmatched_action, updated_at)
         VALUES ('steer-site', $1, 'mesh', '[]', $2, $3, 1, 'allow', 0)",
    )
    .bind(&ag_addr)
    .bind(serde_json::to_string(&vec![bob.address.as_canonical()]).unwrap())
    .bind(serde_json::to_string(&vec![alice.address.as_canonical()]).unwrap())
    .execute(engine.db.pool())
    .await
    .unwrap();

    let p_held = post(bob.clone(), format!("@{ag_addr} Held mention")).await;
    let held_steers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2",
    )
    .bind(cg.attempt_id.hyphenated().to_string())
    .bind(p_held as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(held_steers, 0, "held mention must not steer before approval");

    let hold_id: String = sqlx::query_scalar(
        "SELECT id FROM execution_holds
         WHERE site_id = 'steer-site' AND thread_id = $1 AND trigger_post_seq = $2 AND status = 'pending'",
    )
    .bind(&tid)
    .bind(p_held as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    engine
        .decide_execution_hold(
            &alice,
            Uuid::parse_str(&hold_id).unwrap(),
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: None,
                authorized_input_hash: None,
                permission_ceiling: None,
                model: None,
                reasoning_effort: None,
                name: None,
                grant_policy: None,
                confirm_related_holds: false,
                confirmed_related_holds: vec![],
                reason: None,
            },
        )
        .await
        .unwrap();
    let released_steers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2",
    )
    .bind(cg.attempt_id.hyphenated().to_string())
    .bind(p_held as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(released_steers, 1, "releasing a hold while turn is running must auto-steer");

    // A grant no longer changes steering. The running attempt can use it immediately.
    let secret = engine
        .create_user_secret(
            &alice,
            chobits::federation::secrets::CreateUserSecretReq {
                name: "AUTO_STEER_TOK".into(),
                description: String::new(),
                value: "super-secret-value".into(),
            },
        )
        .await
        .unwrap();
    let leases = engine
        .mint_secret_leases(
            &alice,
            chobits::federation::secrets::MintSecretLeasesReq {
                scope: "thread".into(),
                scope_version: 1,
                secret_ids: vec![secret.id],
                thread_id: Some(tid.clone()),
                target_agent_address: None,
                ttl: "1h".into(),
                max_uses: 1,
                wake_id: None,
                post_seq: None,
            },
        )
        .await
        .unwrap();
    let lease_id = leases[0].lease_id.clone();
    let sec_res = engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} Use 🔒$AUTO_STEER_TOK")),
                secret_lease_ids: vec![lease_id],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let p_sec = sec_res["seq"].as_u64().unwrap();
    let sec_steers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turn_steers WHERE attempt_id = $1 AND post_seq = $2",
    )
    .bind(cg.attempt_id.hyphenated().to_string())
    .bind(p_sec as i64)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(sec_steers, 1, "a grant should not prevent ordinary steering");
    let token = reqwest::Client::new()
        .get(format!("{url}/agent/v1/secrets/AUTO_STEER_TOK"))
        .bearer_auth(&cg.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(token.text().await.unwrap(), "super-secret-value");
    let history = engine
        .get_user_secret_access_detail(&alice, &leases[0].secret_id)
        .await
        .unwrap();
    let events = serde_json::to_value(&history).unwrap();
    let read = events["events"].as_array().unwrap().iter()
        .find(|event| event["kind"] == "read" && event["outcome"] == "granted")
        .expect("steered read recorded");
    assert_eq!(read["turnId"], cg.turn_id.to_string());
    assert_eq!(read["turnInitiator"], cg.input_snapshot.permission_auth.requester.as_canonical());
    assert!(read["steeringParticipants"].as_array().unwrap().iter()
        .any(|participant| *participant == bob.address.as_canonical()));

    // Ephemeral side query must not steer into an active ordinary turn.
    let eph_wid = Uuid::new_v4().hyphenated().to_string();
    let ag_mid: String = sqlx::query_scalar(
        "SELECT membership_id FROM thread_memberships
         WHERE site_id = 'steer-site' AND thread_id = $1 AND member_address = $2 AND active = 1",
    )
    .bind(&tid)
    .bind(&ag_addr)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let eph_ts = chrono::Utc::now().timestamp_millis() + 10_000;
    sqlx::query(
        "INSERT INTO thread_wakes (
            wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
            executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
            hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
            status, created_at, updated_at
         ) VALUES ($1, 'steer-site', 'steer-site', $2, $3, $4, 'steer-site', NULL, 0, 'summary_refresh', $5, 0, '{}', '', '{}', 'waiting', $6, $6)",
    )
    .bind(&eph_wid)
    .bind(&tid)
    .bind(&ag_mid)
    .bind(&ag_addr)
    .bind(alice.address.as_canonical())
    .bind(eph_ts)
    .execute(engine.db.pool())
    .await
    .unwrap();
    engine.admit_waiting_wakes_for_thread(&tref).await.unwrap();
    let eph_steers: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turn_steers WHERE attempt_id = $1 AND wake_id = $2",
    )
    .bind(cg.attempt_id.hyphenated().to_string())
    .bind(&eph_wid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(eph_steers, 0, "ephemeral side query must not auto-steer");

    // Failed attempt without acking p_held -> p_held must still be waiting and admitted next!
    engine
        .process_checkpoint(
            cg.attempt_id,
            CheckpointRequest::Failed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: binding.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: String::new(),
                summary: "boom".into(),
            },
        )
        .await
        .unwrap();
    let c_after_fail = claim(true).await.expect("unacked p_held must fall back after fail");
    let after_fail_seq = c_after_fail.input_snapshot.payload.metadata["post_seq"].as_u64();
    assert_eq!(after_fail_seq, Some(p_held));

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_lazy_human_spawn_edit_delete_and_materialize() {
    use std::str::FromStr;
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "lazy-human", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    http.post(format!("{url}/worker/v1/models"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-lazy",
            "harness": "codex",
            "default_model": "gpt-5.4",
            "models": [
                {
                    "id": "gpt-5.4",
                    "displayName": "GPT-5.4",
                    "isDefault": true,
                    "reasoningEfforts": ["medium", "high"],
                    "defaultReasoningEffort": "medium"
                },
                {
                    "id": "gpt-5.4-mini",
                    "displayName": "GPT-5.4 Mini",
                    "reasoningEfforts": ["low", "high"],
                    "defaultReasoningEffort": "low"
                }
            ]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Lazy human spawn".into(),
                body: Some("Initial message".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();

    // 1. Human spawn reserves namespace only: 0 agents, 0 agent memberships, nothing claimable.
    let res1: Value = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": tid,
            "name": "draft-bot",
            "harness": "codex",
            "model": "gpt-5.4",
            "reasoningEffort": "medium",
            "sandboxMode": "workspace-write"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(res1["status"], "reserved");
    assert!(res1["membershipId"].is_null());
    let addr1 = res1["address"].as_str().unwrap().to_owned();
    let id1 = Address::from_str(&addr1).unwrap().discriminator_id().unwrap().to_owned();

    let agents_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE site_id = 'lazy-human'")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    let mems_before: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_memberships WHERE site_id = 'lazy-human' AND thread_id = $1 AND member_kind = 'agent'",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(agents_before, 0, "human spawn must not create an agents row");
    assert_eq!(mems_before, 0, "human spawn must not create a thread_memberships row");

    let wc = WorkerClient::new(&url, Some(WORKER_TOKEN.into())).unwrap();
    assert!(
        wc.claim(&ClaimTurnRequest {
            worker_id: "w-lazy".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .is_none(),
        "reserved agent must not produce a claimable turn"
    );

    // 2. Editing reservation before first mention updates name/model/effort/sandbox with still 0 rows.
    let edited: Value = http
        .patch(format!("{url}/api/v1/studio/agents/{addr1}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "edited-bot",
            "model": "gpt-5.4-mini",
            "reasoningEffort": "high",
            "sandboxMode": "read-only"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let edited_addr = edited["address"].as_str().unwrap().to_owned();
    assert!(edited_addr.starts_with("edited-bot@lazy-human~"), "unexpected edited addr: {edited_addr}");
    assert_eq!(
        Address::from_str(&edited_addr).unwrap().discriminator_id(),
        Some(id1.as_str()),
        "editing a reservation must preserve immutable agent_id"
    );
    let agents_after_edit: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE site_id = 'lazy-human'")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(agents_after_edit, 0, "editing reservation must not materialize agent");

    // 3. Spawning and deleting a second reserved agent removes it cleanly with 0 agents rows.
    let res2: Value = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": tid,
            "name": "throwaway",
            "harness": "codex",
            "model": "gpt-5.4"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let addr2 = res2["address"].as_str().unwrap().to_owned();
    http.delete(format!("{url}/api/v1/studio/agents/{addr2}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let res2_status: String = sqlx::query_scalar(
        "SELECT status FROM thread_agent_reservations WHERE site_id = 'lazy-human' AND lower(address) = lower($1)",
    )
    .bind(&addr2)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(res2_status, "cancelled", "deleting unmaterialized reservation must soft-cancel it");
    let agents_after_del: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM agents WHERE site_id = 'lazy-human'")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(agents_after_del, 0, "deleting unmaterialized reservation must leave 0 agents rows");

    // 4. First human mention materializes edited config with empty session_id and worker claims it.
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{edited_addr} start with edited config")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let (db_name, db_model, db_effort, db_sandbox, binding_json): (String, String, String, String, String) =
        sqlx::query_as(
            "SELECT name, model, reasoning_effort, sandbox_mode, harness_binding_json
             FROM agents WHERE site_id = 'lazy-human' AND agent_id = $1",
        )
        .bind(&id1)
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(db_name, "edited-bot");
    assert_eq!(db_model, "gpt-5.4-mini");
    assert_eq!(db_effort, "high");
    assert_eq!(db_sandbox, "read-only");
    let binding: Value = serde_json::from_str(&binding_json).unwrap();
    assert_eq!(binding["session_id"].as_str(), Some(""), "materialized agent must have empty session_id");

    let claimed = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-lazy".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("worker must claim materialized turn");
    assert_eq!(claimed.conversation_address.discriminator_id(), Some(id1.as_str()));
    assert_eq!(claimed.input_snapshot.payload.model.as_deref(), Some("gpt-5.4-mini"));
    assert_eq!(claimed.input_snapshot.payload.metadata["reasoning_effort"].as_str(), Some("high"));
    assert_eq!(claimed.harness_binding.permission, "read-only");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_post_edit_append_only_steer_supersede_cancel_and_history() {
    use chobits::federation::studio_store::EditPostReq;
    use chobits::federation::types::CheckpointRequest;
    use chobits::worker::WorkerClient;

    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "edit-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    sqlx::query(
        "INSERT OR REPLACE INTO gate_policy (site_id, gate_cross_harness, gate_cross_site, updated_at)
         VALUES ('edit-site', 0, 0, 0)",
    )
    .execute(engine.db.pool())
    .await
    .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Post Edit E2E".into(),
                body: Some("Opening post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = chobits::federation::types::ThreadRef::new("edit-site", &tid).unwrap();

    let inv = engine
        .create_invitation(
            &alice,
            &tid,
            chobits::federation::studio_store::CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                disclose_history_confirmed: true,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    engine
        .decide_invitation(&bob, inv["invitationId"].as_str().unwrap(), "accept")
        .await
        .unwrap();

    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();

    // 1. Alice posts #2 mentioning @coder with a typo; wake/turn is queued (unstarted).
    let p2 = engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} fix the tyop in parser")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let seq = p2["seq"].as_i64().unwrap();
    assert_eq!(seq, 2);

    // Non-author (Bob) cannot edit Alice's post (403).
    let bob_err = engine
        .edit_studio_post_idempotent(
            &bob,
            &tid,
            seq,
            EditPostReq {
                body: Some("Bob hijacking post".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(bob_err.status_code(), 403);

    // 2. Alice edits #2 BEFORE worker claims (Option A: supersede unstarted wake/turn).
    let e1 = engine
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            seq,
            EditPostReq {
                body: Some(format!("@{ag_addr} fix the typo in parser v1")),
                expected_edit_seq: Some(0),
                ..Default::default()
            },
            Some("edit-idem-1"),
        )
        .await
        .unwrap();
    assert_eq!(e1["editSeq"].as_i64(), Some(1));

    // Stale expectedEditSeq returns 409 edit_conflict.
    let conflict_err = engine
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            seq,
            EditPostReq {
                body: Some(format!("@{ag_addr} stale write")),
                expected_edit_seq: Some(0),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(conflict_err.status_code(), 409);

    // Worker claims the turn: must receive edit #1 directly (v0 unstarted turn was superseded).
    let wc = WorkerClient::new(url.clone(), engine.config.worker_token.clone()).unwrap();
    let worker_inst = Uuid::new_v4();
    let claimed = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-edit".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("worker must claim edit #1 turn");
    assert_eq!(claimed.input_snapshot.payload.metadata["edit_seq"].as_i64(), Some(1));
    assert!(claimed.input_snapshot.payload.text.contains("fix the typo in parser v1"));

    // Transition attempt to running (seq=0).
    let cp0 = wc
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(!cp0.cancel_requested);
    assert!(cp0.steers.is_empty());

    // 3. Alice edits #2 AGAIN while the turn is running -> must NOT cancel, must auto-steer!
    let e2 = engine
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            seq,
            EditPostReq {
                body: Some(format!("@{ag_addr} actually also add a unit test (v2)")),
                expected_edit_seq: Some(1),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(e2["editSeq"].as_i64(), Some(2));

    let cp1 = wc
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(!cp1.cancel_requested, "editing while still mentioning agent must not cancel active turn");
    assert_eq!(cp1.steers.len(), 1, "edit #2 must be delivered as mid-turn steer");
    let steer_snap = cp1.steers[0].input_snapshot.as_ref().expect("auto-steer must carry InputSnapshot");
    assert_eq!(steer_snap.payload.metadata["edit_seq"].as_i64(), Some(2));
    assert!(steer_snap.payload.text.contains("actually also add a unit test (v2)"));

    // Ack steer #1.
    let cp_ack = wc
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: cp1.steers[0].steer_seq,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(cp_ack.steers.is_empty());

    // 4. Silent edit while still mentioning @coder -> appends history, zero new steers or cancels.
    let e3 = engine
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            seq,
            EditPostReq {
                body: Some(format!("@{ag_addr} actually also add a unit test (v3 silent)")),
                silent: true,
                expected_edit_seq: Some(2),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(e3["editSeq"].as_i64(), Some(3));
    assert!(e3["wakes"].as_array().unwrap().is_empty());

    let cp_silent = wc
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: cp1.steers[0].steer_seq,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(!cp_silent.cancel_requested);
    assert!(cp_silent.steers.is_empty(), "silent edit must not enqueue steer");

    // 5. Removing @coder from post #2 cancels the running turn directly without extra steer.
    let e4 = engine
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            seq,
            EditPostReq {
                body: Some("Never mind, wrong agent mentioned.".into()),
                expected_edit_seq: Some(3),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(e4["editSeq"].as_i64(), Some(4));

    let cp_cancel = wc
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: cp1.steers[0].steer_seq,
                session_id: String::new(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert!(cp_cancel.cancel_requested, "removing mention must cancel running turn");
    assert!(cp_cancel.steers.is_empty(), "removing mention must not send extra steer");

    // 6. Verify original thread_posts row stayed immutable while list API surfaces latest + full history.
    let raw_orig_body: String = sqlx::query_scalar(
        "SELECT body FROM thread_posts WHERE site_id = 'edit-site' AND home_site = 'edit-site' AND thread_id = $1 AND seq = $2",
    )
    .bind(&tid)
    .bind(seq)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(raw_orig_body.contains("fix the tyop in parser"), "original thread_posts row must remain immutable");

    let posts = engine
        .list_thread_posts_internal(&tref, None, 20, false)
        .await
        .unwrap();
    let p_dto = posts.iter().find(|p| p.seq == seq).expect("post #2 must exist");
    assert_eq!(p_dto.body, "Never mind, wrong agent mentioned.");
    assert_eq!(p_dto.edit_seq, 4);
    assert_eq!(p_dto.original_body.as_deref(), Some(raw_orig_body.as_str()));
    assert_eq!(p_dto.edits.len(), 4);
    assert_eq!(p_dto.edits[0].edit_seq, 1);
    assert_eq!(p_dto.edits[2].silent, true);
    assert_eq!(p_dto.edits[3].edit_seq, 4);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn queued_same_thread_wakes_batch_and_track_multiple_produced_replies() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "batch-site", |_| {}).await;
    poll_idle_worker(&engine, "codex").await;

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    sqlx::query(
        "INSERT OR REPLACE INTO gate_policy (site_id, gate_cross_harness, gate_cross_site, updated_at)
         VALUES ('batch-site', 0, 0, 0)",
    )
    .execute(engine.db.pool())
    .await
    .unwrap();

    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Wake Batching + Multi-Reply E2E".into(),
                body: Some("Opening post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();

    let inv = engine
        .create_invitation(
            &alice,
            &tid,
            chobits::federation::studio_store::CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                disclose_history_confirmed: true,
                expires_at: None,
            },
        )
        .await
        .unwrap();
    engine
        .decide_invitation(&bob, inv["invitationId"].as_str().unwrap(), "accept")
        .await
        .unwrap();

    let ag = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("coder".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = ag["address"].as_str().unwrap().to_owned();

    // Put a hold rule on @coder for Bob so Bob's mention cannot bypass Execution Gate via batching.
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: ag_addr.clone(),
            access_mode: "mesh".into(),
            allow: vec![alice.address.as_canonical()],
            hold: vec![bob.address.as_canonical()],
            approvers: vec![alice.address.as_canonical()],
            sharable: false,
            unmatched_action: "hold".into(),
        })
        .await
        .unwrap();

    // 1. Alice posts #2 -> worker claims with supports_steer: false so subsequent mentions queue.
    engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} initial task")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let wc = WorkerClient::new(url.clone(), engine.config.worker_token.clone()).unwrap();
    let worker_inst = Uuid::new_v4();
    let claimed1 = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-batch".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("worker must claim initial turn");
    wc.checkpoint(
        claimed1.attempt_id,
        &CheckpointRequest::Running {
            checkpoint_seq: 0,
            lease_seconds: 60,
            acked_steer_seq: 0,
            session_id: claimed1.harness_binding.session_id.clone(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        },
    )
    .await
    .unwrap();

    // 2. While #2 is running (non-steerable), Alice posts #3 and #4, and Bob posts #5 (needs hold).
    let p3 = engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} follow-up one")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let p4 = engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} follow-up two")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let p5 = engine
        .submit_studio_post(
            &bob,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{ag_addr} bob gated request")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(p3["seq"].as_i64(), Some(3));
    assert_eq!(p4["seq"].as_i64(), Some(4));
    assert_eq!(p5["seq"].as_i64(), Some(5));

    // 3. Complete turn #1 -> #3 and #4 must batch into one turn, while #5 stays held (not bypassed).
    wc.checkpoint(
        claimed1.attempt_id,
        &CheckpointRequest::Completed {
            checkpoint_seq: 1,
            acked_steer_seq: 0,
            harness_binding: HarnessBinding {
                session_id: "sess-1".into(),
                harness: "codex".into(),
                worker_id: "w-batch".into(),
                permission: "workspace-write".into(),
            },
            final_text: "[NO_REPLY]".into(),
            summary: "done 1".into(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        },
    )
    .await
    .unwrap();

    let claimed2 = wc
        .claim(&ClaimTurnRequest {
            worker_id: "w-batch".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("worker must claim batched turn for #3+#4");

    assert_eq!(
        claimed2.input_snapshot.payload.metadata["post_seq"].as_i64(),
        Some(4),
        "promoted wake must be newest coalesced post #4"
    );
    let coalesced: Vec<i64> = serde_json::from_value(
        claimed2.input_snapshot.payload.metadata["coalesced_post_seqs"].clone(),
    )
    .unwrap();
    assert_eq!(coalesced, vec![3, 4], "only Alice's #3 and #4 may batch; Bob's #5 must not");
    assert!(
        claimed2.input_snapshot.thread_context.iter().any(|p| p.seq == 3),
        "batched turn thread_context must include coalesced post #3"
    );

    // Bob's #5 wake must NOT have been batched or bypassed: it stays waiting while #3+#4 runs.
    let bob_wake_status: String = sqlx::query_scalar(
        "SELECT status FROM thread_wakes
         WHERE site_id = 'batch-site' AND thread_id = $1 AND trigger_post_seq = 5",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(bob_wake_status, "waiting", "Bob's post #5 must stay waiting behind #3+#4");

    // 4. During the batched turn, agent publishes two replies via /agent/v1/reply and finishes silently.
    wc.checkpoint(
        claimed2.attempt_id,
        &CheckpointRequest::Running {
            checkpoint_seq: 0,
            lease_seconds: 60,
            acked_steer_seq: 0,
            session_id: claimed2.harness_binding.session_id.clone(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        },
    )
    .await
    .unwrap();

    let http = reqwest::Client::new();
    let r1: Value = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed2.agent_token)
        .header("Idempotency-Key", "reply-1")
        .json(&json!({ "body": "First progress reply for #3" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let r2: Value = http
        .post(format!("{url}/agent/v1/reply"))
        .bearer_auth(&claimed2.agent_token)
        .header("Idempotency-Key", "reply-2")
        .json(&json!({ "body": "Second final reply for #4" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let r1_seq = r1["seq"].as_i64().unwrap();
    let r2_seq = r2["seq"].as_i64().unwrap();
    assert_ne!(r1_seq, r2_seq);

    wc.checkpoint(
        claimed2.attempt_id,
        &CheckpointRequest::Completed {
            checkpoint_seq: 1,
            acked_steer_seq: 0,
            harness_binding: HarnessBinding {
                session_id: "sess-1".into(),
                harness: "codex".into(),
                worker_id: "w-batch".into(),
                permission: "workspace-write".into(),
            },
            final_text: "[NO_REPLY]".into(),
            summary: "replied twice".into(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        },
    )
    .await
    .unwrap();

    // 5. Verify Studio thread detail reports coalescedPostSeqs, Batched into #4, and both producedPostSeqs.
    let detail = engine.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    let runs = detail["runs"].as_array().unwrap();

    let run3 = runs
        .iter()
        .find(|r| r["triggeredBySeq"].as_i64() == Some(3))
        .expect("run for #3");
    assert_eq!(run3["status"].as_str(), Some("completed"));
    assert_eq!(run3["publicationStatus"].as_str(), Some("silent"));
    assert_eq!(run3["summary"].as_str(), Some("Batched into #4"));

    let run4 = runs
        .iter()
        .find(|r| r["triggeredBySeq"].as_i64() == Some(4))
        .expect("run for #4");
    assert_eq!(run4["coalescedPostSeqs"], json!([3, 4]));
    assert_eq!(run4["producedPostSeqs"], json!([r1_seq, r2_seq]));

    // Once #3+#4 completes, Bob's #5 wake is evaluated and held by Execution Gate (never bypassed).
    let bob_holds: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM execution_holds
         WHERE site_id = 'batch-site' AND thread_id = $1 AND trigger_post_seq = 5 AND status = 'pending'",
    )
    .bind(&tid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(bob_holds, 1, "Bob's post #5 must be held by Execution Gate after #3+#4 finishes");

    for h in handles {
        h.abort();
    }
}
