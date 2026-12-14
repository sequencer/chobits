//! End-to-end integration tests covering:
//! - Deterministic `<name>~<uuid_v8>@<site>` identity & collision resistance
//! - Local vs Federation deployment modes & NixOS/Ansible TOML fleet policy config
//! - Same-site 1-hop resource sharing (`sponsored_by`) & anti-laundering (`invoked_by`)
//! - SPIFFE peer pairing (`auto_accept_peers`, manual approval, TOFU 409 conflict)
//! - Full Misakas Studio HTTP lifecycle, workspace FS/Git, & live worker turn reply

use axum::Router;
use base64::{Engine, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signer, SigningKey};
use misakas::config::{AutoPublishSpec, DeploymentMode, parse_settings_str};
use misakas::federation::crypto::SiteIdentity;
use misakas::federation::mail::SubmitMessageRequest;
use misakas::federation::peering::AgentAccessDecision;
use misakas::federation::types::{
    Address, CorrespondentKind, MessageKind, Payload, SenderState, TurnOutcome,
};
use misakas::federation::worker_api::{ClaimTurnRequest, ClaimedTurn, FinishTurnRequest};
use misakas::federation::{FederationEngine, SharedDirectoryService, SiteConfig};
use misakas::spiffe::SpiffeSvidSource;
use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

async fn spawn_router(router: Router) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), handle)
}

async fn spawn_site_with_config(
    mutate: impl FnOnce(&mut Option<SiteConfig>) + Send + 'static,
    db_path: &Path,
    site_id: &str,
    shared_directory_url: Option<String>,
    spiffe_svid: Option<Arc<SpiffeSvidSource>>,
    mode: DeploymentMode,
) -> (FederationEngine, String, Vec<tokio::task::JoinHandle<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");

    let mut cfg = Some(
        SiteConfig::builder()
            .site_id(site_id)
            .endpoint(endpoint.clone())
            .database_url(db_path.to_string_lossy().into_owned())
            .shared_directory_url(shared_directory_url)
            .spiffe_svid(spiffe_svid)
            .mode(mode)
            .outbox_poll_interval(Duration::from_millis(40))
            .lease_sweep_interval(Duration::from_millis(150))
            .build(),
    );
    mutate(&mut cfg);
    let engine = FederationEngine::open(cfg.unwrap()).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let router = misakas::federation::http::routes(engine.clone());
    handles.push(tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    }));
    (engine, endpoint, handles)
}

// ============================================================================
// Minimal Ed25519 X.509-SVID PEM helper for integration tests
// ============================================================================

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

fn pem_encode(label: &str, der: &[u8]) -> String {
    let b64 = STANDARD.encode(der);
    format!("-----BEGIN {label}-----\n{b64}\n-----END {label}-----\n")
}

fn write_test_spiffe_pem(dir: &Path, site_id: &str, serial: u8) -> Arc<SpiffeSvidSource> {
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

    let prefix = format!("{site_id}-{serial}");
    let cert_path = dir.join(format!("{prefix}-cert.pem"));
    let key_path = dir.join(format!("{prefix}-key.pem"));
    let ca_path = dir.join(format!("{prefix}-ca.pem"));
    fs::write(&cert_path, pem_encode("CERTIFICATE", &leaf_der)).unwrap();
    fs::write(&key_path, pem_encode("PRIVATE KEY", &pkcs8)).unwrap();
    fs::write(&ca_path, pem_encode("CERTIFICATE", &ca_der)).unwrap();
    SpiffeSvidSource::from_pem_files(&cert_path, &key_path, &ca_path).unwrap()
}

// ============================================================================
// Tests
// ============================================================================

#[test]
fn identity_uuid_v8_collision_resistance_and_pattern_matching() {
    let dir = tempfile::tempdir().unwrap();
    let id1 = SiteIdentity::load_or_create("shared-site", &dir.path().join("k1.seed")).unwrap();
    let id2 = SiteIdentity::load_or_create("shared-site", &dir.path().join("k2.seed")).unwrap();
    let id1_reloaded =
        SiteIdentity::load_or_create("shared-site", &dir.path().join("k1.seed")).unwrap();

    // Distinct keys on the same human-chosen site_id derive distinct UUIDv8 identifiers.
    assert_ne!(id1.site_uuid(), id2.site_uuid());
    assert_eq!(id1.site_uuid(), id1_reloaded.site_uuid());

    let u1 = id1.actor_uuid("human", "alice");
    let u2 = id2.actor_uuid("human", "alice");
    assert_ne!(u1, u2);
    assert_eq!(u1, id1_reloaded.actor_uuid("human", "alice"));

    let a1 = Address::with_id("alice", &u1, "shared-site").unwrap();
    let a2 = Address::with_id("alice", &u2, "shared-site").unwrap();
    assert_ne!(a1, a2);
    assert_eq!(a1.short_name(), "alice");
    assert_eq!(a1.discriminator_id().as_deref(), Some(u1.to_string().as_str()));

    assert!(a1.matches_pattern("alice@shared-site"));
    assert!(a1.matches_pattern(&a1.as_canonical()));
    assert!(!a2.matches_pattern(&a1.as_canonical()));
    assert!(a1.matches_pattern("*@shared-site"));
    assert!(!a1.matches_pattern("*@other-site"));
}

#[tokio::test]
async fn deployment_modes_and_toml_fleet_config() {
    let tmp = tempfile::tempdir().unwrap();
    let toml_src = format!(
        r#"
[site]
id = "fleet-node-07"
mode = "federation"
admins = ["ops~*@fleet-node-07", "alice@us-site-01"]
state_dir = "{}"

[spiffe]
trust_domains = ["misakas.test"]
auto_accept_peers = ["spiffe://misakas.test/site/fleet-*"]

[[agents]]
name = "deepseek"
kind = "service"
harness = "codex"
model = "deepseek-r1"
allow = ["*@us-site-01", "bob@us-site-03"]
sharable = true
unmatched = "reject"
"#,
        tmp.path().join("state").display()
    );

    let settings = parse_settings_str(&toml_src, Some(Path::new("fleet.toml"))).unwrap();
    let site = settings.site().unwrap();
    assert_eq!(site.site_id, "fleet-node-07");
    assert_eq!(site.mode, DeploymentMode::Federation);
    assert_eq!(site.admins, vec!["ops~*@fleet-node-07", "alice@us-site-01"]);
    assert_eq!(
        site.auto_accept_peers,
        vec!["spiffe://misakas.test/site/fleet-*"]
    );
    assert_eq!(site.agents.len(), 1);
    assert_eq!(site.agents[0].address, "deepseek@fleet-node-07");

    // 1. Federation mode fails to open without a SPIFFE SVID.
    let err = FederationEngine::open(
        SiteConfig::builder()
            .site_id("fleet-node-07")
            .endpoint("http://127.0.0.1:0")
            .database_url(":memory:")
            .mode(DeploymentMode::Federation)
            .build(),
    )
    .await
    .err()
    .unwrap();
    assert!(
        err.to_string().contains("federation"),
        "Unexpected error: {err:#}"
    );

    // 2. Local mode allows headerless loopback access and auto-seeds owner + starter project/thread.
    let (_local_eng, local_url, local_h) = spawn_site_with_config(
        |_| {},
        &tmp.path().join("local.db"),
        "laptop",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;
    let client = reqwest::Client::new();
    let local_boot: Value = client
        .get(format!("{local_url}/fed/v1/studio/bootstrap"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(local_boot["deploymentMode"], "local");
    let viewer = local_boot["viewer"].as_str().unwrap();
    assert!(viewer.contains('~') && viewer.ends_with("@laptop"), "{viewer}");
    assert!(!local_boot["projects"].as_array().unwrap().is_empty());
    assert!(!local_boot["threads"].as_array().unwrap().is_empty());

    // 3. Federation mode requires authentication on Studio HTTP APIs.
    let fed_svid = write_test_spiffe_pem(tmp.path(), "fleet-node-07", 1);
    let (_fed_eng, fed_url, fed_h) = spawn_site_with_config(
        move |cfg| {
            let c = cfg.as_mut().unwrap();
            c.agents = site.agents.clone();
            c.admins = site.admins.clone();
        },
        &tmp.path().join("fed.db"),
        "fleet-node-07",
        None,
        Some(fed_svid),
        DeploymentMode::Federation,
    )
    .await;

    let unauth_resp = client
        .get(format!("{fed_url}/fed/v1/studio/bootstrap"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_resp.status().as_u16(), 401);

    let mapped: Value = client
        .post(format!("{fed_url}/fed/v1/users/map"))
        .json(&json!({
            "issuer": "oidc://corp",
            "subject": "sub-ops-1",
            "local_name": "ops",
            "display_name": "Ops Admin"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(mapped["address"], "ops@fleet-node-07");

    let fed_boot: Value = client
        .get(format!("{fed_url}/fed/v1/studio/bootstrap"))
        .header("x-auth-issuer", "oidc://corp")
        .header("x-auth-subject", "sub-ops-1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(fed_boot["deploymentMode"], "federation");
    assert_eq!(fed_boot["viewer"], "ops@fleet-node-07");
    assert_eq!(fed_boot["isSiteAdmin"], true);

    for h in local_h.into_iter().chain(fed_h.into_iter()) {
        h.abort();
    }
}

#[tokio::test]
async fn same_site_one_hop_resource_sharing_and_anti_laundering() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = SharedDirectoryService::open_in_memory().await.unwrap();
    let (dir_url, dir_handle) = spawn_router(dir.router()).await;

    let mut agent_spec = AutoPublishSpec::default();
    agent_spec.address = "claude-code@eu-idc-1".into();
    agent_spec.kind = "service".into();
    agent_spec.description = "Claude Code on eu-idc-1".into();
    agent_spec.allow = vec!["bob@us-site-03".into()];
    agent_spec.sharable = Some(true);
    agent_spec.unmatched = Some("reject".into());

    let (eu_eng, _eu_url, eu_h) = spawn_site_with_config(
        move |cfg| {
            cfg.as_mut().unwrap().agents = vec![agent_spec];
        },
        &tmp.path().join("eu.db"),
        "eu-idc-1",
        Some(dir_url.clone()),
        None,
        DeploymentMode::Local,
    )
    .await;

    let (us3_eng, us3_url, us3_h) = spawn_site_with_config(
        |_| {},
        &tmp.path().join("us3.db"),
        "us-site-03",
        Some(dir_url.clone()),
        None,
        DeploymentMode::Local,
    )
    .await;

    let (us2_eng, us2_url, us2_h) = spawn_site_with_config(
        |_| {},
        &tmp.path().join("us2.db"),
        "us-site-02",
        Some(dir_url.clone()),
        None,
        DeploymentMode::Local,
    )
    .await;

    let bob = us3_eng
        .ensure_human_user("oidc", "bob", "bob", "Bob")
        .await
        .unwrap();
    let alice = us3_eng
        .ensure_human_user("oidc", "alice", "alice", "Alice")
        .await
        .unwrap();
    let mallory = us3_eng
        .ensure_human_user("oidc", "mallory", "mallory", "Mallory")
        .await
        .unwrap();
    let tim = us2_eng
        .ensure_human_user("oidc", "tim", "tim", "Tim")
        .await
        .unwrap();

    us3_eng.sync_shared_directory(None).await.unwrap();
    us2_eng.sync_shared_directory(None).await.unwrap();
    eu_eng.sync_shared_directory(None).await.unwrap();

    let client = reqwest::Client::new();

    // 1. Cross-site resource share (bob@us-site-03 -> tim@us-site-02) is strictly 403 Forbidden.
    let cross_share_resp = client
        .post(format!("{us3_url}/fed/v1/resources/shares"))
        .header("x-misakas-actor", bob.address.as_canonical())
        .json(&json!({
            "resourceAddress": "claude-code@eu-idc-1",
            "granteeAddress": tim.address.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_share_resp.status().as_u16(), 403);

    // 2. Same-site 1-hop resource share (bob@us-site-03 -> alice@us-site-03) succeeds.
    let ok_share_resp = client
        .post(format!("{us3_url}/fed/v1/resources/shares"))
        .header("x-misakas-actor", bob.address.as_canonical())
        .json(&json!({
            "resourceAddress": "claude-code@eu-idc-1",
            "granteeAddress": alice.address.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_share_resp.status().as_u16(), 200);

    // 3. Alice (same-site grantee) submits a JobRequest to claude-code@eu-idc-1 -> admitted via bob's sponsorship!
    let target: Address = "claude-code@eu-idc-1".parse().unwrap();
    let alice_sub = us3_eng
        .submit_message(
            &alice,
            SubmitMessageRequest {
                to: vec![target.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Run synthesis under bob's same-site share".into(),
                    model: None,
                    harness: Some("claude".into()),
                    outcome: None,
                    turn_id: None,
                    request_message_id: None,
                    canonical_message_id: None,
                    metadata: None,
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();

    // Poll until eu-idc-1 admits the sponsored job request.
    let mut admitted_for_alice = false;
    for _ in 0..40 {
        let status = us3_eng.get_message_status(&alice_sub.message_id).await.unwrap();
        if let Some(d) = status.deliveries.first()
            && d.admitted_turn_id.is_some()
        {
            admitted_for_alice = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        admitted_for_alice,
        "Sponsored same-site grantee alice@us-site-03 should be admitted by eu-idc-1"
    );

    // 4. Unshared Mallory on us-site-03 & Tim on us-site-02 are rejected (terminal Rejected state).
    let mallory_sub = us3_eng
        .submit_message(
            &mallory,
            SubmitMessageRequest {
                to: vec![target.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Unauthorized call from mallory".into(),
                    model: None,
                    harness: None,
                    outcome: None,
                    turn_id: None,
                    request_message_id: None,
                    canonical_message_id: None,
                    metadata: None,
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
                idempotency_key: None,
            },
        )
        .await
        .unwrap();

    let mut mallory_rejected = false;
    for _ in 0..40 {
        let status = us3_eng.get_message_status(&mallory_sub.message_id).await.unwrap();
        if let Some(d) = status.deliveries.first()
            && d.state == SenderState::Rejected
        {
            mallory_rejected = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(mallory_rejected, "Unshared mallory must be rejected by ACL");

    // Tim from us-site-02 has no share and cannot send cross-site either.
    let tim_post: Value = client
        .get(format!("{us2_url}/fed/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(tim_post["ok"], true);
    let tim_decision = eu_eng
        .evaluate_agent_access(&target, &tim.address, None, None)
        .await
        .unwrap();
    assert!(matches!(tim_decision, AgentAccessDecision::Reject { .. }));

    // 5. Anti-laundering: shared-thread guest `invoked_by = mallory` cannot launder under `caller = bob`.
    let launder = eu_eng
        .evaluate_agent_access(&target, &bob.address, Some(&mallory.address), None)
        .await
        .unwrap();
    assert!(matches!(launder, AgentAccessDecision::Reject { .. }));

    dir_handle.abort();
    for h in eu_h
        .into_iter()
        .chain(us3_h.into_iter())
        .chain(us2_h.into_iter())
    {
        h.abort();
    }
}

#[tokio::test]
async fn peer_pairing_auto_accept_manual_approval_and_tofu_key_conflict() {
    let tmp = tempfile::tempdir().unwrap();
    let (_eng_a, url_a, h_a) = spawn_site_with_config(
        |cfg| {
            cfg.as_mut().unwrap().auto_accept_peers = vec!["fleet-*".into()];
        },
        &tmp.path().join("site-a.db"),
        "site-a",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;

    let (_eng_b, url_b, h_b) = spawn_site_with_config(
        |_| {},
        &tmp.path().join("fleet-01.db"),
        "fleet-01",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;

    let (_eng_c, url_c, h_c) = spawn_site_with_config(
        |_| {},
        &tmp.path().join("partner-ext.db"),
        "partner-ext",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;

    let client = reqwest::Client::new();

    // 1. fleet-01 initiates pairing to site-a -> auto-accepted immediately!
    let auto_res: Value = client
        .post(format!("{url_b}/fed/v1/peers/pair"))
        .json(&json!({ "peerEndpoint": url_a }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auto_res["status"], "approved");
    assert_eq!(auto_res["peerSiteId"], "site-a");

    // 2. partner-ext does NOT match `fleet-*` -> inbound pending on site-a until admin approves!
    let man_res: Value = client
        .post(format!("{url_c}/fed/v1/peers/pair"))
        .json(&json!({ "peerEndpoint": url_a }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(man_res["status"], "pending");

    let list_a: Vec<Value> = client
        .get(format!("{url_a}/fed/v1/peers/requests?status=pending"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_a.len(), 1);
    let req_id_a = list_a[0]["id"].as_str().unwrap().to_owned();
    assert_eq!(list_a[0]["peerSiteId"], "partner-ext");

    let decided: Value = client
        .post(format!("{url_a}/fed/v1/peers/requests/{req_id_a}/decision"))
        .json(&json!({ "action": "approve" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(decided["status"], "approved");

    // Ack delivered to partner-ext updates its outbound record to approved too.
    let list_c: Vec<Value> = client
        .get(format!("{url_c}/fed/v1/peers/requests"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list_c[0]["status"], "approved");

    // 3. Impersonator claiming site_id = "fleet-01" with a different public key gets 409 Conflict!
    let rogue_identity = SiteIdentity::generate("fleet-01");
    let conflict_resp = client
        .post(format!("{url_a}/fed/v1/peers/pair"))
        .json(&json!({
            "site_id": "fleet-01",
            "site_uuid": rogue_identity.site_uuid(),
            "endpoint": "http://127.0.0.1:19999",
            "public_key_b64": rogue_identity.public_key_b64(),
            "description": "rogue spoof",
            "features": {}
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(conflict_resp.status().as_u16(), 409);

    for h in h_a.into_iter().chain(h_b.into_iter()).chain(h_c.into_iter()) {
        h.abort();
    }
}

#[tokio::test]
async fn studio_http_lifecycle_workspace_fs_git_and_live_worker_reply() {
    let tmp = tempfile::tempdir().unwrap();
    let ws_dir = tmp.path().join("workspaces");

    let mut codex = AutoPublishSpec::default();
    codex.address = "codex@laptop".into();
    codex.kind = "service".into();
    codex.description = "Codex Agent".into();
    codex.harness = Some("codex".into());

    let (_eng, base_url, handles) = spawn_site_with_config(
        move |cfg| {
            let c = cfg.as_mut().unwrap();
            c.workspaces_dir = Some(ws_dir);
            c.auto_publish = vec![codex];
        },
        &tmp.path().join("studio.db"),
        "laptop",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;

    let client = reqwest::Client::new();

    // 1. Project + Wiki
    let proj_resp: Value = client
        .post(format!("{base_url}/fed/v1/projects"))
        .json(&json!({
            "name": "Chip Core",
            "description": "RISC-V verification project",
            "initialMembers": []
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

    let wiki_page: Value = client
        .put(format!("{base_url}/fed/v1/projects/{proj_id}/wiki/arch"))
        .json(&json!({
            "group": "Design",
            "title": "Architecture",
            "body": "# Architecture\nPipeline stages."
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(wiki_page["slug"], "arch");

    // 2. Virtual dir & Thread draft
    let vdir: Value = client
        .post(format!("{base_url}/fed/v1/me/directories"))
        .json(&json!({ "name": "Verification" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let vdir_id = vdir["id"].as_str().unwrap().to_owned();

    let draft: Value = client
        .post(format!("{base_url}/fed/v1/me/thread-drafts"))
        .json(&json!({
            "title": "Draft",
            "prompt": "WIP prompt",
            "projectId": proj_id,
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
    let draft_id = draft["id"].as_str().unwrap().to_owned();
    assert_eq!(
        client
            .delete(format!("{base_url}/fed/v1/me/thread-drafts/{draft_id}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        204
    );

    // 3. Fresh site starts with 0 agent identities; workerResources exposes codex@laptop
    let boot: Value = client
        .get(format!("{base_url}/fed/v1/studio/bootstrap"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        boot["identities"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["kind"] != "agent"),
        "fresh site bootstrap must start with 0 agents"
    );
    assert!(
        boot["workerResources"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["address"] == "codex@laptop")
    );

    let spawned_agent: Value = client
        .post(format!("{base_url}/fed/v1/studio/agents"))
        .json(&json!({
            "name": "codex-agent",
            "workerAddress": "codex@laptop"
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let spawned_addr = spawned_agent["address"].as_str().unwrap().to_owned();

    // Create Studio thread mentioning @codex-agent
    let thread_res: Value = client
        .post(format!("{base_url}/fed/v1/threads"))
        .json(&json!({
            "title": "Fix ALU carry",
            "prompt": "@codex-agent please inspect src/main.rs and reply.",
            "projectId": proj_id,
            "summaryAgent": spawned_addr
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let thread_id = thread_res["thread"]["id"].as_str().unwrap().to_owned();

    // Assign virtual dir & toggle user pin cleanly
    assert_eq!(
        client
            .put(format!(
                "{base_url}/fed/v1/me/directories/assignments/{thread_id}"
            ))
            .json(&json!({ "directoryId": vdir_id }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        204
    );

    // 4. Workspace FS & Git operations + traversal protection
    assert_eq!(
        client
            .put(format!(
                "{base_url}/fed/v1/threads/{thread_id}/files/src%2Fmain.rs"
            ))
            .json(&json!({ "content": "fn main() { println!(\"alu\"); }\n" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        client
            .put(format!(
                "{base_url}/fed/v1/threads/{thread_id}/files/..%2Fescape.txt"
            ))
            .json(&json!({ "content": "bad" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );
    let tree: Value = client
        .get(format!("{base_url}/fed/v1/threads/{thread_id}/files"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        tree["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f["path"] == "src/main.rs")
    );
    let git: Value = client
        .get(format!("{base_url}/fed/v1/threads/{thread_id}/git/status"))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(git["branch"].is_string());

    // 5. Claim and finish the dispatched worker turn over HTTP -> Studio timeline updates with reply!
    let claim_resp = client
        .post(format!("{base_url}/fed/v1/worker/claim"))
        .json(&ClaimTurnRequest {
            worker_id: "w-codex-1".into(),
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            conversation_address: None,
            wait_ms: Some(200),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(claim_resp.status().as_u16(), 200);
    let claimed: ClaimedTurn = claim_resp.json().await.unwrap();

    client
        .post(format!(
            "{base_url}/fed/v1/worker/attempts/{}/dispatch",
            claimed.attempt_id
        ))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    client
        .post(format!(
            "{base_url}/fed/v1/worker/attempts/{}/finish",
            claimed.attempt_id
        ))
        .json(&FinishTurnRequest {
            outcome: TurnOutcome::Completed,
            final_text: "Implemented ALU carry fix cleanly in src/main.rs.".into(),
            summary: Some("Fixed ALU carry".into()),
            harness_binding: None,
            native_compacted: false,
            declared_artifacts: vec![],
            attachment_refs: vec![],
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let mut agent_replied = false;
    for _ in 0..40 {
        let th: Value = client
            .get(format!("{base_url}/fed/v1/threads/{thread_id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let items = th["items"].as_array().unwrap();
        let has_post = items.iter().any(|it| {
            it["type"] == "post"
                && it["body"]
                    .as_str()
                    .is_some_and(|b| b.contains("Implemented ALU carry fix cleanly"))
        });
        let has_completed_run = items
            .iter()
            .any(|it| it["type"] == "run" && it["status"] == "completed");
        if has_post && has_completed_run {
            agent_replied = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(75)).await;
    }
    assert!(
        agent_replied,
        "Studio thread timeline must reflect completed run and agent reply"
    );

    // Check kind matches correspondent expectations in directory too.
    assert!(CorrespondentKind::Human.as_str() == "human");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn worker_attaches_wake_link_and_mcp_resolves_thread_context() {
    let tmp = tempfile::tempdir().unwrap();
    let db_path = tmp.path().join("wake_ctx.db");
    let (engine, base_url, handles) = spawn_site_with_config(
        |_| {},
        &db_path,
        "laptop",
        None,
        None,
        DeploymentMode::Local,
    )
    .await;

    let alice = engine.resolve_or_seed_local_owner().await.unwrap();
    let worker_addr: Address = "codex-pool@laptop".parse().unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Codex worker",
            json!({ "harness": "codex", "default_model": "gpt-5" }),
            false,
            false,
        )
        .await
        .unwrap();

    let client = reqwest::Client::new();
    let proj: Value = client
        .post(format!("{base_url}/fed/v1/projects"))
        .json(&json!({ "name": "Kernel", "description": "Core work" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let project_id = proj["project"]["id"].as_str().unwrap().to_owned();

    let spawned: Value = client
        .post(format!("{base_url}/fed/v1/studio/agents"))
        .json(&json!({
            "name": "planner",
            "workerAddress": worker_addr.as_canonical(),
            "sandboxMode": "workspace-write",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(spawned["sandboxMode"].as_str(), Some("workspace-write"));
    let agent_addr = spawned["address"].as_str().unwrap().to_owned();

    let created: Value = client
        .post(format!("{base_url}/fed/v1/threads"))
        .json(&json!({
            "title": "Initial thread context",
            "prompt": "Background detail in post #1",
            "projectId": project_id,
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

    let _posted: Value = client
        .post(format!("{base_url}/fed/v1/threads/{thread_id}/posts"))
        .json(&json!({
            "body": format!("@{} inspect post #1", agent_addr),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let claimed: ClaimedTurn = client
        .post(format!("{base_url}/fed/v1/worker/claim"))
        .json(&ClaimTurnRequest {
            worker_id: "w-1".into(),
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 30,
            conversation_address: None,
            wait_ms: None,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    let expected_uri = format!("misaka-thread://laptop/{thread_id}#post-2");
    assert_eq!(
        claimed.input_snapshot["payload"]["metadata"]["wake_link"].as_str(),
        Some(expected_uri.as_str())
    );
    assert_eq!(
        claimed.input_snapshot["payload"]["metadata"]["permission"].as_str(),
        Some("workspace-write")
    );
    assert_eq!(
        claimed.input_snapshot["payload"]["metadata"]["sandbox_mode"].as_str(),
        Some("workspace-write")
    );

    let worker_client = misakas::worker::WorkerClient::new(&base_url, None).unwrap();
    let (_ctrl_tx, ctrl_rx) = tokio::sync::mpsc::channel(4);
    let exec_ctx = misakas::worker::TurnExecutionContext {
        worker_id: "w-1".into(),
        turn: claimed.clone(),
        client: worker_client,
        controls: ctrl_rx,
    };
    assert_eq!(
        exec_ctx.permission_hint().as_deref(),
        Some("workspace-write")
    );
    let expected_web_link = format!("{base_url}/threads/{thread_id}#post-2");
    assert_eq!(
        exec_ctx.wake_message_link().as_deref(),
        Some(expected_web_link.as_str())
    );
    let portable_prompt = exec_ctx.build_portable_prompt(false);
    assert!(portable_prompt.contains(&expected_web_link));
    assert!(portable_prompt.contains(&expected_uri));
    assert!(portable_prompt.contains("misaka_thread_context"));

    // Call built-in fenced MCP server with the wake-up link -> resolves full thread context
    let mcp_resp: Value = client
        .post(format!("{base_url}/fed/v1/mcp/{}", claimed.attempt_id))
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "misaka_thread_context",
                "arguments": { "link": expected_web_link }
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
    assert_eq!(mcp_resp["result"]["isError"], false);
    let structured = &mcp_resp["result"]["structuredContent"];
    assert_eq!(structured["thread_id"], thread_id);
    assert_eq!(structured["wake_post_seq"], 2);
    assert_eq!(structured["total_posts"], 2);
    assert_eq!(
        structured["posts"][0]["body"].as_str(),
        Some("Background detail in post #1")
    );
    let patched: Value = client
        .patch(format!("{base_url}/fed/v1/studio/agents/{agent_addr}"))
        .json(&json!({ "sandboxMode": "full-access" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patched["sandboxMode"].as_str(), Some("full-access"));
    assert_eq!(alice.is_human, true);

    for h in handles {
        h.abort();
    }
}
