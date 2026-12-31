//! Clean-cut Chobits v3 E2E tests for Worker Account Pool, Ephemeral Web CLI-Login,
//! First-Class Teams, 4-Tier Local Policies, Auto-Balance, Execution Gate borrow holds
//! (`execution_holds`), and Federated `share_control`.

mod common;
use common::poll_idle_worker;
use chobits::federation::http::fixtures::routes;
use chobits::federation::studio_store::{CreateThreadReq, SubmitPostReq};
use chobits::federation::types::{
    Address, AgentPolicyRule, ClaimTurnRequest, ClaimedTurn, ResourceKind,
};
use chobits::federation::{FederationEngine, SiteConfig};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

const WORKER_TOKEN: &str = "test-worker-token-pool";

async fn spawn_test_site(
    site_id: &str,
    harnesses: &[&str],
) -> (tempfile::TempDir, FederationEngine, String) {
    let dir = tempfile::tempdir().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let endpoint = format!("http://{addr}");

    let cfg = SiteConfig::builder()
        .site_id(site_id)
        .endpoint(&endpoint)
        .database_url(format!(
            "sqlite://{}?mode=rwc",
            dir.path().join(format!("{site_id}.db")).display()
        ))
        .key_path(Some(dir.path().join(format!("{site_id}.key"))))
        .workspaces_dir(Some(dir.path().join("workspaces")))
        .worker_token(Some(WORKER_TOKEN.into()))
        .allow_loopback_peers(true)
        .build();
    let engine = common::services::open(cfg).await.unwrap();
    for harness in harnesses {
        poll_idle_worker(&engine, harness).await;
    }
    let app = routes(engine.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (dir, engine, endpoint)
}

async fn publish_codex_worker(engine: &FederationEngine) -> Address {
    let addr = Address::new("codex", engine.site_id()).unwrap();
    engine
        .publish_local_resource(
            &addr,
            ResourceKind::Service,
            "Codex Worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            true,
            false,
        )
        .await
        .unwrap();
    addr
}

async fn create_thread_id(
    http: &reqwest::Client,
    url: &str,
    sub: &str,
    title: &str,
) -> String {
    let th: Value = http
        .post(format!("{url}/api/v1/threads"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", sub)
        .json(&json!({
            "title": title,
            "body": "Initial setup post",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    th["id"].as_str().unwrap().to_owned()
}

async fn complete_web_login(
    http: &reqwest::Client,
    url: &str,
    sub: &str,
    worker_address: &str,
    label: &str,
    fingerprint: &str,
    remaining_pct: f64,
) -> (String, Value) {
    let start_resp = http
        .post(format!("{url}/api/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", sub)
        .json(&json!({
            "workerAddress": worker_address,
            "label": label,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::OK);
    let sess: Value = start_resp.json().await.unwrap();
    let login_id = sess["id"].as_str().unwrap().to_owned();
    let target_slot_id = sess["targetSlotId"].as_str().unwrap().to_owned();

    let poll_resp: Value = http
        .post(format!("{url}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 100,
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let cmds = poll_resp["commands"].as_array().unwrap();
    assert!(
        cmds.iter()
            .any(|c| c["kind"] == "start_login" && c["login_id"] == login_id),
        "expected start_login command in {cmds:?}"
    );

    let snap_resp: Value = http
        .post(format!(
            "{url}/worker/v1/accounts/login/{login_id}/snapshot"
        ))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "phase": "device_code",
            "auth_url": "https://auth.example/device",
            "device_code": "ABCD-1234",
            "awaiting_code": false,
            "exited": null
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(snap_resp["cancel_requested"], json!(false));

    let comp_resp: Value = http
        .post(format!(
            "{url}/worker/v1/accounts/login/{login_id}/complete"
        ))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "outcome": "completed",
            "target_slot_id": target_slot_id,
            "account_fingerprint": fingerprint,
            "suggested_label": label,
            "balance": {
                "slot_id": target_slot_id,
                "remaining_pct": remaining_pct,
                "reset_at": null,
                "health": "ready",
                "quota_hint": format!("5h: {remaining_pct:.0}%")
            },
            "error": null
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (login_id, comp_resp)
}

#[tokio::test]
async fn web_login_lifecycle_duplicate_guard_and_logout() {
    let (_dir, engine, url) = spawn_test_site("site-login", &["codex"]).await;
    let worker_addr = publish_codex_worker(&engine).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    // 1. Non-admin Alice starts append-only web login session -> worker polls -> snapshot -> submit -> complete.
    let start_resp: Value = http
        .post(format!("{url}/api/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "workerAddress": worker_addr.as_canonical(),
            "label": "alice-pro",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let login_id = start_resp["id"].as_str().unwrap().to_owned();
    let slot_id = start_resp["targetSlotId"].as_str().unwrap().to_owned();
    assert_eq!(start_resp["status"], "pending");
    assert_eq!(start_resp["authMethod"], "oauth");
    assert!(start_resp.get("screen").is_none());

    // Bob cannot view or send input to Alice's private login session (403).
    let bob_get = http
        .get(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_get.status(), StatusCode::FORBIDDEN);

    // Alice cannot start a second concurrent login session (cap = 1 per user -> 409).
    let second_start = http
        .post(format!("{url}/api/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "workerAddress": worker_addr.as_canonical() }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_start.status(), StatusCode::CONFLICT);

    // Worker polls start_login and posts snapshot.
    let poll1: Value = http
        .post(format!("{url}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 50
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll1["commands"][0]["kind"], "start_login");

    let _: Value = http
        .post(format!(
            "{url}/worker/v1/accounts/login/{login_id}/snapshot"
        ))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "phase": "oauth_code",
            "auth_url": "https://accounts.google.com/o/oauth2/v2/auth?client_id=test",
            "device_code": null,
            "awaiting_code": true,
            "exited": null
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // GET login session returns sanitized challenge only — never raw terminal screen.
    let sess_view: Value = http
        .get(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(sess_view.get("screen").is_none());
    assert_eq!(sess_view["challenge"]["phase"], "oauth_code");
    assert_eq!(
        sess_view["challenge"]["authUrl"],
        "https://accounts.google.com/o/oauth2/v2/auth?client_id=test"
    );
    assert_eq!(sess_view["challenge"]["awaitingCode"], json!(true));
    assert_eq!(sess_view["challenge"]["codeSubmitted"], json!(false));

    // Legacy raw terminal /input route is removed (404).
    let legacy_input = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}/input"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "key": "enter" }))
        .send()
        .await
        .unwrap();
    assert_eq!(legacy_input.status(), StatusCode::NOT_FOUND);

    // Malicious multi-line / command injection or non-localhost URLs are rejected (400).
    let bad_newline = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "code": "validcode\nrm -rf /" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_newline.status(), StatusCode::BAD_REQUEST);

    let bad_remote_url = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "code": "https://evil.example/auth/callback?code=123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_remote_url.status(), StatusCode::BAD_REQUEST);

    // Alice submits validated localhost OAuth callback URL once -> worker receives submit_login_code.
    let submit_resp = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "code": "http://localhost:1455/auth/callback?code=123" }))
        .send()
        .await
        .unwrap();
    assert_eq!(submit_resp.status(), StatusCode::OK);

    // Duplicate submission on the same session is rejected (409 Conflict).
    let dup_submit = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "code": "http://localhost:1455/auth/callback?code=456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_submit.status(), StatusCode::CONFLICT);

    let poll2: Value = http
        .post(format!("{url}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 50
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(poll2["commands"][0]["kind"], "submit_login_code");
    assert_eq!(
        poll2["commands"][0]["code"],
        "http://localhost:1455/auth/callback?code=123"
    );

    // Worker completes login.
    let fp = "a".repeat(64);
    let comp: Value = http
        .post(format!(
            "{url}/worker/v1/accounts/login/{login_id}/complete"
        ))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "outcome": "completed",
            "target_slot_id": slot_id,
            "account_fingerprint": fp,
            "suggested_label": "ignored-because-custom",
            "balance": {
                "slot_id": slot_id,
                "remaining_pct": 95.0,
                "reset_at": null,
                "health": "ready",
                "quota_hint": "5h: 95%"
            }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(comp["ok"], json!(true));
    assert_eq!(comp["committed_slot_id"], json!(slot_id));

    // Verify committed slot defaults: owner = alice, localPolicy = allow_borrow, externalPolicy = local_only.
    let accounts: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let list = accounts.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], json!(slot_id));
    assert_eq!(list[0]["ownerAddress"], json!(alice.address.as_canonical()));
    assert_eq!(list[0]["localPolicy"], "allow_borrow");
    assert_eq!(list[0]["externalPolicy"], "local_only");
    assert_eq!(list[0]["label"], "alice-pro");
    assert_eq!(list[0]["viewerAccess"], "allow");
    assert_eq!(list[0]["canManagePolicy"], json!(true));
    assert_eq!(list[0]["canLogout"], json!(true));

    // 2. Duplicate fingerprint guard: Alice cannot create a second active slot for the exact same upstream account.
    let (_dup_login_id, dup_comp) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        &worker_addr.as_canonical(),
        "alice-dup",
        &fp,
        100.0,
    )
    .await;
    assert_eq!(dup_comp["ok"], json!(false));
    assert_eq!(dup_comp["discard_slot_dir"], json!(true));
    assert!(dup_comp["committed_slot_id"].is_null());

    // 3. Bob cannot logout Alice's slot (403); Alice logs out -> worker receives logout_slot -> balance report won't resurrect logged_out.
    let bob_logout = http
        .post(format!("{url}/api/v1/studio/worker-accounts/{slot_id}/logout"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_logout.status(), StatusCode::FORBIDDEN);

    let alice_logout: Value = http
        .post(format!("{url}/api/v1/studio/worker-accounts/{slot_id}/logout"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(alice_logout["health"], "logged_out");

    let poll3: Value = http
        .post(format!("{url}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 50
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        poll3["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "logout_slot" && c["slot_id"] == slot_id)
    );

    let ack: Value = http
        .post(format!("{url}/worker/v1/accounts/logout/{slot_id}/ack"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({ "harness": "codex", "wiped": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ack["ok"], json!(true));

    // Balance report must NOT overwrite logged_out back to ready.
    let bal_upd: Value = http
        .post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_id, "remaining_pct": 100.0, "health": "ready" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bal_upd["updated"], json!(0));
}

async fn approve_borrow(
    engine: &FederationEngine,
    http: &reqwest::Client,
    url: &str,
    slot_id: &str,
) {
    // Alice approves via `/api/v1/gate/holds/{hold_id}/decision` with 1d lease, then Bob spawns!
    let _ = http
        .patch(format!("{url}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_borrow" }))
        .send()
        .await
        .unwrap();

    let borrow_resp: Value = http
        .post(format!(
            "{url}/api/v1/studio/worker-accounts/{slot_id}/borrow"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "reason": "Need codex for bugfix" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(borrow_resp["status"], "hold_created");
    let hold_id = borrow_resp["holdId"].as_str().unwrap().to_owned();

    // Confirm hold persisted in v3 `execution_holds` table (no legacy `fed_holds`).
    let db_hold_status: String =
        sqlx::query_scalar("SELECT status FROM execution_holds WHERE site_id = $1 AND id = $2")
            .bind(engine.site_id())
            .bind(&hold_id)
            .fetch_one(engine.db.pool())
            .await
            .unwrap();
    assert_eq!(db_hold_status, "pending");

    // Alice sees pending borrow hold in Studio bootstrap (`executionHolds`) and approves with 1d lease.
    let bootstrap: Value = http
        .get(format!("{url}/api/v1/studio/bootstrap"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hold = bootstrap["executionHolds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == hold_id)
        .expect("borrow hold visible to slot owner in bootstrap executionHolds");
    assert_eq!(hold["thread"]["thread_id"], "_slot_borrow");

    let approve_resp = http
        .post(format!("{url}/api/v1/gate/holds/{hold_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "action": "release",
            "wakeId": hold["wakeId"],
            "authorizedInputHash": hold["authorizedInputHash"],
            "permissionCeiling": hold["permissionCeiling"],
            "grantPolicy": "1d",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);
}

async fn add_member(engine: &FederationEngine, thread: &str, member: &Address, role: &str) {
    sqlx::query(
        "INSERT INTO thread_memberships
         (membership_id, site_id, home_site, thread_id, member_address, member_site,
          member_account_id, member_kind, role, created_at, updated_at)
         VALUES ($1, $2, $2, $3, $4, $2, $5, 'human', $6, datetime('now'), datetime('now'))",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(engine.site_id())
    .bind(thread)
    .bind(member.as_canonical())
    .bind(member.discriminator_id())
    .bind(role)
    .execute(engine.db.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn speaker_cannot_spawn_on_slotless_worker() {
    let (_dir, engine, url) = spawn_test_site("site-pol", &["codex"]).await;
    let worker_addr = publish_codex_worker(&engine).await;
    let _alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let _dave = engine
        .ensure_human_user("idp", "sub-dave", "dave", "Dave")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let thread_dave = create_thread_id(&http, &url, "sub-dave", "Dave slot thread").await;

    add_member(&engine, &thread_dave, &bob.address, "talk").await;
    let response = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({"threadId": thread_dave, "workerAddress": worker_addr.as_canonical()}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    assert!(
        response
            .text()
            .await
            .unwrap()
            .contains("authorized account slot")
    );
}

enum GrantLoss {
    Expire,
    RevokeAfterApproval,
}

#[tokio::test]
async fn speaker_slot_expiry_blocks_claim_and_future_mentions() {
    check_speaker_grant_loss(GrantLoss::Expire).await;
}

#[tokio::test]
async fn revoked_slot_overrides_released_execution_hold() {
    check_speaker_grant_loss(GrantLoss::RevokeAfterApproval).await;
}

async fn check_speaker_grant_loss(loss: GrantLoss) {
    let (_dir, engine, url) = spawn_test_site("site-pol", &["codex"]).await;
    let worker_addr = publish_codex_worker(&engine).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let dave = engine
        .ensure_human_user("idp", "sub-dave", "dave", "Dave")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let thread_dave = create_thread_id(&http, &url, "sub-dave", "Dave slot thread").await;

    let (_, comp) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        &worker_addr.as_canonical(),
        "alice-slot",
        &"b".repeat(64),
        100.0,
    )
    .await;
    let slot_id = comp["committed_slot_id"].as_str().unwrap().to_owned();

    approve_borrow(&engine, &http, &url, &slot_id).await;
    // The borrow grant cannot replace thread talk permission.
    add_member(&engine, &thread_dave, &bob.address, "read").await;
    let spawn = || {
        http.post(format!("{url}/api/v1/studio/agents"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-bob")
            .json(&json!({
                "threadId": thread_dave,
                "name": "bob-speaker",
                "workerAddress": worker_addr.as_canonical(),
                "accountSlotId": slot_id,
            }))
    };
    assert_eq!(
        spawn().send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    sqlx::query(
        "UPDATE thread_memberships SET role = 'talk' WHERE thread_id = $1 AND member_address = $2",
    )
    .bind(&thread_dave)
    .bind(bob.address.as_canonical())
    .execute(engine.db.pool())
    .await
    .unwrap();
    let agent: Value = spawn()
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();

    if matches!(loss, GrantLoss::RevokeAfterApproval) {
        engine
            .upsert_agent_policy(&AgentPolicyRule {
                agent_address: agent["address"].as_str().unwrap().to_owned(),
                access_mode: "mesh".into(),
                allow: vec![],
                hold: vec![dave.address.as_canonical()],
                approvers: vec![alice.address.as_canonical()],
                sharable: false,
                unmatched_action: "reject".into(),
            })
            .await
            .unwrap();
    }
    // Dave has no slot grant. His mention can use Bob's agent, even on first use.
    engine
        .submit_studio_post(
            &dave,
            &thread_dave,
            SubmitPostReq {
                body: Some(format!("@{} review", agent["address"].as_str().unwrap())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine.admit_all_waiting_wakes().await.unwrap();
    if matches!(loss, GrantLoss::RevokeAfterApproval) {
        let holds = engine
            .list_execution_holds(&alice, Some("pending"))
            .await
            .unwrap();
        assert_eq!(holds.len(), 1);
        let hold = &holds[0];
        assert_eq!(hold.resource_kind, "agent");
        let release = serde_json::from_value(json!({
            "action": "release", "wakeId": hold.wake_id,
            "authorizedInputHash": hold.authorized_input_hash,
            "permissionCeiling": hold.permission_ceiling
        }))
        .unwrap();
        engine
            .decide_execution_hold(&alice, hold.id, release)
            .await
            .unwrap();
        engine.admit_all_waiting_wakes().await.unwrap();
    }
    let turn_status = || async {
        sqlx::query_scalar::<_, String>("SELECT status FROM turns WHERE thread_id = $1")
            .bind(&thread_dave)
            .fetch_one(engine.db.pool())
            .await
            .unwrap()
    };
    assert_eq!(turn_status().await, "queued");

    if matches!(loss, GrantLoss::RevokeAfterApproval) {
        let shares = engine.list_resource_shares(&alice).await.unwrap();
        assert_eq!(shares.len(), 1);
        engine
            .revoke_resource_share(&alice, &shares[0].id)
            .await
            .unwrap();
    } else {
        sqlx::query(
            "UPDATE resource_shares SET expires_at = '2000-01-01T00:00:00Z' WHERE grantee_address = $1",
        )
        .bind(bob.address.as_canonical())
        .execute(engine.db.pool())
        .await
        .unwrap();
    }
    let claim = http
        .post(format!("{url}/worker/v1/claim"))
        .bearer_auth(WORKER_TOKEN)
        .json(&ClaimTurnRequest {
            worker_id: "chobits-codex".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 100,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(claim.status(), StatusCode::NO_CONTENT);
    assert_eq!(turn_status().await, "cancelled");

    let run_status: String =
        sqlx::query_scalar("SELECT status FROM thread_runs WHERE thread_id = $1")
            .bind(&thread_dave)
            .fetch_one(engine.db.pool())
            .await
            .unwrap();
    assert_eq!(run_status, "cancelled");

    let (turn, wake, run): (String, String, String) = sqlx::query_as(
        "SELECT t.outcome_summary, w.final_summary, r.summary FROM turns t
         JOIN thread_wakes w USING (site_id, home_site, thread_id, wake_id)
         JOIN thread_runs r USING (site_id, home_site, thread_id, wake_id)
         WHERE t.thread_id = $1",
    )
    .bind(&thread_dave)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert!(turn.contains("borrow"), "{turn}");
    assert_eq!(wake, turn);
    assert_eq!(run, turn);

    // Further mentions cannot enqueue work under a lost grant.
    engine
        .submit_studio_post(
            &dave,
            &thread_dave,
            SubmitPostReq {
                body: Some(format!("@{} retry", agent["address"].as_str().unwrap())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine.admit_all_waiting_wakes().await.unwrap();
    let rejected: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM thread_wakes WHERE thread_id = $1 AND status = 'rejected'",
    )
    .bind(&thread_dave)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(rejected, 2);
    assert_eq!(
        spawn().send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn four_tier_local_policies_teams_and_borrow_holds() {
    let (_dir, engine, url) = spawn_test_site("site-pol", &["codex"]).await;
    let worker_addr = publish_codex_worker(&engine).await;
    let _alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let carol = engine
        .ensure_human_user("idp", "sub-carol", "carol", "Carol")
        .await
        .unwrap();
    let _dave = engine
        .ensure_human_user("idp", "sub-dave", "dave", "Dave")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let thread_bob = create_thread_id(&http, &url, "sub-bob", "Bob slot thread").await;
    let thread_carol = create_thread_id(&http, &url, "sub-carol", "Carol slot thread").await;
    let thread_dave = create_thread_id(&http, &url, "sub-dave", "Dave slot thread").await;

    let (_, comp) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        &worker_addr.as_canonical(),
        "alice-slot",
        &"b".repeat(64),
        100.0,
    )
    .await;
    let slot_id = comp["committed_slot_id"].as_str().unwrap().to_owned();

    // Tier 1: owner_only -> Bob gets 403 on borrow (zero hold spam!) and 403 on spawn.
    let patch_owner: Value = http
        .patch(format!("{url}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "owner_only" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(patch_owner["localPolicy"], "owner_only");

    let bob_borrow_denied = http
        .post(format!("{url}/api/v1/studio/worker-accounts/{slot_id}/borrow"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "reason": "please" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_borrow_denied.status(), StatusCode::FORBIDDEN);

    let bob_spawn_denied = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({
            "threadId": thread_bob,
            "name": "bob-denied",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_spawn_denied.status(), StatusCode::FORBIDDEN);

    // Tier 2: allow_borrow -> Bob requests borrow hold recorded in `execution_holds`,
    approve_borrow(&engine, &http, &url, &slot_id).await;

    // Bob can also spawn in his own thread.
    let bob_spawn_ok = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({
            "threadId": thread_bob,
            "name": "bob-ok",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_spawn_ok.status(), StatusCode::OK);

    // Tier 3: allow_team -> Alice creates team with Carol -> Carol is allowed, Dave is rejected/held on borrow.
    let team: Value = http
        .post(format!("{url}/api/v1/studio/teams"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "Core Eng",
            "description": "Core engineers",
            "memberAddresses": [carol.address.as_canonical()],
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let team_id = team["id"].as_str().unwrap().to_owned();
    assert_eq!(team["members"].as_array().unwrap().len(), 2);

    let _ = http
        .patch(format!("{url}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_team", "teamIds": [team_id] }))
        .send()
        .await
        .unwrap();

    // Check viewerAccess via `/api/v1/studio/worker-accounts` for Carol vs Dave.
    let carol_accounts: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-carol")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(carol_accounts[0]["viewerAccess"], "allow");

    let dave_accounts: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dave_accounts[0]["viewerAccess"], "borrowable");

    let carol_spawn = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-carol")
        .json(&json!({
            "threadId": thread_carol,
            "name": "carol-team",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(carol_spawn.status(), StatusCode::OK);

    let dave_spawn_held = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "threadId": thread_dave,
            "name": "dave-non-team",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_spawn_held.status(), StatusCode::FORBIDDEN);

    // Tier 4: allow_global -> Dave spawns immediately!
    let _ = http
        .patch(format!("{url}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_global" }))
        .send()
        .await
        .unwrap();

    let dave_spawn_ok = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "threadId": thread_dave,
            "name": "dave-global",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_spawn_ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn unauthorized_slot_stays_out_of_rotation_until_relogin() {
    let (_dir, engine, url) = spawn_test_site("site-auth", &["codex"]).await;
    let worker = publish_codex_worker(&engine).await.as_canonical();
    engine.ensure_human_user("idp", "sub-alice", "alice", "Alice").await.unwrap();
    let http = reqwest::Client::new();
    let thread = create_thread_id(&http, &url, "sub-alice", "Authentication").await;
    let fingerprint = "a".repeat(64);
    let (_, login) = complete_web_login(&http, &url, "sub-alice", &worker,
        "expired", &fingerprint, 95.0).await;
    let slot = login["committed_slot_id"].as_str().unwrap();
    let post = |path: &str| http.post(format!("{url}/api/v1/studio/{path}"))
        .header("x-auth-issuer", "idp").header("x-auth-subject", "sub-alice");
    let spawn = |id: Option<&str>| post("agents").json(&json!({
        "threadId": thread, "workerAddress": worker, "name": "auth-test", "accountSlotId": id
    }));

    for (health, pct, time, changed) in [
        ("auth_expired", None, "2026-12-31T00:00:01Z", 1),
        ("unavailable", None, "2026-12-31T00:00:02Z", 0),
        ("ready", Some(100.0), "2026-12-31T00:00:03Z", 0),
    ] {
        let result: Value = http.post(format!("{url}/worker/v1/accounts/balance"))
            .bearer_auth(WORKER_TOKEN)
            .json(&json!({"harness":"codex","reports":[{
                "slot_id":slot,"health":health,"remaining_pct":pct,"probe_started_at":time
            }]})).send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
        assert_eq!(result["updated"], changed);
    }
    for id in [None, Some(slot)] {
        assert_eq!(spawn(id).send().await.unwrap().status(), StatusCode::CONFLICT);
    }
    let session: Value = post("worker-accounts/login-sessions")
        .json(&json!({"workerAddress":worker,"reloginSlotId":slot}))
        .send().await.unwrap().error_for_status().unwrap().json().await.unwrap();
    assert_eq!(session["targetSlotId"], slot);
    let login_id = session["id"].as_str().unwrap();
    http.post(format!("{url}/worker/v1/accounts/login/{login_id}/complete"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({"outcome":"completed","target_slot_id":slot,
            "account_fingerprint":fingerprint,
            "balance":{"slot_id":slot,"health":"ready","remaining_pct":55.0}
        })).send().await.unwrap().error_for_status().unwrap();
    spawn(None).send().await.unwrap().error_for_status().unwrap();
}

#[tokio::test]
async fn auto_balance_scoring_explicit_slot_claimed_turn_and_balance_updates() {
    let (_dir, engine, url) = spawn_test_site("site-bal", &["codex"]).await;
    let worker_addr = publish_codex_worker(&engine).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    let th_id = create_thread_id(&http, &url, "sub-alice", "Auto balance thread").await;

    let (_, comp_a) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        &worker_addr.as_canonical(),
        "slot-a",
        &"1".repeat(64),
        40.0,
    )
    .await;
    let slot_a = comp_a["committed_slot_id"].as_str().unwrap().to_owned();

    let (_, comp_b) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        &worker_addr.as_canonical(),
        "slot-b",
        &"2".repeat(64),
        90.0,
    )
    .await;
    let slot_b = comp_b["committed_slot_id"].as_str().unwrap().to_owned();

    // Auto-balance #1: picks slot_b (90.0 / 1.0 > 40.0 / 1.0).
    let agent1: Value = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_id,
            "name": "auto-1",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent1_addr: Address = agent1["address"].as_str().unwrap().parse().unwrap();

    // Publish a thread post mentioning @agent1 to wake it and queue a turn on slot_b.
    engine
        .submit_studio_post(
            &alice,
            &th_id,
            SubmitPostReq {
                body: Some(format!("@{} Do work on slot B", agent1_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Lower slot_b balance to 60.0 -> score 60 / (1+1) = 30.0 < slot_a score 40 / (1+0) = 40.0.
    let bal_resp: Value = http
        .post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_b, "remaining_pct": 60.0, "health": "ready" }]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bal_resp["updated"], json!(1));

    // Worker claims queued turn and receives ClaimedTurn.account_slot_id == Some(slot_b).
    let claimed: ClaimedTurn = http
        .post(format!("{url}/worker/v1/claim"))
        .bearer_auth(WORKER_TOKEN)
        .json(&ClaimTurnRequest {
            worker_id: "chobits-codex".into(),
            worker_instance_id: Uuid::new_v4(),
            harness: "codex".into(),
            supports_steer: true,
            lease_seconds: 30,
            wait_ms: 100,
        })
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(claimed.account_slot_id.as_deref(), Some(slot_b.as_str()));
    assert_eq!(claimed.thread.thread_id, th_id);

    // Exhaust slot_a -> explicit spawn on slot_a returns 409 Conflict.
    let _ = http
        .post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_a, "remaining_pct": 0.0, "health": "exhausted" }]
        }))
        .send()
        .await
        .unwrap();

    let exhausted_spawn = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_id,
            "name": "fail-exhausted",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_a,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(exhausted_spawn.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn federated_share_control_custodian_subpolicy_and_revocation() {
    let (_dir_a, engine_a, url_a) = spawn_test_site("site-a", &["codex"]).await;
    let (_dir_b, engine_b, url_b) = spawn_test_site("site-b", &["codex"]).await;

    let worker_a = publish_codex_worker(&engine_a).await;
    let alice = engine_a
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine_a
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    let bob = engine_b
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine_b
        .grant_console_admin(&bob.address.as_canonical())
        .await
        .unwrap();
    let dave = engine_b
        .ensure_human_user("idp", "sub-dave", "dave", "Dave")
        .await
        .unwrap();

    // Pair & pin site-a <-> site-b mutually.
    engine_a
        .upsert_peer_site(&engine_b.local_site_entry())
        .await
        .unwrap();
    engine_a
        .pin_and_verify_remote_site("site-b", None, None, &engine_b.public_key_b64())
        .await
        .unwrap();
    engine_b
        .upsert_peer_site(&engine_a.local_site_entry())
        .await
        .unwrap();
    engine_b
        .pin_and_verify_remote_site("site-a", None, None, &engine_a.public_key_b64())
        .await
        .unwrap();

    // Disable global cross-site Execution Gate holds so slot-policy authorization is exercised directly.
    engine_a
        .update_gate_policy(&alice, None, Some(false))
        .await
        .unwrap();
    engine_b
        .update_gate_policy(&bob, None, Some(false))
        .await
        .unwrap();

    let http = reqwest::Client::new();

    // 1. Alice creates a slot on site-a and delegates share_control to Bob on site-b.
    let (_, comp) = complete_web_login(
        &http,
        &url_a,
        "sub-alice",
        &worker_a.as_canonical(),
        "alice-shared-pro",
        &"9".repeat(64),
        85.0,
    )
    .await;
    let slot_id = comp["committed_slot_id"].as_str().unwrap().to_owned();

    let patch_a = http
        .patch(format!("{url_a}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "externalPolicy": "share_control",
            "delegations": [{
                "peerSiteId": "site-b",
                "custodianAddress": bob.address.as_canonical(),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_a.status(), StatusCode::OK);

    // 2. Verify site-b received signed PeerSlotSync and mirrored the slot with Bob as custodian.
    let b_slots: Value = http
        .get(format!("{url_b}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b_list = b_slots.as_array().unwrap();
    assert_eq!(b_list.len(), 1);
    assert_eq!(b_list[0]["id"], json!(slot_id));
    assert_eq!(b_list[0]["originSite"], "site-a");
    assert_eq!(
        b_list[0]["custodianAddress"],
        json!(bob.address.as_canonical())
    );
    assert_eq!(b_list[0]["remainingPct"], json!(85.0));
    assert_eq!(b_list[0]["canManagePolicy"], json!(true));
    assert_eq!(b_list[0]["canLogout"], json!(false));

    // 3. Live balance update on site-a automatically syncs to site-b!
    let _ = http
        .post(format!("{url_a}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_id, "remaining_pct": 66.5, "health": "ready", "quota_groups": [{"name": "Other", "window": "weekly (rolling)", "remaining_pct": 66.5}] }]
        }))
        .send()
        .await
        .unwrap();

    let b_slots_after: Value = http
        .get(format!("{url_b}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b_slots_after[0]["remainingPct"], json!(66.5));
    assert_eq!(b_slots_after[0]["quotaGroups"][0]["window"], "weekly (rolling)");

    // 4. Bob cannot logout or re-delegate on site-b (403), but CAN set site-b's localPolicy.
    let bob_bad_logout = http
        .post(format!("{url_b}/api/v1/studio/worker-accounts/{slot_id}/logout"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_bad_logout.status(), StatusCode::FORBIDDEN);

    let bob_set_owner_only = http
        .patch(format!("{url_b}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "localPolicy": "owner_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_set_owner_only.status(), StatusCode::OK);

    // Dave on site-b sees viewerAccess = reject while custodian policy is owner_only.
    let dave_slots: Value = http
        .get(format!("{url_b}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dave_slots[0]["viewerAccess"], "denied");

    // 5. Bob sets site-b's localPolicy to allow_global -> Dave sees allow.
    let _ = http
        .patch(format!("{url_b}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "localPolicy": "allow_global" }))
        .send()
        .await
        .unwrap();

    let dave_slots_allow: Value = http
        .get(format!("{url_b}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dave_slots_allow[0]["viewerAccess"], "allow");

    // 6. Alice revokes share_control (`local_only`): site-b's mirrored slot is deleted immediately,
    //    and site-a denies cross-site access for Dave even with stale Bob sponsor!
    let revoke_a = http
        .patch(format!("{url_a}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "externalPolicy": "local_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_a.status(), StatusCode::OK);

    let b_slots_revoked: Value = http
        .get(format!("{url_b}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(b_slots_revoked.as_array().unwrap().is_empty());

    // Direct access check on site-a for Dave (with stale Bob sponsor) is denied after revocation.
    let th_a = engine_a
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Remote slot target".into(),
                body: Some("init".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let th_a_id = th_a["id"].as_str().unwrap().to_owned();
    let local_agent: Value = http
        .post(format!("{url_a}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_a_id,
            "name": "alice-slot-agent",
            "workerAddress": worker_a.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let local_agent_addr: Address = local_agent["address"].as_str().unwrap().parse().unwrap();

    // Materialize the lazy human reservation via a post mentioning it before evaluating access.
    engine_a
        .submit_studio_post(
            &alice,
            &th_a_id,
            chobits::federation::studio_store::SubmitPostReq {
                body: Some(format!("@{} initialize slot agent", local_agent_addr.as_canonical())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    let post_revoke = engine_a
        .evaluate_agent_access(
            &local_agent_addr,
            &dave.address,
            None,
            Some(&bob.address),
        )
        .await
        .unwrap();
    assert!(
        post_revoke.denied_reason().is_some(),
        "expected Reject after revocation, got {post_revoke:?}"
    );
}

#[tokio::test]
async fn unmeasured_balance_probe_hides_historical_quota_and_worker_models_federate() {
    let (_dir_a, engine_a, url_a) = spawn_test_site("site-a", &["codex"]).await;
    let (_dir_b, engine_b, url_b) = spawn_test_site("site-b", &["codex"]).await;

    let worker_a = publish_codex_worker(&engine_a).await;
    let alice = engine_a
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine_a
        .grant_console_admin(&alice.address.as_canonical())
        .await
        .unwrap();
    let bob = engine_b
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    engine_b
        .grant_console_admin(&bob.address.as_canonical())
        .await
        .unwrap();

    engine_a
        .upsert_peer_site(&engine_b.local_site_entry())
        .await
        .unwrap();
    engine_a
        .pin_and_verify_remote_site("site-b", None, None, &engine_b.public_key_b64())
        .await
        .unwrap();
    engine_b
        .upsert_peer_site(&engine_a.local_site_entry())
        .await
        .unwrap();
    engine_b
        .pin_and_verify_remote_site("site-a", None, None, &engine_a.public_key_b64())
        .await
        .unwrap();

    engine_a
        .update_gate_policy(&alice, None, Some(false))
        .await
        .unwrap();
    engine_b
        .update_gate_policy(&bob, None, Some(false))
        .await
        .unwrap();

    let http = reqwest::Client::new();
    let (_, comp) = complete_web_login(
        &http,
        &url_a,
        "sub-alice",
        &worker_a.as_canonical(),
        "alice-prolite",
        &"7".repeat(64),
        14.0,
    )
    .await;
    let slot_id = comp["committed_slot_id"].as_str().unwrap().to_owned();

    // 1. An unmeasured credential-only probe (measured = false, remaining_pct = 100.0) MUST NOT clobber 14.0%!
    let probe_res = http
        .post(format!("{url_a}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{
                "slot_id": slot_id,
                "remaining_pct": 100.0,
                "health": "ready",
                "measured": false,
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(probe_res.status(), StatusCode::OK);

    let a_slots: Value = http
        .get(format!("{url_a}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(a_slots[0]["remainingPct"].is_null());
    assert_eq!(a_slots[0]["health"], "unavailable");

    // 2. Delegate slot to Bob on site-b, then report real Codex models + efforts from worker on site-a.
    let patch_a = http
        .patch(format!("{url_a}/api/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "externalPolicy": "share_control",
            "delegations": [{
                "peerSiteId": "site-b",
                "custodianAddress": bob.address.as_canonical(),
            }]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_a.status(), StatusCode::OK);

    let models_res = http
        .post(format!("{url_a}/worker/v1/models"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-codex",
            "harness": "codex",
            "default_model": "gpt-6.3-astra",
            "models": [
                {
                    "id": "gpt-6.3-astra",
                    "displayName": "GPT-6.3-Astra",
                    "isDefault": true,
                    "reasoningEfforts": ["low", "medium", "high", "xhigh", "max", "ultra", "persistent"],
                    "defaultReasoningEffort": "medium"
                },
                {
                    "id": "gpt-6.2-sol",
                    "displayName": "GPT-6.2-Sol",
                    "isDefault": false,
                    "reasoningEfforts": ["low", "medium", "high", "xhigh", "max", "ultra"],
                    "defaultReasoningEffort": "low"
                },
                {
                    "id": "gpt-6-luna",
                    "displayName": "GPT-6-Luna",
                    "isDefault": false,
                    "reasoningEfforts": ["low", "medium", "high", "xhigh", "max"],
                    "defaultReasoningEffort": "medium"
                }
            ]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(models_res.status(), StatusCode::OK);

    // Verify local site-a /api/v1/studio/workers exposes real models & efforts.
    let a_workers: Value = http
        .get(format!("{url_a}/api/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let a_codex = a_workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["address"] == worker_a.as_canonical())
        .expect("local codex worker present");
    assert_eq!(a_codex["defaultModel"], "gpt-6.3-astra");
    assert_eq!(a_codex["models"][0]["id"], "gpt-6.3-astra");
    assert_eq!(
        a_codex["models"][0]["reasoningEfforts"],
        json!(["low", "medium", "high", "xhigh", "max", "ultra", "persistent"])
    );

    // Verify remote site-b received the live model catalog via PeerSlotSync.
    let b_workers: Value = http
        .get(format!("{url_b}/api/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let b_codex = b_workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["address"] == worker_a.as_canonical())
        .expect("remote delegated codex worker mirrored on site-b");
    assert_eq!(b_codex["defaultModel"], "gpt-6.3-astra");
    assert_eq!(b_codex["models"][0]["id"], "gpt-6.3-astra");
    assert_eq!(b_codex["models"][1]["id"], "gpt-6.2-sol");
    assert_eq!(b_codex["models"][2]["id"], "gpt-6-luna");
    assert_eq!(b_codex["status"], "unknown");
    assert_eq!(b_codex["allowedPermissions"], json!([]));
    assert_eq!(b_codex["isLocal"], false);
}

#[tokio::test]
async fn e2e_external_http_worker_lease_auto_exposes_worker_resources_without_static_config() {
    let (_dir, engine, url) = spawn_test_site("site-ext", &[]).await;
    let _alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    // A site without worker presence starts empty.
    let initial_workers: Value = http
        .get(format!("{url}/api/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(initial_workers.as_array().unwrap().is_empty());

    // External workers (`codex` and `agy`) announce presence with an idle claim poll.
    for harness in ["codex", "agy"] {
        let resp = http
            .post(format!("{url}/worker/v1/claim"))
            .bearer_auth(WORKER_TOKEN)
            .json(&ClaimTurnRequest {
                worker_id: format!("chobits-{harness}"),
                worker_instance_id: Uuid::new_v4(),
                harness: harness.into(),
                supports_steer: true,
                lease_seconds: 30,
                wait_ms: 0,
            })
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NO_CONTENT);
    }

    // Empty 204 polls must NOT persist stale `harness_worker_leases` rows (R04).
    let lease_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM harness_worker_leases WHERE site_id = $1",
    )
    .bind(engine.site_id())
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(lease_count, 0);

    // Studio immediately sees both external workers without any static config!
    let workers: Value = http
        .get(format!("{url}/api/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let arr = workers.as_array().unwrap();
    assert_eq!(arr.len(), 2);
    assert!(
        arr.iter()
            .any(|w| w["address"] == "agy@site-ext" && w["harness"] == "agy" && w["status"] == "online")
    );
    assert!(
        arr.iter().any(|w| w["address"] == "codex@site-ext"
            && w["harness"] == "codex"
            && w["status"] == "online")
    );

    // Web CLI login and agent spawn both succeed against the auto-discovered external worker.
    let (slot_id, _slot) = complete_web_login(
        &http,
        &url,
        "sub-alice",
        "codex@site-ext",
        "Alice Codex",
        "fp-ext-codex",
        90.0,
    )
    .await;
    assert!(!slot_id.is_empty());

    let th_id = create_thread_id(&http, &url, "sub-alice", "Ext worker thread").await;
    let spawn_res = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_id,
            "workerAddress": "codex@site-ext",
            "name": "builder",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spawn_res.status(), StatusCode::OK);
}

#[tokio::test]
async fn prefetch_loading_unavailable_recovery_and_mention_gating() {
    let (_dir, engine, url) = spawn_test_site("site-pf", &["agy"]).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("agy", "site-pf").unwrap();
    engine
        .publish_local_resource(
            &worker_addr,
            ResourceKind::Service,
            "Local agy worker",
            json!({ "harness": "agy", "acl": { "sharable": true } }),
            true,
            false,
        )
        .await
        .unwrap();
    let http = reqwest::Client::new();
    let th = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Readiness gate".into(),
                body: Some("initial post without mention".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let th_id = th["id"].as_str().unwrap().to_owned();

    // 1. Start Web CLI login session and complete it in `loading` state (pre-fetch phase).
    let sess: Value = http
        .post(format!("{url}/api/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "workerAddress": worker_addr.as_canonical(),
            "label": "alice-agy",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let login_id = sess["id"].as_str().unwrap().to_owned();
    let slot_id = sess["targetSlotId"].as_str().unwrap().to_owned();

    let comp: Value = http
        .post(format!(
            "{url}/worker/v1/accounts/login/{login_id}/complete"
        ))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "outcome": "completed",
            "target_slot_id": slot_id,
            "account_fingerprint": "a".repeat(64),
            "suggested_label": "alice-agy",
            "balance": {
                "slot_id": slot_id,
                "remaining_pct": 0.0,
                "health": "loading",
                "quota_hint": "Fetching models, efforts, and quota...",
                "measured": false,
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
    assert_eq!(comp["ok"], true);
    assert_eq!(comp["committed_slot_id"], slot_id);

    // 2. Verify slot is `loading` and worker resource reports `modelsLoading: true`.
    let slots: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slots[0]["health"], "loading");

    let workers: Value = http
        .get(format!("{url}/api/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let agy_w = workers
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["harness"] == "agy")
        .expect("agy worker");
    assert_eq!(agy_w["modelsLoading"], true);

    // 3. Spawning an agent on the `loading` slot returns 409 Conflict.
    let spawn_loading = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_id,
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
            "name": "agy-pf",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spawn_loading.status(), StatusCode::CONFLICT);

    // 4. Worker reports real models + ready balance (75.0%).
    http.post(format!("{url}/worker/v1/models"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-agy",
            "harness": "agy",
            "default_model": "gemini-4-neon-high",
            "models": [{
                "id": "gemini-4-neon-high",
                "displayName": "Gemini Neon (High)",
                "isDefault": true,
                "reasoningEfforts": ["low", "medium", "high"],
                "defaultReasoningEffort": "high",
            }, {"id":"claude-test","reasoningEfforts":["high"]}]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    http.post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
                "probe_started_at": "2026-12-31T00:00:02Z",
                "health": "ready",
                "quota_groups": [
                    {"name":"Other", "model_prefixes":["claude-"], "window":"weekly (rolling)", "remaining_pct":0.0, "reset_at":"2020-01-01T00:00:00Z"},
                    {"name":"Gemini", "model_prefixes":["gemini-"], "window":"5h", "remaining_pct":75.0}
                ],
                "measured": true,
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // An older periodic batch must not overwrite the fresh probe.
    http.post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({"harness":"agy", "reports":[{
            "slot_id":slot_id, "probe_started_at":"2026-12-31T00:00:01Z",
            "health":"exhausted", "remaining_pct":0
        }]}))
        .send().await.unwrap().error_for_status().unwrap();

    let slots: Value = http.get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(slots[0]["quotaGroups"][0]["window"], "weekly (rolling)");
    assert_eq!(slots[0]["quotaGroups"][1]["remainingPct"], 75.0);

    assert_eq!(slots[0]["availableModels"], json!(["gemini-4-neon-high"]));
    // The elapsed reset time alone cannot restore a depleted model.
    for explicit in [None, Some(slot_id.as_str())] {
        let blocked = http.post(format!("{url}/api/v1/studio/agents"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", "sub-alice")
            .json(&json!({
                "threadId": th_id, "workerAddress": worker_addr.as_canonical(),
                "accountSlotId": explicit, "name": "blocked-model",
                "model": "claude-test", "reasoningEffort": "high"
            }))
            .send().await.unwrap();
        assert_eq!(blocked.status(), StatusCode::CONFLICT, "{}", blocked.text().await.unwrap());
    }

    // 5. Spawn agent on ready slot.
    let agent: Value = http
        .post(format!("{url}/api/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "threadId": th_id,
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
            "name": "agy-pf",
            "model": "gemini-4-neon-high",
            "reasoningEffort": "high",
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    let agent_addr = agent["address"].as_str().unwrap().to_owned();

    // 6. Simulate timeout -> `unavailable` with `measured: false` (must NOT clobber 75.0%).
    http.post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
                "probe_started_at":"2026-12-31T00:00:03Z",
                "remaining_pct": 0.0,
                "health": "unavailable",
                "quota_hint": "Timed out waiting for agy interactive prompt",
                "measured": false,
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let slots_unavail: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slots_unavail[0]["quotaGroups"], json!([]));
    assert_eq!(slots_unavail[0]["health"], "unavailable");
    assert!(slots_unavail[0]["remainingPct"].is_null());
    assert!(
        slots_unavail[0]["quotaHint"]
            .as_str()
            .unwrap()
            .contains("Timed out waiting for agy interactive prompt")
    );

    // 7. Manual Recheck triggers ProbeSlot command for worker.
    let probe_res = http
        .post(format!("{url}/api/v1/studio/worker-accounts/{slot_id}/probe"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(probe_res.status(), StatusCode::OK);

    let polled: Value = http
        .post(format!("{url}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "chobits-agy",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "agy",
            "wait_ms": 0,
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        polled["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["kind"] == "probe_slot" && c["slot_id"] == slot_id),
        "expected probe_slot command in {polled}"
    );

    // 8. Worker recovers to ready with measured 72.0% and quota_hint=null -> stale error cleared & mention succeeds.
    http.post(format!("{url}/worker/v1/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
                "probe_started_at":"2026-12-31T00:00:04Z",
                "remaining_pct": 72.0,
                "health": "ready",
                "quota_hint": null,
                "measured": true,
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let slots_ready: Value = http
        .get(format!("{url}/api/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slots_ready[0]["health"], "ready");
    assert_eq!(slots_ready[0]["remainingPct"], json!(72.0));
    assert!(slots_ready[0]["quotaHint"].is_null());

    let ok_post = http
        .post(format!("{url}/api/v1/threads/{th_id}/posts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{agent_addr} hello again") }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_post.status(), StatusCode::OK);
}

#[tokio::test]
async fn worker_poll_signals_models_needed_after_restart_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let db_url = format!(
        "sqlite://{}?mode=rwc",
        dir.path().join("restart-models.db").display()
    );
    let key_path = dir.path().join("restart-models.key");
    let workspaces_dir = dir.path().join("workspaces");

    let build_cfg = |endpoint: &str| {
        SiteConfig::builder()
            .site_id("site-restart")
            .endpoint(endpoint)
            .database_url(&db_url)
            .key_path(Some(key_path.clone()))
            .workspaces_dir(Some(workspaces_dir.clone()))
            .worker_token(Some(WORKER_TOKEN.into()))
            .allow_loopback_peers(true)
            .build()
    };

    // 1. First server boot: report models for `codex`, verify catalog is loaded.
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let engine = common::services::open(build_cfg(&endpoint)).await.unwrap();
        poll_idle_worker(&engine, "codex").await;

        let catalog_before = engine.build_local_worker_catalog(None).await.unwrap();
        assert!(
            catalog_before
                .iter()
                .find(|w| w.harness == "codex")
                .unwrap()
                .models_loading
        );

        let app = routes(engine.clone());
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let http = reqwest::Client::new();
        http.post(format!("{endpoint}/worker/v1/models"))
            .bearer_auth(WORKER_TOKEN)
            .json(&json!({
                "worker_id": "w-codex",
                "harness": "codex",
                "default_model": "gpt-5.4",
                "models": [
                    {
                        "id": "gpt-5.4",
                        "displayName": "GPT 5.4",
                        "isDefault": true,
                        "reasoningEfforts": ["low", "medium", "high"],
                        "defaultReasoningEffort": "medium"
                    }
                ]
            }))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        let catalog_loaded = engine.build_local_worker_catalog(None).await.unwrap();
        let codex = catalog_loaded.iter().find(|w| w.harness == "codex").unwrap();
        assert!(!codex.models_loading);
        assert_eq!(codex.default_model.as_deref(), Some("gpt-5.4"));
        server.abort();
    }

    // 2. Simulated backend restart on the same SQLite DB:
    //    Server does NOT serve stale persisted models — catalog starts in `models_loading: true`,
    //    and the worker's very next `/accounts/poll` immediately receives `models_needed: true`
    //    without blocking on the long-poll timeout.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let restarted = common::services::open(build_cfg(&endpoint)).await.unwrap();
    poll_idle_worker(&restarted, "codex").await;

    let catalog_after_restart = restarted.build_local_worker_catalog(None).await.unwrap();
    let codex_after = catalog_after_restart
        .iter()
        .find(|w| w.harness == "codex")
        .unwrap();
    assert!(
        codex_after.models_loading,
        "restarted server should wait for live worker catalog instead of serving stale DB cache"
    );

    let app = routes(restarted.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let http = reqwest::Client::new();

    let start = std::time::Instant::now();
    let poll1: Value = http
        .post(format!("{endpoint}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 10000
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        start.elapsed() < std::time::Duration::from_secs(3),
        "models_needed poll must return immediately instead of waiting full long-poll timeout"
    );
    assert_eq!(poll1["models_needed"], json!(true));
    assert_eq!(poll1["commands"], json!([]));

    // Cooldown prevents tight retry loop on immediately subsequent poll while worker is reporting.
    let poll2: Value = http
        .post(format!("{endpoint}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(poll2.get("models_needed"), Some(&json!(true)));

    // Worker re-reports cached models -> catalog becomes ready and polls stay quiet.
    http.post(format!("{endpoint}/worker/v1/models"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-codex",
            "harness": "codex",
            "default_model": "gpt-5.4",
            "models": [{ "id": "gpt-5.4", "isDefault": true, "reasoningEfforts": ["high"] }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    let catalog_recovered = restarted.build_local_worker_catalog(None).await.unwrap();
    let codex_recovered = catalog_recovered
        .iter()
        .find(|w| w.harness == "codex")
        .unwrap();
    assert!(!codex_recovered.models_loading);
    assert_eq!(codex_recovered.default_model.as_deref(), Some("gpt-5.4"));

    let poll3: Value = http
        .post(format!("{endpoint}/worker/v1/accounts/poll"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "worker_id": "w-codex",
            "worker_instance_id": Uuid::new_v4(),
            "harness": "codex",
            "wait_ms": 0
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_ne!(poll3.get("models_needed"), Some(&json!(true)));
    assert_eq!(poll3["commands"], json!([]));
}

#[tokio::test]
async fn worker_resources_are_authenticated_fresh_and_ordered() {
    let (_dir, engine, url) = spawn_test_site("site-a", &["codex"]).await;
    let http = reqwest::Client::new();
    let now = chrono::Utc::now();
    let instance = Uuid::new_v4();
    let report = |age, cpu| {
        http.post(format!("{url}/worker/v1/resources"))
            .json(&json!({
                "workerInstanceId": instance, "harness": "codex", "cpuUsagePct": cpu, "memoryUsagePct": 50,
                "diskUsagePct": 10, "memoryAvailableBytes": 1234, "diskAvailableBytes": 9876,
                "sampledAt": now - chrono::Duration::seconds(age),
            }))
    };
    assert!(!report(0, 10).send().await.unwrap().status().is_success());
    assert_eq!(
        report(0, 101)
            .bearer_auth(WORKER_TOKEN)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    for (age, cpu) in [(31, 1), (0, 25), (5, 50)] {
        let response = report(age, cpu)
            .bearer_auth(WORKER_TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let catalog = engine.build_local_worker_catalog(None).await.unwrap();
        let sample = catalog[0].resources.as_ref();
        assert_eq!(sample.map(|s| s.cpu_usage_pct), (age < 30).then_some(25));
    }
}

#[tokio::test]
async fn worker_resources_cross_sites_for_thread_members() {
    let (_a, home, url) = spawn_test_site("home", &[]).await;
    let (_b, remote, peer) = spawn_test_site("peer", &["codex"]).await;
    publish_codex_worker(&remote).await;
    for (source, target) in [(&home, &remote), (&remote, &home)] {
        source
            .upsert_peer_site(&target.local_site_entry())
            .await
            .unwrap();
        source
            .pin_and_verify_remote_site(target.site_id(), None, None, &target.public_key_b64())
            .await
            .unwrap();
    }
    for person in ["alice", "bob"] {
        home.ensure_human_user("idp", person, person, person)
            .await
            .unwrap();
    }
    let http = reqwest::Client::new();
    let thread = create_thread_id(&http, &url, "alice", "Worker resources").await;
    http.post(format!("{peer}/worker/v1/resources"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "workerInstanceId": Uuid::new_v4(), "harness": "codex", "cpuUsagePct": 42, "memoryUsagePct": 50,
            "diskUsagePct": 10, "memoryAvailableBytes": 1234, "diskAvailableBytes": 9876,
            "sampledAt": chrono::Utc::now(),
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let get = |subject: &str| {
        http.get(format!("{url}/api/v1/studio/threads/{thread}/workers"))
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", subject)
    };
    assert_eq!(
        get("bob").send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let rows: Value = get("alice")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rows[0]["address"], "codex@peer", "{rows}");
    assert_eq!(rows[0]["resources"]["cpuUsagePct"], 42);
}
