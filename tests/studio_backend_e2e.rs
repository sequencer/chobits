//! Comprehensive v2 Studio backend E2E tests covering `docs/server-spec.md` §7 & §9.3:
//! - Projects, Wikis, member eviction cascade, unassigned Thread privacy, closed Thread guard,
//!   local-only ThreadParticipant / summary_agent enforcement, and personal sidebar RBAC.
//! - `openat2` workspace containment, non-executing `git/status` (symlink `.git` rejection),
//!   and `misaka-file://` ingestion on Studio posts + completed `/checkpoint`.
//! - Admission-time `select_and_consume_thread_context` (`<= 50` posts / `<= 64 KiB` cap),
//!   branch-scoped lazy context holds, gate-filtered
//!   `agent_token` Thread `GET`, `ParticipantEvicted` cancellation, `[NO_REPLY]` opt-out,
//!   and `max_agent_hop_depth` autonomous cycle termination.
//! - Live Studio SSE (`/fed/v1/studio/events` `hello`, `run_updated`, `run_frames`, and
//!   per-subscriber `"read"` filter) + fenced `/fed/v1/mcp/{attempt_id}` `misaka_thread_context`.

use ed25519_dalek::{Signer, SigningKey};
use misakas::config::DeploymentMode;
use misakas::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use misakas::federation::peering::AgentAccessDecision;
use misakas::federation::types::{
    Address, AgentPolicyRule, CheckpointRequest, ClaimTurnRequest, ClaimedTurn, CorrespondentKind,
    FedError, HarnessBinding, WorkerStatusEvent,
};
use misakas::federation::worker_api::TurnFramesResponse;
use misakas::federation::{FederationEngine, SiteConfig};
use misakas::spiffe::SpiffeSvidSource;
use misakas::worker::{WorkerClient, build_turn_prompt};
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
    let spiffe_uri = format!("spiffe://misakas.test/site/{site_id}");

    let alg_ed25519 = der_seq(&[&der_tlv(0x06, &[0x2b, 0x65, 0x70])]);
    let ca_name = rdn_cn("misakas-e2e-ca");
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
        .mode(DeploymentMode::Local)
        .build();
    mutate(&mut cfg);
    let engine = FederationEngine::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = misakas::federation::http::routes(engine.clone());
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
        .mode(DeploymentMode::Federation)
        .spiffe_svid(Some(svid))
        .spiffe_trust_domains(vec!["misakas.test".into()])
        .auth_proxy_token(Some("proxy-secret".into()))
        .worker_token(Some("worker-secret".into()))
        .build();
    mutate(&mut cfg);
    let engine = FederationEngine::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = misakas::federation::http::local_routes(engine.clone());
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
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "studio-a", 1, |cfg| {
        cfg.admins = vec!["admin@studio-a~*".into()];
    })
    .await;
    let http = reqwest::Client::new();

    async fn map_user(http: &reqwest::Client, url: &str, issuer: &str, subject: &str, name: &str) -> Address {
        let v: Value = http
            .post(format!("{url}/fed/v1/users/map"))
            .header("x-misakas-proxy-token", "proxy-secret")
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
    let alice = map_user(&http, &url, "idp", "sub-alice", "alice").await;
    let bob = map_user(&http, &url, "idp", "sub-bob", "bob").await;

    // 1. Alice creates a project with Bob as `read` member + creates a Wiki page.
    let proj_resp: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-misakas-proxy-token", "proxy-secret")
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Chip Core",
            "description": "RISC-V verification",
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
    let proj_id = proj_resp["project"]["id"].as_str().unwrap().to_owned();

    // Another human Charlie (not in project) CANNOT see Alice's project wikis!
    let _charlie = map_user(&http, &url, "idp", "sub-charlie", "charlie").await;
    http.put(format!("{url}/fed/v1/projects/{proj_id}/wiki/arch"))
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
    .header("x-misakas-proxy-token", "proxy-secret")
    .header("x-auth-issuer", "idp")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert_eq!(
        http.get(format!("{url}/fed/v1/threads/{th_proj_id}"))
            .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
// Test 2: Workspace `openat2`, Non-Executing Git Status & `misaka-file://` Posts
// ============================================================================

#[tokio::test]
async fn e2e_studio_workspace_openat2_non_executing_git_and_misaka_file_posts() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "laptop", |_| {}).await;
    let http = reqwest::Client::new();

    let th: Value = http
        .post(format!("{url}/fed/v1/threads"))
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

    // `misaka-file://` on Studio post: rewrites valid workspace file, skips code spans/blocks, preserves Idempotency-Key!
    let post_body = json!({
        "body": "Check misaka-file://src/lib.rs and skip `misaka-file://src/lib.rs` in code"
    });
    let p1: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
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
            .contains("misaka-blob://sha256/")
    );
    assert!(
        p1_post["body"]
            .as_str()
            .unwrap()
            .contains("`misaka-file://src/lib.rs`")
    );
    assert_eq!(p1_post["attachments"].as_array().unwrap().len(), 1);

    // Same Idempotency-Key + raw body replays cleanly even after misaka-file:// rewriting!
    let p1_replay: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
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
        cfg.admins = vec!["admin@ctx-site~*".into()];
        cfg.max_agent_hop_depth = 2;
    })
    .await;
    let http = reqwest::Client::new();

    let admin = engine
        .ensure_human_user("idp", "sub-admin", "admin", "Admin")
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
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("helper".into()),
                display_name: Some("Helper".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                harness_config: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "helper@ctx-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![alice.address.as_canonical()],
                    hold: vec![bob_hold.address.as_canonical()],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: false,
                    unmatched_action: "reject".into(),
                }),
            },
            None,
        )
        .await
        .unwrap();
    let helper_addr: Address = agent_dto.address.parse().unwrap();

    // Create a shared project for Alice & Bob.
    let proj_resp: Value = http
        .post(format!("{url}/fed/v1/projects"))
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
    //    The unrelated post may need independent review but cannot block other branches.
    let bob_post: Value = http
        .post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-misakas-proxy-token", "proxy-secret")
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
            .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
    // Alice depends on Bob, but her own allowed reply must never require a second approval.
    let reply_seq = alice_wake["thread"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|it| it["seq"].as_i64())
        .max()
        .unwrap();
    for (seq, stage) in [(bob_wake_seq, "held"), (reply_seq, "waiting")] {
        assert!(
            alice_wake["thread"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|it| { it["triggeredBySeq"] == seq && it["deliveryStage"] == stage })
        );
    }
    let pending = engine.list_holds(&admin, Some("pending")).await.unwrap();
    assert_eq!(pending.len(), 1);
    let root = &pending[0];
    assert_eq!(root.thread_post_seq, Some(bob_wake_seq));
    engine
        .decide_hold(
            &admin,
            root.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: root.revision,
                content_hash: root.content_hash.clone(),
                recipients_hash: root.recipients_hash.clone(),
                attachments_hash: root.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();

    // Reject the optional background hold separately from the real reply chain.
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
    assert_eq!(
        c2.input_snapshot.payload.metadata["studio_post_seq"],
        bob_wake_seq
    );
    assert!(
        !c2.input_snapshot
            .thread_context
            .iter()
            .any(|p| p.seq == reply_seq as u64 || p.seq == bob_seq as u64)
    );

    // Gate-filtered agent Thread read via agent_token: a fresh unapproved Hold-tier post by Bob MUST be filtered out!
    http.post(format!("{url}/fed/v1/threads/{thread_id}/posts"))
        .header("x-misakas-proxy-token", "proxy-secret")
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

    // The allowed reply is now independently actionable. Omitted posts survived
    // the previous snapshot cap, and the unrelated new lazy hold does not block it.
    let reply = worker_client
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
        .expect("queued human reply");
    assert_eq!(
        reply.input_snapshot.payload.metadata["studio_post_seq"],
        reply_seq
    );
    assert!(
        reply
            .input_snapshot
            .thread_context
            .iter()
            .any(|p| p.body == "Delta note 0")
    );
    assert!(
        !reply
            .input_snapshot
            .thread_context
            .iter()
            .any(|p| p.body.contains("Bob unapproved"))
    );
    finish_mailbox_turn(&worker_client, &reply, "[NO_REPLY]").await;

    // Test max_agent_hop_depth = 2 with two 'auto' agents:
    let a1 = engine
        .spawn_studio_agent(
            &admin,
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("hop-a".into()),
                display_name: Some("Hop A".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                origin_thread_id: None,
                harness_config: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "hop-a@ctx-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@ctx-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap()
        .address;
    let a2 = engine
        .spawn_studio_agent(
            &admin,
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("hop-b".into()),
                display_name: Some("Hop B".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: None,
                origin_thread_id: None,
                harness_config: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "hop-b@ctx-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@ctx-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap()
        .address;

    let th_hop: Value = http
        .post(format!("{url}/fed/v1/threads"))
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
    .header("x-misakas-proxy-token", "proxy-secret")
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
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "sse-site", 3, |cfg| {
        cfg.admins = vec!["admin@sse-site~*".into()];
    })
    .await;
    let http = reqwest::Client::new();

    let admin = engine
        .ensure_human_user("idp", "sub-admin", "admin", "Admin")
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
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("planner".into()),
                display_name: Some("Planner".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                harness_config: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "planner@sse-site".into(),
                    access_mode: "local".into(),
                    allow: vec!["*@sse-site~*".into()],
                    hold: vec![],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "allow".into(),
                }),
            },
            None,
        )
        .await
        .unwrap();

    // Open SSE stream as Bob (non-admin, NOT in Alice's private thread!).
    let mut sse_bob = http
        .get(format!("{url}/fed/v1/studio/events"))
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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

    // Verify `build_turn_prompt` includes `[Wake-up Context]` & `wake_link`, legacy unauthenticated
    // `/fed/v1/mcp/{attempt_id}` is unmounted (404), and `claimed.agent_token` reads the Thread.
    let prompt = build_turn_prompt(&url, &claimed);
    let expected_wake_link = format!("misaka-thread://sse-site/{thread_id}#post-1");
    assert!(prompt.contains("[Wake-up Context]"), "{prompt}");
    assert!(prompt.contains(&expected_wake_link), "{prompt}");
    let mcp_status = http
        .post(format!("{url}/fed/v1/mcp/{}", claimed.attempt_id))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "misaka_thread_context",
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

    // Bob MUST NOT receive any event for Alice's private thread!
    assert!(
        tokio::time::timeout(Duration::from_millis(250), sse_bob.chunk())
            .await
            .is_err(),
        "Bob must NOT receive events from Alice's private thread"
    );

    let frames: TurnFramesResponse = http
        .get(format!("{url}/fed/v1/turns/{}/frames", claimed.turn_id))
        .header("x-misakas-proxy-token", "proxy-secret")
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
        .header("x-misakas-proxy-token", "proxy-secret")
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
async fn e2e_studio_name_at_site_mention_wakes_agent_and_ignores_emails() {
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |_| {}).await;
    let http = reqwest::Client::new();

    let owner = engine.resolve_or_seed_local_owner().await.unwrap();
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
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("agy-delta-302".into()),
                display_name: Some("Delta".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                harness_config: None,
                initial_policy: None,
            },
            None,
        )
        .await
        .unwrap();

    // 1. Plain email / bare address without leading `@` must NOT match or wake.
    let no_wake_th: Value = http
        .post(format!("{url}/fed/v1/threads"))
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
    let owner = engine.resolve_or_seed_local_owner().await.unwrap();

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
            misakas::federation::studio_store::SpawnAgentReq {
                name: Some("agy-status".into()),
                display_name: Some("Agy Status".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("full-access".into()),
                origin_thread_id: None,
                harness_config: None,
                initial_policy: None,
            },
            None,
        )
        .await
        .unwrap();

    let mut sse = http
        .get(format!("{url}/fed/v1/studio/events"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let th_res: Value = http
        .post(format!("{url}/fed/v1/threads"))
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

    let worker_client = WorkerClient::new(&url, None).unwrap();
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

    worker_client
        .checkpoint(
            claimed.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-status-1".into(),
                raw_frames: vec![],
                status_events: vec![WorkerStatusEvent {
                    id: Some("agy-step-1".into()),
                    kind: "tool".into(),
                    status: Some("running".into()),
                    label: "run_command".into(),
                    detail: "cargo test".into(),
                    time: "2026-12-17T12:00:01Z".into(),
                    duration_ms: None,
                }],
                usage: Some(misakas::federation::types::WorkerUsageMetrics {
                    input_tokens: 1200,
                    cached_input_tokens: 4800,
                    output_tokens: 180,
                    reasoning_tokens: 40,
                    context_used_tokens: 6180,
                    context_limit_tokens: 200_000,
                    cost_usd: 0.015,
                    tokens_per_sec: Some(42.5),
                }),
            },
        )
        .await
        .unwrap();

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
                usage: Some(misakas::federation::types::WorkerUsageMetrics {
                    input_tokens: 1500,
                    cached_input_tokens: 5200,
                    output_tokens: 340,
                    reasoning_tokens: 80,
                    context_used_tokens: 7040,
                    context_limit_tokens: 200_000,
                    cost_usd: 0.024,
                    tokens_per_sec: Some(55.0),
                }),
                final_text: "All tests passed.".into(),
                summary: "Done".into(),
            },
        )
        .await
        .unwrap();

    let th_after: Value = http
        .get(format!("{url}/fed/v1/threads/{thread_id}"))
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
    assert_eq!(done_run["usage"]["cachedInputTokens"], 5200);
    assert_eq!(done_run["usage"]["outputTokens"], 340);
    assert_eq!(done_run["usage"]["contextUsedTokens"], 7040);
    assert_eq!(done_run["usage"]["contextLimitTokens"], 200_000);

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_studio_static_cache_and_asset_version_reload() {
    let tmp = tempfile::TempDir::new().unwrap();
    let dist_dir = tmp.path().join("studio-dist");
    let assets_dir = dist_dir.join("assets");
    std::fs::create_dir_all(&assets_dir).unwrap();
    let index_path = dist_dir.join("index.html");
    let index_v1 = b"<!doctype html><html><script type=\"module\" src=\"/assets/index-v1.js\"></script></html>";
    std::fs::write(&index_path, index_v1).unwrap();
    std::fs::write(assets_dir.join("index-v1.js"), b"export const v = 1;").unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let url = format!("http://{addr}");
    let state_dir = tmp.path().join("cache-state");
    let cfg = SiteConfig::builder()
        .site_id("local")
        .endpoint(url.clone())
        .database_url(tmp.path().join("cache.db").to_string_lossy().into_owned())
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .worker_token(Some("worker-secret".into()))
        .build();
    let engine = FederationEngine::open(cfg).await.unwrap();
    engine.set_studio_index_path(index_path.clone());

    let mut handles = engine.spawn_background_tasks();
    let router = misakas::federation::http::local_routes(engine.clone())
        .fallback_service(misakas::federation::http::studio_dist_router(
            dist_dir.clone(),
            index_path.clone(),
        ));
    handles.push(tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    }));

    let http = reqwest::Client::new();
    let expected_v1 = misakas::federation::hash_asset_bytes(index_v1);

    // 1. GET / with Nix-style epoch If-Modified-Since must return 200 OK (never 304) with no-store.
    let root_v1 = http
        .get(format!("{url}/"))
        .header("if-modified-since", "Thu, 01 Jan 1970 00:00:01 GMT")
        .send()
        .await
        .unwrap();
    assert_eq!(root_v1.status(), reqwest::StatusCode::OK);
    assert_eq!(
        root_v1
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-cache, no-store, must-revalidate")
    );
    assert!(root_v1.headers().get("last-modified").is_none());
    assert_eq!(
        root_v1.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{expected_v1}\"").as_str())
    );
    assert_eq!(root_v1.bytes().await.unwrap().as_ref(), index_v1);

    // 2. Bootstrap & SSE hello both advertise studioAssetVersion matching index.html.
    let boot_v1: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot_v1["studioAssetVersion"], expected_v1);

    let mut sse_v1 = http
        .get(format!("{url}/fed/v1/studio/events"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut hello_buf_v1 = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while !hello_buf_v1.contains(&expected_v1) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_v1.chunk()).await
        {
            hello_buf_v1.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        hello_buf_v1.contains("event: hello") && hello_buf_v1.contains(&expected_v1),
        "SSE hello must carry studioAssetVersion v1: {hello_buf_v1}"
    );
    drop(sse_v1);

    // 3. Simulate a Studio bundle update and verify index.html, bootstrap, and SSE hello all update.
    let index_v2 = b"<!doctype html><html><script type=\"module\" src=\"/assets/index-v2.js\"></script></html>";
    std::fs::write(&index_path, index_v2).unwrap();
    let expected_v2 = misakas::federation::hash_asset_bytes(index_v2);
    assert_ne!(expected_v1, expected_v2);

    let root_v2 = http
        .get(format!("{url}/"))
        .header("if-modified-since", "Thu, 01 Jan 1970 00:00:01 GMT")
        .send()
        .await
        .unwrap();
    assert_eq!(root_v2.status(), reqwest::StatusCode::OK);
    assert_eq!(
        root_v2.headers().get("etag").and_then(|v| v.to_str().ok()),
        Some(format!("\"{expected_v2}\"").as_str())
    );
    assert_eq!(root_v2.bytes().await.unwrap().as_ref(), index_v2);

    let boot_v2: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(boot_v2["studioAssetVersion"], expected_v2);

    let mut sse_v2 = http
        .get(format!("{url}/fed/v1/studio/events"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut hello_buf_v2 = String::new();
    let deadline2 = tokio::time::Instant::now() + Duration::from_secs(3);
    while !hello_buf_v2.contains(&expected_v2) && tokio::time::Instant::now() < deadline2 {
        if let Ok(Ok(Some(chunk))) =
            tokio::time::timeout(Duration::from_millis(400), sse_v2.chunk()).await
        {
            hello_buf_v2.push_str(&String::from_utf8_lossy(&chunk));
        }
    }
    assert!(
        hello_buf_v2.contains("event: hello") && hello_buf_v2.contains(&expected_v2),
        "SSE hello must carry studioAssetVersion v2: {hello_buf_v2}"
    );

    for h in handles {
        h.abort();
    }
}

#[path = "studio_backend_e2e/harness_control.rs"]
mod harness_control;

async fn finish_mailbox_turn(worker: &WorkerClient, turn: &ClaimedTurn, text: &str) {
    let session_id = turn.harness_binding.session_id.clone();
    worker
        .checkpoint(
            turn.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    worker
        .checkpoint(
            turn.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: if session_id.is_empty() {
                        Uuid::new_v4().to_string()
                    } else {
                        session_id
                    },
                    harness: "codex".into(),
                    worker_id: "w".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: text.into(),
                summary: text.into(),
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn busy_mailbox_preserves_direct_requests_and_batches_only_passive_peers() {
    use misakas::federation::studio_store::{
        SpawnAgentReq, SubmitPostReq, UpdateParticipantReq, UpdateProjectReq,
    };
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "local", 9, |cfg| {
        cfg.admins = vec!["owner@local~*".into(), "other@local~*".into()];
    })
    .await;
    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    let other = engine
        .ensure_human_user("idp", "sub-other", "other", "Other")
        .await
        .unwrap();
    let service = Address::new("codex", "local").unwrap();
    engine
        .register_correspondent(
            &service,
            CorrespondentKind::Service,
            "Codex",
            json!({"harness":"codex","permission":"workspace-write"}),
            false,
            false,
        )
        .await
        .unwrap();
    let mut agents = Vec::new();
    for name in ["reader", "writer", "review"] {
        let mut req = SpawnAgentReq {
            name: Some(name.into()),
            worker_address: service.as_canonical(),
            sandbox_mode: Some("workspace-write".into()),
            ..Default::default()
        };
        if name == "review" {
            req.initial_policy = Some(AgentPolicyRule {
                agent_address: "review@local".into(),
                access_mode: "local".into(),
                allow: vec![],
                hold: vec![],
                approvers: vec![owner.address.as_canonical()],
                sharable: false,
                unmatched_action: "hold".into(),
            });
        }
        agents.push(
            engine
                .spawn_studio_agent(&owner, req, None)
                .await
                .unwrap()
                .address,
        );
    }
    let [reader, writer, review] = agents.as_slice() else {
        unreachable!()
    };
    let project = engine
        .create_studio_project(
            &owner,
            serde_json::from_value(json!({
                "name": "Local coordination"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    assert!(!project.trust_local_peers);
    let grant = UpdateProjectReq {
        trust_local_peers: Some(true),
        ..Default::default()
    };
    assert!(matches!(
        engine
            .update_studio_project(&other, &project.id, grant.clone())
            .await,
        Err(FedError::Forbidden(_))
    ));
    let project = engine
        .update_studio_project(&owner, &project.id, grant)
        .await
        .unwrap();
    assert!(project.trust_local_peers);
    let thread = engine
        .create_studio_thread(
            &owner,
            serde_json::from_value(json!({
                "projectId": project.id, "prompt": format!("@{reader} @{writer} begin")
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    engine
        .update_studio_participant(
            &owner,
            &thread.id,
            UpdateParticipantReq {
                address: reader.clone(),
                subscribed: Some(true),
                trigger_policy: Some("auto".into()),
            },
        )
        .await
        .unwrap();
    let worker = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let claim = ClaimTurnRequest {
        worker_id: "w".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: false,
        lease_seconds: 120,
        wait_ms: 0,
    };
    let mut busy = worker.claim(&claim).await.unwrap().unwrap();
    let mut author = worker.claim(&claim).await.unwrap().unwrap();
    if busy.conversation_address.as_canonical() != *reader {
        std::mem::swap(&mut busy, &mut author);
    }
    assert_eq!(author.conversation_address.as_canonical(), *writer);
    finish_mailbox_turn(&worker, &author, "passive one").await;
    for reply in ["passive two".to_owned(), format!("@{reader} please verify")] {
        engine
            .submit_studio_post(
                &owner,
                &thread.id,
                SubmitPostReq {
                    body: format!("@{writer} report"),
                    skipped_agents: vec![reader.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let author = worker.claim(&claim).await.unwrap().unwrap();
        finish_mailbox_turn(&worker, &author, &reply).await;
    }
    // #7 is a human correction without a mention. #8 depends on #7 while the agent is busy.
    for (body, parent) in [("human correction", None), ("human follow-up", Some(7))] {
        engine
            .submit_studio_post(
                &owner,
                &thread.id,
                SubmitPostReq {
                    body: body.into(),
                    in_reply_to: parent,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
    }
    assert!(
        engine
            .list_holds(&owner, Some("pending"))
            .await
            .unwrap()
            .is_empty()
    );
    finish_mailbox_turn(&worker, &busy, "[NO_REPLY]").await;
    let correction = worker.claim(&claim).await.unwrap().unwrap();
    assert_eq!(correction.input_snapshot.payload.text, "human correction");
    let context = &correction.input_snapshot.thread_context;
    assert!(context.iter().any(|p| p.body == "passive one"));
    assert!(context.iter().any(|p| p.body == "passive two"));
    assert!(context.iter().any(|p| p.body.contains("please verify")));
    assert!(!context.iter().any(|p| p.body.contains("follow-up")));
    finish_mailbox_turn(&worker, &correction, "[NO_REPLY]").await;
    let follow = worker.claim(&claim).await.unwrap().unwrap();
    assert_eq!(follow.input_snapshot.payload.text, "human follow-up");
    finish_mailbox_turn(&worker, &follow, "[NO_REPLY]").await;
    assert!(worker.claim(&claim).await.unwrap().is_none());
    let history =
        serde_json::to_value(engine.get_studio_thread(&owner, &thread.id).await.unwrap()).unwrap();
    let batched = history["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|it| {
            it["summary"]
                .as_str()
                .is_some_and(|s| s.contains(&correction.turn_id.to_string()))
        })
        .count();
    assert_eq!(batched, 3);

    engine
        .update_studio_participant(
            &owner,
            &thread.id,
            UpdateParticipantReq {
                address: reader.clone(),
                subscribed: Some(true),
                trigger_policy: Some("human".into()),
            },
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{writer} update"),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    for _ in 0..2 {
        let next = worker.claim(&claim).await.unwrap().unwrap();
        assert!(next.input_snapshot.payload.text.contains("update"));
        let text = if next.conversation_address.as_canonical() == *reader {
            "[NO_REPLY]"
        } else {
            "peer progress"
        };
        finish_mailbox_turn(&worker, &next, text).await;
    }
    assert!(worker.claim(&claim).await.unwrap().is_none());

    // Only a peer's plain-text wake qualifies. Human mail and the disabled case stay held.
    let scoped = engine
        .create_studio_thread(
            &owner,
            serde_json::from_value(json!({
                "projectId": project.id, "prompt": format!("@{writer} @{review} begin")
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let holds = engine.list_holds(&owner, Some("pending")).await.unwrap();
    assert_eq!(holds.len(), 1);
    let author = worker.claim(&claim).await.unwrap().unwrap();
    finish_mailbox_turn(&worker, &author, &format!("@{review} review this")).await;
    assert_eq!(
        engine
            .list_holds(&owner, Some("pending"))
            .await
            .unwrap()
            .len(),
        1
    );
    let h = &holds[0];
    engine
        .decide_hold(
            &owner,
            h.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Reject,
                revision: h.revision,
                content_hash: h.content_hash.clone(),
                recipients_hash: h.recipients_hash.clone(),
                attachments_hash: h.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();
    assert!(
        worker.claim(&claim).await.unwrap().is_none(),
        "rejected ancestor must cancel its dependent"
    );
    for enabled in [true, false] {
        engine
            .update_studio_project(
                &owner,
                &project.id,
                UpdateProjectReq {
                    trust_local_peers: Some(enabled),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine
            .submit_studio_post(
                &owner,
                &scoped.id,
                SubmitPostReq {
                    body: format!("@{writer} next"),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let author = worker.claim(&claim).await.unwrap().unwrap();
        finish_mailbox_turn(&worker, &author, &format!("@{review} next review")).await;
        let held = engine.list_holds(&owner, Some("pending")).await.unwrap();
        if enabled {
            // Only the human parent needs approval. An opted-in peer may not
            // launder its unapproved parent into the reviewer's context.
            assert_eq!(held.len(), 1);
            let parent = &held[0];
            assert_eq!(parent.thread_post_seq, Some(3));
            assert!(parent.pending_request_id.is_none());
            assert!(worker.claim(&claim).await.unwrap().is_none());
            engine
                .decide_hold(
                    &owner,
                    parent.id,
                    HoldDecisionRequest {
                        action: HoldDecisionAction::Release,
                        revision: parent.revision,
                        content_hash: parent.content_hash.clone(),
                        recipients_hash: parent.recipients_hash.clone(),
                        attachments_hash: parent.attachments_hash.clone(),
                        grant_policy: None,
                        confirm_ancestor_approval: false,
                        confirmed_ancestor_holds: vec![],
                        confirm_rejected_ancestors: false,
                    },
                )
                .await
                .unwrap();
            let review_turn = worker.claim(&claim).await.unwrap().unwrap();
            assert_eq!(review_turn.conversation_address.as_canonical(), *review);
            finish_mailbox_turn(&worker, &review_turn, "[NO_REPLY]").await;
        } else {
            assert_eq!(held.len(), 1);
            assert!(held[0].pending_request_id.is_some());
            assert_eq!(held[0].thread_post_seq, Some(6));
            assert!(worker.claim(&claim).await.unwrap().is_none());
        }
    }
    // Explicit holds name the real post author, even when the transport uses
    // an allowed owner and project trust is enabled.
    engine
        .update_studio_project(
            &owner,
            &project.id,
            UpdateProjectReq {
                trust_local_peers: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: reader.clone(),
            access_mode: "local".into(),
            allow: vec![owner.address.as_canonical()],
            hold: vec![writer.clone()],
            approvers: vec![owner.address.as_canonical()],
            sharable: false,
            unmatched_action: "allow".into(),
        })
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{writer} direct review"),
                skipped_agents: vec![reader.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let caller = worker.claim(&claim).await.unwrap().unwrap();
    finish_mailbox_turn(&worker, &caller, &format!("@{reader} review")).await;
    assert!(
        engine
            .list_holds(&owner, Some("pending"))
            .await
            .unwrap()
            .iter()
            .any(|h| h.target_address.as_canonical() == *reader && h.pending_request_id.is_some())
    );
    assert!(worker.claim(&claim).await.unwrap().is_none());

    for handle in handles {
        handle.abort();
    }
}

#[tokio::test]
async fn peer_mentions_batch_without_blocking_human_overrides_or_poisoning_cancelled_ancestors() {
    use misakas::federation::studio_store::{
        SpawnAgentReq, SubmitPostReq, UpdateParticipantReq, UpdateProjectReq,
    };
    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_fed_site(tmp.path(), "local", 11, |cfg| {
        cfg.admins = vec!["owner@local~*".into()];
    })
    .await;
    let owner = engine
        .ensure_human_user("idp", "sub-owner", "owner", "Owner")
        .await
        .unwrap();
    let service = Address::new("codex", "local").unwrap();
    engine
        .register_correspondent(
            &service,
            CorrespondentKind::Service,
            "Codex",
            json!({"harness":"codex","permission":"workspace-write"}),
            false,
            false,
        )
        .await
        .unwrap();

    let project = engine
        .create_studio_project(
            &owner,
            serde_json::from_value(json!({ "name": "Swarm" })).unwrap(),
        )
        .await
        .unwrap();
    let project = engine
        .update_studio_project(
            &owner,
            &project.id,
            UpdateProjectReq {
                trust_local_peers: Some(true),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let writer = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                worker_address: service.as_canonical(),
                name: Some("writer".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
        .address;
    let reviewer = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                worker_address: service.as_canonical(),
                name: Some("reviewer".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
        .address;
    // Reviewer defaults to hold unmatched senders, so peer mentions rely on `trustLocalPeers`.
    engine
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: reviewer.clone(),
            access_mode: "local".into(),
            allow: vec![owner.address.as_canonical()],
            hold: vec![],
            approvers: vec![owner.address.as_canonical()],
            sharable: false,
            unmatched_action: "hold".into(),
        })
        .await
        .unwrap();

    let thread = engine
        .create_studio_thread(
            &owner,
            serde_json::from_value(json!({
                "projectId": project.id,
                "prompt": format!("@{writer} @{reviewer} kickoff")
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    for addr in [&writer, &reviewer] {
        engine
            .update_studio_participant(
                &owner,
                &thread.id,
                UpdateParticipantReq {
                    address: addr.clone(),
                    subscribed: Some(true),
                    trigger_policy: Some("mention".into()),
                },
            )
            .await
            .unwrap();
    }

    let worker = WorkerClient::new(&url, Some("worker-secret".into())).unwrap();
    let claim = ClaimTurnRequest {
        worker_id: "w".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: false,
        lease_seconds: 120,
        wait_ms: 0,
    };

    // 1. Hold reviewer busy while writer sends 3 chained peer @mentions under trustLocalPeers.
    let mut rev_busy = worker.claim(&claim).await.unwrap().unwrap();
    let mut wr_turn = worker.claim(&claim).await.unwrap().unwrap();
    if rev_busy.conversation_address.as_canonical() != reviewer {
        std::mem::swap(&mut rev_busy, &mut wr_turn);
    }
    finish_mailbox_turn(&worker, &wr_turn, &format!("@{reviewer} batch one")).await;
    for msg in ["batch two", "batch three"] {
        engine
            .submit_studio_post(
                &owner,
                &thread.id,
                SubmitPostReq {
                    body: format!("@{writer} next"),
                    skipped_agents: vec![reviewer.clone()],
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let t = worker.claim(&claim).await.unwrap().unwrap();
        finish_mailbox_turn(&worker, &t, &format!("@{reviewer} {msg}")).await;
    }

    // Finish busy turn -> reviewer should get ONE batched turn with newest mention ("batch three")
    // as primary and earlier peer mentions ("batch one", "batch two") in chronological context.
    finish_mailbox_turn(&worker, &rev_busy, "[NO_REPLY]").await;
    let rev_batched = worker.claim(&claim).await.unwrap().unwrap();
    assert_eq!(rev_batched.conversation_address.as_canonical(), reviewer);
    assert!(
        rev_batched.input_snapshot.payload.text.contains("batch three"),
        "expected newest peer mention as primary, got: {}",
        rev_batched.input_snapshot.payload.text
    );
    let ctx_bodies: Vec<&str> = rev_batched
        .input_snapshot
        .thread_context
        .iter()
        .map(|p| p.body.as_str())
        .collect();
    assert!(ctx_bodies.iter().any(|b| b.contains("batch one")));
    assert!(ctx_bodies.iter().any(|b| b.contains("batch two")));
    finish_mailbox_turn(&worker, &rev_batched, "[NO_REPLY]").await;
    assert!(
        worker.claim(&claim).await.unwrap().is_none(),
        "earlier batched peer mentions must settle without extra serial turns"
    );

    // 2. Human override replying directly to a queued peer @mention must NOT be blocked behind it.
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{reviewer} start long review"),
                skipped_agents: vec![writer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let rev_busy2 = worker.claim(&claim).await.unwrap().unwrap();
    assert_eq!(rev_busy2.conversation_address.as_canonical(), reviewer);

    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{writer} produce peer ping"),
                skipped_agents: vec![reviewer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let wr2 = worker.claim(&claim).await.unwrap().unwrap();
    finish_mailbox_turn(&worker, &wr2, &format!("@{reviewer} queued peer ping")).await;

    let td = engine.get_studio_thread(&owner, &thread.id).await.unwrap();
    let peer_ping_seq = td
        .items
        .iter()
        .filter_map(|it| match it {
            misakas::federation::studio_store::ThreadTimelineItemDto::Post(p)
                if p.body.contains("queued peer ping") =>
            {
                Some(p.seq)
            }
            _ => None,
        })
        .last()
        .unwrap();

    // Human replies to the queued peer ping!
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{reviewer} urgent human override"),
                in_reply_to: Some(peer_ping_seq),
                skipped_agents: vec![writer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    finish_mailbox_turn(&worker, &rev_busy2, "[NO_REPLY]").await;

    let human_first = worker.claim(&claim).await.unwrap().unwrap();
    assert!(
        human_first
            .input_snapshot
            .payload
            .text
            .contains("urgent human override"),
        "human reply to a batchable waiting peer wake must not suffer priority inversion, got: {}",
        human_first.input_snapshot.payload.text
    );
    assert!(
        human_first
            .input_snapshot
            .thread_context
            .iter()
            .any(|p| p.body.contains("queued peer ping")),
        "queued peer parent should be delivered in context"
    );
    finish_mailbox_turn(&worker, &human_first, "[NO_REPLY]").await;
    assert!(worker.claim(&claim).await.unwrap().is_none());

    // 3. Cancelling a queued wake must NOT poison descendant replies ("Reply ancestor unavailable").
    let td2 = engine.get_studio_thread(&owner, &thread.id).await.unwrap();
    // Hold reviewer busy, enqueue a human post, cancel its run (withdrawn), then reply to it.
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{reviewer} occupy reviewer"),
                skipped_agents: vec![writer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let rev_busy3 = worker.claim(&claim).await.unwrap().unwrap();
    let _ = td2;

    let after_cancel_target = engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{reviewer} cancelled ancestor post"),
                skipped_agents: vec![writer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let (cancel_seq, cancel_run_id) = after_cancel_target
        .items
        .iter()
        .fold((0i64, String::new()), |(seq, rid), it| match it {
            misakas::federation::studio_store::ThreadTimelineItemDto::Post(p)
                if p.body.contains("cancelled ancestor post") =>
            {
                (p.seq, rid)
            }
            misakas::federation::studio_store::ThreadTimelineItemDto::Run(r)
                if r.agent == reviewer && r.triggered_by_seq == seq && seq > 0 =>
            {
                (seq, r.run_id.clone())
            }
            _ => (seq, rid),
        });
    assert!(cancel_seq > 0 && !cancel_run_id.is_empty());
    engine
        .cancel_studio_run(&owner, &thread.id, &cancel_run_id, None)
        .await
        .unwrap();

    // Reply directly to the cancelled ancestor post.
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{reviewer} follow-up after cancel"),
                in_reply_to: Some(cancel_seq),
                skipped_agents: vec![writer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    finish_mailbox_turn(&worker, &rev_busy3, "[NO_REPLY]").await;

    let descendant = worker
        .claim(&claim)
        .await
        .unwrap()
        .expect("descendant of a cancelled/withdrawn wake must NOT be poisoned");
    assert!(
        descendant
            .input_snapshot
            .payload
            .text
            .contains("follow-up after cancel")
    );
    finish_mailbox_turn(&worker, &descendant, "[NO_REPLY]").await;

    for handle in handles {
        handle.abort();
    }
}

#[tokio::test]
async fn managed_replacement_releases_interrupted_studio_turn_without_replay() {
    exercise_studio_worker_replacement(true, false).await;
}

#[tokio::test]
async fn managed_replacement_honors_prior_cancellation() {
    exercise_studio_worker_replacement(true, true).await;
}

#[tokio::test]
async fn unmanaged_replacement_still_requires_operator_reconciliation() {
    exercise_studio_worker_replacement(false, false).await;
}

async fn exercise_studio_worker_replacement(managed: bool, cancel: bool) {
    use misakas::federation::studio_store::{SpawnAgentReq, SubmitPostReq, ThreadTimelineItemDto};
    use misakas::federation::types::TurnOutcome;
    use misakas::federation::worker_api::ReconcileTurnRequest;

    let tmp = tempfile::tempdir().unwrap();
    let (engine, url, handles) = spawn_local_site(tmp.path(), "local", |cfg| {
        cfg.managed_workers = managed;
    })
    .await;
    let owner = engine.resolve_or_seed_local_owner().await.unwrap();
    let service = Address::new("codex", "local").unwrap();
    engine
        .register_correspondent(
            &service,
            CorrespondentKind::Service,
            "Codex",
            json!({"harness":"codex","permission":"workspace-write"}),
            false,
            false,
        )
        .await
        .unwrap();
    let agent = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                worker_address: service.as_canonical(),
                name: Some("writer".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
        .address;
    let peer = engine
        .spawn_studio_agent(
            &owner,
            SpawnAgentReq {
                worker_address: service.as_canonical(),
                name: Some("peer".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap()
        .address;
    let thread = engine
        .create_studio_thread(
            &owner,
            serde_json::from_value(json!({"prompt":format!("@{agent} @{peer} begin")})).unwrap(),
        )
        .await
        .unwrap();
    let worker = WorkerClient::new(&url, None).unwrap();
    let claim = ClaimTurnRequest {
        worker_id: "w".into(),
        worker_instance_id: Uuid::new_v4(),
        harness: "codex".into(),
        supports_steer: false,
        lease_seconds: 30,
        wait_ms: 0,
    };
    let mut busy = worker.claim(&claim).await.unwrap().unwrap();
    let mut author = worker.claim(&claim).await.unwrap().unwrap();
    if busy.conversation_address.as_canonical() != agent {
        std::mem::swap(&mut busy, &mut author);
    }
    // Include a peer notification in the interrupted turn, as in th-18.
    if managed && !cancel {
        finish_mailbox_turn(&worker, &author, &format!("@{agent} peer update")).await;
    } else {
        finish_mailbox_turn(&worker, &author, "[NO_REPLY]").await;
    }
    engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{agent} original work"),
                skipped_agents: vec![peer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    finish_mailbox_turn(&worker, &busy, "[NO_REPLY]").await;
    let first = worker.claim(&claim).await.unwrap().unwrap();
    assert!(first.input_snapshot.payload.text.contains("original work"));
    if managed && !cancel {
        assert!(
            first
                .input_snapshot
                .thread_context
                .iter()
                .any(|p| p.body.contains("peer update"))
        );
    }
    worker
        .checkpoint(
            first.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: first.harness_binding.session_id.clone(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    if cancel {
        engine
            .cancel_turn(&owner, first.turn_id, Default::default())
            .await
            .unwrap();
    }
    // A live owner must keep its slot. Even after expiry the same instance
    // can self-heal, so only a different instance can trigger automatic recovery.
    let mut rival = claim.clone();
    rival.worker_instance_id = Uuid::new_v4();
    assert!(matches!(
        worker.claim(&rival).await,
        Err(misakas::worker::WorkerClientError::ClaimConflict(_))
    ));
    sqlx::query("UPDATE fed_turn_attempts SET lease_expires_at = 0 WHERE id = $1")
        .bind(first.attempt_id.to_string())
        .execute(engine.db.pool())
        .await
        .unwrap();

    assert!(worker.claim(&claim).await.unwrap().is_none());
    let updated = engine
        .submit_studio_post(
            &owner,
            &thread.id,
            SubmitPostReq {
                body: format!("@{agent} new request"),
                skipped_agents: vec![peer.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let runs: Vec<_> = updated
        .items
        .iter()
        .filter_map(|item| match item {
            ThreadTimelineItemDto::Run(run) if run.status == "running" => Some(run),
            _ => None,
        })
        .collect();
    assert_eq!(runs.len(), if managed && !cancel { 3 } else { 2 });
    let old = runs.iter().find(|r| r.turn_id.is_some()).unwrap();
    assert_eq!(old.delivery_stage.as_deref(), Some("reconciling"));
    assert!(
        runs.iter()
            .any(|r| r.delivery_stage.as_deref() == Some("waiting"))
    );
    assert!(worker.claim(&claim).await.unwrap().is_none());

    engine.recover_on_startup().await.unwrap();
    if !managed {
        sqlx::query("UPDATE fed_harness_worker_leases SET lease_expires_at = 0")
            .execute(engine.db.pool())
            .await
            .unwrap();
        assert!(worker.claim(&rival).await.unwrap().is_none());
        let settled = engine
            .reconcile_studio_run(
                &owner,
                &thread.id,
                &old.run_id,
                ReconcileTurnRequest {
                    outcome: TurnOutcome::Uncertain,
                    summary: Some("Previous worker exited".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(settled.status, "uncertain");
    }
    let next = worker.claim(&rival).await.unwrap().unwrap();
    let expected = if cancel { "cancelled" } else { "uncertain" };
    let (turn, attempt, run, fenced): (String, String, String, bool) = sqlx::query_as(
        "SELECT t.status, a.status, r.status,
                t.current_attempt_id IS NULL AND a.agent_token_hash IS NULL
         FROM fed_turns t JOIN fed_turn_attempts a ON t.id = a.turn_id
         JOIN studio_thread_runs r ON r.turn_id = t.id WHERE a.id = $1",
    )
    .bind(first.attempt_id.to_string())
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(turn, expected);
    assert_eq!(attempt, expected);
    assert_eq!(run, expected);
    assert!(fenced);
    assert!(matches!(
        worker
            .checkpoint(
                first.attempt_id,
                &CheckpointRequest::Running {
                    checkpoint_seq: 1,
                    lease_seconds: 30,
                    acked_steer_seq: 0,
                    session_id: first.harness_binding.session_id.clone(),
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                },
            )
            .await,
        Err(misakas::worker::WorkerClientError::LeaseTerminated(_))
    ));
    if managed && !cancel {
        let peer_status: String = sqlx::query_scalar(
            "SELECT status FROM studio_thread_runs WHERE thread_id = $1 AND triggered_by_seq = 2 AND agent = $2",
        )
        .bind(&thread.id)
        .bind(&agent)
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
        assert_eq!(peer_status, "uncertain");
    }
    assert_ne!(next.turn_id, first.turn_id);
    assert!(next.input_snapshot.payload.text.contains("new request"));
    finish_mailbox_turn(&worker, &next, "[NO_REPLY]").await;
    assert!(worker.claim(&rival).await.unwrap().is_none());
    for handle in handles {
        handle.abort();
    }
}
