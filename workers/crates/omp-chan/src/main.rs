//! Standalone binary entrypoint for the Chobits Oh My Pi (`omp --mode rpc`) worker.

use anyhow::Result;
use chobits_core::runtime::ClaimLoopOptions;
use chobits_core::{
    BtwWorkerWrapper, WorkerClient, load_worker_config, normalize_permission,
    run_launch_preflight, worker_claim_loop,
};
use omp_chan::{
    OmpWorkerAdapter, default_omp_state_dirs, resolve_omp_binary, resolve_omp_session_dir,
};
use serde_json::Value;
use std::sync::Arc;

fn main() -> Result<()> {
    let empty: [String; 0] = [];
    let prelim_cfg = load_worker_config("omp", Some(&empty))?;
    let session_dir = resolve_omp_session_dir(&prelim_cfg);
    let state_dirs = default_omp_state_dirs(&session_dir);
    let mut cfg = load_worker_config("omp", Some(&state_dirs))?;
    let omp_bin = resolve_omp_binary(&cfg);

    let raw_perm = std::env::var("CHOBITS_OMP_PERMISSION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cfg.worker_section()
                .and_then(|w| w.get("omp"))
                .and_then(Value::as_object)
                .and_then(|omp| omp.get("permission"))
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

    let resolved_session_dir = resolve_omp_session_dir(&cfg);
    let harness_name = cfg.harness_name.clone();
    let adapter = Arc::new(BtwWorkerWrapper(OmpWorkerAdapter::new(
        cfg.clone(),
        omp_bin,
        Some(resolved_session_dir),
    )));
    run_launch_preflight(adapter.as_ref(), &harness_name);
    let client = Arc::new(WorkerClient::default_timeout(
        cfg.server_url.clone(),
        cfg.token.clone(),
    )?);
    worker_claim_loop(&cfg, client, adapter, ClaimLoopOptions::default())?;
    Ok(())
}
