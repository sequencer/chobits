//! Standalone Chobits Share Server binary (`babylon`).

use anyhow::Result;
use babylon::share_service::{ServeShareArgs, run_share_server};
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "babylon",
    version,
    about = "Chobits standalone Share Server (artifact ingress, peer transfer mTLS, internal RPC)"
)]
struct ShareCli {
    #[command(flatten)]
    args: ServeShareArgs,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = ShareCli::parse();
    run_share_server(cli.args).await
}
