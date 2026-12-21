//! Standalone `chobits-bao-gate` daemon bridging OpenBao HTTP audit events and
//! Control Group authorization endpoints (`/v1/sys/control-group/*`) to human IM tools.

use anyhow::Result;
use chobits::config::Settings;
use chobits::openbao::BaoGateService;
use chobits::spiffe::SpiffeTransport;
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;
    chobits::init_logging(config.log_filter())?;
    let gate = config.bao_gate()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    let listener = TcpListener::bind(gate.listen_addr).await?;
    let local = listener.local_addr()?;
    let serve_plaintext = gate.plaintext;
    let audit_addr = gate.audit_addr;
    let svc = BaoGateService::from_settings(gate, local, &transport)?;

    if let Some(audit_addr) = audit_addr {
        let audit_listener = TcpListener::bind(audit_addr).await?;
        let audit_local = audit_listener.local_addr()?;
        let audit_app = svc.clone().audit_router();
        tracing::info!(address = %audit_local, "OpenBao HTTP audit sink listening");
        tokio::spawn(async move {
            let _ = axum::serve(audit_listener, audit_app).await;
        });
    }

    let router = svc.router();
    if let (Some(svid), false) = (transport.svid, serve_plaintext) {
        tracing::info!(address = %local, protocol = "https", spiffe_id = %svid.current_spiffe_id(), "OpenBao gate listening");
        chobits::spiffe::serve_axum_with_spiffe_mtls(
            listener,
            router,
            svid,
            transport.domains,
            false,
        )
        .await
    } else {
        tracing::info!(address = %local, protocol = "http", "OpenBao gate listening");
        axum::serve(listener, router).await?;
        Ok(())
    }
}
