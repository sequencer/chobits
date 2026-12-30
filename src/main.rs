use anyhow::{Context, Result};
use axum::Router;
use axum::extract::{DefaultBodyLimit, Request};
use axum::http::{HeaderValue, header};
use axum::middleware::{self, Next};
use axum::response::Response;
use chobits::cli::{
    Cli, CliCommand, run_blobs_command, run_config_command, run_peer_command, run_person_command,
    run_status_command,
};
use chobits::config::{AuthGateway, Settings};
use chobits::federation::internal_rpc::{
    HttpShareClient, HttpWorkspaceClient, InternalRpcBudgets, core_internal_routes,
};
use chobits::federation::service_boundaries::{
    DisabledWorkspaceService, ShareService, WorkspaceService,
};
use chobits::spiffe::{
    SpiffeTransport,
    internal_pki::{configured_internal_mtls, load_or_provision_internal_mtls},
    serve_axum_with_internal_loopback_mtls_until,
};
use clap::Parser;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tower_http::services::{ServeDir, ServeFile};

fn resolve_studio_dist(explicit: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    match explicit {
        Some(raw) => {
            let dist = PathBuf::from(raw);
            let index = dist.join("index.html");
            if index.is_file() {
                Some((dist, index))
            } else {
                tracing::warn!(
                    index = %index.display(),
                    "Explicit Studio dist missing index.html"
                );
                None
            }
        }
        None => {
            let dist = PathBuf::from("studio/dist");
            let index = dist.join("index.html");
            index.is_file().then_some((dist, index))
        }
    }
}

/// Serve the built Studio SPA. Files under `/assets` are content-hashed: cache them forever and
/// 404 when missing. Everything else falls back to `index.html` and is never cached: Nix store
/// paths share one 1970 mtime, so revalidating by date would pin browsers to an old build.
fn studio_static_routes(dist: &Path, index: &Path) -> Router {
    Router::new()
        .nest_service("/assets", ServeDir::new(dist.join("assets")))
        .fallback_service(ServeDir::new(dist).fallback(ServeFile::new(index)))
        .layer(middleware::from_fn(studio_cache_headers))
}

async fn studio_cache_headers(mut req: Request, next: Next) -> Response {
    let hashed = req.uri().path().starts_with("/assets/");
    if !hashed {
        req.headers_mut().remove(header::IF_MODIFIED_SINCE);
    }
    let mut resp = next.run(req).await;
    let ok = resp.status().is_success();
    let headers = resp.headers_mut();
    if !hashed {
        headers.remove(header::LAST_MODIFIED);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(if hashed && ok {
            "public, max-age=31536000, immutable"
        } else {
            "no-store"
        }),
    );
    resp
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().into_command() {
        CliCommand::Config(cmd) => {
            run_config_command(
                cmd,
                &mut std::io::stdin().lock(),
                &mut std::io::stdout().lock(),
            )?;
            return Ok(());
        }
        CliCommand::Person(cmd) => {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            run_person_command(cmd, &mut reader, &mut writer).await?;
            return Ok(());
        }
        CliCommand::Peer(cmd) => {
            run_peer_command(cmd).await?;
            return Ok(());
        }
        CliCommand::Blobs(cmd) => {
            run_blobs_command(cmd).await?;
            return Ok(());
        }
        CliCommand::Status(args) => {
            run_status_command(args).await?;
            return Ok(());
        }
        CliCommand::Serve(serve_args) => {
            run_serve(serve_args).await?;
        }
    }
    Ok(())
}

async fn run_serve(serve_args: chobits::cli::ServeArgs) -> Result<()> {
    let mut config = Settings::load_from_path(serve_args.config.as_deref())?;
    config.apply_auth_gateway(
        serve_args.auth_gateway_socket,
        serve_args.auth_gateway_listen,
        serve_args.trusted_auth_gateway,
        serve_args.no_auth_gateway,
    )?;
    config.apply_cli_serve_overrides(
        serve_args.listen.as_deref(),
        serve_args.admin_socket.as_deref(),
        serve_args.no_admin_socket,
        serve_args.state_dir.as_deref(),
        serve_args.runtime_dir.as_deref(),
        serve_args.site_id.as_deref(),
    );

    chobits::init_logging(config.log_filter())?;

    let site = config.site()?;
    site.validate_worker_token()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    if site.peer_listen_addr.is_some() && transport.svid.is_none() {
        anyhow::bail!(
            "site.federation.listen_addr requires an active SPIFFE X.509-SVID transport (§2.3)"
        );
    }
    if serve_args.check {
        configured_internal_mtls(&site.internal, &site.site_id, "core", &transport)?;
        println!("Site {} configuration OK", site.site_id);
        return Ok(());
    }
    std::fs::create_dir_all(&site.state_dir)
        .with_context(|| format!("Creating state directory {}", site.state_dir.display()))?;

    let local_listener = tokio::net::TcpListener::bind(site.listen_addr).await?;
    let local_addr = local_listener.local_addr()?;

    let peer_listener = if let Some(addr) = site.peer_listen_addr {
        Some(tokio::net::TcpListener::bind(addr).await?)
    } else {
        None
    };
    let peer_local_addr = match &peer_listener {
        Some(listener) => Some(listener.local_addr()?),
        None => None,
    };

    let endpoint_addr = peer_local_addr.unwrap_or(local_addr);
    let site_cfg = chobits::federation::SiteConfig::from_settings(&site, endpoint_addr, &transport);

    let (engine, internal_listener, mtls) = {
        let mtls = load_or_provision_internal_mtls(
            &site.internal,
            &site.site_id,
            "core",
            &transport,
            &site.state_dir,
        )?;
        let budgets = InternalRpcBudgets::default();
        let share_client: Arc<dyn ShareService> = Arc::new(HttpShareClient::new(
            site.babylon.internal_listen_addr,
            &site.site_id,
            &mtls,
            budgets.clone(),
        )?);
        let (workspace_client, workspace_rpc): (
            Arc<dyn WorkspaceService>,
            Option<Arc<HttpWorkspaceClient>>,
        ) = if site.aigis.enabled {
            let client = Arc::new(HttpWorkspaceClient::new(
                site.aigis.internal_listen_addr,
                &site.site_id,
                &mtls,
                budgets,
            )?);
            (client.clone() as Arc<dyn WorkspaceService>, Some(client))
        } else {
            (Arc::new(DisabledWorkspaceService), None)
        };
        let mut eng = chobits::federation::FederationEngine::open_with_services(
            site_cfg,
            workspace_client,
            share_client,
        )
        .await?;
        eng.workspace_rpc = workspace_rpc;
        let internal_listener =
            tokio::net::TcpListener::bind(site.internal.core_listen_addr).await?;
        (eng, internal_listener, mtls)
    };
    let _bg = engine.spawn_background_tasks();

    let (srv_shutdown_tx, srv_shutdown_rx) = tokio::sync::watch::channel(false);
    let shutdown_engine = engine.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        shutdown_engine.mark_shutting_down();
        let _ = srv_shutdown_tx.send(true);
    });

    let internal_engine = engine.clone();
    let internal_shutdown = srv_shutdown_rx.clone();
    let internal_cb_fut = async move {
        let app = core_internal_routes(internal_engine, vec![mtls.trust_domain.clone()]);
        serve_axum_with_internal_loopback_mtls_until(
            internal_listener,
            app,
            mtls.svid,
            vec![mtls.trust_domain],
            internal_shutdown,
        )
        .await?;
        Ok::<(), anyhow::Error>(())
    };

    let worker_agent_app = chobits::federation::http::worker_agent_routes(engine.clone())
        .layer(DefaultBodyLimit::max(site.max_body_bytes));
    let admin_console_app = chobits::federation::http::admin_console_routes(engine.clone())
        .layer(DefaultBodyLimit::max(site.max_body_bytes));

    // Bind the selected listener before announcing readiness. Headless sites
    // skip both Studio asset discovery and construction of the human routes.
    let gateway_app = || {
        let dist = resolve_studio_dist(site.studio_dist.as_deref());
        let app = chobits::federation::http::auth_gateway_routes(engine.clone())
            .merge(local_ui_support_routes(dist.is_none()))
            .layer(DefaultBodyLimit::max(site.max_body_bytes));
        match dist {
            Some((dir, index)) => app.fallback_service(studio_static_routes(&dir, &index)),
            None => app,
        }
    };
    let gateway_shutdown = srv_shutdown_rx.clone();
    let gateway_fut: std::pin::Pin<Box<dyn Future<Output = Result<()>> + Send>> =
        match &site.auth_gateway {
            AuthGateway::Disabled => Box::pin(std::future::ready(Ok(()))),
            AuthGateway::Tcp {
                listen_addr,
                trusted_ips,
            } => {
                let listener = tokio::net::TcpListener::bind(listen_addr)
                    .await
                    .with_context(|| format!("Binding TCP auth gateway at {listen_addr}"))?;
                let app = chobits::federation::http::restrict_gateway_peers(
                    gateway_app(),
                    trusted_ips.clone(),
                );
                Box::pin(serve_axum_connect_info_until(
                    listener,
                    app,
                    gateway_shutdown,
                ))
            }
            #[cfg(unix)]
            AuthGateway::Unix { socket_path } => {
                let listener = bind_unix_socket_with_mode(socket_path, 0o750, 0o660)?;
                Box::pin(serve_axum_unix_until(
                    listener,
                    gateway_app(),
                    gateway_shutdown,
                ))
            }
            #[cfg(not(unix))]
            AuthGateway::Unix { .. } => {
                anyhow::bail!("Unix auth gateway sockets are unsupported on this platform")
            }
        };

    #[cfg(unix)]
    let admin_unix_listener = if site.enable_admin_socket {
        Some(bind_unix_socket_with_mode(
            &site.admin_socket,
            0o750,
            0o600,
        )?)
    } else {
        None
    };

    #[cfg(unix)]
    let admin_unix_fut = async {
        if let Some(listener) = admin_unix_listener {
            serve_axum_unix_until(listener, admin_console_app, srv_shutdown_rx.clone()).await
        } else {
            Ok(())
        }
    };
    #[cfg(not(unix))]
    let admin_unix_fut = async {
        let _ = admin_console_app;
        Ok::<(), anyhow::Error>(())
    };

    tracing::info!(site = engine.site_id(), "Federation site ready");
    match (peer_listener, peer_local_addr, transport.svid) {
        (Some(peer_listener), Some(peer_addr), Some(svid)) => {
            let peer_app = chobits::federation::http::peer_routes(engine)
                .layer(DefaultBodyLimit::max(site.max_body_bytes));
            tracing::info!(
                worker_address = %local_addr,
                auth_gateway = ?site.auth_gateway,
                admin_socket = %if site.enable_admin_socket { site.admin_socket.display().to_string() } else { "disabled".to_owned() },
                peer_address = %peer_addr,
                spiffe_id = %svid.current_spiffe_id(),
                "Site listening (console admin + worker/agent HTTP + peer SPIFFE mTLS)"
            );
            let mut m_rx = srv_shutdown_rx.clone();
            tokio::try_join!(
                gateway_fut,
                internal_cb_fut,
                admin_unix_fut,
                serve_axum_connect_info_until(
                    local_listener,
                    worker_agent_app,
                    srv_shutdown_rx.clone()
                ),
                async move {
                    tokio::select! {
                        res = chobits::spiffe::serve_axum_with_spiffe_mtls(
                            peer_listener,
                            peer_app,
                            svid,
                            transport.domains,
                            false,
                        ) => res,
                        _ = wait_watch(&mut m_rx) => Ok(()),
                    }
                },
            )?;
        }
        _ => {
            tracing::info!(
                worker_address = %local_addr,
                auth_gateway = ?site.auth_gateway,
                admin_socket = %if site.enable_admin_socket { site.admin_socket.display().to_string() } else { "disabled".to_owned() },
                protocol = "http",
                "Site listening (console admin + worker/agent HTTP; peer mTLS inactive)"
            );
            tokio::try_join!(
                gateway_fut,
                internal_cb_fut,
                admin_unix_fut,
                serve_axum_connect_info_until(
                    local_listener,
                    worker_agent_app,
                    srv_shutdown_rx.clone()
                ),
            )?;
        }
    }

    #[cfg(unix)]
    if let AuthGateway::Unix { socket_path } = &site.auth_gateway {
        cleanup_unix_socket(socket_path);
    }
    #[cfg(unix)]
    if site.enable_admin_socket {
        cleanup_unix_socket(&site.admin_socket);
    }

    Ok(())
}

#[cfg(unix)]
fn bind_unix_socket_with_mode(
    path: &Path,
    parent_mode: u32,
    socket_mode: u32,
) -> Result<tokio::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating socket directory {}", parent.display()))?;
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(parent_mode))
            .with_context(|| format!("Setting permissions on {}", parent.display()))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_socket() {
                std::fs::remove_file(path)
                    .with_context(|| format!("Removing stale Unix socket {}", path.display()))?;
            } else {
                anyhow::bail!(
                    "Refusing to overwrite non-socket path at {}",
                    path.display()
                );
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(err).with_context(|| format!("Inspecting socket {}", path.display()));
        }
    }
    let listener = tokio::net::UnixListener::bind(path)
        .with_context(|| format!("Binding Unix socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(socket_mode))
        .with_context(|| format!("Setting permissions on Unix socket {}", path.display()))?;
    Ok(listener)
}

#[cfg(unix)]
fn cleanup_unix_socket(path: &Path) {
    use std::os::unix::fs::FileTypeExt;
    if let Ok(meta) = std::fs::symlink_metadata(path)
        && meta.file_type().is_socket()
    {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(unix)]
async fn serve_axum_unix_until(
    listener: tokio::net::UnixListener,
    app: axum::Router,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let mut rx1 = shutdown_rx.clone();
    let mut rx2 = shutdown_rx;
    let mut serve = std::pin::pin!(std::future::IntoFuture::into_future(
        axum::serve(listener, app)
            .with_graceful_shutdown(async move { wait_watch(&mut rx1).await })
    ));
    tokio::select! {
        res = &mut serve => res.map_err(anyhow::Error::from),
        _ = wait_watch(&mut rx2) => {
            match tokio::time::timeout(std::time::Duration::from_secs(2), serve).await {
                Ok(res) => res.map_err(anyhow::Error::from),
                Err(_) => Ok(()),
            }
        }
    }
}

fn local_ui_support_routes(serve_unmounted_placeholder: bool) -> axum::Router {
    use axum::{
        Router,
        http::{StatusCode, header::CONTENT_TYPE},
        response::IntoResponse,
        routing::get,
    };
    async fn unmounted_studio_root() -> impl IntoResponse {
        (
            StatusCode::OK,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Chobits Studio — Chobits Console</title></head><body>Chobits Studio bundle not mounted; build studio/dist.</body></html>",
        )
    }
    let mut router = Router::new();
    if serve_unmounted_placeholder {
        router = router.route("/", get(unmounted_studio_root));
    }
    router
}

async fn wait_watch(rx: &mut tokio::sync::watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    while rx.changed().await.is_ok() {
        if *rx.borrow() {
            return;
        }
    }
}

async fn serve_axum_connect_info_until(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    shutdown_rx: tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let mut rx1 = shutdown_rx.clone();
    let mut rx2 = shutdown_rx;
    let svc = app.into_make_service_with_connect_info::<SocketAddr>();
    let mut serve = std::pin::pin!(std::future::IntoFuture::into_future(
        axum::serve(listener, svc)
            .with_graceful_shutdown(async move { wait_watch(&mut rx1).await })
    ));
    tokio::select! {
        res = &mut serve => res.map_err(anyhow::Error::from),
        _ = wait_watch(&mut rx2) => {
            match tokio::time::timeout(std::time::Duration::from_secs(2), serve).await {
                Ok(res) => res.map_err(anyhow::Error::from),
                Err(_) => Ok(()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{resolve_studio_dist, studio_static_routes};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    #[test]
    fn studio_dist_resolution_checks_index_html() {
        let root = std::env::temp_dir().join(format!("chobits-studio-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        assert!(resolve_studio_dist(Some(&root)).is_none());

        let index = root.join("index.html");
        std::fs::write(&index, "<!doctype html>").unwrap();
        assert_eq!(
            resolve_studio_dist(Some(&root)),
            Some((root.clone(), index))
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn studio_static_never_pins_an_old_build() {
        let root =
            std::env::temp_dir().join(format!("chobits-static-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("index.html"), "<!doctype html>").unwrap();
        std::fs::write(root.join("assets/app-12345678.js"), "1").unwrap();
        let app = studio_static_routes(&root, &root.join("index.html"));
        let get = async |path: &str| {
            let req = Request::get(path)
                .header("if-modified-since", "Fri, 01 Jan 2100 00:00:00 GMT")
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            let cache = resp.headers()["cache-control"].to_str().unwrap().to_owned();
            (resp.status(), cache)
        };
        for page in ["/", "/threads/th-1"] {
            assert_eq!(get(page).await, (StatusCode::OK, "no-store".to_owned()));
        }
        assert_eq!(
            get("/assets/gone-12345678.js").await.0,
            StatusCode::NOT_FOUND
        );

        let hit = Request::get("/assets/app-12345678.js")
            .body(Body::empty())
            .unwrap();
        let resp = app.clone().oneshot(hit).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert!(
            resp.headers()["cache-control"]
                .to_str()
                .unwrap()
                .contains("immutable")
        );

        let _ = std::fs::remove_dir_all(&root);
    }
}
