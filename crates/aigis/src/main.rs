//! Standalone Chobits Workspace + Preview Service binary (`aigis`).

use aigis::workspace_service::{ServeWorkspaceArgs, run_workspace_server};
use anyhow::Result;
use clap::Parser;

#[derive(Debug, Parser)]
#[command(
    name = "aigis",
    version,
    about = "Chobits standalone Workspace & Preview service (unified host ingress + internal RPC)"
)]
struct WorkspaceCli {
    #[command(flatten)]
    args: ServeWorkspaceArgs,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = WorkspaceCli::parse();
    run_workspace_server(cli.args).await
}
