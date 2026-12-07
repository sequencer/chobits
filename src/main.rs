use anyhow::{Context, Result};
use axum::extract::DefaultBodyLimit;
use misakas::config::Settings;
use misakas::spiffe::SpiffeTransport;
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

    let listener = tokio::net::TcpListener::bind(site.listen_addr).await?;
    let addr = listener.local_addr()?;

    let transport = SpiffeTransport::initialize(&config).await?;
    let engine = misakas::federation::FederationEngine::open(
        misakas::federation::SiteConfig::from_settings(&site, addr, &transport),
    )
    .await?;
    let _bg = engine.spawn_background_tasks();
    tracing::info!(site = engine.site_id(), "Federation site ready");

    let mut app = misakas::federation::http::routes(engine)
        .layer(DefaultBodyLimit::max(site.max_body_bytes));
    if let Some((studio_dist, studio_index)) = resolve_studio_dist(site.studio_dist.as_deref()) {
        app = app
            .fallback_service(ServeDir::new(&studio_dist).fallback(ServeFile::new(studio_index)));
    }

    if let Some(svid) = transport.svid {
        tracing::info!(address = %addr, protocol = "https", spiffe_id = %svid.current_spiffe_id(), "Site listening");
        misakas::spiffe::serve_axum_with_spiffe_mtls(listener, app, svid, transport.domains, false)
            .await?;
    } else {
        tracing::info!(address = %addr, protocol = "http", "Site listening");
        axum::serve(listener, app).await?;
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
