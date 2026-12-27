//! CLI entrypoint for the Claude Code worker.

use anyhow::{Context, Result};
use chobits_core::{
    ConnectArgs, HOOK_BRIDGE_URL_ENV, init_logging, load_worker_config, run_hook_relay_cli,
};
use clap::Parser;
use claude_chan::{
    ClaudeWorkerAdapter, default_claude_state_dirs, resolve_claude_binary,
    run_interactive_cli_login_via_alacritty,
};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Chobits Claude Code worker")]
enum Cli {
    Connect(ConnectArgs),
    /// Run interactive Claude login in a terminal.
    Login {
        /// Target HOME directory for the Claude account slot.
        #[arg(long, value_name = "DIR")]
        slot_home: Option<PathBuf>,
    },
    #[command(long_flag = "hook-relay", hide = true)]
    HookRelay,
}

fn main() -> Result<ExitCode> {
    match Cli::parse() {
        Cli::Connect(args) => Ok(
            args.run("claude", Some(&default_claude_state_dirs()), |cfg| {
                Ok(ClaudeWorkerAdapter::new(
                    cfg.clone(),
                    resolve_claude_binary(cfg),
                ))
            }),
        ),
        Cli::HookRelay => std::process::exit(run_hook_relay_cli(HOOK_BRIDGE_URL_ENV)),
        Cli::Login { slot_home } => {
            let cfg = load_worker_config("claude", Some(&default_claude_state_dirs()))?;
            init_logging(cfg.log_filter())?;
            let claude_bin = resolve_claude_binary(&cfg);
            let target_home = slot_home
                .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
                .context("HOME is not set. Pass --slot-home <DIR>")?;
            let adapter = ClaudeWorkerAdapter::new(cfg, claude_bin);
            let inspected = run_interactive_cli_login_via_alacritty(&adapter, &target_home)?;
            let short_fp = &inspected.account_fingerprint[..12];
            let label = inspected
                .suggested_label
                .as_deref()
                .unwrap_or("Claude Code");
            tracing::info!(fingerprint = %short_fp, %label, "claude-chan login succeeded");
            Ok(ExitCode::SUCCESS)
        }
    }
}
