//! Standalone `misaka-codex` worker binary.
//!
//! Talks exclusively to a Misakas site server over HTTP/SPIFFE mTLS (`MISAKAS_SERVER_URL`) and
//! translates Codex app-server stdio JSON-RPC into the Misakas worker contract.

use anyhow::Result;
use misakas::config::Settings;
use misakas::spiffe::SpiffeTransport;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;
    misakas::init_logging(config.log_filter())?;
    let worker = config.worker("codex")?;
    let adapter = config.codex()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    tracing::info!(worker_id = %worker.worker_id, harness = %adapter.harness_name, "Worker polling site");
    misakas::worker::WorkerRunner::from_settings(worker, transport, adapter)?
        .run_forever()
        .await
}
