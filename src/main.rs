use anyhow::{Context, Result};
use axum::extract::DefaultBodyLimit;
use misakas::config::Settings;
use misakas::spiffe::SpiffeTransport;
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

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;

    misakas::init_logging(config.log_filter())?;

    let site = config.site()?;
    std::fs::create_dir_all(&site.state_dir)
        .with_context(|| format!("Creating state directory {}", site.state_dir.display()))?;

    let local_listener = tokio::net::TcpListener::bind(site.listen_addr).await?;
    let local_addr = local_listener.local_addr()?;

    let transport = SpiffeTransport::initialize(&config).await?;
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

    let mut local_app = if peer_listener.is_some() {
        misakas::federation::http::local_routes(engine.clone())
    } else {
        misakas::federation::http::routes(engine.clone())
    }
    .layer(DefaultBodyLimit::max(site.max_body_bytes));
    if let Some((studio_dist, studio_index)) = resolve_studio_dist(site.studio_dist.as_deref()) {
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
            tokio::try_join!(
                async move { axum::serve(local_listener, local_app).await.map_err(anyhow::Error::from) },
                misakas::spiffe::serve_axum_with_spiffe_mtls(
                    peer_listener,
                    peer_app,
                    svid,
                    transport.domains,
                    false,
                ),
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
                async move { axum::serve(local_listener, local_app).await.map_err(anyhow::Error::from) },
                async move { axum::serve(peer_listener, peer_app).await.map_err(anyhow::Error::from) },
            )?;
        }
        _ => {
            tracing::info!(address = %local_addr, protocol = "http", "Site listening");
            axum::serve(local_listener, local_app).await?;
        }
    }
    Ok(())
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
