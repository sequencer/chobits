//! Shared Rust runtime for Chobits harness workers, including the
//! `alacritty_terminal`-backed PTY emulator for interactive harness CLIs.

pub mod account_pool;
pub mod agent_bridge;
pub mod artifacts;
pub mod checkpoint;
pub mod client;
pub mod config;
pub mod hook_bridge;
pub mod pool;
pub mod prompt;
pub mod pty;
pub mod runtime;
pub mod sandbox;
pub mod types;
pub mod usage;

pub use account_pool::{
    AccountControlManager, AccountControlOptions, InspectedSlotAuth, ParsedRateLimit,
    build_auth_expired_balance_report, build_exhausted_balance_report,
    build_loading_balance_report, build_logged_out_balance_report,
    build_unavailable_balance_report, decode_base64url, decode_jwt_payload_claims,
    extract_retry_reset_at, extract_sanitized_login_challenge, hash_slot_home_contents,
    inspect_codex_auth_json, is_auth_expired_error, is_local_oauth_callback_url,
    is_rate_limit_error, is_timeout_or_unavailable_error, mask_email_or_label,
    merge_codex_rate_limit_snapshots, parse_agy_usage_json, parse_anthropic_models_json,
    parse_anthropic_oauth_usage_json, parse_codex_rate_limits, parse_terminal_key,
    probe_anthropic_models_at, probe_anthropic_oauth_usage, probe_anthropic_oauth_usage_at,
    promote_staging_home, sha256_hex, sha256_hex_bytes, slot_home_has_credentials,
    spawn_account_control_loop, try_deliver_local_oauth_callback, validate_oauth_login_submission,
    wipe_dir_contents_safe,
};
pub use agent_bridge::{
    AGENT_BRIDGE_URL_ENV, AGENT_BRIDGE_URL_FILE_ENV, ActiveAgentTurn, ActiveTurnGuard,
    AgentBridgeServer, AgentSessionHandle,
};
pub use artifacts::{
    DEFAULT_MAX_EXTRACT_BYTES, DEFAULT_MAX_EXTRACT_ENTRIES, PackagedArchive, Sha256Hasher,
    extract_tar_zst_safe, format_blob_ref, guess_media_type, package_directory_tar_zst,
    validate_rel_components, validate_single_file, write_file_noreplace_in_workspace,
};
pub use checkpoint::AttemptCheckpointer;
pub use client::{WorkerApi, WorkerClient};
pub use config::{
    WorkerConfig, agy_flags_for_permission, agy_pty_flags_for_permission,
    claude_flags_for_permission, claude_pty_flags_for_permission, codex_sandbox_for_permission,
    ensure_slot_home_dir, expand_user, is_executable_file, load_file_settings,
    load_file_settings_with, load_worker_config, load_worker_config_from_env,
    load_worker_config_from_env_with, normalize_permission, omp_flags_for_permission,
    realpath_best_effort, resolve_accounts_root, resolve_effective_permission, resolve_slot_dir,
    resolve_slot_home, resolve_turn_workspace, resolve_worker_config_path, resolve_workspaces_root,
    validate_harness_segment, validate_slot_id, validate_worker_paths, which,
};
pub use hook_bridge::{
    HOOK_BRIDGE_URL_ENV, HookBridgeServer, HookEvent, HookResponder, HookSessionHandle,
    TranscriptTailer, resolve_hook_relay_command, run_hook_relay_cli, sanitize_pty_prompt,
};
pub use pool::{WarmChild, WarmPoolKey, WarmSessionPool};
pub use prompt::{
    BTW_PURPOSES, BTW_WAKE_MODES, BtwRequest, build_btw_prompt, build_turn_prompt,
    extract_secret_lease_tokens, extract_secret_leases, format_thread_wake_context,
    normalize_btw_purpose, parse_btw_request, rewrite_blobs_for_cli, rewrite_blobs_to_http,
    rewrite_secrets_for_cli, rewrite_secrets_to_http, rewrite_turn_uris,
    rewrite_turn_uris_for_cli, unique_attachments, xml_escape, xml_escape_attr,
};
pub use pty::{PtyConfig, PtyError, PtySession, ScreenSnapshot, TerminalKey, VirtualTerminal};
pub use runtime::{
    BtwWorkerWrapper, HarnessAdapter, TurnContext, execute_claimed_attempt, run_launch_preflight,
    worker_claim_loop,
};
pub use sandbox::{
    BwrapCapability, ProcessSpawner, build_login_sandboxed_command, build_sandboxed_command,
    build_sandboxed_command_for_slot, build_sandboxed_command_for_slot_with_bridge,
    deliver_prompt_stdin, get_default_spawner,
    is_sensitive_sandbox_env, probe_bwrap_capability, read_stream_lines, scrub_child_environment,
    stream_process_pipes, terminate_child_process_group, terminate_process_group,
};
pub use types::*;
pub use usage::UsageAccumulator;

/// Initialize structured worker logging to stderr (ANSI disabled) so supervised
/// output remains compatible with `src/supervisor.rs` and matches server logs.
///
/// Filter precedence: non-empty `RUST_LOG` env var, then non-empty `config_filter`,
/// then `"info"`. Invalid directives fall back to `"info"`. Safe to call multiple times.
pub fn init_logging(config_filter: Option<&str>) {
    let directive = std::env::var("RUST_LOG")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            config_filter
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "info".to_owned());

    let filter = tracing_subscriber::EnvFilter::try_new(&directive)
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}
