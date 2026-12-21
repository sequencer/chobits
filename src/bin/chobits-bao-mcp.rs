//! Standalone `chobits-bao-mcp` Streamable HTTP MCP daemon bridging sandboxed coding harnesses
//! (`codex`, `omp`, `agy`, etc.) to SPIFFE + OpenBao without exposing raw credentials or SPIRE sockets.

use anyhow::{Context, Result};
use chobits::config::Settings;
use chobits::openbao::BaoMcpService;
use chobits::spiffe::SpiffeTransport;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;
    chobits::init_logging(config.log_filter())?;
    let mcp = config.bao_mcp()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    let addr = mcp.listen_addr;
    let svc = BaoMcpService::from_settings(mcp, &transport)?;

    let listener = TcpListener::bind(addr)
        .await
        .with_context(|| format!("Binding chobits-bao-mcp on {addr}"))?;
    let local = listener.local_addr()?;
    if let Some(svid) = &transport.svid {
        tracing::info!(address = %local, protocol = "http", spiffe_id = %svid.current_spiffe_id(), "OpenBao MCP listening");
    } else {
        tracing::info!(address = %local, protocol = "http", "OpenBao MCP listening");
    }
    axum::serve(listener, svc.router()).await?;
    Ok(())
}
