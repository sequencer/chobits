//! Binary entrypoint for `codex-chan`.

use anyhow::Result;
use chobits_core::runtime::ClaimLoopOptions;
use chobits_core::{
    BtwWorkerWrapper, WorkerClient, expand_user, load_worker_config, normalize_permission,
    run_launch_preflight, which, worker_claim_loop,
};
use codex_chan::CodexWorkerAdapter;
use serde_json::Value;
use std::process::ExitCode;
use std::sync::Arc;

fn non_empty_env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

fn non_empty_str_field(map: Option<&serde_json::Map<String, Value>>, key: &str) -> Option<String> {
    map.and_then(|m| m.get(key))
        .and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        })
        .filter(|s| !s.trim().is_empty())
}

fn run() -> Result<()> {
    let default_state_dir = expand_user("~/.codex").to_string_lossy().into_owned();
    let mut cfg = load_worker_config("codex", Some(std::slice::from_ref(&default_state_dir)))?;
    chobits_core::init_logging(cfg.log_filter());
    let codex_cfg = cfg
        .worker_section()
        .and_then(|w| w.get("codex"))
        .and_then(Value::as_object);

    let codex_bin = non_empty_env("CHOBITS_CODEX_BIN")
        .or_else(|| non_empty_str_field(codex_cfg, "binary"))
        .or_else(|| which("codex").map(|p| p.to_string_lossy().into_owned()))
        .unwrap_or_else(|| "codex".to_owned());

    let raw_sandbox =
        non_empty_env("CHOBITS_CODEX_SANDBOX").or_else(|| non_empty_str_field(codex_cfg, "sandbox"));
    let approval_policy = non_empty_env("CHOBITS_CODEX_APPROVAL_POLICY")
        .or_else(|| non_empty_str_field(codex_cfg, "approval_policy"))
        .unwrap_or_else(|| "never".to_owned());
    if let Some(raw) = raw_sandbox
        && let Some(norm) = normalize_permission(Some(&raw))?
    {
        cfg.harness_permission = Some(norm);
    }

    let adapter = Arc::new(BtwWorkerWrapper(CodexWorkerAdapter::new(
        cfg.clone(),
        codex_bin,
        approval_policy,
        None,
    )?));
    run_launch_preflight(adapter.as_ref(), &cfg.harness_name);

    let client = Arc::new(WorkerClient::default_timeout(
        cfg.server_url.clone(),
        cfg.token.clone(),
    )?);
    let _ = worker_claim_loop(&cfg, client, adapter, ClaimLoopOptions::default())?;
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            chobits_core::init_logging(None);
            tracing::error!(error = %err, "codex-chan exited with error");
            ExitCode::FAILURE
        }
    }
}
