use anyhow::{Context, Result};
use axum::extract::DefaultBodyLimit;
use misakas::cli::{
    CliCommand, help_text, parse_args, run_configure, run_peer_command, run_share_command,
    runtime_wrapper_dirs,
};
use misakas::config::Settings;
use misakas::spiffe::SpiffeTransport;
use misakas::supervisor::WorkerSupervisor;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tower_http::services::{ServeDir, ServeFile};

fn resolve_studio_dist(explicit: Option<&Path>) -> Option<(PathBuf, PathBuf)> {
    match explicit {
        Some(raw) => {
            let dist = PathBuf::from(raw);
            let index = dist.join("index.html");
            if index.is_file() {
                Some((dist, index))
            } else {
                tracing::warn!(index = %index.display(), "Studio build missing; run npm run build in studio/");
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
    match parse_args(std::env::args_os())? {
        CliCommand::Help => {
            print!("{}", help_text());
            return Ok(());
        }
        CliCommand::Version => {
            println!("misakas {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        CliCommand::Configure(args) => {
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            let mut reader = stdin.lock();
            let mut writer = stdout.lock();
            run_configure(args, &mut reader, &mut writer)?;
            return Ok(());
        }
        CliCommand::Tui(args) => {
            let server = args.server.as_deref().unwrap_or("http://127.0.0.1:8787");
            misakas::tui::run_tui(server, args.actor.as_deref()).await?;
            return Ok(());
        }
        CliCommand::Peer(cmd) => {
            run_peer_command(cmd).await?;
            return Ok(());
        }
        CliCommand::Share(cmd) => {
            run_share_command(cmd).await?;
            return Ok(());
        }
        CliCommand::Serve(serve_args) => {
            run_serve(serve_args).await?;
        }
    }
    Ok(())
}

async fn run_serve(serve_args: misakas::cli::ServeArgs) -> Result<()> {
    let mut config = Settings::load_from_path(serve_args.config.as_deref())?;
    config.apply_cli_serve_overrides(
        serve_args.listen.as_deref(),
        serve_args.state_dir.as_deref(),
        serve_args.site_id.as_deref(),
        serve_args.no_workers,
    );

    misakas::init_logging(config.log_filter())?;

    let site = config.site()?;
    std::fs::create_dir_all(&site.state_dir)
        .with_context(|| format!("Creating state directory {}", site.state_dir.display()))?;

    let local_listener = tokio::net::TcpListener::bind(site.listen_addr).await?;
    let local_addr = local_listener.local_addr()?;

    let transport = SpiffeTransport::initialize(&config).await?;
    site.validate_spiffe_mode(&transport)?;
    let peer_addr = match (&transport.svid, site.peer_listen_addr) {
        (_, Some(addr)) => Some(addr),
        (Some(_), None) => Some(SocketAddr::new(
            site.listen_addr.ip(),
            site.listen_addr.port().saturating_add(1),
        )),
        (None, None) => None,
    };
    let peer_listener = if let Some(addr) = peer_addr {
        Some(tokio::net::TcpListener::bind(addr).await?)
    } else {
        None
    };
    let peer_local_addr = match &peer_listener {
        Some(listener) => Some(listener.local_addr()?),
        None => None,
    };

    let endpoint_addr = peer_local_addr.unwrap_or(local_addr);
    let engine = misakas::federation::FederationEngine::open(
        misakas::federation::SiteConfig::from_settings(&site, endpoint_addr, &transport),
    )
    .await?;
    let _bg = engine.spawn_background_tasks();
    tracing::info!(site = engine.site_id(), "Federation site ready");

    let extra_wrapper_dirs = runtime_wrapper_dirs();
    let supervisor =
        WorkerSupervisor::spawn(&site, &format!("http://{local_addr}"), &extra_wrapper_dirs)
            .await?;
    engine.attach_worker_supervisor(supervisor.view());
    let sup_shutdown_tx = supervisor.shutdown_trigger();
    let (srv_shutdown_tx, srv_shutdown_rx) = tokio::sync::watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = sup_shutdown_tx.send(true);
        let _ = srv_shutdown_tx.send(true);
    });

    let explicit_studio_dist = site
        .studio_dist
        .as_deref()
        .and_then(|path| resolve_studio_dist(Some(path)))
        .or_else(|| resolve_studio_dist(Some(Path::new("studio/dist"))));
    let base_routes = if peer_listener.is_some() {
        misakas::federation::http::local_routes(engine.clone())
    } else {
        misakas::federation::http::routes(engine.clone())
    };
    let mut local_app = base_routes
        .merge(local_ui_support_routes(
            supervisor.view(),
            explicit_studio_dist.is_none(),
        ))
        .layer(DefaultBodyLimit::max(site.max_body_bytes));
    if let Some((studio_dist, studio_index)) = explicit_studio_dist {
        local_app = local_app
            .fallback_service(ServeDir::new(&studio_dist).fallback(ServeFile::new(studio_index)));
    }

    match (peer_listener, peer_local_addr, transport.svid) {
        (Some(peer_listener), Some(peer_addr), Some(svid)) => {
            let peer_app = misakas::federation::http::peer_routes(engine)
                .layer(DefaultBodyLimit::max(site.max_body_bytes));
            tracing::info!(
                local_address = %local_addr,
                peer_address = %peer_addr,
                spiffe_id = %svid.current_spiffe_id(),
                "Site listening (split local HTTP + peer SPIFFE mTLS)"
            );
            let mut m_rx = srv_shutdown_rx.clone();
            tokio::try_join!(
                serve_axum_until(local_listener, local_app, srv_shutdown_rx.clone()),
                async move {
                    tokio::select! {
                        res = misakas::spiffe::serve_axum_with_spiffe_mtls(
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
        (Some(peer_listener), Some(peer_addr), None) => {
            let peer_app = misakas::federation::http::peer_routes(engine)
                .layer(DefaultBodyLimit::max(site.max_body_bytes));
            tracing::info!(
                local_address = %local_addr,
                peer_address = %peer_addr,
                "Site listening (split local HTTP + peer HTTP)"
            );
            tokio::try_join!(
                serve_axum_until(local_listener, local_app, srv_shutdown_rx.clone()),
                serve_axum_until(peer_listener, peer_app, srv_shutdown_rx),
            )?;
        }
        _ => {
            tracing::info!(address = %local_addr, protocol = "http", "Site listening");
            serve_axum_until(local_listener, local_app, srv_shutdown_rx).await?;
        }
    }

    supervisor.shutdown().await;
    Ok(())
}

fn local_ui_support_routes(
    workers: misakas::supervisor::WorkerSupervisorView,
    serve_unmounted_placeholder: bool,
) -> axum::Router {
    use axum::{
        Json, Router,
        extract::State,
        http::{StatusCode, header::CONTENT_TYPE},
        response::IntoResponse,
        routing::get,
    };
    async fn list_local_workers(
        State(workers): State<misakas::supervisor::WorkerSupervisorView>,
    ) -> impl IntoResponse {
        Json(workers.snapshot().await)
    }
    async fn unmounted_studio_root() -> impl IntoResponse {
        (
            StatusCode::OK,
            [(CONTENT_TYPE, "text/html; charset=utf-8")],
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Misakas Studio — Misakas Console</title></head><body>Misakas Studio bundle not mounted; build studio/dist.</body></html>",
        )
    }
    let mut router = Router::new()
        .route("/fed/v1/local/workers", get(list_local_workers))
        .with_state(workers);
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

async fn serve_axum_until(
    listener: tokio::net::TcpListener,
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

#[cfg(test)]
mod tests {
    use super::resolve_studio_dist;

    #[test]
    fn studio_dist_resolution_checks_index_html() {
        let root = std::env::temp_dir().join(format!("misakas-studio-test-{}", std::process::id()));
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
}
