//! Shared Rust runtime for Chobits harness workers, including the
//! `alacritty_terminal`-backed PTY emulator for interactive harness CLIs.

pub mod checkpoint;
pub mod client;
pub mod config;
pub mod pool;
pub mod prompt;
pub mod pty;
pub mod runtime;
pub mod sandbox;
pub mod types;

pub use checkpoint::AttemptCheckpointer;
pub use client::{WorkerApi, WorkerClient};
pub use config::{
    WorkerConfig, agy_flags_for_permission, codex_sandbox_for_permission, expand_user,
    is_executable_file, load_file_settings, load_worker_config, load_worker_config_from_env,
    normalize_permission, omp_flags_for_permission, realpath_best_effort,
    resolve_effective_permission, resolve_turn_workspace, resolve_workspaces_root,
    validate_worker_paths, which,
};
pub use pool::{WarmChild, WarmPoolKey, WarmSessionPool};
pub use prompt::{
    BTW_PURPOSES, BTW_WAKE_MODES, BtwRequest, build_btw_prompt, build_turn_prompt,
    format_mail_wake_context, format_thread_wake_context, normalize_btw_purpose, parse_btw_request,
    rewrite_blobs_to_http, unique_attachments,
};
pub use pty::{PtyConfig, PtyError, PtySession, ScreenSnapshot, TerminalKey, VirtualTerminal};
pub use runtime::{
    BtwWorkerWrapper, HarnessAdapter, TurnContext, execute_claimed_attempt, run_launch_preflight,
    worker_claim_loop,
};
pub use sandbox::{
    ProcessSpawner, build_sandboxed_command, deliver_prompt_stdin, get_default_spawner,
    is_sensitive_sandbox_env, read_stream_lines, scrub_child_environment,
    stream_process_pipes, terminate_child_process_group, terminate_process_group,
};
pub use types::*;
