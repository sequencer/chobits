//! Standalone shared federation directory server (`SharedDirectoryService`).
//!
//! Sites publish resources to `POST /fed/v1/directory/resources` and discover resources via
//! `GET /fed/v1/directory/resources`. When SPIFFE is configured, enforces X.509-SVID mTLS
//! and binds `<site_id>` from `spiffe://<trust-domain>/site/<site_id>` to published resources.

use anyhow::Result;
use misakas::config::Settings;
use misakas::federation::SharedDirectoryService;
use misakas::spiffe::SpiffeTransport;
use misakas::spiffe::serve_axum_with_spiffe_mtls;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;
    misakas::init_logging(config.log_filter())?;
    let directory = config.directory()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    let listener = tokio::net::TcpListener::bind(directory.listen_addr).await?;
    let local = listener.local_addr()?;
    if let Some(svid) = transport.svid {
        let trust_domains = transport.domains;
        let require_read = directory.require_read;
        let app = SharedDirectoryService::open(&directory.database_path)
            .await?
            .with_spiffe_auth(trust_domains.clone(), require_read)
            .router();
        tracing::info!(address = %local, protocol = "https", spiffe_id = %svid.current_spiffe_id(), "Directory listening");
        serve_axum_with_spiffe_mtls(listener, app, svid, trust_domains, require_read).await?;
    } else {
        let app = SharedDirectoryService::open(&directory.database_path)
            .await?
            .router();
        tracing::info!(address = %local, protocol = "http", "Directory listening");
        axum::serve(listener, app).await?;
    }
    Ok(())
}
