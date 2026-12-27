//! CLI entrypoint for the Rust `agy-chan` worker.

use agy_chan::{AgyWorkerAdapter, resolve_agy_binary};
use chobits_core::runtime::ClaimLoopOptions;
use chobits_core::{
    BtwWorkerWrapper, WorkerClient, expand_user, load_worker_config, run_launch_preflight,
    worker_claim_loop,
};
use clap::Parser;
use std::sync::Arc;

#[derive(Debug, Parser)]
#[command(name = "agy-chan", about = "Run the Chobits Antigravity worker daemon")]
struct Cli {
    /// Internal hook relay mode invoked by Antigravity hooks.
    #[arg(long)]
    hook_relay: bool,
}

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    if cli.hook_relay {
        std::process::exit(chobits_core::run_hook_relay_cli(
            chobits_core::HOOK_BRIDGE_URL_ENV,
        ));
    }
    let default_state_dirs = vec![
        expand_user("~/.gemini/antigravity-cli")
            .to_string_lossy()
            .into_owned(),
    ];
    let cfg = load_worker_config("agy", Some(&default_state_dirs))?;
    chobits_core::init_logging(cfg.log_filter());
    let agy_bin = resolve_agy_binary(&cfg);
    let adapter = Arc::new(BtwWorkerWrapper(AgyWorkerAdapter::new(cfg.clone(), agy_bin)));
    run_launch_preflight(adapter.as_ref(), &cfg.harness_name);
    let client = Arc::new(WorkerClient::default_timeout(
        cfg.server_url.clone(),
        cfg.token.clone(),
    )?);
    worker_claim_loop(&cfg, client, adapter, ClaimLoopOptions::default())?;
    Ok(())
}
