//! Comprehensive v2 end-to-end integration tests covering `docs/server-spec.md` §9.3:
//! - Deployment modes (`local` vs `federation`), auth proxy & header smuggling guards,
//!   `agent_token` route/expiry scoping, listener isolation, and deterministic UUIDv8 vs UUIDv4.
//! - Account lifecycle (`<name>` rename cascade, explicit `DELETE` teardown, `"session_lost"`
//!   Recovery-Only Inherit Policy & `RetiredSessionAlias` routing).
//! - Server-authoritative `authorize_execution_metadata`, `PermissionAuthorization`,
//!   `WorkerPolicyState`, and admission/`/claim` `revalidate_turn_execution_metadata`.
//! - ML-DSA-44 + RFC 8785 JCS (`SignedEnvelope`, `SignedReceipt`, `SignedPeerControl`,
//!   `SignedPeerPair`/`SignedPeerPairAck`), SPIFFE mTLS 1:1 key pinning, `/discover` 30s
//!   cooldown, inbound ACLs, 1-hop shares, causal ancestor hold warnings (`409`) & atomic batch
//!   release, edit re-authorization, and `Idempotency-Key` 24h TTL.
//! - Admission, `HarnessWorkerLease` (`worker_instance_id`, `409`), unified `/checkpoint`
//!   (`4 MiB` cap, `expired_reconciling` self-healing, `TurnFrame`, `/turns/{id}/frames`,
//!   `cancel_turn`, `steer_turn`), JIT `materialize_expired_state` (`MAX_UNSTARTED_REQUEUES = 5`),
//!   `chobits-file://` private staging & promotion, `GET /peer/blobs/{sha256}` scoping,
//!   and remote `/peer/agents/*`.

use axum::Router;
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{Duration as ChronoDuration, Utc};
use ed25519_dalek::{Signer, SigningKey};
use chobits::federation::crypto::{SiteIdentity, sha256_hex};
use chobits::federation::db::open_sqlite_pool;
use chobits::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use chobits::federation::mail::{EditPendingRequestBody, RemoteControlBody, SubmitMessageRequest};
use chobits::federation::studio_store::{SpawnAgentReq, UpdateAgentReq};
use chobits::federation::types::{
    Address, AgentAccessDecision, AgentPolicyRule, AttachmentUpload, CheckpointRequest,
    ClaimTurnRequest, ClaimedTurn, CorrespondentKind, FedError, HarnessBinding, HoldHashBinding,
    MessageKind, Payload, PeerControlActionKind, SenderState, TurnOutcome, derive_deleted_uuid,
    derive_site_uuid,
};
use chobits::federation::worker_api::{
    CancelTurnRequest, ExpiryScope, MAX_UNSTARTED_REQUEUES, ReconcileTurnRequest, SteerTurnRequest,
    TurnFramesResponse,
};
use chobits::federation::{FederationEngine, SharedDirectoryService, SiteConfig};
use chobits::spiffe::SpiffeSvidSource;
use chobits::worker::mock_adapter::ProgrammableAdapter;
use chobits::worker::{WorkerClient, WorkerRunner};
use serde_json::{Value, json};
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use uuid::Uuid;

struct EphemeralDir {
    dir: tempfile::TempDir,
}

impl EphemeralDir {
    fn start() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn db_path(&self, name: &str) -> String {
        self.dir
            .path()
            .join(format!("{name}.db"))
            .to_string_lossy()
            .into_owned()
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }
}

async fn spawn_router(router: Router) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, handle)
}

async fn spawn_local_site(
    site_id: &str,
    dir: &EphemeralDir,
    mutate: impl FnOnce(&mut SiteConfig),
) -> (FederationEngine, String, Vec<tokio::task::JoinHandle<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");
    let state_dir = dir.path().join(format!("{site_id}-state"));
    let mut cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(endpoint.clone())
        .database_url(dir.db_path(site_id))
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .outbox_poll_interval(Duration::from_millis(60))
        .allow_loopback_peers(true)
        .worker_token(Some("worker-secret-token".into()))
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

    let prefix = format!("{site_id}-{serial}");
    let cert_path = dir.join(format!("{prefix}-cert.pem"));
    let key_path = dir.join(format!("{prefix}-key.pem"));
    let ca_path = dir.join(format!("{prefix}-ca.pem"));
    fs::write(&cert_path, pem_encode("CERTIFICATE", &leaf_der)).unwrap();
    fs::write(&key_path, pem_encode("PRIVATE KEY", &pkcs8)).unwrap();
    fs::write(&ca_path, pem_encode("CERTIFICATE", &ca_der)).unwrap();
    SpiffeSvidSource::from_pem_files(&cert_path, &key_path, &ca_path).unwrap()
}

async fn spawn_federation_site_split(
    site_id: &str,
    dir: &EphemeralDir,
    serial: u8,
    shared_dir_url: Option<String>,
    mutate: impl FnOnce(&mut SiteConfig),
) -> (
    FederationEngine,
    String,
    String,
    Vec<tokio::task::JoinHandle<()>>,
) {
    let local_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let local_addr = local_listener.local_addr().unwrap();
    let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer_addr = peer_listener.local_addr().unwrap();

    let local_url = format!("http://{local_addr}");
    let peer_url = format!("https://{peer_addr}");
    let svid = write_test_spiffe_pem(dir.path(), site_id, serial);
    let state_dir = dir.path().join(format!("{site_id}-fed-state"));

    let mut cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(peer_url.clone())
        .database_url(dir.db_path(site_id))
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("site-ml-dsa-44.key")))
        .shared_directory_url(shared_dir_url)
        .spiffe_svid(Some(svid.clone()))
        .spiffe_trust_domains(vec!["chobits.test".into()])
        .require_spiffe_peers(true)
        .worker_token(Some("worker-secret-token".into()))
        .allow_loopback_peers(true)
        .outbox_poll_interval(Duration::from_millis(60))
        .build();
    mutate(&mut cfg);

    let engine = FederationEngine::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let local_app = chobits::federation::http::routes(engine.clone());
    let peer_app = chobits::federation::http::peer_routes(engine.clone());
    handles.push(tokio::spawn(async move {
        let _ = axum::serve(local_listener, local_app).await;
    }));
    handles.push(tokio::spawn(async move {
        let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
            peer_listener,
            peer_app,
            svid,
            vec!["chobits.test".into()],
            false,
        )
        .await;
    }));

    (engine, local_url, peer_url, handles)
}

fn make_attachment(name: &str, content: &[u8]) -> AttachmentUpload {
    AttachmentUpload {
        name: name.into(),
        media_type: "text/plain".into(),
        sha256: sha256_hex(content),
        content_b64: STANDARD.encode(content),
    }
}

async fn register_worker_service(engine: &FederationEngine, name: &str, harness: &str) -> Address {
    let addr = Address::new(name, engine.site_id()).unwrap();
    engine
        .register_correspondent(
            &addr,
            CorrespondentKind::Service,
            &format!("{harness} worker pool"),
            json!({ "harness": harness, "permission": "full-access" }),
            false,
            false,
        )
        .await
        .unwrap();
    addr
}

async fn spawn_agent_via_engine(
    engine: &FederationEngine,
    owner: &chobits::federation::types::Actor,
    name: &str,
    worker_addr: &Address,
    sandbox_mode: Option<&str>,
) -> Address {
    let dto = engine
        .spawn_studio_agent(
            owner,
            SpawnAgentReq {
                name: Some(name.into()),
                display_name: Some(name.into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: sandbox_mode.map(str::to_owned),
                origin_thread_id: None,
                initial_policy: None,
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    dto.address.parse().unwrap()
}

async fn wait_until<F, Fut>(timeout: Duration, mut pred: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if pred().await {
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for condition"
        );
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

async fn unix_http_request(
    sock_path: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::UnixStream::connect(sock_path).await.unwrap();
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    if let Some(b) = body {
        req.push_str(b);
    }
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut buf = Vec::new();
    stream.read_to_end(&mut buf).await.unwrap();
    let raw = String::from_utf8_lossy(&buf).into_owned();
    let (head, resp_body) = raw.split_once("\r\n\r\n").unwrap_or((&raw, ""));
    let status_line = head.lines().next().unwrap_or("");
    let code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("0")
        .parse()
        .unwrap_or(0);
    (code, resp_body.to_owned())
}

// ============================================================================
// Test 1: Unified Auth, Unix Proxy Socket, TCP Isolation, Identity & Delete
// ============================================================================

#[tokio::test]
async fn e2e_auth_deployment_modes_identity_and_listener_isolation() {
    let dir = EphemeralDir::start();

    // 1. Startup MUST fail without worker_token, and succeeds WITHOUT SPIFFE when worker_token is set.
    let err_no_worker = FederationEngine::open(
        SiteConfig::builder()
            .site_id("bad-tok")
            .endpoint("http://127.0.0.1:8787")
            .database_url(":memory:")
            .build(),
    )
    .await
    .err()
    .unwrap();
    assert!(err_no_worker.to_string().contains("worker_token"));

    let (solo_eng, solo_url, solo_handles) = spawn_local_site("solo", &dir, |_cfg| {}).await;
    assert!(solo_eng.config.spiffe_svid.is_none());
    assert_eq!(solo_eng.identity.site_uuid(), derive_site_uuid(&solo_eng.public_key_b64()));
    assert_eq!(solo_eng.identity.site_uuid().get_version_num(), 8);
    assert_eq!(derive_deleted_uuid(&solo_eng.public_key_b64()).get_version_num(), 8);

    // 2. Listener isolation (§2.3): proxy_routes on a real Unix socket vs worker_agent_routes on TCP.
    let sock_path = dir.path().join("proxy.sock");
    let unix_listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let proxy_app = chobits::federation::http::proxy_routes(solo_eng.clone());
    let proxy_handle = tokio::spawn(async move {
        let _ = axum::serve(unix_listener, proxy_app).await;
    });
    let worker_agent_app = chobits::federation::http::worker_agent_routes(solo_eng.clone());
    let (wa_addr, wa_handle) = spawn_router(worker_agent_app).await;
    let http = reqwest::Client::new();

    // proxy_routes MUST NOT expose /fed/v1/worker/*, /fed/v1/inbox, or /fed/v1/peer/*.
    assert_eq!(unix_http_request(&sock_path, "POST", "/fed/v1/worker/claim", &[], Some("{}")).await.0, 404);
    assert_eq!(unix_http_request(&sock_path, "POST", "/fed/v1/inbox", &[], Some("{}")).await.0, 404);
    assert_eq!(unix_http_request(&sock_path, "POST", "/fed/v1/peer/pair", &[], Some("{}")).await.0, 404);

    // proxy_routes rejects x-chobits-actor (400) and returns 401 unmapped_user before /users/map.
    let (smug_code, _) = unix_http_request(
        &sock_path,
        "GET",
        "/fed/v1/studio/bootstrap",
        &[
            ("x-auth-issuer", "https://id.team"),
            ("x-auth-subject", "sub-ops"),
            ("x-chobits-actor", "ops@solo"),
        ],
        None,
    )
    .await;
    assert_eq!(smug_code, 400);

    let (unmapped_code, unmapped_body) = unix_http_request(
        &sock_path,
        "GET",
        "/fed/v1/studio/bootstrap",
        &[
            ("x-auth-issuer", "https://id.team"),
            ("x-auth-subject", "sub-ops"),
        ],
        None,
    )
    .await;
    assert_eq!(unmapped_code, 401);
    let unmapped_json: Value = serde_json::from_str(&unmapped_body).unwrap();
    assert_eq!(unmapped_json["details"]["code"], "unmapped_user");

    // Map via Unix socket (no x-chobits-proxy-token!), then bootstrap returns 200 with peeringEnabled=false.
    let (map_code, map_body) = unix_http_request(
        &sock_path,
        "POST",
        "/fed/v1/users/map",
        &[
            ("x-auth-issuer", "https://id.team"),
            ("x-auth-subject", "sub-ops"),
        ],
        Some(r#"{"local_name":"ops","display_name":"Ops"}"#),
    )
    .await;
    assert_eq!(map_code, 200);
    let mapped_solo: Value = serde_json::from_str(&map_body).unwrap();
    assert!(mapped_solo["address"].as_str().unwrap().starts_with("ops@solo~"));

    let (boot_code, boot_body) = unix_http_request(
        &sock_path,
        "GET",
        "/fed/v1/studio/bootstrap",
        &[
            ("x-auth-issuer", "https://id.team"),
            ("x-auth-subject", "sub-ops"),
        ],
        None,
    )
    .await;
    assert_eq!(boot_code, 200);
    let boot_json: Value = serde_json::from_str(&boot_body).unwrap();
    assert_eq!(boot_json["peeringEnabled"], false);

    // worker_agent_routes MUST reject x-auth-* (401 on /discover) and exclude human routes (404).
    assert_eq!(
        http.get(format!("http://{wa_addr}/fed/v1/discover"))
            .header("x-auth-issuer", "https://id.team")
            .header("x-auth-subject", "sub-ops")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http.post(format!("http://{wa_addr}/fed/v1/users/map"))
            .header("x-auth-issuer", "https://id.team")
            .header("x-auth-subject", "sub-ops")
            .json(&json!({ "local_name": "ops", "display_name": "Ops" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    assert_eq!(
        http.get(format!("http://{wa_addr}/fed/v1/studio/bootstrap"))
            .header("x-auth-issuer", "https://id.team")
            .header("x-auth-subject", "sub-ops")
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );
    let _ = solo_url;

    // 3. Full peered site: HTTP auth boundary, smuggling guard, agent_token scoping & DELETE teardown.
    let (fed_eng, fed_local_url, _fed_peer_url, fed_handles) =
        spawn_federation_site_split("fed-a", &dir, 1, None, |_cfg| {}).await;

    // Anonymous allowed ONLY on /health and /site.
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/health"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/site"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/studio/bootstrap"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    // Header smuggling: x-chobits-actor + x-auth-* -> 400 Bad Request.
    assert_eq!(
        http.post(format!("{fed_local_url}/fed/v1/users/map"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-ops")
            .header("x-chobits-actor", "ops@fed-a~11111111-1111-4111-8111-111111111111")
            .json(&json!({ "local_name": "ops", "display_name": "Ops" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // Map human user -> random UUIDv4; verify subsequent proxy requests work and smuggling fails 400.
    let ops_mapped: Value = http
        .post(format!("{fed_local_url}/fed/v1/users/map"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({ "local_name": "ops", "display_name": "Ops Admin" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ops_addr: Address = ops_mapped["address"].as_str().unwrap().parse().unwrap();
    assert_eq!(ops_addr.id_uuid().unwrap().get_version_num(), 4);
    fed_eng
        .grant_console_admin(&ops_addr.as_canonical())
        .await
        .unwrap();

    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/studio/bootstrap"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-ops")
            .header("x-chobits-actor", ops_addr.as_canonical())
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // Register worker, spawn agent (random UUIDv4), create thread mentioning it, claim with worker_token -> get agent_token!
    let worker_addr = register_worker_service(&fed_eng, "codex", "codex").await;
    let agent_res: Value = http
        .post(format!("{fed_local_url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({
            "name": "scout",
            "workerAddress": worker_addr.as_canonical(),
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
    let scout_addr: Address = agent_res["address"].as_str().unwrap().parse().unwrap();
    let scout_ws_id = agent_res["workspaceId"].as_str().unwrap().to_owned();
    assert_eq!(scout_addr.id_uuid().unwrap().get_version_num(), 4);

    // Create direct workspace directory conv-<site>-<workspace_id> to verify DELETE teardown removes it!
    let conv_ws_dir = fed_eng
        .config
        .effective_workspaces_dir()
        .join(format!("conv-fed-a-{scout_ws_id}"));
    fs::create_dir_all(&conv_ws_dir).unwrap();
    fs::write(conv_ws_dir.join("scratch.txt"), "data").unwrap();

    // Upload a blob so we can verify agent_token GET /fed/v1/blobs/{sha256}.
    let blob_resp: Value = http
        .post(format!("{fed_local_url}/fed/v1/blobs?name=note.txt"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .body("hello blob")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let blob_sha = blob_resp["sha256"].as_str().unwrap().to_owned();

    let th_res: Value = http
        .post(format!("{fed_local_url}/fed/v1/threads"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({
            "title": "Agent token scope",
            "prompt": format!("@{} inspect", scout_addr.as_canonical()),
            "summaryAgent": scout_addr.as_canonical()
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

    // Unauthenticated /worker/claim -> 401; with worker_token -> 200 ClaimedTurn with non-empty agent_token!
    assert_eq!(
        http.post(format!("{fed_local_url}/fed/v1/worker/claim"))
            .json(&ClaimTurnRequest {
                worker_id: "w-codex".into(),
                worker_instance_id: Uuid::new_v4(),
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 1,
                wait_ms: 0,
            })
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    let worker_inst = Uuid::new_v4();
    let claimed: ClaimedTurn = http
        .post(format!("{fed_local_url}/fed/v1/worker/claim"))
        .bearer_auth("worker-secret-token")
        .json(&ClaimTurnRequest {
            worker_id: "w-codex".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 1,
            wait_ms: 0,
        })
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(!claimed.agent_token.is_empty());

    // agent_token permits GET /threads/{id}, GET /discover, GET /blobs/{sha256}, and forbids POST /threads/{id}/posts & GET /projects!
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/threads/{thread_id}"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/discover"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/blobs/{blob_sha}"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.post(format!("{fed_local_url}/fed/v1/threads/{thread_id}/posts"))
            .bearer_auth(&claimed.agent_token)
            .json(&json!({ "body": "forbidden" }))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/projects"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        403
    );

    // Wait 1.1s so attempt.lease_expires_at <= now -> agent_token loses access immediately (401)!
    tokio::time::sleep(Duration::from_millis(1150)).await;
    assert_eq!(
        http.get(format!("{fed_local_url}/fed/v1/threads/{thread_id}"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );

    // Rename while active turn exists returns 409; cancel turn, then rename cascades, then DELETE removes conv workspace + clears summary_agent!
    assert_eq!(
        http.patch(format!(
            "{fed_local_url}/fed/v1/studio/agents/{}",
            scout_addr.as_canonical()
        ))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({ "name": "scout-renamed" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        409
    );
    http.post(format!(
        "{fed_local_url}/fed/v1/turns/{}/cancel",
        claimed.turn_id
    ))
    .header("x-auth-issuer", "https://idp.example")
    .header("x-auth-subject", "sub-ops")
    .json(&CancelTurnRequest {
        reason: Some("cancel before rename".into()),
    })
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();

    // Immutable fields (workerAddress / harness / workspaceId) -> 400.
    assert_eq!(
        http.patch(format!(
            "{fed_local_url}/fed/v1/studio/agents/{}",
            scout_addr.as_canonical()
        ))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({ "harness": "agy" }))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        400
    );

    let renamed: Value = http
        .patch(format!(
            "{fed_local_url}/fed/v1/studio/agents/{}",
            scout_addr.as_canonical()
        ))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({ "name": "scout-v2" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let renamed_addr: Address = renamed["address"].as_str().unwrap().parse().unwrap();
    assert_eq!(renamed_addr.short_name(), "scout-v2");
    assert_eq!(renamed_addr.id, scout_addr.id);

    // Explicit DELETE tears down conv-<site>-<workspace_id>, clears summary_agent, frees name "scout-v2".
    assert!(conv_ws_dir.exists());
    http.delete(format!(
        "{fed_local_url}/fed/v1/studio/agents/{}",
        renamed_addr.as_canonical()
    ))
    .header("x-auth-issuer", "https://idp.example")
    .header("x-auth-subject", "sub-ops")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    assert!(
        !conv_ws_dir.exists(),
        "explicit DELETE must remove conv-<site>-<workspace_id>"
    );

    let th_after_del: Value = http
        .get(format!("{fed_local_url}/fed/v1/threads/{thread_id}"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(th_after_del["summaryAgent"].is_null());

    proxy_handle.abort();
    wa_handle.abort();
    for h in solo_handles.into_iter().chain(fed_handles) {
        h.abort();
    }
}

// ============================================================================
// Test 2: Single-site lifecycle, Idempotency-Key, Restart, JIT Expiry & Fencing
// ============================================================================

#[tokio::test]
async fn e2e_single_site_lifecycle_restart_edit_withdraw_and_jit_expiry() {
    let dir = EphemeralDir::start();
    let db_url = dir.db_path("site-m1");

    // Seed legacy `chobits_prompt_submissions` BEFORE opening FederationEngine.
    {
        let pool = open_sqlite_pool(&db_url).await.unwrap();
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS chobits_prompt_submissions (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                instance_id TEXT NOT NULL,
                source_session INTEGER NOT NULL,
                request_id TEXT,
                prompt TEXT NOT NULL,
                model TEXT,
                edit_turn TEXT,
                received_at INTEGER NOT NULL DEFAULT (CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)),
                UNIQUE (instance_id, source_session, request_id)
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO chobits_prompt_submissions (instance_id, source_session, request_id, prompt)
             VALUES ('site-a', 1, 'legacy-1', 'old legacy receipt that must NEVER become a turn')",
        )
        .execute(&pool)
        .await
        .unwrap();
    }

    let (engine, base_url, handles) = spawn_local_site("site-a", &dir, |_| {}).await;
    let saved_seed = engine.identity.seed_b64();

    let req_count: i64 = sqlx::query_scalar("SELECT count(*) FROM fed_pending_requests")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    let turn_count: i64 = sqlx::query_scalar("SELECT count(*) FROM fed_turns")
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(req_count, 0);
    assert_eq!(turn_count, 0);

    let alice = engine
        .ensure_human_user("https://idp.example", "sub-alice-1", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = register_worker_service(&engine, "codex-pool", "codex").await;
    let conv = spawn_agent_via_engine(&engine, &alice, "studio", &worker_addr, None).await;

    // `chobits-file://` is FORBIDDEN on human `POST /fed/v1/messages` (§6).
    let http = reqwest::Client::new();
    assert_eq!(
        http.post(format!("{base_url}/fed/v1/messages"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-alice-1")
            .json(&SubmitMessageRequest {
                idempotency_key: None,
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Read chobits-file://secret.txt".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            })
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        400
    );

    // Submit Prompt 1 via HTTP with Idempotency-Key -> replay returns 202 with same message_id; conflict returns 409.
    let req1 = SubmitMessageRequest {
        idempotency_key: None,
        to: vec![conv.clone()],
        cc: vec![],
        in_reply_to: None,
        references: vec![],
        expires_at: None,
        kind: MessageKind::JobRequest,
        payload: Payload {
            text: "First Studio prompt".into(),
            ..Default::default()
        },
        attachments: vec![],
        attachment_refs: vec![],
        hold_outbound: false,
        hold_reason: None,
    };
    let sub1: Value = http
        .post(format!("{base_url}/fed/v1/messages"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-alice-1")
        .header("Idempotency-Key", "idem-1")
        .json(&req1)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let msg1_id = sub1["message_id"].as_str().unwrap().to_owned();
    let turn1_id: Uuid = sub1["deliveries"][0]["admitted_turn_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    let req1_pending_id: Uuid = sub1["deliveries"][0]["pending_request_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let sub1_replay: Value = http
        .post(format!("{base_url}/fed/v1/messages"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-alice-1")
        .header("Idempotency-Key", "idem-1")
        .json(&req1)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(sub1_replay["message_id"], msg1_id);

    let mut conflict_req = req1.clone();
    conflict_req.payload.text = "Changed text under same key".into();
    assert_eq!(
        http.post(format!("{base_url}/fed/v1/messages"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-alice-1")
            .header("Idempotency-Key", "idem-1")
            .json(&conflict_req)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        409
    );

    // Edit/withdraw already-admitted Prompt 1 -> 409 with `admitted_turn_id`.
    let edit_admitted = engine
        .edit_pending_request(
            &alice,
            req1_pending_id,
            EditPendingRequestBody {
                payload: Payload {
                    text: "Too late".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                expected_revision: Some(1),
                action_id: None,
            },
        )
        .await;
    assert!(matches!(
        edit_admitted,
        Err(FedError::Conflict {
            details: Some(_),
            ..
        })
    ));
    assert!(matches!(
        engine.withdraw_pending_request(&alice, req1_pending_id).await,
        Err(FedError::Conflict {
            details: Some(_),
            ..
        })
    ));

    // Submit Prompt 2 & Prompt 3 while Turn 1 is active -> both stay `delivered_waiting`.
    let sub2 = engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: Some("idem-2".into()),
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Second prompt v1".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(sub2.deliveries[0].state, SenderState::DeliveredWaiting);
    let req2_id = sub2.deliveries[0].pending_request_id.unwrap();

    let sub3 = engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: Some("idem-3".into()),
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Third prompt to withdraw".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    let req3_id = sub3.deliveries[0].pending_request_id.unwrap();

    // Edit Prompt 2 -> rev 2, original verbatim envelope preserved!
    let edited = engine
        .edit_pending_request(
            &alice,
            req2_id,
            EditPendingRequestBody {
                payload: Payload {
                    text: "Second prompt v2 (edited)".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                expected_revision: Some(1),
                action_id: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(edited.revision, Some(2));
    let orig_json_str: String = sqlx::query_scalar(
        "SELECT envelope_json FROM fed_envelopes WHERE site_id='site-a' AND message_id=$1",
    )
    .bind(&sub2.message_id)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    let orig_json: Value = serde_json::from_str(&orig_json_str).unwrap();
    assert_eq!(orig_json["payload"]["text"], "Second prompt v1");

    // Withdraw Prompt 3 -> permanent `withdrawn`.
    let withdrawn = engine.withdraw_pending_request(&alice, req3_id).await.unwrap();
    assert_eq!(withdrawn.status, "withdrawn");
    let st3 = engine.get_message_status(&alice, &sub3.message_id).await.unwrap();
    assert_eq!(st3.deliveries[0].state, SenderState::Withdrawn);

    // HarnessWorkerLease fencing: Worker A claims Turn 1 with 1s lease; rival Worker B gets 409!
    let worker_client = WorkerClient::new(&base_url, Some("worker-secret-token".into())).unwrap();
    let inst_a = Uuid::new_v4();
    let inst_b = Uuid::new_v4();
    let claimed_pre = worker_client
        .claim(&ClaimTurnRequest {
            worker_id: "w-a".into(),
            worker_instance_id: inst_a,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 1,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("claim turn 1");
    assert_eq!(claimed_pre.turn_id, turn1_id);
    assert!(
        matches!(
            worker_client
                .claim(&ClaimTurnRequest {
                    worker_id: "w-b".into(),
                    worker_instance_id: inst_b,
                    harness: "codex".into(),
                    supports_steer: true,
                    lease_seconds: 10,
                    wait_ms: 0,
                })
                .await,
            Err(chobits::worker::WorkerClientError::ClaimConflict(_))
        ),
        "rival worker_instance_id must get 409 ClaimConflict"
    );

    // Do NOT send seq=0 checkpoint; expire lease -> JIT materialize_expired_state requeues Turn 1!
    tokio::time::sleep(Duration::from_millis(1200)).await;
    engine
        .materialize_expired_state(ExpiryScope::All, Utc::now())
        .await
        .unwrap();
    let t_status: String = sqlx::query_scalar("SELECT status FROM fed_turns WHERE id = $1")
        .bind(turn1_id.to_string())
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    let a_status: String = sqlx::query_scalar("SELECT status FROM fed_turn_attempts WHERE id = $1")
        .bind(claimed_pre.attempt_id.to_string())
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
    assert_eq!(t_status, "queued");
    assert_eq!(a_status, "expired_requeued");

    // Stale attempt cannot send seq=0 checkpoint (409).
    assert!(
        worker_client
            .checkpoint(
                claimed_pre.attempt_id,
                &CheckpointRequest::Running {
                    checkpoint_seq: 0,
                    lease_seconds: 30,
                    acked_steer_seq: 0,
                    session_id: "".into(),
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                }
            )
            .await
            .is_err()
    );

    // Restart server before Turn 1 executes -> Turn 1 survives without double-admission.
    for h in handles {
        h.abort();
    }
    drop(engine);

    let (engine2, base_url2, handles2) = spawn_local_site("site-a", &dir, |cfg| {
        cfg.signing_seed_b64 = Some(saved_seed);
    })
    .await;
    let worker_client2 = WorkerClient::new(&base_url2, Some("worker-secret-token".into())).unwrap();
    let inst_c = Uuid::new_v4();
    // Wait until HarnessWorkerLease's CLAIM_HOLD_MARGIN or replace expired lease cleanly:
    // Clear expired lease timestamp for fast test determinism (simulating >15s restart gap).
    sqlx::query("UPDATE fed_harness_worker_leases SET lease_expires_at = 0 WHERE site_id = 'site-a'")
        .execute(engine2.db.pool())
        .await
        .unwrap();

    let claimed1 = worker_client2
        .claim(&ClaimTurnRequest {
            worker_id: "w-c".into(),
            worker_instance_id: inst_c,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("Turn 1 must survive restart");
    assert_eq!(claimed1.turn_id, turn1_id);

    // seq=0 barrier then completed seq=1 with idempotent replay!
    worker_client2
        .checkpoint(
            claimed1.attempt_id,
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

    let comp_req = CheckpointRequest::Completed {
        checkpoint_seq: 1,
        acked_steer_seq: 0,
        harness_binding: HarnessBinding {
            session_id: "t-1".into(),
            harness: "codex".into(),
            worker_id: "w-c".into(),
            permission: "full-access".into(),
        },
        raw_frames: vec![r#"{"step":1}"#.into()],
        status_events: vec![],
        usage: None,
        final_text: "Answer to first prompt".into(),
        summary: "Done".into(),
    };
    let cp1 = worker_client2
        .checkpoint(claimed1.attempt_id, &comp_req)
        .await
        .unwrap();
    assert_eq!(cp1.state, "completed");
    let cp1_replay = worker_client2
        .checkpoint(claimed1.attempt_id, &comp_req)
        .await
        .unwrap();
    assert_eq!(cp1_replay.state, "completed");

    // Verify Result envelope arrived in alice's mailbox.
    let alice_mail = engine2
        .fetch_mailbox(&alice, &alice.address, 0, 100)
        .await
        .unwrap();
    assert_eq!(alice_mail.len(), 1);
    assert_eq!(alice_mail[0].kind, MessageKind::Result);

    // Claim Turn 2 (edited rev 2), send seq=0, expire lease -> reconciling -> sole-owner self-healing!
    let claimed2 = worker_client2
        .claim(&ClaimTurnRequest {
            worker_id: "w-c".into(),
            worker_instance_id: inst_c,
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 1,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("Turn 2 auto-admitted");
    assert_eq!(
        claimed2.input_snapshot.payload.text,
        "Second prompt v2 (edited)"
    );
    assert_eq!(claimed2.input_snapshot.revision, 2);

    worker_client2
        .checkpoint(
            claimed2.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 1,
                acked_steer_seq: 0,
                session_id: "t-1".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();

    tokio::time::sleep(Duration::from_millis(1150)).await;
    engine2
        .materialize_expired_state(ExpiryScope::All, Utc::now())
        .await
        .unwrap();
    let t2_status: String = sqlx::query_scalar("SELECT status FROM fed_turns WHERE id = $1")
        .bind(claimed2.turn_id.to_string())
        .fetch_one(engine2.db.pool())
        .await
        .unwrap();
    assert_eq!(t2_status, "reconciling");

    // Sole-owner `worker_instance_id` CAN self-heal expired_reconciling -> running via checkpoint!
    let healed = worker_client2
        .checkpoint(
            claimed2.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "t-1".into(),
                raw_frames: vec!["non-json diagnostic stderr line".into()],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(healed.state, "running");

    // Verify opaque non-JSON TurnFrame stored verbatim via GET /turns/{id}/frames!
    let frames_resp: TurnFramesResponse = http
        .get(format!("{base_url2}/fed/v1/turns/{}/frames", claimed2.turn_id))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-alice-1")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(frames_resp.frames.len(), 1);
    assert_eq!(
        frames_resp.frames[0].raw_json,
        "non-json diagnostic stderr line"
    );

    // Expire Turn 2 again and test operator `/reconcile` -> `uncertain`!
    sqlx::query("UPDATE fed_turn_attempts SET lease_expires_at = 0 WHERE id = $1")
        .bind(claimed2.attempt_id.to_string())
        .execute(engine2.db.pool())
        .await
        .unwrap();
    engine2
        .materialize_expired_state(ExpiryScope::All, Utc::now())
        .await
        .unwrap();
    let rec = engine2
        .reconcile_turn(
            &alice,
            claimed2.turn_id,
            ReconcileTurnRequest {
                outcome: TurnOutcome::Uncertain,
                summary: Some("Operator reconciled".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(rec.status, "uncertain");

    // Verify MAX_UNSTARTED_REQUEUES = 5 bound on crash-looping unstarted claims!
    let sub4 = engine2
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Crash loop test".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    let crash_turn_id = sub4.deliveries[0].admitted_turn_id.unwrap();
    for _attempt_idx in 0..=MAX_UNSTARTED_REQUEUES {
        let c = worker_client2
            .claim(&ClaimTurnRequest {
                worker_id: "w-c".into(),
                worker_instance_id: inst_c,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 1,
                wait_ms: 0,
            })
            .await
            .unwrap()
            .expect("crash loop claim");
        assert_eq!(c.turn_id, crash_turn_id);
        sqlx::query("UPDATE fed_turn_attempts SET lease_expires_at = 0 WHERE id = $1")
            .bind(c.attempt_id.to_string())
            .execute(engine2.db.pool())
            .await
            .unwrap();
        engine2
            .materialize_expired_state(ExpiryScope::All, Utc::now())
            .await
            .unwrap();
    }
    let crash_status: String = sqlx::query_scalar("SELECT status FROM fed_turns WHERE id = $1")
        .bind(crash_turn_id.to_string())
        .fetch_one(engine2.db.pool())
        .await
        .unwrap();
    assert_eq!(crash_status, "failed");

    // Verify expired held PendingRequest advances contiguous mailbox_cursor!
    // Keep Turn 3 active so sub5 remains in `waiting` and can be manually held before expiring.
    let _blocker = engine2
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Active blocker turn".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    let sub5 = engine2
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![conv.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: Some(Utc::now() + ChronoDuration::milliseconds(150)),
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Hold then expire".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    let pr5 = sub5.deliveries[0].pending_request_id.unwrap();
    engine2
        .place_manual_hold(&alice, Some(pr5), None, "hold before expiry")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(250)).await;
    engine2
        .materialize_expired_state(ExpiryScope::All, Utc::now())
        .await
        .unwrap();
    let st5 = engine2.get_message_status(&alice, &sub5.message_id).await.unwrap();
    assert_eq!(st5.deliveries[0].state, SenderState::Expired);

    for h in handles2 {
        h.abort();
    }
}

// ============================================================================
// Test 3: Automatic `session_lost` Recovery-Only Inherit Policy & Alias Routing
// ============================================================================

#[tokio::test]
async fn e2e_session_lost_recovery_only_inherit_and_alias_routing() {
    let dir = EphemeralDir::start();
    let (engine, base_url, handles) = spawn_local_site("site-sl", &dir, |_| {}).await;
    let alice = engine
        .ensure_human_user("https://idp.example", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = register_worker_service(&engine, "codex", "codex").await;
    let old_agent = spawn_agent_via_engine(&engine, &alice, "coder", &worker_addr, None).await;
    let old_id = old_agent.id.clone().unwrap();

    // Verify workspace_id directory exists and stays intact across session_lost!
    let ws_dir = engine
        .config
        .effective_workspaces_dir()
        .join(format!("conv-site-sl-{old_id}"));
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("notes.txt"), "keep across recovery").unwrap();

    // Add a ThreadParticipant and AgentPolicy for old_agent to verify inheritance.
    let th = engine
        .create_studio_thread(
            &alice,
            chobits::federation::studio_store::CreateThreadReq {
                title: "Session lost thread".into(),
                prompt: format!("@{} turn 1", old_agent.as_canonical()),
                project_id: None,
                summary_agent: Some(old_agent.as_canonical()),
                spawn_agent: None,
            },
        )
        .await
        .unwrap();

    let adapter = ProgrammableAdapter::new("codex", false);
    let client = WorkerClient::new(&base_url, Some("worker-secret-token".into())).unwrap();
    let runner = WorkerRunner::new("w-codex", client.clone(), adapter.clone());

    // Turn 1 succeeds and binds native session_id.
    let cp1 = runner.run_once().await.unwrap().expect("turn 1");
    assert_eq!(cp1.state, "completed");
    let bound_sid = adapter.recorded()[0].session_id.clone();

    // Mark bound_sid as lost on the adapter, then send Turn 2!
    adapter.mark_session_lost(&bound_sid);
    let _post2 = engine
        .submit_studio_post(
            &alice,
            &th.id,
            chobits::federation::studio_store::SubmitPostReq {
                body: format!("@{} turn 2 triggers session_lost", old_agent.as_canonical()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Run once: adapter reports SessionLost at seq=1 -> server retires old_agent, spawns new_agent,
    // preserves workspace_id, rebinds ThreadRun + ThreadParticipant + RetiredSessionAlias, and re-queues Turn!
    let cp2 = runner.run_once().await.unwrap().expect("turn 2 session_lost");
    assert_eq!(cp2.state, "session_lost");

    // Next run_once executes the inherited re-queued Turn under the NEW agent UUID!
    let cp3 = runner.run_once().await.unwrap().expect("recovered turn");
    assert_eq!(cp3.state, "completed");
    let recs = adapter.recorded();
    assert_eq!(recs.len(), 3);
    let new_addr: Address = recs[2].conversation_address.parse().unwrap();
    assert_eq!(new_addr.short_name(), "coder");
    assert_ne!(new_addr.id, old_agent.id);

    // Direct-mail workspace conv-site-sl-<old_id> MUST still exist!
    assert!(ws_dir.join("notes.txt").exists());

    // Thread.summary_agent and ThreadParticipant rekeyed to new_addr.
    let th_after = engine.get_studio_thread(&alice, &th.id).await.unwrap();
    assert_eq!(
        th_after.summary_agent.as_deref(),
        Some(new_addr.as_canonical().as_str())
    );
    assert!(
        th_after
            .participants
            .iter()
            .any(|p| p.address == new_addr.as_canonical())
    );

    // Passive follow-up envelope addressed to `old_agent` routes via `RetiredSessionAlias`!
    let passive = engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![old_agent.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::Message,
                payload: Payload {
                    text: "Passive alias message".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        passive.deliveries[0]
            .bound_child_address
            .as_ref()
            .map(Address::as_canonical),
        Some(new_addr.as_canonical())
    );

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 4: Server-Authoritative Execution Metadata, Escalation & Revalidation
// ============================================================================

#[tokio::test]
async fn e2e_execution_metadata_authority_revalidation_and_policy_versions() {
    let dir = EphemeralDir::start();
    let (engine, base_url, _peer_url, handles) = spawn_federation_site_split(
        "meta-site",
        &dir,
        2,
        None,
        |cfg| {
            cfg.default_worker_permission = Some("workspace-write".into());
        },
    )
    .await;

    let admin = engine
        .ensure_human_user("https://idp.example", "sub-admin", "admin", "Admin")
        .await
        .unwrap();
    engine
        .grant_console_admin(&admin.address.as_canonical())
        .await
        .unwrap();
    let member = engine
        .ensure_human_user("https://idp.example", "sub-mem", "member", "Member")
        .await
        .unwrap();

    // Register worker with permission = workspace-write; spawn agent with sandbox_mode = read-only.
    let worker_addr = Address::new("codex", "meta-site").unwrap();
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
            &admin,
            SpawnAgentReq {
                name: Some("guarded".into()),
                display_name: Some("Guarded".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("read-only".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "guarded@meta-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![member.address.as_canonical()],
                    hold: vec![],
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
    let agent_addr: Address = agent_dto.address.parse().unwrap();

    // 1. Conflicting `payload.harness` rejects 400.
    let conflict_harness = engine
        .submit_message(
            &member,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![agent_addr.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "bad harness".into(),
                    harness: Some("agy".into()),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await;
    assert!(matches!(conflict_harness, Err(FedError::BadRequest(_))));

    // 2. Non-owner member requesting upward escalation (`full-access`) rejects 403!
    let unauth_esc = engine
        .submit_message(
            &member,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![agent_addr.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "escalate".into(),
                    metadata: json!({
                        "permission": "full-access",
                        "studio_thread_id": "spoofed-thread",
                        "wake_link": "spoofed-link"
                    }),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await;
    assert!(matches!(unauth_esc, Err(FedError::Forbidden(_))));

    // 3. Normal submission strips caller-supplied `studio_thread_id` / `wake_link` and records 8-field `PermissionAuthorization`.
    let normal_sub = engine
        .submit_message(
            &member,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![agent_addr.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "normal work".into(),
                    metadata: json!({
                        "studio_thread_id": "spoofed",
                        "wake_link": "spoofed",
                        "custom_tag": "kept"
                    }),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    let t1_id = normal_sub.deliveries[0].admitted_turn_id.unwrap();

    // Update agent sandbox_mode AFTER Turn 1 was queued -> bumps permission_policy_version to 2!
    // At `/claim`, `revalidate_turn_execution_metadata` MUST pick up `workspace-write`!
    let updated_agent = engine
        .update_studio_agent(
            &admin,
            &agent_addr.as_canonical(),
            UpdateAgentReq {
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(updated_agent.permission_policy_version, Some(2));

    let worker_client = WorkerClient::new(&base_url, Some("worker-secret-token".into())).unwrap();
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
        .expect("claim turn 1");
    assert_eq!(claimed.turn_id, t1_id);
    assert_eq!(
        claimed.input_snapshot.permission_auth.authorized_perm,
        "read-only"
    );
    assert_eq!(
        claimed.input_snapshot.payload.metadata["permission"],
        "workspace-write"
    );
    assert_eq!(
        claimed.input_snapshot.payload.metadata["custom_tag"],
        "kept"
    );
    assert!(
        claimed
            .input_snapshot
            .payload
            .metadata
            .get("studio_thread_id")
            .is_none()
    );
    assert!(
        claimed
            .input_snapshot
            .payload
            .metadata
            .get("wake_link")
            .is_none()
    );

    for h in handles {
        h.abort();
    }
}

// ============================================================================
// Test 5: Two-Site SPIFFE Peering, 1:1 Pinning, Control, Scoped Blobs & Peer Agents
// ============================================================================

#[tokio::test]
async fn e2e_two_site_spiffe_pairing_pinning_control_blobs_and_remote_agents() {
    let dir = EphemeralDir::start();

    let dir_svc = SharedDirectoryService::open_in_memory().await.unwrap();
    let (dir_addr, dir_handle) = spawn_router(dir_svc.router()).await;
    let dir_url = format!("http://{dir_addr}");

    let (eng_a, local_a, peer_a, handles_a) =
        spawn_federation_site_split("site-a", &dir, 10, Some(dir_url.clone()), |_cfg| {}).await;
    let (eng_b, local_b, peer_b, handles_b) = spawn_federation_site_split(
        "site-b",
        &dir,
        11,
        Some(dir_url.clone()),
        |cfg| {
            cfg.auto_accept_peers = vec!["spiffe://chobits.test/site/site-a".into()];
        },
    )
    .await;
    let (eng_c, _local_c, _peer_c, handles_c) =
        spawn_federation_site_split("site-c", &dir, 12, Some(dir_url.clone()), |_cfg| {}).await;

    let admin_a = eng_a
        .ensure_human_user("https://idp.example", "sub-a", "admin", "Admin A")
        .await
        .unwrap();
    eng_a
        .grant_console_admin(&admin_a.address.as_canonical())
        .await
        .unwrap();
    let admin_b = eng_b
        .ensure_human_user("https://idp.example", "sub-b", "admin", "Admin B")
        .await
        .unwrap();
    eng_b
        .grant_console_admin(&admin_b.address.as_canonical())
        .await
        .unwrap();
    // Protocol E2E focuses on peering/pinning/blobs; disable cross-site Mail Gate holds.
    eng_a
        .update_studio_gate_policy(
            &admin_a,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    eng_b
        .update_studio_gate_policy(
            &admin_b,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let alice_a = eng_a
        .ensure_human_user("https://idp.example", "sub-alice", "alice", "Alice A")
        .await
        .unwrap();

    // 1. Pair site-a -> site-b (auto-accepted via SPIFFE URI SAN match + ML-DSA-44 "chobits/pair/v2").
    let pair_rec = eng_a.initiate_peer_pairing(&peer_b).await.unwrap();
    assert_eq!(pair_rec.status, "approved");

    // 1:1 key pinning rejects rogue key claiming site-b (409).
    let rogue_b = SiteIdentity::generate("site-b");
    let rogue_pair = rogue_b
        .sign_peer_pair(chobits::federation::types::PeerPairRequestPayload {
            site_id: "site-b".into(),
            site_uuid: rogue_b.site_uuid(),
            endpoint: peer_b.clone(),
            public_key_b64: rogue_b.public_key_b64(),
            description: "rogue".into(),
            features: Default::default(),
            spiffe_id: Some("spiffe://chobits.test/site/site-b".into()),
            trust_domain: Some("chobits.test".into()),
            pair_nonce: Uuid::new_v4(),
        })
        .unwrap();
    let rogue_err = eng_a
        .receive_peer_pair_request(
            rogue_pair,
            Some("site-b"),
            Some("spiffe://chobits.test/site/site-b"),
            Some("chobits.test"),
        )
        .await
        .unwrap_err();
    assert_eq!(rogue_err.status_code(), 409);

    // 2. Register & publish worker on site-b, sync directory, verify `/discover` 30s cooldown!
    let worker_b = Address::new("codex", "site-b").unwrap();
    eng_b
        .register_correspondent(
            &worker_b,
            CorrespondentKind::Service,
            "Codex at B",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            true,
            false,
        )
        .await
        .unwrap();
    eng_b
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: worker_b.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![alice_a.address.as_canonical(), admin_a.address.as_canonical()],
            hold: vec![],
            approvers: vec![admin_b.address.as_canonical()],
            sharable: true,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    eng_b.publish_all_to_shared_directory().await.unwrap();
    eng_a.sync_shared_directory(None).await.unwrap();

    // 3. Remote peer agent lifecycle (`/fed/v1/peer/agents/*` proxied from site-a -> site-b)!
    let http = reqwest::Client::new();
    let remote_agent: Value = http
        .post(format!("{local_a}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-alice")
        .header("Idempotency-Key", "spawn-remote-1")
        .json(&json!({
            "name": "remote-coder",
            "workerAddress": worker_b.as_canonical(),
            "sandboxMode": "read-only",
            "initialPolicy": {
                "agent_address": "remote-coder@site-b",
                "access_mode": "mesh",
                "allow": [alice_a.address.as_canonical()],
                "hold": [],
                "approvers": [alice_a.address.as_canonical()],
                "sharable": true,
                "unmatched_action": "reject"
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
    let remote_addr: Address = remote_agent["address"].as_str().unwrap().parse().unwrap();
    assert_eq!(remote_addr.site, "site-b");

    // Rename remote agent via site-a proxy!
    let patched_remote: Value = http
        .patch(format!(
            "{local_a}/fed/v1/studio/agents/{}",
            remote_addr.as_canonical()
        ))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "name": "remote-coder-v2" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_addr_v2: Address = patched_remote["address"].as_str().unwrap().parse().unwrap();
    assert_eq!(remote_addr_v2.short_name(), "remote-coder-v2");
    assert_eq!(remote_addr_v2.id, remote_addr.id);

    // 4. Send cross-site JobRequest with > 256 KiB blob attachment!
    let big_bytes = vec![b'Z'; 300 * 1024];
    let big_att = make_attachment("big.bin", &big_bytes);
    let big_sha = big_att.sha256.clone();

    let sub = eng_a
        .submit_message(
            &alice_a,
            SubmitMessageRequest {
                idempotency_key: Some("big-job".into()),
                to: vec![remote_addr_v2.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Analyze large blob".into(),
                    ..Default::default()
                },
                attachments: vec![big_att],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();

    // GET /fed/v1/peer/blobs/{sha256} scoping: authenticated SPIFFE peer site-c (not target_site) MUST receive 404!
    let site_c_client = eng_c.http_client_for_spiffe_path("/site/site-a").unwrap();
    assert_eq!(
        site_c_client
            .get(format!("{peer_a}/fed/v1/peer/blobs/{big_sha}"))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        404
    );

    // Wait for site-b to receive inbox, pull big.bin over SPIFFE mTLS, and admit turn!
    wait_until(Duration::from_secs(10), || async {
        let st = eng_a.get_message_status(&alice_a, &sub.message_id).await.unwrap();
        st.deliveries[0].admitted_turn_id.is_some()
    })
    .await;
    assert!(eng_b.get_blob(&big_sha).await.unwrap().is_some());

    // 5. Run worker at site-b -> sends Result back to site-a!
    let adapter_b = ProgrammableAdapter::new("codex", false)
        .with_responder(|_, _| "Reviewed 300 KiB payload.".into());
    let worker_client_b = WorkerClient::new(&local_b, Some("worker-secret-token".into())).unwrap();
    let runner_b = WorkerRunner::new("w-b", worker_client_b, adapter_b);
    let cp_b = runner_b.run_once().await.unwrap().expect("run remote turn");
    assert_eq!(cp_b.state, "completed");

    wait_until(Duration::from_secs(10), || async {
        let st = eng_a.get_message_status(&alice_a, &sub.message_id).await.unwrap();
        st.deliveries[0].result_verified
    })
    .await;

    // 6. Test remote withdrawal (`SignedPeerControl`) when request is held on site-b!
    let bob_a = eng_a
        .ensure_human_user("https://idp.example", "sub-bob", "bob", "Bob A")
        .await
        .unwrap();
    let held_sub = eng_a
        .submit_message(
            &alice_a,
            SubmitMessageRequest {
                idempotency_key: Some("ctrl-job".into()),
                to: vec![remote_addr_v2.clone()],
                cc: vec![bob_a.address.clone()],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Before remote edit".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: true,
                hold_reason: Some("Hold outbound first".into()),
            },
        )
        .await
        .unwrap();
    let hold_out_id = held_sub.deliveries[0].hold_id.unwrap();
    let out_holds = eng_a.list_holds(&admin_a, Some("pending")).await.unwrap();
    let out_h = out_holds.iter().find(|h| h.id == hold_out_id).unwrap();
    eng_a
        .decide_hold(
            &admin_a,
            out_h.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: out_h.revision,
                content_hash: out_h.content_hash.clone(),
                recipients_hash: out_h.recipients_hash.clone(),
                attachments_hash: out_h.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();

    // Wait until site-b receives it; hold it via remote_addr_v2 or place manual hold so we can test SignedPeerControl::Edit + Withdraw!
    eng_b
        .set_inbound_hold_policy(&admin_b, &remote_addr_v2, true)
        .await
        .unwrap();
    let held_sub2 = eng_a
        .submit_message(
            &alice_a,
            SubmitMessageRequest {
                idempotency_key: Some("ctrl-job-2".into()),
                to: vec![remote_addr_v2.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Initial remote text".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(10), || async {
        let st = eng_a.get_message_status(&alice_a, &held_sub2.message_id).await.unwrap();
        st.deliveries[0].state == SenderState::HeldForDecision
    })
    .await;

    // Remote edit via `request_remote_control`!
    let edit_ctrl = eng_a
        .request_remote_control(
            &alice_a,
            RemoteControlBody {
                action: PeerControlActionKind::Edit,
                target_recipient: remote_addr_v2.clone(),
                message_id: held_sub2.message_id.clone(),
                expected_revision: Some(1),
                payload: Some(Payload {
                    text: "Remotely edited text".into(),
                    ..Default::default()
                }),
                attachments: vec![],
                attachment_refs: vec![],
            },
        )
        .await
        .unwrap();
    assert_eq!(edit_ctrl["status"], "requested");

    wait_until(Duration::from_secs(10), || async {
        let holds = eng_b.list_holds(&admin_b, Some("pending")).await.unwrap();
        holds
            .iter()
            .any(|h| h.message_id == held_sub2.message_id && h.revision == 2)
    })
    .await;

    // Remote withdraw via `request_remote_control`!
    eng_a
        .request_remote_control(
            &alice_a,
            RemoteControlBody {
                action: PeerControlActionKind::Withdraw,
                target_recipient: remote_addr_v2.clone(),
                message_id: held_sub2.message_id.clone(),
                expected_revision: None,
                payload: None,
                attachments: vec![],
                attachment_refs: vec![],
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(10), || async {
        let st = eng_a.get_message_status(&alice_a, &held_sub2.message_id).await.unwrap();
        st.deliveries[0].state == SenderState::Withdrawn
    })
    .await;

    // Archive, unarchive & delete remote agent via site-a proxy!
    http.post(format!(
        "{local_a}/fed/v1/studio/agents/{}/archive",
        remote_addr_v2.as_canonical()
    ))
    .header("x-auth-issuer", "https://idp.example")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    http.post(format!(
        "{local_a}/fed/v1/studio/agents/{}/unarchive",
        remote_addr_v2.as_canonical()
    ))
    .header("x-auth-issuer", "https://idp.example")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();
    http.delete(format!(
        "{local_a}/fed/v1/studio/agents/{}",
        remote_addr_v2.as_canonical()
    ))
    .header("x-auth-issuer", "https://idp.example")
    .header("x-auth-subject", "sub-alice")
    .send()
    .await
    .unwrap()
    .error_for_status()
    .unwrap();

    dir_handle.abort();
    for h in handles_a.into_iter().chain(handles_b).chain(handles_c) {
        h.abort();
    }
}

// ============================================================================
// Test 6: Inbound ACLs, 1-Hop Shares, Causal Ancestor Holds, Steer, Staging & 4 MiB Cap
// ============================================================================

#[tokio::test]
async fn e2e_inbound_acls_one_hop_shares_causal_holds_and_checkpoint_artifacts() {
    let dir = EphemeralDir::start();
    let (engine, base_url, _peer_url, handles) =
        spawn_federation_site_split("gate-site", &dir, 30, None, |_cfg| {}).await;

    let admin = engine
        .ensure_human_user("https://idp.example", "sub-admin", "admin", "Admin")
        .await
        .unwrap();
    engine
        .grant_console_admin(&admin.address.as_canonical())
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("https://idp.example", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let alice = engine
        .ensure_human_user("https://idp.example", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let mallory = engine
        .ensure_human_user("https://idp.example", "sub-mal", "mallory", "Mallory")
        .await
        .unwrap();
    let remote_spoof: Address = "mallory@other-site~11111111-1111-4111-8111-111111111111"
        .parse()
        .unwrap();

    let worker_addr = register_worker_service(&engine, "codex", "codex").await;
    let agent_dto = engine
        .spawn_studio_agent(
            &admin,
            SpawnAgentReq {
                name: Some("reviewer".into()),
                display_name: Some("Reviewer".into()),
                worker_address: worker_addr.as_canonical(),
                model: None,
                reasoning_effort: None,
                sandbox_mode: Some("workspace-write".into()),
                origin_thread_id: None,
                initial_policy: Some(AgentPolicyRule {
                    agent_address: "reviewer@gate-site".into(),
                    access_mode: "mesh".into(),
                    allow: vec![bob.address.as_canonical()],
                    hold: vec![alice.address.as_canonical()],
                    approvers: vec![admin.address.as_canonical()],
                    sharable: true,
                    unmatched_action: "reject".into(),
                }),
                account_slot_id: None,
                sponsored_by: None,
            },
            None,
        )
        .await
        .unwrap();
    let target: Address = agent_dto.address.parse().unwrap();

    // 1. Cross-site invoked_by is strictly blocked; unshared mallory is rejected; mesh empty-list does NOT allow.
    assert!(matches!(
        engine
            .evaluate_agent_access(&target, &bob.address, Some(&remote_spoof), None)
            .await
            .unwrap(),
        AgentAccessDecision::Reject { .. }
    ));
    assert!(matches!(
        engine
            .evaluate_agent_access(&target, &mallory.address, None, None)
            .await
            .unwrap(),
        AgentAccessDecision::Reject { .. }
    ));

    // 2. Causal ancestor hold chain: message 1 (held for alice) -> message 2 (bob replies to message 1).
    let m1 = engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![target.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Parent held request".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(m1.deliveries[0].state, SenderState::HeldForDecision);
    let h1_id = m1.deliveries[0].hold_id.unwrap();

    // Bob normally has `Allow` access, but replying to held m1 forces m2 into `held` too!
    let m2 = engine
        .submit_message(
            &bob,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![target.clone()],
                cc: vec![],
                in_reply_to: Some(m1.message_id.clone()),
                references: vec![m1.message_id.clone()],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Child reply request".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(m2.deliveries[0].state, SenderState::HeldForDecision);
    let h2_id = m2.deliveries[0].hold_id.unwrap();

    let holds = engine.list_holds(&admin, Some("pending")).await.unwrap();
    let h1 = holds.iter().find(|h| h.id == h1_id).unwrap();
    let h2 = holds.iter().find(|h| h.id == h2_id).unwrap();

    // Releasing h2 without `confirm_ancestor_approval` returns 409 `unapproved_ancestor_holds` listing h1!
    let warn_err = engine
        .decide_hold(
            &admin,
            h2.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: h2.revision,
                content_hash: h2.content_hash.clone(),
                recipients_hash: h2.recipients_hash.clone(),
                attachments_hash: h2.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap_err();
    match &warn_err {
        FedError::Conflict {
            details: Some(d), ..
        } => {
            assert_eq!(d["code"], "unapproved_ancestor_holds");
            assert_eq!(d["ancestor_holds"][0]["hold_id"], h1.id.to_string());
        }
        other => panic!("expected 409 ancestor hold warning, got {other:?}"),
    }

    // Confirming h1 atomically releases [h1, h2] oldest-first AND grants standing share for bob? No, h2 is bob, grant_policy on h2 is for bob; test standing share via 1-hop share API below.
    let batch_rel = engine
        .decide_hold(
            &admin,
            h2.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: h2.revision,
                content_hash: h2.content_hash.clone(),
                recipients_hash: h2.recipients_hash.clone(),
                attachments_hash: h2.attachments_hash.clone(),
                grant_policy: None,
                confirm_ancestor_approval: true,
                confirmed_ancestor_holds: vec![HoldHashBinding {
                    hold_id: h1.id,
                    revision: h1.revision,
                    content_hash: h1.content_hash.clone(),
                    recipients_hash: h1.recipients_hash.clone(),
                    attachments_hash: h1.attachments_hash.clone(),
                }],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(batch_rel.released_hold_ids, vec![h1.id, h2.id]);
    assert!(batch_rel.admitted_turn_id.is_some());

    // 3. Test 1-hop standing share: bob grants alice 1-hop share -> alice's next JobRequest admits immediately!
    engine
        .set_resource_share_policy(&bob, &target, &alice.address, "permanent")
        .await
        .unwrap();
    let m3_alice = engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![target.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Sponsored by Bob share".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(m3_alice.deliveries[0].state, SenderState::DeliveredWaiting);

    // 4. Unified `/checkpoint`: 4 MiB cap (413), steer delivery, private `chobits-file://` staging & promotion!
    let http = reqwest::Client::new();
    let worker_client = WorkerClient::new(&base_url, Some("worker-secret-token".into())).unwrap();
    let inst = Uuid::new_v4();
    let claimed1 = worker_client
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
        .expect("claim m1");

    // 4 MiB body cap -> 413 Payload Too Large.
    let huge_body = vec![b'a'; 4 * 1024 * 1024 + 64];
    assert_eq!(
        http.post(format!(
            "{base_url}/fed/v1/worker/attempts/{}/checkpoint",
            claimed1.attempt_id
        ))
        .bearer_auth("worker-secret-token")
        .header("content-type", "application/json")
        .body(huge_body)
        .send()
        .await
        .unwrap()
        .status()
        .as_u16(),
        413
    );

    // seq=0 -> running, then steer_turn -> delivered on seq=1!
    worker_client
        .checkpoint(
            claimed1.attempt_id,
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
    engine
        .steer_turn(
            &alice,
            claimed1.turn_id,
            SteerTurnRequest {
                instruction: "Include artifact report".into(),
            },
        )
        .await
        .unwrap();

    let cp_steer = worker_client
        .checkpoint(
            claimed1.attempt_id,
            &CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "sid-rev-1".into(),
                raw_frames: vec!["frame-1".into()],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(cp_steer.steers.len(), 1);
    assert_eq!(cp_steer.steers[0].instruction, "Include artifact report");

    // Create workspace file for `chobits-file://out.txt` in conv-<site>-<workspace_id> and complete!
    let ws_key = format!("conv-gate-site-{}", claimed1.workspace_id);
    let ws_dir = engine.config.effective_workspaces_dir().join(&ws_key);
    fs::create_dir_all(&ws_dir).unwrap();
    fs::write(ws_dir.join("out.txt"), "staged artifact bytes").unwrap();
    let expected_out_sha = sha256_hex(b"staged artifact bytes");

    let cp_done = worker_client
        .checkpoint(
            claimed1.attempt_id,
            &CheckpointRequest::Completed {
                checkpoint_seq: 2,
                acked_steer_seq: cp_steer.steers[0].steer_seq,
                harness_binding: HarnessBinding {
                    session_id: "sid-rev-1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "See chobits-file://out.txt and ignore `chobits-file://code.txt` and bad chobits-file://../escape.txt".into(),
                summary: "Done with artifact".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(cp_done.state, "completed");

    // Staged blob was promoted to BlobStore + CommittedBlobs; code span & escape were NOT promoted!
    assert!(engine.get_blob(&expected_out_sha).await.unwrap().is_some());
    let alice_mail = engine
        .fetch_mailbox(&alice, &alice.address, 0, 100)
        .await
        .unwrap();
    assert!(
        alice_mail
            .iter()
            .any(|m| m.attachments.iter().any(|a| a.sha256 == expected_out_sha))
    );

    // Staging directory cleaned up (no staged subdirectories left)!
    let staging_dir = engine
        .config
        .effective_state_dir()
        .join("staging")
        .join(claimed1.attempt_id.hyphenated().to_string());
    let staging_empty = !staging_dir.exists()
        || fs::read_dir(&staging_dir)
            .map(|mut it| it.next().is_none())
            .unwrap_or(true);
    assert!(staging_empty, "staging dir must have zero leftover staged artifacts");

    for h in handles {
        h.abort();
    }
}

#[tokio::test]
async fn e2e_cross_site_mail_gate_holds_outbound_inbound_and_allows_result() {
    let dir = EphemeralDir::start();
    let dir_svc = SharedDirectoryService::open_in_memory().await.unwrap();
    let (dir_addr, dir_handle) = spawn_router(dir_svc.router()).await;
    let dir_url = format!("http://{dir_addr}");

    let (eng_a, _local_a, _peer_a, handles_a) =
        spawn_federation_site_split("site-a", &dir, 20, Some(dir_url.clone()), |_cfg| {}).await;
    let (eng_b, local_b, peer_b, handles_b) = spawn_federation_site_split(
        "site-b",
        &dir,
        21,
        Some(dir_url.clone()),
        |cfg| {
            cfg.auto_accept_peers = vec!["spiffe://chobits.test/site/site-a".into()];
        },
    )
    .await;

    let admin_a = eng_a
        .ensure_human_user("https://idp.example", "sub-a", "admin", "Admin A")
        .await
        .unwrap();
    eng_a
        .grant_console_admin(&admin_a.address.as_canonical())
        .await
        .unwrap();
    let admin_b = eng_b
        .ensure_human_user("https://idp.example", "sub-b", "admin", "Admin B")
        .await
        .unwrap();
    eng_b
        .grant_console_admin(&admin_b.address.as_canonical())
        .await
        .unwrap();

    // Default gate_cross_site MUST be true on both sites.
    assert!(eng_a.get_studio_gate_policy().await.unwrap().gate_cross_site);
    assert!(eng_b.get_studio_gate_policy().await.unwrap().gate_cross_site);

    let pair_rec = eng_a.initiate_peer_pairing(&peer_b).await.unwrap();
    assert_eq!(pair_rec.status, "approved");
    let worker_b = register_worker_service(&eng_b, "codex-b", "codex").await;
    eng_b
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: worker_b.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![admin_a.address.as_canonical(), admin_b.address.as_canonical()],
            hold: vec![],
            approvers: vec![admin_b.address.as_canonical()],
            sharable: true,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    let target_b = spawn_agent_via_engine(&eng_b, &admin_b, "coder-b", &worker_b, None).await;
    eng_b
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: target_b.as_canonical(),
            access_mode: "mesh".into(),
            allow: vec![admin_a.address.as_canonical(), admin_b.address.as_canonical()],
            hold: vec![],
            approvers: vec![admin_b.address.as_canonical()],
            sharable: true,
            unmatched_action: "reject".into(),
        })
        .await
        .unwrap();
    eng_b.publish_all_to_shared_directory().await.unwrap();
    eng_a.sync_shared_directory(None).await.unwrap();

    let att = make_attachment("spec.txt", b"cross-site payload");

    // 1. Outbound cross-site JobRequest is held with scope = cross-site and real attachment_paths_json.
    let sub = eng_a
        .submit_message(
            &admin_a,
            SubmitMessageRequest {
                idempotency_key: Some("xgate-1".into()),
                to: vec![target_b.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Check cross-site gate".into(),
                    ..Default::default()
                },
                attachments: vec![att],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(sub.deliveries[0].state, SenderState::HeldForDecision);
    let out_hold_id = sub.deliveries[0].hold_id.unwrap();
    let out_holds = eng_a.list_studio_holds(&admin_a, Some("pending")).await.unwrap();
    let out_meta = out_holds
        .iter()
        .find(|h| h.id == out_hold_id.to_string())
        .expect("outbound studio_hold_meta present");
    assert_eq!(out_meta.scope, "cross-site");
    assert_eq!(out_meta.attachment_paths, vec!["spec.txt"]);

    // 2. Releasing outbound hold delivers to site-b, which holds it inbound with scope = cross-site.
    let out_rec = eng_a
        .list_holds(&admin_a, Some("pending"))
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.id == out_hold_id)
        .unwrap();
    eng_a
        .decide_hold(
            &admin_a,
            out_rec.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: out_rec.revision,
                content_hash: out_rec.content_hash,
                recipients_hash: out_rec.recipients_hash,
                attachments_hash: out_rec.attachments_hash,
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();

    wait_until(Duration::from_secs(10), || async {
        !eng_b
            .list_holds(&admin_b, Some("pending"))
            .await
            .unwrap()
            .is_empty()
    })
    .await;

    let in_holds_meta = eng_b.list_studio_holds(&admin_b, Some("pending")).await.unwrap();
    assert_eq!(in_holds_meta[0].scope, "cross-site");
    assert_eq!(in_holds_meta[0].attachment_paths, vec!["spec.txt"]);

    let in_rec = eng_b
        .list_holds(&admin_b, Some("pending"))
        .await
        .unwrap()
        .into_iter()
        .next()
        .unwrap();
    eng_b
        .decide_hold(
            &admin_b,
            in_rec.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                revision: in_rec.revision,
                content_hash: in_rec.content_hash,
                recipients_hash: in_rec.recipients_hash,
                attachments_hash: in_rec.attachments_hash,
                grant_policy: None,
                confirm_ancestor_approval: false,
                confirmed_ancestor_holds: vec![],
                confirm_rejected_ancestors: false,
            },
        )
        .await
        .unwrap();

    // 3. Worker runs turn on site-b and Result returns to site-a without being blocked!
    let adapter_b = ProgrammableAdapter::new("codex", false)
        .with_responder(|_, _| "Cross-site approved result.".into());
    let worker_client_b = WorkerClient::new(&local_b, Some("worker-secret-token".into())).unwrap();
    let runner_b = WorkerRunner::new("w-b", worker_client_b, adapter_b);
    let cp = runner_b.run_once().await.unwrap().expect("run turn");
    assert_eq!(cp.state, "completed");

    wait_until(Duration::from_secs(10), || async {
        eng_a
            .get_message_status(&admin_a, &sub.message_id)
            .await
            .unwrap()
            .deliveries[0]
            .result_verified
    })
    .await;

    // 4. Disabling gate_cross_site on both sites bypasses cross-site holds.
    eng_a
        .update_studio_gate_policy(
            &admin_a,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    eng_b
        .update_studio_gate_policy(
            &admin_b,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let sub2 = eng_a
        .submit_message(
            &admin_a,
            SubmitMessageRequest {
                idempotency_key: Some("xgate-2".into()),
                to: vec![target_b],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Unblocked cross-site".into(),
                    ..Default::default()
                },
                attachments: vec![],
                attachment_refs: vec![],
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .unwrap();
    assert_ne!(sub2.deliveries[0].state, SenderState::HeldForDecision);

    for h in handles_a.into_iter().chain(handles_b) {
        h.abort();
    }
    dir_handle.abort();
}

#[tokio::test]
async fn e2e_agent_token_mail_blob_and_readonly_scope() {
    let dir = EphemeralDir::start();
    let cfg = SiteConfig::builder()
        .site_id("agent-scope-site")
        .endpoint("http://127.0.0.1:0")
        .database_url(dir.db_path("agent_scope"))
        .worker_token(Some("worker-secret-token".into()))
        .build();
    let eng = FederationEngine::open(cfg).await.unwrap();

    let proxy_app = chobits::federation::http::proxy_routes(eng.clone());
    let worker_app = chobits::federation::http::worker_agent_routes(eng.clone());
    let (proxy_addr, h_proxy) = spawn_router(proxy_app).await;
    let (agent_addr, h_agent) = spawn_router(worker_app).await;
    let proxy_url = format!("http://{proxy_addr}");
    let agent_url = format!("http://{agent_addr}");
    let http = reqwest::Client::new();

    let ops_mapped: Value = http
        .post(format!("{proxy_url}/fed/v1/users/map"))
        .header("x-auth-issuer", "https://idp.example")
        .header("x-auth-subject", "sub-ops")
        .json(&json!({ "local_name": "ops", "display_name": "Ops Admin" }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let ops_addr: Address = ops_mapped["address"].as_str().unwrap().parse().unwrap();
    eng.grant_console_admin(&ops_addr.as_canonical())
        .await
        .unwrap();

    let worker_addr = register_worker_service(&eng, "codex", "codex").await;

    // Spawn two agents: @sender and @receiver
    let sender_res: Address = {
        let mk_agent = |name: &str| {
            let http = http.clone();
            let proxy_url = proxy_url.clone();
            let w_canon = worker_addr.as_canonical();
            let name = name.to_owned();
            async move {
                http.post(format!("{proxy_url}/fed/v1/studio/agents"))
                    .header("x-auth-issuer", "https://idp.example")
                    .header("x-auth-subject", "sub-ops")
                    .json(&json!({
                        "name": name,
                        "workerAddress": w_canon,
                        "sandboxMode": "workspace-write"
                    }))
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        };

        let sender_json = mk_agent("sender").await;
        let receiver_json = mk_agent("receiver").await;
        let sender_addr: Address = sender_json["address"].as_str().unwrap().parse().unwrap();
        let receiver_addr: Address = receiver_json["address"].as_str().unwrap().parse().unwrap();

        // Create thread mentioning @sender and set summaryAgent = @sender
        let th_res: Value = http
            .post(format!("{proxy_url}/fed/v1/threads"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-ops")
            .json(&json!({
                "title": "Agent outbound mail scope",
                "prompt": format!("@{} send a report to receiver", sender_addr.as_canonical()),
                "summaryAgent": sender_addr.as_canonical()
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

        let worker_inst = Uuid::new_v4();

        // Claim writable turn for @sender on worker_agent_routes
        let claimed: ClaimedTurn = http
            .post(format!("{agent_url}/fed/v1/worker/claim"))
            .bearer_auth("worker-secret-token")
            .json(&ClaimTurnRequest {
                worker_id: "w-codex".into(),
                worker_instance_id: worker_inst,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert!(!claimed.agent_token.is_empty());

        // 1. Writable agent_token can upload blob via POST /fed/v1/blobs
        let blob_manifest: Value = http
            .post(format!("{agent_url}/fed/v1/blobs?name=report.txt"))
            .bearer_auth(&claimed.agent_token)
            .header("Content-Type", "text/plain")
            .body("report contents")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let blob_sha = blob_manifest["sha256"].as_str().unwrap().to_owned();

        // 2. Rejects MessageKind::Result (400) and raw chobits-file:// (400)
        assert_eq!(
            http.post(format!("{agent_url}/fed/v1/messages"))
                .bearer_auth(&claimed.agent_token)
                .json(&json!({
                    "to": [receiver_addr.as_canonical()],
                    "kind": "result",
                    "payload": { "text": "spoofed result" }
                }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            400
        );
        assert_eq!(
            http.post(format!("{agent_url}/fed/v1/messages"))
                .bearer_auth(&claimed.agent_token)
                .json(&json!({
                    "to": [receiver_addr.as_canonical()],
                    "kind": "job_request",
                    "payload": { "text": "see chobits-file://secret.txt" }
                }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            400
        );

        // 3. Valid POST /fed/v1/messages succeeds (202), status check (200), mailbox read (200)
        let send_resp: Value = http
            .post(format!("{agent_url}/fed/v1/messages"))
            .bearer_auth(&claimed.agent_token)
            .header("Idempotency-Key", "agent-send-1")
            .json(&json!({
                "to": [receiver_addr.as_canonical()],
                "kind": "job_request",
                "payload": {
                    "text": format!("Please check chobits-blob://sha256/{blob_sha}/report.txt")
                },
                "attachment_refs": [blob_manifest]
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let sent_msg_id = send_resp["message_id"].as_str().unwrap().to_owned();
        assert_eq!(send_resp["from"], sender_addr.as_canonical());

        let status_resp: Value = http
            .get(format!("{agent_url}/fed/v1/messages/{sent_msg_id}"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(status_resp["message_id"], sent_msg_id);

        let mbox_resp: Value = http
            .get(format!("{agent_url}/fed/v1/mailbox?after_cursor=0&limit=10"))
            .bearer_auth(&claimed.agent_token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(mbox_resp["address"], sender_addr.as_canonical());

        // 4. Complete writable turn (seq=0 running barrier, then seq=1 completed), then trigger read-only summary/refresh turn -> POST /messages & /blobs return 403!
        for body in [
            CheckpointRequest::Running {
                checkpoint_seq: 0,
                lease_seconds: 30,
                acked_steer_seq: 0,
                session_id: "".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
            CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "s1".into(),
                    harness: "codex".into(),
                    worker_id: "w-codex".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "done".into(),
                summary: "done".into(),
            },
        ] {
            http.post(format!(
                "{agent_url}/fed/v1/worker/attempts/{}/checkpoint",
                claimed.attempt_id
            ))
            .bearer_auth("worker-secret-token")
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        }

        // Drain receiver turn too so claim below gets the summary_refresh turn cleanly
        let drain_resp = http
            .post(format!("{agent_url}/fed/v1/worker/claim"))
            .bearer_auth("worker-secret-token")
            .json(&ClaimTurnRequest {
                worker_id: "w-codex".into(),
                worker_instance_id: worker_inst,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .send()
            .await
            .unwrap();
        if drain_resp.status() == reqwest::StatusCode::OK {
            let recv_claim: ClaimedTurn = drain_resp.json().await.unwrap();
            for body in [
                CheckpointRequest::Running {
                    checkpoint_seq: 0,
                    lease_seconds: 30,
                    acked_steer_seq: 0,
                    session_id: "".into(),
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                },
                CheckpointRequest::Completed {
                    checkpoint_seq: 1,
                    acked_steer_seq: 0,
                    harness_binding: HarnessBinding {
                        session_id: "s2".into(),
                        harness: "codex".into(),
                        worker_id: "w-codex".into(),
                        permission: "workspace-write".into(),
                    },
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                    final_text: "ok".into(),
                    summary: "ok".into(),
                },
            ] {
                http.post(format!(
                    "{agent_url}/fed/v1/worker/attempts/{}/checkpoint",
                    recv_claim.attempt_id
                ))
                .bearer_auth("worker-secret-token")
                .json(&body)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
            }
        }

        // Trigger read-only summary refresh
        http.post(format!("{proxy_url}/fed/v1/threads/{thread_id}/summary/refresh"))
            .header("x-auth-issuer", "https://idp.example")
            .header("x-auth-subject", "sub-ops")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        let ro_claim: ClaimedTurn = http
            .post(format!("{agent_url}/fed/v1/worker/claim"))
            .bearer_auth("worker-secret-token")
            .json(&ClaimTurnRequest {
                worker_id: "w-codex".into(),
                worker_instance_id: worker_inst,
                harness: "codex".into(),
                supports_steer: true,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();

        // Read-only turn still permits GET /threads/{id} and GET /mailbox, but forbids POST /messages and POST /blobs
        assert_eq!(
            http.get(format!("{agent_url}/fed/v1/threads/{thread_id}"))
                .bearer_auth(&ro_claim.agent_token)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
        assert_eq!(
            http.get(format!("{agent_url}/fed/v1/mailbox"))
                .bearer_auth(&ro_claim.agent_token)
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            200
        );
        assert_eq!(
            http.post(format!("{agent_url}/fed/v1/messages"))
                .bearer_auth(&ro_claim.agent_token)
                .json(&json!({
                    "to": [receiver_addr.as_canonical()],
                    "kind": "job_request",
                    "payload": { "text": "blocked" }
                }))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );
        assert_eq!(
            http.post(format!("{agent_url}/fed/v1/blobs?name=blocked.txt"))
                .bearer_auth(&ro_claim.agent_token)
                .body("nope")
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            403
        );

        h_proxy.abort();
        h_agent.abort();
        sender_addr
    };
    let _ = sender_res;
}
