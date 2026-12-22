use axum::{
    Router,
    body::{Body, to_bytes},
    http::Request,
};
use misakas::federation::{
    FederationEngine, SiteConfig,
    http::local_routes,
};
use serde_json::{Value, json};
use tower::ServiceExt;
use uuid::Uuid;

const LIST: &str = "/fed/v1/studio/harnesses";
const ITEM: &str = "/fed/v1/studio/harnesses/agy-team";
const PULSE: &str = "/fed/v1/worker/harness";
const TOKEN: &str = "test-control";

async fn call(app: &Router, url: &str, identity: &str, body: Value, expected: u16) -> Value {
    let mut req = Request::builder()
        .uri(url)
        .method(if body.is_null() { "GET" } else { "POST" })
        .header("content-type", "application/json");
    if identity == "worker" {
        req = req.header("authorization", format!("Bearer {TOKEN}"));
    } else if identity != "none" {
        req = req
            .header("x-misakas-proxy-token", "proxy-secret")
            .header("x-auth-issuer", "idp")
            .header("x-auth-subject", identity)
            .header("x-studio-action", "1");
    }
    let res = app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(res.status().as_u16(), expected, "{identity} {url}");
    if expected == 200 {
        assert_eq!(res.headers()["cache-control"], "private, no-store");
    }
    let bytes = to_bytes(res.into_body(), 16384).await.unwrap();
    serde_json::from_slice(&bytes).unwrap_or(Value::Null)
}

#[tokio::test]
async fn site_login_is_ephemeral_scoped_and_fenced() {
    let temp = tempfile::tempdir().unwrap();
    let cfg = SiteConfig::builder()
        .site_id("alpha")
        .mode(super::DeploymentMode::Federation)
        .auth_proxy_token(Some("proxy-secret".into()))
        .spiffe_svid(Some(super::write_test_spiffe_pem(temp.path(), "alpha", 2)))
        .spiffe_trust_domains(vec!["misakas.test".into()])
        .endpoint("http://127.0.0.1:9876")
        .database_url(temp.path().join("site.db").to_string_lossy().to_string())
        .state_dir(Some(temp.path().into()))
        .key_path(Some(temp.path().join("key")))
        .admins(vec!["owner@alpha~*".into(), "admin@alpha~*".into()])
        .worker_token(Some(TOKEN.into()))
        .build();
    let site = FederationEngine::open(cfg.clone()).await.unwrap();
    for name in ["owner", "admin", "user"] {
        site.ensure_human_user("idp", name, name, name)
            .await
            .unwrap();
    }
    let human = local_routes(site.clone());
    let worker = local_routes(site.clone());
    let mut pulse = json!({"kind":"agy","worker":"w-agy","instance":Uuid::new_v4(),"harness":"agy-team",
        "active":0,"auth":"signedOut","applied":0});
    call(&worker, LIST, "worker", Value::Null, 401).await;
    call(&human, PULSE, "owner", pulse.clone(), 401).await;
    call(&human, LIST, "user", Value::Null, 403).await;
    call(&worker, PULSE, "none", pulse.clone(), 401).await;
    call(&worker, PULSE, "worker", pulse.clone(), 200).await;
    let save = json!({"op":"save","revision":0,"settings":{"paused":true,"model":"model-a","concurrency":3,"agyAgent":"planner"}});
    call(&human, ITEM, "user", save.clone(), 403).await;
    for bad in [
        json!({"token":"no"}),
        json!({"concurrency":0}),
        json!({"profile":"other"}),
        json!({"model":"--unsafe"}),
    ] {
        call(
            &human,
            ITEM,
            "owner",
            json!({"op":"save","revision":0,"settings":bad}),
            400,
        )
        .await;
    }
    call(&human, ITEM, "owner", save.clone(), 200).await;
    call(&human, ITEM, "owner", save, 409).await;
    let login = call(&human, ITEM, "owner", json!({"op":"login"}), 200).await;
    let id = &login["job"]["id"];
    call(&human, ITEM, "admin", json!({"op":"login"}), 409).await;
    let mut impostor = pulse.clone();
    impostor["instance"] = json!(Uuid::new_v4());
    call(&worker, PULSE, "worker", impostor, 409).await;
    let next = call(&worker, PULSE, "worker", pulse.clone(), 200).await;
    assert_eq!(next["command"]["id"], *id);
    assert_eq!(next["settings"]["model"], "model-a");
    pulse["progress"] = json!({"id":id,"phase":"waiting","url":"https://accounts.google.com.example.org/o/oauth2/auth"});
    call(&worker, PULSE, "worker", pulse.clone(), 400).await;
    pulse["progress"]["url"] = json!("https://accounts.google.com/o/oauth2/auth?state=sample");
    call(&worker, PULSE, "worker", pulse.clone(), 200).await;
    let mine = call(&human, LIST, "owner", Value::Null, 200).await;
    assert_eq!(mine["items"][0]["job"]["url"], pulse["progress"]["url"]);
    let theirs = call(&human, LIST, "admin", Value::Null, 200).await;
    assert!(theirs["items"][0]["job"].is_null());
    let submit = json!({"op":"submit","id":id,"code":"test-once"});
    call(&human, ITEM, "admin", submit.clone(), 409).await;
    let ack = call(&human, ITEM, "owner", submit.clone(), 200).await;
    assert!(!ack.to_string().contains("test-once"));
    call(&human, ITEM, "owner", submit, 400).await;
    let next = call(&worker, PULSE, "worker", pulse.clone(), 200).await;
    assert_eq!(next["command"]["code"], "test-once");
    let again = call(&worker, PULSE, "worker", pulse.clone(), 200).await;
    assert!(again["command"]["code"].is_null());
    call(&human, ITEM, "owner", json!({"op":"cancel","id":id}), 200).await;
    assert!(call(&worker, PULSE, "worker", pulse.clone(), 200).await["command"].is_null());
    call(&human, ITEM, "owner", json!({"op":"login"}), 200).await;
    drop((worker, human, site));
    let new_worker = local_routes(FederationEngine::open(cfg).await.unwrap());
    let after = call(&new_worker, PULSE, "worker", pulse, 200).await;
    assert!(after["command"].is_null());
    assert_eq!(after["revision"], 1);
    assert_eq!(after["settings"]["paused"], true);
}
