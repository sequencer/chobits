//! Comprehensive E2E tests for Worker Account Pool, Ephemeral Web CLI-Login,
//! First-Class Teams, 4-Tier Local Policies, Auto-Balance, and Federated `share_control`.

use chobits::federation::http::routes;
use chobits::federation::mail::SubmitMessageRequest;
use chobits::federation::types::{
    Address, ClaimTurnRequest, ClaimedTurn, CorrespondentKind, MessageKind, Payload,
};
use chobits::federation::{FederationEngine, SiteConfig};
use reqwest::StatusCode;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use uuid::Uuid;

const WORKER_TOKEN: &str = "test-worker-token-pool";

async fn spawn_test_site(
    site_id: &str,
    _admins: Vec<String>,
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
    let engine = FederationEngine::open(cfg).await.unwrap();
    let app = routes(engine.clone());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (dir, engine, endpoint)
}

async fn register_codex_worker(engine: &FederationEngine) -> Address {
    let addr = Address::new("codex", engine.site_id()).unwrap();
    engine
        .register_correspondent(
            &addr,
            CorrespondentKind::Service,
            "Codex Worker",
            json!({ "harness": "codex", "permission": "workspace-write" }),
            true,
            false,
        )
        .await
        .unwrap();
    addr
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
        .post(format!("{url}/fed/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", sub)
        .json(&json!({
            "workerAddress": worker_address,
            "label": label,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(start_resp.status(), StatusCode::CREATED);
    let sess: Value = start_resp.json().await.unwrap();
    let login_id = sess["id"].as_str().unwrap().to_owned();
    let target_slot_id = sess["targetSlotId"].as_str().unwrap().to_owned();

    let poll_resp: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/poll"))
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
            "{url}/fed/v1/worker/accounts/login/{login_id}/snapshot"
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
            "{url}/fed/v1/worker/accounts/login/{login_id}/complete"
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
    let (_dir, engine, url) = spawn_test_site("site-login", vec!["admin@site-login~*".into()]).await;
    let worker_addr = register_codex_worker(&engine).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let _bob = engine
        .ensure_human_user("idp", "sub-bob", "bob", "Bob")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    // 1. Non-admin Alice starts append-only web login session -> worker polls -> snapshot -> input -> complete.
    let start_resp: Value = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "workerAddress": worker_addr.as_canonical(),
            "label": "alice-pro",
        }))
        .send()
        .await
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_get.status(), StatusCode::FORBIDDEN);

    // Alice cannot start a second concurrent login session (cap = 1 per user -> 409).
    let second_start = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/login-sessions"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "workerAddress": worker_addr.as_canonical() }))
        .send()
        .await
        .unwrap();
    assert_eq!(second_start.status(), StatusCode::CONFLICT);

    // Worker polls start_login and posts snapshot.
    let poll1: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/poll"))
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
            "{url}/fed/v1/worker/accounts/login/{login_id}/snapshot"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}/input"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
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
            "{url}/fed/v1/studio/worker-accounts/login-sessions/{login_id}/submit"
        ))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "code": "http://localhost:1455/auth/callback?code=456" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_submit.status(), StatusCode::CONFLICT);

    let poll2: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/poll"))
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
            "{url}/fed/v1/worker/accounts/login/{login_id}/complete"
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
        .get(format!("{url}/fed/v1/studio/worker-accounts"))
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
        .post(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}/logout"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_logout.status(), StatusCode::FORBIDDEN);

    let alice_logout: Value = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}/logout"))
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
        .post(format!("{url}/fed/v1/worker/accounts/poll"))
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
    assert!(poll3["commands"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["kind"] == "logout_slot" && c["slot_id"] == slot_id));

    let ack: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/logout/{slot_id}/ack"))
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
        .post(format!("{url}/fed/v1/worker/accounts/balance"))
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

#[tokio::test]
async fn four_tier_local_policies_teams_and_borrow_holds() {
    let (_dir, engine, url) = spawn_test_site("site-pol", vec!["admin@site-pol~*".into()]).await;
    let worker_addr = register_codex_worker(&engine).await;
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

    // Tier 1: owner_only -> Bob gets 403 on spawn AND 403 on borrow (zero hold spam!).
    let patch_owner: Value = http
        .patch(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}"))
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
        .post(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}/borrow"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "reason": "please" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_borrow_denied.status(), StatusCode::FORBIDDEN);

    let bob_spawn_denied = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({
            "name": "bob-denied",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_spawn_denied.status(), StatusCode::FORBIDDEN);

    // Tier 2: allow_borrow -> Bob gets slot_borrow_approval_required, submits borrow request,
    // Alice approves via existing Mail Gate hold endpoint with 1d lease, then Bob spawns!
    let _ = http
        .patch(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_borrow" }))
        .send()
        .await
        .unwrap();

    let bob_spawn_hold = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({
            "name": "bob-held",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_spawn_hold.status(), StatusCode::FORBIDDEN);
    let err_json: Value = bob_spawn_hold.json().await.unwrap();
    assert_eq!(err_json["details"]["code"], "slot_borrow_approval_required");

    let borrow_resp: Value = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}/borrow"))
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

    // Alice sees the pending borrow hold in Studio bootstrap and approves with 1d lease.
    let bootstrap: Value = http
        .get(format!("{url}/fed/v1/studio/bootstrap"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let hold = bootstrap["mailHolds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == hold_id)
        .expect("borrow hold visible to slot owner in bootstrap");
    assert_eq!(hold["scope"], "account-borrow");

    let approve_resp = http
        .post(format!("{url}/fed/v1/studio/holds/{hold_id}/decision"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "action": "release",
            "revision": hold["revision"],
            "contentHash": hold["contentHash"],
            "recipientsHash": hold["recipientsHash"],
            "attachmentsHash": hold["attachmentsHash"],
            "grantPolicy": "1d",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_resp.status(), StatusCode::OK);

    // Bob can now spawn on Alice's slot!
    let bob_spawn_ok = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({
            "name": "bob-ok",
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_spawn_ok.status(), StatusCode::OK);
    let bob_agent: Value = bob_spawn_ok.json().await.unwrap();
    assert_eq!(bob_agent["accountSlotId"], json!(slot_id));

    // Tier 3: allow_team -> Alice creates team with Carol -> Carol spawns immediately; Dave is held/borrowable.
    let team: Value = http
        .post(format!("{url}/fed/v1/studio/teams"))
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
        .patch(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_team", "teamIds": [team_id] }))
        .send()
        .await
        .unwrap();

    let carol_spawn = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-carol")
        .json(&json!({
            "name": "carol-team",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(carol_spawn.status(), StatusCode::OK);

    let dave_spawn_held = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "name": "dave-non-team",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_spawn_held.status(), StatusCode::FORBIDDEN);

    // Tier 4: allow_global -> Dave spawns immediately!
    let _ = http
        .patch(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "localPolicy": "allow_global" }))
        .send()
        .await
        .unwrap();

    let dave_spawn_ok = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "name": "dave-global",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_spawn_ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn auto_balance_scoring_explicit_slot_claimed_turn_and_balance_updates() {
    let (_dir, engine, url) = spawn_test_site("site-bal", vec!["admin@site-bal~*".into()]).await;
    let worker_addr = register_codex_worker(&engine).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let http = reqwest::Client::new();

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
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "auto-1",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent1["accountSlotId"], json!(slot_b));
    let agent1_addr: Address = agent1["address"].as_str().unwrap().parse().unwrap();

    // Queue a turn on agent1 (bound to slot_b), and lower slot_b balance to 60.0:
    // now slot_b score = 60.0 / (1 + 1) = 30.0 < slot_a score = 40.0 / (1 + 0) = 40.0!
    engine
        .submit_message(
            &alice,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![agent1_addr.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Do work on slot B".into(),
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

    let bal_resp: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/balance"))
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

    // Auto-balance #2 now picks slot_a!
    let agent2: Value = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "name": "auto-2",
            "workerAddress": worker_addr.as_canonical(),
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(agent2["accountSlotId"], json!(slot_a));

    // Worker claims queued turn and receives ClaimedTurn.account_slot_id == Some(slot_b).
    let claimed: ClaimedTurn = http
        .post(format!("{url}/fed/v1/worker/claim"))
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

    // Exhaust slot_a -> explicit spawn on slot_a returns 409 Conflict.
    let _ = http
        .post(format!("{url}/fed/v1/worker/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_a, "remaining_pct": 0.0, "health": "exhausted" }]
        }))
        .send()
        .await
        .unwrap();

    let exhausted_spawn = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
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
    let (_dir_a, engine_a, url_a) = spawn_test_site("site-a", vec!["alice@site-a~*".into()]).await;
    let (_dir_b, engine_b, url_b) = spawn_test_site("site-b", vec!["bob@site-b~*".into()]).await;

    let worker_a = register_codex_worker(&engine_a).await;
    let _alice = engine_a
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine_a
        .grant_console_admin(&_alice.address.as_canonical())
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
        .upsert_directory_site(&engine_b.local_site_entry())
        .await
        .unwrap();
    engine_a
        .pin_and_verify_remote_site("site-b", None, None, &engine_b.public_key_b64())
        .await
        .unwrap();
    engine_b
        .upsert_directory_site(&engine_a.local_site_entry())
        .await
        .unwrap();
    engine_b
        .pin_and_verify_remote_site("site-a", None, None, &engine_a.public_key_b64())
        .await
        .unwrap();
    // Disable global cross-site Mail Gate holds so this test verifies slot-policy authorization.
    engine_a
        .update_studio_gate_policy(
            &_alice,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    engine_b
        .update_studio_gate_policy(
            &bob,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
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
        .patch(format!("{url_a}/fed/v1/studio/worker-accounts/{slot_id}"))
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

    // 2. Verify site-b received signed sync and mirrored the slot with Bob as custodian.
    let b_slots: Value = http
        .get(format!("{url_b}/fed/v1/studio/worker-accounts"))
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
    assert_eq!(b_list[0]["custodianAddress"], json!(bob.address.as_canonical()));
    assert_eq!(b_list[0]["remainingPct"], json!(85.0));
    assert_eq!(b_list[0]["canManagePolicy"], json!(true));
    assert_eq!(b_list[0]["canLogout"], json!(false));

    // 3. Live balance update on site-a automatically syncs to site-b!
    let _ = http
        .post(format!("{url_a}/fed/v1/worker/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "codex",
            "reports": [{ "slot_id": slot_id, "remaining_pct": 66.5, "health": "ready", "quota_hint": "5h: 66.5%" }]
        }))
        .send()
        .await
        .unwrap();

    let b_slots_after: Value = http
        .get(format!("{url_b}/fed/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(b_slots_after[0]["remainingPct"], json!(66.5));

    // 4. Bob cannot logout or re-delegate on site-b (403), but CAN set site-b's localPolicy.
    let bob_bad_logout = http
        .post(format!("{url_b}/fed/v1/studio/worker-accounts/{slot_id}/logout"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap();
    assert_eq!(bob_bad_logout.status(), StatusCode::FORBIDDEN);

    let bob_set_owner_only = http
        .patch(format!("{url_b}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "localPolicy": "owner_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_set_owner_only.status(), StatusCode::OK);

    // Dave on site-b is rejected when trying to spawn on codex@site-a under owner_only.
    let dave_denied = http
        .post(format!("{url_b}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "name": "dave-remote-denied",
            "workerAddress": worker_a.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_denied.status(), StatusCode::FORBIDDEN);

    // 5. Bob sets site-b's localPolicy to allow_global -> Dave spawns remote agent on site-a!
    let _ = http
        .patch(format!("{url_b}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .json(&json!({ "localPolicy": "allow_global" }))
        .send()
        .await
        .unwrap();

    let dave_spawn = http
        .post(format!("{url_b}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-dave")
        .json(&json!({
            "name": "dave-remote",
            "workerAddress": worker_a.as_canonical(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dave_spawn.status(), StatusCode::OK);
    let remote_agent: Value = dave_spawn.json().await.unwrap();
    assert_eq!(remote_agent["site"], "site-a");
    assert_eq!(remote_agent["accountSlotId"], json!(slot_id));
    let remote_agent_addr: Address = remote_agent["address"].as_str().unwrap().parse().unwrap();

    // 6. Dave on site-b submits a JobRequest to remote_agent@site-a: site-b stamps sponsored_by = bob@site-b
    //    and delivers via outbox to site-a, which admits the turn!
    let sub_res = engine_b
        .submit_message(
            &dave,
            SubmitMessageRequest {
                idempotency_key: None,
                to: vec![remote_agent_addr.clone()],
                cc: vec![],
                in_reply_to: None,
                references: vec![],
                expires_at: None,
                kind: MessageKind::JobRequest,
                payload: Payload {
                    text: "Run federated job".into(),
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
    let (sent, failed, _) = engine_b.flush_outbox_once().await.unwrap();
    assert!(sent >= 1 && failed == 0, "outbox flush failed: sent={sent} failed={failed}");

    let claimed_a: ClaimedTurn = http
        .post(format!("{url_a}/fed/v1/worker/claim"))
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
    assert_eq!(claimed_a.origin_message_id, sub_res.message_id);
    assert_eq!(claimed_a.account_slot_id.as_deref(), Some(slot_id.as_str()));

    // 7. Alice revokes share_control (`local_only`): site-b's mirrored slot is deleted immediately,
    //    and site-a rejects further cross-site requests from Dave!
    let revoke_a = http
        .patch(format!("{url_a}/fed/v1/studio/worker-accounts/{slot_id}"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "externalPolicy": "local_only" }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_a.status(), StatusCode::OK);

    let b_slots_revoked: Value = http
        .get(format!("{url_b}/fed/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-bob")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(b_slots_revoked.as_array().unwrap().is_empty());

    // Direct access check on site-a for Dave (even with stale Bob sponsor) is now Rejected!
    let post_revoke = engine_a
        .evaluate_agent_access(
            &remote_agent_addr,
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
async fn unmeasured_balance_probe_preserves_measured_quota_and_worker_models_federate() {
    let (_dir_a, engine_a, url_a) = spawn_test_site("site-a", vec!["alice@site-a~*".into()]).await;
    let (_dir_b, engine_b, url_b) = spawn_test_site("site-b", vec!["bob@site-b~*".into()]).await;

    let worker_a = register_codex_worker(&engine_a).await;
    let _alice = engine_a
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    engine_a
        .grant_console_admin(&_alice.address.as_canonical())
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
        .upsert_directory_site(&engine_b.local_site_entry())
        .await
        .unwrap();
    engine_a
        .pin_and_verify_remote_site("site-b", None, None, &engine_b.public_key_b64())
        .await
        .unwrap();
    engine_b
        .upsert_directory_site(&engine_a.local_site_entry())
        .await
        .unwrap();
    engine_b
        .pin_and_verify_remote_site("site-a", None, None, &engine_a.public_key_b64())
        .await
        .unwrap();
    // Disable global cross-site Mail Gate holds so this test verifies slot-policy authorization.
    engine_a
        .update_studio_gate_policy(
            &_alice,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    engine_b
        .update_studio_gate_policy(
            &bob,
            chobits::federation::studio_store::UpdateGatePolicyReq {
                gate_cross_site: Some(false),
                ..Default::default()
            },
        )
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
        .post(format!("{url_a}/fed/v1/worker/accounts/balance"))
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
        .get(format!("{url_a}/fed/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(a_slots[0]["remainingPct"], json!(14.0));

    // 2. Delegate slot to Bob on site-b, then report real Codex models + efforts from worker on site-a.
    let patch_a = http
        .patch(format!("{url_a}/fed/v1/studio/worker-accounts/{slot_id}"))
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
        .post(format!("{url_a}/fed/v1/worker/models"))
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

    // Verify local site-a /fed/v1/studio/workers exposes real models & efforts.
    let a_workers: Value = http
        .get(format!("{url_a}/fed/v1/studio/workers"))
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

    // Verify remote site-b /fed/v1/studio/workers ALSO received the live model catalog via PeerSlotSync!
    let b_workers: Value = http
        .get(format!("{url_b}/fed/v1/studio/workers"))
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
}

#[tokio::test]
async fn e2e_external_http_worker_lease_auto_exposes_worker_resources_without_static_config() {
    let (_dir, engine, url) = spawn_test_site("site-ext", vec![]).await;
    let _alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let http = reqwest::Client::new();

    // Fresh site with zero supervised workers and zero service correspondents starts empty.
    let initial_workers: Value = http
        .get(format!("{url}/fed/v1/studio/workers"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(initial_workers.as_array().unwrap().is_empty());

    // External systemd workers (`codex-chan` and `agy-chan`) poll `/fed/v1/worker/claim`.
    for harness in ["codex", "agy"] {
        let resp = http
            .post(format!("{url}/fed/v1/worker/claim"))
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

    // Studio immediately sees both external workers without any static config!
    let workers: Value = http
        .get(format!("{url}/fed/v1/studio/workers"))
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
    assert!(arr.iter().any(|w| w["address"] == "agy@site-ext" && w["harness"] == "agy" && w["status"] == "online"));
    assert!(arr.iter().any(|w| w["address"] == "codex@site-ext" && w["harness"] == "codex" && w["status"] == "online"));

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

    let spawn_res = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "workerAddress": "codex@site-ext",
            "name": "builder",
            "displayName": "Builder"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spawn_res.status(), StatusCode::OK);
}

#[tokio::test]
async fn prefetch_loading_unavailable_recovery_and_mention_gating() {
    let (_dir, engine, url) = spawn_test_site("site-pf", vec![]).await;
    let alice = engine
        .ensure_human_user("idp", "sub-alice", "alice", "Alice")
        .await
        .unwrap();
    let worker_addr = Address::new("agy", "site-pf").unwrap();
    engine
        .register_correspondent(
            &worker_addr,
            CorrespondentKind::Service,
            "Local agy worker",
            json!({ "harness": "agy", "acl": { "sharable": true } }),
            true,
            false,
        )
        .await
        .unwrap();
    let http = reqwest::Client::new();

    // 1. Start Web CLI login session and complete it in `loading` state (pre-fetch phase).
    let sess: Value = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/login-sessions"))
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
        .post(format!("{url}/fed/v1/worker/accounts/login/{login_id}/complete"))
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
        .get(format!("{url}/fed/v1/studio/worker-accounts"))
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
        .get(format!("{url}/fed/v1/studio/workers"))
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
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
            "workerAddress": worker_addr.as_canonical(),
            "accountSlotId": slot_id,
            "name": "agy-pf",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spawn_loading.status(), StatusCode::CONFLICT);

    // 4. Worker reports real models + ready balance (75.0%).
    http.post(format!("{url}/fed/v1/worker/models"))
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
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    http.post(format!("{url}/fed/v1/worker/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
                "remaining_pct": 75.0,
                "health": "ready",
                "quota_hint": "75% remaining",
                "measured": true,
            }]
        }))
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();

    // 5. Spawn agent on ready slot and verify identity readiness metadata.
    let agent: Value = http
        .post(format!("{url}/fed/v1/studio/agents"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({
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

    let ids = engine.list_studio_identities(None).await.unwrap();
    let agy_id = ids.iter().find(|i| i.address == agent_addr).unwrap();
    assert!(agy_id.ready_to_mention);
    assert_eq!(agy_id.readiness_state.as_deref(), Some("ready"));
    assert_eq!(agy_id.slot_health.as_deref(), Some("ready"));
    assert_eq!(agy_id.slot_remaining_pct, Some(75.0));

    // 6. Simulate timeout -> `unavailable` with `measured: false` (must NOT eject slot or clobber 75.0%).
    http.post(format!("{url}/fed/v1/worker/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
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

    // 7. Verify slot preserved with 75.0% and timeout error hint.
    let slots_unavail: Value = http
        .get(format!("{url}/fed/v1/studio/worker-accounts"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(slots_unavail[0]["health"], "unavailable");
    assert_eq!(slots_unavail[0]["remainingPct"], json!(75.0));
    assert!(
        slots_unavail[0]["quotaHint"]
            .as_str()
            .unwrap()
            .contains("Timed out waiting for agy interactive prompt")
    );

    // 8. Agent is now unready & explicit @mention returns 409 Conflict.
    let ids_unavail = engine.list_studio_identities(None).await.unwrap();
    let agy_unavail = ids_unavail.iter().find(|i| i.address == agent_addr).unwrap();
    assert!(!agy_unavail.ready_to_mention);
    assert_eq!(agy_unavail.readiness_state.as_deref(), Some("unavailable"));

    let th = engine
        .create_studio_thread(
            &alice,
            chobits::federation::studio_store::CreateThreadReq {
                title: "Readiness gate".into(),
                prompt: "initial post without mention".into(),
                project_id: None,
                summary_agent: None,
                spawn_agent: None,
            },
        )
        .await
        .unwrap();

    let blocked_post = http
        .post(format!("{url}/fed/v1/threads/{}/posts", th.id))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{agent_addr} hello") }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_post.status(), StatusCode::CONFLICT);

    // 9. Admin triggers manual Recheck -> worker receives ProbeSlot command.
    let probe_res = http
        .post(format!("{url}/fed/v1/studio/worker-accounts/{slot_id}/probe"))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .send()
        .await
        .unwrap();
    assert_eq!(probe_res.status(), StatusCode::OK);

    let polled: Value = http
        .post(format!("{url}/fed/v1/worker/accounts/poll"))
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

    // 10. Worker recovers to ready with measured 72.0% and quota_hint=None -> stale error cleared & mention succeeds.
    http.post(format!("{url}/fed/v1/worker/accounts/balance"))
        .bearer_auth(WORKER_TOKEN)
        .json(&json!({
            "harness": "agy",
            "reports": [{
                "slot_id": slot_id,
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
        .get(format!("{url}/fed/v1/studio/worker-accounts"))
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

    let ids_ready = engine.list_studio_identities(None).await.unwrap();
    let agy_ready = ids_ready.iter().find(|i| i.address == agent_addr).unwrap();
    assert!(agy_ready.ready_to_mention);
    assert_eq!(agy_ready.readiness_state.as_deref(), Some("ready"));
    assert_eq!(agy_ready.slot_remaining_pct, Some(72.0));

    let ok_post = http
        .post(format!("{url}/fed/v1/threads/{}/posts", th.id))
        .header("x-auth-issuer", "idp")
        .header("x-auth-subject", "sub-alice")
        .json(&json!({ "body": format!("@{agent_addr} hello again") }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_post.status(), StatusCode::OK);
}
