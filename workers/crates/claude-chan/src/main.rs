//! CLI entrypoint for the Rust `claude-chan` Claude Code worker.

use anyhow::{Context, Result, bail};
use chobits_core::runtime::ClaimLoopOptions;
use chobits_core::{
    BtwWorkerWrapper, WorkerClient, load_worker_config, normalize_permission, run_launch_preflight,
    worker_claim_loop,
};
use claude_chan::{
    ClaudeWorkerAdapter, default_claude_state_dirs, resolve_claude_binary,
    run_interactive_cli_login_via_alacritty,
};
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

fn parse_login_cli_slot_home(args: &[String]) -> Result<Option<PathBuf>> {
    let mut slot_home: Option<PathBuf> = None;
    let mut idx = 0usize;
    while idx < args.len() {
        let arg = &args[idx];
        match arg.as_str() {
            "-h" | "--help" => {
                eprintln!(
                    "Usage:\n  claude-chan                         Run the Chobits Claude Code worker daemon\n  claude-chan login [--slot-home DIR] Run interactive Claude login via alacritty_terminal PTY"
                );
                std::process::exit(0);
            }
            "--slot-home" => {
                let Some(val) = args.get(idx + 1) else {
                    bail!("Missing directory value for --slot-home");
                };
                slot_home = Some(PathBuf::from(val));
                idx += 2;
                continue;
            }
            _ if arg.starts_with("--slot-home=") => {
                let (_, val) = arg.split_once('=').unwrap();
                slot_home = Some(PathBuf::from(val));
            }
            other => bail!("Unknown `claude-chan login` option: {other}"),
        }
        idx += 1;
    }
    Ok(slot_home)
}

fn main() -> Result<()> {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if raw_args.first().map(String::as_str) == Some("--hook-relay") {
        std::process::exit(chobits_core::run_hook_relay_cli(
            chobits_core::HOOK_BRIDGE_URL_ENV,
        ));
    }
    if let Some(first) = raw_args.first()
        && matches!(first.as_str(), "-h" | "--help")
    {
        let _ = parse_login_cli_slot_home(&raw_args)?;
    }

    let state_dirs = default_claude_state_dirs();
    let mut cfg = load_worker_config("claude", Some(&state_dirs))?;
    chobits_core::init_logging(cfg.log_filter());
    let claude_bin = resolve_claude_binary(&cfg);

    let raw_perm = std::env::var("CHOBITS_CLAUDE_PERMISSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cfg.worker_section()
                .and_then(|w| w.get("claude"))
                .and_then(Value::as_object)
                .and_then(|c| c.get("permission"))
                .and_then(|v| match v {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
        });
    if let Some(raw) = raw_perm
        && !raw.trim().is_empty()
        && let Some(norm_perm) = normalize_permission(Some(&raw))?
    {
        cfg.harness_permission = Some(norm_perm);
    }

    if let Some(first) = raw_args.first() {
        if first == "login" {
            let explicit_home = parse_login_cli_slot_home(&raw_args[1..])?;
            let target_home = match explicit_home {
                Some(p) => p,
                None => std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .context("HOME is not set; pass --slot-home <DIR>")?,
            };
            let adapter = ClaudeWorkerAdapter::new(cfg, claude_bin);
            let inspected = run_interactive_cli_login_via_alacritty(&adapter, &target_home)?;
            let short_fp = &inspected.account_fingerprint[..12];
            let label = inspected.suggested_label.as_deref().unwrap_or("Claude Code");
            tracing::info!(fingerprint = %short_fp, label = %label, "claude-chan login succeeded");
            return Ok(());
        } else {
            bail!("Unknown `claude-chan` subcommand '{first}' (run `claude-chan --help`)");
        }
    }

    let harness_name = cfg.harness_name.clone();
    let adapter = Arc::new(BtwWorkerWrapper(ClaudeWorkerAdapter::new(
        cfg.clone(),
        claude_bin,
    )));
    run_launch_preflight(adapter.as_ref(), &harness_name);
    let client = Arc::new(WorkerClient::default_timeout(
        cfg.server_url.clone(),
        cfg.token.clone(),
    )?);
    worker_claim_loop(&cfg, client, adapter, ClaimLoopOptions::default())?;
    Ok(())
}
