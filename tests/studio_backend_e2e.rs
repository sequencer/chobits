//! Comprehensive v2 Studio backend E2E tests covering `docs/server-spec.md` §7 & §9.3:
//! - Projects, Wikis, member eviction cascade, unassigned Thread privacy, closed Thread guard,
//!   local-only ThreadParticipant / summary_agent enforcement, and personal sidebar RBAC.
//! - `openat2` workspace containment, non-executing `git/status` (symlink `.git` rejection),
//!   and `chobits-file://` ingestion on Studio posts + completed `/checkpoint`.
//! - Admission-time `select_and_consume_thread_context` (`<= 50` posts / `<= 64 KiB` cap),
//!   lazy unseen context holds (`unapproved_ancestor_holds` batch release), gate-filtered
//!   `agent_token` Thread `GET`, `ParticipantEvicted` cancellation, `[NO_REPLY]` opt-out,
//!   and `max_agent_hop_depth` autonomous cycle termination.
//! - Live Studio SSE (`/fed/v1/studio/events` `hello`, `run_updated`, `run_frames`, and
//!   per-subscriber `"read"` filter) + fenced `/fed/v1/mcp/{attempt_id}` `chobits_thread_context`.

use ed25519_dalek::{Signer, SigningKey};
use chobits::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use chobits::federation::peering::AgentAccessDecision;
use chobits::federation::types::{
    Address, AgentPolicyRule, CheckpointRequest, ClaimTurnRequest, ClaimedTurn, CorrespondentKind,
    FedError, HarnessBinding, HoldHashBinding, WorkerStatusEvent,
};
use chobits::federation::worker_api::TurnFramesResponse;
use chobits::federation::{FederationEngine, SiteConfig};
use chobits::spiffe::SpiffeSvidSource;
use chobits::worker::{WorkerClient, build_turn_prompt};
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use uuid::Uuid;

fn der_len(len: usize) -> Vec<u8> {
    if len < 0x80 {
        vec![len as u8]
    } else if len <= 0xff {
        vec![0x81, len as u8]
    } else {
        vec![0x82, (len >> 8) as u8, (len & 0xff) as u8]
    }
}

fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    out.extend_from_slice(&der_len(body.len()));
    out.extend_from_slice(body);
    out
}

fn der_seq(items: &[&[u8]]) -> Vec<u8> {
    let mut body = Vec::new();
    for it in items {
        body.extend_from_slice(it);
    }
    der_tlv(0x30, &body)
}

fn rdn_cn(cn: &str) -> Vec<u8> {
    let oid_cn = der_tlv(0x06, &[0x55, 0x04, 0x03]);
    let val = der_tlv(0x0c, cn.as_bytes());
    let atv = der_seq(&[&oid_cn, &val]);
    let set = der_tlv(0x31, &atv);
    der_seq(&[&set])
}

fn write_test_spiffe_pem(dir: &Path, site_id: &str, serial: u8) -> Arc<SpiffeSvidSource> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let ca_key = SigningKey::from_bytes(&[11u8; 32]);
    let mut leaf_seed = [21u8; 32];
    leaf_seed[0] = serial;
    let leaf_key = SigningKey::from_bytes(&leaf_seed);
    let spiffe_uri = format!("spiffe://chobits.test/site/{site_id}");

    let alg_ed25519 = der_seq(&[&der_tlv(0x06, &[0x2b, 0x65, 0x70])]);
    let ca_name = rdn_cn("chobits-e2e-ca");
    let validity = der_seq(&[
        &der_tlv(0x17, b"250101000000Z"),
        &der_tlv(0x17, b"350101000000Z"),
    ]);

    let mut ca_spki_bits = vec![0u8];
    ca_spki_bits.extend_from_slice(ca_key.verifying_key().as_bytes());
    let ca_spki = der_seq(&[&alg_ed25519, &der_tlv(0x03, &ca_spki_bits)]);
    let bc_ext = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x13]),
        &der_tlv(0x01, &[0xff]),
        &der_tlv(0x04, &der_seq(&[&der_tlv(0x01, &[0xff])])),
    ]);
    let ku_ext = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x0f]),
        &der_tlv(0x01, &[0xff]),
        &der_tlv(0x04, &der_tlv(0x03, &[0x02, 0x04])),
    ]);
    let ca_exts = der_tlv(0xa3, &der_seq(&[&bc_ext, &ku_ext]));
    let ca_tbs = der_seq(&[
        &der_tlv(0xa0, &der_tlv(0x02, &[0x02])),
        &der_tlv(0x02, &[0x01]),
        &alg_ed25519,
        &ca_name,
        &validity,
        &ca_name,
        &ca_spki,
        &ca_exts,
    ]);
    let ca_sig = ca_key.sign(&ca_tbs);
    let mut ca_sig_bits = vec![0u8];
    ca_sig_bits.extend_from_slice(&ca_sig.to_bytes());
    let ca_der = der_seq(&[&ca_tbs, &alg_ed25519, &der_tlv(0x03, &ca_sig_bits)]);

    let mut leaf_spki_bits = vec![0u8];
    leaf_spki_bits.extend_from_slice(leaf_key.verifying_key().as_bytes());
    let leaf_spki = der_seq(&[&alg_ed25519, &der_tlv(0x03, &leaf_spki_bits)]);
    let san_ext = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x11]),
        &der_tlv(0x04, &der_seq(&[&der_tlv(0x86, spiffe_uri.as_bytes())])),
    ]);
    let eku_ext = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x25]),
        &der_tlv(
            0x04,
            &der_seq(&[
                &der_tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]),
                &der_tlv(0x06, &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02]),
            ]),
        ),
    ]);
    let leaf_bc = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x13]),
        &der_tlv(0x01, &[0xff]),
        &der_tlv(0x04, &der_seq(&[])),
    ]);
    let leaf_ku = der_seq(&[
        &der_tlv(0x06, &[0x55, 0x1d, 0x0f]),
        &der_tlv(0x01, &[0xff]),
        &der_tlv(0x04, &der_tlv(0x03, &[0x07, 0x80])),
    ]);
    let leaf_exts = der_tlv(0xa3, &der_seq(&[&leaf_bc, &leaf_ku, &eku_ext, &san_ext]));
    let leaf_tbs = der_seq(&[
        &der_tlv(0xa0, &der_tlv(0x02, &[0x02])),
        &der_tlv(0x02, &[serial]),
        &alg_ed25519,
        &ca_name,
        &validity,
        &rdn_cn("svid"),
        &leaf_spki,
        &leaf_exts,
    ]);
    let leaf_sig = ca_key.sign(&leaf_tbs);
    let mut leaf_sig_bits = vec![0u8];
    leaf_sig_bits.extend_from_slice(&leaf_sig.to_bytes());
    let leaf_der = der_seq(&[&leaf_tbs, &alg_ed25519, &der_tlv(0x03, &leaf_sig_bits)]);

    let mut pkcs8 = vec![
        0x30, 0x2e, 0x02, 0x01, 0x00, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x04, 0x22, 0x04,
        0x20,
    ];
    pkcs8.extend_from_slice(&leaf_key.to_bytes());

    let pem_encode = |label: &str, der: &[u8]| {
        let b64 = STANDARD.encode(der);
        format!("-----BEGIN {label}-----\n{b64}\n-----END {label}-----\n")
    };
    let prefix = format!("{site_id}-{serial}");
    let cert_path = dir.join(format!("{prefix}-cert.pem"));
    let key_path = dir.join(format!("{prefix}-key.pem"));
    let ca_path = dir.join(format!("{prefix}-ca.pem"));
    fs::write(&cert_path, pem_encode("CERTIFICATE", &leaf_der)).unwrap();
    fs::write(&key_path, pem_encode("PRIVATE KEY", &pkcs8)).unwrap();
    fs::write(&ca_path, pem_encode("CERTIFICATE", &ca_der)).unwrap();
    SpiffeSvidSource::from_pem_files(&cert_path, &key_path, &ca_path).unwrap()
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
        .worker_token(Some("worker-secret".into()))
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

async fn spawn_fed_site(
    dir: &Path,
    site_id: &str,
    serial: u8,
    mutate: impl FnOnce(&mut SiteConfig),
) -> (FederationEngine, String, Vec<tokio::task::JoinHandle<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let state_dir = dir.join(format!("{site_id}-fed-state"));
    let svid = write_test_spiffe_pem(dir, site_id, serial);
    let mut cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(endpoint.clone())
        .database_url(dir.join(format!("{site_id}.db")).to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .spiffe_svid(Some(svid))
        .spiffe_trust_domains(vec!["chobits.test".into()])
        .worker_token(Some("worker-secret".into()))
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

// ============================================================================
// Test 1: Projects, Wikis, Member Eviction, Unassigned Privacy & Closed Threads
// ============================================================================

#[tokio::test]
async fn e2e_studio_projects_wikis_rbac_unassigned_threads_and_closed_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "studio-a", 1, |_cfg| {}).await;
    let http = reqwest::Client::new();

    async fn map_user(http: &reqwest::Client, url: &str, issuer: &str, subject: &str, name: &str) -> Address {
        let v: Value = http
            .post(format!("{url}/fed/v1/users/map"))
                .header("x-auth-issuer", issuer)
            .header("x-auth-subject", subject)
            .json(&json!({ "local_name": name, "display_name": name }))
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

    let _admin = map_user(&http, &url, "idp", "sub-admin", "admin").await;
    engine
        .grant_console_admin(&_admin.as_canonical())
        .await
        .unwrap();
    let alice = map_user(&http, &url, "idp", "sub-alice", "alice").await;
    let bob = map_user(&http, &url, "idp", "sub-bob", "bob").await;

    // 1. Alice creates a project with custom icon/color, Bob as `read` member + creates a Wiki page.
    let proj_resp: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Chip Core",
            "description": "RISC-V verification",
            "icon": "cpu",
            "color": "blue",
            "initialMembers": [{ "address": bob.as_canonical(), "permission": "read" }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(proj_resp["project"]["icon"].as_str(), Some("cpu"));
    assert_eq!(proj_resp["project"]["color"].as_str(), Some("blue"));
    let proj_id = proj_resp["project"]["id"].as_str().unwrap().to_owned();

    let updated_proj: Value = http
        .patch(format!("{url}/fed/v1/projects/{proj_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "icon": "flame",
            "color": null
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(updated_proj["icon"].as_str(), Some("flame"));
    assert!(updated_proj.get("color").is_none() || updated_proj["color"].is_null());

    // One-time draft buffer: saving twice keeps strictly 1 draft, deleting clears permanently.
    http.post(format!("{url}/fed/v1/me/thread-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Draft 1",
            "prompt": "First buffered prompt",
            "projectId": proj_id,
            "summaryAgent": null
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let second_draft: Value = http
        .post(format!("{url}/fed/v1/me/thread-drafts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Draft 2",
            "prompt": "Replaced buffered prompt",
            "projectId": null,
            "summaryAgent": null
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let boot_with_draft: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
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
    let drafts_arr = boot_with_draft["userThreadDrafts"].as_array().unwrap();
    assert_eq!(drafts_arr.len(), 1);
    assert_eq!(drafts_arr[0]["prompt"].as_str(), Some("Replaced buffered prompt"));

    let second_draft_id = second_draft["id"].as_str().unwrap();
    http.delete(format!("{url}/fed/v1/me/thread-drafts/{second_draft_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let boot_after_abandon: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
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
    assert_eq!(boot_after_abandon["userThreadDrafts"].as_array().unwrap().len(), 0);

    // Another human Charlie (not in project) CANNOT see Alice's project wikis!
    let _charlie = map_user(&http, &url, "idp", "sub-charlie", "charlie").await;
    http.put(format!("{url}/fed/v1/projects/{proj_id}/wiki/arch"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "group": "Design", "title": "Architecture", "body": "# Arch" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let bob_wikis: Value = http
        .get(format!("{url}/fed/v1/wikis"))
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
    assert_eq!(bob_wikis.as_object().unwrap().len(), 1);
    let charlie_wikis: Value = http
        .get(format!("{url}/fed/v1/wikis"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-charlie")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(charlie_wikis.as_object().unwrap().is_empty());

    // 2. Bob (`read` role) CANNOT post to a project thread (403); Alice can!
    let th_proj: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Project thread",
            "prompt": "Initial post",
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
    let th_proj_id = th_proj["thread"]["id"].as_str().unwrap().to_owned();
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

    // 3. Removing Bob from Project evicts him from project ThreadParticipants & directory assignments!
    http.delete(format!(
        "{url}/fed/v1/projects/{proj_id}/members/{}",
        bob.as_canonical()
    ))
    .header("x-auth-issuer", "idp")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert_eq!(
        http.get(format!("{url}/fed/v1/threads/{th_proj_id}"))
                .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );

    // 4. Unassigned Thread (`project_id: null`) is private to creator/participants/site_admin!
    let th_priv: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Secret DM thread",
            "prompt": "Private"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let th_priv_id = th_priv["thread"]["id"].as_str().unwrap().to_owned();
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
    // site_admin override can inspect it!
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

    // 5. Cross-site ThreadParticipant / summary_agent rejected with 400 Bad Request!
    let remote_agent = "scout@other-site~11111111-1111-4111-8111-111111111111";
    assert_eq!(
        http.put(format!("{url}/fed/v1/threads/{th_priv_id}/summary-agent"))
                .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({ "summaryAgent": remote_agent }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );
    assert_eq!(
        http.put(format!(
            "{url}/fed/v1/threads/{th_priv_id}/participants/{remote_agent}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "subscribed": true }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    // 6. Closed thread rejects new posts (409).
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
    let _ = engine;
    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 2: Workspace `openat2`, Non-Executing Git Status & `chobits-file://` Posts
// ============================================================================

#[tokio::test]
async fn e2e_studio_workspace_openat2_non_executing_git_and_chobits_file_posts() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "laptop", |_| {}).await;
    let _owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&_owner.address.as_canonical())
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "title": "Workspace FS", "prompt": "Start" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    // Write valid workspace file via HTTP and reject traversal & `.git` paths (400).
    http.put(format!("{url}/fed/v1/threads/{thread_id}/files/src%2Flib.rs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({ "content": "pub fn answer() -> u32 { 42 }\n" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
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

    // Real git repo vs symlinked `.git` dir -> non-executing git/status rejects symlink `.git`!
    let ws_root = engine.config.effective_workspaces_dir().join(&thread_id);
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
            .json(&json!({ "title": "Symlink git", "prompt": "Start" }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let sym_id = th_sym["thread"]["id"].as_str().unwrap().to_owned();
        let sym_ws = engine.config.effective_workspaces_dir().join(&sym_id);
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

    // `chobits-file://` on Studio post: rewrites valid workspace file, skips code spans/blocks, preserves Idempotency-Key!
    let post_body = json!({
        "body": "Check chobits-file://src/lib.rs and skip `chobits-file://src/lib.rs` in code"
    });
    let p1: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header("Idempotency-Key", "post-file-1")
        .json(&post_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let p1_post = p1["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .last()
        .unwrap();
    assert!(
        p1_post["body"]
            .as_str()
            .unwrap()
            .contains("chobits-blob://sha256/")
    );
    assert!(
        p1_post["body"]
            .as_str()
            .unwrap()
            .contains("`chobits-file://src/lib.rs`")
    );
    assert_eq!(p1_post["attachments"].as_array().unwrap().len(), 1);

    // Same Idempotency-Key + raw body replays cleanly even after chobits-file:// rewriting!
    let p1_replay: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .header("Idempotency-Key", "post-file-1")
        .json(&post_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let p1_replay_post = p1_replay["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .last()
        .unwrap();
    assert_eq!(p1_replay_post["seq"], p1_post["seq"]);

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 3: Thread Context Cap, Lazy Context Holds, Gate-Filtered Agent Read,
//         ParticipantEvicted & max_agent_hop_depth
// ============================================================================

#[tokio::test]
async fn e2e_studio_thread_context_cap_lazy_holds_participant_eviction_and_hop_depth() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "ctx-site", 2, |cfg| {
        cfg.max_agent_hop_depth = 2;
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
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    // Agent with allow=[alice], hold=[bob_hold].
    let agent_dto = engine
        .spawn_studio_agent(
            &admin,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("helper".into()),
                display_name: Some("Helper".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "helper@ctx-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![bob_hold.address.as_canonical()],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let helper_addr: Address = agent_dto.address.parse().unwrap();

    // Create a shared project for Alice & Bob.
    let proj_resp: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Context Proj",
            "initialMembers": [{ "address": bob_hold.address.as_canonical(), "permission": "talk" }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let proj_id = proj_resp["project"]["id"].as_str().unwrap().to_owned();

    // Thread starts with Alice mentioning @helper (and completes Turn 1 so helper is enrolled at head).
    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Context & Lazy Hold",
            "prompt": format!("@{} start", helper_addr.as_canonical()),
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
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();
    let initial_run = th["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["type"] == "run")
        .expect("initial queued run");
    assert_eq!(initial_run["deliveryStage"], "queued");
    assert!(
        initial_run.get("streamPreview").is_none() || initial_run["streamPreview"].is_null(),
        "non-held queued run must omit stale streamPreview: {initial_run}"
    );

    let worker_client = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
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
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "s-ctx-1".into(),
                    harness: "codex".into(),
                    worker_id: "w".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "[NO_REPLY]".into(),
                summary: "[NO_REPLY]".into(),
            },
        )
        .await
        .unwrap();

    // [NO_REPLY] opt-out produces ZERO ThreadPosts!
    let th_no_reply: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    let post_count = th_no_reply["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .count();
    assert_eq!(post_count, 1);

    // 1. Bob (Hold-tier!) posts an unseen non-mentioning post, then Alice posts 55 unseen posts, then @helper wake!
    //    Wait: Bob's post triggers a lazy unseen context hold when Alice's @helper wake is processed / held!
    let bob_post: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "body": "Bob unapproved context note" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_seq = bob_post["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .last()
        .unwrap()["seq"]
        .as_i64()
        .unwrap();

    // Alice posts 55 unseen non-mentioning posts (> 50 cap).
    for i in 0..55 {
        http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
                .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({ "body": format!("Delta note {i}") }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    // Now Alice mentions @helper replying to Bob's post (in_reply_to = bob_seq), or even directly!
    // Let's make Bob hold an explicit wake OR rely on lazy context hold:
    // First, Bob sends `@helper` (which enters `held` with a real hold), THEN Alice replies to Bob's post with `@helper`!
    let bob_wake: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "body": format!("@{} from bob (held)", helper_addr.as_canonical()) }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bob_wake_seq = bob_wake["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .last()
        .unwrap()["seq"]
        .as_i64()
        .unwrap();
    let alice_wake: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "body": format!("@{} reply to bob", helper_addr.as_canonical()),
            "inReplyTo": bob_wake_seq
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let _ = (bob_seq, alice_wake);

    // Admin inspects pending holds -> finds the held reply & lazy context hold for Bob's unseen post!
    let pending_holds = engine.list_holds(&admin, Some("pending")).await.unwrap();
    assert!(pending_holds.len() >= 1);
    let reply_hold = pending_holds
        .iter()
        .max_by_key(|h| h.thread_post_seq.unwrap_or(0))
        .unwrap();

    // Release reply_hold -> if lazy context hold for `bob_seq` exists, returns 409 `unapproved_ancestor_holds` -> confirm batch!
    let res_try = engine
        .decide_hold(
            &admin,
            reply_hold.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: reply_hold.revision,
                content_hash: reply_hold.content_hash.clone(),
                recipients_hash: reply_hold.recipients_hash.clone(),
                attachments_hash: reply_hold.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await;
    if let Err(FedError::Conflict {
        details: Some(d), ..
    }) = res_try
    {
        assert_eq!(d["code"], "unapproved_ancestor_holds");
        let bindings: Vec<HoldHashBinding> = d["ancestor_holds"]
            .as_array()
            .unwrap()
            .iter()
            .map(|ah| HoldHashBinding {
                hold_id: ah["hold_id"].as_str().unwrap().parse().unwrap(),
                revision: ah["revision"].as_u64().unwrap(),
                content_hash: ah["content_hash"].as_str().unwrap().to_owned(),
                recipients_hash: ah["recipients_hash"].as_str().unwrap().to_owned(),
                attachments_hash: ah["attachments_hash"].as_str().unwrap().to_owned(),
            })
            .collect();
        engine
            .decide_hold(
                &admin,
                reply_hold.id,
                HoldDecisionRequest {
                    action: HoldDecisionAction::Release,
                    revision: reply_hold.revision,
                    content_hash: reply_hold.content_hash.clone(),
                    recipients_hash: reply_hold.recipients_hash.clone(),
                    attachments_hash: reply_hold.attachments_hash.clone(),
                    grant_policy: None,
                    confirm_ancestor_approval: true,
                    confirmed_ancestor_holds: bindings,
                    confirm_rejected_ancestors: false,
                },
            )
            .await
            .unwrap();
    } else {
        res_try.unwrap();
    }

    // Also release any remaining bob hold so helper claims cleanly, and verify 50-post thread_context cap!
    for h in engine.list_holds(&admin, Some("pending")).await.unwrap() {
        let _ = engine
            .decide_hold(
                &admin,
                h.id,
                HoldDecisionRequest {
                    action: HoldDecisionAction::Reject,
                    revision: h.revision,
                    content_hash: h.content_hash,
                    recipients_hash: h.recipients_hash,
                    attachments_hash: h.attachments_hash,
                    grant_policy: None,
                    confirm_ancestor_approval: false,
                    confirmed_ancestor_holds: vec![],
                    confirm_rejected_ancestors: false,
                },
            )
            .await;
    }

    // Claim next turn for helper -> verify thread_context capped at 50 and omitted_thread_context_count >= 5!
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

    // Gate-filtered agent Thread read via agent_token: a fresh unapproved Hold-tier post by Bob MUST be filtered out!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "body": "Bob unapproved post after batch" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let agent_th: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
        .bearer_auth(&c2.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        !agent_th["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|it| it["body"] == "Bob unapproved post after batch"),
        "unapproved Hold-tier post must be filtered from agent Thread GET"
    );

    // Complete c2, then test ParticipantEvicted cancellation + max_agent_hop_depth = 2!
    worker_client
        .checkpoint(
            c2.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "s-ctx-1".into(),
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
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "s-ctx-1".into(),
                    harness: "codex".into(),
                    worker_id: "w".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Acknowledged context.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    // Test max_agent_hop_depth = 2 with two 'auto' agents:
    let a1 = engine
        .spawn_studio_agent(
            &admin,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("hop-a".into()),
                display_name: Some("Hop A".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "hop-a@ctx-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@ctx-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap()
        .address;
    let a2 = engine
        .spawn_studio_agent(
            &admin,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("hop-b".into()),
                display_name: Some("Hop B".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "hop-b@ctx-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@ctx-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap()
        .address;

    let th_hop: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Hop depth",
            "prompt": format!("@{} start chain with @{}", a1, a2),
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
    let th_hop_id = th_hop["thread"]["id"].as_str().unwrap().to_owned();
    // Set both to trigger_policy = 'auto'.
    for addr in [&a1, &a2] {
        http.put(format!(
            "{url}/fed/v1/threads/{th_hop_id}/participants/{addr}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "subscribed": true, "triggerPolicy": "auto" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    }

    // Drain initial queued turns & let them ping-pong until max_agent_hop_depth = 2 pauses chaining!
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
        worker_client
            .checkpoint(
                c.attempt_id,
                &CheckpointRequest::Running {
                    checkpoint_seq: 0,
                    lease_seconds: 30,
                    acked_steer_seq: 0,
                    session_id: c.harness_binding.session_id.clone(),
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                },
            )
            .await
            .unwrap();
        worker_client
            .checkpoint(
                c.attempt_id,
                &CheckpointRequest::Completed {
                    checkpoint_seq: 1,
                    acked_steer_seq: 0,
                    harness_binding: HarnessBinding {
                        session_id: sid,
                        harness: "codex".into(),
                        worker_id: "w".into(),
                        permission: "workspace-write".into(),
                    },
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                    final_text: format!("Hop turn #{executed} reply"),
                    summary: "Hop".into(),
                },
            )
            .await
            .unwrap();
    }
    assert!(executed <= 6, "hop ceiling must stop infinite auto chaining (executed {executed})");

    let th_hop_after: Value = http
        .get(format!("{url}/fed/v1/threads/{th_hop_id}"))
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
        th_hop_after["items"].as_array().unwrap().iter().any(|it| {
            it["type"] == "event"
                && it["action"]
                    .as_str()
                    .is_some_and(|t| t.contains("Paused autonomous agent chaining after 2 consecutive agent hops"))
        }),
        "must record hop-budget pause ThreadEvent"
    );

    // ParticipantEvicted: queue a turn for helper, remove helper participant, claim -> cancelled cleanly!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{} before eviction", helper_addr.as_canonical()) }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    http.delete(format!(
        "{url}/fed/v1/threads/{thread_id}/participants/{}",
        helper_addr.as_canonical()
    ))
    .header("x-auth-issuer", "idp")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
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

    let _ = AgentAccessDecision::Allow { sponsor: None };
    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 4: Studio SSE (`hello`, `run_updated`, `run_frames`, RBAC filter) & MCP
// ============================================================================

#[tokio::test]
async fn e2e_studio_sse_hello_run_frames_rbac_filter_and_mcp_context() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "sse-site", 3, |_cfg| {}).await;
    let http = reqwest::Client::new();

    let admin = engine
        .ensure_human_user("idp", "sub-admin", "admin", "Admin")
        .await
        .unwrap();
    engine
        .grant_console_admin(&admin.address.as_canonical())
        .await
        .unwrap();
    let _alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    let worker_addr = Address::new("codex", "sse-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let agent = engine
        .spawn_studio_agent(
            &admin,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("planner".into()),
                display_name: Some("Planner".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "planner@sse-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@sse-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();

    // Open SSE stream as Bob (non-admin, NOT in Alice's private thread!).
    let mut sse_bob = http
        .get(format!("{url}/fed/v1/studio/events"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // First SSE chunk MUST be `event: hello` with bootId & currentSeq!
    let hello_chunk = tokio::time::timeout(Duration::from_secs(3), sse_bob.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let hello_str = String::from_utf8_lossy(&hello_chunk);
    assert!(hello_str.contains("event: hello"), "{hello_str}");
    assert!(hello_str.contains("bootId"), "{hello_str}");
    assert!(hello_str.contains("currentSeq"), "{hello_str}");

    // Also open SSE stream as Alice!
    let mut sse_alice = http
        .get(format!("{url}/fed/v1/studio/events"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(3), sse_alice.chunk())
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    // Alice creates an unassigned private Thread mentioning @planner.
    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Private SSE thread",
            "prompt": format!("@{} check context", agent.address)
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();
    let initial_run = th["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["type"] == "run")
        .expect("initial queued run");
    assert_eq!(initial_run["deliveryStage"], "queued");
    assert!(
        initial_run.get("streamPreview").is_none() || initial_run["streamPreview"].is_null(),
        "non-held queued run must omit stale streamPreview: {initial_run}"
    );

    // Claim & send checkpoint with raw_frames -> emits `run_frames` SSE to Alice (NOT Bob)!
    let worker_client = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let claimed: ClaimedTurn = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-1".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();

    // Verify `build_turn_prompt` includes `<context>` & `chobits-agent` CLI hint (never `chobits-thread://` or raw `agent_token`),
    // legacy unauthenticated `/fed/v1/mcp/{attempt_id}` is unmounted (404), and `claimed.agent_token` reads the Thread.
    let prompt = build_turn_prompt(&url, &claimed);
    let expected_wake_link = format!("chobits-thread://sse-site/{thread_id}#post-1");
    assert!(prompt.contains("<context>"), "{prompt}");
    assert!(
        prompt.contains("CLI: chobits-agent (thread, post, send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"),
        "{prompt}"
    );
    assert!(!prompt.contains(&claimed.agent_token), "{prompt}");
    assert!(!prompt.contains("chobits-thread://"), "{prompt}");
    let mcp_status = http
        .post(format!("{url}/fed/v1/mcp/{}", claimed.attempt_id))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "chobits_thread_context",
                "arguments": { "link": expected_wake_link }
            }
        }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(mcp_status, reqwest::StatusCode::NOT_FOUND);

    let agent_thread_ctx: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent_thread_ctx["id"], thread_id);

    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "".into(),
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
            &CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-sse-1".into(),
                raw_frames: vec![r#"{"delta":"hello"}"#.into()],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    // Alice MUST receive `event: run_frames` matching `GET /turns/{id}/frames`!
    let mut alice_events = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !alice_events.contains("event: run_frames") && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_alice.chunk()).await
        {
            alice_events.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        alice_events.contains("event: run_frames"),
        "Alice must see run_frames SSE: {alice_events}"
    );
    assert!(alice_events.contains("firstFrameSeq"), "{alice_events}");

    // Bob may receive ephemeral `presence_updated` when Alice connects,
    // but MUST NOT receive any event for Alice's private thread!
    let mut bob_events = String::new();
    let bob_deadline = tokio::time::Instant::now() + Duration::from_millis(250);
    while tokio::time::Instant::now() < bob_deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(50), sse_bob.chunk()).await
        {
            bob_events.push_str(&String::from_utf8_lossy(&chunk));
        } else {
            break;
        }
    }
    assert!(
        !bob_events.contains(&thread_id)
            && !bob_events.contains("run_frames")
            && !bob_events.contains("thread_created")
            && !bob_events.contains("run_updated")
            && !bob_events.contains("post_created"),
        "Bob must NOT receive events from Alice's private thread: {bob_events}"
    );

    let frames: TurnFramesResponse = http
        .get(format!("{url}/fed/v1/turns/{}/frames", claimed.turn_id))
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
    assert_eq!(frames.last_frame_seq, 1);
    assert_eq!(frames.frames[0].frame_seq, 1);
    assert_eq!(frames.frames[0].raw_json, r#"{"delta":"hello"}"#);
    assert!(frames.frames[0].created_at.is_some());

    let hydrated_after: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    let live_run = hydrated_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["type"] == "run")
        .expect("hydrated run");
    assert_eq!(
        live_run["attemptId"],
        claimed.attempt_id.hyphenated().to_string()
    );
    assert_eq!(live_run["deliveryStage"], "running");
    assert_eq!(live_run["turnStatus"], "running");
    assert_eq!(live_run["workerId"], "w-1");
    assert_eq!(live_run["harness"], "codex");
    assert_eq!(live_run["sessionId"], "sid-sse-1");
    assert_eq!(live_run["lastCheckpointSeq"], 1);
    assert_eq!(live_run["lastFrameSeq"], 1);
    assert!(live_run["claimedAt"].is_string());
    assert!(live_run["leaseExpiresAt"].is_string());

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_studio_sse_replay_cursor_filter_reboot_and_lag() {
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
    assert_eq!(value["currentSeq"], seq);
    let subscribe = |last_id: Option<String>| {
        let mut req = get(&format!("/fed/v1/studio/events?after={boot}:{seq}"));
        if let Some(last_id) = last_id {
            req = req.header("last-event-id", last_id);
        }
        router.clone().oneshot(req.body(Body::empty()).unwrap())
    };
    let publish =
        |payload: &str| engine.publish_studio_event("run_updated", None, None, &json!(payload));

    // Events emitted before the first subscriber still replay with today's ACL.
    publish("first");
    engine.publish_studio_event("run_frames", Some("private"), None, &json!("hidden"));
    publish("second");
    let mut stream = subscribe(None)
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    let hello = next_event(&mut stream).await;
    assert!(hello.contains("\"resume\":\"replayed\""));
    assert!(hello.contains(&format!("id: {boot}:{seq}\n")));
    let first = next_event(&mut stream).await;
    assert!(first.contains("first"));
    drop(stream);

    // A reconnect during replay uses Last-Event-ID in preference to the bootstrap URL.
    let mut stream = subscribe(Some(format!("{boot}:{}", seq + 1)))
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert!(
        next_event(&mut stream)
            .await
            .contains(&format!("id: {boot}:{}\n", seq + 1))
    );
    publish("live");
    assert!(next_event(&mut stream).await.contains("second"));
    assert!(next_event(&mut stream).await.contains("live"));
    drop(stream);

    let mut stream = subscribe(Some(format!("{}:0", Uuid::new_v4())))
        .await
        .unwrap()
        .into_body()
        .into_data_stream();
    assert!(
        next_event(&mut stream)
            .await
            .contains("\"resume\":\"resync\"")
    );
    let resync = next_event(&mut stream).await;
    assert!(resync.contains("event: resync_required"));
    assert!(resync.contains("boot_changed"));

    // Current-thread Tokio: fill the broadcast channel without yielding to the receiver.
    for _ in 0..300 {
        publish("discarded");
    }
    let lagged = next_event(&mut stream).await;
    assert!(lagged.contains("event: resync_required"));
    assert!(lagged.contains("lagged"));
    assert!(lagged.contains(&format!(
        "id: {boot}:{}\n",
        engine.current_studio_event_seq()
    )));
    publish("recovered");
    assert!(next_event(&mut stream).await.contains("recovered"));
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_studio_name_at_site_mention_wakes_agent_and_ignores_emails() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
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
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let agent = engine
        .spawn_studio_agent(
            &owner,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("agy-delta-302".into()),
                display_name: Some("Delta".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();

    // 1. Plain email / bare address without leading `@` must NOT match or wake.
    let no_wake_th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "title": "Email only",
            "prompt": "Contact user@example.com or agy-delta-302@local without leading @"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let no_wake_items = no_wake_th["thread"]["items"].as_array().unwrap();
    assert!(
        no_wake_items[0]["mentions"].as_array().unwrap().is_empty(),
        "email / bare address must not produce mentions: {no_wake_items:?}"
    );
    assert!(
        !no_wake_items.iter().any(|it| it["type"] == "run"),
        "email / bare address must not queue runs: {no_wake_items:?}"
    );

    // 2. `@<name>@<site>` (without `~<id>`) resolves to the canonical address and queues a turn.
    let wake_th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "title": "Name at site mention",
            "prompt": "Please review @agy-delta-302@local"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let wake_items = wake_th["thread"]["items"].as_array().unwrap();
    assert_eq!(
        wake_items[0]["mentions"],
        json!([agent.address]),
        "@name@site must resolve to canonical address"
    );
    let queued_run = wake_items
        .iter()
        .find(|it| it["type"] == "run")
        .expect("@name@site must queue an agent run");
    assert_eq!(queued_run["agent"], agent.address);
    assert_eq!(queued_run["deliveryStage"], "queued");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_studio_worker_status_events_stream_and_settle() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
    let http = reqwest::Client::new();
    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();

    let worker_addr = Address::new("agy", "local").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Agy worker",
            json!({ "harness": "agy", "permission": "full-access" }),
            false,
            false,
        )
        .await
        .unwrap();
    let agent = engine
        .spawn_studio_agent(
            &owner,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("agy-status".into()),
                display_name: Some("Agy Status".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("full-access".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();

    let mut sse = http
        .get(format!("{url}/fed/v1/studio/events"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    assert_eq!(
        sse.headers()
            .get("x-accel-buffering")
            .and_then(|v| v.to_str().ok()),
        Some("no")
    );
    assert_eq!(
        sse.headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache")
    );

    let th_res: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-owner")
        .json(&json!({
            "title": "Status ABI test",
            "prompt": format!("@{} run status check", agent.address)
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th_res["thread"]["id"].as_str().unwrap().to_owned();

    let worker_client = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let inst = Uuid::new_v4();
    let claimed = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-agy".into(),
            worker_instance_id: inst,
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
                session_id: "".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    // More transitions than fit in the merged summary, and enough raw frames
    // to exercise multiple insert chunks. A retry must duplicate neither.
    let batch = CheckpointRequest::Running {
        checkpoint_seq: 1,
        lease_seconds: 30,
        acked_steer_seq: 0,
        session_id: "sid-status-1".into(),
        raw_frames: (1..=201).map(|i| format!("line {i}")).collect(),
        status_events: (1..=201)
            .map(|i| WorkerStatusEvent {
                id: Some("agy-step-1".into()),
                kind: "tool".into(),
                status: Some("running".into()),
                label: "run_command".into(),
                detail: format!("cargo test {i}"),
                time: "2026-12-17T12:00:01Z".into(),
                duration_ms: None,
            })
            .collect(),
        usage: Some(chobits::federation::types::WorkerRunUsage {
            input_tokens: Some(1_200),
            cached_input_tokens: Some(600),
            output_tokens: Some(180),
            reasoning_tokens: Some(40),
            context_used_tokens: Some(1_800),
            context_limit_tokens: Some(200_000),
            cost_micros_usd: Some(4_500),
        }),
    };
    for _ in 0..2 {
        worker_client.checkpoint(claimed.attempt_id, &batch).await.unwrap();
    }

    let mut sse_buf = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !sse_buf.contains("run_command: cargo test") && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse.chunk()).await
        {
            sse_buf.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        sse_buf.contains("event: run_updated") && sse_buf.contains("run_command: cargo test"),
        "SSE must emit run_updated with streamPreview and events: {sse_buf}"
    );
    assert!(
        sse_buf.contains("\"inputTokens\":1200"),
        "SSE run_updated must carry real usage telemetry: {sse_buf}"
    );

    // Terminal checkpoint updates existing step to done and clears streamPreview.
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
                    time: "".into(),
                    duration_ms: Some(512),
                }],
                usage: Some(chobits::federation::types::WorkerRunUsage {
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

    let th_after: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    let done_run = th_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["type"] == "run")
        .expect("completed run");
    assert_eq!(done_run["status"], "completed");
    assert!(done_run["streamPreview"].is_null());
    let evs = done_run["events"].as_array().unwrap();
    assert_eq!(evs.len(), 1);
    assert_eq!(evs[0]["id"], "agy-step-1");
    assert_eq!(evs[0]["status"], "done");
    assert_eq!(evs[0]["durationMs"], 512);
    assert_eq!(done_run["usage"]["inputTokens"], 1500);
    assert_eq!(done_run["usage"]["cachedInputTokens"], 600);
    assert_eq!(done_run["usage"]["outputTokens"], 320);
    assert_eq!(done_run["usage"]["contextLimitTokens"], 200_000);
    assert_eq!(done_run["usage"]["costUsd"], 0.00625);

    let history = format!(
        "{url}/fed/v1/turns/{}/activities?attempt_id={}",
        claimed.turn_id, claimed.attempt_id
    );
    let load_page = |after: u64| {
        http.get(format!("{history}&after_seq={after}"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-owner")
            .send()
    };
    let first: Value = load_page(0).await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(first["activities"].as_array().unwrap().len(), 100);
    assert_eq!(first["has_more"], true);
    assert_eq!(first["activities"][0]["event"]["detail"], "cargo test 1");
    assert_eq!(first["activities"][99]["activity_seq"], 100);
    let tail: Value = load_page(200).await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(tail["has_more"], false);
    assert_eq!(tail["activities"].as_array().unwrap().len(), 3);
    assert_eq!(tail["activities"][0]["event"]["detail"], "cargo test 201");
    assert_eq!(tail["activities"][1]["event"]["status"], "done");
    assert_eq!(tail["activities"][2]["event"]["status"], "completed");
    assert_eq!(tail["activities"][2]["activity_seq"], 203);
    let frames = engine.get_turn_frames(&owner, claimed.turn_id, None, 199).await.unwrap();
    assert_eq!(frames.last_frame_seq, 201);
    assert_eq!(frames.frames[1].raw_json, "line 201");
    engine.ensure_human_user("idp", "sub-stranger", "stranger", "Stranger").await.unwrap();
    let denied = http.get(&history)
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-stranger")
        .send().await.unwrap();
    assert_eq!(denied.status(), reqwest::StatusCode::FORBIDDEN);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_studio_word_prediction_learns_threads_and_replies_with_per_user_isolation() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "predict-site", |_| {}).await;
    engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    let http = reqwest::Client::new();

    // 1. Static Norvig web prior works out-of-the-box before any user history exists.
    let prior_th: Value = http
        .post(format!("{url}/fed/v1/studio/predict/complete"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "before": "", "prefix": "th" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(prior_th["suffix"], "e");
    assert!(prior_th["confidence"].as_f64().unwrap() >= 0.15);

    // `the` is already a finished word holding its own mass -> no noisy extension.
    let prior_the: Value = http
        .post(format!("{url}/fed/v1/studio/predict/complete"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "before": "", "prefix": "the" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(prior_the.get("suffix").is_none() || prior_the["suffix"].is_null());

    // 2. Alice creates a thread and posts replies containing personal domain jargon (`quasipipeline`).
    let created_th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Pipeline review",
            "prompt": "please verify the quasipipeline timing closure carefully"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = created_th["thread"]["id"].as_str().unwrap().to_owned();

    for reply_body in [
        "we updated the quasipipeline stage registers today",
        "check the quasipipeline latency numbers after synthesis",
    ] {
        http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({ "body": reply_body }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
    }

    // Alice immediately gets `pipeline` after typing `quasi`!
    let alice_learned: Value = http
        .post(format!("{url}/fed/v1/studio/predict/complete"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "before": "please check the ", "prefix": "quasi" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_learned["suffix"], "pipeline");

    // 3. Multi-user privacy: Bob on the same site MUST NOT see Alice's private vocabulary!
    let bob_query: Value = http
        .post(format!("{url}/fed/v1/studio/predict/complete"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "before": "please check the ", "prefix": "quasi" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(bob_query.get("suffix"), Some(&json!("pipeline")));

    // 4. Restarting the site server cold-hydrates Alice's personal history from SQLite `studio_thread_posts`.
    for h in handles {
        h.abort();
    }
    drop(engine);

    let (_engine2, url2, handles2) = spawn_local_site(dir.path(), "predict-site", |_| {}).await;
    let alice_after_restart: Value = http
        .post(format!("{url2}/fed/v1/studio/predict/complete"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "before": "please verify the ", "prefix": "quasi" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_after_restart["suffix"], "pipeline");

    for h in handles2 {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_zero_config_auto_summary_reuses_active_session_agent_via_btw() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "autosum-site", |_| {}).await;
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

    let worker_addr = Address::new("omp", "autosum-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "OMP worker",
            json!({ "harness": "omp", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("solver".into()),
                display_name: Some("Solver".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("claude-sonnet".into()),
                reasoning_effort: Some("high".into()),
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let solver_addr: Address = agent_dto.address.parse().unwrap();

    // 1. Create thread with `summaryAgent: null` (zero manual configuration!).
    let created: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Zero-config summary thread",
            "prompt": format!("@{} audit the raft replication state machine", solver_addr.as_canonical()),
            "summaryAgent": null
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = created["thread"]["id"].as_str().unwrap().to_owned();
    assert!(created["thread"]["summaryAgent"].is_null());

    // 2. Agent completes Turn 1 and posts reply #2.
    let worker_client = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let inst = Uuid::new_v4();
    let c1 = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-omp".into(),
            worker_instance_id: inst,
            harness: "omp".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "omp-hot-sess-1".into(),
                    harness: "omp".into(),
                    worker_id: "w-omp".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Audited term-leader fencing and verified election safety.".into(),
                summary: "Audit complete".into(),
            },
        )
        .await
        .unwrap();

    // 3. Refreshing summary WITHOUT setting `summaryAgent` automatically dispatches an ephemeral
    //    `/btw` side turn (`minimize_effort: true`, `read-only`) onto `solver` (with `omp-hot-sess-1`!),
    //    and coalesces concurrent refresh calls single-flight.
    let r1: Value = http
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
    let r2: Value = http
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
    let sum_runs_1 = r1["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "run" && it["kind"] == "summary_refresh")
        .count();
    let sum_runs_2 = r2["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "run" && it["kind"] == "summary_refresh")
        .count();
    assert_eq!(sum_runs_1, 1);
    assert_eq!(sum_runs_2, 1, "duplicate summary refresh must coalesce single-flight");

    let c_btw = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-omp".into(),
            worker_instance_id: inst,
            harness: "omp".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("expected ephemeral /btw summary_refresh turn on active session agent");
    assert_eq!(
        c_btw.input_snapshot.permission_auth.authorized_perm,
        "read-only"
    );
    assert_eq!(c_btw.harness_binding.session_id, "omp-hot-sess-1");
    let meta = c_btw.input_snapshot.payload.metadata.as_object().unwrap();
    assert_eq!(meta.get("studio_wake_mode").and_then(Value::as_str), Some("summary_refresh"));
    assert_eq!(meta.get("minimize_effort").and_then(Value::as_bool), Some(true));

    worker_client
        .checkpoint(
            c_btw.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "omp-hot-sess-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c_btw.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "omp-hot-sess-1".into(),
                    harness: "omp".into(),
                    worker_id: "w-omp".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "```markdown\nHere is a summary of the thread:\n- **Goal:** Audit Raft replication\n- **Progress:** Verified leader fencing\n```".into(),
                summary: "Summary updated".into(),
            },
        )
        .await
        .unwrap();

    let th_after: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    assert!(th_after["summaryAgent"].is_null());
    assert_eq!(
        th_after["summary"],
        "- **Goal:** Audit Raft replication\n- **Progress:** Verified leader fencing"
    );
    assert_eq!(th_after["summaryPostSeq"], 2);

    for h in handles {
        h.abort();
    }
}


#[tokio::test]
async fn e2e_cronjobs_and_url_polling_cover_cron_conditional_etag_json_match_and_background_scheduler() {
    use axum::{
        Router,
        extract::State,
        http::{HeaderMap, StatusCode, header},
        response::IntoResponse,
        routing::get,
    };
    use std::sync::Mutex;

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
                    let auth = headers
                        .get(header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    *st.last_auth.lock().unwrap() = auth;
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
    let upstream_addr = upstream_listener.local_addr().unwrap();
    let upstream_base = format!("http://{upstream_addr}");
    let upstream_handle = tokio::spawn(async move {
        let _ = axum::serve(upstream_listener, upstream_app).await;
    });

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "cron-site", |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();

    let worker_addr = Address::new("codex", "cron-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("sentinel".into()),
                display_name: Some("Sentinel".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("gpt-5".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let sentinel_addr = agent_dto.address.clone();

    let created_th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Ops Stream",
            "prompt": "Initialize ops monitoring thread",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = created_th["thread"]["id"].as_str().unwrap().to_owned();

    // 1. Invalid cron expression is rejected with 400 Bad Request.
    let bad_cron_res = http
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
    assert_eq!(bad_cron_res.status(), reqwest::StatusCode::BAD_REQUEST);

    // 2. Create a valid time-based Cronjob and verify RBAC isolation + manual prompt execution.
    let cron_job: Value = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Morning Standup",
            "description": "Weekday standup check",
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

    // Bob cannot view or trigger Alice's cronjob.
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
    assert_eq!(bob_list["cronjobs"].as_array().unwrap().len(), 0);

    let bob_run = http
        .post(format!("{url}/fed/v1/cronjobs/{cron_job_id}/run"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_run.status(), reqwest::StatusCode::FORBIDDEN);

    // Alice triggers the cronjob; verify prompt is posted to thread_id and queues a turn on sentinel.
    let run_cron_resp: Value = http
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
    assert_eq!(run_cron_resp["run"]["outcome"], "triggered");
    assert_eq!(run_cron_resp["run"]["threadId"], thread_id);
    assert_eq!(run_cron_resp["job"]["triggerCount"], 1);

    let worker_client = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let inst = Uuid::new_v4();
    let claimed_cron = worker_client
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
        .expect("expected queued turn from cronjob execution");
    let cron_prompt_text = build_turn_prompt(&url, &claimed_cron);
    assert!(
        cron_prompt_text.contains("Run daily health check for Morning Standup"),
        "unexpected prompt: {cron_prompt_text}"
    );
    worker_client
        .checkpoint(
            claimed_cron.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: claimed_cron.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            claimed_cron.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "codex-sess-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Daily check green.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    // 3. Create an on_change URL Poller with a sensitive Authorization header; verify masking,
    //    baseline capture, HTTP 304 Conditional GET, and change detection prompt trigger!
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
    assert_eq!(poll_job["pollHeaders"]["Accept"], "application/json");

    // Patch description while sending back the masked header; verify secret token is preserved!
    let patched_poll: Value = http
        .patch(format!("{url}/fed/v1/cronjobs/{poll_job_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "description": "Monitors release JSON",
            "pollHeaders": {
                "Authorization": "••••••••",
                "Accept": "application/json"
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
    assert_eq!(patched_poll["description"], "Monitors release JSON");

    // Poll #1: Captures initial baseline without triggering prompt.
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
    assert_eq!(poll_1["job"]["triggerCount"], 0);
    assert_eq!(
        upstream_state.last_auth.lock().unwrap().as_deref(),
        Some("Bearer secret-release-token")
    );

    // Poll #2: Sends If-None-Match: "v1" -> upstream returns 304 Not Modified -> polled_noop.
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

    // Poll #3: Upstream updates to v2 -> triggers prompt with injected response body!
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

    let claimed_poll = worker_client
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
        .expect("expected queued turn after URL change detection");
    let poll_prompt_text = build_turn_prompt(&url, &claimed_poll);
    assert!(
        poll_prompt_text.contains("Release changed (HTTP 200): {\"release\":\"2.0.0\"}"),
        "unexpected poll prompt: {poll_prompt_text}"
    );
    worker_client
        .checkpoint(
            claimed_poll.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: claimed_poll.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            claimed_poll.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "codex-sess-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Release 2.0.0 noted.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    // 4. Automatic background scheduler loop with `json_match` + `new_thread` target mode!
    let sentinel2_addr = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("sentinel-new-thread".into()),
                display_name: Some("Sentinel New Thread".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("gpt-5".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap()
        .address;

    let bg_job: Value = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Disk Watcher",
            "enabled": true,
            "triggerKind": "url_poll",
            "intervalSecs": 5,
            "targetMode": "new_thread",
            "threadTitleTemplate": "[Alert] {{job_name}} ({{matched_value}})",
            "agentAddress": sentinel2_addr,
            "pollUrl": format!("{upstream_base}/alerts"),
            "pollCondition": "json_match",
            "pollJsonPath": "alerts[0].severity",
            "pollMatchPattern": "critical",
            "promptTemplate": "Investigate critical alert immediately"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let bg_job_id = bg_job["id"].as_str().unwrap().to_owned();

    // Flip upstream JSON to critical so the background scheduler triggers on its automatic 5s tick!
    *upstream_state.alert_json.lock().unwrap() =
        "{\"alerts\":[{\"severity\":\"critical\",\"msg\":\"disk 98%\"}]}".to_owned();

    let mut triggered_thread_id: Option<String> = None;
    for _ in 0..40 {
        tokio::time::sleep(Duration::from_millis(250)).await;
        let detail: Value = http
            .get(format!("{url}/fed/v1/cronjobs/{bg_job_id}"))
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
        if detail["job"]["triggerCount"].as_i64().unwrap_or(0) >= 1 {
            triggered_thread_id = detail["job"]["lastThreadId"].as_str().map(str::to_owned);
            break;
        }
    }
    let new_tid = triggered_thread_id.expect("background scheduler should trigger json_match job");
    assert_ne!(new_tid, thread_id);

    let new_thread: Value = http
        .get(format!("{url}/fed/v1/threads/{new_tid}"))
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
    assert_eq!(new_thread["title"], "[Alert] Disk Watcher (critical)");

    // Verify auto-appended [Polled URL Event] payload block when {{response}} was omitted!
    let claimed_bg = worker_client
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
        .expect("expected queued turn on new thread from background poller");
    let bg_prompt = build_turn_prompt(&url, &claimed_bg);
    assert!(bg_prompt.contains("[Polled URL Event]"));
    assert!(bg_prompt.contains("disk 98%"));

    // Delete job and confirm 404 afterwards.
    http.delete(format!("{url}/fed/v1/cronjobs/{bg_job_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let after_del = http
        .get(format!("{url}/fed/v1/cronjobs/{bg_job_id}"))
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

#[tokio::test]
async fn user_secrets_crud_leased_capability_redemption_and_audit_e2e() {
    use std::net::SocketAddr;

    let dir = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(dir.path(), "secrets-site", |_| {}).await;

    // Also bind a dedicated worker_agent_routes TCP listener with ConnectInfo<SocketAddr>
    // matching `src/main.rs` production `:8787` listener behavior.
    let agent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent_addr = agent_listener.local_addr().unwrap();
    let agent_base = format!("http://{agent_addr}");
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

    let worker_addr = Address::new("codex", "secrets-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let agent_dto = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("coder".into()),
                display_name: Some("Coder".into()),
                worker_address: worker_addr.as_canonical(),
                model: Some("gpt-5".into()),
                reasoning_effort: Some("medium".into()),
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let coder_addr = agent_dto.address.clone();

    // 1. Create two encrypted secrets for Alice; verify encryption at rest and RBAC isolation.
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
    assert_eq!(gitea_sec["name"], "GITEA_TOKEN");
    assert_eq!(gitea_sec["needsUpdate"], false);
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

    // Duplicate secret name returns 409 Conflict.
    let dup_res = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "GITEA_TOKEN",
            "value": "another"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_res.status(), reqwest::StatusCode::CONFLICT);

    // Ciphertext in SQLite must never contain the plaintext secret.
    let raw_ct: String = sqlx::query_scalar(
        "SELECT value_ciphertext_b64 FROM studio_secrets WHERE id = $1",
    )
    .bind(&gitea_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(!raw_ct.contains("gitea_pat_super_secret_value_999"));

    // Bob sees 0 secrets and cannot inspect Alice's secret accesses (404).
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
    assert_eq!(bob_list["secrets"].as_array().unwrap().len(), 0);
    let bob_detail = http
        .get(format!("{url}/fed/v1/me/secrets/{gitea_id}/accesses"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_detail.status(), reqwest::StatusCode::NOT_FOUND);

    // 2. Mint multi-select leases with jiff compound span (`1mo1w1d1h30m`, maxUses = 2); reject ISO `P1M`.
    let bad_ttl = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "secretIds": [gitea_id],
            "ttl": "P1M",
            "maxUses": 1
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_ttl.status(), reqwest::StatusCode::BAD_REQUEST);

    let minted_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "secretIds": [gitea_id, npm_id],
            "ttl": "1mo1w1d1h30m",
            "maxUses": 2
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let leases = minted_res["leases"].as_array().unwrap();
    assert_eq!(leases.len(), 2);
    let gitea_uri = leases[0]["uri"].as_str().unwrap().to_owned();
    let npm_lease_id = leases[1]["leaseId"].as_str().unwrap().to_owned();
    let npm_uri = leases[1]["uri"].as_str().unwrap().to_owned();
    assert!(gitea_uri.starts_with("chobits-secret://"));
    assert!(gitea_uri.ends_with("/GITEA_TOKEN"));

    let gitea_token = gitea_uri
        .strip_prefix("chobits-secret://")
        .unwrap()
        .strip_suffix("/GITEA_TOKEN")
        .unwrap()
        .to_owned();
    let npm_token = npm_uri
        .strip_prefix("chobits-secret://")
        .unwrap()
        .strip_suffix("/NPM_TOKEN")
        .unwrap()
        .to_owned();

    // 3. Post a thread containing the chobits-secret:// URI waking @coder, claim turn, and check prompt rewrite.
    let _th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Clone Private Repo",
            "prompt": format!("Hi @{coder_addr}, clone using {gitea_uri} and publish with {npm_uri}."),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let worker_client =
        WorkerClient::new(&agent_base, engine.config.worker_token.clone()).unwrap();
    let inst = Uuid::new_v4();
    let claimed = worker_client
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
        .expect("expected queued turn for @coder");

    let prompt = build_turn_prompt(&agent_base, &claimed);
    let expected_url = format!("{agent_base}/fed/v1/secret-leases/{gitea_token}");
    assert!(
        prompt.contains("clone using $GITEA_TOKEN and publish with $NPM_TOKEN."),
        "{prompt}"
    );
    assert!(prompt.contains("<secrets>"), "{prompt}");
    assert!(
        prompt.contains("- $GITEA_TOKEN (run: `chobits-agent secret GITEA_TOKEN`)"),
        "{prompt}"
    );
    assert!(
        prompt.contains("- $NPM_TOKEN (run: `chobits-agent secret NPM_TOKEN`)"),
        "{prompt}"
    );
    assert!(!prompt.contains("chobits-secret://"), "{prompt}");
    assert!(!prompt.contains("/fed/v1/secret-leases/"), "{prompt}");
    assert!(!prompt.contains(&claimed.agent_token), "{prompt}");

    // 4. Unauthenticated curl and human x-auth-* headers MUST fail with 401 without burning usedCount!
    let unauth_resp = http.get(&expected_url).send().await.unwrap();
    assert_eq!(unauth_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    let human_resp = http
        .get(&expected_url)
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(human_resp.status(), reqwest::StatusCode::UNAUTHORIZED);

    // 5. Redeem with active agent_token twice (maxUses = 2) -> 200 OK; 3rd redemption -> 410 Gone!
    for _ in 0..2 {
        let ok_resp = http
            .get(&expected_url)
            .bearer_auth(&claimed.agent_token)
            .header(reqwest::header::USER_AGENT, "curl/8.11.0")
            .send()
            .await
            .unwrap();
        assert_eq!(ok_resp.status(), reqwest::StatusCode::OK);
        assert_eq!(
            ok_resp
                .headers()
                .get(reqwest::header::CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-store"
        );
        assert_eq!(
            ok_resp.text().await.unwrap(),
            "gitea_pat_super_secret_value_999"
        );
    }

    let third_resp = http
        .get(&expected_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap();
    assert_eq!(third_resp.status(), reqwest::StatusCode::GONE);

    // 6. Manual revoke on NPM_TOKEN lease -> 410 Gone, and short TTL expiry -> 410 Gone!
    http.post(format!("{url}/fed/v1/me/secret-leases/{npm_lease_id}/revoke"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let revoked_resp = http
        .get(format!("{agent_base}/fed/v1/secret-leases/{npm_token}"))
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_resp.status(), reqwest::StatusCode::GONE);

    let short_lease_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "secretIds": [gitea_id],
            "ttl": "40ms",
            "maxUses": 5
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let short_token = short_lease_res["leases"][0]["uri"]
        .as_str()
        .unwrap()
        .strip_prefix("chobits-secret://")
        .unwrap()
        .strip_suffix("/GITEA_TOKEN")
        .unwrap()
        .to_owned();
    tokio::time::sleep(Duration::from_millis(80)).await;
    let expired_resp = http
        .get(format!("{agent_base}/fed/v1/secret-leases/{short_token}"))
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap();
    assert_eq!(expired_resp.status(), reqwest::StatusCode::GONE);

    // 7. Inspect audit detail on GITEA_TOKEN and verify worker, harness, agent, source IP, turn, and user-agent!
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

    // Cleanly finish turn and tear down listeners.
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
    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "codex-sec-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Cloned repository successfully.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    agent_srv.abort();
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_split_post_secret_join_at_start_and_agent_pull_uri_rewrite() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "split-sec-site", 41, |_| {}).await;
    let http = reqwest::Client::new();

    let agent_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let agent_base = format!("http://{}", agent_listener.local_addr().unwrap());
    let agent_router = chobits::federation::http::worker_agent_routes(engine.clone())
        .into_make_service_with_connect_info::<std::net::SocketAddr>();
    let agent_srv = tokio::spawn(async move {
        let _ = axum::serve(agent_listener, agent_router).await;
    });

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "split-sec-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();

    let coder_dto = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("coder".into()),
                display_name: Some("Coder".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "coder@split-sec-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![alice.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let coder_addr = coder_dto.address;

    let sec_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "FORGEJO_CHOBITS_PAT",
            "description": "Forgejo PAT",
            "value": "pat_split_post_secret_123"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let sec_id = sec_res["id"].as_str().unwrap().to_owned();
    let lease_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "secretIds": [sec_id], "ttl": "1h", "maxUses": 3 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let pat_uri = lease_res["leases"][0]["uri"].as_str().unwrap().to_owned();
    let pat_tok = pat_uri
        .strip_prefix("chobits-secret://")
        .unwrap()
        .strip_suffix("/FORGEJO_CHOBITS_PAT")
        .unwrap()
        .to_owned();

    // Post #1 contains ONLY the secret URI (no @coder mention!).
    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Split Secret Wake",
            "prompt": format!("Clone repo using {pat_uri}")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    // Post #2 wakes @coder for the first time (join-at-start must deliver Post #1!).
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{coder_addr} please clone and inspect") }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let worker_client =
        WorkerClient::new(&agent_base, engine.config.worker_token.clone()).unwrap();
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

    assert_eq!(claimed.input_snapshot.thread_context.len(), 1);
    assert_eq!(claimed.input_snapshot.thread_context[0].seq, 1);

    let prompt = build_turn_prompt(&agent_base, &claimed);
    let expected_url = format!("{agent_base}/fed/v1/secret-leases/{pat_tok}");
    assert!(prompt.contains("<context>"), "{prompt}");
    assert!(prompt.contains("<participants>"), "{prompt}");
    assert!(prompt.contains("<thread_history omitted=\"0\">"), "{prompt}");
    assert!(prompt.contains("<post seq=\"1\" author=\"alice\">"), "{prompt}");
    assert!(prompt.contains("Clone repo using $FORGEJO_CHOBITS_PAT"), "{prompt}");
    assert!(
        prompt.contains("- $FORGEJO_CHOBITS_PAT (run: `chobits-agent secret FORGEJO_CHOBITS_PAT`)"),
        "{prompt}"
    );
    assert!(!prompt.contains("chobits-secret://"), "{prompt}");
    assert!(!prompt.contains("/fed/v1/secret-leases/"), "{prompt}");
    assert!(!prompt.contains("chobits-thread://"), "{prompt}");
    assert!(!prompt.contains(&claimed.agent_token), "{prompt}");

    // Agent pull API GET /fed/v1/threads/{id} also rewrites secret URI to direct HTTP URL!
    let agent_th: Value = http
        .get(format!("{agent_base}/fed/v1/threads/{thread_id}"))
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_post1_body = agent_th["items"][0]["body"].as_str().unwrap();
    assert!(agent_post1_body.contains(&format!("$FORGEJO_CHOBITS_PAT ({expected_url})")));
    assert!(!agent_post1_body.contains("chobits-secret://"));

    // Human pull API keeps raw chobits-secret:// for Studio lock-pill rendering.
    let human_th: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    assert!(human_th["items"][0]["body"].as_str().unwrap().contains(&pat_uri));

    // Agent redeems secret lease using its Bearer token.
    let redeemed = http
        .get(&expected_url)
        .bearer_auth(&claimed.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .text()
        .await
        .unwrap();
    assert_eq!(redeemed, "pat_split_post_secret_123");

    agent_srv.abort();
    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_summary_refresh_sees_latest_post_and_does_not_consume_cursor() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "sum-btw-site", 42, |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "sum-btw-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let coder_dto = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("coder".into()),
                display_name: Some("Coder".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "coder@sum-btw-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![alice.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let coder_addr = coder_dto.address;

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Summary Cursor Check",
            "prompt": format!("@{coder_addr} initial task")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    let worker_client =
        WorkerClient::new(&url, engine.config.worker_token.clone()).unwrap();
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
    worker_client
        .checkpoint(
            c1.attempt_id,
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
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-sum-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "[NO_REPLY]".into(),
                summary: "[NO_REPLY]".into(),
            },
        )
        .await
        .unwrap();

    // Alice posts #2 WITHOUT waking @coder.
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": "Important unseen requirement #2" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Refresh summary -> ephemeral /btw must see #2 AND not consume it for future turns!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/summary/refresh"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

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
        c_sum.input_snapshot.thread_context.iter().map(|p| p.seq).collect::<Vec<_>>(),
        vec![2],
        "summary_refresh must include latest unseen post #2"
    );
    worker_client
        .checkpoint(
            c_sum.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-sum-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c_sum.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-sum-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "**Goal:** Updated summary".into(),
                summary: "Summary updated".into(),
            },
        )
        .await
        .unwrap();

    // Now Alice posts #3 waking @coder -> #2 must STILL be delivered as unseen thread_context!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{coder_addr} implement #2 now") }))
        .send()
        .await
        .unwrap()
        .error_for_status()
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
        .expect("expected real turn for #3");
    assert_eq!(
        c_real.input_snapshot.thread_context.iter().map(|p| p.seq).collect::<Vec<_>>(),
        vec![2],
        "summary_refresh must NOT consume post #2 from main session cursor"
    );

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_thread_fuse_btw_review_revise_commit_and_folded_isolation() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "fuse-site", 43, |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "fuse-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let spawn_agent = |name: &str, extra_allow: Vec<String>| {
        let alice_addr = alice.address.as_canonical();
        let w = worker_addr.as_canonical();
        let mut allow = vec![alice_addr.clone()];
        allow.extend(extra_allow);
        chobits::federation::studio_store::SpawnAgentReq {
            name: Some(name.into()),
            display_name: Some(name.into()),
            worker_address: w,
            model: None,
            reasoning_effort: None,
            sandbox_mode: Some("workspace-write".into()),
            origin_thread_id: None,
            initial_policy: Some(AgentPolicyRule {
                agent_address: format!("{name}@fuse-site"),
                access_mode: "mesh".into(),
                allow,
                hold: vec![],
                approvers: vec![alice_addr],
                sharable: false,
                unmatched_action: "reject".into(),
            }),
            account_slot_id: None,
            sponsored_by: None,
        }
    };
    let coder_addr = engine
        .spawn_studio_agent(&alice, spawn_agent("coder", vec![]), None)
        .await
        .unwrap()
        .address;
    let reviewer_addr = engine
        .spawn_studio_agent(&alice, spawn_agent("reviewer", vec![coder_addr.clone()]), None)
        .await
        .unwrap()
        .address;

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Thread Fuse Lifecycle",
            "prompt": format!("@{coder_addr} start architecture discussion")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    let worker_client =
        WorkerClient::new(&url, engine.config.worker_token.clone()).unwrap();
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
    worker_client
        .checkpoint(
            c1.attempt_id,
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
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-fuse-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Proposal: use SQLite WAL mode.".into(),
                summary: "Replied".into(),
            },
        )
        .await
        .unwrap();

    // Post #3 replying to #2 without waking @coder.
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": "Agreed, also set busy_timeout=5000.", "inReplyTo": 2 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 1. Initiate fuse draft for posts #2 and #3 -> dispatches /btw fuse_draft Round 1!
    let draft_res: Value = http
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
    let draft_id = draft_res["id"].as_str().unwrap().to_owned();
    assert_eq!(draft_res["status"], "drafting");
    assert_eq!(draft_res["round"], 1);

    let c_fuse1 = worker_client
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
        .expect("expected fuse_draft turn round 1");
    assert!(c_fuse1.input_snapshot.payload.text.contains("<fuse_source seqs=\"2,3\">"));
    worker_client
        .checkpoint(
            c_fuse1.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-fuse-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c_fuse1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-fuse-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "```markdown\n### Agreement v1\n- Use SQLite WAL\n```".into(),
                summary: "Drafted v1".into(),
            },
        )
        .await
        .unwrap();

    let th_review: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    assert_eq!(th_review["fuseDrafts"][0]["status"], "reviewing");
    assert_eq!(
        th_review["fuseDrafts"][0]["draftMarkdown"],
        "### Agreement v1\n- Use SQLite WAL"
    );

    // 2. Revise with line comment -> Round 2!
    let rev_res: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_id}/revise"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "comments": [{
                "id": "fc-1",
                "lineStart": 2,
                "lineEnd": 2,
                "lineText": "- Use SQLite WAL",
                "comment": "Specify busy_timeout=5000",
                "round": 1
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
    assert_eq!(rev_res["round"], 2);
    assert_eq!(rev_res["status"], "drafting");

    let c_fuse2 = worker_client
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
        .expect("expected fuse_draft turn round 2");
    assert!(c_fuse2.input_snapshot.payload.text.contains("<current_draft round=\"1\">"));
    assert!(c_fuse2.input_snapshot.payload.text.contains("Specify busy_timeout=5000"));
    worker_client
        .checkpoint(
            c_fuse2.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-fuse-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            c_fuse2.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-fuse-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "### Agreement v2\n- Use SQLite WAL with busy_timeout=5000".into(),
                summary: "Drafted v2".into(),
            },
        )
        .await
        .unwrap();

    // 3. Commit Fuse -> creates post #4 and soft-folds #2 & #3.
    let committed_th: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_id}/commit"))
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
    assert!(
        committed_th.get("fuseDrafts").is_none()
            || committed_th["fuseDrafts"].as_array().unwrap().is_empty()
    );
    let posts: Vec<&Value> = committed_th["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .collect();
    assert_eq!(posts.len(), 4);
    assert_eq!(posts[1]["fusedIntoSeq"], 4);
    assert_eq!(posts[2]["fusedIntoSeq"], 4);
    assert_eq!(posts[3]["seq"], 4);
    assert_eq!(posts[3]["fusedSourceSeqs"], json!([2, 3]));

    // 4. Enroll new @reviewer on Post #5 -> sees #1 and #4, skips folded #2 and #3!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{reviewer_addr} review the agreement") }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let c_rev = worker_client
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
        .expect("expected turn for @reviewer");
    assert_eq!(
        c_rev.input_snapshot.thread_context.iter().map(|p| p.seq).collect::<Vec<_>>(),
        vec![1, 4],
        "folded posts #2 and #3 must be omitted from new agent thread_context"
    );

    // Agent Thread API omits folded posts by default, includes them with ?include_folded=true.
    let agent_default: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
        .bearer_auth(&c_rev.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_default_seqs: Vec<i64> = agent_default["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .map(|it| it["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(agent_default_seqs, vec![1, 4, 5]);

    let agent_with_folded: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}?include_folded=true"))
        .bearer_auth(&c_rev.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_folded_seqs: Vec<i64> = agent_with_folded["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .map(|it| it["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(agent_folded_seqs, vec![1, 2, 3, 4, 5]);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_fuse_hardening_delayed_admission_discard_race_overlap_and_uri_redaction() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "fuse-hard-site", 42, |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "fuse-hard-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let coder_addr = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("coder".into()),
                display_name: Some("Coder".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "coder@fuse-hard-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![alice.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap()
        .address;

    // Upload a blob and mint a secret lease for URI redaction & attachment rewrite verification.
    let blob = engine
        .put_blob_from_body(
            "text/plain",
            "notes.txt",
            axum::body::Body::from(Vec::from(b"spec notes".as_slice())),
        )
        .await
        .unwrap();
    let blob_uri = format!("chobits-blob://sha256/{}/notes.txt", blob.sha256);

    let sec_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "name": "DEPLOY_PAT", "value": "pat_hard_secret" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let sec_id = sec_res["id"].as_str().unwrap().to_owned();
    let lease_res: Value = http
        .post(format!("{url}/fed/v1/me/secrets/leases"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "secretIds": [sec_id], "ttl": "1h", "maxUses": 2 }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let secret_uri = lease_res["leases"][0]["uri"].as_str().unwrap().to_owned();

    // Post #1 wakes @coder so a turn is active (busy) when Fuse draft is initiated!
    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Fuse Hardening",
            "prompt": format!("@{coder_addr} inspect baseline")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    // Claim turn 1 without completing it yet, so @coder is busy.
    let worker_client =
        WorkerClient::new(&url, engine.config.worker_token.clone()).unwrap();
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
    worker_client
        .checkpoint(
            c1.attempt_id,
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

    // Post #2 & #3 containing chobits-blob:// and chobits-secret:// (silent, using Post#2 mentioning coder? No, plain posts with stored attachments? Include blob_uri in Post#2).
    // Let's upload via composer/post body referencing chobits-blob doesn't auto-insert unless uploaded, so insert post #2 directly with attachment manifest or via post body + check.
    let p2_res: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "body": format!("Compare {blob_uri} and {secret_uri}"),
            "inReplyTo": 1,
            "silent": true
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let p2_seq = p2_res["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| it["type"] == "post")
        .last()
        .unwrap()["seq"]
        .as_i64()
        .unwrap();
    assert_eq!(p2_seq, 2);
    // Attach the blob manifest onto post #2 in SQLite (simulating an uploaded attachment on post #2).
    let atts_json = serde_json::to_string(&vec![blob.clone()]).unwrap();
    sqlx::query("UPDATE studio_thread_posts SET attachments_json = $3 WHERE thread_id = $1 AND seq = $2")
        .bind(&thread_id)
        .bind(p2_seq)
        .bind(&atts_json)
        .execute(engine.db.pool())
        .await
        .unwrap();

    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": "Agreed on notes.txt", "inReplyTo": 2, "silent": true }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 1. Initiate Fuse Draft A for [2, 3] while turn 1 is still running -> queued pre-admission (turn_id IS NULL)!
    let draft_a: Value = http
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
    let draft_a_id = draft_a["id"].as_str().unwrap().to_owned();
    let pre_tid: Option<String> = sqlx::query_scalar(
        "SELECT turn_id FROM studio_thread_fuse_drafts WHERE id = $1",
    )
    .bind(&draft_a_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(pre_tid.is_none(), "turn_id should be NULL before admission");

    // Completing turn 1 triggers delayed admission -> MUST backfill studio_thread_fuse_drafts.turn_id!
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-h1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "[NO_REPLY]".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    let backfilled_tid: Option<String> = sqlx::query_scalar(
        "SELECT turn_id FROM studio_thread_fuse_drafts WHERE id = $1",
    )
    .bind(&draft_a_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(backfilled_tid.is_some(), "delayed admission must backfill fuse draft turn_id");

    // Claim Fuse Draft A -> verify <fuse_source> rewrites blob URI for CLI and redacts secret URI to $DEPLOY_PAT!
    let c_fuse_a = worker_client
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
    let fuse_prompt = build_turn_prompt(&url, &c_fuse_a);
    assert!(
        fuse_prompt.contains(&format!("notes.txt (sha256:{})", &blob.sha256[..12])),
        "expected CLI blob rewrite in fuse prompt: {fuse_prompt}"
    );
    assert!(
        fuse_prompt.contains(&format!(
            "sha256={}; run: `chobits-agent blob notes.txt`",
            blob.sha256
        )),
        "expected CLI blob attachment hint in fuse prompt: {fuse_prompt}"
    );
    assert!(
        !fuse_prompt.contains("chobits-blob://") && !fuse_prompt.contains("/fed/v1/blobs/"),
        "raw blob URI or HTTP URL must not leak in fuse prompt: {fuse_prompt}"
    );
    assert!(
        fuse_prompt.contains("$DEPLOY_PAT"),
        "expected redacted secret name in fuse prompt: {fuse_prompt}"
    );
    assert!(
        !fuse_prompt.contains("chobits-secret://") && !fuse_prompt.contains("/fed/v1/secret-leases/"),
        "secret lease URL must be redacted from <fuse_source>: {fuse_prompt}"
    );
    assert!(
        !fuse_prompt.contains(&c_fuse_a.agent_token),
        "raw agent token must not leak in fuse prompt: {fuse_prompt}"
    );

    // 2. Discard Draft A while its /btw turn is still running, then complete turn -> MUST NOT resurrect Draft A!
    worker_client
        .checkpoint(
            c_fuse_a.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-h1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    http.delete(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_a_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // Worker completes the stale turn anyway -> Draft A MUST stay discarded!
    let _ = worker_client
        .checkpoint(
            c_fuse_a.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-h1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "### Stale Draft Should Not Resurrect".into(),
                summary: "Done".into(),
            },
        )
        .await;

    let status_after: String = sqlx::query_scalar(
        "SELECT status FROM studio_thread_fuse_drafts WHERE id = $1",
    )
    .bind(&draft_a_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(status_after, "discarded");

    // 3. Create two overlapping drafts (Draft B for [2, 3] completed into reviewing; Draft C for [2, 3] queued behind active Draft B or left reviewing).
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
    let c_fuse_b = worker_client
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
            c_fuse_b.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-h1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    // Create Draft C while Draft B's turn is running (overlapping [2, 3], queued pre-admission!).
    let draft_c: Value = http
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
    let draft_c_id = draft_c["id"].as_str().unwrap().to_owned();

    // Input size bounds: oversized markdown fails with 400 Bad Request once Draft B finishes.
    worker_client
        .checkpoint(
            c_fuse_b.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-h1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "### Agreed Notes".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    let huge_md = "x".repeat(300 * 1024);
    let oversized_resp = http
        .patch(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_b_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "draftMarkdown": huge_md }))
        .send()
        .await
        .unwrap();
    assert_eq!(oversized_resp.status(), reqwest::StatusCode::BAD_REQUEST);

    // Commit Draft B -> MUST auto-discard overlapping Draft C!
    let th_after_commit: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/fuse-drafts/{draft_b_id}/commit"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "draftMarkdown": "### Final Agreed Notes" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        th_after_commit
            .get("fuseDrafts")
            .and_then(|v| v.as_array())
            .is_none_or(|arr| arr.is_empty()),
        "overlapping active drafts should be discarded after commit: {th_after_commit:?}"
    );
    let c_status: String = sqlx::query_scalar(
        "SELECT status FROM studio_thread_fuse_drafts WHERE id = $1",
    )
    .bind(&draft_c_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(c_status, "discarded");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_session_lost_resets_thread_cursor_and_redelivers_history() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "sl-cursor-site", 42, |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "sl-cursor-site").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            false,
            false,
        )
        .await
        .unwrap();
    let coder_addr = engine
        .spawn_studio_agent(
            &alice,
            chobits::federation::studio_store::SpawnAgentReq {
                name: Some("coder".into()),
                display_name: Some("Coder".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "coder@sl-cursor-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![],
                    approvers: vec![alice.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap()
        .address;

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Session Lost History Reset",
            "prompt": format!("@{coder_addr} step one context")
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = th["thread"]["id"].as_str().unwrap().to_owned();

    let worker_client =
        WorkerClient::new(&url, engine.config.worker_token.clone()).unwrap();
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
    worker_client
        .checkpoint(
            c1.attempt_id,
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
    worker_client
        .checkpoint(
            c1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sid-before-loss".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Completed step one.".into(),
                summary: "Completed".into(),
            },
        )
        .await
        .unwrap();

    // Post #3 is a silent Alice note (so @coder hasn't seen it yet), then Post #4 wakes @coder and reports SessionLost at seq=1.
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": "Silent background context before step two", "silent": true }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{coder_addr} step two please") }))
        .send()
        .await
        .unwrap()
        .error_for_status()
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

    // Server spawns replacement @coder and re-queues Turn 2 -> thread_context MUST re-deliver history from #1 & #3!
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
    let ctx_seqs: Vec<u64> = c3
        .input_snapshot
        .thread_context
        .iter()
        .map(|p| p.seq)
        .collect();
    assert_eq!(ctx_seqs, vec![1, 3]);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_thread_origin_isolation_discover_filtering_and_agent_spawn_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "iso-spawn", 43, |_| {}).await;
    let http = reqwest::Client::new();

    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("codex", "iso-spawn").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({
                "harness": "codex",
                "default_model": "gpt-5.4",
                "permission": "workspace-write"
            }),
            true,
            false,
        )
        .await
        .unwrap();

    let th_a: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Thread Alpha",
            "prompt": "Kick off thread alpha",
            "spawnAgent": {
                "name": "alpha-agent",
                "workerAddress": worker_addr.as_canonical(),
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
    let thread_a = th_a["thread"]["id"].as_str().unwrap().to_owned();

    let th_b: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "title": "Thread Beta",
            "prompt": "Kick off thread beta",
            "spawnAgent": {
                "name": "beta-agent",
                "workerAddress": worker_addr.as_canonical(),
                "sandboxMode": "read-only"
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
    let thread_b = th_b["thread"]["id"].as_str().unwrap().to_owned();

    let bootstrap: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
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
    let identities = bootstrap["identities"].as_array().unwrap();
    let alpha_addr = identities
        .iter()
        .find(|id| id["name"] == "alpha-agent")
        .unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();
    let beta_addr = identities
        .iter()
        .find(|id| id["name"] == "beta-agent")
        .unwrap()["address"]
        .as_str()
        .unwrap()
        .to_owned();

    // 1. Cross-thread isolation checks return 409 Conflict
    let cross_post = http
        .post(format!("{url}/fed/v1/threads/{thread_a}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{beta_addr} help here") }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_post.status().as_u16(), 409);

    let cross_part = http
        .put(format!("{url}/fed/v1/threads/{thread_a}/participants/{beta_addr}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "subscribed": true, "triggerPolicy": "mention" }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_part.status().as_u16(), 409);

    let cross_summary = http
        .put(format!("{url}/fed/v1/threads/{thread_a}/summary-agent"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "agentAddress": beta_addr }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_summary.status().as_u16(), 409);

    let cross_cron_new = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Bad New Thread Agent",
            "triggerKind": "cron",
            "cronExpr": "0 9 * * *",
            "timezone": "UTC",
            "targetMode": "new_thread",
            "agentAddress": alpha_addr,
            "promptTemplate": "ping"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_cron_new.status().as_u16(), 409);

    let cross_cron_existing = http
        .post(format!("{url}/fed/v1/cronjobs"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Bad Existing Thread Agent",
            "triggerKind": "cron",
            "cronExpr": "0 9 * * *",
            "timezone": "UTC",
            "targetMode": "existing_thread",
            "threadId": thread_b,
            "agentAddress": alpha_addr,
            "promptTemplate": "ping"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_cron_existing.status().as_u16(), 409);

    // 2. Claim initial turns queued on thread creation for alpha_agent & beta_agent
    let worker_client = WorkerClient::new(&url, engine.config.worker_token.clone()).unwrap();
    let inst = Uuid::new_v4();
    let claim1 = worker_client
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
    let claim2 = worker_client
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
    let (alpha_claim, beta_claim) = if claim1.input_snapshot.target_address.as_canonical() == alpha_addr {
        (claim1, claim2)
    } else {
        (claim2, claim1)
    };
    assert_eq!(alpha_claim.input_snapshot.target_address.as_canonical(), alpha_addr);
    assert_eq!(beta_claim.input_snapshot.target_address.as_canonical(), beta_addr);

    // 3. `/fed/v1/discover` returns Conversation entries for humans, omits them for agent_token
    let conv_addr = Address::new("legacy-conv", "iso-spawn").unwrap();
    engine
        .register_correspondent(
            &conv_addr,
            CorrespondentKind::Conversation,
            "Legacy sharable conversation agent",
            json!({ "harness": "codex" }),
            true,
            true,
        )
        .await
        .unwrap();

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
    let human_entries = human_disc["resources"].as_array().unwrap();
    assert!(human_entries.iter().any(|e| e["kind"] == "conversation"));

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
    let agent_entries = agent_disc["resources"].as_array().unwrap();
    assert!(!agent_entries.iter().any(|e| e["kind"] == "conversation"));
    assert!(agent_entries.iter().any(|e| e["kind"] == "service" || e["kind"] == "human"));

    // 4. `/fed/v1/agent/workers` lists harness/model metadata
    let agent_workers: Value = http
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
    let workers_arr = agent_workers.as_array().unwrap();
    assert!(workers_arr.iter().any(|w| w["harness"] == "codex"));

    // 5. Read-only agent cannot submit spawn requests (403); writable agent gets 202 Accepted
    let ro_resp = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&beta_claim.agent_token)
        .json(&json!({ "harness": "codex", "reason": "should fail" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status().as_u16(), 403);

    let req1_resp = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .json(&json!({
            "harness": "codex",
            "model": "gpt-5.4",
            "reasoningEffort": "high",
            "sandboxMode": "workspace-write",
            "name": "auditor-one",
            "reason": "Audit auth flow",
            "initialPrompt": "Please inspect src/auth.rs"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(req1_resp.status().as_u16(), 202);
    let req1: Value = req1_resp.json().await.unwrap();
    let req1_id = req1["id"].as_str().unwrap().to_owned();
    assert_eq!(req1["status"], "pending");

    let req2: Value = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .json(&json!({
            "harness": "codex",
            "name": "helper-two",
            "reason": "No initial prompt"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let req2_id = req2["id"].as_str().unwrap().to_owned();

    let req3: Value = http
        .post(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .json(&json!({
            "harness": "codex",
            "name": "rejected-three",
            "reason": "Not needed"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let req3_id = req3["id"].as_str().unwrap().to_owned();

    let agent_list: Value = http
        .get(format!("{url}/fed/v1/agent/spawn-requests"))
        .bearer_auth(&alpha_claim.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent_list.as_array().unwrap().len(), 3);

    let agent_one: Value = http
        .get(format!("{url}/fed/v1/agent/spawn-requests/{req1_id}"))
        .bearer_auth(&alpha_claim.agent_token)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent_one["requestedName"], "auditor-one");

    let studio_list: Value = http
        .get(format!("{url}/fed/v1/studio/spawn-requests"))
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
    assert_eq!(studio_list.as_array().unwrap().len(), 3);

    // Finish requester turn so wake notifications can queue cleanly on idle mailbox
    for (seq_i, c) in [(0, &alpha_claim), (0, &beta_claim)] {
        worker_client
            .checkpoint(
                c.attempt_id,
                &CheckpointRequest::Running {
                    checkpoint_seq: seq_i,
                    lease_seconds: 60,
                    acked_steer_seq: 0,
                    session_id: c.harness_binding.session_id.clone(),
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                },
            )
            .await
            .unwrap();
        worker_client
            .checkpoint(
                c.attempt_id,
                &CheckpointRequest::Completed {
                    checkpoint_seq: seq_i + 1,
                    acked_steer_seq: 0,
                    harness_binding: HarnessBinding {
                        session_id: "sid-init".into(),
                        harness: "codex".into(),
                        worker_id: "w-codex".into(),
                        permission: "workspace-write".into(),
                    },
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                    final_text: "Done".into(),
                    summary: "Done".into(),
                },
            )
            .await
            .unwrap();
    }

    // 6a. Approve req1 (with initial_prompt) -> spawns auditor-one & wakes it immediately without Mail Gate hold
    let dec1: Value = http
        .post(format!("{url}/fed/v1/studio/spawn-requests/{req1_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "action": "approve" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec1["spawnRequest"]["status"], "approved");
    let spawned1 = dec1["spawnRequest"]["spawnedAgentAddress"].as_str().unwrap().to_owned();
    assert_eq!(dec1["agent"]["originThreadId"], thread_a);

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
        .unwrap_or_else(|| {
            panic!("spawned child with initial_prompt must wake immediately; dec1={dec1:#}")
        });
    assert_eq!(child_claim.input_snapshot.target_address.as_canonical(), spawned1);

    // 6b. Approve req2 (no initial_prompt) -> spawns helper-two & wakes alpha_agent
    let dec2: Value = http
        .post(format!("{url}/fed/v1/studio/spawn-requests/{req2_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "action": "approve" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec2["spawnRequest"]["status"], "approved");
    assert_eq!(dec2["agent"]["originThreadId"], thread_a);

    let req_wake1 = worker_client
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
        .expect("requester alpha_agent should wake when spawn-only request approved");
    assert_eq!(req_wake1.input_snapshot.target_address.as_canonical(), alpha_addr);

    // Finish wake turn before rejecting req3
    worker_client
        .checkpoint(
            req_wake1.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: req_wake1.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker_client
        .checkpoint(
            req_wake1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: req_wake1.harness_binding.session_id.clone(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Noted".into(),
                summary: "Noted".into(),
            },
        )
        .await
        .unwrap();

    // 6c. Reject req3 -> marks rejected and wakes alpha_agent
    let dec3: Value = http
        .post(format!("{url}/fed/v1/studio/spawn-requests/{req3_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "action": "reject", "note": "use existing worker" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dec3["spawnRequest"]["status"], "rejected");

    let req_wake2 = worker_client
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
        .expect("requester alpha_agent should wake on rejection");
    assert_eq!(req_wake2.input_snapshot.target_address.as_canonical(), alpha_addr);

    // 7. Archive / Unarchive / Delete lifecycle for spawned agents
    let arch_resp = http
        .post(format!("{url}/fed/v1/studio/agents/{spawned1}/archive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(arch_resp.status().as_u16(), 200);

    let unarch_resp = http
        .post(format!("{url}/fed/v1/studio/agents/{spawned1}/unarchive"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(unarch_resp.status().as_u16(), 200);
    let unarch_json: Value = unarch_resp.json().await.unwrap();
    assert_eq!(unarch_json["archived"], false);

    let del_resp = http
        .delete(format!("{url}/fed/v1/studio/agents/{spawned1}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert!(del_resp.status().is_success());

    let _ = alice;
    for h in handles {
        h.abort();
    }
}
