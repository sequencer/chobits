use super::*;
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use tower::ServiceExt;

use crate::federation::internal_rpc::{
    HttpWorkspaceClient, InternalCoreCallbackClient, InternalRpcBudgets, core_internal_routes,
};
use crate::federation::service_boundaries::UnavailableShareService;
use crate::spiffe::{
    internal_pki::generate_in_memory_internal_bundle, spawn_axum_with_internal_loopback_mtls,
};
use aigis::{
    internal_rpc::{WorkspaceInternalState, workspace_internal_routes},
    preview::{PreviewManager, RemotePreviewAccessChecker},
    workspace_service::LocalWorkspaceService,
};
use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};
use tokio::net::TcpListener;
async fn site(state: &Path) -> (FederationEngine, Actor, Actor, String, Router) {
    let plugins = ["web", "lefdef", "offshape"].map(|name| {
        json!({
            "directory":Path::new(env!("CARGO_MANIFEST_DIR")).join("preview-plugins").join(name)
        })
    });
    let manager = PreviewManager::from_workspace_config(
        &serde_json::from_value(json!({
            "domain":"preview.example.test","studio_origin":"https://studio.example.test",
            "plugins":plugins,
        }))
        .unwrap(),
        Some(state),
        state.join("workspaces"),
    )
    .unwrap()
    .unwrap();
    let (core, _, ws) = generate_in_memory_internal_bundle("test", "chobits.local");
    let domains = vec!["chobits.local".to_owned()];
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let core_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Arc::new(
        HttpWorkspaceClient::new(
            ws_listener.local_addr().unwrap(),
            "test",
            &core,
            InternalRpcBudgets::default(),
        )
        .unwrap(),
    );
    let callback =
        InternalCoreCallbackClient::new(core_listener.local_addr().unwrap(), "test", &ws).unwrap();
    let workspace = LocalWorkspaceService::new_with_auto_create(state.join("workspaces"), true)
        .unwrap()
        .with_previews(Some(manager.clone()));
    let router = workspace_internal_routes(
        WorkspaceInternalState {
            workspace: Arc::new(workspace),
            site_id: "test".into(),
            max_upload_bytes: 512,
        },
        domains.clone(),
    );
    spawn_axum_with_internal_loopback_mtls(ws_listener, router, ws.svid, domains.clone()).unwrap();
    let mut engine = FederationEngine::open_with_services(
        super::super::SiteConfig::builder()
            .site_id("test")
            .endpoint("http://localhost")
            .database_url("sqlite::memory:")
            .worker_token(Some("test-worker".into()))
            .state_dir(Some(state.into()))
            .workspaces_dir(Some(state.join("workspaces")))
            .build(),
        client.clone(),
        Arc::new(UnavailableShareService),
    )
    .await
    .unwrap();
    engine.workspace_rpc = Some(client);
    let router = core_internal_routes(engine.clone(), domains.clone());
    spawn_axum_with_internal_loopback_mtls(core_listener, router, core.svid, domains).unwrap();
    let gateway = PreviewManager::gateway_router_with_checker(
        manager,
        Arc::new(RemotePreviewAccessChecker::new(
            callback,
            Arc::new(AtomicBool::new(false)),
        )),
    );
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
        gateway,
    )
}

#[tokio::test]
async fn admin_allowlist_persists_and_launch_requires_workspace_access() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, owner, outsider, thread, _) = site(dir.path()).await;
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
    assert!(engine.is_preview_plugin_enabled("web").await.unwrap());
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
async fn preview_launch_failure_is_not_reported_as_aigis_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let (mut engine, owner, _, thread, _) = site(dir.path()).await;
    engine
        .set_preview_plugin_enabled("web", true)
        .await
        .unwrap();
    let err = start(
        State(engine.clone()),
        Extension(owner.clone()),
        Route(thread),
        Json(Launch {
            name: "Broken".into(),
            plugin: "web".into(),
            inputs: BTreeMap::from([("command".into(), json!("exit 1"))]),
        }),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status_code(), 503);
    assert!(
        !err.is_aigis_unavailable(),
        "preview launch failure must not be tagged aigis_unavailable: {err:?}"
    );
    assert!(err.into_error_envelope().details.is_none());

    // Genuine Aigis RPC transport outage still reports `aigis_unavailable`.
    let closed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let closed_addr = closed_listener.local_addr().unwrap();
    drop(closed_listener);
    let (core, _, _) = generate_in_memory_internal_bundle("test", "chobits.local");
    engine.workspace_rpc = Some(Arc::new(
        HttpWorkspaceClient::new(closed_addr, "test", &core, InternalRpcBudgets::default())
            .unwrap(),
    ));
    let outage_err = catalog(State(engine), Extension(owner)).await.unwrap_err();
    assert!(
        outage_err.is_aigis_unavailable(),
        "expected aigis_unavailable on unreachable Aigis RPC, got: {outage_err:?}"
    );
}

#[tokio::test]
#[ignore = "requires Linux user namespaces, bubblewrap and python3"]
async fn isolated_server_requires_one_time_ticket_and_stops_on_disable() {
    let dir = tempfile::tempdir().unwrap();
    let (engine, owner, _, thread, gateway) = site(dir.path()).await;
    engine
        .set_preview_plugin_enabled("web", true)
        .await
        .unwrap();
    let fail_err = start(
        State(engine.clone()),
        Extension(owner.clone()),
        Route(thread.clone()),
        Json(Launch {
            name: "Failing".into(),
            plugin: "web".into(),
            inputs: BTreeMap::from([("command".into(), json!("exit 1"))]),
        }),
    )
    .await
    .unwrap_err();
    assert!(!fail_err.is_aigis_unavailable());
    assert_eq!(
        fail_err.into_error_envelope().error,
        "Preview exited during startup. Check the command, installed tools and workspace dependencies."
    );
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
    let response = redeem("https://studio.example.test").await.unwrap();
    assert_eq!(response.status(), StatusCode::SEE_OTHER);
    assert_eq!(
        redeem("https://studio.example.test")
            .await
            .unwrap()
            .status(),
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
    engine
        .set_preview_plugin_enabled("web", false)
        .await
        .unwrap();
    assert_eq!(get(cookie).await.unwrap().status(), StatusCode::NOT_FOUND);
    engine.mark_shutting_down();
}

#[test]
fn browser_writes_must_come_from_studio() {
    let origin = "https://studio.example.test";
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("origin", origin.parse().unwrap());
    assert!(permits_studio_mutation(origin, &headers));
    headers.insert(
        "origin",
        "https://app.preview.example.test".parse().unwrap(),
    );
    assert!(!permits_studio_mutation(origin, &headers));
    headers.remove("origin");
    headers.insert("sec-fetch-site", "same-site".parse().unwrap());
    assert!(!permits_studio_mutation(origin, &headers));
}
