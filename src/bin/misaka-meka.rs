//! Standalone `misaka-meka` worker binary.
//!
//! Talks exclusively to a Misakas site server over HTTP/SPIFFE mTLS (`MISAKAS_SERVER_URL`) and
//! translates Meka's HTTP service protocol (`MEKA_URL`) into the Misakas worker contract.

use anyhow::Result;
use misakas::config::Settings;
use misakas::spiffe::SpiffeTransport;
use misakas::worker::meka_adapter::MekaWorkerAdapter;

#[tokio::main]
async fn main() -> Result<()> {
    let config = Settings::load()?;
    misakas::init_logging(config.log_filter())?;
    let worker = config.worker("meka")?;
    let adapter = config.meka()?;
    let transport = SpiffeTransport::initialize(&config).await?;
    tracing::info!(worker_id = %worker.worker_id, harness = %adapter.harness_name, "Worker polling site");
    let adapter = MekaWorkerAdapter::new(adapter)?;
    misakas::worker::WorkerRunner::from_settings(worker, transport, adapter)?
        .run_forever()
        .await
}
