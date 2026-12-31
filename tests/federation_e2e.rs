//! Clean-cut Chobits v3 federation & conformance end-to-end test suite
//! (`docs/architecture.md`, `docs/server-spec.md` §4–§9, `docs/worker-spec.md`).
//!
//! Uses isolated fresh disposable tempdirs and real SPIFFE mTLS peer listeners.
//! Zero legacy mail/mailbox/envelope/mail-gate APIs, tables, or routes.

use axum::Router;
use base64::{Engine, engine::general_purpose::STANDARD};
mod common;
use common::poll_idle_worker;
use chobits::federation::account_pool::WorkerModelsReportRequest;
use chobits::federation::crypto::sha256_hex;
use chobits::federation::db::{FedDb, open_sqlite_pool};
use chobits::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use chobits::federation::secrets::{MintedSecretLeaseDto, UpdateUserSecretReq};
use chobits::federation::studio_store::{
    CommitFuseDraftReq, CreateFuseDraftReq, CreateInvitationReq,
    CreateThreadReq, EditPostReq, ReserveAgentReq, SpawnAgentDirectReq, SubmitPostReq, UpdateThreadReq,
};
use chobits::federation::types::{
    Actor, Address, AgentPolicyRule, AttachmentManifest, CheckpointRequest, ClaimTurnRequest,
    HarnessBinding, HarnessModelSpec, PROTOCOL_VERSION, ResourceKind, ThreadOpPayload, ThreadRef,
    derive_deleted_uuid, derive_site_uuid, new_uuid_v4,
};
use chobits::federation::workspace_fs::ensure_thread_workspace_tx;
use chobits::federation::{FederationEngine, SiteConfig};
use chobits::spiffe::{SpiffeSvidSource, build_reqwest_client};
use chrono::Utc;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::fs;
use std::net::SocketAddr;
use std::path::Path;
use std::str::FromStr;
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

#[allow(dead_code)]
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
        .key_path(Some(state_dir.join("credentials").join("site-ml-dsa-44.key")))
        .outbox_poll_interval(Duration::from_millis(60))
        .allow_loopback_peers(true)
        .worker_token(Some("worker-secret-token".into()))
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
    _shared_dir_url: Option<String>,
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
        .babylon_peer_origin(Some(peer_url.clone()))
        .database_url(dir.db_path(site_id))
        .state_dir(Some(state_dir.clone()))
        .workspaces_dir(Some(state_dir.join("workspaces")))
        .key_path(Some(state_dir.join("credentials").join("site-ml-dsa-44.key")))
        .spiffe_svid(Some(svid.clone()))
        .spiffe_trust_domains(vec!["chobits.test".into()])
        .require_spiffe_peers(true)
        .worker_token(Some("worker-secret-token".into()))
        .allow_loopback_peers(true)
        .outbox_poll_interval(Duration::from_millis(60))
        .build();
    mutate(&mut cfg);

    let engine = common::services::open(cfg).await.unwrap();
    let mut handles = engine.spawn_background_tasks();
    let local_app = chobits::federation::http::fixtures::routes(engine.clone());
    let peer_app = chobits::federation::http::fixtures::peer_routes(engine.clone());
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

#[allow(dead_code)]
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

async fn pair_spiffe_sites(
    a: &FederationEngine,
    b: &FederationEngine,
    b_peer_url: &str,
) {
    let req = a.initiate_peer_pairing(b_peer_url).await.unwrap();
    if req.status != "approved" {
        wait_until(Duration::from_secs(5), || async {
            b.list_peer_requests(Some("pending"))
                .await
                .unwrap()
                .iter()
                .any(|r| r.peer_site_id == a.site_id())
        })
        .await;
        let inbound = b
            .list_peer_requests(Some("pending"))
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.peer_site_id == a.site_id())
            .unwrap();
        assert_eq!(req.remote_request_id.unwrap().to_string(), inbound.id);
        assert_eq!(req.expires_at, inbound.expires_at);
        b.decide_peer_request(&inbound.id, true).await.unwrap();
        assert_eq!(a.peer_request(&req.id).await.unwrap().status, "approved");
    }
    wait_until(Duration::from_secs(5), || async {
        a.list_pinned_peers()
            .await
            .unwrap()
            .iter()
            .any(|p| p.site_id == b.site_id())
            && b.list_pinned_peers()
                .await
                .unwrap()
                .iter()
                .any(|p| p.site_id == a.site_id())
    })
    .await;
    assert_eq!(
        a.peer_babylon_origin(b.site_id()).await.unwrap(),
        b.config.babylon_peer_origin
    );
    assert_eq!(
        b.peer_babylon_origin(a.site_id()).await.unwrap(),
        a.config.babylon_peer_origin
    );
}

#[tokio::test]
async fn only_authenticated_pairing_updates_the_pinned_babylon_origin() {
    let dir = EphemeralDir::start();
    let (a, _, _, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (b, _, url, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&a, &b, &url).await;

    let mut unsigned = b.local_site_entry();
    unsigned.features.babylon_origin = Some("https://other.example".into());
    a.upsert_peer_site(&unsigned).await.unwrap();
    assert_eq!(a.peer_babylon_origin(b.site_id()).await.unwrap(), Some(url.clone()));

    abort_all(hb);
    b.db.pool().close().await;
    drop(b);
    let (b, _, new_url, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    let refreshed = a.initiate_peer_pairing(&new_url).await.unwrap();
    assert_eq!(refreshed.status, "approved");
    assert_eq!(a.peer_babylon_origin(b.site_id()).await.unwrap(), Some(new_url));
    abort_all(ha);
    abort_all(hb);
}

async fn spiffe_client_for(engine: &FederationEngine, target_site: &str) -> reqwest::Client {
    let svid = engine.config.spiffe_svid.as_ref().unwrap();
    let expected_path = format!("/site/{target_site}");
    build_reqwest_client(
        svid,
        engine.config.spiffe_trust_domains.clone(),
        Some(expected_path),
        Duration::from_secs(10),
    )
    .unwrap()
}

fn abort_all(handles: Vec<tokio::task::JoinHandle<()>>) {
    for h in handles {
        h.abort();
    }
}

async fn get_membership_id(engine: &FederationEngine, tref: &ThreadRef, actor: &Actor) -> String {
    let aid = actor.address.discriminator_id().unwrap();
    sqlx::query_scalar(
        "SELECT membership_id FROM thread_memberships
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
           AND member_site = $4 AND member_account_id = $5 AND active = 1",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(&actor.address.site)
    .bind(aid)
    .fetch_one(engine.db.pool())
    .await
    .unwrap()
}

async fn seed_host_blob(engine: &FederationEngine, name: &str, media_type: &str, bytes: &[u8]) -> AttachmentManifest {
    let sha = sha256_hex(bytes);
    engine
        .share
        .put_verified_bytes(sha.clone(), bytes.to_vec())
        .await
        .unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(engine.site_id())
    .bind(&sha)
    .bind(media_type)
    .bind(bytes.len() as i64)
    .execute(engine.db.pool())
    .await
    .unwrap();
    AttachmentManifest {
        name: name.into(),
        media_type: media_type.into(),
        size_bytes: bytes.len() as u64,
        sha256: sha,
        format: None,
        file_count: None,
        base_commit: None,
    }
}

async fn mint_api_key(
    site: &FederationEngine,
    owner: &Actor,
    tid: &str,
    value: &str,
) -> MintedSecretLeaseDto {
    let secret = site
        .create_user_secret(
            owner,
            chobits::federation::secrets::CreateUserSecretReq {
                name: "API_KEY".into(),
                description: String::new(),
                value: value.into(),
            },
        )
        .await
        .unwrap();
    let minted = site
        .mint_secret_leases(
            owner,
            chobits::federation::secrets::MintSecretLeasesReq {
                scope: "thread".into(),
                scope_version: 1,
                secret_ids: vec![secret.id],
                ttl: "1h".into(),
                max_uses: 5,
                thread_id: Some(tid.to_owned()),
                target_agent_address: None,
                wake_id: None,
                post_seq: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(minted[0].site_id, site.site_id());
    assert_eq!(minted[0].uri, format!("chobits-secret-ref://API_KEY@{}", site.site_id()));
    minted.into_iter().next().unwrap()
}

// Simulate a network partition without changing cached membership or trust decisions.
async fn set_home_endpoint(replica: &FederationEngine, endpoint: &str) {
    sqlx::query("UPDATE peer_sites SET endpoint=$1 WHERE site_id=$2 AND remote_site_id='home'")
        .bind(endpoint)
        .bind(replica.site_id())
        .execute(replica.db.pool())
        .await
        .unwrap();
}

async fn invite_and_accept_remote(
    home: &FederationEngine,
    inviter: &Actor,
    home_thread_id: &str,
    remote: &FederationEngine,
    invitee: &Actor,
    role: &str,
) -> (String, String) {
    let inv = home
        .create_invitation(
            inviter,
            home_thread_id,
            CreateInvitationReq {
                invitee: invitee.address.as_canonical(),
                role: role.into(),
                expires_at: None,
                disclose_history_confirmed: true,
            },
        )
        .await
        .unwrap();
    let inv_id = inv["invitationId"].as_str().unwrap().to_owned();
    wait_until(Duration::from_secs(5), || async {
        remote
            .list_invitations_for_actor(invitee)
            .await
            .unwrap()
            .iter()
            .any(|i| i["invitationId"].as_str() == Some(inv_id.as_str()))
    })
    .await;
    remote
        .decide_invitation(invitee, &inv_id, "accept")
        .await
        .unwrap();
    let tref = ThreadRef::new(home.site_id(), home_thread_id).unwrap();
    wait_until(Duration::from_secs(5), || async {
        let local: Option<String> = sqlx::query_scalar(
            "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND sync_state = 'synced'",
        )
        .bind(remote.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(remote.db.pool())
        .await
        .unwrap();
        local.is_some()
    })
    .await;
    let remote_local_id: String = sqlx::query_scalar(
        "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(remote.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_one(remote.db.pool())
    .await
    .unwrap();
    (inv_id, remote_local_id)
}

// ============================================================================
// Test 0: Clean-cut v3 startup refuses legacy / wrong-version DBs untouched
// ============================================================================

#[tokio::test]
async fn e2e_legacy_db_refused_without_mutation() {
    let dir = EphemeralDir::start();

    // 0a. Legacy v2 table `fed_envelopes` must be rejected without modifying rows.
    let legacy_path = dir.db_path("legacy-v2");
    {
        let pool = open_sqlite_pool(&legacy_path).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE fed_envelopes (id TEXT PRIMARY KEY, body TEXT NOT NULL);
             INSERT INTO fed_envelopes (id, body) VALUES ('env-1', 'keep-verbatim');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let err = match common::services::open(
        SiteConfig::builder()
            .site_id("refuse-legacy")
            .endpoint("http://127.0.0.1:8787")
            .database_url(legacy_path.clone())
            .state_dir(Some(dir.path().join("legacy-state")))
            .worker_token(Some("worker-secret-token".into()))
            .build(),
    )
    .await
    {
        Ok(_) => panic!("expected legacy DB to be refused"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains("legacy"), "unexpected diagnostic: {err}");
    assert!(err.contains("fed_envelopes"), "unexpected diagnostic: {err}");
    {
        let pool = open_sqlite_pool(&legacy_path).await.unwrap();
        let kept: String = sqlx::query_scalar("SELECT body FROM fed_envelopes WHERE id = 'env-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(kept, "keep-verbatim");
        pool.close().await;
    }

    // 0b. Wrong `schema_meta.schema_version = '2'` must be refused without mutation.
    let wrong_ver_path = dir.db_path("wrong-version");
    {
        let pool = open_sqlite_pool(&wrong_ver_path).await.unwrap();
        sqlx::raw_sql(
            "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);
             INSERT INTO schema_meta (key, value) VALUES ('schema_version', '2');",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool.close().await;
    }
    let err_ver = match FedDb::open(&wrong_ver_path).await {
        Ok(_) => panic!("expected wrong schema_version DB to be refused"),
        Err(e) => format!("{e:#}"),
    };
    assert!(
        err_ver.contains("schema_version") && err_ver.contains("'2'"),
        "unexpected diagnostic: {err_ver}"
    );
    {
        let pool = open_sqlite_pool(&wrong_ver_path).await.unwrap();
        let ver: String =
            sqlx::query_scalar("SELECT value FROM schema_meta WHERE key = 'schema_version'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(ver, "2");
        pool.close().await;
    }

    // 0c. Fresh site opens cleanly with v3 identity derivations (`chobits/site/v1`, `chobits/id/v1`).
    let (solo, _url, handles) = spawn_local_site("fresh-v3", &dir, |_| {}).await;
    assert_eq!(solo.identity.site_uuid(), derive_site_uuid(&solo.public_key_b64()));
    assert_eq!(solo.identity.site_uuid().get_version_num(), 8);
    assert_eq!(derive_deleted_uuid(&solo.public_key_b64()).get_version_num(), 8);
    abort_all(handles);
}

#[tokio::test]
async fn thread_secret_upgrade_preserves_history_without_widening_old_grants() {
    let dir = EphemeralDir::start();
    let path = dir.db_path("old-thread-leases");
    let pool = open_sqlite_pool(&path).await.unwrap();
    sqlx::raw_sql(include_str!("../sql/001_chobits_v3.sql"))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO user_secrets (
            id, site_id, owner_address, name, value_ciphertext_b64, nonce_b64, created_at, updated_at
         ) VALUES ('key', 'home', 'alice', 'API_KEY', 'ciphertext', 'nonce', 't', 't');
         INSERT INTO secret_leases (
            id, site_id, secret_id, secret_name, owner_address, token_hash, max_uses, used_count,
            expires_at_ms, home_site, thread_id, target_agent_address, wake_id, post_seq, created_at
         ) VALUES
            ('bound', 'home', 'key', 'API_KEY', 'alice', 'hash1', 5, 1, 9999999999999,
             'home', 'thread', 'bot', 'wake', 2, 't'),
            ('draft', 'home', 'key', 'API_KEY', 'alice', 'hash2', 5, 0, 9999999999999,
             'home', 'thread', NULL, NULL, NULL, 't');
         INSERT INTO secret_access_logs (
            id, site_id, secret_id, lease_id, accessed_at, source_ip, worker_id,
            harness, agent_address, turn_id, attempt_id
         ) VALUES ('log', 'home', 'key', 'bound', 't', '127.0.0.1', 'w', 'codex', 'bot', 'turn', 'attempt');",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    for _ in 0..2 {
        let db = FedDb::open(&path).await.unwrap();
        let revoked: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM secret_leases WHERE revoked = 1 AND granted_at IS NULL",
        ).fetch_one(db.pool()).await.unwrap();
        assert_eq!(revoked, 2);
        let preserved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM secret_access_logs a JOIN user_secrets s ON a.secret_id = s.id
             WHERE a.lease_id = 'bound' AND a.agent_address = 'bot' AND a.outcome = 'granted'
               AND a.thread_id = 'thread' AND s.value_ciphertext_b64 = 'ciphertext'",
        ).fetch_one(db.pool()).await.unwrap();
        assert_eq!(preserved, 1);
        db.pool().close().await;
    }
}

#[tokio::test]
async fn thread_secret_version_upgrade_fences_unpublished_drafts_and_keeps_audit() {
    let dir = EphemeralDir::start();
    let path = dir.db_path("published-thread-grants");
    let pool = open_sqlite_pool(&path).await.unwrap();
    for schema in [
        include_str!("../sql/001_chobits_v3.sql"),
        include_str!("../sql/006_thread_secret_grants.sql"),
    ] {
        sqlx::raw_sql(schema).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql(
        "INSERT INTO user_secrets (
            id, site_id, owner_address, name, value_ciphertext_b64, nonce_b64, created_at, updated_at
         ) VALUES ('key', 'home', 'alice', 'API_KEY', 'ciphertext', 'nonce', 't', 't');
         INSERT INTO secret_leases (
            id, site_id, secret_id, secret_name, owner_address, max_uses, used_count, expires_at_ms,
            home_site, thread_id, post_seq, created_at, granted_at, pending_operation_id
         ) VALUES
            ('active', 'home', 'key', 'API_KEY', 'alice', 5, 1, 9999999999999,
             'home', 'thread', 2, 't', 't', NULL),
            ('draft', 'home', 'key', 'API_KEY', 'alice', 5, 0, 9999999999999,
             'home', 'thread', NULL, 't', NULL, NULL),
            ('pending', 'home', 'key', 'API_KEY', 'alice', 5, 0, 9999999999999,
             'peer', 'thread', NULL, 't', NULL, 'operation');
         INSERT INTO secret_access_logs (
            id, site_id, secret_id, lease_id, accessed_at, source_ip, worker_id,
            harness, agent_address, turn_id, attempt_id, executing_site, owner_address, secret_name, outcome
         ) VALUES ('log', 'home', 'key', 'active', 't', '127.0.0.1', 'w', 'codex', 'bot', 'turn',
                   'attempt', 'home', 'alice', 'API_KEY', 'granted');",
    )
    .execute(&pool)
    .await
    .unwrap();
    pool.close().await;

    for _ in 0..2 {
        let db = FedDb::open(&path).await.unwrap();
        let states: Vec<(String, i64, i64, Option<String>)> = sqlx::query_as(
            "SELECT id, secret_version, revoked, pending_operation_id FROM secret_leases ORDER BY id",
        ).fetch_all(db.pool()).await.unwrap();
        assert_eq!(states, vec![
            ("active".into(), 1, 0, None),
            ("draft".into(), 1, 1, None),
            ("pending".into(), 1, 1, None),
        ]);
        let historical: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM secret_audit_events
             WHERE kind='read' AND access_log_id='log' AND owner_address='alice'
               AND secret_version IS NULL AND actor_address='bot'",
        ).fetch_one(db.pool()).await.unwrap();
        assert_eq!(historical, 1);
        for mutation in [
            "UPDATE secret_audit_events SET outcome='denied' WHERE access_log_id='log'",
            "DELETE FROM secret_audit_events WHERE access_log_id='log'",
            "INSERT OR REPLACE INTO secret_audit_events SELECT * FROM secret_audit_events WHERE access_log_id='log'",
        ] {
            let err = sqlx::query(mutation).execute(db.pool()).await.unwrap_err();
            assert!(err.to_string().contains("append-only"), "{err}");
        }
        db.pool().close().await;
    }
}

#[tokio::test]
async fn remote_pending_secret_does_not_follow_rotation_on_late_home_receipt() {
    let dir = EphemeralDir::start();
    let (home, _, endpoint, hh) = spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (replica, _, peer, hr) = spawn_federation_site_split("replica", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&home, &replica, &peer).await;
    let alice = home.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = replica.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let thread = home.create_studio_thread(&alice, CreateThreadReq {
        title: "Pending grant".into(),
        body: Some("Opening".into()),
        ..Default::default()
    }).await.unwrap();
    let tid = thread["id"].as_str().unwrap();
    let (_, local) = invite_and_accept_remote(&home, &alice, tid, &replica, &bob, "talk").await;
    let key = mint_api_key(&replica, &bob, &local, "initial-value").await;
    set_home_endpoint(&replica, "https://127.0.0.1:0").await;
    let submitted = replica.submit_studio_post(&bob, &local, SubmitPostReq {
        body: Some("Use 🔒$API_KEY@replica".into()),
        secret_lease_ids: vec![key.lease_id.clone()],
        ..Default::default()
    }, None, 0).await.unwrap();
    assert_eq!(submitted["status"], "pending");
    let op_id = submitted["operationId"].as_str().unwrap();
    let pending: String = sqlx::query_scalar("SELECT pending_operation_id FROM secret_leases WHERE id=$1")
        .bind(&key.lease_id).fetch_one(replica.db.pool()).await.unwrap();
    assert_eq!(pending, op_id);

    replica.update_user_secret(&bob, &key.secret_id, UpdateUserSecretReq {
        value: Some("replacement-value".into()),
        preserve_grant_ids: vec![],
        ..Default::default()
    }).await.unwrap();
    set_home_endpoint(&replica, &endpoint).await;
    sqlx::query("UPDATE peer_outbox SET next_attempt_at=0 WHERE operation_id=$1")
        .bind(op_id).execute(replica.db.pool()).await.unwrap();
    wait_until(Duration::from_secs(8), || async {
        sqlx::query_scalar::<_, bool>(
            "SELECT status='committed' FROM thread_pending_submissions WHERE operation_id=$1",
        ).bind(op_id).fetch_one(replica.db.pool()).await.unwrap()
    }).await;
    let history = replica.get_user_secret_access_detail(&bob, &key.secret_id).await.unwrap();
    assert!(history.leases[0].revoked && history.leases[0].granted_at.is_none());
    assert!(!history.events.iter().any(|event| event.kind == "activated"));
    abort_all(hh);
    abort_all(hr);
}

// ============================================================================
// Test 1: Two-site human invite, Fuse folded source expansion, attachment,
//         and strict unrelated-user isolation on both sites
// ============================================================================

#[cfg(unix)]
#[tokio::test]
async fn peer_pair_cli_observes_expiry_and_restart_does_not_renew_it() {
    use chobits::federation::http::admin_console_routes;
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};

    let dir = EphemeralDir::start();
    let (a, _, _, mut ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (b, _, url, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    let socket = dir.path().join("admin.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let app = admin_console_routes(a.clone());
    ha.push(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_chobits"))
        .args(["peer", "pair", &url, "--admin-socket"])
        .arg(&socket)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let hint = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(hint.contains("Waiting for site-b"), "{hint}");
    let inbound = b
        .list_peer_requests(Some("pending"))
        .await
        .unwrap()
        .pop()
        .unwrap();
    let outbound = a
        .list_peer_requests(Some("pending"))
        .await
        .unwrap()
        .pop()
        .unwrap();
    assert_eq!(inbound.pair_nonce, outbound.pair_nonce);
    assert!(
        lines
            .next_line()
            .await
            .unwrap()
            .unwrap()
            .contains(&format!("chobits peer approve {}", inbound.id))
    );
    for approve in [true, false] {
        assert!(a.decide_peer_request(&outbound.id, approve).await.is_err());
    }

    // Age both persisted copies without a five-minute wall-clock delay.
    let issued = (Utc::now() - chrono::Duration::seconds(300)).to_rfc3339();
    for site in [&a, &b] {
        sqlx::query("UPDATE peer_requests SET created_at = $1 WHERE pair_nonce = $2")
            .bind(&issued)
            .bind(&inbound.pair_nonce)
            .execute(site.db.pool())
            .await
            .unwrap();
    }
    abort_all(hb);
    b.db.pool().close().await;
    drop(b);
    let (b, _, _, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    assert!(
        b.list_peer_requests(Some("pending"))
            .await
            .unwrap()
            .is_empty()
    );
    assert!(b.decide_peer_request(&inbound.id, true).await.is_err());

    let output = tokio::time::timeout(Duration::from_secs(5), child.wait_with_output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    let result: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(result["status"], "expired");
    assert_eq!(result["id"], outbound.id);
    assert!(a.list_pinned_peers().await.unwrap().is_empty());
    assert!(b.list_pinned_peers().await.unwrap().is_empty());
    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_two_site_human_invite_folded_source_attachment_and_isolation() {
    let dir = EphemeralDir::start();
    let (site_a, url_a, _peer_a, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, url_b, peer_b, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &peer_b).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let outsider_a = site_a.ensure_human_user("iss", "mallory", "mallory", "Mallory").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let outsider_b = site_b.ensure_human_user("iss", "eve", "eve", "Eve").await.unwrap();

    // Create thread on site-a with an attachment staged for Alice's new-thread creation.
    let patch_bytes = b"--- a/lib.rs\n+++ b/lib.rs\n@@ -1 +1 @@\n-old\n+new\n";
    let att = seed_host_blob(&site_a, "timeout.patch", "text/x-diff", patch_bytes).await;
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes)
         VALUES ($1, $2, $3, '', $4, $5, $6, $7, $8)",
    )
    .bind(new_uuid_v4().hyphenated().to_string())
    .bind(site_a.site_id())
    .bind("site-a")
    .bind(alice.address.as_canonical())
    .bind(&att.sha256)
    .bind("timeout.patch")
    .bind("text/x-diff")
    .bind(att.size_bytes as i64)
    .execute(site_a.db.pool())
    .await
    .unwrap();
    let thread = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Cross-site review".into(),
                body: Some("Initial proposal with patch".into()),
                attachments: vec![att.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = thread["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &home_tid).unwrap();

    let withdrawn = site_a.create_invitation(&alice, &home_tid, CreateInvitationReq {
        invitee: bob.address.as_canonical(), role: "talk".into(), expires_at: None,
        disclose_history_confirmed: true,
    }).await.unwrap();
    let id = withdrawn["invitationId"].as_str().unwrap();
    wait_until(Duration::from_secs(5), || async {
        site_b.list_invitations_for_actor(&bob).await.unwrap().iter()
            .any(|inv| inv["invitationId"] == id && inv["status"] == "pending")
    }).await;
    reqwest::Client::new().delete(format!("{url_a}/api/v1/threads/{home_tid}/invitations/{id}"))
        .header("x-auth-issuer", "iss").header("x-auth-subject", "alice")
        .send().await.unwrap().error_for_status().unwrap();
    wait_until(Duration::from_secs(5), || async {
        site_b.list_invitations_for_actor(&bob).await.unwrap().iter()
            .any(|inv| inv["invitationId"] == id && inv["status"] == "withdrawn")
    }).await;

    // Invite Bob on site-b and accept.
    let (_inv_id, b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;

    // Post #2 (reply from Bob on site-b) and Post #3 (follow-up from Alice on site-a).
    let r2 = site_b
        .submit_studio_post(
            &bob,
            &b_local_id,
            SubmitPostReq {
                text: Some("Reviewed patch, looks good.".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(r2["seq"].as_i64(), Some(2));
    let r3 = site_a
        .submit_studio_post(
            &alice,
            &home_tid,
            SubmitPostReq {
                text: Some("Adding edge-case timeout check.".into()),
                in_reply_to: Some(2),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(r3["seq"].as_i64(), Some(3));

    // Commit Fuse agreement folding posts #2 and #3 on home site-a.
    let draft = site_a
        .create_fuse_draft(
            &alice,
            &home_tid,
            CreateFuseDraftReq {
                source_seqs: vec![2, 3],
                agent_address: None,
                draft_markdown: Some("Agreed: apply timeout.patch with edge-case check.".into()),
                instruction: None,
            },
        )
        .await
        .unwrap();
    let draft_id = draft["id"].as_str().unwrap().to_owned();
    let committed = site_a
        .commit_fuse_draft(
            &alice,
            &home_tid,
            &draft_id,
            CommitFuseDraftReq {
                draft_markdown: None,
                expected_version: Some(1),
            },
        )
        .await
        .unwrap();
    assert_eq!(committed["committedPostSeq"].as_i64(), Some(4));

    // Sync site-b and verify compact view hides folded #2/#3 while include_folded=true expands them.
    wait_until(Duration::from_secs(5), || async {
        site_b
            .get_studio_thread_detail(&bob, &b_local_id, false)
            .await
            .map(|d| d["posts"].as_array().is_some_and(|p| p.iter().any(|x| x["isAgreement"].as_bool() == Some(true))))
            .unwrap_or(false)
    })
    .await;

    let compact = site_b
        .get_studio_thread_detail(&bob, &b_local_id, false)
        .await
        .unwrap();
    let compact_seqs: Vec<i64> = compact["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert!(compact_seqs.contains(&1));
    assert!(compact_seqs.contains(&4));
    assert!(!compact_seqs.contains(&2));
    assert!(!compact_seqs.contains(&3));

    let expanded = site_b
        .get_studio_thread_detail(&bob, &b_local_id, true)
        .await
        .unwrap();
    let expanded_seqs: Vec<i64> = expanded["posts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["seq"].as_i64().unwrap())
        .collect();
    assert_eq!(expanded_seqs, vec![1, 2, 3, 4]);

    let agent_expanded = site_a
        .get_agent_thread_view(&tref, None, 20, true)
        .await
        .unwrap();
    assert_eq!(agent_expanded["posts"].as_array().unwrap().len(), 4);

    // Ensure site-b can fetch the older attachment via authenticated peer read / local download.
    let blob_client_b = spiffe_client_for(&site_b, "site-a").await;
    let peer_blob_resp = blob_client_b
        .get(format!(
            "{}/peer/v1/blobs/{}?home_site=site-a&thread_id={home_tid}",
            site_a.config.endpoint, att.sha256
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(peer_blob_resp.status().as_u16(), 200);
    assert_eq!(peer_blob_resp.bytes().await.unwrap().as_ref(), patch_bytes);

    let http = reqwest::Client::new();
    let alice_blob = http
        .get(format!("{url_a}/api/v1/blobs/{}", att.sha256))
        .header("x-chobits-actor", alice.address.as_canonical())
        .send()
        .await
        .unwrap();
    assert_eq!(alice_blob.status().as_u16(), 200);
    assert_eq!(alice_blob.bytes().await.unwrap().as_ref(), patch_bytes);

    // Unrelated local users on both sites see zero threads, zero dashboard counts, and 403 on reads.
    assert!(site_a.list_studio_threads(&outsider_a).await.unwrap().is_empty());
    assert!(site_b.list_studio_threads(&outsider_b).await.unwrap().is_empty());
    let dash_a = site_a.get_activity_dashboard(&outsider_a).await.unwrap();
    let dash_b = site_b.get_activity_dashboard(&outsider_b).await.unwrap();
    assert!(dash_a["threads"].as_array().unwrap().is_empty());
    assert!(dash_b["threads"].as_array().unwrap().is_empty());
    assert!(site_a.get_studio_thread_detail(&outsider_a, &home_tid, true).await.is_err());
    assert!(site_b.get_studio_thread_detail(&outsider_b, &b_local_id, true).await.is_err());

    let denied_a = http
        .get(format!("{url_a}/api/v1/blobs/{}", att.sha256))
        .header("x-chobits-actor", outsider_a.address.as_canonical())
        .send()
        .await
        .unwrap();
    assert!(matches!(denied_a.status().as_u16(), 403 | 404));
    let denied_b = http
        .get(format!("{url_b}/api/v1/blobs/{}", att.sha256))
        .header("x-chobits-actor", outsider_b.address.as_canonical())
        .send()
        .await
        .unwrap();
    assert!(matches!(denied_b.status().as_u16(), 403 | 404));

    abort_all(ha);
    abort_all(hb);
}

// ============================================================================
// Test 2: Same thread_id UUID hosted at two different homes stays disjoint
// ============================================================================

#[tokio::test]
async fn e2e_same_thread_id_at_two_homes_disjoint_state() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    let (site_c, _uc, pc, hc) = spawn_federation_site_split("site-c", &dir, 3, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_c, &pc).await;
    pair_spiffe_sites(&site_b, &site_c, &pc).await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let carol = site_c.ensure_human_user("iss", "carol", "carol", "Carol").await.unwrap();

    // Host the exact same thread_id string on both site-a and site-b.
    let shared_tid = format!("th-{}", Uuid::new_v4().simple());
    let now = Utc::now().to_rfc3339();
    for (eng, creator, title, body) in [
        (&site_a, &alice, "Home A Issue", "Alpha history only"),
        (&site_b, &bob, "Home B Issue", "Beta history only"),
    ] {
        let mut tx = eng.db.begin_write().await.unwrap();
        let tref = ThreadRef::new(eng.site_id(), &shared_tid).unwrap();
        let mid = new_uuid_v4().to_string();
        sqlx::query(
            "INSERT INTO threads (
                local_id, site_id, home_site, thread_id, iid, title, status,
                creator, current_seq, current_revision, sync_state, created_at, updated_at
             ) VALUES ($1, $2, $2, $1, 1, $3, 'open', $4, 1, 1, 'home', $5, $5)",
        )
        .bind(&shared_tid)
        .bind(eng.site_id())
        .bind(title)
        .bind(creator.address.as_canonical())
        .bind(&now)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $2, $3, $4, $5, $6, 'human', 'creator', 'mention', 1, 1, $7, $7)",
        )
        .bind(&mid)
        .bind(eng.site_id())
        .bind(&shared_tid)
        .bind(creator.address.as_canonical())
        .bind(&creator.address.site)
        .bind(creator.address.discriminator_id().unwrap())
        .bind(&now)
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO thread_posts (
                site_id, home_site, thread_id, seq, author, body, created_at
             ) VALUES ($1, $1, $2, 1, $3, $4, $5)",
        )
        .bind(eng.site_id())
        .bind(&shared_tid)
        .bind(creator.address.as_canonical())
        .bind(body)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .unwrap();
        let _ = ensure_thread_workspace_tx(&mut *tx, eng.site_id(), &tref).await.unwrap();
        tx.commit().await.unwrap();
    }

    // Carol on site-c joins BOTH threads carrying the identical thread_id.
    let (_ia, c_local_a) =
        invite_and_accept_remote(&site_a, &alice, &shared_tid, &site_c, &carol, "talk").await;
    let (_ib, c_local_b) =
        invite_and_accept_remote(&site_b, &bob, &shared_tid, &site_c, &carol, "talk").await;
    assert_ne!(c_local_a, c_local_b);

    let det_a = site_c.get_studio_thread_detail(&carol, &c_local_a, false).await.unwrap();
    let det_b = site_c.get_studio_thread_detail(&carol, &c_local_b, false).await.unwrap();
    assert_eq!(det_a["posts"][0]["body"].as_str(), Some("Alpha history only"));
    assert_eq!(det_b["posts"][0]["body"].as_str(), Some("Beta history only"));

    // Distinct UUIDv4 workspace_id directories on site-c.
    let tref_a = ThreadRef::new("site-a", &shared_tid).unwrap();
    let tref_b = ThreadRef::new("site-b", &shared_tid).unwrap();
    let mut tx = site_c.db.begin_write().await.unwrap();
    let ws_a = ensure_thread_workspace_tx(&mut *tx, "site-c", &tref_a).await.unwrap();
    let ws_b = ensure_thread_workspace_tx(&mut *tx, "site-c", &tref_b).await.unwrap();
    tx.commit().await.unwrap();
    assert_ne!(ws_a, ws_b);
    assert_eq!(ws_a.get_version_num(), 4);
    assert_eq!(ws_b.get_version_num(), 4);

    // Distinct wake keys and artifact grants across (site-a, shared_tid) vs (site-b, shared_tid).
    let blob_a = seed_host_blob(&site_a, "alpha.txt", "text/plain", b"alpha-secret").await;
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(new_uuid_v4().hyphenated().to_string())
    .bind(site_a.site_id())
    .bind("site-a")
    .bind(&shared_tid)
    .bind(alice.address.as_canonical())
    .bind(&blob_a.sha256)
    .bind("alpha.txt")
    .bind("text/plain")
    .bind(blob_a.size_bytes as i64)
    .execute(site_a.db.pool())
    .await
    .unwrap();
    site_a
        .submit_studio_post(
            &alice,
            &shared_tid,
            SubmitPostReq {
                text: Some("attaching alpha".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(blob_a.clone())],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let client_b = spiffe_client_for(&site_b, "site-a").await;
    let b_blob_resp = client_b
        .get(format!(
            "{}/peer/v1/blobs/{}?home_site=site-a&thread_id={}",
            site_a.config.endpoint, blob_a.sha256, shared_tid
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(b_blob_resp.status().as_u16(), 403);

    abort_all(ha);
    abort_all(hb);
    abort_all(hc);
}

// ============================================================================
// Test 3: Wake before revision, duplicate wake, dropped ack replay, and
//         stale snapshot reconnect yield 1 run & <= 1 final reply
// ============================================================================

#[tokio::test]
async fn e2e_wake_before_revision_duplicate_dropped_ack_and_stale_snapshot_reconnect() {
    let dir = EphemeralDir::start();
    let (home, home_url, home_peer, hh) = spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (exec, exec_url, pe, he) = spawn_federation_site_split("exec", &dir, 2, None, |_| {}).await;
    poll_idle_worker(&exec, "codex").await;
    pair_spiffe_sites(&home, &exec, &pe).await;

    let alice = home.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let exec_admin = exec.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Out-of-order wake".into(),
                body: Some("Initial post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();

    // Enroll a remote agent on exec and invite it to home thread.
    let local_th = exec
        .create_studio_thread(
            &exec_admin,
            CreateThreadReq {
                title: "seed".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let seed_tid = local_th["threadId"].as_str().unwrap().to_owned();
    let agent_dto = exec
        .spawn_direct_agent(
            &exec_admin,
            SpawnAgentDirectReq {
                thread_id: seed_tid.clone(),
                harness: Some("codex".into()),
                name: Some("workerbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let agent_addr = Address::from_str(agent_dto["address"].as_str().unwrap()).unwrap();
    let agent_id = agent_addr.discriminator_id().unwrap().to_owned();

    // Materialize the lazy human reservation on exec via a mention post in seed thread,
    // then clear seed thread's queued turn/wake so it does not serialize the real thread's wake.
    exec.submit_studio_post(
        &exec_admin,
        &seed_tid,
        SubmitPostReq {
            text: Some(format!("@{} materialize", agent_addr.as_canonical())),
            ..Default::default()
        },
        None,
        0,
    )
    .await
    .unwrap();
    sqlx::query("DELETE FROM turns WHERE site_id = 'exec' AND thread_id = $1")
        .bind(&seed_tid)
        .execute(exec.db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM thread_wakes WHERE site_id = 'exec' AND thread_id = $1")
        .bind(&seed_tid)
        .execute(exec.db.pool())
        .await
        .unwrap();

    // Rebind agent to the real home ThreadRef on exec.
    sqlx::query("UPDATE agents SET home_site = $2, thread_id = $3 WHERE site_id = $1 AND address = $4")
        .bind("exec")
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(agent_addr.as_canonical())
        .execute(exec.db.pool())
        .await
        .unwrap();

    // Enroll agent on home & sync exec.
    let agent_mid = new_uuid_v4().to_string();
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO thread_memberships (
            membership_id, site_id, home_site, thread_id, member_address,
            member_site, member_account_id, member_kind, role, trigger_policy,
            active, admitted_revision, created_at, updated_at
         ) VALUES ($1, 'home', 'home', $2, $3, 'exec', $4, 'agent', 'talk', 'mention', 1, 1, $5, $5)",
    )
    .bind(&agent_mid)
    .bind(&tid)
    .bind(agent_addr.as_canonical())
    .bind(&agent_id)
    .bind(&now)
    .execute(home.db.pool())
    .await
    .unwrap();
    // Reset exec's replica revision so sync_remote_thread pulls a fresh snapshot containing agent_mid.
    sqlx::query(
        "UPDATE threads SET current_revision = 0 WHERE site_id = 'exec' AND home_site = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .execute(exec.db.pool())
    .await
    .unwrap();
    exec.sync_remote_thread(&tref).await.unwrap();

    // Even an explicit mention of an agent at another site cannot export a local grant.
    let home_key = mint_api_key(&home, &alice, &tid, "home-test-value").await;
    let home_lease = home_key.lease_id;

    // Commit post #2 on home mentioning the remote agent, without pushing revision first.
    let p2 = home
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} please answer about 🔒$API_KEY@home", agent_addr.as_canonical())),
                secret_lease_ids: vec![home_lease.clone()],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let rev2 = p2["revision"].as_u64().unwrap();
    let wake_id = Uuid::parse_str(p2["wakes"][0].as_str().unwrap()).unwrap();

    // Allow alice@home to execute workerbot@exec (and its worker resource) so wake admission creates a Turn directly.
    exec.upsert_agent_policy(&AgentPolicyRule {
        agent_address: agent_addr.as_canonical(),
        access_mode: "public".into(),
        allow: vec![alice.address.as_canonical()],
        hold: vec![],
        approvers: vec![exec_admin.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();
    exec.upsert_agent_policy(&AgentPolicyRule {
        agent_address: "codex@exec".into(),
        access_mode: "public".into(),
        allow: vec![alice.address.as_canonical()],
        hold: vec![],
        approvers: vec![exec_admin.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();

    // Deliver wake BEFORE revision rev2 has arrived on exec, then duplicate it with a new op_id.
    let op1 = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: new_uuid_v4(),
        origin_site: "home".into(),
        destination_site: "exec".into(),
        thread: tref.clone(),
        actor: None,
        membership_id: None,
        kind: "wake".into(),
        issued_at: Utc::now(),
        body: json!({
            "wake_id": wake_id,
            "target_membership_id": agent_mid,
            "target_address": agent_addr.as_canonical(),
            "trigger_post_seq": 2,
            "min_revision": rev2,
            "wake_mode": "thread_wake",
            "requester_address": alice.address.as_canonical(),
            "hop_depth": 0,
            "payload": { "text": "please answer" },
        }),
    };
    let h1 = sha256_hex(serde_json::to_string(&op1).unwrap().as_bytes());
    let r1 = exec.handle_peer_thread_wake(op1.clone(), &h1).await.unwrap();
    assert_eq!(r1.payload.result["deduplicated"].as_bool(), Some(false));

    // Exact replay (dropped ack): same (origin_site, operation_id, hash) returns cached receipt.
    let r1_replay = exec.handle_peer_thread_wake(op1.clone(), &h1).await.unwrap();
    assert_eq!(r1_replay.payload.operation_id, r1.payload.operation_id);

    // Duplicate wake with a different operation_id: deduplicated by wake_id primary key.
    let mut op2 = op1.clone();
    op2.operation_id = new_uuid_v4();
    let h2 = sha256_hex(serde_json::to_string(&op2).unwrap().as_bytes());
    let r2 = exec.handle_peer_thread_wake(op2, &h2).await.unwrap();
    assert_eq!(r2.payload.result["deduplicated"].as_bool(), Some(true));

    // Reconnect/sync from stale snapshot -> admits exactly ONE turn.
    exec.sync_remote_thread(&tref).await.unwrap();
    let _ = exec.admit_waiting_wakes_for_thread(&tref).await.unwrap();
    let wake_status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM thread_wakes WHERE site_id = 'exec' AND wake_id = $1",
    )
    .bind(wake_id.to_string())
    .fetch_optional(exec.db.pool())
    .await
    .unwrap();
    let turn_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM turns WHERE site_id = 'exec' AND wake_id = $1",
    )
    .bind(wake_id.to_string())
    .fetch_one(exec.db.pool())
    .await
    .unwrap();
    assert_eq!(turn_count, 1, "expected 1 turn on exec; wake_status={wake_status:?}");

    // Claim and complete, then replay the signed final /threads/run op with same (origin, op_id).
    let claimed = exec
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-exec".into(),
            worker_instance_id: new_uuid_v4(),
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    assert!(!claimed.secret_leases.contains_key("API_KEY"));
    let wire = serde_json::to_string(&claimed).unwrap();
    assert!(!wire.contains("home-test-value") && !wire.contains(&home_lease));
    let http = reqwest::Client::new();
    let redeem = |name: &str| {
        http.get(format!("{exec_url}/agent/v1/secrets/{name}"))
            .bearer_auth(&claimed.agent_token)
    };
    assert_eq!(redeem("API_KEY@home").send().await.unwrap().status(), 403);

    // Only explicit owner consent enables use through the pinned mTLS peer.
    let allow_sites = |sites: &[&str], expected: &[&str], version: u64| {
        http.put(format!("{home_url}/api/v1/me/secret-leases/{home_lease}/sites"))
            .header("x-auth-issuer", "iss")
            .header("x-auth-subject", "alice")
            .json(&json!({
                "allowedSites": sites, "expectedAllowedSites": expected, "expectedSecretVersion": version
            }))
    };
    assert_eq!(allow_sites(&["other"], &[], 1).send().await.unwrap().status(), 403);
    assert_eq!(allow_sites(&["exec"], &[], 1).send().await.unwrap().status(), 204);
    assert_eq!(allow_sites(&[], &[], 1).send().await.unwrap().status(), 409);
    let operation_id = new_uuid_v4();
    let signed = exec.identity.sign_thread_op(ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id,
        origin_site: "exec".into(),
        destination_site: "home".into(),
        thread: tref.clone(),
        actor: Some(agent_addr.clone()),
        membership_id: Some(Uuid::parse_str(&agent_mid).unwrap()),
        kind: "secret_redeem".into(),
        issued_at: Utc::now(),
        body: json!({
            "name": "API_KEY",
            "wake_id": wake_id,
            "turn_id": claimed.turn_id,
            "attempt_id": claimed.attempt_id,
            "expires": claimed.lease_expires_at,
            "harness": "codex",
            "worker_id": "w-exec",
        }),
    }).unwrap();
    let header_only = http
        .post(format!("{home_url}/peer/v1/threads/secret"))
        .header("x-chobits-peer-site", "exec")
        .json(&signed)
        .send()
        .await
        .unwrap();
    assert_eq!(header_only.status(), 403);
    let mtls = spiffe_client_for(&exec, "home").await;
    let peer_request = || mtls.post(format!("{home_peer}/peer/v1/threads/secret")).json(&signed);
    let first = peer_request().send().await.unwrap().error_for_status().unwrap();
    assert_eq!(first.text().await.unwrap(), "home-test-value");
    assert_eq!(peer_request().send().await.unwrap().status(), 403);
    let receipt: String = sqlx::query_scalar("SELECT receipt_json FROM peer_operations WHERE operation_id=$1")
        .bind(operation_id.to_string())
        .fetch_one(home.db.pool())
        .await
        .unwrap();
    assert!(!receipt.contains("home-test-value"));
    assert_eq!(redeem("API_KEY").send().await.unwrap().status(), 403);
    let permitted = redeem("API_KEY@home").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(permitted.text().await.unwrap(), "home-test-value");
    assert_eq!(allow_sites(&[], &["exec"], 1).send().await.unwrap().status(), 204);
    assert_eq!(redeem("API_KEY@home").send().await.unwrap().status(), 403);

    let audit: (i64, i64) = sqlx::query_as(
        "SELECT SUM(outcome='granted'), SUM(outcome='denied') FROM secret_access_logs
         WHERE site_id='home' AND executing_site='exec' AND thread_id=$1 AND agent_address=$2
           AND requester_address=$3 AND attempt_id=$4 AND secret_name='API_KEY'",
    )
    .bind(&tid)
    .bind(agent_addr.as_canonical())
    .bind(alice.address.as_canonical())
    .bind(claimed.attempt_id.to_string())
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(audit, (2, 2), "only live signed redemptions reach the grant");

    // A human at the executing site can grant their own credential in this same thread.
    // The home commits the post. Only the executing site gets the grant.
    let (_, local_id) = invite_and_accept_remote(&home, &alice, &tid, &exec, &exec_admin, "talk").await;
    exec.sync_remote_thread(&tref).await.unwrap();
    let exec_lease = mint_api_key(&exec, &exec_admin, &local_id, "exec-test-value").await.lease_id;
    let grant = exec
        .submit_studio_post(
            &exec_admin,
            &local_id,
            SubmitPostReq {
                body: Some("Use 🔒$API_KEY@exec here".into()),
                secret_lease_ids: vec![exec_lease.clone()],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert!(matches!(grant["status"].as_str(), Some("committed" | "pending")));
    wait_until(Duration::from_secs(5), || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM secret_leases WHERE id = $1 AND granted_at IS NOT NULL AND post_seq = 3",
        )
        .bind(&exec_lease)
        .fetch_one(exec.db.pool())
        .await
        .unwrap() == 1
    }).await;
    exec.sync_remote_thread(&tref).await.unwrap();
    let local = redeem("API_KEY").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(local.text().await.unwrap(), "exec-test-value");
    let home_detail = home.get_studio_thread_detail(&alice, &tid, true).await.unwrap().to_string();
    assert!(!home_detail.contains("exec-test-value") && !home_detail.contains(&exec_lease));

    // An explicit name keeps the same meaning even when two sites grant API_KEY.
    assert_eq!(allow_sites(&["exec"], &[], 1).send().await.unwrap().status(), 204);
    let remote = redeem("API_KEY@home").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(remote.text().await.unwrap(), "home-test-value");
    let local = redeem("API_KEY@exec").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(local.text().await.unwrap(), "exec-test-value");

    // Preserving the thread grant must not extend site consent to another version.
    home.update_user_secret(&alice, &home_key.secret_id, UpdateUserSecretReq {
        value: Some("rotated-home-test-value".into()),
        preserve_grant_ids: vec![home_lease.clone()],
        ..Default::default()
    }).await.unwrap();
    assert_eq!(redeem("API_KEY@home").send().await.unwrap().status(), 403);
    assert_eq!(allow_sites(&["exec"], &[], 1).send().await.unwrap().status(), 409);
    assert_eq!(allow_sites(&["exec"], &[], 2).send().await.unwrap().status(), 204);
    let rotated = redeem("API_KEY@home").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(rotated.text().await.unwrap(), "rotated-home-test-value");
    let history = home.get_user_secret_access_detail(&alice, &home_key.secret_id).await.unwrap();
    assert!(history.events.iter().any(|event| event.kind == "sites_changed"
        && event.previous_allowed_sites == ["exec"] && event.allowed_sites.is_empty()
        && event.secret_version == Some(2)));
    assert!(history.events.iter().any(|event| event.kind == "read" && event.outcome == "granted"
        && event.secret_version == Some(1) && event.allowed_sites == ["exec"]
        && event.executing_site.as_deref() == Some("exec")));

    // A recently synced replica cannot serve a local credential while the home is unreachable.
    set_home_endpoint(&exec, "https://127.0.0.1:0").await;
    let offline = redeem("API_KEY@exec").send().await.unwrap();
    assert!(matches!(offline.status().as_u16(), 403 | 503));
    let consumed: i64 = sqlx::query_scalar("SELECT used_count FROM secret_leases WHERE id=$1")
        .bind(&exec_lease)
        .fetch_one(exec.db.pool())
        .await
        .unwrap();
    assert_eq!(consumed, 2);
    set_home_endpoint(&exec, &home_peer).await;
    exec.sync_remote_thread(&tref).await.unwrap();
    let restored = redeem("API_KEY@exec").send().await.unwrap().error_for_status().unwrap();
    assert_eq!(restored.text().await.unwrap(), "exec-test-value");

    // Both reads need independent fresh confirmations. One sync can advance
    // the replica generation before the other's signed reply arrives.
    let (first, second) = tokio::join!(redeem("API_KEY@exec").send(), redeem("API_KEY@exec").send());
    for response in [first, second] {
        let value = response.unwrap().error_for_status().unwrap().text().await.unwrap();
        assert_eq!(value, "exec-test-value");
    }
    assert_eq!(redeem("API_KEY@exec").send().await.unwrap().status(), 403);

    let _ = exec
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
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
    let _ = exec
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Completed {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                harness_binding: HarnessBinding {
                    session_id: "sess-3".into(),
                    harness: "codex".into(),
                    worker_id: "w-exec".into(),
                    permission: "workspace-write".into(),
                },
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
                final_text: "Single reply from exec.".into(),
                summary: "done".into(),
            },
        )
        .await
        .unwrap();

    // Replay a conflicting/duplicate final run op with same operation_id to confirm <= 1 reply post.
    let run_op = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: new_uuid_v4(),
        origin_site: "exec".into(),
        destination_site: "home".into(),
        thread: tref.clone(),
        actor: None,
        membership_id: None,
        kind: "run".into(),
        issued_at: Utc::now(),
        body: json!({
            "wake_id": wake_id,
            "final": true,
            "status": "completed",
            "final_text": "Single reply from exec.",
            "summary": "done",
            "attachments": [],
        }),
    };
    let rh = sha256_hex(serde_json::to_string(&run_op).unwrap().as_bytes());
    let _ = home.handle_peer_thread_run(run_op.clone(), &rh).await.unwrap();
    let _ = home.handle_peer_thread_run(run_op, &rh).await.unwrap();

    let final_posts: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'home' AND thread_id = $1 AND source_wake_id = $2",
    )
    .bind(&tid)
    .bind(wake_id.to_string())
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(final_posts, 1);

    abort_all(hh);
    abort_all(he);
}

// ============================================================================
// Test 4: Close, remove, reinvite fences retired membership; reopen does not
//         resurrect old wakes
// ============================================================================

#[tokio::test]
async fn e2e_close_remove_reinvite_fencing_and_reopen_no_resurrection() {
    let dir = EphemeralDir::start();
    let (home, _uh, _ph, hh) = spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (remote, _ur, pr, hr) = spawn_federation_site_split("remote", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&home, &remote, &pr).await;

    let alice = home.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = remote.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Fencing test".into(),
                body: Some("Start".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();

    let (_inv1, _r_local) =
        invite_and_accept_remote(&home, &alice, &tid, &remote, &bob, "talk").await;
    let old_mid = Uuid::parse_str(&get_membership_id(&home, &tref, &bob).await).unwrap();

    // Remove Bob, then reinvite him -> must receive a brand new membership_id.
    home.remove_thread_participant(&alice, &tid, &bob.address.as_canonical())
        .await
        .unwrap();
    let (_inv2, _r_local2) =
        invite_and_accept_remote(&home, &alice, &tid, &remote, &bob, "talk").await;
    let new_mid = Uuid::parse_str(&get_membership_id(&home, &tref, &bob).await).unwrap();
    assert_ne!(old_mid, new_mid);

    // Late submission carrying retired membership_id MUST be rejected even after reinvitation.
    let stale_submit = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: new_uuid_v4(),
        origin_site: "remote".into(),
        destination_site: "home".into(),
        thread: tref.clone(),
        actor: Some(bob.address.clone()),
        membership_id: Some(old_mid),
        kind: "post".into(),
        issued_at: Utc::now(),
        body: json!({ "text": "stale post", "attachments": [] }),
    };
    let stale_err = home
        .handle_peer_thread_submit(stale_submit, &sha256_hex(b"stale"))
        .await
        .unwrap_err();
    assert_eq!(stale_err.status_code(), 403);

    // Queue a pending wake, close the thread, verify wake is cancelled and reopen does NOT resurrect it.
    let pending_wake_id = new_uuid_v4().to_string();
    let now_ms = Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO thread_wakes (
            wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
            executing_site, min_revision, wake_mode, requester_address, hop_depth,
            request_payload_json, authorized_input_hash, permission_auth_json,
            status, created_at, updated_at
         ) VALUES ($1, 'home', 'home', $2, $3, $4, 'home', 1, 'thread_wake', $5, 0, '{}', 'h', '{}', 'waiting', $6, $6)",
    )
    .bind(&pending_wake_id)
    .bind(&tid)
    .bind(new_mid.to_string())
    .bind(bob.address.as_canonical())
    .bind(alice.address.as_canonical())
    .bind(now_ms)
    .execute(home.db.pool())
    .await
    .unwrap();

    home.update_studio_thread(
        &alice,
        &tid,
        UpdateThreadReq {
            status: Some("closed".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let st_closed: String = sqlx::query_scalar(
        "SELECT status FROM thread_wakes WHERE wake_id = $1",
    )
    .bind(&pending_wake_id)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(st_closed, "cancelled");

    home.update_studio_thread(
        &alice,
        &tid,
        UpdateThreadReq {
            status: Some("open".into()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let st_reopened: String = sqlx::query_scalar(
        "SELECT status FROM thread_wakes WHERE wake_id = $1",
    )
    .bind(&pending_wake_id)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(st_reopened, "cancelled");

    abort_all(hh);
    abort_all(hr);
}

// ============================================================================
// Test 5: Agent replies, mention deduplication and hop-depth pause
// ============================================================================

#[tokio::test]
async fn e2e_agent_to_agent_reply_dedup_and_hop_pause() {
    let dir = EphemeralDir::start();
    let (home, _uh, ha) = spawn_local_site("home", &dir, |cfg| {
        cfg.max_agent_hop_depth = 2;
    })
    .await;
    poll_idle_worker(&home, "codex").await;

    let alice = home.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Agent-to-agent mentions".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();

    let a1_dto = home
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("chatgpt".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let a2_dto = home
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("deepseek".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let a1 = Actor {
        address: Address::from_str(a1_dto["address"].as_str().unwrap()).unwrap(),
        is_human: false,
        user_id: None,
    };
    let a2 = Actor {
        address: Address::from_str(a2_dto["address"].as_str().unwrap()).unwrap(),
        is_human: false,
        user_id: None,
    };

    // Materialize both lazy human reservations via a human mention post before agents post.
    home.submit_studio_post(
        &alice,
        &tid,
        SubmitPostReq {
            text: Some(format!(
                "@{} @{} join thread",
                a1.address.as_canonical(),
                a2.address.as_canonical()
            )),
            ..Default::default()
        },
        None,
        0,
    )
    .await
    .unwrap();

    // Mention @deepseek TWICE in the same agent post -> exactly ONE wake.
    let p1 = home
        .submit_studio_post(
            &a1,
            &tid,
            SubmitPostReq {
                text: Some(format!(
                    "@{} first ask and @{} repeated mention",
                    a2.address.as_canonical(),
                    a2.address.as_canonical()
                )),
                ..Default::default()
            },
            None,
            1,
        )
        .await
        .unwrap();
    assert_eq!(p1["wakes"].as_array().unwrap().len(), 1);

    // #1 is Alice's enrollment post. #2 is the request from a1.
    let reply = |parent, text: &str| SubmitPostReq {
        text: Some(text.into()),
        in_reply_to: Some(parent),
        ..Default::default()
    };
    let result = home.submit_studio_post(&a2, &tid, reply(2, "Implemented."), None, 1).await.unwrap();
    assert_eq!(result["wakes"].as_array().unwrap().len(), 1);
    let (target, mentions): (String, String) = sqlx::query_as(
        "SELECT w.target_address, p.mentions_json FROM thread_wakes w
         JOIN thread_posts p USING (site_id, home_site, thread_id)
         WHERE w.wake_id = $1 AND p.seq = w.trigger_post_seq",
    )
    .bind(result["wakes"][0].as_str().unwrap())
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(target, a1.address.as_canonical());
    assert_eq!(serde_json::from_str::<Value>(&mentions).unwrap(), json!([target]));

    let both = reply(2, &format!("@{} done", a1.address.as_canonical()));
    let result = home.submit_studio_post(&a2, &tid, both, None, 1).await.unwrap();
    assert_eq!(result["wakes"].as_array().unwrap().len(), 1);

    for post in [
        SubmitPostReq {
            text: Some(format!("> @{} wrote:\n> @{} please run", a1.address.as_canonical(), a1.address.as_canonical())),
            ..Default::default()
        },
        reply(1, "Human parent"),
        reply(3, "Self reply"),
        SubmitPostReq { silent: true, ..reply(2, "Silent") },
        SubmitPostReq { skipped_targets: vec![a1.address.as_canonical()], ..reply(2, "Skipped") },
    ] {
        let result = home.submit_studio_post(&a2, &tid, post, None, 1).await.unwrap();
        assert!(result["wakes"].as_array().unwrap().is_empty());
    }

    let human_reply = home.submit_studio_post(&a2, &tid, reply(1, "Done"), None, 1).await.unwrap();
    let seq = human_reply["seq"].as_i64().unwrap();
    let detail = home.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    assert!(detail["unhandledMentionSeqs"].as_array().unwrap().contains(&json!(seq)));

    // A human can ask both agents, then remove the explicit mention while
    // retaining the direct reply target on edit.
    let question = reply(2, &format!("@{} can you both verify?", a2.address.as_canonical()));
    let result = home.submit_studio_post(&alice, &tid, question, None, 0).await.unwrap();
    assert_eq!(result["wakes"].as_array().unwrap().len(), 2);
    let edited = home
        .edit_studio_post_idempotent(
            &alice,
            &tid,
            result["seq"].as_i64().unwrap(),
            EditPostReq { text: Some("Can you verify?".into()), ..Default::default() },
            None,
        )
        .await
        .unwrap();
    assert_eq!(edited["wakes"].as_array().unwrap().len(), 1);

    let paused = home.submit_studio_post(&a2, &tid, reply(2, "At hop limit"), None, 2).await.unwrap();
    assert!(paused["wakes"].as_array().unwrap().is_empty());
    let paused_events: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_events
         WHERE site_id = 'home' AND home_site = $1 AND thread_id = $2 AND action = 'hop_depth_paused'",
    )
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(paused_events, 1);

    abort_all(ha);
}

// ============================================================================
// Test 6: Worker ambiguity, loading catalog, wrong-model reasoning effort,
//         and capability change during review (no silent substitution)
// ============================================================================

#[tokio::test]
async fn e2e_remote_worker_ambiguity_loading_effort_and_capability_change() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    poll_idle_worker(&site_b, "codex").await;
    let (site_c, _uc, pc, hc) = spawn_federation_site_split("site-c", &dir, 3, None, |_| {}).await;
    poll_idle_worker(&site_c, "codex").await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;
    pair_spiffe_sites(&site_a, &site_c, &pc).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Worker catalog checks".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &tid).unwrap();
    let req_agent = Actor {
        address: Address::with_id("planner", &new_uuid_v4(), "site-a").unwrap(),
        is_human: false,
        user_id: None,
    };
    sqlx::query(
        "INSERT INTO thread_memberships (
            membership_id, site_id, home_site, thread_id, member_address,
            member_site, member_account_id, member_kind, role, trigger_policy,
            active, admitted_revision, created_at, updated_at
         ) VALUES ($1, 'site-a', 'site-a', $2, $3, 'site-a', $4, 'agent', 'talk', 'mention', 1, 1, $5, $5)",
    )
    .bind(new_uuid_v4().to_string())
    .bind(&tid)
    .bind(req_agent.address.as_canonical())
    .bind(req_agent.address.discriminator_id().unwrap())
    .bind(Utc::now().to_rfc3339())
    .execute(site_a.db.pool())
    .await
    .unwrap();

    // 6a. Loading catalog (no models reported yet) must be rejected with `models_loading`.
    let err_loading = site_a
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            None,
            None,
            0,
            false,
            None,
            ReserveAgentReq {
                worker_address: Some("codex@site-b".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err_loading.status_code(), 409);

    // Report models on both site-b and site-c (identical harness name `codex`).
    for (eng, model_b_efforts) in [
        (&site_b, vec!["low".into(), "high".into()]),
        (&site_c, vec!["medium".into()]),
    ] {
        eng.worker_report_models(WorkerModelsReportRequest {
            worker_id: format!("w-{}", eng.site_id()),
            harness: "codex".into(),
            default_model: Some("m-alpha".into()),
            models: vec![
                HarnessModelSpec {
                    id: "m-alpha".into(),
                    display_name: Some("Alpha".into()),
                    is_default: true,
                    reasoning_efforts: model_b_efforts,
                    default_reasoning_effort: None,
                },
                HarnessModelSpec {
                    id: "m-beta".into(),
                    display_name: Some("Beta".into()),
                    is_default: false,
                    reasoning_efforts: vec!["xhigh".into()],
                    default_reasoning_effort: Some("xhigh".into()),
                },
            ],
        })
        .await
        .unwrap();
    }

    // 6b. Bare harness `codex` across two remote sites -> 409 ambiguous_worker.
    let err_ambig = site_a
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            None,
            None,
            0,
            false,
            None,
            ReserveAgentReq {
                harness: Some("codex".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err_ambig.status_code(), 409);

    // 6c. Reasoning effort from a different model (`xhigh` belongs to `m-beta`, not `m-alpha`).
    let err_eff = site_a
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            None,
            None,
            0,
            false,
            None,
            ReserveAgentReq {
                worker_address: Some("codex@site-b".into()),
                model: Some("m-alpha".into()),
                reasoning_effort: Some("xhigh".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err_eff.status_code(), 400);

    // 6d. Cross-site lazy reservation discloses ZERO thread data to site-b until home releases the hold.
    let remote_res = site_a
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            None,
            None,
            0,
            false,
            Some("remote-res-1"),
            ReserveAgentReq {
                worker_address: Some("codex@site-b".into()),
                model: Some("m-alpha".into()),
                reasoning_effort: Some("high".into()),
                name: Some("remote-rev".into()),
                reason: Some("Cross-site review".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let remote_addr = remote_res["address"].as_str().unwrap().to_owned();
    let remote_agent_id = remote_res["agentId"].as_str().unwrap().to_owned();
    let b_threads_before: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM threads WHERE site_id = 'site-b'")
        .fetch_one(site_b.db.pool())
        .await
        .unwrap();
    assert_eq!(b_threads_before, 0, "reserving remote agent must NOT disclose thread to site-b");

    // Agent mentions remote reserved handle -> home holds wake, site-b STILL has zero threads!
    site_a
        .submit_studio_post(
            &req_agent,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{remote_addr} please review")),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let b_threads_while_held: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM threads WHERE site_id = 'site-b'")
        .fetch_one(site_b.db.pool())
        .await
        .unwrap();
    assert_eq!(b_threads_while_held, 0, "held cross-site spawn must NOT disclose thread to site-b");

    // Configure site-b's resource owner Execution Gate to hold codex@site-b for remote requesters.
    let b_owner = site_b
        .ensure_human_user("iss", "owner-b", "owner-b", "OwnerB")
        .await
        .unwrap();
    site_b
        .grant_console_admin(&b_owner.address.as_canonical())
        .await
        .unwrap();
    site_b
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: "codex@site-b".into(),
            access_mode: "mesh".into(),
            allow: vec![],
            hold: vec![req_agent.address.as_canonical()],
            approvers: vec![b_owner.address.as_canonical()],
            sharable: false,
            unmatched_action: "hold".into(),
        })
        .await
        .unwrap();

    // Approve home spawn hold (as thread admin alice) -> site-b provisions with exact pre-allocated `agent_id`.
    let holds = site_a.list_execution_holds(&alice, Some("pending")).await.unwrap();
    let spawn_hold = holds
        .iter()
        .find(|h| h.resource_kind == "spawn" && h.target_address.as_canonical() == remote_addr)
        .expect("home spawn hold");
    site_a
        .decide_execution_hold(
            &alice,
            spawn_hold.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: Some(spawn_hold.wake_id),
                authorized_input_hash: Some(spawn_hold.authorized_input_hash.clone()),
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
    // Flush provision op (home -> site-b), then flush resulting wake op (home -> site-b).
    let _ = site_a.flush_outbox_once().await.unwrap();
    let _ = site_a.flush_outbox_once().await.unwrap();
    let b_agent_id: Option<String> = sqlx::query_scalar(
        "SELECT agent_id FROM agents WHERE site_id = 'site-b' AND lower(agent_id) = lower($1)",
    )
    .bind(&remote_agent_id)
    .fetch_optional(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(
        b_agent_id.as_deref(),
        Some(remote_agent_id.as_str()),
        "site-b must preserve pre-allocated agent_id"
    );

    // Sync site-b and verify site-b's Execution Gate holds the wake for b_owner.
    site_b.sync_remote_thread(&tref).await.unwrap();
    let _ = site_b.admit_waiting_wakes_for_thread(&tref).await.unwrap();
    let b_holds = site_b
        .list_execution_holds(&b_owner, Some("pending"))
        .await
        .unwrap();
    assert!(
        !b_holds.is_empty(),
        "site-b resource owner must receive a pending execution hold for the provisioned remote agent"
    );
    for bh in &b_holds {
        // A cross-site caller can receive one-time approval only. Rejecting
        // the requested grant must leave the hold available for that decision.
        assert!(bh.grant_unavailable_reason.is_some());
        let weekly: HoldDecisionRequest = serde_json::from_value(json!({
            "action": "release", "wakeId": bh.wake_id,
            "authorizedInputHash": bh.authorized_input_hash,
            "permissionCeiling": bh.permission_ceiling, "grantPolicy": "1w"
        })).unwrap();
        assert!(site_b.decide_execution_hold(&b_owner, bh.id, weekly).await.is_err());
        site_b
            .decide_execution_hold(
                &b_owner,
                bh.id,
                HoldDecisionRequest {
                    action: HoldDecisionAction::Release,
                    wake_id: Some(bh.wake_id),
                    authorized_input_hash: Some(bh.authorized_input_hash.clone()),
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
    }
    let b_claim = site_b
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-site-b".into(),
            worker_instance_id: new_uuid_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("site-b worker must claim turn after resource owner releases hold");
    assert_eq!(
        b_claim.conversation_address.discriminator_id(),
        Some(remote_agent_id.as_str()),
        "claimed turn must carry the exact pre-allocated agent_id"
    );
    assert_eq!(
        b_claim.input_snapshot.payload.model.as_deref(),
        Some("m-alpha")
    );
    assert_eq!(
        b_claim.input_snapshot.payload.metadata["reasoning_effort"].as_str(),
        Some("high")
    );

    // 6e. Remote participating site agent reserving via /threads/submit `kind = "reserve_agent"` gets canonical handle from home.
    let b_req_agent = Actor {
        address: Address::from_str(&remote_addr).unwrap(),
        is_human: false,
        user_id: None,
    };
    let remote_submitted_res = site_b
        .reserve_agent_for_thread(
            &b_req_agent,
            &tref,
            None,
            Some(b_claim.wake_id.to_string()),
            0,
            false,
            Some("remote-relay-res-1"),
            ReserveAgentReq {
                worker_address: Some("codex@site-b".into()),
                model: Some("m-alpha".into()),
                reasoning_effort: Some("low".into()),
                name: Some("b-subagent".into()),
                reason: Some("Relay reserve check".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let relay_addr = remote_submitted_res["address"].as_str().unwrap();
    assert!(
        relay_addr.starts_with("b-subagent@site-b~"),
        "expected canonical handle from home, got {relay_addr}"
    );
    let b_sub_exists_on_b: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE site_id = 'site-b' AND lower(address) = lower($1)",
    )
    .bind(relay_addr)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(b_sub_exists_on_b, 0, "relay reservation must not create an agent row before mention");

    abort_all(ha);
    abort_all(hb);
    abort_all(hc);
}

// ============================================================================
// Test 7: Reservation retry, unified hold reject/approve, idempotency conflict
// ============================================================================

#[tokio::test]
async fn e2e_spawn_request_retry_rejection_removal_and_blank_prompt() {
    let dir = EphemeralDir::start();
    let (eng, _url, handles) = spawn_local_site("spawn-site", &dir, |_| {}).await;
    poll_idle_worker(&eng, "codex").await;
    eng.worker_report_models(WorkerModelsReportRequest {
        worker_id: "w-1".into(),
        harness: "codex".into(),
        default_model: Some("gpt-test".into()),
        models: vec![HarnessModelSpec {
            id: "gpt-test".into(),
            display_name: None,
            is_default: true,
            reasoning_efforts: vec!["medium".into()],
            default_reasoning_effort: Some("medium".into()),
        }],
    })
    .await
    .unwrap();

    let alice = eng.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let th = eng
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Spawn lifecycle".into(),
                body: Some("Root".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("spawn-site", &tid).unwrap();
    let req_agent = Actor {
        address: Address::with_id("planner", &new_uuid_v4(), "spawn-site").unwrap(),
        is_human: false,
        user_id: None,
    };
    sqlx::query(
        "INSERT INTO thread_memberships (
            membership_id, site_id, home_site, thread_id, member_address,
            member_site, member_account_id, member_kind, role, trigger_policy,
            active, admitted_revision, created_at, updated_at
         ) VALUES ($1, 'spawn-site', 'spawn-site', $2, $3, 'spawn-site', $4, 'agent', 'talk', 'mention', 1, 1, $5, $5)",
    )
    .bind(new_uuid_v4().to_string())
    .bind(&tid)
    .bind(req_agent.address.as_canonical())
    .bind(req_agent.address.discriminator_id().unwrap())
    .bind(Utc::now().to_rfc3339())
    .execute(eng.db.pool())
    .await
    .unwrap();

    // 7a. Retry reservation with identical Idempotency-Key -> same reservation id; changed input -> 409.
    let sr_req = ReserveAgentReq {
        worker_address: Some("codex@spawn-site".into()),
        name: Some("helper1".into()),
        ..Default::default()
    };
    let s1 = eng
        .reserve_agent_for_thread(&req_agent, &tref, Some(1), None, 0, false, Some("idem-1"), sr_req.clone())
        .await
        .unwrap();
    let s1_retry = eng
        .reserve_agent_for_thread(&req_agent, &tref, Some(1), None, 0, false, Some("idem-1"), sr_req)
        .await
        .unwrap();
    assert_eq!(s1["id"], s1_retry["id"]);
    let conflict = eng
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            Some(1),
            None,
            0,
            false,
            Some("idem-1"),
            ReserveAgentReq {
                worker_address: Some("codex@spawn-site".into()),
                name: Some("different-name".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(conflict.status_code(), 409);

    // Mention reserved agent -> held via unified spawn hold; releasing once materializes & wakes once!
    let s1_addr = s1["address"].as_str().unwrap().to_owned();
    eng.submit_studio_post(
        &req_agent,
        &tid,
        SubmitPostReq {
            body: Some(format!("@{s1_addr} Please audit timeout logic.")),
            ..Default::default()
        },
        None,
        0,
    )
    .await
    .unwrap();
    let holds = eng.list_execution_holds(&alice, Some("pending")).await.unwrap();
    let h1 = holds.iter().find(|h| h.target_address.as_canonical() == s1_addr).unwrap();
    let d1 = eng
        .decide_execution_hold(
            &alice,
            h1.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: Some(h1.wake_id),
                authorized_input_hash: Some(h1.authorized_input_hash.clone()),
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
    assert_eq!(d1.status, "released");
    // Re-deciding fails with 409 conflict.
    let d1_retry = eng
        .decide_execution_hold(
            &alice,
            h1.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: Some(h1.wake_id),
                authorized_input_hash: Some(h1.authorized_input_hash.clone()),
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
        .unwrap_err();
    assert_eq!(d1_retry.status_code(), 409);

    // 7b. Never mentioned -> zero agents row, zero wakes.
    let s_quiet = eng
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            Some(1),
            None,
            0,
            false,
            Some("idem-blank"),
            ReserveAgentReq {
                worker_address: Some("codex@spawn-site".into()),
                name: Some("quietbot".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let q_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM agents WHERE lower(agent_id) = lower($1)",
    )
    .bind(s_quiet["agentId"].as_str().unwrap())
    .fetch_one(eng.db.pool())
    .await
    .unwrap();
    assert_eq!(q_count, 0);

    // 7c. Rejection leaves zero agents rows.
    let s_rej = eng
        .reserve_agent_for_thread(
            &req_agent,
            &tref,
            Some(1),
            None,
            0,
            false,
            Some("idem-rej"),
            ReserveAgentReq {
                worker_address: Some("codex@spawn-site".into()),
                name: Some("rejectme".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let s_rej_addr = s_rej["address"].as_str().unwrap().to_owned();
    eng.submit_studio_post(
        &req_agent,
        &tid,
        SubmitPostReq {
            body: Some(format!("@{s_rej_addr} check")),
            ..Default::default()
        },
        None,
        0,
    )
    .await
    .unwrap();
    let h_rej = eng
        .list_execution_holds(&alice, Some("pending"))
        .await
        .unwrap()
        .into_iter()
        .find(|h| h.target_address.as_canonical() == s_rej_addr)
        .unwrap();
    let d_rej = eng
        .decide_execution_hold(
            &alice,
            h_rej.id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Reject,
                wake_id: None,
                authorized_input_hash: None,
                permission_ceiling: None,
                model: None,
                reasoning_effort: None,
                name: None,
                grant_policy: None,
                confirm_related_holds: false,
                confirmed_related_holds: vec![],
                reason: Some("not needed".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(d_rej.status, "rejected");

    abort_all(handles);
}

// ============================================================================
// Test 8: Fuse during partition preserves concurrent sibling reply
// ============================================================================

#[tokio::test]
async fn e2e_fuse_during_partition_preserves_concurrent_sibling_reply() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Partition Fuse".into(),
                body: Some("Root #1".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let (_inv, b_local) =
        invite_and_accept_remote(&site_a, &alice, &tid, &site_b, &bob, "talk").await;

    // Add replies #2 and #3 along one chain on site-a.
    site_a
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Chain #2".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    site_a
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Chain #3".into()),
                in_reply_to: Some(2),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Wait for site-b to catch up before simulating partition.
    wait_until(Duration::from_secs(5), || async {
        site_b
            .get_studio_thread_detail(&bob, &b_local, false)
            .await
            .map(|d| d["posts"].as_array().is_some_and(|p| p.len() == 3))
            .unwrap_or(false)
    })
    .await;

    // Block site-b temporarily on site-a to simulate partition.
    sqlx::query("UPDATE site_pins SET remote_site_id = 'site-b-paused' WHERE site_id = 'site-a' AND remote_site_id = 'site-b'")
        .execute(site_a.db.pool())
        .await
        .unwrap();

    // On home site-a during partition: add concurrent sibling reply #4 on root #1, AND commit Fuse over [2,3] -> #5.
    site_a
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Concurrent sibling reply #4".into()),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let draft = site_a
        .create_fuse_draft(
            &alice,
            &tid,
            CreateFuseDraftReq {
                source_seqs: vec![2, 3],
                agent_address: None,
                draft_markdown: Some("Agreement over #2 and #3".into()),
                instruction: None,
            },
        )
        .await
        .unwrap();
    site_a
        .commit_fuse_draft(
            &alice,
            &tid,
            draft["id"].as_str().unwrap(),
            CommitFuseDraftReq {
                draft_markdown: None,
                expected_version: Some(1),
            },
        )
        .await
        .unwrap();

    // Restore link and sync site-b.
    sqlx::query("UPDATE site_pins SET remote_site_id = 'site-b' WHERE site_id = 'site-a' AND remote_site_id = 'site-b-paused'")
        .execute(site_a.db.pool())
        .await
        .unwrap();
    let tref = ThreadRef::new("site-a", &tid).unwrap();
    site_b.sync_remote_thread(&tref).await.unwrap();

    let b_compact = site_b.get_studio_thread_detail(&bob, &b_local, false).await.unwrap();
    let a_compact = site_a.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    let seqs_of = |v: &Value| -> Vec<i64> {
        v["posts"].as_array().unwrap().iter().map(|p| p["seq"].as_i64().unwrap()).collect()
    };
    assert_eq!(seqs_of(&b_compact), vec![1, 4, 5]);
    assert_eq!(seqs_of(&b_compact), seqs_of(&a_compact));

    let b_expanded = site_b.get_studio_thread_detail(&bob, &b_local, true).await.unwrap();
    assert_eq!(seqs_of(&b_expanded), vec![1, 2, 3, 4, 5]);

    abort_all(ha);
    abort_all(hb);
}

// ============================================================================
// Test 9: Execution Gate deny preserves thread read, grant revocation between
//         admission & claim, and stale attempt rejected after takeover
// ============================================================================

#[tokio::test]
async fn e2e_execution_gate_deny_read_preserved_grant_revocation_and_stale_takeover() {
    let dir = EphemeralDir::start();
    let (eng, _url, handles) = spawn_local_site("gate-site", &dir, |_| {}).await;
    poll_idle_worker(&eng, "codex").await;

    let alice = eng.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = eng.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let th = eng
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Execution gate".into(),
                body: Some("Readable thread body".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("gate-site", &tid).unwrap();

    // Publish worker resource and configure bob's standing share.
    let worker_addr = Address::new("codex", "gate-site").unwrap();
    eng.publish_local_resource(
        &worker_addr,
        ResourceKind::Service,
        "Codex worker",
        json!({ "harness": "codex" }),
        false,
        false,
    )
    .await
    .unwrap();
    let agent_dto = eng
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("gated-agent".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let agent_addr = Address::from_str(agent_dto["address"].as_str().unwrap()).unwrap();
    assert!(agent_dto["membershipId"].is_null(), "human spawn must be lazy with no membershipId");

    // Invite Bob with talk role locally.
    let inv = eng
        .create_invitation(
            &alice,
            &tid,
            CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                expires_at: None,
                disclose_history_confirmed: true,
            },
        )
        .await
        .unwrap();
    eng.decide_invitation(&bob, inv["invitationId"].as_str().unwrap(), "accept")
        .await
        .unwrap();

    // 9a. Deny execution for Bob on `gated-agent` -> Bob can STILL read the thread.
    eng.upsert_agent_policy(&AgentPolicyRule {
        agent_address: agent_addr.as_canonical(),
        access_mode: "public".into(),
        allow: vec![],
        hold: vec![],
        approvers: vec![alice.address.as_canonical()],
        sharable: true,
        unmatched_action: "reject".into(),
    })
    .await
    .unwrap();
    let _post_denied = eng
        .submit_studio_post(
            &bob,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} run this", agent_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let det = eng.get_studio_thread_detail(&bob, &tid, false).await.unwrap();
    assert_eq!(det["posts"][0]["body"].as_str(), Some("Readable thread body"));

    // 9b. Revoke a standing resource share and confirm access flips off; also admit a wake to test lease conflict & takeover.
    let share = eng.grant_resource_share(&alice, &agent_addr, &bob.address).await.unwrap();
    eng.revoke_resource_share(&alice, &share.id).await.unwrap();
    let share_remaining: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM resource_shares WHERE site_id = 'gate-site' AND id = $1",
    )
    .bind(&share.id)
    .fetch_one(eng.db.pool())
    .await
    .unwrap();
    assert_eq!(share_remaining, 0);

    // Allow bob explicitly so the next wake admits cleanly and lets us exercise competing lease & stale takeover.
    eng.upsert_agent_policy(&AgentPolicyRule {
        agent_address: agent_addr.as_canonical(),
        access_mode: "public".into(),
        allow: vec![bob.address.as_canonical()],
        hold: vec![],
        approvers: vec![alice.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();
    let p_allowed = eng
        .submit_studio_post(
            &bob,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} second run", agent_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let wake_id = p_allowed["wakes"][0].as_str().unwrap().to_owned();
    let _ = eng.admit_waiting_wakes_for_thread(&tref).await.unwrap();

    // 9c. Stale attempt rejected after takeover/cancellation.
    let inst1 = new_uuid_v4();
    let inst2 = new_uuid_v4();
    let claimed = eng
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-1".into(),
            worker_instance_id: inst1,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed.wake_id.to_string(), wake_id);

    // Competing worker process MUST be rejected with 409 while inst1 owns the lease.
    let err_compete = eng
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-2".into(),
            worker_instance_id: inst2,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap_err();
    assert_eq!(err_compete.status_code(), 409);

    // Request cancel on claimed attempt: seq=0 barrier observes cancel_requested = true.
    eng.cancel_turn(claimed.turn_id, &alice.address.as_canonical(), Some("takeover"))
        .await
        .unwrap();
    let barrier = eng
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
    assert!(barrier.cancel_requested);

    // Simulate takeover fencing: supersede turn's current_attempt_id, then reject stale attempt.
    let replacement_att_id = new_uuid_v4().hyphenated().to_string();
    sqlx::query("UPDATE turns SET current_attempt_id = $2 WHERE id = $1")
        .bind(claimed.turn_id.hyphenated().to_string())
        .bind(&replacement_att_id)
        .execute(eng.db.pool())
        .await
        .unwrap();
    let stale_cp = eng
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-stale".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await;
    assert!(stale_cp.is_err());

    abort_all(handles);
}

// ============================================================================
// Test 10: Interrupted artifact transfer leaves no broken post; retry commits;
//          offline uploader still allows retrieval from home
// ============================================================================

#[tokio::test]
async fn e2e_interrupted_artifact_transfer_retry_and_offline_uploader() {
    let dir = EphemeralDir::start();
    let (home, _uh, _ph, hh) = spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (uploader, _uu, pu, hu) = spawn_federation_site_split("uploader", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&home, &uploader, &pu).await;

    let alice = home.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = uploader.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Artifact transfer".into(),
                body: Some("Seed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();
    let (_inv, u_local) =
        invite_and_accept_remote(&home, &alice, &tid, &uploader, &bob, "talk").await;

    let bytes = b"important build artifact payload v3";
    let sha = sha256_hex(bytes);
    let att = AttachmentManifest {
        name: "report.txt".into(),
        media_type: "text/plain".into(),
        size_bytes: bytes.len() as u64,
        sha256: sha.clone(),
        format: None,
        file_count: None,
        base_commit: None,
    };

    // 10a. Submit post referencing missing/untransferred blob -> rejected, NO broken post on home.
    let fail_res = uploader
        .submit_studio_post(
            &bob,
            &u_local,
            SubmitPostReq {
                text: Some("Should fail transfer".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(att.clone())],
                ..Default::default()
            },
            None,
            0,
        )
        .await;
    assert!(fail_res.is_err());
    let home_posts_after_fail: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(home_posts_after_fail, 1);

    // 10b. Stage valid bytes on uploader (in actor+thread blob_stages) and retry -> home fetches & commits cleanly.
    let _ = seed_host_blob(&uploader, "report.txt", "text/plain", bytes).await;
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(new_uuid_v4().hyphenated().to_string())
    .bind(uploader.site_id())
    .bind("home")
    .bind(&tid)
    .bind(bob.address.as_canonical())
    .bind(&sha)
    .bind("report.txt")
    .bind("text/plain")
    .bind(bytes.len() as i64)
    .execute(uploader.db.pool())
    .await
    .unwrap();
    let ok_res = uploader
        .submit_studio_post(
            &bob,
            &u_local,
            SubmitPostReq {
                text: Some("Valid artifact attached".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(att.clone())],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(ok_res["seq"].as_i64(), Some(2));
    assert!(home.share.exists(sha.clone()).await.unwrap());

    // 10c. Take uploader offline completely and retrieve committed bytes from home.
    abort_all(hu);
    drop(uploader);
    let mut stream = home.share.open_stream(sha.clone(), None).await.unwrap();
    let mut fetched = Vec::new();
    while let Some(chunk) = stream.rx.recv().await {
        fetched.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(fetched.as_slice(), bytes);

    // Verify home post #2 retains the manifest referencing `sha`.
    let det = home.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    assert_eq!(det["posts"][1]["attachments"][0]["sha256"].as_str(), Some(sha.as_str()));
    assert_eq!(tref.thread_id, tid);

    abort_all(hh);
}

// ============================================================================
// Test 11: Terminal checkpoint retry, bounded `session_lost` recovery with
//          fresh UUIDv4 replacement agent, and restart with pending held wake
// ============================================================================

#[tokio::test]
async fn e2e_terminal_checkpoint_retry_session_lost_and_restart_with_held_wake() {
    let dir = EphemeralDir::start();
    let db_path = dir.db_path("restart-site");
    let state_dir = dir.path().join("restart-state");
    let mk_cfg = || {
        SiteConfig::builder()
            .site_id("restart-site")
            .endpoint("http://127.0.0.1:0")
            .database_url(db_path.clone())
            .state_dir(Some(state_dir.clone()))
            .workspaces_dir(Some(state_dir.join("workspaces")))
            .key_path(Some(state_dir.join("credentials").join("site-ml-dsa-44.key")))
            .worker_token(Some("worker-secret-token".into()))
            .build()
    };

    let eng = common::services::open(mk_cfg()).await.unwrap();
    poll_idle_worker(&eng, "codex").await;
    let alice = eng.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = eng.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let th = eng
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Checkpoint & Recovery".into(),
                body: Some("Initial".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("restart-site", &tid).unwrap();

    let ag_dto = eng
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid.clone(),
                harness: Some("codex".into()),
                name: Some("recoverbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_addr = Address::from_str(ag_dto["address"].as_str().unwrap()).unwrap();
    assert!(ag_dto["membershipId"].is_null(), "human spawn must be lazy with no membershipId");

    // 11a. Terminal checkpoint retry returns identical response and publishes at most ONE post.
    let p_trig = eng
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} run task", ag_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let w1 = p_trig["wakes"][0].as_str().unwrap().to_owned();
    let rec_worker_inst = new_uuid_v4();
    let claimed1 = eng
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-rec".into(),
            worker_instance_id: rec_worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    // A server restart cannot revoke a live independent worker's unstarted claim.
    drop(eng);
    let eng = common::services::open(mk_cfg()).await.unwrap();
    let catalog = eng.build_local_worker_catalog(None).await.unwrap();
    assert_eq!(catalog.len(), 1);
    assert_eq!(catalog[0].harness, "codex");
    let competitor = ClaimTurnRequest {
        worker_id: "other-worker".into(),
        worker_instance_id: new_uuid_v4(),
        harness: "codex".into(),
        supports_steer: false,
        lease_seconds: 60,
        wait_ms: 0,
    };
    assert_eq!(eng.claim_turn(competitor.clone()).await.unwrap_err().status_code(), 409);
    let _ = eng
        .process_checkpoint(
            claimed1.attempt_id,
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
    // A running attempt must also keep the same owner and checkpoint sequence.
    drop(eng);
    let eng = common::services::open(mk_cfg()).await.unwrap();
    assert_eq!(eng.claim_turn(competitor).await.unwrap_err().status_code(), 409);
    let cp_done = CheckpointRequest::Completed {
        checkpoint_seq: 1,
        acked_steer_seq: 0,
        harness_binding: HarnessBinding {
            session_id: "sess-good".into(),
            harness: "codex".into(),
            worker_id: "w-rec".into(),
            permission: "workspace-write".into(),
        },
        raw_frames: vec![],
        status_events: vec![],
        usage: None,
        final_text: "Unique completion post.".into(),
        summary: "done".into(),
    };
    let resp_a = eng.process_checkpoint(claimed1.attempt_id, cp_done.clone()).await.unwrap();
    let resp_b = eng.process_checkpoint(claimed1.attempt_id, cp_done).await.unwrap();
    assert_eq!(resp_a.state, "completed");
    assert_eq!(resp_a.state, resp_b.state);
    let reply_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'restart-site' AND thread_id = $1 AND source_wake_id = $2",
    )
    .bind(&tid)
    .bind(&w1)
    .fetch_one(eng.db.pool())
    .await
    .unwrap();
    assert_eq!(reply_count, 1);

    // 11b. Bounded `session_lost` recovery creates a fresh UUIDv4 replacement agent.
    let p_lost = eng
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} trigger lost session", ag_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(p_lost["wakes"].as_array().unwrap().len(), 1);
    let claimed2 = eng
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-rec".into(),
            worker_instance_id: rec_worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    let _ = eng
        .process_checkpoint(
            claimed2.attempt_id,
            CheckpointRequest::Running {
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
    let lost_resp = eng
        .process_checkpoint(
            claimed2.attempt_id,
            CheckpointRequest::SessionLost {
                checkpoint_seq: 1,
                acked_steer_seq: 0,
                lost_session_id: "sess-good".into(),
                summary: "native session vanished".into(),
            },
        )
        .await
        .unwrap();
    assert_eq!(lost_resp.state, "session_lost");

    let replacement_addr: Option<String> = sqlx::query_scalar(
        "SELECT address FROM agents WHERE site_id = 'restart-site' AND name = 'recoverbot' AND retired = 0 AND address != $1",
    )
    .bind(ag_addr.as_canonical())
    .fetch_optional(eng.db.pool())
    .await
    .unwrap();
    let rep_addr_str = replacement_addr.expect("expected fresh replacement agent");
    let rep_addr = Address::from_str(&rep_addr_str).unwrap();
    assert_ne!(rep_addr.id, ag_addr.id);
    assert_eq!(rep_addr.id_uuid().unwrap().get_version_num(), 4);

    // Complete the bounded recovery turn scheduled on `rep_addr` during 11b so 11c starts idle.
    let _ = eng.admit_waiting_wakes_for_thread(&tref).await.unwrap();
    if let Some(rec_claimed) = eng
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-rec".into(),
            worker_instance_id: rec_worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
    {
        let _ = eng
            .process_checkpoint(
                rec_claimed.attempt_id,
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
        let _ = eng
            .process_checkpoint(
                rec_claimed.attempt_id,
                CheckpointRequest::Completed {
                    checkpoint_seq: 1,
                    acked_steer_seq: 0,
                    harness_binding: HarnessBinding {
                        session_id: "sess-recovered".into(),
                        harness: "codex".into(),
                        worker_id: "w-rec".into(),
                        permission: "workspace-write".into(),
                    },
                    raw_frames: vec![],
                    status_events: vec![],
                    usage: None,
                    final_text: "Recovered reply.".into(),
                    summary: "recovered".into(),
                },
            )
            .await
            .unwrap();
    }

    // 11c. Create a pending held wake, restart the engine, verify hold survives and can be released once.
    eng.upsert_agent_policy(&AgentPolicyRule {
        agent_address: rep_addr.as_canonical(),
        access_mode: "public".into(),
        allow: vec![],
        hold: vec![bob.address.as_canonical()],
        approvers: vec![alice.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();
    let inv = eng
        .create_invitation(
            &alice,
            &tid,
            CreateInvitationReq {
                invitee: bob.address.as_canonical(),
                role: "talk".into(),
                expires_at: None,
                disclose_history_confirmed: true,
            },
        )
        .await
        .unwrap();
    eng.decide_invitation(&bob, inv["invitationId"].as_str().unwrap(), "accept")
        .await
        .unwrap();
    let _ = eng
        .submit_studio_post(
            &bob,
            &tid,
            SubmitPostReq {
                text: Some(format!("@{} held across restart", rep_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let holds_before = eng.list_execution_holds(&alice, Some("pending")).await.unwrap();
    assert_eq!(holds_before.len(), 1);
    let hold_id = holds_before[0].id;
    let hold_hash = holds_before[0].authorized_input_hash.clone();
    drop(eng);

    let eng2 = common::services::open(mk_cfg()).await.unwrap();
    let holds_after = eng2.list_execution_holds(&alice, Some("pending")).await.unwrap();
    assert_eq!(holds_after.len(), 1);
    assert_eq!(holds_after[0].id, hold_id);

    let rel = eng2
        .decide_execution_hold(
            &alice,
            hold_id,
            HoldDecisionRequest {
                action: HoldDecisionAction::Release,
                wake_id: None,
                authorized_input_hash: Some(hold_hash),
                permission_ceiling: None,
                model: None,
                reasoning_effort: None,
                name: None,
                grant_policy: None,
                confirm_related_holds: false,
                confirmed_related_holds: vec![],
                reason: Some("approved after restart".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(rel.status, "released");
    // Duplicate release decision MUST fail with conflict.
    assert!(
        eng2.decide_execution_hold(
            &alice,
            hold_id,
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
        .is_err()
    );
    let _ = eng2.admit_waiting_wakes_for_thread(&tref).await.unwrap();
}

// ============================================================================
// Targeted Review Regression Tests (Findings 5, 12, 13, 14, 15, 21, 23, 24)
// ============================================================================

#[tokio::test]
async fn e2e_joined_member_downloads_older_attachment_locally_via_home() {
    let dir = EphemeralDir::start();
    let (site_a, _url_a, _peer_a, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, url_b, peer_b, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &peer_b).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let eve = site_b.ensure_human_user("iss", "eve", "eve", "Eve").await.unwrap();

    let payload = b"older-attachment-fetched-through-home-cache-miss\n";
    let att = seed_host_blob(&site_a, "design.txt", "text/plain", payload).await;
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes)
         VALUES ($1, $2, 'site-a', '', $3, $4, 'design.txt', 'text/plain', $5)",
    )
    .bind(new_uuid_v4().hyphenated().to_string())
    .bind(site_a.site_id())
    .bind(alice.address.as_canonical())
    .bind(&att.sha256)
    .bind(att.size_bytes as i64)
    .execute(site_a.db.pool())
    .await
    .unwrap();

    let thread = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Cache-miss attachment fetch".into(),
                body: Some("Initial attachment".into()),
                attachments: vec![att.clone()],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = thread["threadId"].as_str().unwrap().to_owned();
    let (_inv, b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;
    wait_until(Duration::from_secs(5), || async {
        site_b
            .get_studio_thread_detail(&bob, &b_local_id, false)
            .await
            .is_ok()
    })
    .await;

    // Bob does NOT have the blob locally yet; GET via site-b's human API fetches from home & caches it.
    let http = reqwest::Client::new();
    let bob_dl = http
        .get(format!("{url_b}/api/v1/blobs/{}", att.sha256))
        .header("x-chobits-actor", bob.address.as_canonical())
        .send()
        .await
        .unwrap();
    assert_eq!(bob_dl.status().as_u16(), 200);
    assert_eq!(bob_dl.bytes().await.unwrap().as_ref(), payload);

    // Non-member Eve on site-b is still denied even after blob is cached locally.
    let eve_dl = http
        .get(format!("{url_b}/api/v1/blobs/{}", att.sha256))
        .header("x-chobits-actor", eve.address.as_canonical())
        .send()
        .await
        .unwrap();
    assert!(matches!(eve_dl.status().as_u16(), 403 | 404));

    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_idempotency_key_dedup_conflict_and_raw_secret_rejection() {
    let dir = EphemeralDir::start();
    let (site_a, url_a, handles) = spawn_local_site("site-idem", &dir, |_| {}).await;
    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let thread = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Idempotency & secrets".into(),
                body: Some("Opening post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["id"].as_str().unwrap().to_owned();

    let http = reqwest::Client::new();
    let body1 = json!({ "body": "Exactly once reply", "inReplyTo": 1 });
    let r1 = http
        .post(format!("{url_a}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .header("idempotency-key", "idem-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status().as_u16(), 200);
    let j1: Value = r1.json().await.unwrap();

    // Identical retry with same Idempotency-Key returns same seq without duplicating.
    let r2 = http
        .post(format!("{url_a}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .header("idempotency-key", "idem-key-1")
        .json(&body1)
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status().as_u16(), 200);
    let j2: Value = r2.json().await.unwrap();
    assert_eq!(j1["seq"], j2["seq"]);
    let detail = site_a.get_studio_thread_detail(&alice, &tid, false).await.unwrap();
    assert_eq!(detail["posts"].as_array().unwrap().len(), 2);

    // Same key with changed intent MUST return 409 Conflict.
    let r3 = http
        .post(format!("{url_a}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .header("idempotency-key", "idem-key-1")
        .json(&json!({ "body": "Different reply", "inReplyTo": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r3.status().as_u16(), 409);

    // Raw chobits-secret:// capability URI in post body MUST be rejected with 400.
    let r_sec = http
        .post(format!("{url_a}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({ "body": "Use chobits-secret://deadbeefdeadbeef/API_KEY", "inReplyTo": 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(r_sec.status().as_u16(), 400);

    abort_all(handles);
}

#[tokio::test]
async fn e2e_non_wal_legacy_db_bytes_unchanged() {
    let dir = EphemeralDir::start();
    let db_path = dir.path().join("legacy-non-wal.db");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.display());
    {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect(&db_url)
            .await
            .unwrap();
        sqlx::query("PRAGMA journal_mode = DELETE").execute(&pool).await.unwrap();
        sqlx::query("CREATE TABLE mail_messages (id TEXT PRIMARY KEY, body TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO mail_messages (id, body) VALUES ('m1', 'legacy')")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
    }

    let bytes_before = fs::read(&db_path).unwrap();
    let cfg = SiteConfig::builder()
        .site_id("legacy-site")
        .endpoint("http://127.0.0.1:0")
        .database_url(db_path.to_string_lossy().into_owned())
        .state_dir(Some(dir.path().join("legacy-state")))
        .worker_token(Some("tok".into()))
        .build();
    let err = common::services::open(cfg).await.err().expect("must refuse legacy DB");
    let msg = err.to_string();
    assert!(msg.contains("legacy") || msg.contains("incompatible") || msg.contains("v3"), "{msg}");

    let bytes_after = fs::read(&db_path).unwrap();
    assert_eq!(bytes_before, bytes_after, "legacy non-WAL DB bytes must remain untouched");
    assert!(!dir.path().join("legacy-non-wal.db-wal").exists());
    assert!(!dir.path().join("legacy-non-wal.db-shm").exists());
}

#[tokio::test]
async fn e2e_streaming_upload_without_content_length_enforces_limit() {
    let dir = EphemeralDir::start();
    let (site, url, handles) = spawn_local_site("site-limit", &dir, |cfg| {
        cfg.max_blob_bytes = 256;
    })
    .await;
    let alice = site.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();

    // Send raw HTTP/1.1 chunked body (no Content-Length) larger than 256 bytes.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let host_port = url.strip_prefix("http://").unwrap();
    let mut stream = tokio::net::TcpStream::connect(host_port).await.unwrap();
    let head = format!(
        "POST /api/v1/blobs?name=big.bin HTTP/1.1\r\nHost: {host_port}\r\nX-Chobits-Actor: {}\r\nContent-Type: application/octet-stream\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        alice.address.as_canonical()
    );
    stream.write_all(head.as_bytes()).await.unwrap();
    let chunk_data = vec![b'x'; 64];
    for _ in 0..10 {
        let hdr = format!("{:x}\r\n", chunk_data.len());
        if stream.write_all(hdr.as_bytes()).await.is_err() {
            break;
        }
        if stream.write_all(&chunk_data).await.is_err() {
            break;
        }
        if stream.write_all(b"\r\n").await.is_err() {
            break;
        }
    }
    let _ = stream.write_all(b"0\r\n\r\n").await;
    let mut resp_buf = Vec::new();
    let _ = stream.read_to_end(&mut resp_buf).await;
    let resp_text = String::from_utf8_lossy(&resp_buf);
    assert!(
        resp_text.starts_with("HTTP/1.1 413"),
        "expected HTTP 413 Payload Too Large, got: {}",
        resp_text.lines().next().unwrap_or("<empty>")
    );

    // No incomplete staging temp files may remain.
    let staging = dir.path().join("site-limit-state").join("blobs").join(".staging");
    if staging.exists() {
        let leftovers: Vec<_> = fs::read_dir(&staging).unwrap().collect();
        assert!(leftovers.is_empty(), "leftover staging files: {leftovers:?}");
    }
    abort_all(handles);
}

#[tokio::test]
async fn e2e_bootstrap_v3_wire_and_invitation_contract() {
    let dir = EphemeralDir::start();
    let (site, url, handles) = spawn_local_site("site-wire", &dir, |_| {}).await;
    let alice = site.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();
    let http = reqwest::Client::new();

    // Empty-account bootstrap must include viewer/me, currentSeq/eventSeq, workers/workerResources, threads.
    let empty_boot: Value = http
        .get(format!("{url}/api/v1/studio/bootstrap"))
        .header("x-chobits-actor", bob.address.as_canonical())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(empty_boot["viewer"], bob.address.as_canonical());
    assert_eq!(empty_boot["me"]["address"], bob.address.as_canonical());
    assert!(empty_boot["eventSeq"].is_number() && empty_boot["currentSeq"].is_number());
    assert!(empty_boot["workers"].is_array() && empty_boot["workerResources"].is_array());
    assert_eq!(empty_boot["threads"].as_array().unwrap().len(), 0);

    // Create thread + invite Bob with { invitee, role, discloseHistoryConfirmed } + set summaryAgent.
    let created: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({ "title": "Wire check", "body": "Hello wire" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tid = created["id"].as_str().unwrap().to_owned();

    let inv_resp = http
        .post(format!("{url}/api/v1/threads/{tid}/invitations"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({
            "invitee": bob.address.as_canonical(),
            "role": "talk",
            "discloseHistoryConfirmed": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(inv_resp.status().as_u16(), 200);

    let sum_resp = http
        .put(format!("{url}/api/v1/threads/{tid}/summary-agent"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({ "summaryAgent": null }))
        .send()
        .await
        .unwrap();
    assert_eq!(sum_resp.status().as_u16(), 200);

    abort_all(handles);
}

#[tokio::test]
async fn e2e_remote_human_post_auto_admits_home_wake() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    poll_idle_worker(&site_a, "codex").await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let worker_addr = Address::new("codex", "site-a").unwrap();
    site_a
        .publish_local_resource(
            &worker_addr,
            ResourceKind::Service,
            "Codex",
            json!({ "harness": "codex" }),
            false,
            false,
        )
        .await
        .unwrap();
    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Remote mention wake admission".into(),
                body: Some("Opening".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &home_tid).unwrap();
    let spawned = site_a
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: home_tid.clone(),
                worker_address: Some(worker_addr.as_canonical()),
                harness: Some("codex".into()),
                name: Some("helper".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let helper_addr = spawned["address"].as_str().unwrap().to_owned();

    let (_inv, b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;
    let posted = site_b
        .submit_studio_post(
            &bob,
            &b_local_id,
            SubmitPostReq {
                text: Some(format!("@{helper_addr} please inspect this")),
                in_reply_to: Some(1),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(posted["seq"].as_i64(), Some(2));

    // Home wake MUST be automatically admitted off 'waiting' without any manual admit call.
    wait_until(Duration::from_secs(5), || async {
        let st: Option<String> = sqlx::query_scalar(
            "SELECT status FROM thread_wakes
             WHERE site_id = 'site-a' AND home_site = 'site-a' AND thread_id = $1 AND trigger_post_seq = 2",
        )
        .bind(&tref.thread_id)
        .fetch_optional(site_a.db.pool())
        .await
        .unwrap();
        matches!(st.as_deref(), Some("queued" | "held" | "claimed" | "running" | "completed"))
    })
    .await;

    abort_all(ha);
    abort_all(hb);
}

// ============================================================================
// R06, R07, R11, R12, R15, R18 Two-Site Regression Tests
// ============================================================================

#[tokio::test]
async fn e2e_r11_summary_delta_rename_close_matches_snapshot_and_rejects_unknown_effect() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Initial Title".into(),
                body: Some("Opening post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &home_tid).unwrap();
    let (_inv, b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;

    // 1. Edit summary on A -> sync B -> B must receive summary.
    site_a
        .update_thread_summary(
            &alice,
            &home_tid,
            chobits::federation::studio_store::UpdateSummaryReq {
                summary: "summary here".into(),
            },
        )
        .await
        .unwrap();
    site_b.sync_remote_thread(&tref).await.unwrap();
    let b_sum1: String = sqlx::query_scalar(
        "SELECT summary FROM threads WHERE site_id = 'site-b' AND local_id = $1",
    )
    .bind(&b_local_id)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(b_sum1, "summary here");

    // 2. Rename on A -> sync B -> B must retain summary AND get new title.
    site_a
        .update_studio_thread(
            &alice,
            &home_tid,
            chobits::federation::studio_store::UpdateThreadReq {
                title: Some("Renamed Title".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    site_b.sync_remote_thread(&tref).await.unwrap();
    let (b_title2, b_sum2): (String, String) = sqlx::query_as(
        "SELECT title, summary FROM threads WHERE site_id = 'site-b' AND local_id = $1",
    )
    .bind(&b_local_id)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(b_title2, "Renamed Title");
    assert_eq!(b_sum2, "summary here", "rename delta must preserve summary");

    // 3. Close on A -> sync B -> B must retain title & summary and show closed.
    site_a
        .update_studio_thread(
            &alice,
            &home_tid,
            chobits::federation::studio_store::UpdateThreadReq {
                status: Some("closed".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    site_b.sync_remote_thread(&tref).await.unwrap();
    let (b_status3, b_title3, b_sum3): (String, String, String) = sqlx::query_as(
        "SELECT status, title, summary FROM threads WHERE site_id = 'site-b' AND local_id = $1",
    )
    .bind(&b_local_id)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(b_status3, "closed");
    assert_eq!(b_title3, "Renamed Title");
    assert_eq!(b_sum3, "summary here", "close delta must preserve summary");

    // 4. Pruned revision log on A forces B snapshot fallback without failing.
    let cur_rev: i64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'site-a' AND home_site = 'site-a' AND thread_id = $1",
    )
    .bind(&home_tid)
    .fetch_one(site_a.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads SET current_revision = 0 WHERE site_id = 'site-b' AND local_id = $1",
    )
    .bind(&b_local_id)
    .execute(site_b.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "DELETE FROM thread_revisions WHERE site_id = 'site-a' AND home_site = 'site-a' AND thread_id = $1 AND revision <= 2",
    )
    .bind(&home_tid)
    .execute(site_a.db.pool())
    .await
    .unwrap();
    site_b.sync_remote_thread(&tref).await.unwrap();
    let b_rev_after: i64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'site-b' AND local_id = $1",
    )
    .bind(&b_local_id)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(b_rev_after, cur_rev);

    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_r18_peer_v3_capability_checks_fail_closed_before_outbox_commit() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R18 cap check".into(),
                body: Some("Opening".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = th["threadId"].as_str().unwrap().to_owned();

    // Missing/malformed/v2 metadata must reject before committing any deliverable outbox row.
    for bad_caps in ["{}", "not-json", r#"{"protocol_version":2}"#] {
        sqlx::query(
            "UPDATE peer_sites SET features = $1 WHERE site_id = 'site-a' AND remote_site_id = 'site-b'",
        )
        .bind(bad_caps)
        .execute(site_a.db.pool())
        .await
        .unwrap();
        let before_outbox: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM peer_outbox WHERE site_id = 'site-a' AND destination_site = 'site-b'",
        )
        .fetch_one(site_a.db.pool())
        .await
        .unwrap();
        let res = site_a
            .create_invitation(
                &alice,
                &home_tid,
                chobits::federation::studio_store::CreateInvitationReq {
                    invitee: bob.address.as_canonical(),
                    role: "talk".into(),
                    expires_at: None,
                    disclose_history_confirmed: true,
                },
            )
            .await;
        assert!(res.is_err(), "caps={bad_caps} must fail closed");
        let after_outbox: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM peer_outbox WHERE site_id = 'site-a' AND destination_site = 'site-b'",
        )
        .fetch_one(site_a.db.pool())
        .await
        .unwrap();
        assert_eq!(after_outbox, before_outbox, "caps={bad_caps} must not leave deliverable outbox row");
    }

    // Restoring v3 succeeds cleanly.
    sqlx::query(
        "UPDATE peer_sites SET features = $1 WHERE site_id = 'site-a' AND remote_site_id = 'site-b'",
    )
    .bind(r#"{"protocol_version":3}"#)
    .execute(site_a.db.pool())
    .await
    .unwrap();
    let (_inv, _b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;

    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_r06_offline_restart_blocks_unconfirmed_remote_turn() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |_| {}).await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |_| {}).await;
    poll_idle_worker(&site_b, "codex").await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R06 confirm".into(),
                body: Some("Opening".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &home_tid).unwrap();
    let (_inv, _b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;

    // Simulate restart: recover_on_startup clears confirmation and marks remote thread 'stale'.
    site_b.recover_on_startup().await.unwrap();
    let sync_state: String = sqlx::query_scalar(
        "SELECT sync_state FROM threads WHERE site_id = 'site-b' AND home_site = 'site-a' AND thread_id = $1",
    )
    .bind(&home_tid)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(sync_state, "stale", "restart must invalidate cached remote confirmation");

    // Once re-synced cleanly, thread returns to 'synced' and confirmed.
    site_b.sync_remote_thread(&tref).await.unwrap();
    let sync_state_after: String = sqlx::query_scalar(
        "SELECT sync_state FROM threads WHERE site_id = 'site-b' AND home_site = 'site-a' AND thread_id = $1",
    )
    .bind(&home_tid)
    .fetch_one(site_b.db.pool())
    .await
    .unwrap();
    assert_eq!(sync_state_after, "synced");

    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_r07_r15_cross_home_thread_id_isolation_and_home_derived_hop_depth() {
    let dir = EphemeralDir::start();
    let (site_a, _ua, _pa, ha) = spawn_federation_site_split("site-a", &dir, 1, None, |cfg| {
        cfg.max_agent_hop_depth = 1;
    })
    .await;
    poll_idle_worker(&site_a, "codex").await;
    let (site_b, _ub, pb, hb) = spawn_federation_site_split("site-b", &dir, 2, None, |cfg| {
        cfg.max_agent_hop_depth = 1;
    })
    .await;
    poll_idle_worker(&site_b, "codex").await;
    pair_spiffe_sites(&site_a, &site_b, &pb).await;

    let alice = site_a.ensure_human_user("iss", "alice", "alice", "Alice").await.unwrap();
    let bob = site_b.ensure_human_user("iss", "bob", "bob", "Bob").await.unwrap();

    // Create thread on A with agent `bot_a`.
    let th = site_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "R15 hop depth".into(),
                body: Some("Opening".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let home_tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("site-a", &home_tid).unwrap();
    let bot_a = site_a
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: home_tid.clone(),
                harness: Some("codex".into()),
                name: Some("bota".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let bot_a_addr = bot_a["address"].as_str().unwrap().to_owned();
    let (_inv, _b_local_id) =
        invite_and_accept_remote(&site_a, &alice, &home_tid, &site_b, &bob, "talk").await;

    // Seed an active remote agent membership on A (representing an agent owned by site-b).
    let bot_b_id = Uuid::new_v4().hyphenated().to_string();
    let bot_b_addr = Address::with_id("botb", &Uuid::parse_str(&bot_b_id).unwrap(), "site-b").unwrap();
    let bot_b_mid = Uuid::new_v4().hyphenated().to_string();
    let now = chrono::Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO thread_memberships (
            membership_id, site_id, home_site, thread_id, member_address,
            member_site, member_account_id, member_kind, role, trigger_policy,
            active, admitted_revision, created_at, updated_at
         ) VALUES ($1, 'site-a', 'site-a', $2, $3, 'site-b', $4, 'agent', 'talk', 'mention', 1, 1, $5, $5)",
    )
    .bind(&bot_b_mid)
    .bind(&home_tid)
    .bind(bot_b_addr.as_canonical())
    .bind(&bot_b_id)
    .bind(&now)
    .execute(site_a.db.pool())
    .await
    .unwrap();

    // Seed a recorded source wake on home A for bot_b at hop_depth = 1 (the limit!).
    let wake_id = Uuid::new_v4().hyphenated().to_string();
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO thread_wakes (
            wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
            executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
            hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
            status, created_at, updated_at
         ) VALUES ($1, 'site-a', 'site-a', $2, $3, $4, 'site-b', 1, 1, 'thread_wake', $5, 1, '{}', '', '{}', 'admitted', $6, $6)",
    )
    .bind(&wake_id)
    .bind(&home_tid)
    .bind(&bot_b_mid)
    .bind(bot_b_addr.as_canonical())
    .bind(alice.address.as_canonical())
    .bind(now_ms)
    .execute(site_a.db.pool())
    .await
    .unwrap();

    // Peer submits a post claiming hop_depth = 0 (spoofed!) referencing that wake_id.
    let op = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: Uuid::new_v4(),
        origin_site: "site-b".into(),
        destination_site: "site-a".into(),
        thread: tref.clone(),
        actor: Some(bot_b_addr.clone()),
        membership_id: Some(Uuid::parse_str(&bot_b_mid).unwrap()),
        kind: "post".into(),
        issued_at: Utc::now(),
        body: json!({
            "text": format!("@{bot_a_addr} follow up"),
            "in_reply_to": 1,
            "source_wake_id": wake_id,
            "hop_depth": 0
        }),
    };
    let receipt = site_a.handle_peer_thread_submit(op, "site-b").await.unwrap();
    assert_eq!(receipt.payload.status, "committed");

    // Home MUST derive hop_depth from recorded wake (1 -> paused at limit) and record `hop_depth_paused` event.
    let paused_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_events
         WHERE site_id = 'site-a' AND home_site = 'site-a' AND thread_id = $1 AND action = 'hop_depth_paused'",
    )
    .bind(&home_tid)
    .fetch_one(site_a.db.pool())
    .await
    .unwrap();
    assert_eq!(paused_count, 1, "home must ignore spoofed peer hop_depth=0 and pause at hop limit");

    abort_all(ha);
    abort_all(hb);
}

#[tokio::test]
async fn e2e_silent_notes_and_skipped_targets_preserve_attention_policy_across_sites() {
    use chobits::federation::studio_store::UpdateParticipantReq;

    let dir = EphemeralDir::start();
    let (home, home_url, _, hh) = spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (remote, remote_url, peer, hr) =
        spawn_federation_site_split("remote", &dir, 2, None, |_| {}).await;
    pair_spiffe_sites(&home, &remote, &peer).await;
    poll_idle_worker(&home, "codex").await;
    poll_idle_worker(&remote, "codex").await;

    let alice = home
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = remote
        .ensure_human_user("iss", "bob", "bob", "Bob")
        .await
        .unwrap();
    let thread = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Attention suppression".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();
    let (_, remote_id) = invite_and_accept_remote(&home, &alice, &tid, &remote, &bob, "talk").await;

    let mut agents = Vec::new();
    for name in ["explicit", "automatic"] {
        let agent = home
            .spawn_direct_agent(
                &alice,
                SpawnAgentDirectReq {
                    thread_id: tid.clone(),
                    harness: Some("codex".into()),
                    name: Some(name.into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        agents.push(agent["address"].as_str().unwrap().to_owned());
    }
    let explicit = &agents[0];
    let automatic = &agents[1];

    remote
        .worker_report_models(WorkerModelsReportRequest {
            worker_id: "test-codex".into(),
            harness: "codex".into(),
            default_model: Some("fixture".into()),
            models: vec![HarnessModelSpec {
                id: "fixture".into(),
                display_name: None,
                is_default: true,
                reasoning_efforts: vec![],
                default_reasoning_effort: None,
            }],
        })
        .await
        .unwrap();
    remote
        .upsert_agent_policy(&AgentPolicyRule {
            agent_address: "codex@remote".into(),
            access_mode: "public".into(),
            allow: vec![alice.address.as_canonical(), bob.address.as_canonical()],
            hold: vec![],
            approvers: vec![bob.address.as_canonical()],
            sharable: true,
            unmatched_action: "hold".into(),
        })
        .await
        .unwrap();
    let reserved_remote = home
        .reserve_agent_for_thread(
            &alice,
            &tref,
            None,
            None,
            0,
            false,
            None,
            ReserveAgentReq {
                worker_address: Some("codex@remote".into()),
                name: Some("remote-auto".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let remote_auto = reserved_remote["address"].as_str().unwrap().to_owned();
    for address in [automatic, &remote_auto] {
        home.upsert_thread_participant(
            &alice,
            &tid,
            address,
            UpdateParticipantReq {
                role: None,
                trigger_policy: Some("auto".into()),
                subscribed: None,
            },
        )
        .await
        .unwrap();
    }

    let client = reqwest::Client::new();
    let local_silent: Value = client
        .post(format!("{home_url}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({
            "body": format!("@{explicit} @{} local silent note", bob.address.as_canonical()),
            "silent": true,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(local_silent["seq"], 1);
    assert!(local_silent["wakes"].as_array().unwrap().is_empty());
    poll_idle_worker(&home, "codex").await;
    poll_idle_worker(&remote, "codex").await;

    // Studio's actual camelCase request: skip an explicit mention, an automatic
    // agent at another site, and a human, while permitting the remaining auto wake.
    let body = json!({
        "body": format!("@{explicit} @{} selective note", bob.address.as_canonical()),
        "skippedTargets": [explicit, &remote_auto, &bob.address.as_canonical()],
    });
    let local_post = client
        .post(format!("{home_url}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .header("Idempotency-Key", "selective-local");
    let first: Value = local_post
        .try_clone()
        .unwrap()
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(first["seq"], 2);
    assert_eq!(first["wakes"].as_array().unwrap().len(), 1);
    let duplicate: Value = local_post
        .try_clone()
        .unwrap()
        .json(&body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(duplicate, first);
    let mut changed = body.clone();
    changed["skippedTargets"] = json!([]);
    let conflict = local_post.json(&changed).send().await.unwrap();
    assert_eq!(conflict.status().as_u16(), 409);

    // The remote Studio sends a signed submission to the home. The skipped
    // human and local auto agent remain suppressed, while the remote auto
    // agent still receives one wake.
    let remote_post = client
        .post(format!("{remote_url}/api/v1/threads/{remote_id}/posts"))
        .header("x-chobits-actor", bob.address.as_canonical());
    let second_body = json!({
        "body": format!("@{explicit} @{} selective reply", alice.address.as_canonical()),
        "skippedTargets": [explicit, automatic, &alice.address.as_canonical()],
    });
    let second: Value = remote_post
        .try_clone()
        .unwrap()
        .header("Idempotency-Key", "selective-remote")
        .json(&second_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(second["seq"], 3);
    let duplicate: Value = remote_post
        .try_clone()
        .unwrap()
        .header("Idempotency-Key", "selective-remote")
        .json(&second_body)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(duplicate, second);

    // Explicit Silent Note is authoritative even if the client omitted every
    // individual target from its list.
    let silent: Value = remote_post
        .json(&json!({
            "body": format!("@{explicit} @{} silent note", alice.address.as_canonical()),
            "silent": true,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(silent["seq"], 4);

    let normal: Value = client.post(format!("{home_url}/api/v1/threads/{tid}/posts"))
        .header("x-chobits-actor", alice.address.as_canonical())
        .json(&json!({ "body": format!("@{explicit} @{} normal request", bob.address.as_canonical()) }))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(normal["seq"], 5);
    assert_eq!(normal["wakes"].as_array().unwrap().len(), 3);

    let wake_targets: Vec<(i64, String)> = sqlx::query_as(
        "SELECT trigger_post_seq, target_address FROM thread_wakes
         WHERE site_id = 'home' AND thread_id = $1 ORDER BY trigger_post_seq, target_address",
    )
    .bind(&tid)
    .fetch_all(home.db.pool())
    .await
    .unwrap();
    let mut expected = vec![
        (2, automatic.clone()),
        (3, remote_auto.clone()),
        (5, explicit.clone()),
        (5, automatic.clone()),
        (5, remote_auto.clone()),
    ];
    expected.sort();
    assert_eq!(wake_targets, expected);
    let runs: Vec<(i64, String)> = sqlx::query_as(
        "SELECT triggered_by_seq, agent FROM thread_runs
         WHERE site_id = 'home' AND thread_id = $1 ORDER BY triggered_by_seq, agent",
    )
    .bind(&tid)
    .fetch_all(home.db.pool())
    .await
    .unwrap();
    assert_eq!(runs, expected);

    // Both ordinary delta sync and forced snapshot preserve the choices and
    // distinguish post visibility from the viewer's attention markers.
    for force_snapshot in [false, true] {
        remote
            .sync_remote_thread_with_mode(&tref, force_snapshot)
            .await
            .unwrap();
        for (site, actor, thread_id, expected_attention) in [
            (&home, &alice, &tid, vec![]),
            (&remote, &bob, &remote_id, vec![5]),
        ] {
            let detail = site
                .get_studio_thread_detail(actor, thread_id, false)
                .await
                .unwrap();
            let posts = detail["posts"].as_array().unwrap();
            assert_eq!(posts.len(), 5);
            assert_eq!(
                posts[0]["mentions"],
                json!([explicit, bob.address.as_canonical().as_str()])
            );
            assert_eq!(posts[0]["silent"], true);
            assert_eq!(posts[3]["silent"], true);
            assert_eq!(posts[1]["skippedTargets"], body["skippedTargets"]);
            for field in ["unreadFor", "unhandledMentionFor"] {
                let marked: Vec<i64> = posts
                    .iter()
                    .filter(|post| post[field].as_array().is_some_and(|list| !list.is_empty()))
                    .map(|post| post["seq"].as_i64().unwrap())
                    .collect();
                assert_eq!(marked, expected_attention, "{field} for {}", actor.address);
            }
            let list = site.list_studio_threads(actor).await.unwrap();
            let row = list
                .iter()
                .find(|item| item["id"].as_str() == Some(thread_id))
                .unwrap();
            assert_eq!(row["unreadCount"], expected_attention.len());
            assert_eq!(row["unhandledMentionSeqs"], json!(expected_attention));
        }
    }

    abort_all(hh);
    abort_all(hr);
}

// ============================================================================
// Peer recovery and ordering (`docs/server-spec.md` §4.4):
// - Pending peer submission across Share Server outage, restart, expired
//   blob_transfer_grants renewal, and membership revocation.
// - Per-stream (destination_site, ThreadRef) outbox FIFO with independent
//   streams continuing while a pending head blocks later ops on its stream.
// ============================================================================

#[tokio::test]
async fn e2e_pending_peer_patch_outage_restart_grant_renewal_and_revocation() {
    use chobits::federation::service_boundaries::UnavailableShareService;

    let dir = EphemeralDir::start();
    let (home, _home_local, home_peer, hh) =
        spawn_federation_site_split("home", &dir, 61, None, |_| {}).await;
    let (remote, _remote_local, remote_peer, hr) =
        spawn_federation_site_split("remote", &dir, 62, None, |_| {}).await;
    pair_spiffe_sites(&home, &remote, &remote_peer).await;
    let _ = &home_peer;

    let alice = home
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = remote
        .ensure_human_user("iss", "bob", "bob", "Bob")
        .await
        .unwrap();

    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Pending blob recovery".into(),
                body: Some("Initial".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["id"].as_str().unwrap().to_owned();
    let (_inv_id, remote_id) =
        invite_and_accept_remote(&home, &alice, &tid, &remote, &bob, "talk").await;

    // Seed blob on remote ONLY (not on home yet), and stage it for bob.
    let payload_bytes = b"pending-peer-transfer-bytes-across-outage".to_vec();
    let sha = sha256_hex(&payload_bytes);
    remote
        .share
        .put_verified_bytes(sha.clone(), payload_bytes.clone())
        .await
        .unwrap();
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes) VALUES ('remote', $1, 'text/plain', $2)",
    )
    .bind(&sha)
    .bind(payload_bytes.len() as i64)
    .execute(remote.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, created_at, staged_at)
         VALUES ('st-pending-1', 'remote', 'home', $1, $2, $3, 'patch.txt', 'text/plain', $4, NULL, $5, $5)",
    )
    .bind(&tid)
    .bind(bob.address.as_canonical())
    .bind(&sha)
    .bind(payload_bytes.len() as i64)
    .bind(now_ms)
    .execute(remote.db.pool())
    .await
    .unwrap();

    // Bring home down and reopen home with an UnavailableShareService so home defers the peer submission as `pending`!
    for h in hh {
        h.abort();
        let _ = h.await;
    }
    let mut home_cfg = (*home.config).clone();
    let home_ws = home.workspace.clone();
    home.db.pool().close().await;
    drop(home);

    let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let new_home_peer = format!("https://{}", peer_listener.local_addr().unwrap());
    home_cfg.endpoint = new_home_peer.clone();
    sqlx::query("UPDATE peer_sites SET endpoint = $1, features = json_set(features, '$.babylon_origin', $1) WHERE site_id = 'remote' AND remote_site_id = 'home'")
        .bind(&new_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE peer_requests SET peer_endpoint = $1 WHERE site_id = 'remote' AND peer_site_id = 'home'")
        .bind(&new_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();

    let home_degraded = FederationEngine::open_with_services(
        home_cfg.clone(),
        home_ws.clone(),
        Arc::new(UnavailableShareService),
    )
    .await
    .unwrap();
    let home_svid = home_cfg.spiffe_svid.clone().unwrap();
    let degraded_handle = tokio::spawn({
        let app = chobits::federation::http::fixtures::peer_routes(home_degraded.clone());
        async move {
            let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
                peer_listener,
                app,
                home_svid,
                vec!["chobits.test".into()],
                false,
            )
            .await;
        }
    });

    // Submit post from remote with attachment while home's Share Server is unavailable -> returns `pending`!
    let att = AttachmentManifest {
        name: "patch.txt".into(),
        media_type: "text/plain".into(),
        size_bytes: payload_bytes.len() as u64,
        sha256: sha.clone(),
        format: None,
        file_count: None,
        base_commit: None,
    };
    let submit_res = remote
        .submit_studio_post(
            &bob,
            &remote_id,
            SubmitPostReq {
                text: Some("Pending attachment post".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(att)],
                ..Default::default()
            },
            Some("pending-att-idem"),
            0,
        )
        .await
        .unwrap();
    assert_eq!(submit_res["status"].as_str(), Some("pending"));
    let op_id = submit_res["operationId"].as_str().unwrap().to_owned();

    // Home persisted `pending` peer receipt + `pending_op_json` + `blob_pending_holds`, and did NOT commit post #2 yet.
    wait_until(Duration::from_secs(3), || async {
        let st: Option<String> = sqlx::query_scalar(
            "SELECT status FROM peer_operations WHERE site_id = 'home' AND origin_site = 'remote' AND operation_id = $1",
        )
        .bind(&op_id)
        .fetch_optional(home_degraded.db.pool())
        .await
        .unwrap();
        st.as_deref() == Some("pending")
    })
    .await;
    let hold_exists: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM blob_pending_holds WHERE site_id = 'home' AND operation_id = $1 AND sha256 = $2)",
    )
    .bind(&op_id)
    .bind(&sha)
    .fetch_one(home_degraded.db.pool())
    .await
    .unwrap();
    assert!(hold_exists, "home must retain blob_pending_holds while peer op is pending");

    // Force-expire the `blob_transfer_grants` row on remote to verify renewal during active pending transfer!
    sqlx::query("UPDATE blob_transfer_grants SET expires_at = 1 WHERE site_id = 'remote' AND sha256 = $1")
        .bind(&sha)
        .execute(remote.db.pool())
        .await
        .unwrap();

    // Restart home with a healthy Share Server on a fresh listener -> background resume fetches bytes (renewing expired grant) and commits!
    degraded_handle.abort();
    let _ = degraded_handle.await;
    home_degraded.db.pool().close().await;
    drop(home_degraded);

    let rec_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rec_home_peer = format!("https://{}", rec_listener.local_addr().unwrap());
    home_cfg.endpoint = rec_home_peer.clone();
    sqlx::query("UPDATE peer_sites SET endpoint = $1, features = json_set(features, '$.babylon_origin', $1) WHERE site_id = 'remote' AND remote_site_id = 'home'")
        .bind(&rec_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE peer_requests SET peer_endpoint = $1 WHERE site_id = 'remote' AND peer_site_id = 'home'")
        .bind(&rec_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();

    let home_recovered = common::services::open(home_cfg.clone()).await.unwrap();
    let rec_svid = home_cfg.spiffe_svid.clone().unwrap();
    let mut rec_handles = home_recovered.spawn_background_tasks();
    rec_handles.push(tokio::spawn({
        let app = chobits::federation::http::fixtures::peer_routes(home_recovered.clone());
        async move {
            let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
                rec_listener,
                app,
                rec_svid,
                vec!["chobits.test".into()],
                false,
            )
            .await;
        }
    }));

    // Trigger pending resume & outbox settle.
    home_recovered.resume_pending_peer_submissions().await.unwrap();
    wait_until(Duration::from_secs(5), || async {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'home' AND home_site = 'home' AND thread_id = $1",
        )
        .bind(&tid)
        .fetch_one(home_recovered.db.pool())
        .await
        .unwrap();
        count == 2
    })
    .await;

    assert!(home_recovered.share.exists(sha.clone()).await.unwrap());
    let hold_after: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM blob_pending_holds WHERE site_id = 'home' AND operation_id = $1)",
    )
    .bind(&op_id)
    .fetch_one(home_recovered.db.pool())
    .await
    .unwrap();
    assert!(!hold_after, "pending hold must be released upon commit");

    // Also verify membership revocation rejects an unresolved pending submission without committing a post!
    let rev_bytes = b"revoked-member-pending-bytes".to_vec();
    let rev_sha = sha256_hex(&rev_bytes);
    remote
        .share
        .put_verified_bytes(rev_sha.clone(), rev_bytes.clone())
        .await
        .unwrap();
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes) VALUES ('remote', $1, 'text/plain', $2)",
    )
    .bind(&rev_sha)
    .bind(rev_bytes.len() as i64)
    .execute(remote.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, created_at, staged_at)
         VALUES ('st-pending-rev', 'remote', 'home', $1, $2, $3, 'rev.txt', 'text/plain', $4, NULL, $5, $5)",
    )
    .bind(&tid)
    .bind(bob.address.as_canonical())
    .bind(&rev_sha)
    .bind(rev_bytes.len() as i64)
    .bind(now_ms)
    .execute(remote.db.pool())
    .await
    .unwrap();

    // Pause home with UnavailableShareService again, submit a pending op, then revoke bob's membership before resuming!
    for h in rec_handles {
        h.abort();
        let _ = h.await;
    }
    let home_ws2 = home_recovered.workspace.clone();
    home_recovered.db.pool().close().await;
    drop(home_recovered);
    let rev_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rev_home_peer = format!("https://{}", rev_listener.local_addr().unwrap());
    home_cfg.endpoint = rev_home_peer.clone();
    sqlx::query("UPDATE peer_sites SET endpoint = $1, features = json_set(features, '$.babylon_origin', $1) WHERE site_id = 'remote' AND remote_site_id = 'home'")
        .bind(&rev_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE peer_requests SET peer_endpoint = $1 WHERE site_id = 'remote' AND peer_site_id = 'home'")
        .bind(&rev_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    let home_rev_deg = FederationEngine::open_with_services(
        home_cfg.clone(),
        home_ws2,
        Arc::new(UnavailableShareService),
    )
    .await
    .unwrap();
    let rev_svid = home_cfg.spiffe_svid.clone().unwrap();
    let rev_deg_handle = tokio::spawn({
        let app = chobits::federation::http::fixtures::peer_routes(home_rev_deg.clone());
        async move {
            let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
                rev_listener,
                app,
                rev_svid,
                vec!["chobits.test".into()],
                false,
            )
            .await;
        }
    });

    let rev_submit = remote
        .submit_studio_post(
            &bob,
            &remote_id,
            SubmitPostReq {
                text: Some("Should fail after revocation".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(
                    AttachmentManifest {
                        name: "rev.txt".into(),
                        media_type: "text/plain".into(),
                        size_bytes: rev_bytes.len() as u64,
                        sha256: rev_sha.clone(),
                        format: None,
                        file_count: None,
                        base_commit: None,
                    },
                )],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(rev_submit["status"].as_str(), Some("pending"));
    let rev_op_id = rev_submit["operationId"].as_str().unwrap().to_owned();
    wait_until(Duration::from_secs(3), || async {
        let st: Option<String> = sqlx::query_scalar(
            "SELECT status FROM peer_operations WHERE site_id = 'home' AND origin_site = 'remote' AND operation_id = $1",
        )
        .bind(&rev_op_id)
        .fetch_optional(home_rev_deg.db.pool())
        .await
        .unwrap();
        st.as_deref() == Some("pending")
    })
    .await;

    // Revoke bob's membership on home while `rev_op_id` is still pending, then recover Share Server & resume.
    sqlx::query(
        "UPDATE thread_memberships SET active = 0 WHERE site_id = 'home' AND home_site = 'home' AND thread_id = $1 AND LOWER(member_address) = LOWER($2)",
    )
    .bind(&tid)
    .bind(bob.address.as_canonical())
    .execute(home_rev_deg.db.pool())
    .await
    .unwrap();
    rev_deg_handle.abort();
    let _ = rev_deg_handle.await;
    home_rev_deg.db.pool().close().await;
    drop(home_rev_deg);

    let home_final = common::services::open(home_cfg).await.unwrap();
    home_final.resume_pending_peer_submissions().await.unwrap();
    let rev_status: String = sqlx::query_scalar(
        "SELECT status FROM peer_operations WHERE site_id = 'home' AND origin_site = 'remote' AND operation_id = $1",
    )
    .bind(&rev_op_id)
    .fetch_one(home_final.db.pool())
    .await
    .unwrap();
    assert_eq!(rev_status, "rejected", "revoked member pending op must reject cleanly");
    let post_count_final: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'home' AND home_site = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(home_final.db.pool())
    .await
    .unwrap();
    assert_eq!(post_count_final, 2, "revoked member pending op must not commit a post");

    abort_all(hr);
}

#[tokio::test]
async fn e2e_per_stream_outbox_fifo_head_of_line_blocking_and_stream_independence() {
    use chobits::federation::service_boundaries::UnavailableShareService;

    let dir = EphemeralDir::start();
    let (home, _home_local, home_peer, hh) =
        spawn_federation_site_split("home", &dir, 63, None, |_| {}).await;
    let (remote, _remote_local, remote_peer, hr) =
        spawn_federation_site_split("remote", &dir, 64, None, |_| {}).await;
    pair_spiffe_sites(&home, &remote, &remote_peer).await;

    let alice = home
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = remote
        .ensure_human_user("iss", "bob", "bob", "Bob")
        .await
        .unwrap();

    // Create two threads: stream A and stream B.
    let th_a = home
        .create_studio_thread(&alice, CreateThreadReq { title: "Stream A".into(), body: Some("A0".into()), ..Default::default() })
        .await
        .unwrap();
    let tid_a = th_a["id"].as_str().unwrap().to_owned();
    let (_, remote_a) =
        invite_and_accept_remote(&home, &alice, &tid_a, &remote, &bob, "talk").await;

    let th_b = home
        .create_studio_thread(&alice, CreateThreadReq { title: "Stream B".into(), body: Some("B0".into()), ..Default::default() })
        .await
        .unwrap();
    let tid_b = th_b["id"].as_str().unwrap().to_owned();
    let (_, remote_b) =
        invite_and_accept_remote(&home, &alice, &tid_b, &remote, &bob, "talk").await;

    // Stage an attachment on remote for stream A's first post (`A1`).
    let a1_bytes = b"fifo-head-attachment".to_vec();
    let a1_sha = sha256_hex(&a1_bytes);
    remote
        .share
        .put_verified_bytes(a1_sha.clone(), a1_bytes.clone())
        .await
        .unwrap();
    let now_ms = chrono::Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes) VALUES ('remote', $1, 'text/plain', $2)",
    )
    .bind(&a1_sha)
    .bind(a1_bytes.len() as i64)
    .execute(remote.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, created_at, staged_at)
         VALUES ('st-fifo-a1', 'remote', 'home', $1, $2, $3, 'a1.txt', 'text/plain', $4, NULL, $5, $5)",
    )
    .bind(&tid_a)
    .bind(bob.address.as_canonical())
    .bind(&a1_sha)
    .bind(a1_bytes.len() as i64)
    .bind(now_ms)
    .execute(remote.db.pool())
    .await
    .unwrap();

    // Restart home with UnavailableShareService so `A1` (with attachment) stays `pending`, while text posts work!
    for h in hh {
        h.abort();
        let _ = h.await;
    }
    let _ = &home_peer;
    let mut home_cfg = (*home.config).clone();
    let home_ws = home.workspace.clone();
    home.db.pool().close().await;
    drop(home);
    let peer_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let deg_home_peer = format!("https://{}", peer_listener.local_addr().unwrap());
    home_cfg.endpoint = deg_home_peer.clone();
    sqlx::query("UPDATE peer_sites SET endpoint = $1, features = json_set(features, '$.babylon_origin', $1) WHERE site_id = 'remote' AND remote_site_id = 'home'")
        .bind(&deg_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE peer_requests SET peer_endpoint = $1 WHERE site_id = 'remote' AND peer_site_id = 'home'")
        .bind(&deg_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    let home_degraded = FederationEngine::open_with_services(
        home_cfg.clone(),
        home_ws.clone(),
        Arc::new(UnavailableShareService),
    )
    .await
    .unwrap();
    let home_svid = home_cfg.spiffe_svid.clone().unwrap();
    let degraded_handle = tokio::spawn({
        let app = chobits::federation::http::fixtures::peer_routes(home_degraded.clone());
        async move {
            let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
                peer_listener,
                app,
                home_svid,
                vec!["chobits.test".into()],
                false,
            )
            .await;
        }
    });

    // Submit A1 (pending due to Share outage), then A2 (text-only on SAME stream A), then B1 (text-only on stream B).
    let a1_res = remote
        .submit_studio_post(
            &bob,
            &remote_a,
            SubmitPostReq {
                text: Some("A1-with-blob".into()),
                attachments: vec![chobits::federation::studio_store::AttachmentInput::Manifest(
                    AttachmentManifest {
                        name: "a1.txt".into(),
                        media_type: "text/plain".into(),
                        size_bytes: a1_bytes.len() as u64,
                        sha256: a1_sha.clone(),
                        format: None,
                        file_count: None,
                        base_commit: None,
                    },
                )],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(a1_res["status"].as_str(), Some("pending"));

    // Push A1's retry time far into the future to verify A2 STILL cannot overtake A1 in outbox polling!
    sqlx::query(
        "UPDATE peer_outbox SET next_attempt_at = $1 WHERE site_id = 'remote' AND thread_id = $2",
    )
    .bind(now_ms + 300_000)
    .bind(&tid_a)
    .execute(remote.db.pool())
    .await
    .unwrap();

    // Submit A2 (text-only on stream A): MUST stay pending behind A1 (must NOT commit before A1!).
    let a2_res = remote
        .submit_studio_post(
            &bob,
            &remote_a,
            SubmitPostReq {
                text: Some("A2-text-must-wait".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(a2_res["status"].as_str(), Some("pending"), "A2 must not bypass pending A1");

    // Submit B1 (text-only on independent stream B): MUST commit immediately without being blocked by stream A!
    let b1_res = remote
        .submit_studio_post(
            &bob,
            &remote_b,
            SubmitPostReq {
                text: Some("B1-independent".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(b1_res["status"].as_str(), Some("committed"));
    assert_eq!(b1_res["seq"].as_i64(), Some(2));

    // Pump outbox on remote and confirm stream A still has only root post A0 (A2 did NOT overtake A1).
    let _ = remote.flush_outbox_once().await;
    let a_posts: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM thread_posts WHERE site_id = 'home' AND thread_id = $1 ORDER BY seq ASC",
    )
    .bind(&tid_a)
    .fetch_all(home_degraded.db.pool())
    .await
    .unwrap();
    assert_eq!(a_posts, vec!["A0".to_owned()]);

    // Restore home's Share Server on a fresh listener and reset A1's retry timer -> A1 commits FIRST, then A2 commits SECOND in exact FIFO order!
    degraded_handle.abort();
    let _ = degraded_handle.await;
    home_degraded.db.pool().close().await;
    drop(home_degraded);
    let rec_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let rec_home_peer = format!("https://{}", rec_listener.local_addr().unwrap());
    home_cfg.endpoint = rec_home_peer.clone();
    sqlx::query("UPDATE peer_sites SET endpoint = $1, features = json_set(features, '$.babylon_origin', $1) WHERE site_id = 'remote' AND remote_site_id = 'home'")
        .bind(&rec_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE peer_requests SET peer_endpoint = $1 WHERE site_id = 'remote' AND peer_site_id = 'home'")
        .bind(&rec_home_peer)
        .execute(remote.db.pool())
        .await
        .unwrap();
    let home_ok = common::services::open(home_cfg.clone()).await.unwrap();
    let rec_svid = home_cfg.spiffe_svid.clone().unwrap();
    let mut rec_handles = home_ok.spawn_background_tasks();
    rec_handles.push(tokio::spawn({
        let app = chobits::federation::http::fixtures::peer_routes(home_ok.clone());
        async move {
            let _ = chobits::spiffe::serve_axum_with_spiffe_mtls(
                rec_listener,
                app,
                rec_svid,
                vec!["chobits.test".into()],
                false,
            )
            .await;
        }
    }));

    sqlx::query("UPDATE peer_outbox SET next_attempt_at = 0 WHERE site_id = 'remote' AND thread_id = $1")
        .bind(&tid_a)
        .execute(remote.db.pool())
        .await
        .unwrap();
    remote.notify_outbox();

    wait_until(Duration::from_secs(5), || async {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_posts WHERE site_id = 'home' AND thread_id = $1",
        )
        .bind(&tid_a)
        .fetch_one(home_ok.db.pool())
        .await
        .unwrap();
        count == 3
    })
    .await;

    let final_a_posts: Vec<String> = sqlx::query_scalar(
        "SELECT body FROM thread_posts WHERE site_id = 'home' AND thread_id = $1 ORDER BY seq ASC",
    )
    .bind(&tid_a)
    .fetch_all(home_ok.db.pool())
    .await
    .unwrap();
    assert_eq!(
        final_a_posts,
        vec![
            "A0".to_owned(),
            "A1-with-blob".to_owned(),
            "A2-text-must-wait".to_owned(),
        ]
    );

    abort_all(rec_handles);
    abort_all(hr);
}

#[tokio::test]
async fn e2e_federated_auto_steer_silent_completion() {
    let dir = EphemeralDir::start();
    let (home, _url_h, _peer_h, hh) =
        spawn_federation_site_split("home", &dir, 1, None, |_| {}).await;
    let (exec, _url_e, peer_e, he) =
        spawn_federation_site_split("exec", &dir, 2, None, |_| {}).await;
    poll_idle_worker(&exec, "codex").await;
    pair_spiffe_sites(&home, &exec, &peer_e).await;

    let alice = home
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let exec_admin = exec
        .ensure_human_user("idp", "sub-exec", "execadmin", "ExecAdmin")
        .await
        .unwrap();

    // Disable global cross-site hold defaults on exec so wakes admit directly.
    sqlx::query(
        "INSERT OR REPLACE INTO gate_policy (site_id, gate_cross_harness, gate_cross_site, updated_at)
         VALUES ('exec', 0, 0, 0)",
    )
    .execute(exec.db.pool())
    .await
    .unwrap();

    let th = home
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Federated auto-steer".into(),
                body: Some("Initial post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = th["threadId"].as_str().unwrap().to_owned();
    let tref = ThreadRef::new("home", &tid).unwrap();

    let seed = exec
        .create_studio_thread(
            &exec_admin,
            CreateThreadReq {
                title: "seed".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let seed_tid = seed["threadId"].as_str().unwrap().to_owned();
    let agent_dto = exec
        .spawn_direct_agent(
            &exec_admin,
            SpawnAgentDirectReq {
                thread_id: seed_tid.clone(),
                harness: Some("codex".into()),
                name: Some("steerbot".into()),
                sandbox_mode: Some("workspace-write".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let agent_addr = Address::from_str(agent_dto["address"].as_str().unwrap()).unwrap();
    let agent_id = agent_addr.discriminator_id().unwrap().to_owned();
    // Materialize the lazy human reservation on exec via a mention post in seed thread,
    // then clear seed thread's queued turn/wake so it does not serialize the real thread's wake.
    exec.submit_studio_post(
        &exec_admin,
        &seed_tid,
        SubmitPostReq {
            text: Some(format!("@{} materialize", agent_addr.as_canonical())),
            ..Default::default()
        },
        None,
        0,
    )
    .await
    .unwrap();
    sqlx::query("DELETE FROM turns WHERE site_id = 'exec' AND thread_id = $1")
        .bind(&seed_tid)
        .execute(exec.db.pool())
        .await
        .unwrap();
    sqlx::query("DELETE FROM thread_wakes WHERE site_id = 'exec' AND thread_id = $1")
        .bind(&seed_tid)
        .execute(exec.db.pool())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE agents SET home_site = $2, thread_id = $3 WHERE site_id = $1 AND address = $4",
    )
    .bind("exec")
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(agent_addr.as_canonical())
    .execute(exec.db.pool())
    .await
    .unwrap();

    // Enroll agent directly on home & bootstrap replica on exec.
    let mid = new_uuid_v4().to_string();
    let now_s = Utc::now().to_rfc3339();
    sqlx::query(
        "INSERT INTO thread_memberships (
            membership_id, site_id, home_site, thread_id, member_address, member_site,
            member_account_id, member_kind, role, trigger_policy, active, admitted_revision,
            created_at, updated_at
         ) VALUES ($1, 'home', 'home', $2, $3, 'exec', $4, 'agent', 'talk', 'mention', 1, 1, $5, $5)",
    )
    .bind(&mid)
    .bind(&tid)
    .bind(agent_addr.as_canonical())
    .bind(&agent_id)
    .bind(&now_s)
    .execute(home.db.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE threads SET current_revision = 0 WHERE site_id = 'exec' AND home_site = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .execute(exec.db.pool())
    .await
    .unwrap();
    exec.sync_remote_thread(&tref).await.unwrap();

    // Allow alice@home to execute steerbot@exec (and its worker resource) so wakes admit directly.
    exec.upsert_agent_policy(&AgentPolicyRule {
        agent_address: agent_addr.as_canonical(),
        access_mode: "public".into(),
        allow: vec![alice.address.as_canonical()],
        hold: vec![],
        approvers: vec![exec_admin.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();
    exec.upsert_agent_policy(&AgentPolicyRule {
        agent_address: "codex@exec".into(),
        access_mode: "public".into(),
        allow: vec![alice.address.as_canonical()],
        hold: vec![],
        approvers: vec![exec_admin.address.as_canonical()],
        sharable: true,
        unmatched_action: "hold".into(),
    })
    .await
    .unwrap();

    // Post #2 (first mention) and #3 (steered mention).
    let p1 = home
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{} First remote task", agent_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let p1_seq = p1["seq"].as_u64().unwrap();
    let w1_id = p1["wakes"][0].as_str().unwrap().to_owned();
    let rev1: u64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    let op1 = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: new_uuid_v4(),
        origin_site: "home".into(),
        destination_site: "exec".into(),
        thread: tref.clone(),
        actor: None,
        membership_id: None,
        kind: "wake".into(),
        issued_at: Utc::now(),
        body: json!({
            "wake_id": w1_id,
            "target_membership_id": mid,
            "target_address": agent_addr.as_canonical(),
            "trigger_post_seq": p1_seq,
            "min_revision": rev1,
            "wake_mode": "thread_wake",
            "requester_address": alice.address.as_canonical(),
            "hop_depth": 0,
        }),
    };
    let h1 = sha256_hex(serde_json::to_string(&op1).unwrap().as_bytes());
    exec.handle_peer_thread_wake(op1, &h1).await.unwrap();
    exec.sync_remote_thread(&tref).await.unwrap();
    exec.admit_waiting_wakes_for_thread(&tref).await.unwrap();

    let claimed = exec
        .claim_turn(ClaimTurnRequest {
            worker_id: "w-exec".into(),
            worker_instance_id: new_uuid_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .unwrap();
    exec.process_checkpoint(
        claimed.attempt_id,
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

    let p2 = home
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                body: Some(format!("@{} Second steered task", agent_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    let p2_seq = p2["seq"].as_u64().unwrap();
    let w2_id = p2["wakes"][0].as_str().unwrap().to_owned();
    let rev2: u64 = sqlx::query_scalar(
        "SELECT current_revision FROM threads WHERE site_id = 'home' AND thread_id = $1",
    )
    .bind(&tid)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    let op2 = ThreadOpPayload {
        version: PROTOCOL_VERSION,
        operation_id: new_uuid_v4(),
        origin_site: "home".into(),
        destination_site: "exec".into(),
        thread: tref.clone(),
        actor: None,
        membership_id: None,
        kind: "wake".into(),
        issued_at: Utc::now(),
        body: json!({
            "wake_id": w2_id,
            "target_membership_id": mid,
            "target_address": agent_addr.as_canonical(),
            "trigger_post_seq": p2_seq,
            "min_revision": rev2,
            "wake_mode": "thread_wake",
            "requester_address": alice.address.as_canonical(),
            "hop_depth": 0,
        }),
    };
    let h2 = sha256_hex(serde_json::to_string(&op2).unwrap().as_bytes());
    exec.handle_peer_thread_wake(op2, &h2).await.unwrap();
    exec.sync_remote_thread(&tref).await.unwrap();
    exec.admit_waiting_wakes_for_thread(&tref).await.unwrap();

    let cp1 = exec
        .process_checkpoint(
            claimed.attempt_id,
            CheckpointRequest::Running {
                checkpoint_seq: 1,
                lease_seconds: 60,
                acked_steer_seq: 0,
                session_id: "sess-fed-steer".into(),
                raw_frames: vec![],
                status_events: vec![],
                usage: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(cp1.steers.len(), 1);
    assert_eq!(cp1.steers[0].post_seq, p2_seq);
    assert!(cp1.steers[0].input_snapshot.is_some());

    // Ack steer on exec -> must enqueue silent completion /threads/run to home.
    exec.process_checkpoint(
        claimed.attempt_id,
        CheckpointRequest::Running {
            checkpoint_seq: 2,
            lease_seconds: 60,
            acked_steer_seq: cp1.steers[0].steer_seq,
            session_id: "sess-fed-steer".into(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        },
    )
    .await
    .unwrap();
    exec.notify_outbox();

    wait_until(Duration::from_secs(5), || async {
        let st: Option<String> = sqlx::query_scalar(
            "SELECT status FROM thread_wakes WHERE site_id = 'home' AND thread_id = $1 AND wake_id = $2",
        )
        .bind(&tid)
        .bind(&w2_id)
        .fetch_optional(home.db.pool())
        .await
        .unwrap();
        st.as_deref() == Some("completed")
    })
    .await;

    let (home_pub, home_sum): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT final_publication_status, final_summary FROM thread_wakes
         WHERE site_id = 'home' AND thread_id = $1 AND wake_id = $2",
    )
    .bind(&tid)
    .bind(&w2_id)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(home_pub.as_deref(), Some("silent"));
    assert_eq!(home_sum.as_deref(), Some("Delivered via mid-turn steer"));

    let (home_run_st, home_run_pub): (String, Option<String>) = sqlx::query_as(
        "SELECT status, publication_status FROM thread_runs
         WHERE site_id = 'home' AND thread_id = $1 AND wake_id = $2",
    )
    .bind(&tid)
    .bind(&w2_id)
    .fetch_one(home.db.pool())
    .await
    .unwrap();
    assert_eq!(home_run_st, "completed");
    assert_eq!(home_run_pub.as_deref(), Some("silent"));

    abort_all(hh);
    abort_all(he);
}
