//! CLI entrypoint for the Antigravity worker.

use agy_chan::{AgyWorkerAdapter, resolve_agy_binary};
use chobits_core::{ConnectArgs, HOOK_BRIDGE_URL_ENV, run_hook_relay_cli};
use clap::Parser;
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Chobits Antigravity worker")]
enum Cli {
    Connect(ConnectArgs),
    #[command(long_flag = "hook-relay", hide = true)]
    HookRelay,
}

fn main() -> ExitCode {
    match Cli::parse() {
        Cli::Connect(args) => args.run("agy", None, |cfg| {
            Ok(AgyWorkerAdapter::new(cfg.clone(), resolve_agy_binary(cfg)))
        }),
        Cli::HookRelay => std::process::exit(run_hook_relay_cli(HOOK_BRIDGE_URL_ENV)),
    }
}
