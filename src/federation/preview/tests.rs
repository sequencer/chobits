use super::*;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use tower::ServiceExt;

fn registry(state: &Path) -> PreviewManager {
    let plugins = ["web", "lefdef", "offshape"].map(|name| {
        json!({
            "directory":Path::new(env!("CARGO_MANIFEST_DIR")).join("preview-plugins").join(name)
        })
    });
    PreviewManager::new(
        serde_json::from_value(json!({
            "domain":"preview.example.test","studio_origin":"https://studio.example.test",
            "listen_addr":"127.0.0.1:8790","plugins":plugins,
        }))
        .unwrap(),
        state,
    )
    .unwrap()
}

async fn site(state: &Path) -> (FederationEngine, Actor, Actor, String) {
    let mut engine = FederationEngine::open(
        super::super::SiteConfig::builder()
            .site_id("test")
            .endpoint("http://localhost")
            .database_url("sqlite::memory:")
            .worker_token(Some("test-worker".into()))
            .state_dir(Some(state.into()))
            .build(),
    )
    .await
    .unwrap();
    engine.previews = Some(Arc::new(registry(state)));
    let owner = engine
        .ensure_human_user("idp", "owner", "owner", "Owner")
        .await
        .unwrap();
    engine
        .grant_console_admin(&owner.address.as_canonical())
        .await
        .unwrap();
    let outsider = engine
        .ensure_human_user("idp", "outsider", "outsider", "Outsider")
        .await
        .unwrap();
    let thread = engine
        .create_studio_thread(
            &owner,
            serde_json::from_value(json!({"title":"Review","body":"Test"})).unwrap(),
        )
        .await
        .unwrap();
    (
        engine,
        owner,
        outsider,
        thread["id"].as_str().unwrap().to_owned(),
    )
}

#[tokio::test]
async fn admin_allowlist_persists_and_launch_requires_workspace_access() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, owner, outsider, thread) = site(dir.path()).await;
    let update = |actor| {
        configure(
            State(engine.clone()),
            Extension(actor),
            Route("web".into()),
            Json(Enable { enabled: true }),
        )
    };
    let launch = |actor| {
        start(
            State(engine.clone()),
            Extension(actor),
            Route(thread.clone()),
            Json(Launch {
                name: "UI".into(),
                plugin: "web".into(),
                inputs: BTreeMap::new(),
            }),
        )
    };
    assert_eq!(
        catalog(State(engine.clone()), Extension(outsider.clone()))
            .await
            .unwrap()
            .0["plugins"],
        json!([])
    );
    assert!(matches!(
        launch(owner.clone()).await,
        Err(FedError::NotFound(_))
    ));
    assert!(matches!(
        update(outsider.clone()).await,
        Err(FedError::Forbidden(_))
    ));
    let _ = update(owner.clone()).await.unwrap();
    assert!(
        registry(dir.path())
            .runtime
            .lock()
            .unwrap()
            .enabled
            .contains("web")
    );
    assert!(matches!(
        launch(outsider).await,
        Err(FedError::Forbidden(_))
    ));
    sqlx::query("UPDATE threads SET status='closed'")
        .execute(engine.db.pool())
        .await
        .unwrap();
    assert!(matches!(launch(owner).await, Err(FedError::Forbidden(_))));
}

#[tokio::test]
async fn file_inputs_include_large_files_but_exclude_links_and_escape_paths() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let m = registry(dir.path());
    let key = Uuid::new_v4().to_string();
    let ws = dir.path().join(&key);
    std::fs::create_dir(&ws).unwrap();
    std::fs::File::create(ws.join("top.def"))
        .unwrap()
        .set_len(2_000_000)
        .unwrap();
    symlink("/etc/passwd", ws.join("link.def")).unwrap();
    assert_eq!(
        super::super::workspace_fs::list_workspace_paths(dir.path(), &key)
            .await
            .unwrap(),
        vec!["top.def"]
    );
    let files = |name: &str| {
        m.plugins["lefdef"].inputs(&ws, BTreeMap::from([("files".into(), json!([name]))]))
    };
    assert!(files("top.def").is_ok());
    for bad in [
        "link.def",
        "../top.def",
        "/top.def",
        "missing.def",
        "top.py",
    ] {
        assert!(files(bad).is_err());
    }
    assert!(
        m.plugins["web"]
            .inputs(&ws, BTreeMap::from([("directory".into(), json!(".."))]))
            .is_err()
    );
    assert!(
        m.plugins["offshape"]
            .inputs(&ws, BTreeMap::from([("command".into(), json!("custom"))]))
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires Linux user namespaces, bubblewrap and python3"]
async fn isolated_server_requires_one_time_ticket_and_stops_on_disable() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, owner, _, thread) = site(dir.path()).await;
    let m = manager(&engine).unwrap();
    m.set_enabled("web", true).unwrap();
    let gateway = m.gateway(engine.clone());
    let launch = Launch {
        name: "Server".into(),
        plugin: "web".into(),
        inputs: BTreeMap::from([(
            "command".into(),
            json!(
                "test ! -e /workspace/../site.db && echo ready > index.html && python3 -m http.server 4173"
            ),
        )]),
    };
    let result = start(
        State(engine.clone()),
        Extension(owner.clone()),
        Route(thread.clone()),
        Json(launch),
    )
    .await
    .unwrap();
    let id = result["id"].as_str().unwrap().to_owned();
    let result = ticket(
        State(engine.clone()),
        Extension(owner),
        Route((thread, id.clone())),
        Json(json!({})),
    )
    .await
    .unwrap();
    let host = format!("{id}.preview.example.test");
    let get = |cookie: &str| {
        gateway.clone().oneshot(
            Request::get("/")
                .header(header::HOST, &host)
                .header(header::COOKIE, cookie)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let redeem = |origin: &str| {
        gateway.clone().oneshot(
            Request::post("/__chobits/session")
                .header(header::HOST, &host)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header(header::ORIGIN, origin)
                .body(Body::from(format!(
                    "ticket={}",
                    result["ticket"].as_str().unwrap()
                )))
                .unwrap(),
        )
    };
    assert_eq!(get("").await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        redeem("https://outsider.test").await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let response = redeem(&m.studio_origin).await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        redeem(&m.studio_origin).await.unwrap().status(),
        StatusCode::NOT_FOUND
    );
    let cookie = response.headers()[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let response = get(cookie).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        axum::body::to_bytes(response.into_body(), 128)
            .await
            .unwrap(),
        "ready\n"
    );
    m.set_enabled("web", false).unwrap();
    assert_eq!(get(cookie).await.unwrap().status(), StatusCode::NOT_FOUND);
    engine.mark_shutting_down();
}

#[test]
fn browser_writes_must_come_from_studio() {
    let dir = tempfile::tempdir().unwrap();
    let m = registry(dir.path());
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("origin", "https://studio.example.test".parse().unwrap());
    assert!(m.permits_studio_mutation(&headers));
    headers.insert(
        "origin",
        "https://app.preview.example.test".parse().unwrap(),
    );
    assert!(!m.permits_studio_mutation(&headers));
    headers.remove("origin");
    headers.insert("sec-fetch-site", "same-site".parse().unwrap());
    assert!(!m.permits_studio_mutation(&headers));
}
