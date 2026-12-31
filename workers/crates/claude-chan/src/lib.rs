//! Rust Chobits worker adapter for Anthropic Claude Code CLI (`claude`).
//!
//! Implements `claude-chan`:
//! - Headless one-shot streaming turns (`claude -p --input-format text --output-format stream-json --verbose`)
//!   with `stdin` + EOF prompt delivery strictly after the `seq = 0` `enter_running()` barrier.
//! - Pre-resume frame/status holding and zero-data `session_lost` recovery (`resume_target_not_found`).
//! - Ephemeral read-only `/btw` side queries via `--resume <sid> --fork-session --no-session-persistence`
//!   (with automatic stateless fallback if the session transcript is unavailable).
//! - Working-status ABI v1 translation (`thinking` -> `thought`, `tool_use`/`tool_result` -> `tool` with
//!   measured `duration_ms`, `text` -> `response`) and `rate_limit_event` slot balance telemetry.
//! - `alacritty_terminal`-backed interactive OAuth login (`PtySession` + `ScreenSnapshot` + `VirtualTerminal`)
//!   handling OSC 8 hyperlinks, soft-wrapped URLs, TUI prompt auto-advancement, and `code#state` validation,
//!   plus non-PTY `settings.json` API-key authentication and blinded `claude auth status --json` slot inspection.

use chobits_core::checkpoint::AbortCallback;
use chobits_core::sandbox::{
    get_default_spawner, read_stream_lines, scrub_child_environment, terminate_child_process_group,
};
use chobits_core::{
    ActiveAgentTurn, ActiveTurnGuard, AgentBridgeServer, AgentSessionHandle, BtwRequest,
    ControlKind, HOOK_BRIDGE_URL_ENV, HarnessAdapter, HarnessModelSpec, HookBridgeServer,
    HookEvent, HookResponder, HookSessionHandle, InspectedSlotAuth, JsonStreamConfig,
    JsonStreamLine, LoginSnapshotPayload, MAX_FRAME_LINE_BYTES, ParsedRateLimit, PtyConfig,
    PtySession, ScreenSnapshot, SlotBalanceReport, SlotHealth, TerminalKey, TranscriptTailer,
    TurnContext, TurnResult, TurnState, WarmChild, WarmSessionPool, WorkerConfig, WorkerError,
    WorkerRunUsage, WorkerStatusEvent, build_auth_expired_balance_report,
    build_exhausted_balance_report, build_logged_out_balance_report,
    build_unavailable_balance_report, decode_base64url, ensure_slot_home_dir, expand_user,
    extract_sanitized_login_challenge, hash_slot_home_contents, is_auth_expired_error,
    is_local_oauth_callback_url, is_rate_limit_error, is_timeout_or_unavailable_error,
    make_status_event, mask_email_or_label, probe_anthropic_models_at, read_json_stream_lines,
    resolve_hook_relay_command, resolve_slot_home, sanitize_pty_prompt, sha256_hex,
    slot_home_has_credentials, try_deliver_local_oauth_callback, validate_oauth_login_submission,
    validate_slot_id, which, wipe_dir_contents_safe,
};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Valid reasoning effort hints accepted by `claude --effort`.
pub const VALID_CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

const SESSION_LOST_MARKERS: &[&str] = &[
    "no conversation found with session id",
    "resume_target_not_found",
    "--resume requires a valid session id",
    "conversation not found",
    "session not found",
    "no such conversation",
    "unknown session",
];

const AUTH_REQUIRED_MARKERS: &[&str] = &[
    "not logged in",
    "please run /login",
    "run `claude auth login`",
    "invalid api key",
    "authentication_failed",
    "authentication_error",
    "oauth token has expired",
];

const MAX_STDERR_TAIL_LINES: usize = 32;
const CONTROL_POLL_TIMEOUT: Duration = Duration::from_millis(50);
const PREFLIGHT_TIMEOUT: Duration = Duration::from_secs(15);
const READER_JOIN_TIMEOUT: Duration = Duration::from_secs(5);
const READER_CLEANUP_JOIN_TIMEOUT: Duration = Duration::from_secs(1);
const CHILD_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const TERMINATE_GRACE: Duration = Duration::from_secs(2);
/// Supported Claude Code execution transports.
pub const CLAUDE_TRANSPORT_PTY: &str = "pty";
pub const CLAUDE_TRANSPORT_PIPE: &str = "pipe";

const LOGIN_PTY_COLS: u16 = 120;
const LOGIN_PTY_ROWS: u16 = 32;
const PTY_COLS: u16 = 120;
const PTY_ROWS: u16 = 40;
const PTY_SCROLLBACK: usize = 500;
const PTY_STARTUP_TIMEOUT: Duration = Duration::from_secs(20);
const PTY_SETTLE_AFTER_START: Duration = Duration::from_millis(300);
const PTY_PROMPT_ENTER_SETTLE: Duration = Duration::from_millis(250);
const DEFAULT_PTY_PROMPT_START_TIMEOUT: Duration = Duration::from_secs(20);
const PTY_SUBMIT_RETRY_DELAY: Duration = Duration::from_millis(2500);
const PTY_TRANSCRIPT_DRAIN_TIMEOUT: Duration = Duration::from_millis(300);
const PTY_CANCEL_WAIT_TIMEOUT: Duration = Duration::from_secs(2);
const PTY_EXIT_DRAIN_TIMEOUT: Duration = Duration::from_millis(200);
const PTY_MODAL_ENTER_DELAY: Duration = Duration::from_millis(150);

fn claude_pty_prompt_start_timeout() -> Duration {
    if let Ok(raw) = std::env::var("CHOBITS_CLAUDE_PROMPT_START_TIMEOUT_MS")
        && let Ok(ms) = raw.trim().parse::<u64>()
    {
        return Duration::from_millis(ms.max(100));
    }
    DEFAULT_PTY_PROMPT_START_TIMEOUT
}

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

fn exit_status_code(status: ExitStatus) -> i32 {
    status
        .code()
        .or_else(|| status.signal().map(|sig| -sig))
        .unwrap_or(-1)
}

/// Default host state paths mounted writable inside `bwrap` when running without an isolated account slot.
pub fn default_claude_state_dirs() -> Vec<String> {
    let mut dirs = vec![expand_user("~/.claude").to_string_lossy().into_owned()];
    if let Ok(custom) = std::env::var("CLAUDE_CONFIG_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            let expanded = expand_user(trimmed).to_string_lossy().into_owned();
            if !dirs.contains(&expanded) {
                dirs.push(expanded);
            }
        }
    }
    dirs
}

fn pty_flags() -> Vec<String> {
    ["--permission-mode", "bypassPermissions", "--dangerously-skip-permissions"]
        .into_iter()
        .map(str::to_owned)
        .collect()
}

fn pipe_flags() -> Vec<String> {
    [
        "-p", "--input-format", "text", "--output-format", "stream-json",
        "--verbose", "--disable-slash-commands",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(pty_flags())
    .collect()
}

/// Resolve the configured Claude Code execution transport:
/// `CHOBITS_CLAUDE_TRANSPORT` -> `worker.claude.transport` -> `"pty"` default.
pub fn resolve_claude_transport(cfg: &WorkerConfig) -> String {
    if let Ok(env_val) = std::env::var("CHOBITS_CLAUDE_TRANSPORT") {
        let norm = env_val.trim().to_ascii_lowercase();
        if norm == CLAUDE_TRANSPORT_PIPE || norm == CLAUDE_TRANSPORT_PTY {
            return norm;
        }
    }
    if let Some(cfg_val) = cfg
        .worker_section()
        .and_then(|w| w.get("claude"))
        .and_then(Value::as_object)
        .and_then(|c| c.get("transport"))
        .and_then(Value::as_str)
    {
        let norm = cfg_val.trim().to_ascii_lowercase();
        if norm == CLAUDE_TRANSPORT_PIPE || norm == CLAUDE_TRANSPORT_PTY {
            return norm;
        }
    }
    CLAUDE_TRANSPORT_PTY.to_owned()
}

/// Resolve the `claude` binary path:
/// `CHOBITS_CLAUDE_BIN` -> `worker.claude.binary` -> `worker.claude_bin` -> `which("claude")` -> `"claude"`.
pub fn resolve_claude_binary(cfg: &WorkerConfig) -> String {
    if let Ok(env_bin) = std::env::var("CHOBITS_CLAUDE_BIN") {
        let trimmed = env_bin.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Some(worker) = cfg.worker_section() {
        if let Some(claude_cfg) = worker.get("claude").and_then(Value::as_object)
            && let Some(bin) = claude_cfg.get("binary").and_then(Value::as_str)
        {
            let trimmed = bin.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
        if let Some(bin) = worker.get("claude_bin").and_then(Value::as_str) {
            let trimmed = bin.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    which("claude")
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|| "claude".to_owned())
}

/// Return `true` when `text` indicates that the target `claude` session no longer exists.
pub fn is_session_lost_message(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    SESSION_LOST_MARKERS.iter().any(|m| low.contains(m))
}

/// Return `true` when `text` indicates missing or expired Claude authentication.
pub fn is_auth_required_message(text: &str) -> bool {
    let low = text.trim().to_ascii_lowercase();
    if low.is_empty() {
        return false;
    }
    AUTH_REQUIRED_MARKERS.iter().any(|m| low.contains(m))
}

/// Write UTF-8 `prompt` to `stdin` and drop it for EOF, tolerating `BrokenPipe` / early exit.
pub fn deliver_stdin_best_effort(stdin: Option<ChildStdin>, prompt: &str) -> Result<(), String> {
    let mut pipe = stdin.ok_or_else(|| "Process stdin pipe is not available".to_owned())?;
    let _ = pipe.write_all(prompt.as_bytes());
    let _ = pipe.flush();
    drop(pipe);
    Ok(())
}

fn first_trimmed_str_in(params: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = params.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Extract a concise 1-line preview from Claude Code `tool_use.input` parameters.
pub fn summarize_claude_tool_input(tool_name: &str, input: Option<&Value>) -> String {
    let Some(map) = input.and_then(Value::as_object) else {
        return String::new();
    };
    if map.is_empty() {
        return String::new();
    }
    let lower_tool = tool_name.trim().to_ascii_lowercase();
    if ["bash", "command", "shell", "exec"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) = first_trimmed_str_in(map, &["command", "description", "cmd"])
    {
        return val;
    }
    if [
        "read", "write", "edit", "notebook", "file", "glob", "ls", "view",
    ]
    .iter()
    .any(|k| lower_tool.contains(k))
        && let Some(val) = first_trimmed_str_in(
            map,
            &[
                "file_path",
                "notebook_path",
                "path",
                "pattern",
                "TargetFile",
            ],
        )
    {
        let p = val.trim_end_matches('/');
        let parts: Vec<&str> = p.split('/').filter(|seg| !seg.is_empty()).collect();
        return if parts.len() >= 2 {
            format!("{}/{}", parts[parts.len() - 2], parts[parts.len() - 1])
        } else if let Some(last) = parts.last() {
            (*last).to_owned()
        } else {
            p.to_owned()
        };
    }
    if ["grep", "search", "web"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) =
            first_trimmed_str_in(map, &["pattern", "query", "url", "path", "prompt"])
    {
        return val;
    }
    if ["task", "agent", "subagent", "message"]
        .iter()
        .any(|k| lower_tool.contains(k))
        && let Some(val) = first_trimmed_str_in(
            map,
            &["description", "subagent_type", "recipient", "prompt"],
        )
    {
        return val;
    }
    if let Some(val) = first_trimmed_str_in(
        map,
        &[
            "description",
            "command",
            "file_path",
            "pattern",
            "query",
            "url",
            "path",
        ],
    ) {
        return val;
    }
    for val in map.values() {
        if let Some(s) = val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

/// Parse a Claude Code `rate_limit_event` NDJSON object into a normalized [`ParsedRateLimit`].
pub fn parse_claude_rate_limit_event(obj: &Map<String, Value>) -> Option<ParsedRateLimit> {
    let info = obj
        .get("rate_limit_info")
        .or_else(|| obj.get("rateLimitInfo"))
        .and_then(Value::as_object)
        .unwrap_or(obj);

    let status_str = info
        .get("status")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_default();
    let at_limit = info
        .get("at_limit")
        .or_else(|| info.get("atLimit"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || matches!(
            status_str.as_str(),
            "rejected" | "exhausted" | "blocked" | "rate_limited"
        );

    let remaining_opt = if let Some(rem) = info
        .get("remaining_percent")
        .or_else(|| info.get("remainingPercent"))
        .and_then(Value::as_f64)
    {
        Some(rem.clamp(0.0, 100.0))
    } else if let Some(used_pct) = info
        .get("used_percent")
        .or_else(|| info.get("usedPercent"))
        .and_then(Value::as_f64)
    {
        Some((100.0 - used_pct).clamp(0.0, 100.0))
    } else if let Some(util) = info.get("utilization").and_then(Value::as_f64) {
        let pct_used = if util <= 1.0 && util >= 0.0 {
            util * 100.0
        } else {
            util
        };
        Some((100.0 - pct_used).clamp(0.0, 100.0))
    } else {
        None
    };

    let remaining_pct = match (at_limit, remaining_opt) {
        (true, _) => 0.0,
        (false, Some(r)) => (r * 10.0).round() / 10.0,
        (false, None) => return None,
    };

    let reset_at = info
        .get("resetsAt")
        .or_else(|| info.get("resets_at"))
        .or_else(|| info.get("resetAt"))
        .or_else(|| info.get("reset_at"))
        .and_then(|v| {
            if let Some(s) = v.as_str() {
                let t = s.trim();
                if t.is_empty() {
                    return None;
                }
                if let Ok(num) = t.parse::<i64>() {
                    return epoch_to_iso(num);
                }
                return Some(t.to_owned());
            }
            v.as_i64()
                .or_else(|| v.as_f64().map(|f| f as i64))
                .and_then(epoch_to_iso)
        });

    let label = info
        .get("rateLimitType")
        .or_else(|| info.get("rate_limit_type"))
        .or_else(|| info.get("window"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Claude quota");

    let hint = if (remaining_pct - remaining_pct.trunc()).abs() < 0.05 {
        format!("{label}: {:.0}% left", remaining_pct)
    } else {
        format!("{label}: {:.1}% left", remaining_pct)
    };

    Some(ParsedRateLimit {
        remaining_pct,
        reset_at,
        health: if remaining_pct <= 0.0 {
            SlotHealth::Exhausted
        } else {
            SlotHealth::Ready
        },
        quota_hint: Some(hint),
    })
}

fn epoch_to_iso(raw: i64) -> Option<String> {
    if raw <= 0 {
        return None;
    }
    let secs = if raw > 10_000_000_000 { raw / 1000 } else { raw };
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    // Civil date from Unix days (Howard Hinnant's algorithm)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    Some(format!("{year:04}-{m:02}-{d:02}T{hh:02}:{mm:02}:{ss:02}Z"))
}

/// Parse a Claude Code model catalog into [`HarnessModelSpec`] records. Accepts the per-account
/// `<account>-cc.json` cache (`catalog.{config,state}`), the `published-*.json` wrapper
/// (`documentBytes` base64 JSON) and raw decoded catalog JSON (`surfaces.cc`).
pub fn parse_claude_model_catalog_json(val: &Value) -> Vec<HarnessModelSpec> {
    let decoded_storage: Value;
    let doc = if let Some(b64) = val.get("documentBytes").and_then(Value::as_str) {
        let Some(bytes) = decode_base64url(b64) else {
            return Vec::new();
        };
        let Ok(parsed) = serde_json::from_slice::<Value>(&bytes) else {
            return Vec::new();
        };
        decoded_storage = parsed;
        &decoded_storage
    } else {
        val
    };

    let (config, state) = if let Some(catalog) = doc.get("catalog") {
        if catalog.get("surface").and_then(Value::as_str) != Some("cc") {
            return Vec::new();
        }
        (catalog.get("config"), catalog.get("state"))
    } else {
        let cc = doc
            .get("surfaces")
            .and_then(|s| s.get("cc").or_else(|| s.get("claude_code")));
        (
            cc.and_then(|c| c.get("model_selector_config")?.get(0)),
            cc.and_then(|c| c.get("model_selector_state")?.get(0)),
        )
    };

    let default_model_id = state
        .and_then(|st| st.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut default_effort_by_model: HashMap<String, String> = HashMap::new();
    if let Some(thinking_arr) = state
        .and_then(|st| st.get("thinking_by_model"))
        .and_then(Value::as_array)
    {
        for entry in thinking_arr {
            if let (Some(id), Some(eff)) = (
                entry.get("id").and_then(Value::as_str),
                entry
                    .get("thinking")
                    .and_then(|t| t.get("effort"))
                    .and_then(Value::as_str),
            ) {
                default_effort_by_model.insert(id.trim().to_ascii_lowercase(), eff.trim().to_owned());
            }
        }
    }

    let Some(models_arr) = config
        .and_then(|cfg| cfg.get("models"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for item in models_arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if obj.get("disabled").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        let Some(id) = obj
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let key = id.to_ascii_lowercase();
        if !seen.insert(key.clone()) {
            continue;
        }
        let display_name = obj
            .get("name")
            .or_else(|| obj.get("display_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|n| {
                if n.to_ascii_lowercase().starts_with("claude") {
                    n.to_owned()
                } else {
                    format!("Claude {n}")
                }
            });

        let runtime = obj.get("runtime").and_then(Value::as_object);
        let mut efforts: Vec<String> = runtime
            .and_then(|rt| rt.get("effort_levels"))
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if efforts.is_empty()
            && let Some(opts) = obj
                .get("thinking")
                .and_then(|t| t.get("effort_options"))
                .and_then(Value::as_array)
        {
            efforts = opts
                .iter()
                .filter_map(|o| o.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
                .collect();
        }

        let default_reasoning_effort = runtime
            .and_then(|rt| rt.get("default_effort"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| default_effort_by_model.get(&key).cloned());

        let is_default = default_model_id.is_some_and(|d| d.eq_ignore_ascii_case(id));
        out.push(HarnessModelSpec {
            id: id.to_owned(),
            display_name,
            is_default,
            reasoning_efforts: efforts,
            default_reasoning_effort,
        });
    }

    if !out.is_empty() && !out.iter().any(|m| m.is_default) {
        out[0].is_default = true;
    }
    out
}

fn probe_anthropic_models_api(
    slot_home: Option<&Path>,
    models_url_override: Option<&str>,
) -> Vec<HarnessModelSpec> {
    let mut candidate_dirs = Vec::new();
    if let Some(home) = slot_home {
        candidate_dirs.push(home.join(".claude"));
    }
    if let Ok(custom) = std::env::var("CLAUDE_CONFIG_DIR")
        && !custom.trim().is_empty()
    {
        candidate_dirs.push(expand_user(custom.trim()));
    }
    candidate_dirs.push(expand_user("~/.claude"));

    for claude_dir in candidate_dirs {
        let oauth_token = fs::read_to_string(claude_dir.join(".credentials.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| {
                v.get("claudeAiOauth")
                    .and_then(|o| o.get("accessToken"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            });
        let api_key = fs::read_to_string(claude_dir.join("settings.json"))
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| {
                v.get("env")
                    .and_then(|e| e.get("ANTHROPIC_API_KEY"))
                    .and_then(Value::as_str)
                    .map(|s| s.trim().to_owned())
                    .filter(|s| !s.is_empty())
            });
        if oauth_token.is_some() || api_key.is_some() {
            let models = probe_anthropic_models_at(
                oauth_token.as_deref(),
                api_key.as_deref(),
                models_url_override,
            );
            if !models.is_empty() {
                return models;
            }
        }
    }
    Vec::new()
}

fn discover_models_from_claude_dir(claude_dir: &Path) -> Vec<HarnessModelSpec> {
    let catalog_dir = claude_dir.join("cache").join("model-catalog");
    let Ok(entries) = fs::read_dir(&catalog_dir) else {
        return Vec::new();
    };
    let mut candidates: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            let name = p
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            name.ends_with("-cc.json")
                || (name.starts_with("published-")
                    && name.ends_with(".json")
                    && name != "published-floor.json")
        })
        .collect();
    // Newest cache wins: file names are account hashes and do not order by age.
    candidates.sort_by_cached_key(|p| (fs::metadata(p).and_then(|m| m.modified()).ok(), p.clone()));
    for path in candidates.into_iter().rev() {
        if let Ok(raw) = fs::read_to_string(&path)
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
        {
            let parsed = parse_claude_model_catalog_json(&val);
            if !parsed.is_empty() {
                return parsed;
            }
        }
    }
    Vec::new()
}

fn probe_claude_slot_balance(
    status_json: Option<&Value>,
    slot_home: &Path,
    slot_id: &str,
) -> SlotBalanceReport {
    probe_claude_slot_balance_with_usage_url(status_json, slot_home, slot_id, None)
}

fn probe_claude_slot_balance_with_usage_url(
    status_json: Option<&Value>,
    slot_home: &Path,
    slot_id: &str,
    usage_url_override: Option<&str>,
) -> SlotBalanceReport {
    let claude_dir = slot_home.join(".claude");
    let creds_oauth = fs::read_to_string(claude_dir.join(".credentials.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| v.get("claudeAiOauth").cloned());

    if let Some(access_token) = creds_oauth
        .as_ref()
        .and_then(|o| o.get("accessToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Some(report) = chobits_core::probe_anthropic_oauth_usage_at(
            access_token,
            slot_id,
            usage_url_override,
        )
    {
        return report;
    }

    let auth_method = status_json
        .and_then(|v| v.get("authMethod"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let has_settings_api_key = fs::read_to_string(claude_dir.join("settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            v.get("env")
                .and_then(|e| e.get("ANTHROPIC_API_KEY"))
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
        })
        .unwrap_or(false);
    if auth_method == "api_key" || has_settings_api_key {
        return SlotBalanceReport {
            slot_id: slot_id.to_owned(),
            remaining_pct: 100.0,
            reset_at: None,
            health: SlotHealth::Ready,
            quota_hint: Some("API key (pay-as-you-go)".to_owned()),
            measured: false,
        };
    }

    let tier = status_json
        .and_then(|v| v.get("planTier").or_else(|| v.get("subscriptionType")))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            creds_oauth
                .as_ref()
                .and_then(|o| o.get("rateLimitTier").or_else(|| o.get("subscriptionType")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });
    if let Some(tier_label) = tier {
        return SlotBalanceReport {
            slot_id: slot_id.to_owned(),
            remaining_pct: 100.0,
            reset_at: None,
            health: SlotHealth::Ready,
            quota_hint: Some(format!("Claude ({tier_label})")),
            measured: false,
        };
    }

    SlotBalanceReport::unmeasured_ready(slot_id)
}

/// Inspect `claude auth status --json` output and isolated `slot_home` files to compute
/// a blinded 64-hex SHA-256 fingerprint and masked human label without exposing secrets.
pub fn inspect_claude_auth_status_and_home(
    status_json: &Value,
    slot_home: &Path,
    slot_id: &str,
) -> Result<(String, Option<String>), WorkerError> {
    let obj = status_json.as_object().ok_or_else(|| {
        WorkerError::Preflight("claude auth status did not return a JSON object".to_owned())
    })?;
    let logged_in = obj
        .get("loggedIn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !logged_in {
        return Err(WorkerError::Preflight(
            "claude auth status reports loggedIn=false".to_owned(),
        ));
    }

    let auth_method = obj
        .get("authMethod")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let email = obj
        .get("email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let org_id = obj
        .get("orgId")
        .or_else(|| obj.get("organizationUuid"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let plan = obj
        .get("planTier")
        .or_else(|| obj.get("subscriptionType"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let claude_dir = slot_home.join(".claude");
    let settings_api_key = fs::read_to_string(claude_dir.join("settings.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            v.get("env")
                .and_then(|e| e.get("ANTHROPIC_API_KEY"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty());

    let creds_token_seed = fs::read_to_string(claude_dir.join(".credentials.json"))
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|v| {
            let oauth = v.get("claudeAiOauth").and_then(Value::as_object)?;
            oauth
                .get("refreshToken")
                .or_else(|| oauth.get("accessToken"))
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
        })
        .filter(|s| !s.is_empty());

    let fingerprint = match (email, org_id) {
        (Some(e), Some(org)) => sha256_hex(&format!("claude:{}:{org}", e.to_ascii_lowercase())),
        (Some(e), None) => sha256_hex(&format!("claude:{}", e.to_ascii_lowercase())),
        (None, Some(org)) => sha256_hex(&format!("claude:org:{org}")),
        (None, None) => {
            if let Some(key) = settings_api_key.as_deref() {
                sha256_hex(&format!("claude:apikey:{key}"))
            } else if let Some(tok) = creds_token_seed.as_deref() {
                sha256_hex(&format!("claude:oauth:{tok}"))
            } else {
                hash_slot_home_contents(slot_home, "claude")
                    .unwrap_or_else(|| sha256_hex(&format!("claude:slot:{slot_id}")))
            }
        }
    };

    let suggested_label = match (email, plan) {
        (Some(e), Some(p)) => Some(format!("{} ({p})", mask_email_or_label(e))),
        (Some(e), None) => Some(mask_email_or_label(e)),
        (None, Some(p)) => Some(format!("Claude ({p})")),
        (None, None) => {
            if auth_method == "api_key" || settings_api_key.is_some() {
                Some("Anthropic API Key".to_owned())
            } else {
                None
            }
        }
    };

    Ok((fingerprint, suggested_label))
}

/// Inspect an `alacritty_terminal` [`ScreenSnapshot`] rendered during `claude` PTY login:
/// - Rejects incomplete codes (`That doesn't look like the full code...`) immediately after submission
///   so single-submit Web CLI login sessions fail fast with an actionable error instead of waiting for timeout.
/// - Auto-advances optional Claude TUI prompts (`Select login method`, `Choose the text style`,
///   or post-login `Press Enter to continue`) via `pty.send_key(TerminalKey::Enter)` at most once per screen state.
pub fn inspect_claude_alacritty_login_screen(
    snap: &ScreenSnapshot,
    pty: &PtySession,
    code_submitted: bool,
    auto_advanced_prompts: &Mutex<HashSet<String>>,
) -> Result<(), String> {
    let text = snap.visible_text.trim();
    if text.is_empty() {
        return Ok(());
    }
    let lower = text.to_ascii_lowercase();

    if code_submitted {
        if lower.contains("that doesn't look like the full code")
            || lower.contains("including the # in the middle")
        {
            return Err(
                "Claude authorization code is incomplete: copy the full code including '#' in the middle"
                    .to_owned(),
            );
        }
        if (lower.contains("login successful") || lower.contains("logged in"))
            && (lower.contains("press enter") || lower.contains("continue"))
        {
            let mut seen = lock_unpoisoned(auto_advanced_prompts);
            if seen.insert("post_login_enter".to_owned()) {
                let _ = pty.send_key(TerminalKey::Enter);
            }
        }
        return Ok(());
    }

    let challenge: LoginSnapshotPayload = extract_sanitized_login_challenge(text, snap.exited);
    if challenge.auth_url.is_none() && snap.exited.is_none() {
        for (marker, tag) in [
            ("select login method", "pre_select_login_method"),
            ("choose the text style", "pre_choose_theme"),
            ("press enter to continue", "pre_press_enter"),
        ] {
            if lower.contains(marker) {
                let mut seen = lock_unpoisoned(auto_advanced_prompts);
                if seen.insert(tag.to_owned()) {
                    let _ = pty.send_key(TerminalKey::Enter);
                }
                break;
            }
        }
    }

    Ok(())
}

/// Drive an interactive `claude auth login` session inside `chobits-core`'s
/// `alacritty_terminal`-backed [`PtySession`], reading the OAuth `code#state` from `code_provider`
/// once the sanitized OAuth URL appears on the virtual terminal screen.
pub fn drive_claude_login_with_alacritty<F>(
    adapter: &ClaudeWorkerAdapter,
    slot_home: &Path,
    timeout: Duration,
    code_provider: F,
) -> Result<InspectedSlotAuth, WorkerError>
where
    F: FnOnce(&LoginSnapshotPayload) -> Result<String, WorkerError>,
{
    ensure_slot_home_dir(slot_home)?;
    let (raw_cmd, extra_env) = adapter.build_login_command(slot_home)?;
    let launch_cmd = adapter.cfg.harness_utility_command(&raw_cmd, Some(slot_home))?;

    let pty_cfg = PtyConfig {
        cols: LOGIN_PTY_COLS,
        rows: LOGIN_PTY_ROWS,
        scrollback: 500,
        working_dir: Some(slot_home.to_path_buf()),
        env: extra_env,
        scrub_env: true,
        replace_env: false,
        term: "xterm-256color".to_owned(),
    };

    let pty = PtySession::spawn(&launch_cmd[0], &launch_cmd[1..], pty_cfg)
        .map_err(|e| WorkerError::Preflight(format!("Failed to spawn alacritty PTY login: {e}")))?;

    let deadline = Instant::now() + timeout;
    let auto_advanced = Mutex::new(HashSet::new());
    let mut code_fn = Some(code_provider);
    let mut code_submitted = false;
    let mut last_gen: Option<u64> = None;

    let exit_code = loop {
        if Instant::now() >= deadline {
            pty.terminate(Duration::from_millis(300));
            return Err(WorkerError::Preflight(
                "Claude PTY login timed out waiting for completion".to_owned(),
            ));
        }

        let cur_gen = pty.screen_generation();
        if last_gen != Some(cur_gen) {
            last_gen = Some(cur_gen);
            let snap = pty.snapshot();
            if let Err(msg) =
                inspect_claude_alacritty_login_screen(&snap, &pty, code_submitted, &auto_advanced)
            {
                pty.terminate(Duration::from_millis(300));
                return Err(WorkerError::Preflight(msg));
            }
            let challenge = extract_sanitized_login_challenge(&snap.visible_text, snap.exited);
            if !code_submitted
                && (challenge.auth_url.is_some() || challenge.awaiting_code)
                && let Some(provider) = code_fn.take()
            {
                let raw_code = provider(&challenge)?;
                let validated = validate_oauth_login_submission(&raw_code)?;
                code_submitted = true;
                if !(is_local_oauth_callback_url(&validated)
                    && try_deliver_local_oauth_callback(&validated))
                {
                    pty.write_str(&validated).map_err(|e| {
                        WorkerError::Preflight(format!("Failed writing OAuth code to PTY: {e}"))
                    })?;
                    pty.send_key(TerminalKey::Enter).map_err(|e| {
                        WorkerError::Preflight(format!("Failed sending Enter to PTY: {e}"))
                    })?;
                }
            }
        }

        if let Ok(Some(code)) = pty.try_wait() {
            break code;
        }
        let rem = deadline
            .saturating_duration_since(Instant::now())
            .min(Duration::from_millis(100));
        let (_, maybe_exit, reader_done) = pty.wait_screen_change(cur_gen, rem);
        if let Some(code) = maybe_exit {
            break code;
        }
        if reader_done {
            if let Ok(code) = pty.wait_exit(Duration::from_millis(500)) {
                break code;
            }
        }
    };

    if exit_code != 0 {
        return Err(WorkerError::Preflight(format!(
            "claude auth login exited with code {exit_code}"
        )));
    }
    adapter.verify_and_inspect_slot(slot_home, "cli-login")
}

/// Interactive terminal CLI helper (`claude-chan login [--slot-home <DIR>]`) powered by `alacritty_terminal`.
pub fn run_interactive_cli_login_via_alacritty(
    adapter: &ClaudeWorkerAdapter,
    slot_home: &Path,
) -> anyhow::Result<InspectedSlotAuth> {
    let inspected = drive_claude_login_with_alacritty(
        adapter,
        slot_home,
        Duration::from_secs(5 * 60),
        |challenge| {
            if let Some(url) = challenge.auth_url.as_deref() {
                eprintln!("Open this URL in your browser to sign in to Claude:\n  {url}");
            }
            if let Some(dc) = challenge.device_code.as_deref() {
                eprintln!("Device code: {dc}");
            }
            eprint!("Paste the authorization code (including '#' in the middle) and press Enter: ");
            let _ = io::stderr().flush();
            let mut line = String::new();
            io::stdin()
                .lock()
                .read_line(&mut line)
                .map_err(|e| WorkerError::Preflight(format!("Failed reading stdin: {e}")))?;
            Ok(line)
        },
    )?;
    Ok(inspected)
}

fn spawn_line_reader<R, F>(
    stream: R,
    on_line: F,
    max_bytes: usize,
) -> (JoinHandle<()>, mpsc::Receiver<()>)
where
    R: Read + Send + 'static,
    F: FnMut(String) + Send + 'static,
{
    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        read_stream_lines(stream, on_line, max_bytes);
        let _ = done_tx.send(());
    });
    (handle, done_rx)
}

fn spawn_json_line_reader<R, F>(
    stream: R,
    on_line: F,
    cfg: JsonStreamConfig,
) -> (JoinHandle<()>, mpsc::Receiver<()>)
where
    R: Read + Send + 'static,
    F: FnMut(JsonStreamLine) + Send + 'static,
{
    let (done_tx, done_rx) = mpsc::channel();
    let handle = thread::spawn(move || {
        read_json_stream_lines(stream, on_line, cfg);
        let _ = done_tx.send(());
    });
    (handle, done_rx)
}

fn join_reader_timeout(
    handle: Option<JoinHandle<()>>,
    done_rx: Option<mpsc::Receiver<()>>,
    timeout: Duration,
) {
    if let Some(rx) = done_rx {
        if rx.recv_timeout(timeout).is_ok()
            && let Some(h) = handle
        {
            let _ = h.join();
        }
    } else if let Some(h) = handle {
        let _ = h.join();
    }
}

fn terminate_proc_slot(proc_slot: &Mutex<Option<Child>>) {
    let mut guard = lock_unpoisoned(proc_slot);
    if let Some(child) = guard.as_mut() {
        terminate_child_process_group(child, TERMINATE_GRACE);
    }
}

fn try_wait_proc_slot(proc_slot: &Mutex<Option<Child>>) -> Option<ExitStatus> {
    let mut guard = lock_unpoisoned(proc_slot);
    let child = guard.as_mut()?;
    child.try_wait().ok().flatten()
}

fn wait_proc_slot_timeout(
    proc_slot: &Mutex<Option<Child>>,
    timeout: Duration,
) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = try_wait_proc_slot(proc_slot) {
            return Some(status);
        }
        if Instant::now() >= deadline {
            return try_wait_proc_slot(proc_slot);
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn trigger_abort(
    reason: &str,
    abort_reason: &Mutex<Option<String>>,
    aborted: &AtomicBool,
    proc_slot: &Mutex<Option<Child>>,
) {
    if !reason.is_empty() {
        let mut r = lock_unpoisoned(abort_reason);
        if r.is_none() {
            *r = Some(reason.to_owned());
        }
    }
    aborted.store(true, Ordering::Release);
    terminate_proc_slot(proc_slot);
}

fn run_with_timeout(
    cmd: &[String],
    cwd: Option<&Path>,
    env: &HashMap<String, String>,
    timeout: Duration,
    capture_pipes: bool,
) -> Result<Option<(ExitStatus, Vec<u8>, Vec<u8>)>, String> {
    let (stdout_cfg, stderr_cfg) = if capture_pipes {
        (Stdio::piped(), Stdio::piped())
    } else {
        (Stdio::null(), Stdio::null())
    };
    let mut child = get_default_spawner()
        .spawn(cmd, cwd, Some(env), Stdio::null(), stdout_cfg, stderr_cfg)
        .map_err(|e| e.to_string())?;

    let t_out = child.stdout.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        })
    });
    let t_err = child.stderr.take().map(|mut s| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = s.read_to_end(&mut buf);
            buf
        })
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    terminate_child_process_group(&mut child, TERMINATE_GRACE);
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                terminate_child_process_group(&mut child, TERMINATE_GRACE);
                return Err(e.to_string());
            }
        }
    };

    let Some(status) = status else {
        return Ok(None);
    };
    let out = t_out.and_then(|h| h.join().ok()).unwrap_or_default();
    let err = t_err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Some((status, out, err)))
}

fn push_stderr_tail(tail: &mut VecDeque<String>, line: String) {
    tail.push_back(line);
    while tail.len() > MAX_STDERR_TAIL_LINES {
        tail.pop_front();
    }
}

fn parse_json_object_line(line: &str) -> Option<Map<String, Value>> {
    let stripped = line.trim();
    if !stripped.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(stripped) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

fn validate_effort_hint(ctx: &TurnContext) -> Result<Option<String>, String> {
    let Some(raw) = ctx.reasoning_effort_hint() else {
        return Ok(None);
    };
    let norm = raw.trim().to_ascii_lowercase();
    if norm == "none" {
        return Ok(None);
    }
    if VALID_CLAUDE_EFFORTS.contains(&norm.as_str()) {
        Ok(Some(norm))
    } else {
        Err(format!("Unsupported claude reasoning effort hint: {raw:?}"))
    }
}

fn extract_claude_session_id(obj: &Map<String, Value>) -> String {
    for key in ["session_id", "sessionId", "conversation_id"] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    String::new()
}

struct PendingToolCall {
    name: String,
    detail: String,
    started_at: Instant,
}

#[derive(Default)]
struct TurnParseState {
    resume_confirmed: bool,
    suppress_session_bind: bool,
    held_frames: Vec<String>,
    held_status_events: Vec<WorkerStatusEvent>,
    held_usage: Option<WorkerRunUsage>,
    observed_sid: String,
    streamed_deltas: Vec<String>,
    last_assistant_text: String,
    result_response: Option<String>,
    result_is_error: bool,
    result_subtype: String,
    result_error: String,
    terminal_reason: String,
    api_error_status: Option<u64>,
    saw_session_lost: bool,
    session_lost_summary: String,
    saw_auth_error: bool,
    auth_error_summary: String,
    pending_tools: HashMap<String, PendingToolCall>,
    thought_seq: u64,
    response_seq: u64,
    stderr_lines: VecDeque<String>,
    usage_acc: chobits_core::UsageAccumulator,
}

impl TurnParseState {
    fn new(bound_sid: &str, is_resume: bool, suppress_session_bind: bool) -> Self {
        Self {
            resume_confirmed: !is_resume,
            suppress_session_bind,
            observed_sid: bound_sid.to_owned(),
            ..Default::default()
        }
    }

    fn confirm_resume(&mut self) -> (Vec<String>, Vec<WorkerStatusEvent>) {
        if self.resume_confirmed {
            return (Vec::new(), Vec::new());
        }
        self.resume_confirmed = true;
        let frames = std::mem::take(&mut self.held_frames);
        let statuses = std::mem::take(&mut self.held_status_events);
        (frames, statuses)
    }

    fn take_held_usage(&mut self) -> Option<WorkerRunUsage> {
        if self.resume_confirmed {
            self.held_usage.take()
        } else {
            None
        }
    }

    fn emit_usage_or_hold(
        &mut self,
        usage: Option<WorkerRunUsage>,
        out: &mut Option<WorkerRunUsage>,
    ) {
        let Some(u) = usage else {
            return;
        };
        if self.resume_confirmed {
            *out = Some(u);
        } else {
            self.held_usage = Some(u);
        }
    }

    fn emit_or_hold(&mut self, line: String, out: &mut Vec<String>) {
        if self.resume_confirmed {
            out.push(line);
        } else {
            self.held_frames.push(line);
        }
    }

    fn emit_status_or_hold(&mut self, ev: WorkerStatusEvent, out: &mut Vec<WorkerStatusEvent>) {
        if self.resume_confirmed {
            out.push(ev);
        } else {
            self.held_status_events.push(ev);
        }
    }
}

struct TurnCleanup<'a> {
    adapter: &'a ClaudeWorkerAdapter,
    ctx: &'a TurnContext,
    abort_tok: u64,
    proc_slot: Arc<Mutex<Option<Child>>>,
    out_join: Option<JoinHandle<()>>,
    out_done: Option<mpsc::Receiver<()>>,
    err_join: Option<JoinHandle<()>>,
    err_done: Option<mpsc::Receiver<()>>,
    _agent_turn_guard: Option<ActiveTurnGuard>,
}

impl Drop for TurnCleanup<'_> {
    fn drop(&mut self) {
        self.ctx.set_abort_handler(None);
        self.adapter.unregister_abort(self.abort_tok);
        if try_wait_proc_slot(&self.proc_slot).is_none() {
            terminate_proc_slot(&self.proc_slot);
        }
        join_reader_timeout(
            self.out_join.take(),
            self.out_done.take(),
            READER_CLEANUP_JOIN_TIMEOUT,
        );
        join_reader_timeout(
            self.err_join.take(),
            self.err_done.take(),
            READER_CLEANUP_JOIN_TIMEOUT,
        );
    }
}

/// Build inline `--settings <json>` hybrid hooks configuration for interactive Claude PTY mode.
///
/// Uses `"type": "command"` for `SessionStart`/`SessionEnd` (since HTTP hooks silently break
/// lifecycle hooks in Claude Code 2.1.347) and `"type": "http"` for turn/tool hooks.
pub fn build_claude_hooks_settings_json(hook_url: &str, relay_cmd: &str) -> String {
    let cmd_hook = || {
        json!([{
            "hooks": [{
                "type": "command",
                "command": relay_cmd,
                "timeout": 10,
            }]
        }])
    };
    let http_hook = || {
        json!([{
            "hooks": [{
                "type": "http",
                "url": hook_url,
                "timeout": 10,
            }]
        }])
    };
    let http_tool_hook = || {
        json!([{
            "matcher": "",
            "hooks": [{
                "type": "http",
                "url": hook_url,
                "timeout": 10,
            }]
        }])
    };
    serde_json::to_string(&json!({
        "hooks": {
            "SessionStart": cmd_hook(),
            "SessionEnd": cmd_hook(),
            "UserPromptSubmit": http_hook(),
            "PreToolUse": http_tool_hook(),
            "PostToolUse": http_tool_hook(),
            "PostToolUseFailure": http_tool_hook(),
            "Stop": http_hook(),
        }
    }))
    .expect("serialize Claude hooks settings JSON")
}

fn build_claude_pty_raw_cmd(
    resolved_bin: &str,
    perm_flags: &[String],
    settings_json: &str,
    is_resume: bool,
    bound_sid: &str,
    model_hint: Option<&str>,
    effort_hint: Option<&str>,
) -> Vec<String> {
    let mut cmd = Vec::with_capacity(perm_flags.len() + 10);
    cmd.push(resolved_bin.to_owned());
    cmd.extend(perm_flags.iter().cloned());
    cmd.push("--settings".to_owned());
    cmd.push(settings_json.to_owned());
    if is_resume {
        cmd.push("--resume".to_owned());
        cmd.push(bound_sid.to_owned());
    }
    if let Some(model) = model_hint {
        cmd.push("--model".to_owned());
        cmd.push(model.to_owned());
    }
    if let Some(effort) = effort_hint {
        cmd.push("--effort".to_owned());
        cmd.push(effort.to_owned());
    }
    cmd
}

const PTY_MODAL_SETTLE_DELAY: Duration = Duration::from_millis(250);
const PTY_MODAL_CONFIRM_ATTEMPTS: usize = 6;

fn modal_selection_state(visible_text: &str, accept_needle: &str) -> (bool, bool) {
    let lower = visible_text.to_ascii_lowercase();
    let mut accept_selected = false;
    let mut other_selected = false;
    for line in lower.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('>') || trimmed.starts_with('❯') {
            if trimmed.contains(accept_needle) {
                accept_selected = true;
            } else {
                other_selected = true;
            }
        }
    }
    (accept_selected, other_selected)
}

/// Confirm a Claude Code Yes/No modal (`workspace_trust`, `bypass_permissions`) without
/// racing Claude's ~150ms post-render terminal probe reset (which snaps selection back
/// to `No, exit` if `Down` is sent immediately on first paint).
///
/// Waits for the modal to settle, advances selection until `accept_needle` is highlighted,
/// verifies the highlight stays on `accept_needle` across a second snapshot, and only then
/// presses `Enter`.
fn confirm_claude_choice_modal(pty: &PtySession, accept_needle: &str) {
    thread::sleep(PTY_MODAL_SETTLE_DELAY);
    for _ in 0..PTY_MODAL_CONFIRM_ATTEMPTS {
        let gen_before = pty.screen_generation();
        let snap = pty.snapshot();
        if snap.exited.is_some() {
            return;
        }
        let (accept_selected, other_selected) =
            modal_selection_state(&snap.visible_text, accept_needle);
        if accept_selected && !other_selected {
            thread::sleep(PTY_MODAL_ENTER_DELAY);
            let verify = pty.snapshot();
            if verify.exited.is_some() {
                return;
            }
            let (still_accept, still_other) =
                modal_selection_state(&verify.visible_text, accept_needle);
            if still_accept && !still_other {
                let _ = pty.send_key(TerminalKey::Enter);
                return;
            }
            continue;
        }
        if !accept_selected && !other_selected {
            // Minimal modal layout without a visible `>`/`❯` cursor glyph.
            let _ = pty.send_key(TerminalKey::Down);
            thread::sleep(PTY_MODAL_ENTER_DELAY);
            let _ = pty.send_key(TerminalKey::Enter);
            return;
        }
        let _ = pty.send_key(TerminalKey::Down);
        thread::sleep(PTY_MODAL_ENTER_DELAY);
        if pty.screen_generation() == gen_before {
            // Non-redrawing PTY (e.g. simple mock without interactive selection redraw).
            let _ = pty.send_key(TerminalKey::Enter);
            return;
        }
    }
}

/// Dismiss known Claude Code interactive startup modals using `VirtualTerminal` `visible_text`.
/// Each modal type is answered at most once per session.
pub fn handle_claude_startup_modals(
    snap: &ScreenSnapshot,
    pty: &PtySession,
    handled_modals: &Mutex<HashSet<String>>,
) -> Option<&'static str> {
    if snap.exited.is_some() {
        return None;
    }
    let lower = snap.visible_text.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return None;
    }
    let candidates: [(&str, bool); 5] = [
        (
            "onboarding_theme",
            lower.contains("choose the text style")
                || lower.contains("to change this later, run /theme"),
        ),
        (
            "onboarding_security_notes",
            lower.contains("security notes:")
                && (lower.contains("claude can make mistakes")
                    || lower.contains("prompt injection")),
        ),
        (
            "workspace_trust",
            lower.contains("quick safety check")
                || lower.contains("yes, i trust this folder")
                || lower.contains("do you trust the contents of this project")
                || lower.contains("trust this project"),
        ),
        (
            "bypass_permissions",
            lower.contains("bypass permissions mode") || lower.contains("yes, i accept"),
        ),
        (
            "fullscreen_renderer",
            lower.contains("try the new fullscreen renderer"),
        ),
    ];
    let modal = {
        let mut seen = lock_unpoisoned(handled_modals);
        candidates
            .into_iter()
            .find_map(|(tag, matched)| (matched && seen.insert(tag.to_owned())).then_some(tag))
    }?;
    match modal {
        "onboarding_theme" | "onboarding_security_notes" => {
            thread::sleep(PTY_MODAL_SETTLE_DELAY);
            let _ = pty.send_key(TerminalKey::Enter);
        }
        "workspace_trust" => {
            confirm_claude_choice_modal(pty, "yes, i trust this folder");
        }
        "bypass_permissions" => {
            confirm_claude_choice_modal(pty, "yes, i accept");
        }
        _ => {
            thread::sleep(PTY_MODAL_SETTLE_DELAY);
            let _ = pty.send_key(TerminalKey::Down);
            thread::sleep(PTY_MODAL_ENTER_DELAY);
            let _ = pty.send_key(TerminalKey::Enter);
        }
    }
    Some(modal)
}

/// Mark Claude Code's first-run onboarding complete and trust the authorized workspace
/// directory in a slot's `.claude/.claude.json` when that file already exists.
///
/// `claude auth login` creates `.claude.json` without `hasCompletedOnboarding` or project
/// trust entries, which otherwise causes interactive PTY runs to stop at startup modals
/// before firing `SessionStart`. Best-effort: never fails a turn if the file is absent
/// or cannot be rewritten.
fn ensure_claude_onboarding_completed(slot_home: &Path, working_dir: &Path) {
    let claude_dir = slot_home.join(".claude");
    let config_path = claude_dir.join(".claude.json");
    let Ok(meta) = fs::symlink_metadata(&config_path) else {
        return;
    };
    if !meta.is_file() {
        return;
    }
    let Ok(raw) = fs::read_to_string(&config_path) else {
        return;
    };
    let Ok(mut val) = serde_json::from_str::<Value>(&raw) else {
        return;
    };
    let Some(obj) = val.as_object_mut() else {
        return;
    };
    let mut changed = false;
    if obj.get("hasCompletedOnboarding").and_then(Value::as_bool) != Some(true) {
        obj.insert("hasCompletedOnboarding".to_owned(), Value::Bool(true));
        changed = true;
    }
    let ws_key = working_dir.to_string_lossy().into_owned();
    if !ws_key.is_empty() {
        let projects = obj
            .entry("projects".to_owned())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Some(projects_map) = projects.as_object_mut() {
            let entry = projects_map
                .entry(ws_key)
                .or_insert_with(|| Value::Object(serde_json::Map::new()));
            if let Some(entry_map) = entry.as_object_mut()
                && entry_map
                    .get("hasTrustDialogAccepted")
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                entry_map.insert("hasTrustDialogAccepted".to_owned(), Value::Bool(true));
                changed = true;
            }
        }
    }
    if !changed {
        return;
    }
    let Ok(mut serialized) = serde_json::to_string_pretty(&val) else {
        return;
    };
    serialized.push('\n');

    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = claude_dir.join(format!(
        ".claude.json.tmp.{}.{nonce}",
        std::process::id()
    ));
    #[cfg(unix)]
    let write_res = {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&tmp_path)
            .and_then(|mut f| f.write_all(serialized.as_bytes()))
    };
    #[cfg(not(unix))]
    let write_res = fs::write(&tmp_path, serialized.as_bytes());
    if write_res.is_ok() {
        if fs::rename(&tmp_path, &config_path).is_err() {
            let _ = fs::remove_file(&tmp_path);
        }
    } else {
        let _ = fs::remove_file(&tmp_path);
    }
}

struct WarmClaudePty {
    pty: PtySession,
    hook_session: HookSessionHandle,
    agent_session: AgentSessionHandle,
    transcript: Mutex<TranscriptTailer>,
    observed_sid: Mutex<String>,
    handled_modals: Mutex<HashSet<String>>,
    hook_cursor: Mutex<usize>,
    closed: AtomicBool,
}

impl WarmClaudePty {
    fn new(
        pty: PtySession,
        hook_session: HookSessionHandle,
        agent_session: AgentSessionHandle,
        initial_sid: &str,
    ) -> Self {
        Self {
            pty,
            hook_session,
            agent_session,
            transcript: Mutex::new(TranscriptTailer::new()),
            observed_sid: Mutex::new(initial_sid.to_owned()),
            handled_modals: Mutex::new(HashSet::new()),
            hook_cursor: Mutex::new(0),
            closed: AtomicBool::new(false),
        }
    }

    fn set_observed_sid(&self, sid: &str) {
        let trimmed = sid.trim();
        if !trimmed.is_empty() {
            *lock_unpoisoned(&self.observed_sid) = trimmed.to_owned();
        }
    }

    fn get_observed_sid(&self) -> String {
        lock_unpoisoned(&self.observed_sid).clone()
    }
}

#[derive(Clone)]
struct WarmClaudePtyHandle(Arc<WarmClaudePty>);

impl std::ops::Deref for WarmClaudePtyHandle {
    type Target = WarmClaudePty;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl WarmChild for WarmClaudePtyHandle {
    fn is_alive(&self) -> bool {
        !self.0.closed.load(Ordering::Acquire) && self.0.pty.is_alive()
    }

    fn close(&self) {
        self.0.closed.store(true, Ordering::Release);
        self.0.hook_session.set_responder(None);
        lock_unpoisoned(&self.0.transcript).close_file();
        self.0.pty.terminate(TERMINATE_GRACE);
    }
}

#[derive(Default)]
struct SteerQueueState {
    pending: VecDeque<(u64, String)>,
    stop_decisions: VecDeque<bool>,
    injected_seqs: Vec<u64>,
}

struct PtyTurnAbortGuard<'a> {
    adapter: &'a ClaudeWorkerAdapter,
    ctx: &'a TurnContext,
    abort_tok: u64,
    _agent_turn_guard: Option<ActiveTurnGuard>,
}

impl Drop for PtyTurnAbortGuard<'_> {
    fn drop(&mut self) {
        self.ctx.set_abort_handler(None);
        self.adapter.unregister_abort(self.abort_tok);
    }
}

fn extract_hook_string(payload: &Value, keys: &[&str]) -> Option<String> {
    for key in keys {
        if let Some(s) = payload.get(*key).and_then(Value::as_str) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn trigger_pty_abort(
    reason: &str,
    abort_reason: &Mutex<Option<String>>,
    aborted: &AtomicBool,
    active_pty: &Mutex<Option<WarmClaudePtyHandle>>,
) {
    if !reason.is_empty() {
        let mut r = lock_unpoisoned(abort_reason);
        if r.is_none() {
            *r = Some(reason.to_owned());
        }
    }
    aborted.store(true, Ordering::Release);
    let maybe_child = lock_unpoisoned(active_pty).clone();
    if let Some(child) = maybe_child {
        child.close();
    }
}

fn drain_pty_screen_after_exit(pty: &PtySession, last_gen: u64) -> ScreenSnapshot {
    let deadline = Instant::now() + PTY_EXIT_DRAIN_TIMEOUT;
    let mut cur_gen = last_gen;
    loop {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        let rem = deadline.saturating_duration_since(now);
        let (next_gen, _, reader_done) =
            pty.wait_screen_change(cur_gen, rem.min(Duration::from_millis(25)));
        cur_gen = next_gen;
        if reader_done {
            break;
        }
    }
    pty.snapshot()
}

/// Chobits worker adapter for Anthropic Claude Code CLI (`claude`).
pub struct ClaudeWorkerAdapter {
    pub cfg: WorkerConfig,
    pub harness_name: String,
    pub claude_bin: String,
    hook_bridge: Arc<HookBridgeServer>,
    agent_bridge: Arc<AgentBridgeServer>,
    warm_pool: WarmSessionPool<WarmClaudePtyHandle>,
    active_aborts: Mutex<(u64, HashMap<u64, (Option<String>, AbortCallback)>)>,
    login_auto_prompts: Mutex<HashSet<String>>,
    #[cfg(test)]
    env_override: Mutex<Option<HashMap<String, String>>>,
    #[cfg(test)]
    prompt_start_timeout_override: Mutex<Option<Duration>>,
}

impl ClaudeWorkerAdapter {
    pub fn new(cfg: WorkerConfig, claude_bin: impl Into<String>) -> Self {
        let harness_name = cfg.harness_name.clone();
        let hook_bridge =
            HookBridgeServer::bind().expect("failed to bind Claude hook bridge loopback server");
        let agent_bridge = AgentBridgeServer::bind(&cfg.server_url)
            .expect("failed to bind Claude agent bridge loopback server");
        let warm_pool = WarmSessionPool::new(
            cfg.max_warm_sessions,
            Duration::from_secs(cfg.session_idle_ttl_secs),
        );
        Self {
            cfg,
            harness_name,
            claude_bin: claude_bin.into(),
            hook_bridge,
            agent_bridge,
            warm_pool,
            active_aborts: Mutex::new((0, HashMap::new())),
            login_auto_prompts: Mutex::new(HashSet::new()),
            #[cfg(test)]
            env_override: Mutex::new(None),
            #[cfg(test)]
            prompt_start_timeout_override: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn set_prompt_start_timeout_for_test(&self, timeout: Option<Duration>) {
        *lock_unpoisoned(&self.prompt_start_timeout_override) = timeout;
    }

    fn effective_prompt_start_timeout(&self) -> Duration {
        #[cfg(test)]
        if let Some(ov) = *lock_unpoisoned(&self.prompt_start_timeout_override) {
            return ov;
        }
        claude_pty_prompt_start_timeout()
    }

    pub fn resolve_binary(&self) -> Option<String> {
        which(&self.claude_bin).map(|p| p.to_string_lossy().into_owned())
    }

    fn register_abort(&self, slot_id: Option<&str>, cb: AbortCallback) -> u64 {
        let mut st = lock_unpoisoned(&self.active_aborts);
        st.0 += 1;
        let tok = st.0;
        st.1.insert(tok, (slot_id.map(ToOwned::to_owned), cb));
        tok
    }

    fn unregister_abort(&self, tok: u64) {
        let mut st = lock_unpoisoned(&self.active_aborts);
        st.1.remove(&tok);
    }

    fn resolve_active_slot_home(&self, ctx: &TurnContext) -> Result<Option<PathBuf>, String> {
        let Some(raw_slot) = ctx.account_slot_id.as_deref() else {
            return Ok(None);
        };
        let slot_id = validate_slot_id(raw_slot).map_err(|e| e.to_string())?;
        let home = resolve_slot_home(&ctx.config, &self.harness_name, slot_id)
            .map_err(|e| e.to_string())?;
        if !slot_home_has_credentials(&home) {
            ctx.report_slot_balance(build_logged_out_balance_report(
                slot_id,
                "Account slot credentials missing or logged out",
            ));
            return Err(format!("Account slot '{slot_id}' is not logged in"));
        }
        let _ = ensure_slot_home_dir(&home);
        let _ = ensure_slot_home_dir(&home.join(".claude"));
        Ok(Some(home))
    }

    fn apply_slot_env(env: &mut HashMap<String, String>, slot_home: &Path) {
        let home_str = slot_home.to_string_lossy().into_owned();
        let claude_dir_str = slot_home.join(".claude").to_string_lossy().into_owned();
        env.insert("HOME".to_owned(), home_str);
        env.insert("CLAUDE_CONFIG_DIR".to_owned(), claude_dir_str);
        env.insert("DBUS_SESSION_BUS_ADDRESS".to_owned(), String::new());
        env.remove("ANTHROPIC_API_KEY");
        env.remove("CLAUDE_CODE_OAUTH_TOKEN");
    }

    fn scrubbed_env_for_child(&self, ctx: Option<&TurnContext>) -> HashMap<String, String> {
        #[cfg(test)]
        if let Some(ov) = lock_unpoisoned(&self.env_override).as_ref() {
            let mut env = scrub_child_environment(Some(ov));
            env.insert("IS_SANDBOX".to_owned(), "1".to_owned());
            env.insert("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned());
            env.insert("NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned());
            return env;
        }
        let mut env = match ctx {
            Some(c) => c.scrubbed_env(),
            None => scrub_child_environment(None),
        };
        env.insert("IS_SANDBOX".to_owned(), "1".to_owned());
        env.insert("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned());
        env.insert("NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned());
        env
    }

    #[cfg(test)]
    fn set_env_override_for_test(&self, env: Option<HashMap<String, String>>) {
        *lock_unpoisoned(&self.env_override) = env;
    }

    fn report_slot_error_if_needed(
        ctx: &TurnContext,
        err_msg: &str,
        api_error_status: Option<u64>,
    ) {
        let Some(slot_id) = ctx.account_slot_id.as_deref() else {
            return;
        };
        if api_error_status == Some(429) || is_rate_limit_error(err_msg) {
            ctx.report_slot_balance(build_exhausted_balance_report(slot_id, err_msg));
        } else if api_error_status == Some(401)
            || is_auth_expired_error(err_msg)
            || is_auth_required_message(err_msg)
        {
            ctx.report_slot_balance(build_auth_expired_balance_report(slot_id, err_msg));
        } else if is_timeout_or_unavailable_error(err_msg) {
            ctx.report_slot_balance(build_unavailable_balance_report(slot_id, err_msg));
        }
    }

    pub fn check_launch_preflight_with_env(
        &self,
        env: &HashMap<String, String>,
    ) -> Result<(), WorkerError> {
        let Some(resolved_bin) = self.resolve_binary() else {
            return Err(WorkerError::Preflight(format!(
                "claude binary not found: {}",
                self.claude_bin
            )));
        };

        for env_key in ["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"] {
            if env
                .get(env_key)
                .is_some_and(|val| !val.trim().is_empty())
            {
                return Ok(());
            }
        }

        let cmd = vec![
            resolved_bin,
            "auth".to_owned(),
            "status".to_owned(),
            "--json".to_owned(),
        ];
        let cmd = self.cfg.harness_utility_command(&cmd, None)?;
        let outcome =
            run_with_timeout(&cmd, None, env, PREFLIGHT_TIMEOUT, true).map_err(|err| {
                WorkerError::Preflight(format!("failed to invoke claude auth status: {err}"))
            })?;
        let Some((status, stdout, stderr)) = outcome else {
            return Err(WorkerError::Preflight(
                "claude auth status timed out after 15s".to_owned(),
            ));
        };

        let out_txt = String::from_utf8_lossy(&stdout);
        let parsed_json = out_txt
            .trim()
            .starts_with('{')
            .then(|| serde_json::from_str::<Value>(out_txt.trim()).ok())
            .flatten();

        let logged_in = parsed_json
            .as_ref()
            .and_then(|v| v.get("loggedIn"))
            .and_then(Value::as_bool)
            .unwrap_or_else(|| status.success());

        if !status.success() || !logged_in {
            let err_txt = String::from_utf8_lossy(&stderr).trim().to_owned();
            let detail = if !err_txt.is_empty() {
                err_txt
            } else {
                "not logged in".to_owned()
            };
            return Err(WorkerError::ProviderLogin(format!(
                "claude authentication required: {detail} (run 'claude auth login' or set ANTHROPIC_API_KEY)"
            )));
        }

        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn run_claude_subprocess(
        &self,
        ctx: &TurnContext,
        sandboxed_cmd: &[String],
        child_env: &HashMap<String, String>,
        prompt: &str,
        bound_sid: &str,
        is_resume: bool,
        suppress_session_bind: bool,
        proc_slot: &Arc<Mutex<Option<Child>>>,
        aborted: &Arc<AtomicBool>,
        abort_reason: &Arc<Mutex<Option<String>>>,
        cleanup: &mut TurnCleanup<'_>,
    ) -> TurnResult {
        let parse_state = Arc::new(Mutex::new(TurnParseState::new(
            bound_sid,
            is_resume,
            suppress_session_bind,
        )));

        let mut child = match ctx.spawner().spawn(
            sandboxed_cmd,
            Some(&ctx.working_dir),
            Some(child_env),
            Stdio::piped(),
            Stdio::piped(),
            Stdio::piped(),
        ) {
            Ok(c) => c,
            Err(err) => {
                return TurnResult::failed(
                    format!("Failed to spawn claude: {err}"),
                    ctx.make_binding(if suppress_session_bind { "" } else { bound_sid }),
                );
            }
        };

        let stdin_pipe = child.stdin.take();
        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();
        *lock_unpoisoned(proc_slot) = Some(child);

        if aborted.load(Ordering::Acquire) {
            terminate_proc_slot(proc_slot);
        }

        if let Some(stdout) = stdout_pipe {
            let ps = Arc::clone(&parse_state);
            let ctx_out = ctx.clone();
            let (h, rx) = spawn_json_line_reader(
                stdout,
                move |stream_line: JsonStreamLine| {
                    let line = stream_line.line;
                    let truncated_opt = (!stream_line.truncated_string_bytes.is_empty())
                        .then_some(&stream_line.truncated_string_bytes);
                    let mut to_emit: Vec<String> = Vec::new();
                    let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
                    let mut sid_to_bind: Option<String> = None;
                    let mut rate_limit_report: Option<SlotBalanceReport> = None;
                    let mut usage_report: Option<chobits_core::WorkerRunUsage> = None;

                    let stripped = line.trim().to_owned();
                    let obj = parse_json_object_line(&line);

                    {
                        let mut st = lock_unpoisoned(&ps);
                        match obj {
                            None => {
                                if !st.resume_confirmed && is_session_lost_message(&line) {
                                    st.saw_session_lost = true;
                                    if st.session_lost_summary.is_empty() {
                                        st.session_lost_summary = stripped;
                                    }
                                } else if is_auth_required_message(&line) {
                                    st.saw_auth_error = true;
                                    if st.auth_error_summary.is_empty() {
                                        st.auth_error_summary = stripped;
                                    }
                                }
                                st.emit_or_hold(line, &mut to_emit);
                            }
                            Some(map) => {
                                let ev_type = map
                                    .get("type")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .trim()
                                    .to_ascii_lowercase();
                                let ev_sid = extract_claude_session_id(&map);

                                match ev_type.as_str() {
                                    "system" => {
                                        let (ff, fs) = st.confirm_resume();
                                        to_emit.extend(ff);
                                        status_to_emit.extend(fs);
                                        if let Some(u) = st.take_held_usage() {
                                            usage_report = Some(u);
                                        }
                                        if !ev_sid.is_empty() && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "assistant" => {
                                        let (ff, fs) = st.confirm_resume();
                                        to_emit.extend(ff);
                                        status_to_emit.extend(fs);
                                        if let Some(u) = st.take_held_usage() {
                                            usage_report = Some(u);
                                        }
                                        let u = st
                                            .usage_acc
                                            .observe_claude_event_with_meta(&map, truncated_opt);
                                        st.emit_usage_or_hold(u, &mut usage_report);
                                        let is_api_err = map
                                            .get("is_api_error_message")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        if let Some(code) =
                                            map.get("api_error_status").and_then(Value::as_u64)
                                        {
                                            st.api_error_status = Some(code);
                                        }
                                        if !ev_sid.is_empty() && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }

                                        if let Some(content_arr) = map
                                            .get("message")
                                            .and_then(|m| m.get("content"))
                                            .and_then(Value::as_array)
                                        {
                                            let mut text_parts: Vec<String> = Vec::new();
                                            for block in content_arr {
                                                let Some(bobj) = block.as_object() else {
                                                    continue;
                                                };
                                                let btype = bobj
                                                    .get("type")
                                                    .and_then(Value::as_str)
                                                    .unwrap_or_default();
                                                match btype {
                                                    "thinking" => {
                                                        let txt = bobj
                                                            .get("thinking")
                                                            .or_else(|| bobj.get("text"))
                                                            .and_then(Value::as_str)
                                                            .unwrap_or_default()
                                                            .trim();
                                                        if !txt.is_empty() {
                                                            st.thought_seq += 1;
                                                            let id = format!(
                                                                "claude-thought-{}",
                                                                st.thought_seq
                                                            );
                                                            let ev = make_status_event(
                                                                Some(&id),
                                                                "thought",
                                                                "done",
                                                                "thinking",
                                                                txt,
                                                                None,
                                                                None,
                                                            );
                                                            st.emit_status_or_hold(
                                                                ev,
                                                                &mut status_to_emit,
                                                            );
                                                        }
                                                    }
                                                    "tool_use" => {
                                                        let tool_id = bobj
                                                            .get("id")
                                                            .and_then(Value::as_str)
                                                            .filter(|s| !s.is_empty())
                                                            .unwrap_or("claude-tool");
                                                        let tool_name = bobj
                                                            .get("name")
                                                            .and_then(Value::as_str)
                                                            .filter(|s| !s.is_empty())
                                                            .unwrap_or("tool")
                                                            .trim();
                                                        let detail = summarize_claude_tool_input(
                                                            tool_name,
                                                            bobj.get("input"),
                                                        );
                                                        st.pending_tools.insert(
                                                            tool_id.to_owned(),
                                                            PendingToolCall {
                                                                name: tool_name.to_owned(),
                                                                detail: detail.clone(),
                                                                started_at: Instant::now(),
                                                            },
                                                        );
                                                        let ev = make_status_event(
                                                            Some(tool_id),
                                                            "tool",
                                                            "running",
                                                            tool_name,
                                                            &detail,
                                                            None,
                                                            None,
                                                        );
                                                        st.emit_status_or_hold(
                                                            ev,
                                                            &mut status_to_emit,
                                                        );
                                                    }
                                                    "text" => {
                                                        if let Some(t) =
                                                            bobj.get("text").and_then(Value::as_str)
                                                            && !t.is_empty()
                                                        {
                                                            text_parts.push(t.to_owned());
                                                        }
                                                    }
                                                    _ => {}
                                                }
                                            }
                                            if !text_parts.is_empty() {
                                                let joined = text_parts.concat();
                                                if is_api_err {
                                                    if st.result_error.is_empty() {
                                                        st.result_error = joined;
                                                    }
                                                } else {
                                                    st.last_assistant_text = joined.clone();
                                                    st.response_seq += 1;
                                                    let id = format!(
                                                        "claude-resp-{}",
                                                        st.response_seq
                                                    );
                                                    let ev = make_status_event(
                                                        Some(&id),
                                                        "response",
                                                        "running",
                                                        "responding",
                                                        joined.trim(),
                                                        None,
                                                        None,
                                                    );
                                                    st.emit_status_or_hold(ev, &mut status_to_emit);
                                                }
                                            }
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "user" => {
                                        let (ff, fs) = st.confirm_resume();
                                        to_emit.extend(ff);
                                        status_to_emit.extend(fs);
                                        if let Some(u) = st.take_held_usage() {
                                            usage_report = Some(u);
                                        }
                                        let u = st
                                            .usage_acc
                                            .observe_claude_event_with_meta(&map, truncated_opt);
                                        st.emit_usage_or_hold(u, &mut usage_report);
                                        if !ev_sid.is_empty() && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        if let Some(content_arr) = map
                                            .get("message")
                                            .and_then(|m| m.get("content"))
                                            .and_then(Value::as_array)
                                        {
                                            for block in content_arr {
                                                let Some(bobj) = block.as_object() else {
                                                    continue;
                                                };
                                                if bobj.get("type").and_then(Value::as_str)
                                                    != Some("tool_result")
                                                {
                                                    continue;
                                                }
                                                let Some(tool_id) = bobj
                                                    .get("tool_use_id")
                                                    .and_then(Value::as_str)
                                                    .filter(|s| !s.is_empty())
                                                else {
                                                    continue;
                                                };
                                                let is_err = bobj
                                                    .get("is_error")
                                                    .and_then(Value::as_bool)
                                                    .unwrap_or(false);
                                                let status = if is_err { "error" } else { "done" };
                                                let (name, detail, dur_ms) =
                                                    if let Some(pending) =
                                                        st.pending_tools.remove(tool_id)
                                                    {
                                                        (
                                                            pending.name,
                                                            pending.detail,
                                                            Some(
                                                                pending
                                                                    .started_at
                                                                    .elapsed()
                                                                    .as_millis()
                                                                    as u64,
                                                            ),
                                                        )
                                                    } else {
                                                        ("tool".to_owned(), String::new(), None)
                                                    };
                                                let ev = make_status_event(
                                                    Some(tool_id),
                                                    "tool",
                                                    status,
                                                    &name,
                                                    &detail,
                                                    None,
                                                    dur_ms,
                                                );
                                                st.emit_status_or_hold(ev, &mut status_to_emit);
                                            }
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "stream_event" => {
                                        let (ff, fs) = st.confirm_resume();
                                        to_emit.extend(ff);
                                        status_to_emit.extend(fs);
                                        if !ev_sid.is_empty() && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        if let Some(ev_obj) =
                                            map.get("event").and_then(Value::as_object)
                                            && ev_obj.get("type").and_then(Value::as_str)
                                                == Some("content_block_delta")
                                            && let Some(delta) =
                                                ev_obj.get("delta").and_then(Value::as_object)
                                            && delta.get("type").and_then(Value::as_str)
                                                == Some("text_delta")
                                            && let Some(txt) =
                                                delta.get("text").and_then(Value::as_str)
                                            && !txt.is_empty()
                                        {
                                            st.streamed_deltas.push(txt.to_owned());
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "rate_limit_event" => {
                                        if let Some(slot_id) = ctx_out.account_slot_id.as_deref()
                                            && let Some(parsed) =
                                                parse_claude_rate_limit_event(&map)
                                        {
                                            rate_limit_report = Some(SlotBalanceReport {
                                                slot_id: slot_id.to_owned(),
                                                remaining_pct: parsed.remaining_pct,
                                                reset_at: parsed.reset_at,
                                                health: parsed.health,
                                                quota_hint: parsed.quota_hint,
                                                measured: true,
                                            });
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "result" => {
                                        let is_err = map
                                            .get("is_error")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        let u = st
                                            .usage_acc
                                            .observe_claude_event_with_meta(&map, truncated_opt);
                                        st.emit_usage_or_hold(u, &mut usage_report);
                                        let subtype = map
                                            .get("subtype")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .trim()
                                            .to_ascii_lowercase();
                                        let startup_fail = map
                                            .get("startup_failure_reason")
                                            .and_then(Value::as_str)
                                            .unwrap_or_default()
                                            .trim()
                                            .to_ascii_lowercase();
                                        if let Some(code) =
                                            map.get("api_error_status").and_then(Value::as_u64)
                                        {
                                            st.api_error_status = Some(code);
                                        }
                                        if let Some(tr) =
                                            map.get("terminal_reason").and_then(Value::as_str)
                                        {
                                            st.terminal_reason = tr.trim().to_ascii_lowercase();
                                        }

                                        let mut err_msgs: Vec<String> = Vec::new();
                                        if let Some(errs) =
                                            map.get("errors").and_then(Value::as_array)
                                        {
                                            for e in errs {
                                                if let Some(s) = e.as_str()
                                                    && !s.trim().is_empty()
                                                {
                                                    err_msgs.push(s.trim().to_owned());
                                                }
                                            }
                                        }
                                        let res_text = map
                                            .get("result")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned);
                                        if is_err
                                            && err_msgs.is_empty()
                                            && let Some(ref rt) = res_text
                                            && !rt.trim().is_empty()
                                        {
                                            err_msgs.push(rt.trim().to_owned());
                                        }
                                        let joined_err = err_msgs.join("; ");

                                        st.result_is_error = is_err;
                                        if !subtype.is_empty() {
                                            st.result_subtype = subtype.clone();
                                        }
                                        if !joined_err.is_empty() {
                                            st.result_error = joined_err.clone();
                                        }

                                        if is_err
                                            && !st.resume_confirmed
                                            && (startup_fail == "resume_target_not_found"
                                                || is_session_lost_message(&joined_err))
                                        {
                                            st.saw_session_lost = true;
                                            if st.session_lost_summary.is_empty() {
                                                st.session_lost_summary = if joined_err.is_empty() {
                                                    "Conversation session not found".to_owned()
                                                } else {
                                                    joined_err
                                                };
                                            }
                                            st.emit_or_hold(line, &mut to_emit);
                                        } else {
                                            if !is_err {
                                                let (ff, fs) = st.confirm_resume();
                                                to_emit.extend(ff);
                                                status_to_emit.extend(fs);
                                                if let Some(u) = st.take_held_usage() {
                                                    usage_report = Some(u);
                                                }
                                                if !ev_sid.is_empty() && !st.suppress_session_bind {
                                                    st.observed_sid = ev_sid.clone();
                                                    sid_to_bind = Some(ev_sid);
                                                }
                                                if let Some(rt) = res_text {
                                                    st.result_response = Some(rt);
                                                }
                                            } else if st.resume_confirmed
                                                && !ev_sid.is_empty()
                                                && !st.suppress_session_bind
                                            {
                                                st.observed_sid = ev_sid.clone();
                                                sid_to_bind = Some(ev_sid);
                                            }
                                            st.emit_or_hold(line, &mut to_emit);
                                        }
                                    }
                                    _ => {
                                        if !ev_sid.is_empty() && st.resume_confirmed && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                }
                            }
                        }
                    }

                    if let Some(sid) = sid_to_bind {
                        ctx_out.bind_session(&sid);
                    }
                    if !to_emit.is_empty() {
                        ctx_out.emit_frames(&to_emit);
                    }
                    for status_ev in status_to_emit {
                        ctx_out.emit_status_event(status_ev);
                    }
                    if let Some(report) = rate_limit_report {
                        ctx_out.report_slot_balance(report);
                    }
                    if let Some(u) = usage_report {
                        ctx_out.report_usage(u);
                    }
                },
                JsonStreamConfig::pipe_rpc(),
            );
            cleanup.out_join = Some(h);
            cleanup.out_done = Some(rx);
        }

        if let Some(stderr) = stderr_pipe {
            let ps = Arc::clone(&parse_state);
            let ctx_err = ctx.clone();
            let (h, rx) = spawn_line_reader(
                stderr,
                move |line: String| {
                    let mut to_emit: Vec<String> = Vec::new();
                    {
                        let mut st = lock_unpoisoned(&ps);
                        push_stderr_tail(&mut st.stderr_lines, line.clone());
                        if !st.resume_confirmed && is_session_lost_message(&line) {
                            st.saw_session_lost = true;
                            if st.session_lost_summary.is_empty() {
                                st.session_lost_summary = line.trim().to_owned();
                            }
                        } else if is_auth_required_message(&line) {
                            st.saw_auth_error = true;
                            if st.auth_error_summary.is_empty() {
                                st.auth_error_summary = line.trim().to_owned();
                            }
                        }
                        st.emit_or_hold(line, &mut to_emit);
                    }
                    if !to_emit.is_empty() {
                        ctx_err.emit_frames(&to_emit);
                    }
                },
                MAX_FRAME_LINE_BYTES,
            );
            cleanup.err_join = Some(h);
            cleanup.err_done = Some(rx);
        }

        if let Err(msg) = deliver_stdin_best_effort(stdin_pipe, prompt) {
            return TurnResult::failed(
                msg,
                ctx.make_binding(if suppress_session_bind { "" } else { bound_sid }),
            );
        }

        while try_wait_proc_slot(proc_slot).is_none() {
            if let Some(ev) = ctx.poll_control(Some(CONTROL_POLL_TIMEOUT))
                && ev.kind == chobits_core::ControlKind::Cancel
            {
                let reason = if ev.instruction.is_empty() {
                    "Cancelled by server"
                } else {
                    ev.instruction.as_str()
                };
                trigger_abort(reason, abort_reason, aborted, proc_slot);
                break;
            }
            if aborted.load(Ordering::Acquire) {
                terminate_proc_slot(proc_slot);
                break;
            }
        }

        join_reader_timeout(
            cleanup.out_join.take(),
            cleanup.out_done.take(),
            READER_JOIN_TIMEOUT,
        );
        join_reader_timeout(
            cleanup.err_join.take(),
            cleanup.err_done.take(),
            READER_JOIN_TIMEOUT,
        );

        let rc = wait_proc_slot_timeout(proc_slot, CHILD_WAIT_TIMEOUT)
            .map(exit_status_code)
            .unwrap_or(-1);

        if !aborted.load(Ordering::Acquire)
            && let Some(ev) = ctx.poll_control(Some(Duration::ZERO))
            && ev.kind == chobits_core::ControlKind::Cancel
        {
            let reason = if ev.instruction.is_empty() {
                "Cancelled by server"
            } else {
                ev.instruction.as_str()
            };
            trigger_abort(reason, abort_reason, aborted, proc_slot);
        }

        if aborted.load(Ordering::Acquire) {
            let sid = lock_unpoisoned(&parse_state).observed_sid.clone();
            let reason = lock_unpoisoned(abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            return TurnResult::cancelled(
                reason,
                ctx.make_binding(if suppress_session_bind { "" } else { &sid }),
            );
        }

        let (
            confirmed,
            held_copy,
            held_status_copy,
            lost,
            lost_msg,
            auth_hit,
            auth_msg,
            res_is_err,
            res_err,
            term_reason,
            api_status,
            res_resp,
            deltas_joined,
            asst_resp,
            err_tail,
            sid_final,
        ) = {
            let mut st = lock_unpoisoned(&parse_state);
            (
                st.resume_confirmed,
                std::mem::take(&mut st.held_frames),
                std::mem::take(&mut st.held_status_events),
                st.saw_session_lost,
                st.session_lost_summary.clone(),
                st.saw_auth_error,
                st.auth_error_summary.clone(),
                st.result_is_error,
                st.result_error.clone(),
                st.terminal_reason.clone(),
                st.api_error_status,
                st.result_response.clone(),
                st.streamed_deltas.concat(),
                st.last_assistant_text.clone(),
                st.stderr_lines.back().cloned().unwrap_or_default(),
                st.observed_sid.clone(),
            )
        };

        let binding_sid = if suppress_session_bind {
            ""
        } else {
            sid_final.as_str()
        };

        // Check session_lost strictly before flushing held frames so acked_seq stays 0.
        if is_resume
            && !confirmed
            && lost
            && !is_rate_limit_error(&lost_msg)
            && api_status != Some(429)
        {
            let summary = if lost_msg.is_empty() {
                format!("Conversation {bound_sid} not found")
            } else {
                lost_msg
            };
            return TurnResult::session_lost(
                summary,
                ctx.make_binding(if suppress_session_bind { "" } else { bound_sid }),
            );
        }

        if !held_copy.is_empty() {
            ctx.emit_frames(&held_copy);
        }
        for status_ev in held_status_copy {
            ctx.emit_status_event(status_ev);
        }

        if matches!(
            term_reason.as_str(),
            "cancelled" | "canceled" | "interrupted" | "aborted"
        ) {
            let summary = if res_err.is_empty() {
                "Cancelled by claude".to_owned()
            } else {
                res_err
            };
            return TurnResult::cancelled(summary, ctx.make_binding(binding_sid));
        }

        if res_is_err || rc != 0 {
            let summary = if !res_err.is_empty() {
                res_err
            } else if auth_hit && !auth_msg.is_empty() {
                auth_msg
            } else if !err_tail.is_empty() {
                err_tail
            } else {
                format!("claude exited with code {rc}")
            };
            Self::report_slot_error_if_needed(ctx, &summary, api_status);
            return TurnResult::failed(summary, ctx.make_binding(binding_sid));
        }

        let final_text = match res_resp {
            Some(r) if !r.is_empty() => r,
            _ => {
                if !asst_resp.is_empty() {
                    asst_resp
                } else {
                    deltas_joined
                }
            }
        };
        TurnResult::completed(final_text, "", ctx.make_binding(binding_sid))
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_warm_claude_pty(
        &self,
        ctx: &TurnContext,
        resolved_bin: &str,
        perm_flags: &[String],
        bound_sid: &str,
        is_resume: bool,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        active_slot_home: Option<&Path>,
    ) -> Result<WarmClaudePtyHandle, WorkerError> {
        let hook_session = self.hook_bridge.register_session();
        let hook_url = hook_session.url();
        let agent_session = self.agent_bridge.register_session();
        let relay_cmd = resolve_hook_relay_command("claude-chan");
        let settings_json = build_claude_hooks_settings_json(&hook_url, &relay_cmd);
        let raw_cmd = build_claude_pty_raw_cmd(
            resolved_bin,
            perm_flags,
            &settings_json,
            is_resume,
            bound_sid,
            model_hint,
            effort_hint,
        );
        let sandboxed_cmd =
            ctx.build_sandboxed_command_for_slot_with_bridge(
                &raw_cmd,
                active_slot_home,
                Some(agent_session.url_file_dir()),
            )?;
        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        if let Some(home) = active_slot_home {
            ensure_claude_onboarding_completed(home, &ctx.working_dir);
            Self::apply_slot_env(&mut child_env, home);
        }
        child_env.insert(HOOK_BRIDGE_URL_ENV.to_owned(), hook_url);
        agent_session.apply_env(&mut child_env);

        let pty_cfg = PtyConfig {
            cols: PTY_COLS,
            rows: PTY_ROWS,
            scrollback: PTY_SCROLLBACK,
            working_dir: Some(ctx.working_dir.clone()),
            env: child_env,
            scrub_env: false,
            replace_env: true,
            term: "xterm-256color".to_owned(),
        };
        let pty = PtySession::spawn(&sandboxed_cmd[0], &sandboxed_cmd[1..], pty_cfg)
            .map_err(|e| WorkerError::Preflight(format!("Failed to spawn claude PTY: {e}")))?;
        Ok(WarmClaudePtyHandle(Arc::new(WarmClaudePty::new(
            pty,
            hook_session,
            agent_session,
            bound_sid,
        ))))
    }

    fn release_warm_pty(
        &self,
        key: chobits_core::WarmPoolKey,
        warm: WarmClaudePtyHandle,
        outcome: TurnState,
        cancelled_or_aborted: bool,
    ) {
        lock_unpoisoned(&warm.transcript).close_file();
        self.warm_pool
            .release(key, warm, outcome, cancelled_or_aborted);
    }

    fn flush_held_pty_state(ctx: &TurnContext, st: &mut TurnParseState) {
        let (frames, statuses) = st.confirm_resume();
        if !frames.is_empty() {
            ctx.emit_frames(&frames);
        }
        for ev in statuses {
            ctx.emit_status_event(ev);
        }
        if let Some(u) = st.take_held_usage() {
            ctx.report_usage(u);
        }
    }

    fn flush_acked_steers(ctx: &TurnContext, steer_state: &Mutex<SteerQueueState>) {
        let seqs: Vec<u64> = {
            let mut sq = lock_unpoisoned(steer_state);
            std::mem::take(&mut sq.injected_seqs)
        };
        for seq in seqs {
            ctx.ack_steer(seq);
        }
    }

    fn process_pty_transcript_records(
        ctx: &TurnContext,
        warm: &WarmClaudePty,
        st: &mut TurnParseState,
    ) -> bool {
        let records = lock_unpoisoned(&warm.transcript).read_new_records();
        if records.is_empty() {
            return false;
        }
        let mut saw_assistant_text = false;
        let mut to_emit: Vec<String> = Vec::new();
        let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
        let mut balance_reports: Vec<SlotBalanceReport> = Vec::new();
        let mut usage_to_emit: Option<WorkerRunUsage> = None;

        for (raw_line, val) in records {
            let Some(map) = val.as_object() else {
                continue;
            };
            let ev_type = map
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase();
            match ev_type.as_str() {
                "rate_limit_event" => {
                    if let Some(slot_id) = ctx.account_slot_id.as_deref()
                        && let Some(parsed) = parse_claude_rate_limit_event(map)
                    {
                        balance_reports.push(SlotBalanceReport {
                            slot_id: slot_id.to_owned(),
                            remaining_pct: parsed.remaining_pct,
                            reset_at: parsed.reset_at,
                            health: parsed.health,
                            quota_hint: parsed.quota_hint,
                            measured: true,
                        });
                    }
                    st.emit_or_hold(raw_line, &mut to_emit);
                }
                "assistant" => {
                    let u = st.usage_acc.observe_claude_event(map);
                    st.emit_usage_or_hold(u, &mut usage_to_emit);
                    if let Some(content_arr) = map
                        .get("message")
                        .and_then(|m| m.get("content"))
                        .and_then(Value::as_array)
                    {
                        let mut text_parts: Vec<String> = Vec::new();
                        for block in content_arr {
                            let Some(bobj) = block.as_object() else {
                                continue;
                            };
                            match bobj.get("type").and_then(Value::as_str).unwrap_or_default() {
                                "thinking" => {
                                    let txt = bobj
                                        .get("thinking")
                                        .or_else(|| bobj.get("text"))
                                        .and_then(Value::as_str)
                                        .unwrap_or_default()
                                        .trim();
                                    if !txt.is_empty() {
                                        st.thought_seq += 1;
                                        let id = format!("claude-thought-{}", st.thought_seq);
                                        let ev = make_status_event(
                                            Some(&id),
                                            "thought",
                                            "done",
                                            "thinking",
                                            txt,
                                            None,
                                            None,
                                        );
                                        st.emit_status_or_hold(ev, &mut status_to_emit);
                                    }
                                }
                                "text" => {
                                    if let Some(t) = bobj.get("text").and_then(Value::as_str)
                                        && !t.is_empty()
                                    {
                                        text_parts.push(t.to_owned());
                                    }
                                }
                                _ => {}
                            }
                        }
                        if !text_parts.is_empty() {
                            saw_assistant_text = true;
                            st.last_assistant_text = text_parts.concat();
                        }
                    }
                    st.emit_or_hold(raw_line, &mut to_emit);
                }
                "user" => {
                    let u = st.usage_acc.observe_claude_event(map);
                    st.emit_usage_or_hold(u, &mut usage_to_emit);
                    st.emit_or_hold(raw_line, &mut to_emit);
                }
                _ => {
                    st.emit_or_hold(raw_line, &mut to_emit);
                }
            }
        }

        if !to_emit.is_empty() {
            ctx.emit_frames(&to_emit);
        }
        for ev in status_to_emit {
            ctx.emit_status_event(ev);
        }
        for report in balance_reports {
            ctx.report_slot_balance(report);
        }
        if let Some(u) = usage_to_emit {
            ctx.report_usage(u);
        }
        saw_assistant_text
    }

    #[allow(clippy::too_many_arguments)]
    fn process_pty_hook_events(
        ctx: &TurnContext,
        warm: &WarmClaudePty,
        st: &mut TurnParseState,
        steer_state: &Mutex<SteerQueueState>,
        user_prompt_submitted: &mut bool,
        saw_session_end: &mut bool,
        turn_completed: &mut bool,
        stop_last_message: &mut Option<String>,
        tool_fallback_seq: &mut u64,
    ) {
        let events: Vec<HookEvent> = {
            let mut cursor = lock_unpoisoned(&warm.hook_cursor);
            warm.hook_session.pop_new_events(&mut cursor)
        };
        if events.is_empty() {
            return;
        }

        for ev in events {
            let raw_frame = serde_json::to_string(&ev.payload).unwrap_or_default();
            if let Some(tp) = extract_hook_string(&ev.payload, &["transcript_path", "transcriptPath"])
            {
                lock_unpoisoned(&warm.transcript).set_path(tp);
            }
            let ev_sid = extract_hook_string(&ev.payload, &["session_id", "sessionId"])
                .unwrap_or_default();

            let mut to_emit = Vec::new();
            let mut status_to_emit = Vec::new();
            let mut usage_to_emit: Option<WorkerRunUsage> = None;
            match ev.event_name.as_str() {
                "SessionStart" => {
                    if !ev_sid.is_empty() && st.resume_confirmed {
                        st.observed_sid = ev_sid.clone();
                        warm.set_observed_sid(&ev_sid);
                        ctx.bind_session(&ev_sid);
                    }
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
                "UserPromptSubmit" => {
                    *user_prompt_submitted = true;
                    Self::flush_held_pty_state(ctx, st);
                    if !ev_sid.is_empty() {
                        st.observed_sid = ev_sid.clone();
                        warm.set_observed_sid(&ev_sid);
                        ctx.bind_session(&ev_sid);
                    }
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
                "PreToolUse" => {
                    Self::flush_held_pty_state(ctx, st);
                    let u = st.usage_acc.observe_claude_hook(&ev.event_name, &ev.payload);
                    st.emit_usage_or_hold(u, &mut usage_to_emit);
                    if !ev_sid.is_empty() {
                        st.observed_sid = ev_sid.clone();
                        warm.set_observed_sid(&ev_sid);
                        ctx.bind_session(&ev_sid);
                    }
                    let tool_name = extract_hook_string(&ev.payload, &["tool_name", "toolName"])
                        .unwrap_or_else(|| "tool".to_owned());
                    let tool_id = extract_hook_string(
                        &ev.payload,
                        &["tool_use_id", "toolUseId", "id"],
                    )
                    .unwrap_or_else(|| {
                        *tool_fallback_seq += 1;
                        format!("claude-tool-{}", *tool_fallback_seq)
                    });
                    let tool_input = ev
                        .payload
                        .get("tool_input")
                        .or_else(|| ev.payload.get("toolInput"))
                        .or_else(|| ev.payload.get("input"));
                    let detail = summarize_claude_tool_input(&tool_name, tool_input);
                    st.pending_tools.insert(
                        tool_id.clone(),
                        PendingToolCall {
                            name: tool_name.clone(),
                            detail: detail.clone(),
                            started_at: Instant::now(),
                        },
                    );
                    let status_ev = make_status_event(
                        Some(&tool_id),
                        "tool",
                        "running",
                        &tool_name,
                        &detail,
                        None,
                        None,
                    );
                    st.emit_status_or_hold(status_ev, &mut status_to_emit);
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
                "PostToolUse" | "PostToolUseFailure" => {
                    Self::flush_held_pty_state(ctx, st);
                    let u = st.usage_acc.observe_claude_hook(&ev.event_name, &ev.payload);
                    st.emit_usage_or_hold(u, &mut usage_to_emit);
                    if !ev_sid.is_empty() {
                        st.observed_sid = ev_sid.clone();
                        warm.set_observed_sid(&ev_sid);
                        ctx.bind_session(&ev_sid);
                    }
                    let is_err = ev.event_name == "PostToolUseFailure"
                        || ev
                            .payload
                            .get("is_error")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                    let status = if is_err { "error" } else { "done" };
                    let tool_name_hint =
                        extract_hook_string(&ev.payload, &["tool_name", "toolName"]);
                    let tool_id = extract_hook_string(
                        &ev.payload,
                        &["tool_use_id", "toolUseId", "id"],
                    )
                    .or_else(|| {
                        tool_name_hint.as_ref().and_then(|name| {
                            st.pending_tools
                                .iter()
                                .find(|(_, p)| &p.name == name)
                                .map(|(k, _)| k.clone())
                        })
                    })
                    .unwrap_or_else(|| {
                        *tool_fallback_seq += 1;
                        format!("claude-tool-{}", *tool_fallback_seq)
                    });
                    let explicit_dur_ms = ev
                        .payload
                        .get("duration_ms")
                        .or_else(|| ev.payload.get("durationMs"))
                        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)));
                    let (name, detail, dur_ms) = if let Some(pending) =
                        st.pending_tools.remove(&tool_id)
                    {
                        (
                            pending.name,
                            pending.detail,
                            explicit_dur_ms
                                .or_else(|| Some(pending.started_at.elapsed().as_millis() as u64)),
                        )
                    } else {
                        let fallback_name = tool_name_hint.unwrap_or_else(|| "tool".to_owned());
                        let tool_input = ev
                            .payload
                            .get("tool_input")
                            .or_else(|| ev.payload.get("toolInput"))
                            .or_else(|| ev.payload.get("input"));
                        let detail = summarize_claude_tool_input(&fallback_name, tool_input);
                        (fallback_name, detail, explicit_dur_ms)
                    };
                    let status_ev = make_status_event(
                        Some(&tool_id),
                        "tool",
                        status,
                        &name,
                        &detail,
                        None,
                        dur_ms,
                    );
                    st.emit_status_or_hold(status_ev, &mut status_to_emit);
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
                "Stop" => {
                    Self::flush_acked_steers(ctx, steer_state);
                    let was_blocked = lock_unpoisoned(steer_state)
                        .stop_decisions
                        .pop_front()
                        .unwrap_or(false);
                    if !st.saw_session_lost {
                        Self::flush_held_pty_state(ctx, st);
                    }
                    if !ev_sid.is_empty() && st.resume_confirmed {
                        st.observed_sid = ev_sid.clone();
                        warm.set_observed_sid(&ev_sid);
                        ctx.bind_session(&ev_sid);
                    }
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                    let msg = extract_hook_string(
                        &ev.payload,
                        &["last_assistant_message", "lastAssistantMessage"],
                    );
                    if was_blocked {
                        if let Some(ref m) = msg {
                            st.last_assistant_text = m.clone();
                        }
                    } else {
                        *stop_last_message = msg;
                        *turn_completed = true;
                    }
                }
                "SessionEnd" => {
                    *saw_session_end = true;
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
                _ => {
                    if !raw_frame.is_empty() {
                        st.emit_or_hold(raw_frame, &mut to_emit);
                    }
                }
            }

            if !to_emit.is_empty() {
                ctx.emit_frames(&to_emit);
            }
            for s_ev in status_to_emit {
                ctx.emit_status_event(s_ev);
            }
            if let Some(u) = usage_to_emit {
                ctx.report_usage(u);
            }
        }
    }

    fn cancel_warm_pty(
        &self,
        ctx: &TurnContext,
        pool_key: chobits_core::WarmPoolKey,
        warm: WarmClaudePtyHandle,
        reason: String,
        binding_sid: &str,
    ) -> TurnResult {
        if warm.pty.is_alive() {
            let _ = warm.pty.send_key(TerminalKey::Escape);
            let deadline = Instant::now() + PTY_CANCEL_WAIT_TIMEOUT;
            while Instant::now() < deadline {
                if !warm.pty.is_alive() {
                    break;
                }
                let lower = warm.pty.visible_text().to_ascii_lowercase();
                if lower.contains("interrupted") {
                    break;
                }
                thread::sleep(CONTROL_POLL_TIMEOUT);
            }
        }
        self.release_warm_pty(pool_key, warm, TurnState::Cancelled, true);
        TurnResult::cancelled(reason, ctx.make_binding(binding_sid))
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_turn_pty(
        &self,
        ctx: &TurnContext,
        resolved_bin: &str,
        perm_flags: &[String],
        bound_sid: &str,
        is_resume: bool,
        model_hint: Option<String>,
        effort_val: Option<String>,
        active_slot_home: Option<&Path>,
    ) -> TurnResult {
        let prompt = ctx.build_prompt();
        let active_pty: Arc<Mutex<Option<WarmClaudePtyHandle>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let active_pty = Arc::clone(&active_pty);
            Arc::new(move || trigger_pty_abort("Aborted", &abort_reason, &aborted, &active_pty))
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let mut _abort_guard = PtyTurnAbortGuard {
            adapter: self,
            ctx,
            abort_tok,
            _agent_turn_guard: None,
        };
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before execution",
                ctx.make_binding(""),
            );
        }

        let mut is_cold_spawn = false;
        let acquire_res = self.warm_pool.acquire_for_slot(
            &ctx.parsed_address,
            bound_sid,
            &ctx.effective_permission,
            &ctx.working_dir,
            model_hint.as_deref(),
            effort_val.as_deref(),
            ctx.account_slot_id.as_deref(),
            |_sid, _perm, _canon_dir, _model, _effort| {
                is_cold_spawn = true;
                self.spawn_warm_claude_pty(
                    ctx,
                    resolved_bin,
                    perm_flags,
                    bound_sid,
                    is_resume,
                    model_hint.as_deref(),
                    effort_val.as_deref(),
                    active_slot_home,
                )
            },
        );
        let warm = match acquire_res {
            Ok(w) => w,
            Err(err) => {
                return TurnResult::failed(err.to_string(), ctx.make_binding(bound_sid));
            }
        };
        let agent_turn_guard = warm
            .agent_session
            .activate_turn(ActiveAgentTurn::from_turn_context(ctx, false));
        _abort_guard._agent_turn_guard = Some(agent_turn_guard);
        let initial_pool_key = WarmSessionPool::<WarmClaudePtyHandle>::make_key_for_slot(
            &ctx.parsed_address,
            bound_sid,
            &ctx.effective_permission,
            &ctx.working_dir,
            model_hint.as_deref(),
            effort_val.as_deref(),
            ctx.account_slot_id.as_deref(),
        );
        *lock_unpoisoned(&active_pty) = Some(warm.clone());

        if aborted.load(Ordering::Acquire) {
            let reason = lock_unpoisoned(&abort_reason)
                .clone()
                .unwrap_or_else(|| "Cancelled".to_owned());
            self.release_warm_pty(initial_pool_key, warm, TurnState::Cancelled, true);
            return TurnResult::cancelled(reason, ctx.make_binding(bound_sid));
        }

        let mut st = TurnParseState::new(bound_sid, is_resume, false);
        let mut last_screen_gen: Option<u64> = None;
        let steer_state = Arc::new(Mutex::new(SteerQueueState::default()));

        // Cold startup: wait up to PTY_STARTUP_TIMEOUT for eager SessionStart hook.
        if is_cold_spawn {
            let start_deadline = Instant::now() + PTY_STARTUP_TIMEOUT;
            let mut saw_session_start = false;
            loop {
                if aborted.load(Ordering::Acquire) {
                    let reason = lock_unpoisoned(&abort_reason)
                        .clone()
                        .unwrap_or_else(|| "Cancelled".to_owned());
                    self.warm_pool
                        .release(initial_pool_key, warm, TurnState::Cancelled, true);
                    return TurnResult::cancelled(reason, ctx.make_binding(&st.observed_sid));
                }
                while let Some(ev) = ctx.poll_control(Some(Duration::ZERO)) {
                    match ev.kind {
                        ControlKind::Cancel => {
                            let reason = if ev.instruction.is_empty() {
                                "Cancelled by server".to_owned()
                            } else {
                                ev.instruction
                            };
                            let binding_sid = st.observed_sid.clone();
                            return self.cancel_warm_pty(
                                ctx,
                                initial_pool_key,
                                warm,
                                reason,
                                &binding_sid,
                            );
                        }
                        ControlKind::Steer => {
                            let instr = ev.instruction.trim().to_owned();
                            if !instr.is_empty() {
                                lock_unpoisoned(&steer_state)
                                    .pending
                                    .push_back((ev.steer_seq, instr));
                            } else {
                                ctx.ack_steer(ev.steer_seq);
                            }
                        }
                    }
                }

                let cur_gen = warm.pty.screen_generation();
                if last_screen_gen != Some(cur_gen) {
                    last_screen_gen = Some(cur_gen);
                    let snap = warm.pty.snapshot();
                    let _ = handle_claude_startup_modals(&snap, &warm.pty, &warm.handled_modals);
                    if is_resume && is_session_lost_message(&snap.visible_text) {
                        st.saw_session_lost = true;
                        if st.session_lost_summary.is_empty() {
                            st.session_lost_summary = snap.visible_text.trim().to_owned();
                        }
                    } else if is_auth_required_message(&snap.visible_text) {
                        st.saw_auth_error = true;
                        if st.auth_error_summary.is_empty() {
                            st.auth_error_summary = snap.visible_text.trim().to_owned();
                        }
                    }
                }

                let events: Vec<HookEvent> = {
                    let mut cursor = lock_unpoisoned(&warm.hook_cursor);
                    warm.hook_session.pop_new_events(&mut cursor)
                };
                for ev in events {
                    if let Some(tp) =
                        extract_hook_string(&ev.payload, &["transcript_path", "transcriptPath"])
                    {
                        lock_unpoisoned(&warm.transcript).set_path(tp);
                    }
                    let ev_sid = extract_hook_string(&ev.payload, &["session_id", "sessionId"])
                        .unwrap_or_default();
                    let raw_frame = serde_json::to_string(&ev.payload).unwrap_or_default();
                    if ev.event_name == "SessionStart" {
                        saw_session_start = true;
                        if !ev_sid.is_empty() && !is_resume {
                            st.observed_sid = ev_sid.clone();
                            warm.set_observed_sid(&ev_sid);
                            ctx.bind_session(&ev_sid);
                        }
                    }
                    if !raw_frame.is_empty() {
                        let mut to_emit = Vec::new();
                        st.emit_or_hold(raw_frame, &mut to_emit);
                        if !to_emit.is_empty() {
                            ctx.emit_frames(&to_emit);
                        }
                    }
                }

                if saw_session_start {
                    break;
                }

                if !warm.pty.is_alive() {
                    let final_snap =
                        drain_pty_screen_after_exit(&warm.pty, last_screen_gen.unwrap_or(0));
                    let events: Vec<HookEvent> = {
                        let mut cursor = lock_unpoisoned(&warm.hook_cursor);
                        warm.hook_session.pop_new_events(&mut cursor)
                    };
                    for ev in events {
                        if ev.event_name == "SessionStart" {
                            saw_session_start = true;
                            if let Some(tp) = extract_hook_string(
                                &ev.payload,
                                &["transcript_path", "transcriptPath"],
                            ) {
                                lock_unpoisoned(&warm.transcript).set_path(tp);
                            }
                            let ev_sid =
                                extract_hook_string(&ev.payload, &["session_id", "sessionId"])
                                    .unwrap_or_default();
                            if !ev_sid.is_empty() && !is_resume {
                                st.observed_sid = ev_sid.clone();
                                warm.set_observed_sid(&ev_sid);
                                ctx.bind_session(&ev_sid);
                            }
                            let raw_frame = serde_json::to_string(&ev.payload).unwrap_or_default();
                            if !raw_frame.is_empty() {
                                let mut to_emit = Vec::new();
                                st.emit_or_hold(raw_frame, &mut to_emit);
                                if !to_emit.is_empty() {
                                    ctx.emit_frames(&to_emit);
                                }
                            }
                        }
                    }
                    if saw_session_start {
                        break;
                    }
                    if is_resume && is_session_lost_message(&final_snap.visible_text) {
                        st.saw_session_lost = true;
                        if st.session_lost_summary.is_empty() {
                            st.session_lost_summary = final_snap.visible_text.trim().to_owned();
                        }
                    } else if is_auth_required_message(&final_snap.visible_text) {
                        st.saw_auth_error = true;
                        if st.auth_error_summary.is_empty() {
                            st.auth_error_summary = final_snap.visible_text.trim().to_owned();
                        }
                    }
                    let rc = final_snap.exited.unwrap_or(-1);
                    self.warm_pool
                        .release(initial_pool_key, warm, TurnState::Failed, true);
                    if is_resume && st.saw_session_lost {
                        let summary = if st.session_lost_summary.is_empty() {
                            format!("Conversation {bound_sid} not found")
                        } else {
                            st.session_lost_summary
                        };
                        return TurnResult::session_lost(summary, ctx.make_binding(bound_sid));
                    }
                    let summary = if st.saw_auth_error && !st.auth_error_summary.is_empty() {
                        st.auth_error_summary
                    } else {
                        let last_line = final_snap
                            .visible_lines
                            .iter()
                            .rev()
                            .map(|s| s.trim())
                            .find(|s| !s.is_empty())
                            .unwrap_or_default();
                        if last_line.is_empty() {
                            format!("claude PTY exited with code {rc} before SessionStart")
                        } else {
                            last_line.to_owned()
                        }
                    };
                    Self::report_slot_error_if_needed(ctx, &summary, None);
                    return TurnResult::failed(summary, ctx.make_binding(&st.observed_sid));
                }

                if Instant::now() >= start_deadline {
                    self.warm_pool
                        .release(initial_pool_key, warm, TurnState::Failed, true);
                    let summary = if st.saw_auth_error && !st.auth_error_summary.is_empty() {
                        st.auth_error_summary
                    } else {
                        "Timed out waiting for Claude SessionStart hook".to_owned()
                    };
                    Self::report_slot_error_if_needed(ctx, &summary, None);
                    return TurnResult::failed(summary, ctx.make_binding(&st.observed_sid));
                }

                thread::sleep(CONTROL_POLL_TIMEOUT);
            }

            // Brief settle after SessionStart to dismiss late fullscreen renderer modal.
            let settle_deadline = Instant::now() + PTY_SETTLE_AFTER_START;
            while Instant::now() < settle_deadline {
                if aborted.load(Ordering::Acquire) || !warm.pty.is_alive() {
                    break;
                }
                let snap = warm.pty.snapshot();
                let _ = handle_claude_startup_modals(&snap, &warm.pty, &warm.handled_modals);
                thread::sleep(CONTROL_POLL_TIMEOUT);
            }
        }

        // Snap transcript to EOF before sending the prompt and install per-turn steer responder.
        lock_unpoisoned(&warm.transcript).snap_to_eof();

        let responder: HookResponder = {
            let steer_state = Arc::clone(&steer_state);
            Arc::new(move |ev: &HookEvent| {
                if ev.event_name == "Stop" {
                    let mut sq = lock_unpoisoned(&steer_state);
                    if let Some((seq, instruction)) = sq.pending.pop_front() {
                        sq.stop_decisions.push_back(true);
                        sq.injected_seqs.push(seq);
                        return json!({
                            "decision": "block",
                            "reason": instruction,
                        });
                    }
                    sq.stop_decisions.push_back(false);
                }
                json!({})
            })
        };
        warm.hook_session.set_responder(Some(responder));

        let sanitized_prompt = sanitize_pty_prompt(&prompt);
        if let Err(err) = warm
            .pty
            .send_prompt_enter(&sanitized_prompt, PTY_PROMPT_ENTER_SETTLE)
        {
            warm.hook_session.set_responder(None);
            let final_snap = drain_pty_screen_after_exit(&warm.pty, last_screen_gen.unwrap_or(0));
            self.release_warm_pty(initial_pool_key, warm, TurnState::Failed, true);
            if is_resume && is_session_lost_message(&final_snap.visible_text) {
                return TurnResult::session_lost(
                    final_snap.visible_text.trim().to_owned(),
                    ctx.make_binding(bound_sid),
                );
            }
            return TurnResult::failed(
                format!("Failed sending prompt to claude PTY: {err}"),
                ctx.make_binding(&st.observed_sid),
            );
        }

        let prompt_sent_at = Instant::now();
        let prompt_start_timeout = self.effective_prompt_start_timeout();
        let mut enter_retried = false;
        let mut user_prompt_submitted = false;
        let mut saw_session_end = false;
        let mut turn_completed = false;
        let mut stop_last_message: Option<String> = None;
        let mut saw_transcript_assistant_text = false;
        let mut tool_fallback_seq = 0u64;

        loop {
            if aborted.load(Ordering::Acquire) {
                warm.hook_session.set_responder(None);
                Self::flush_acked_steers(ctx, &steer_state);
                let reason = lock_unpoisoned(&abort_reason)
                    .clone()
                    .unwrap_or_else(|| "Cancelled".to_owned());
                self.warm_pool
                    .release(initial_pool_key, warm, TurnState::Cancelled, true);
                return TurnResult::cancelled(reason, ctx.make_binding(&st.observed_sid));
            }

            Self::process_pty_hook_events(
                ctx,
                &warm,
                &mut st,
                &steer_state,
                &mut user_prompt_submitted,
                &mut saw_session_end,
                &mut turn_completed,
                &mut stop_last_message,
                &mut tool_fallback_seq,
            );
            Self::flush_acked_steers(ctx, &steer_state);
            if Self::process_pty_transcript_records(ctx, &warm, &mut st) {
                saw_transcript_assistant_text = true;
            }

            if turn_completed {
                break;
            }

            let cur_gen = warm.pty.screen_generation();
            if last_screen_gen != Some(cur_gen) {
                last_screen_gen = Some(cur_gen);
                let snap = warm.pty.snapshot();
                let _ = handle_claude_startup_modals(&snap, &warm.pty, &warm.handled_modals);
                if is_resume && !st.resume_confirmed && is_session_lost_message(&snap.visible_text)
                {
                    st.saw_session_lost = true;
                    if st.session_lost_summary.is_empty() {
                        st.session_lost_summary = snap.visible_text.trim().to_owned();
                    }
                } else if is_auth_required_message(&snap.visible_text) {
                    st.saw_auth_error = true;
                    if st.auth_error_summary.is_empty() {
                        st.auth_error_summary = snap.visible_text.trim().to_owned();
                    }
                }
            }

            if !user_prompt_submitted
                && !enter_retried
                && prompt_sent_at.elapsed() >= PTY_SUBMIT_RETRY_DELAY
                && warm.pty.is_alive()
                && !st.saw_auth_error
                && !st.saw_session_lost
            {
                enter_retried = true;
                let _ = warm.pty.send_key(TerminalKey::Enter);
            }

            if !user_prompt_submitted
                && warm.pty.is_alive()
                && prompt_sent_at.elapsed() >= prompt_start_timeout
            {
                let snap = warm.pty.snapshot();
                warm.hook_session.set_responder(None);
                self.warm_pool
                    .release(initial_pool_key, warm, TurnState::Failed, true);
                if is_resume && !st.resume_confirmed && is_session_lost_message(&snap.visible_text)
                {
                    return TurnResult::session_lost(
                        snap.visible_text.trim().to_owned(),
                        ctx.make_binding(bound_sid),
                    );
                }
                let tail = snap
                    .visible_lines
                    .iter()
                    .rev()
                    .map(|s| s.trim())
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                let summary = if st.saw_auth_error && !st.auth_error_summary.is_empty() {
                    st.auth_error_summary
                } else if tail.is_empty() {
                    "Timed out waiting for Claude to accept submitted prompt".to_owned()
                } else {
                    format!(
                        "Timed out waiting for Claude to accept submitted prompt (screen: {tail})"
                    )
                };
                Self::report_slot_error_if_needed(ctx, &summary, None);
                return TurnResult::failed(summary, ctx.make_binding(&st.observed_sid));
            }

            if let Some(ev) = ctx.poll_control(Some(CONTROL_POLL_TIMEOUT)) {
                match ev.kind {
                    ControlKind::Cancel => {
                        warm.hook_session.set_responder(None);
                        Self::flush_acked_steers(ctx, &steer_state);
                        let reason = if ev.instruction.is_empty() {
                            "Cancelled by server".to_owned()
                        } else {
                            ev.instruction
                        };
                        let binding_sid = st.observed_sid.clone();
                        return self.cancel_warm_pty(
                            ctx,
                            initial_pool_key,
                            warm,
                            reason,
                            &binding_sid,
                        );
                    }
                    ControlKind::Steer => {
                        let instr = ev.instruction.trim().to_owned();
                        if !instr.is_empty() {
                            lock_unpoisoned(&steer_state)
                                .pending
                                .push_back((ev.steer_seq, instr));
                        } else {
                            ctx.ack_steer(ev.steer_seq);
                        }
                    }
                }
            }

            if saw_session_end || !warm.pty.is_alive() {
                let final_snap =
                    drain_pty_screen_after_exit(&warm.pty, last_screen_gen.unwrap_or(0));
                Self::process_pty_hook_events(
                    ctx,
                    &warm,
                    &mut st,
                    &steer_state,
                    &mut user_prompt_submitted,
                    &mut saw_session_end,
                    &mut turn_completed,
                    &mut stop_last_message,
                    &mut tool_fallback_seq,
                );
                Self::flush_acked_steers(ctx, &steer_state);
                if Self::process_pty_transcript_records(ctx, &warm, &mut st) {
                    saw_transcript_assistant_text = true;
                }
                if turn_completed {
                    break;
                }
                if is_resume
                    && !st.resume_confirmed
                    && is_session_lost_message(&final_snap.visible_text)
                {
                    st.saw_session_lost = true;
                    if st.session_lost_summary.is_empty() {
                        st.session_lost_summary = final_snap.visible_text.trim().to_owned();
                    }
                } else if is_auth_required_message(&final_snap.visible_text) {
                    st.saw_auth_error = true;
                    if st.auth_error_summary.is_empty() {
                        st.auth_error_summary = final_snap.visible_text.trim().to_owned();
                    }
                }
                warm.hook_session.set_responder(None);
                self.warm_pool
                    .release(initial_pool_key, warm, TurnState::Failed, true);

                if is_resume && !st.resume_confirmed && st.saw_session_lost {
                    let summary = if st.session_lost_summary.is_empty() {
                        format!("Conversation {bound_sid} not found")
                    } else {
                        st.session_lost_summary
                    };
                    return TurnResult::session_lost(summary, ctx.make_binding(bound_sid));
                }

                // Flush any held state if we are failing after non-session-lost exit.
                Self::flush_held_pty_state(ctx, &mut st);
                let rc = final_snap.exited.unwrap_or(-1);
                let summary = if st.saw_auth_error && !st.auth_error_summary.is_empty() {
                    st.auth_error_summary
                } else {
                    let last_line = final_snap
                        .visible_lines
                        .iter()
                        .rev()
                        .map(|s| s.trim())
                        .find(|s| !s.is_empty())
                        .unwrap_or_default();
                    if last_line.is_empty() {
                        format!("claude PTY exited with code {rc}")
                    } else {
                        last_line.to_owned()
                    }
                };
                Self::report_slot_error_if_needed(ctx, &summary, None);
                return TurnResult::failed(summary, ctx.make_binding(&st.observed_sid));
            }
        }

        // Clean completion on Stop: brief bounded transcript drain for trailing records.
        let has_transcript = lock_unpoisoned(&warm.transcript).path().is_some();
        if has_transcript && !saw_transcript_assistant_text {
            let drain_deadline = Instant::now() + PTY_TRANSCRIPT_DRAIN_TIMEOUT;
            while Instant::now() < drain_deadline {
                if Self::process_pty_transcript_records(ctx, &warm, &mut st) {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        } else if has_transcript {
            let _ = Self::process_pty_transcript_records(ctx, &warm, &mut st);
        }

        Self::flush_acked_steers(ctx, &steer_state);
        warm.hook_session.set_responder(None);
        *lock_unpoisoned(&active_pty) = None;

        let final_sid = {
            let obs = warm.get_observed_sid();
            if !obs.is_empty() {
                obs
            } else if !st.observed_sid.is_empty() {
                st.observed_sid.clone()
            } else {
                bound_sid.to_owned()
            }
        };
        let final_pool_key = WarmSessionPool::<WarmClaudePtyHandle>::make_key_for_slot(
            &ctx.parsed_address,
            &final_sid,
            &ctx.effective_permission,
            &ctx.working_dir,
            model_hint.as_deref(),
            effort_val.as_deref(),
            ctx.account_slot_id.as_deref(),
        );
        let final_text = stop_last_message
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| st.last_assistant_text.clone());

        self.release_warm_pty(final_pool_key, warm, TurnState::Completed, false);

        TurnResult::completed(final_text, "", ctx.make_binding(&final_sid))
    }
}

impl HarnessAdapter for ClaudeWorkerAdapter {
    fn harness_name(&self) -> &str {
        &self.harness_name
    }

    fn supports_steer(&self) -> bool {
        resolve_claude_transport(&self.cfg) != CLAUDE_TRANSPORT_PIPE
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
    }

    fn shutdown(&self) {
        self.warm_pool.close();
        self.abort_execution();
    }

    fn check_launch_preflight(&self) -> Result<(), WorkerError> {
        let env = self.scrubbed_env_for_child(None);
        self.check_launch_preflight_with_env(&env)
    }

    fn abort_execution(&self) {
        let callbacks: Vec<AbortCallback> = {
            let st = lock_unpoisoned(&self.active_aborts);
            st.1.values().map(|(_, cb)| Arc::clone(cb)).collect()
        };
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn build_login_command(
        &self,
        slot_home: &Path,
    ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
        lock_unpoisoned(&self.login_auto_prompts).clear();
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("claude binary not found: {}", self.claude_bin))
        })?;
        let claude_dir = slot_home.join(".claude");
        ensure_slot_home_dir(&claude_dir)?;

        let mut cmd = vec![resolved_bin];
        if let Ok(raw_args) = std::env::var("CHOBITS_CLAUDE_LOGIN_ARGS")
            && !raw_args.trim().is_empty()
        {
            cmd.extend(raw_args.split_whitespace().map(str::to_owned));
        } else {
            cmd.push("auth".to_owned());
            cmd.push("login".to_owned());
        }

        let mut env = HashMap::new();
        env.insert("HOME".to_owned(), slot_home.to_string_lossy().into_owned());
        env.insert(
            "CLAUDE_CONFIG_DIR".to_owned(),
            claude_dir.to_string_lossy().into_owned(),
        );
        env.insert("BROWSER".to_owned(), "false".to_owned());
        env.insert("DISPLAY".to_owned(), String::new());
        env.insert("WAYLAND_DISPLAY".to_owned(), String::new());
        env.insert("DBUS_SESSION_BUS_ADDRESS".to_owned(), String::new());
        env.insert("CI".to_owned(), String::new());
        env.insert("ANTHROPIC_API_KEY".to_owned(), String::new());
        env.insert("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), String::new());
        env.insert("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned());
        env.insert("NO_UPDATE_NOTIFIER".to_owned(), "1".to_owned());
        Ok((cmd, env))
    }

    fn on_login_screen_snapshot(
        &self,
        snap: &ScreenSnapshot,
        pty: &PtySession,
        code_submitted: bool,
    ) -> Result<(), String> {
        inspect_claude_alacritty_login_screen(snap, pty, code_submitted, &self.login_auto_prompts)
    }

    fn authenticate_with_api_key(
        &self,
        slot_home: &Path,
        api_key: &str,
        _provider: Option<&str>,
    ) -> Result<(), WorkerError> {
        let trimmed = api_key.trim();
        if trimmed.is_empty()
            || trimmed.len() > 4096
            || trimmed
                .chars()
                .any(|c| c.is_whitespace() || c.is_ascii_control())
        {
            return Err(WorkerError::Config("Invalid API key format".to_owned()));
        }

        let claude_dir = slot_home.join(".claude");
        ensure_slot_home_dir(&claude_dir)?;
        let settings_path = claude_dir.join("settings.json");

        let mut root_obj = fs::read_to_string(&settings_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
            .and_then(|v| match v {
                Value::Object(m) => Some(m),
                _ => None,
            })
            .unwrap_or_default();

        let env_entry = root_obj
            .entry("env".to_owned())
            .or_insert_with(|| json!({}));
        if !env_entry.is_object() {
            *env_entry = json!({});
        }
        if let Some(env_map) = env_entry.as_object_mut() {
            env_map.insert(
                "ANTHROPIC_API_KEY".to_owned(),
                Value::String(trimmed.to_owned()),
            );
        }

        let serialized = serde_json::to_string_pretty(&Value::Object(root_obj))
            .map_err(|e| WorkerError::Config(format!("Failed serializing settings.json: {e}")))?;
        fs::write(&settings_path, serialized).map_err(|e| {
            WorkerError::Config(format!("Failed writing Claude settings.json: {e}"))
        })?;
        fs::set_permissions(&settings_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            WorkerError::Config(format!("Failed setting 0600 on Claude settings.json: {e}"))
        })?;
        let _ = fs::remove_file(claude_dir.join(".credentials.json"));
        Ok(())
    }

    fn verify_and_inspect_slot(
        &self,
        slot_home: &Path,
        slot_id: &str,
    ) -> Result<InspectedSlotAuth, WorkerError> {
        let resolved_bin = self.resolve_binary().ok_or_else(|| {
            WorkerError::Preflight(format!("claude binary not found: {}", self.claude_bin))
        })?;
        let raw_cmd = vec![
            resolved_bin,
            "auth".to_owned(),
            "status".to_owned(),
            "--json".to_owned(),
        ];
        let launch_cmd = self.cfg.harness_utility_command(&raw_cmd, Some(slot_home))?;

        let mut env = self.scrubbed_env_for_child(None);
        Self::apply_slot_env(&mut env, slot_home);

        let outcome = run_with_timeout(&launch_cmd, Some(slot_home), &env, PREFLIGHT_TIMEOUT, true)
            .map_err(|err| {
                WorkerError::Preflight(format!("failed to invoke claude auth status: {err}"))
            })?;
        let Some((status, stdout, stderr)) = outcome else {
            return Err(WorkerError::Preflight(
                "claude auth status timed out after 15s".to_owned(),
            ));
        };

        let out_txt = String::from_utf8_lossy(&stdout).trim().to_owned();
        if let Ok(val) = serde_json::from_str::<Value>(&out_txt) {
            let (fp, suggested_label) =
                inspect_claude_auth_status_and_home(&val, slot_home, slot_id)?;
            if !status.success() {
                return Err(WorkerError::Preflight(
                    "claude auth status exited non-zero".to_owned(),
                ));
            }
            return Ok(InspectedSlotAuth {
                account_fingerprint: fp,
                suggested_label,
                balance: probe_claude_slot_balance(Some(&val), slot_home, slot_id),
            });
        }

        if !status.success() {
            let err_txt = String::from_utf8_lossy(&stderr).trim().to_owned();
            let detail = if !err_txt.is_empty() {
                err_txt
            } else if !out_txt.is_empty() {
                out_txt
            } else {
                format!(
                    "claude auth status exited with code {}",
                    exit_status_code(status)
                )
            };
            return Err(WorkerError::Preflight(format!(
                "claude slot verification failed: {detail}"
            )));
        }

        if !slot_home_has_credentials(slot_home) {
            return Err(WorkerError::Preflight(
                "claude login verification failed: no credentials found in slot home".to_owned(),
            ));
        }
        let fp = hash_slot_home_contents(slot_home, "claude")
            .unwrap_or_else(|| sha256_hex(&format!("claude:slot:{slot_id}")));
        Ok(InspectedSlotAuth {
            account_fingerprint: fp,
            suggested_label: None,
            balance: probe_claude_slot_balance(None, slot_home, slot_id),
        })
    }

    fn discover_models(&self, slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
        if let Some(home) = slot_home {
            let from_slot = discover_models_from_claude_dir(&home.join(".claude"));
            if !from_slot.is_empty() {
                return from_slot;
            }
        }
        if let Ok(custom) = std::env::var("CLAUDE_CONFIG_DIR")
            && !custom.trim().is_empty()
        {
            let from_custom = discover_models_from_claude_dir(&expand_user(custom.trim()));
            if !from_custom.is_empty() {
                return from_custom;
            }
        }
        let from_home = discover_models_from_claude_dir(&expand_user("~/.claude"));
        if !from_home.is_empty() {
            return from_home;
        }
        probe_anthropic_models_api(slot_home, None)
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
        self.warm_pool.evict_slot(slot_id);
        let callbacks: Vec<AbortCallback> = {
            let st = lock_unpoisoned(&self.active_aborts);
            st.1.values()
                .filter(|(s, _)| s.as_deref() == Some(slot_id))
                .map(|(_, cb)| Arc::clone(cb))
                .collect()
        };
        for cb in callbacks {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| cb()));
        }
    }

    fn execute_turn(&self, ctx: &TurnContext) -> TurnResult {
        // 1. Non-prompt pre-flight checks strictly BEFORE ctx.enter_running()
        let Some(resolved_bin) = self.resolve_binary() else {
            return TurnResult::failed(
                format!("claude binary not found: {}", self.claude_bin),
                ctx.make_binding(""),
            );
        };
        let effort_val = match validate_effort_hint(ctx) {
            Ok(v) => v,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let is_resume = !bound_sid.is_empty();
        let model_hint = ctx.model_hint();

        if resolve_claude_transport(&ctx.config) != CLAUDE_TRANSPORT_PIPE {
            let perm_flags = pty_flags();
            return self.execute_turn_pty(
                ctx,
                &resolved_bin,
                &perm_flags,
                &bound_sid,
                is_resume,
                model_hint,
                effort_val,
                active_slot_home.as_deref(),
            );
        }

        let perm_flags = pipe_flags();

        let mut raw_cmd = Vec::with_capacity(perm_flags.len() + 8);
        raw_cmd.push(resolved_bin);
        raw_cmd.extend(perm_flags);
        if is_resume {
            raw_cmd.push("--resume".to_owned());
            raw_cmd.push(bound_sid.clone());
            raw_cmd.push("--allow-account-switch".to_owned());
        }
        if let Some(model) = model_hint {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model);
        }
        if let Some(effort) = effort_val {
            raw_cmd.push("--effort".to_owned());
            raw_cmd.push(effort);
        }

        let agent_session = self.agent_bridge.register_session();
        let sandboxed_cmd = match ctx.build_sandboxed_command_for_slot_with_bridge(
            &raw_cmd,
            active_slot_home.as_deref(),
            Some(agent_session.url_file_dir()),
        ) {
            Ok(cmd) => cmd,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };
        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        agent_session.apply_env(&mut child_env);
        if let Some(ref home) = active_slot_home {
            Self::apply_slot_env(&mut child_env, home);
        }
        let prompt = ctx.build_prompt();

        // 2. Register per-attempt abort handler before mandatory seq=0 barrier
        let proc_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let proc_slot = Arc::clone(&proc_slot);
            Arc::new(move || trigger_abort("Aborted", &abort_reason, &aborted, &proc_slot))
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let agent_turn_guard =
            agent_session.activate_turn(ActiveAgentTurn::from_turn_context(ctx, false));
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
            _agent_turn_guard: Some(agent_turn_guard),
        };
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before execution",
                ctx.make_binding(""),
            );
        }

        // 3. Spawn child and deliver prompt via stdin + EOF strictly AFTER enter_running()
        self.run_claude_subprocess(
            ctx,
            &sandboxed_cmd,
            &child_env,
            &prompt,
            &bound_sid,
            is_resume,
            false,
            &proc_slot,
            &aborted,
            &abort_reason,
            &mut cleanup,
        )
    }

    fn execute_btw(&self, ctx: &TurnContext, btw: &BtwRequest) -> TurnResult {
        let Some(resolved_bin) = self.resolve_binary() else {
            return TurnResult::failed(
                format!("claude binary not found: {}", self.claude_bin),
                ctx.make_binding(""),
            );
        };
        let effort_val = if btw.minimize_effort {
            Some("low".to_owned())
        } else {
            match validate_effort_hint(ctx) {
                Ok(v) => v,
                Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
            }
        };
        let perm_flags = pipe_flags();

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding("")),
        };
        let model_hint = ctx.model_hint();

        let build_btw_raw_cmd = |with_fork: bool| -> Vec<String> {
            let mut cmd = Vec::with_capacity(perm_flags.len() + 10);
            cmd.push(resolved_bin.clone());
            cmd.extend(perm_flags.iter().cloned());
            cmd.push("--no-session-persistence".to_owned());
            if with_fork && !bound_sid.is_empty() {
                cmd.push("--resume".to_owned());
                cmd.push(bound_sid.clone());
                cmd.push("--fork-session".to_owned());
                cmd.push("--allow-account-switch".to_owned());
            }
            if let Some(ref model) = model_hint {
                cmd.push("--model".to_owned());
                cmd.push(model.clone());
            }
            if let Some(ref effort) = effort_val {
                cmd.push("--effort".to_owned());
                cmd.push(effort.clone());
            }
            cmd
        };

        let agent_session = self.agent_bridge.register_session();
        let wrap_query = |raw: &[String]| -> Result<Vec<String>, WorkerError> {
            ctx.build_sandboxed_command_for_slot_with_bridge(
                raw,
                active_slot_home.as_deref(),
                Some(agent_session.url_file_dir()),
            )
        };

        let try_fork = !bound_sid.is_empty();
        let primary_cmd = match wrap_query(&build_btw_raw_cmd(try_fork)) {
            Ok(cmd) => cmd,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };

        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
        agent_session.apply_env(&mut child_env);
        if let Some(ref home) = active_slot_home {
            Self::apply_slot_env(&mut child_env, home);
        }
        let prompt = ctx.build_btw_prompt();

        let proc_slot: Arc<Mutex<Option<Child>>> = Arc::new(Mutex::new(None));
        let aborted = Arc::new(AtomicBool::new(false));
        let abort_reason: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));

        let abort_cb: AbortCallback = {
            let abort_reason = Arc::clone(&abort_reason);
            let aborted = Arc::clone(&aborted);
            let proc_slot = Arc::clone(&proc_slot);
            Arc::new(move || trigger_abort("Aborted", &abort_reason, &aborted, &proc_slot))
        };

        let abort_tok = self.register_abort(ctx.account_slot_id.as_deref(), Arc::clone(&abort_cb));
        let agent_turn_guard =
            agent_session.activate_turn(ActiveAgentTurn::from_turn_context(ctx, true));
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
            _agent_turn_guard: Some(agent_turn_guard),
        };
        ctx.set_abort_handler(Some(abort_cb));

        let entered = ctx.enter_running().unwrap_or(false);
        if !entered {
            return TurnResult::cancelled(
                "Cancelled or lease terminated before BTW execution",
                ctx.make_binding(""),
            );
        }

        let first_res = self.run_claude_subprocess(
            ctx,
            &primary_cmd,
            &child_env,
            &prompt,
            &bound_sid,
            try_fork,
            true,
            &proc_slot,
            &aborted,
            &abort_reason,
            &mut cleanup,
        );

        // If the bound session transcript was unavailable on disk, transparently fall back
        // to a stateless `--no-session-persistence` query without mutating `harness_binding`.
        if try_fork
            && first_res.state == TurnState::SessionLost
            && !aborted.load(Ordering::Acquire)
        {
            *lock_unpoisoned(&proc_slot) = None;
            let fallback_cmd = match wrap_query(&build_btw_raw_cmd(false)) {
                Ok(cmd) => cmd,
                Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
            };
            return self.run_claude_subprocess(
                ctx,
                &fallback_cmd,
                &child_env,
                &prompt,
                "",
                false,
                true,
                &proc_slot,
                &aborted,
                &abort_reason,
                &mut cleanup,
            );
        }

        first_res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::checkpoint::CheckpointerOptions;
    use chobits_core::runtime::execute_claimed_attempt;
    use chobits_core::{
        AccountControlManager, AccountControlOptions, BatchBalanceReportRequest,
        BatchBalanceReportResponse, BtwWorkerWrapper, CheckpointResponse, ClaimTurnRequest,
        ClaimedTurn, HarnessBinding, HarnessModelsReportRequest, HarnessModelsReportResponse,
        InputSnapshot, LoginCompleteAck, LoginCompletePayload, LoginSnapshotAck,
        LogoutSlotAckPayload, LogoutSlotAckResponse, Payload, VirtualTerminal,
        WorkerAccountCommand, WorkerApi,
    };

    fn write_executable(path: &Path, body: &str) {
        let content = if let Some(rest) = body.strip_prefix("#!/usr/bin/env python3\n") {
            let py_shebang = chobits_core::which("python3")
                .map(|p| format!("#!{}", p.display()))
                .unwrap_or_else(|| "#!/usr/bin/env python3".to_owned());
            format!("{py_shebang}\n{rest}")
        } else {
            body.to_owned()
        };
        fs::write(path, content).unwrap();
        let mut perms = fs::metadata(path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(path, perms).unwrap();
    }

    struct RecordingApi {
        checkpoints: Mutex<Vec<Value>>,
        balances: Mutex<Vec<BatchBalanceReportRequest>>,
        snapshots: Mutex<Vec<(String, LoginSnapshotPayload)>>,
        completions: Mutex<Vec<(String, LoginCompletePayload)>>,
        models: Mutex<Vec<HarnessModelsReportRequest>>,
        cancel_on_seq: Mutex<Option<u64>>,
        steers_to_send: Mutex<Vec<chobits_core::TurnSteerDirective>>,
    }

    impl RecordingApi {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                checkpoints: Mutex::new(Vec::new()),
                balances: Mutex::new(Vec::new()),
                snapshots: Mutex::new(Vec::new()),
                completions: Mutex::new(Vec::new()),
                models: Mutex::new(Vec::new()),
                cancel_on_seq: Mutex::new(None),
                steers_to_send: Mutex::new(Vec::new()),
            })
        }
    }

    impl WorkerApi for RecordingApi {
        fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
            Ok(None)
        }

        fn checkpoint(
            &self,
            attempt_id: &str,
            raw_body: &[u8],
        ) -> Result<CheckpointResponse, WorkerError> {
            let body: Value = serde_json::from_slice(raw_body).unwrap();
            let seq = body["checkpoint_seq"].as_u64().unwrap_or(0);
            let state = body["state"].as_str().unwrap_or("running").to_owned();
            self.checkpoints.lock().unwrap().push(body);
            let cancel = self
                .cancel_on_seq
                .lock()
                .unwrap()
                .is_some_and(|target| seq >= target);
            let steers = if state == "running" {
                std::mem::take(&mut *self.steers_to_send.lock().unwrap())
            } else {
                Vec::new()
            };
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                turn_id: "turn-1".to_owned(),
                state,
                last_checkpoint_seq: seq,
                lease_expires_at: "2026-12-25T00:00:00Z".to_owned(),
                cancel_requested: cancel,
                cancel_reason: cancel.then(|| "User cancelled".to_owned()),
                steers,
            })
        }

        fn post_login_snapshot(
            &self,
            login_id: &str,
            payload: &LoginSnapshotPayload,
        ) -> Result<LoginSnapshotAck, WorkerError> {
            self.snapshots
                .lock()
                .unwrap()
                .push((login_id.to_owned(), payload.clone()));
            Ok(LoginSnapshotAck {
                cancel_requested: false,
            })
        }

        fn post_login_complete(
            &self,
            login_id: &str,
            payload: &LoginCompletePayload,
        ) -> Result<LoginCompleteAck, WorkerError> {
            self.completions
                .lock()
                .unwrap()
                .push((login_id.to_owned(), payload.clone()));
            Ok(LoginCompleteAck {
                ok: true,
                committed_slot_id: Some(payload.target_slot_id.clone()),
                discard_slot_dir: false,
            })
        }

        fn post_logout_ack(
            &self,
            _slot_id: &str,
            _payload: &LogoutSlotAckPayload,
        ) -> Result<LogoutSlotAckResponse, WorkerError> {
            Ok(LogoutSlotAckResponse::default())
        }

        fn report_slot_balances(
            &self,
            req: &BatchBalanceReportRequest,
        ) -> Result<BatchBalanceReportResponse, WorkerError> {
            self.balances.lock().unwrap().push(req.clone());
            Ok(BatchBalanceReportResponse::default())
        }

        fn report_harness_models(
            &self,
            req: &HarnessModelsReportRequest,
        ) -> Result<HarnessModelsReportResponse, WorkerError> {
            self.models.lock().unwrap().push(req.clone());
            Ok(HarnessModelsReportResponse {
                updated: req.models.len(),
            })
        }
    }

    fn make_claimed_turn(session_id: &str, text: &str, permission: &str) -> ClaimedTurn {
        let perm = if permission.trim().is_empty() {
            "full-access"
        } else {
            permission
        };
        ClaimedTurn {
            turn_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            attempt_id: "660e8400-e29b-41d4-a716-446655440001".to_owned(),
            conversation_address: "clauder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            workspace_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            thread: chobits_core::ThreadRef::new("laptop", "th-claude-1"),
            wake_id: "42140c51-9d1a-4bb7-b834-71240f670259".to_owned(),
            input_snapshot: InputSnapshot {
                from: "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                revision: 1,
                participants: vec![
                    "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                    "clauder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
                ],
                payload: Payload {
                    text: text.to_owned(),
                    model: Some("claude-opus-4-6".to_owned()),
                    harness: Some("claude".to_owned()),
                    metadata: json!({
                        "thread_iid": 1,
                        "thread_title": "Claude test",
                        "post_seq": 1,
                        "wake_mode": "thread_wake",
                        "reasoning_effort": "high",
                        "permission": perm,
                    }),
                },
                attachments: Vec::new(),
                thread_context: Vec::new(),
                post_edits: Vec::new(),
                omitted_thread_context_count: 0,
                unseen_agreement_seqs: Vec::new(),
                permission_auth: Some(chobits_core::PermissionAuthorization {
                    authorized_perm: perm.to_owned(),
                    ..Default::default()
                }),
                session_recovery_count: 0,
            },
            harness_binding: HarnessBinding {
                session_id: session_id.to_owned(),
                harness: "claude".to_owned(),
                worker_id: String::new(),
                permission: String::new(),
            },
            agent_token: String::new(),
            account_slot_id: None,
            lease_expires_at: "2026-12-25T00:00:00Z".to_owned(),
            secret_leases: Default::default(),
        }
    }

    #[test]
    fn alacritty_virtual_terminal_parses_claude_osc8_oauth_url_and_code_hash_state() {
        let mut vt = VirtualTerminal::new(80, 24, 200);
        let osc8_output = b"Opening browser to sign in\xe2\x80\xa6\r\n\
If the browser didn't open, visit:\r\n\
\x1b]8;;https://claude.ai/oauth/authorize?z-FNwWWW_0xUxPYIcBRPKGs6nVqVkGSfsE2efpygstd3g\x07\
https://claude.ai/oauth/authorize?z-FNwWWW_0xUxPYIcBRPKGs6nVqVkGSfsE2efpygstd3g\
\x1b]8;;\x07\r\n\
Paste code here if prompted > ";
        vt.feed(osc8_output);
        let snap = vt.snapshot(None);
        let challenge = extract_sanitized_login_challenge(&snap.visible_text, snap.exited);
        assert_eq!(challenge.phase, "oauth_code");
        assert!(challenge.awaiting_code);
        assert_eq!(
            challenge.auth_url.as_deref(),
            Some("https://claude.ai/oauth/authorize?z-FNwWWW_0xUxPYIcBRPKGs6nVqVkGSfsE2efpygstd3g")
        );
        assert_eq!(
            validate_oauth_login_submission("authCodeAbc123#stateTokenXyz789").unwrap(),
            "authCodeAbc123#stateTokenXyz789"
        );
    }

    #[test]
    fn alacritty_pty_oauth_login_and_api_key_login_commit_slots_cleanly() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        write_executable(
            &fake_claude,
            r##"#!/usr/bin/env python3
import json, os, pathlib, sys

args = sys.argv[1:]
cdir = pathlib.Path(os.environ.get("CLAUDE_CONFIG_DIR") or (pathlib.Path.home() / ".claude"))

if args[:2] == ["auth", "status"]:
    creds = cdir / ".credentials.json"
    settings = cdir / "settings.json"
    if creds.is_file():
        data = json.loads(creds.read_text())
        oauth = data.get("claudeAiOauth") or {}
        print(json.dumps({
            "loggedIn": True,
            "authMethod": "claude.ai",
            "email": oauth.get("email", "carol@anthropic.example"),
            "orgId": "org-1234",
            "subscriptionType": "max",
            "planTier": "max_20x",
        }))
        sys.exit(0)
    if settings.is_file():
        sdata = json.loads(settings.read_text())
        key = (sdata.get("env") or {}).get("ANTHROPIC_API_KEY", "")
        if key:
            print(json.dumps({
                "loggedIn": True,
                "authMethod": "api_key",
                "apiKeySource": "ANTHROPIC_API_KEY",
            }))
            sys.exit(0)
    print(json.dumps({"loggedIn": False, "authMethod": "none"}))
    sys.exit(1)

if args[:2] == ["auth", "login"]:
    url = "https://claude.ai/oauth/authorize?z-TestAlacrittyPtyChallengeToken12345"
    sys.stdout.write("Opening browser to sign in…\nIf the browser didn't open, visit:\n")
    sys.stdout.write(f"\x1b]8;;{url}\x07{url}\x1b]8;;\x07\n")
    sys.stdout.write("Paste code here if prompted > ")
    sys.stdout.flush()
    code = sys.stdin.readline().strip()
    if "#" not in code:
        sys.stdout.write("That doesn't look like the full code. Copy all of it, including the # in the middle.\n")
        sys.stdout.write("Paste code here if prompted > ")
        sys.stdout.flush()
        # Keep waiting like real claude CLI to test fast-fail detection!
        _ = sys.stdin.readline()
        sys.exit(1)
    cdir.mkdir(parents=True, exist_ok=True)
    (cdir / ".credentials.json").write_text(json.dumps({
        "claudeAiOauth": {
            "accessToken": "sk-ant-oat01-" + code,
            "refreshToken": "sk-ant-ort01-" + code,
            "email": "carol@anthropic.example",
        }
    }))
    print("Login successful.")
    sys.exit(0)

sys.exit(1)
"##,
        );

        let mut cfg = WorkerConfig::test_default("claude", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ws_root = dir.path().join("workspaces");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = dir.path().join("fake-bwrap-passthrough");
        fs::write(
            &fake_bwrap,
            "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        cfg.file_cfg.insert(
            "worker".to_owned(),
            json!({ "claude": { "transport": "pipe" } }),
        );

        let adapter = Arc::new(ClaudeWorkerAdapter::new(
            cfg.clone(),
            fake_claude.to_string_lossy().into_owned(),
        ));
        let api = RecordingApi::new();
        let stop = Arc::new(AtomicBool::new(false));
        let mgr = AccountControlManager::new(
            cfg.clone(),
            Arc::clone(&api),
            Arc::clone(&adapter),
            Arc::clone(&stop),
            AccountControlOptions {
                snapshot_debounce: Duration::from_millis(5),
                ..AccountControlOptions::default()
            },
        );

        // 1. AccountControlManager OAuth login via alacritty_terminal PTY with valid `code#state`
        let slot_oauth = "11111111-2222-4333-8444-555555555555";
        mgr.handle_command(WorkerAccountCommand::StartLogin {
            login_id: "22222222-3333-4444-8555-666666666666".to_owned(),
            target_slot_id: slot_oauth.to_owned(),
            is_relogin: false,
            auth_method: "oauth".to_owned(),
            api_key: None,
            provider: None,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snaps = api.snapshots.lock().unwrap().clone();
            if snaps.iter().any(|(id, s)| {
                id == "22222222-3333-4444-8555-666666666666"
                    && s.auth_url.as_deref()
                        == Some(
                            "https://claude.ai/oauth/authorize?z-TestAlacrittyPtyChallengeToken12345",
                        )
                    && s.awaiting_code
            }) {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for OAuth snapshot: {snaps:?}");
            thread::sleep(Duration::from_millis(20));
        }

        mgr.handle_command(WorkerAccountCommand::SubmitLoginCode {
            login_id: "22222222-3333-4444-8555-666666666666".to_owned(),
            code: Some("validAuthCode#validStatePart".to_owned()),
            confirm: false,
        });

        let deadline = Instant::now() + Duration::from_secs(5);
        let completed = loop {
            let comps = api.completions.lock().unwrap().clone();
            if let Some((_, c)) = comps
                .into_iter()
                .find(|(id, _)| id == "22222222-3333-4444-8555-666666666666")
            {
                break c;
            }
            assert!(Instant::now() < deadline, "timed out waiting for OAuth completion");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(completed.outcome, "completed", "{completed:?}");
        assert_eq!(
            completed.suggested_label.as_deref(),
            Some("c***@anthropic.example (max_20x)")
        );
        assert_eq!(completed.account_fingerprint.as_ref().unwrap().len(), 64);

        // 2. Incomplete OAuth code without `#` fails fast via alacritty screen inspection instead of hanging!
        mgr.handle_command(WorkerAccountCommand::StartLogin {
            login_id: "33333333-4444-4555-8666-777777777777".to_owned(),
            target_slot_id: "44444444-5555-4666-8777-888888888888".to_owned(),
            is_relogin: false,
            auth_method: "oauth".to_owned(),
            api_key: None,
            provider: None,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snaps = api.snapshots.lock().unwrap().clone();
            if snaps
                .iter()
                .any(|(id, s)| id == "33333333-4444-4555-8666-777777777777" && s.awaiting_code)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for second OAuth snapshot: {snaps:?}"
            );
            thread::sleep(Duration::from_millis(20));
        }
        mgr.handle_command(WorkerAccountCommand::SubmitLoginCode {
            login_id: "33333333-4444-4555-8666-777777777777".to_owned(),
            code: Some("missingHashToken".to_owned()),
            confirm: false,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let failed = loop {
            let comps = api.completions.lock().unwrap().clone();
            if let Some((_, c)) = comps
                .into_iter()
                .find(|(id, _)| id == "33333333-4444-4555-8666-777777777777")
            {
                break c;
            }
            assert!(Instant::now() < deadline, "timed out waiting for fast-fail on incomplete code");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(failed.outcome, "failed");
        assert!(
            failed
                .error
                .as_deref()
                .unwrap_or_default()
                .contains("including '#' in the middle"),
            "{failed:?}"
        );

        // 3. Direct non-PTY API key login writes isolated settings.json and passes claude auth status
        mgr.handle_command(WorkerAccountCommand::StartLogin {
            login_id: "55555555-6666-4777-8888-999999999999".to_owned(),
            target_slot_id: "66666666-7777-4888-8999-aaaaaaaaaaaa".to_owned(),
            is_relogin: false,
            auth_method: "api_key".to_owned(),
            api_key: Some("sk-ant-api03-secret-unit-test".to_owned()),
            provider: None,
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        let api_comp = loop {
            let comps = api.completions.lock().unwrap().clone();
            if let Some((_, c)) = comps
                .into_iter()
                .find(|(id, _)| id == "55555555-6666-4777-8888-999999999999")
            {
                break c;
            }
            assert!(Instant::now() < deadline, "timed out waiting for API key login");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(api_comp.outcome, "completed", "{api_comp:?}");
        assert_eq!(
            api_comp.suggested_label.as_deref(),
            Some("Anthropic API Key")
        );
        assert!(
            !serde_json::to_string(&api_comp)
                .unwrap()
                .contains("sk-ant-api03-secret-unit-test")
        );

        mgr.shutdown_all();
    }

    #[test]
    fn turn_execution_status_translation_session_lost_and_btw_fork() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        write_executable(
            &fake_claude,
            r#"#!/usr/bin/env python3
import json, os, sys

args = sys.argv[1:]
prompt = sys.stdin.read()

assert "-p" in args, args
assert "--output-format" in args and "stream-json" in args, args
assert "--verbose" in args, args

resume_sid = args[args.index("--resume") + 1] if "--resume" in args else None
is_fork = "--fork-session" in args
no_persist = "--no-session-persistence" in args

if resume_sid == "missing-session-uuid":
    print(json.dumps({
        "type": "result",
        "subtype": "error_during_execution",
        "is_error": True,
        "session_id": "random-new-uuid",
        "errors": [f"No conversation found with session ID: {resume_sid}"],
        "startup_failure_reason": "resume_target_not_found",
    }), flush=True)
    sys.exit(1)

if "<btw_request " in prompt:
    assert "--permission-mode" in args and "bypassPermissions" in args and "--dangerously-skip-permissions" in args, args
    assert no_persist, args
    effort = args[args.index("--effort") + 1] if "--effort" in args else None
    sid = f"fork-{resume_sid}" if (is_fork and resume_sid) else "ephem-btw"
    print(json.dumps({"type": "system", "subtype": "init", "session_id": sid}), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "session_id": sid,
        "result": f"CLAUDE BTW SUMMARY ({sid}) effort={effort}",
    }), flush=True)
    sys.exit(0)

sid = resume_sid or "claude-sess-001"
print(json.dumps({"type": "system", "subtype": "init", "session_id": sid}), flush=True)
print(json.dumps({
    "type": "assistant",
    "session_id": sid,
    "message": {
        "role": "assistant",
        "content": [
            {"type": "thinking", "thinking": "Inspecting workspace"},
            {"type": "tool_use", "id": "toolu_01", "name": "Bash", "input": {"command": "cargo test"}},
        ],
    },
}), flush=True)
print(json.dumps({
    "type": "user",
    "session_id": sid,
    "message": {
        "role": "user",
        "content": [
            {"type": "tool_result", "tool_use_id": "toolu_01", "content": "ok", "is_error": False},
        ],
    },
}), flush=True)
print(json.dumps({
    "type": "rate_limit_event",
    "rate_limit_info": {
        "status": "allowed",
        "utilization": 0.22,
        "rateLimitType": "5h",
        "resetsAt": "2026-12-25T04:00:00Z",
    },
}), flush=True)
print(json.dumps({
    "type": "assistant",
    "session_id": sid,
    "message": {
        "role": "assistant",
        "content": [{"type": "text", "text": f"Claude completed on {sid}"}],
    },
}), flush=True)
print(json.dumps({
    "type": "result",
    "subtype": "success",
    "is_error": False,
    "session_id": sid,
    "result": f"Claude completed on {sid}",
}), flush=True)
"#,
        );

        let mut cfg = WorkerConfig::test_default("claude", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().join("state").to_string_lossy().into_owned());
        let ws_root = dir.path().join("workspaces");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        let fake_bwrap = dir.path().join("fake-bwrap-passthrough");
        fs::write(
            &fake_bwrap,
            "#!/bin/sh\nwhile [ \"$#\" -gt 0 ] && [ \"$1\" != \"--\" ]; do shift; done\nif [ \"$1\" = \"--\" ]; then shift; fi\nexec \"$@\"\n",
        )
        .unwrap();
        fs::set_permissions(&fake_bwrap, fs::Permissions::from_mode(0o755)).unwrap();
        cfg.bwrap_bin = Some(fake_bwrap.to_string_lossy().into_owned());
        cfg.file_cfg.insert(
            "worker".to_owned(),
            json!({ "claude": { "transport": "pipe" } }),
        );

        let slot_id = "77777777-8888-4999-8aaa-bbbbbbbbbbbb";
        let slot_home = resolve_slot_home(&cfg, "claude", slot_id).unwrap();
        let inner_adapter =
            ClaudeWorkerAdapter::new(cfg.clone(), fake_claude.to_string_lossy().into_owned());
        inner_adapter
            .authenticate_with_api_key(&slot_home, "sk-ant-slot-key", None)
            .unwrap();
        inner_adapter.set_env_override_for_test(Some(std::env::vars().collect()));
        let adapter = Arc::new(BtwWorkerWrapper(inner_adapter));

        // 1. Normal turn execution with slot isolation, tool status translation, and rate_limit_event
        let api = RecordingApi::new();
        let mut claimed1 = make_claimed_turn("", "implement feature", "workspace-write");
        claimed1.account_slot_id = Some(slot_id.to_owned());
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed1,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "completed");
        assert_eq!(term["final_text"], "Claude completed on claude-sess-001");
        assert_eq!(term["harness_binding"]["session_id"], "claude-sess-001");

        let all_events: Vec<&Value> = cps
            .iter()
            .filter_map(|c| c.get("status_events").and_then(Value::as_array))
            .flatten()
            .collect();
        assert!(
            all_events.iter().any(|ev| ev["kind"] == "tool"
                && ev["status"] == "done"
                && ev["label"] == "Bash"
                && ev["detail"] == "cargo test"),
            "missing settled Bash tool event in {all_events:?}"
        );
        let balances = api.balances.lock().unwrap().clone();
        assert_eq!(balances.len(), 1);
        assert!((balances[0].reports[0].remaining_pct - 78.0).abs() < 0.1);

        // 2. Missing native session on resume commits `session_lost` at checkpoint_seq == 1 without prior frame flush
        let api_lost = RecordingApi::new();
        let claimed_lost = make_claimed_turn("missing-session-uuid", "resume please", "full-access");
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_lost),
            claimed_lost,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let lost_cps = api_lost.checkpoints.lock().unwrap().clone();
        assert_eq!(lost_cps.len(), 2, "{lost_cps:?}");
        assert_eq!(lost_cps[0]["checkpoint_seq"], 0);
        assert_eq!(lost_cps[1]["state"], "session_lost");
        assert_eq!(lost_cps[1]["checkpoint_seq"], 1);
        assert_eq!(lost_cps[1]["lost_session_id"], "missing-session-uuid");

        // 3. `/btw` forks bound session with `--fork-session --no-session-persistence` while preserving bound session_id
        //    and minimizes effort to `low` for `summary_refresh`, while preserving configured effort for `quote_ask`.
        let api_btw = RecordingApi::new();
        let mut claimed_btw =
            make_claimed_turn("claude-sess-001", "Summarize thread", "full-access");
        claimed_btw.input_snapshot.payload.metadata = json!({
            "wake_mode": "summary_refresh",
            "permission": "full-access",
            "reasoning_effort": "high",
        });
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_btw),
            claimed_btw,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let btw_cps = api_btw.checkpoints.lock().unwrap().clone();
        let btw_term = btw_cps.last().unwrap();
        assert_eq!(btw_term["state"], "completed");
        assert_eq!(
            btw_term["final_text"],
            "CLAUDE BTW SUMMARY (fork-claude-sess-001) effort=low"
        );
        assert_eq!(
            btw_term["harness_binding"]["session_id"],
            "claude-sess-001"
        );

        let api_quote = RecordingApi::new();
        let mut claimed_quote =
            make_claimed_turn("claude-sess-001", "Explain deadlock", "full-access");
        claimed_quote.input_snapshot.payload.metadata = json!({
            "wake_mode": "quote_ask",
            "quote": "lock order",
            "permission": "full-access",
            "reasoning_effort": "high",
        });
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_quote),
            claimed_quote,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let quote_cps = api_quote.checkpoints.lock().unwrap().clone();
        let quote_term = quote_cps.last().unwrap();
        assert_eq!(quote_term["state"], "completed");
        assert_eq!(
            quote_term["final_text"],
            "CLAUDE BTW SUMMARY (fork-claude-sess-001) effort=high"
        );
    }

    #[test]
    fn model_catalog_parser_decodes_base64_surfaces_and_efforts() {
        let doc = json!({
            "surfaces": {
                "cc": {
                    "model_selector_state": [{
                        "id": "cc",
                        "model": "claude-sonnet-5-6",
                    }],
                    "model_selector_config": [{
                        "id": "cc",
                        "models": [
                            {
                                "id": "claude-opus-5-6",
                                "name": "Opus 5.6",
                                "runtime": {
                                    "effort_levels": ["low", "medium", "high", "xhigh", "max"],
                                    "default_effort": "high",
                                }
                            },
                            {
                                "id": "claude-sonnet-5-6",
                                "name": "Sonnet 5.6",
                                "runtime": {
                                    "effort_levels": ["low", "medium", "high"],
                                    "default_effort": "medium",
                                }
                            }
                        ]
                    }]
                }
            }
        });
        let raw_bytes = serde_json::to_vec(&doc).unwrap();
        const TABLE: &[u8] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::new();
        for chunk in raw_bytes.chunks(3) {
            let b0 = chunk[0];
            let b1 = chunk.get(1).copied().unwrap_or(0);
            let b2 = chunk.get(2).copied().unwrap_or(0);
            b64.push(TABLE[(b0 >> 2) as usize] as char);
            b64.push(TABLE[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
            if chunk.len() > 1 {
                b64.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
            }
            if chunk.len() > 2 {
                b64.push(TABLE[(b2 & 0x3f) as usize] as char);
            }
        }
        let wrapper = json!({ "version": 2, "documentBytes": b64 });
        let parsed = parse_claude_model_catalog_json(&wrapper);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].id, "claude-opus-5-6");
        assert_eq!(parsed[0].display_name.as_deref(), Some("Claude Opus 5.6"));
        assert!(!parsed[0].is_default);
        assert_eq!(parsed[0].default_reasoning_effort.as_deref(), Some("high"));
        assert_eq!(parsed[1].id, "claude-sonnet-5-6");
        assert!(parsed[1].is_default);
    }

    #[test]
    fn discover_models_returns_empty_without_catalog_or_api_and_probes_mock_models_endpoint() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let tmp = tempfile::tempdir().unwrap();
        let empty_home = tmp.path().join("empty-home");
        fs::create_dir_all(&empty_home).unwrap();
        assert!(discover_models_from_claude_dir(&empty_home.join(".claude")).is_empty());
        assert!(probe_anthropic_models_api(Some(&empty_home), Some("disabled")).is_empty());

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut req_buf = [0u8; 4096];
            let _ = stream.read(&mut req_buf);
            let body = json!({
                "data": [
                    {
                        "id": "claude-real-model-1",
                        "display_name": "Claude Real 1",
                        "supported_effort_levels": ["low", "high"],
                        "default_effort": "high"
                    }
                ]
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let api_home = tmp.path().join("api-home");
        let claude_dir = api_home.join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        fs::write(
            claude_dir.join("settings.json"),
            json!({ "env": { "ANTHROPIC_API_KEY": "sk-ant-test-key" } }).to_string(),
        )
        .unwrap();

        let models = probe_anthropic_models_api(
            Some(&api_home),
            Some(&format!("http://{addr}/v1/models")),
        );
        server.join().unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "claude-real-model-1");
        assert_eq!(models[0].display_name.as_deref(), Some("Claude Real 1"));
        assert!(models[0].is_default);
        assert_eq!(models[0].reasoning_efforts, vec!["low", "high"]);
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("high"));
    }

    fn write_fake_pty_claude(script_path: &Path, spawn_log: &Path) {
        let script = format!(
            r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys, termios, tty, urllib.request, time

spawn_log = pathlib.Path({spawn_log:?})
with spawn_log.open("a", encoding="utf-8") as fh:
    fh.write(json.dumps(sys.argv[1:]) + "\n")

args = sys.argv[1:]
assert "-p" not in args, f"unexpected -p in PTY mode: {{args}}"
assert "--allow-account-switch" not in args, f"unexpected --allow-account-switch in PTY mode: {{args}}"
settings = json.loads(args[args.index("--settings") + 1])
resume_sid = args[args.index("--resume") + 1] if "--resume" in args else None

cmd_hooks, http_hooks = {{}}, {{}}
for ev, entries in (settings.get("hooks") or {{}}).items():
    for entry in entries:
        for h in entry.get("hooks") or []:
            if h.get("type") == "command":
                cmd_hooks.setdefault(ev, []).append(h["command"])
            elif h.get("type") == "http":
                http_hooks.setdefault(ev, []).append(h["url"])

def fire(event_name, payload):
    obj = dict(payload)
    obj["hook_event_name"] = event_name
    raw = json.dumps(obj).encode("utf-8")
    out_obj = {{}}
    for cmd in cmd_hooks.get(event_name) or []:
        r = subprocess.run(cmd, shell=True, input=raw, env=os.environ.copy(), capture_output=True, timeout=10)
        s = (r.stdout or b"").decode("utf-8", "replace").strip()
        if s.startswith("{{"):
            out_obj = json.loads(s)
    for url in http_hooks.get(event_name) or []:
        req = urllib.request.Request(url, data=raw, headers={{"Content-Type": "application/json"}}, method="POST")
        with urllib.request.urlopen(req, timeout=10) as resp:
            s = resp.read().decode("utf-8", "replace").strip()
            if s.startswith("{{"):
                out_obj = json.loads(s)
    return out_obj

def append_jsonl(path, obj):
    with path.open("a", encoding="utf-8") as fh:
        fh.write(json.dumps(obj) + "\n")
        fh.flush()

def read_bytes_until(timeout_s=0.1):
    import select
    r, _, _ = select.select([sys.stdin.fileno()], [], [], timeout_s)
    if not r:
        return b""
    return os.read(sys.stdin.fileno(), 4096)

if resume_sid == "missing-pty-sid":
    sys.stdout.write(f"No conversation found with session ID: {{resume_sid}}\n")
    sys.stdout.flush()
    sys.exit(1)

old_t = None
if sys.stdin.isatty():
    old_t = termios.tcgetattr(sys.stdin.fileno())
    tty.setraw(sys.stdin.fileno())

try:
    if os.environ.get("FAKE_SHOW_MODALS") == "1":
        sys.stdout.write("Quick safety check: Is this a project you created?\r\n> No, exit\r\n  Yes, I trust this folder\r\n")
        sys.stdout.flush()
        keys = b""
        while b"\r" not in keys:
            keys += read_bytes_until(0.2)
        assert b"\x1b[B" in keys, f"expected Down before Enter for trust modal, got {{keys!r}}"

        sys.stdout.write("\r\nBypass Permissions mode\r\n> No, exit\r\n  Yes, I accept\r\n")
        sys.stdout.flush()
        keys = b""
        while b"\r" not in keys:
            keys += read_bytes_until(0.2)
        assert b"\x1b[B" in keys, f"expected Down before Enter for bypass modal, got {{keys!r}}"

        sys.stdout.write("\r\nTry the new fullscreen renderer?\r\n> 1. Yes, try it\r\n  2. Not now\r\n")
        sys.stdout.flush()
        keys = b""
        while b"\r" not in keys:
            keys += read_bytes_until(0.2)
        assert b"\x1b[B" in keys, f"expected Down before Enter for fullscreen modal, got {{keys!r}}"

    sid = resume_sid or "claude-pty-sid-1"
    tr_path = pathlib.Path.cwd() / f"{{sid}}.jsonl"
    fire("SessionStart", {{"session_id": sid, "transcript_path": str(tr_path)}})
    sys.stdout.write("❯ ")
    sys.stdout.flush()

    turn = 0
    while True:
        buf = bytearray()
        in_paste = False
        prompt = None
        while prompt is None:
            chunk = os.read(sys.stdin.fileno(), 4096)
            if not chunk or (chunk == b"\x04" and not buf):
                fire("SessionEnd", {{"session_id": sid, "transcript_path": str(tr_path)}})
                sys.exit(0)
            buf.extend(chunk)
            if b"\x1b[200~" in buf:
                in_paste = True
            if in_paste:
                end = buf.find(b"\x1b[201~")
                if end != -1 and (b"\r" in buf[end:] or b"\n" in buf[end:]):
                    prompt = buf[:end].replace(b"\x1b[200~", b"").decode("utf-8", "replace")
            elif b"\r" in buf or b"\n" in buf:
                prompt = buf.split(b"\r", 1)[0].split(b"\n", 1)[0].decode("utf-8", "replace")

        if "WARM_SESSION_LOST" in prompt:
            sys.stdout.write(f"\r\nNo conversation found with session ID: {{sid}}\r\n")
            sys.stdout.flush()
            sys.exit(1)

        turn += 1
        fire("UserPromptSubmit", {{"session_id": sid, "transcript_path": str(tr_path), "prompt": prompt}})

        if "SLOW_CANCEL" in prompt:
            deadline = time.time() + 10.0
            while time.time() < deadline:
                data = read_bytes_until(0.05)
                if b"\x1b" in data:
                    sys.stdout.write("\r\nInterrupted · What should Claude do instead?\r\n")
                    sys.stdout.flush()
                    time.sleep(0.5)
                    sys.exit(0)
            sys.exit(1)

        fire("PreToolUse", {{
            "session_id": sid,
            "transcript_path": str(tr_path),
            "tool_use_id": f"tu_{{turn}}",
            "tool_name": "Bash",
            "tool_input": {{"command": "cargo check"}},
        }})
        if "WAIT_FOR_STEER" in prompt:
            time.sleep(0.3)
        fire("PostToolUse", {{
            "session_id": sid,
            "transcript_path": str(tr_path),
            "tool_use_id": f"tu_{{turn}}",
            "tool_name": "Bash",
            "tool_input": {{"command": "cargo check"}},
            "duration_ms": 55,
        }})

        append_jsonl(tr_path, {{
            "type": "assistant",
            "session_id": sid,
            "message": {{"role": "assistant", "content": [{{"type": "thinking", "thinking": "Thinking step"}}]}},
        }})
        if "EMIT_RATE_LIMIT" in prompt:
            append_jsonl(tr_path, {{
                "type": "rate_limit_event",
                "rate_limit_info": {{
                    "status": "allowed",
                    "utilization": 0.30,
                    "rateLimitType": "5h",
                    "resetsAt": "2026-12-25T05:00:00Z",
                }},
            }})
        if "LAG_TRANSCRIPT" not in prompt:
            append_jsonl(tr_path, {{
                "type": "assistant",
                "session_id": sid,
                "message": {{"role": "assistant", "content": [{{"type": "text", "text": f"stale transcript text {{turn}}"}}]}},
            }})

        reply = f"Authoritative Stop reply turn={{turn}} sid={{sid}}"
        active = False
        while True:
            resp = fire("Stop", {{
                "session_id": sid,
                "transcript_path": str(tr_path),
                "last_assistant_message": reply,
                "stop_hook_active": active,
            }})
            if isinstance(resp, dict) and resp.get("decision") == "block":
                reply = f"{{reply}} | steered: {{resp.get('reason', '')}}"
                active = True
                continue
            break

        sys.stdout.write(f"\r\n{{reply}}\r\n❯ ")
        sys.stdout.flush()
finally:
    if old_t is not None:
        try:
            termios.tcsetattr(sys.stdin.fileno(), termios.TCSADRAIN, old_t)
        except termios.error:
            pass
"#,
            spawn_log = spawn_log.to_string_lossy(),
        );
        write_executable(script_path, &script);
    }

    fn make_pty_test_env(
        dir: &Path,
        fake_claude: &Path,
        extra: &[(&str, &str)],
    ) -> (WorkerConfig, Arc<ClaudeWorkerAdapter>) {
        let mut cfg = WorkerConfig::test_default("claude", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.join("state").to_string_lossy().into_owned());
        let ws_root = dir.join("workspaces");
        fs::create_dir_all(ws_root.join("7c9e6679-7425-40de-944b-e07fc1f90ae7")).unwrap();
        cfg.workspaces_dir = Some(ws_root.to_string_lossy().into_owned());
        cfg.max_warm_sessions = 4;
        cfg.session_idle_ttl_secs = 60;
        let adapter = Arc::new(ClaudeWorkerAdapter::new(
            cfg.clone(),
            fake_claude.to_string_lossy().into_owned(),
        ));
        let mut env: HashMap<String, String> = std::env::vars().collect();
        for (k, v) in extra {
            env.insert((*k).to_owned(), (*v).to_owned());
        }
        adapter.set_env_override_for_test(Some(env));
        (cfg, adapter)
    }

    #[test]
    fn pty_startup_modals_dismissed_once_each_with_down_enter() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) =
            make_pty_test_env(dir.path(), &fake_claude, &[("FAKE_SHOW_MODALS", "1")]);
        let api = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "hello after modals", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "completed", "{cps:?}");
        assert_eq!(
            term["final_text"],
            "Authoritative Stop reply turn=1 sid=claude-pty-sid-1"
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_warm_pool_reuses_single_process_across_two_turns() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);

        let api1 = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api1),
            make_claimed_turn("", "first turn", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let term1 = api1.checkpoints.lock().unwrap().last().unwrap().clone();
        assert_eq!(term1["state"], "completed");
        assert_eq!(
            term1["final_text"],
            "Authoritative Stop reply turn=1 sid=claude-pty-sid-1"
        );
        assert_eq!(term1["harness_binding"]["session_id"], "claude-pty-sid-1");

        let api2 = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api2),
            make_claimed_turn("claude-pty-sid-1", "second turn", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let term2 = api2.checkpoints.lock().unwrap().last().unwrap().clone();
        assert_eq!(term2["state"], "completed");
        assert_eq!(
            term2["final_text"],
            "Authoritative Stop reply turn=2 sid=claude-pty-sid-1"
        );

        let spawns = fs::read_to_string(&spawn_log).unwrap();
        assert_eq!(
            spawns.lines().count(),
            1,
            "expected warm pool reuse (1 spawn), got:\n{spawns}"
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_hybrid_hooks_emit_tool_events_and_transcript_thought() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        let api = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "inspect repo", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let all_events: Vec<&Value> = cps
            .iter()
            .filter_map(|c| c.get("status_events").and_then(Value::as_array))
            .flatten()
            .collect();
        assert!(
            all_events.iter().any(|ev| ev["kind"] == "tool"
                && ev["status"] == "running"
                && ev["label"] == "Bash"
                && ev["detail"] == "cargo check"),
            "missing running Bash tool event in {all_events:?}"
        );
        assert!(
            all_events.iter().any(|ev| ev["kind"] == "tool"
                && ev["status"] == "done"
                && ev["label"] == "Bash"
                && ev["durationMs"] == 55),
            "missing done Bash tool event with durationMs in {all_events:?}"
        );
        assert!(
            all_events
                .iter()
                .any(|ev| ev["kind"] == "thought" && ev["detail"] == "Thinking step"),
            "missing thought event from transcript in {all_events:?}"
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_stop_last_assistant_message_wins_over_lagging_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        let api = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "LAG_TRANSCRIPT", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let term = api.checkpoints.lock().unwrap().last().unwrap().clone();
        assert_eq!(term["state"], "completed");
        assert_eq!(
            term["final_text"],
            "Authoritative Stop reply turn=1 sid=claude-pty-sid-1"
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_transcript_rate_limit_event_reports_slot_balance() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        let slot_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        let slot_home = resolve_slot_home(&cfg, "claude", slot_id).unwrap();
        adapter
            .authenticate_with_api_key(&slot_home, "sk-ant-pty-slot-key", None)
            .unwrap();

        let api = RecordingApi::new();
        let mut claimed = make_claimed_turn("", "EMIT_RATE_LIMIT", "full-access");
        claimed.account_slot_id = Some(slot_id.to_owned());
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            claimed,
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let balances = api.balances.lock().unwrap().clone();
        assert_eq!(balances.len(), 1, "{balances:?}");
        assert!((balances[0].reports[0].remaining_pct - 70.0).abs() < 0.1);
        adapter.shutdown();
    }

    #[test]
    fn pty_session_lost_on_resume_emits_zero_frames_and_closes_pty() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);

        // Cold resume missing session
        let api_lost = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_lost),
            make_claimed_turn("missing-pty-sid", "hello", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let lost_cps = api_lost.checkpoints.lock().unwrap().clone();
        assert_eq!(lost_cps.len(), 2, "{lost_cps:?}");
        assert_eq!(lost_cps[0]["checkpoint_seq"], 0);
        assert_eq!(lost_cps[1]["state"], "session_lost");
        assert_eq!(lost_cps[1]["checkpoint_seq"], 1);
        assert_eq!(lost_cps[1]["lost_session_id"], "missing-pty-sid");
        assert!(adapter.warm_pool.is_empty());

        // Warm session lost on resume
        let api1 = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api1),
            make_claimed_turn("", "warm up", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        assert_eq!(adapter.warm_pool.len(), 1);

        let api_warm_lost = RecordingApi::new();
        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api_warm_lost),
            make_claimed_turn("claude-pty-sid-1", "WARM_SESSION_LOST", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();
        let warm_lost_cps = api_warm_lost.checkpoints.lock().unwrap().clone();
        assert_eq!(warm_lost_cps.len(), 2, "{warm_lost_cps:?}");
        assert_eq!(warm_lost_cps[0]["checkpoint_seq"], 0);
        assert_eq!(warm_lost_cps[1]["state"], "session_lost");
        assert_eq!(warm_lost_cps[1]["checkpoint_seq"], 1);
        assert_eq!(warm_lost_cps[1]["lost_session_id"], "claude-pty-sid-1");
        assert!(adapter.warm_pool.is_empty());
        adapter.shutdown();
    }

    #[test]
    fn pty_steer_injected_via_stop_responder_and_acked() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        let api = RecordingApi::new();
        api.steers_to_send
            .lock()
            .unwrap()
            .push(chobits_core::TurnSteerDirective {
                steer_seq: 7,
                id: "steer-7".to_owned(),
                post_seq: 7,
                instruction: "also mention tests".to_owned(),
                requested_by: "alice".to_owned(),
                created_at: "2026-12-25T00:00:00Z".to_owned(),
                input_snapshot: None,
            });

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "WAIT_FOR_STEER", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "completed", "{cps:?}");
        assert_eq!(
            term["final_text"],
            "Authoritative Stop reply turn=1 sid=claude-pty-sid-1 | steered: also mention tests"
        );
        assert!(
            cps.iter().any(|c| c.get("acked_steer_seq").and_then(Value::as_u64) == Some(7)),
            "expected acked_steer_seq == 7 in {cps:?}"
        );
        adapter.shutdown();
    }

    #[test]
    fn pty_escape_cancel_returns_cancelled_and_closes_pty() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude");
        let spawn_log = dir.path().join("spawns.log");
        write_fake_pty_claude(&fake_claude, &spawn_log);

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        let api = RecordingApi::new();
        *api.cancel_on_seq.lock().unwrap() = Some(1);

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "SLOW_CANCEL", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "cancelled", "{cps:?}");
        assert!(adapter.warm_pool.is_empty());
        adapter.shutdown();
    }

    #[test]
    fn handle_claude_trust_modal_respects_existing_selection() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude-trust-yes");
        let keys_log = dir.path().join("keys.log");
        write_executable(
            &script,
            &format!(
                r#"#!/usr/bin/env python3
import os, sys, termios, tty, time
if sys.stdin.isatty():
    tty.setraw(sys.stdin.fileno())
sys.stdout.write("Do you trust the contents of this project?\r\n> Yes, I trust this folder\r\n  No, exit\r\n")
sys.stdout.flush()
data = os.read(sys.stdin.fileno(), 64)
with open({keys_log:?}, "wb") as f:
    f.write(data)
time.sleep(0.3)
"#,
                keys_log = keys_log.to_string_lossy()
            ),
        );

        let pty = PtySession::spawn(
            script.to_str().unwrap(),
            &[],
            PtyConfig {
                cols: 120,
                rows: 32,
                ..PtyConfig::default()
            },
        )
        .unwrap();
        let handled = Mutex::new(HashSet::new());
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut dismissed = None;
        while Instant::now() < deadline {
            let snap = pty.snapshot();
            if let Some(tag) = handle_claude_startup_modals(&snap, &pty, &handled) {
                dismissed = Some(tag);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(dismissed, Some("workspace_trust"));
        let dl2 = Instant::now() + Duration::from_secs(2);
        while !keys_log.exists() && Instant::now() < dl2 {
            thread::sleep(Duration::from_millis(20));
        }
        let sent = fs::read(&keys_log).unwrap();
        assert!(sent.contains(&b'\r'), "expected Enter, got {sent:?}");
        assert!(
            !sent.windows(3).any(|w| w == b"\x1b[B"),
            "must NOT press Down when Yes is already selected: {sent:?}"
        );
        pty.terminate(Duration::from_millis(200));
    }

    #[test]
    fn handle_claude_onboarding_modals_dismisses_theme_and_security_notes_with_enter() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude-onboarding");
        let keys_log = dir.path().join("onboarding-keys.log");
        write_executable(
            &script,
            &format!(
                r#"#!/usr/bin/env python3
import os, sys, termios, tty, time
if sys.stdin.isatty():
    tty.setraw(sys.stdin.fileno())
log = bytearray()
sys.stdout.write("Welcome to Claude Code v2.1.358\r\nChoose the text style that looks best with your terminal\r\nTo change this later, run /theme\r\n❯ ✔ Auto (match terminal)\r\n  Dark mode\r\n")
sys.stdout.flush()
d1 = os.read(sys.stdin.fileno(), 64)
log.extend(b"1:" + d1 + b"\n")
sys.stdout.write("\x1b[2J\x1b[HSecurity notes:\r\n 1. Claude can make mistakes.\r\n 2. Due to prompt injection risks, only use it with code you trust.\r\nPress Enter to continue\r\n")
sys.stdout.flush()
d2 = os.read(sys.stdin.fileno(), 64)
log.extend(b"2:" + d2 + b"\n")
with open({keys_log:?}, "wb") as f:
    f.write(log)
time.sleep(0.3)
"#,
                keys_log = keys_log.to_string_lossy()
            ),
        );

        let pty = PtySession::spawn(
            script.to_str().unwrap(),
            &[],
            PtyConfig {
                cols: 120,
                rows: 32,
                ..PtyConfig::default()
            },
        )
        .unwrap();
        let handled = Mutex::new(HashSet::new());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut dismissed = Vec::new();
        while Instant::now() < deadline && dismissed.len() < 2 {
            let snap = pty.snapshot();
            if let Some(tag) = handle_claude_startup_modals(&snap, &pty, &handled) {
                dismissed.push(tag);
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            dismissed,
            vec!["onboarding_theme", "onboarding_security_notes"]
        );
        let dl2 = Instant::now() + Duration::from_secs(2);
        while !keys_log.exists() && Instant::now() < dl2 {
            thread::sleep(Duration::from_millis(20));
        }
        let sent = fs::read(&keys_log).unwrap();
        assert!(
            !sent.windows(3).any(|w| w == b"\x1b[B"),
            "onboarding modals must press Enter without Down: {sent:?}"
        );
        assert!(sent.starts_with(b"1:\r\n") || sent.starts_with(b"1:\r"));
        assert!(sent.windows(3).any(|w| w == b"2:\r"));
        pty.terminate(Duration::from_millis(200));
    }

    #[test]
    fn handle_claude_trust_modal_recovers_from_selection_bounce_back() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake-claude-trust-bounce");
        let outcome_log = dir.path().join("outcome.log");
        write_executable(
            &script,
            &format!(
                r#"#!/usr/bin/env python3
import os, select, sys, termios, tty, time
if sys.stdin.isatty():
    tty.setraw(sys.stdin.fileno())
fd = sys.stdin.fileno()
selected = 0
bounced = False

def draw():
    sys.stdout.write("\x1b[2J\x1b[HTrust this folder?\r\n")
    if selected == 0:
        sys.stdout.write("❯ No, exit\r\n  Yes, I trust this folder\r\n")
    else:
        sys.stdout.write("  No, exit\r\n❯ Yes, I trust this folder\r\n")
    sys.stdout.flush()

draw()
buf = bytearray()
while True:
    r, _, _ = select.select([fd], [], [], 0.05)
    if not r:
        continue
    chunk = os.read(fd, 64)
    if not chunk:
        break
    buf.extend(chunk)
    while buf:
        if buf.startswith(b"\x1b[B"):
            del buf[:3]
            selected = 1
            draw()
            if not bounced:
                # Simulate Claude 2.1.358 resetting selection back to No, exit 50ms later.
                bounced = True
                time.sleep(0.05)
                selected = 0
                draw()
        elif buf[0] in (13, 10):
            del buf[:1]
            with open({outcome_log:?}, "w") as f:
                f.write("TRUSTED" if selected == 1 else "REJECTED")
            sys.exit(0 if selected == 1 else 1)
        else:
            del buf[:1]
"#,
                outcome_log = outcome_log.to_string_lossy()
            ),
        );

        let pty = PtySession::spawn(
            script.to_str().unwrap(),
            &[],
            PtyConfig {
                cols: 120,
                rows: 32,
                ..PtyConfig::default()
            },
        )
        .unwrap();
        let handled = Mutex::new(HashSet::new());
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut dismissed = None;
        while Instant::now() < deadline {
            let snap = pty.snapshot();
            if let Some(tag) = handle_claude_startup_modals(&snap, &pty, &handled) {
                dismissed = Some(tag);
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(dismissed, Some("workspace_trust"));
        let dl2 = Instant::now() + Duration::from_secs(2);
        while !outcome_log.exists() && Instant::now() < dl2 {
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(fs::read_to_string(&outcome_log).unwrap(), "TRUSTED");
        pty.terminate(Duration::from_millis(200));
    }

    #[test]
    fn ensure_claude_onboarding_completed_sets_flag_preserving_fields() {
        let dir = tempfile::tempdir().unwrap();
        let claude_dir = dir.path().join(".claude");
        fs::create_dir_all(&claude_dir).unwrap();
        let cfg_path = claude_dir.join(".claude.json");
        fs::write(&cfg_path, r#"{"firstStartVersion":"2.1.358","userID":"u1"}"#).unwrap();
        let ws = Path::new("/tmp/test-ws-123");

        ensure_claude_onboarding_completed(dir.path(), ws);

        let parsed: Value = serde_json::from_str(&fs::read_to_string(&cfg_path).unwrap()).unwrap();
        assert_eq!(parsed["hasCompletedOnboarding"], Value::Bool(true));
        assert_eq!(
            parsed["projects"]["/tmp/test-ws-123"]["hasTrustDialogAccepted"],
            Value::Bool(true)
        );
        assert_eq!(parsed["firstStartVersion"], Value::String("2.1.358".into()));
        assert_eq!(parsed["userID"], Value::String("u1".into()));

        // Missing file in a fresh slot home should remain untouched (no spurious file created).
        let empty = tempfile::tempdir().unwrap();
        ensure_claude_onboarding_completed(empty.path(), ws);
        assert!(!empty.path().join(".claude/.claude.json").exists());
    }

    #[test]
    fn pty_prompt_start_timeout_fails_with_screen_context() {
        let dir = tempfile::tempdir().unwrap();
        let fake_claude = dir.path().join("fake-claude-hang");
        let hook_helper = dir.path().join("hook-relay");
        write_executable(
            &fake_claude,
            r#"#!/usr/bin/env python3
import json, os, sys, termios, tty, time, urllib.request
if sys.stdin.isatty():
    tty.setraw(sys.stdin.fileno())
url = os.environ["CHOBITS_HOOK_BRIDGE_URL"]
body = json.dumps({"hook_event_name": "SessionStart", "session_id": "sid-hang", "transcript_path": "/tmp/x.jsonl"}).encode()
req = urllib.request.Request(url, data=body, headers={"Content-Type": "application/json"}, method="POST")
urllib.request.urlopen(req, timeout=5).read()
sys.stdout.write("❯ \r\nCLAUDE_STUCK_LINE\r\n")
sys.stdout.flush()
_ = os.read(sys.stdin.fileno(), 4096)
time.sleep(10)
"#,
        );
        let _ = hook_helper;

        let (cfg, adapter) = make_pty_test_env(dir.path(), &fake_claude, &[]);
        adapter.set_prompt_start_timeout_for_test(Some(Duration::from_millis(300)));
        let api = RecordingApi::new();

        execute_claimed_attempt(
            &cfg,
            Arc::clone(&api),
            make_claimed_turn("", "HANG_PROMPT", "full-access"),
            Arc::clone(&adapter),
            None,
            None,
            Duration::from_millis(20),
            CheckpointerOptions::default(),
        )
        .unwrap();

        let cps = api.checkpoints.lock().unwrap().clone();
        let term = cps.last().unwrap();
        assert_eq!(term["state"], "failed", "{cps:?}");
        let summary = term["summary"].as_str().unwrap_or("");
        assert!(
            summary.contains("Timed out waiting for Claude to accept submitted prompt"),
            "unexpected summary: {summary}"
        );
        assert!(summary.contains("CLAUDE_STUCK_LINE"), "unexpected summary: {summary}");
        assert!(adapter.warm_pool.is_empty());
        adapter.shutdown();
    }

    #[test]
    fn probe_claude_slot_balance_reports_api_key_and_tier_hints() {
        let dir = tempfile::tempdir().unwrap();
        let api_home = dir.path().join("api");
        fs::create_dir_all(api_home.join(".claude")).unwrap();
        fs::write(
            api_home.join(".claude/settings.json"),
            r#"{"env":{"ANTHROPIC_API_KEY":"sk-ant-test"}}"#,
        )
        .unwrap();
        let api_rep = probe_claude_slot_balance_with_usage_url(
            Some(&json!({"authMethod": "api_key"})),
            &api_home,
            "slot-api",
            Some("disabled"),
        );
        assert_eq!(api_rep.health, SlotHealth::Ready);
        assert!(!api_rep.measured);
        assert_eq!(
            api_rep.quota_hint.as_deref(),
            Some("API key (pay-as-you-go)")
        );

        let oauth_home = dir.path().join("oauth");
        fs::create_dir_all(oauth_home.join(".claude")).unwrap();
        fs::write(
            oauth_home.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"stub-non-oat","subscriptionType":"max"}}"#,
        )
        .unwrap();
        let tier_rep = probe_claude_slot_balance_with_usage_url(
            Some(&json!({"loggedIn": true, "planTier": "max_5x"})),
            &oauth_home,
            "slot-oauth",
            Some("disabled"),
        );
        assert_eq!(tier_rep.health, SlotHealth::Ready);
        assert_eq!(tier_rep.quota_hint.as_deref(), Some("Claude (max_5x)"));
    }

    #[test]
    fn probe_claude_slot_balance_reads_live_usage_endpoint() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf);
            let body = r#"{"five_hour":{"utilization":30.0,"resets_at":"2026-12-25T10:00:00Z"},"seven_day":{"utilization":12.0,"resets_at":"2026-12-30T00:00:00Z"}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        });

        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("oauth-live");
        fs::create_dir_all(home.join(".claude")).unwrap();
        fs::write(
            home.join(".claude/.credentials.json"),
            r#"{"claudeAiOauth":{"accessToken":"sk-ant-oat-mock-token"}}"#,
        )
        .unwrap();

        let rep = probe_claude_slot_balance_with_usage_url(
            None,
            &home,
            "slot-live",
            Some(&format!("http://{addr}/usage")),
        );
        let _ = server.join();

        assert!(rep.measured);
        assert_eq!(rep.health, SlotHealth::Ready);
        assert!((rep.remaining_pct - 70.0).abs() < 0.1);
        assert!(rep.quota_hint.as_deref().unwrap_or("").contains("5h: 70% left"));
    }

    #[test]
    fn account_model_catalog_cache_is_discovered() {
        let dir = tempfile::tempdir().unwrap();
        let cache = dir.path().join("cache").join("model-catalog");
        fs::create_dir_all(&cache).unwrap();
        let doc = json!({
            "version": 2,
            "catalog": {
                "surface": "cc",
                "config": {
                    "id": "cc",
                    "models": [
                        {"id": "claude-fable-5-2", "name": "Fable 5.2"},
                        {
                            "id": "claude-opus-5-6",
                            "name": "Opus 5.6",
                            "runtime": {"effort_levels": ["low", "max"], "default_effort": "low"}
                        },
                        {"id": "claude-sonnet-4-6", "name": "Sonnet 4.6", "disabled": true}
                    ]
                },
                "state": {
                    "model": "claude-opus-5-6",
                    "thinking_by_model": [
                        {"id": "claude-fable-5-2", "thinking": {"type": "effort", "effort": "high"}}
                    ]
                }
            }
        });
        fs::write(cache.join("0a1b-cc.json"), doc.to_string()).unwrap();
        fs::write(cache.join("0a1b-cc.badges.json"), "{}").unwrap();
        fs::write(cache.join("published-floor.json"), r#"{"version":1}"#).unwrap();

        let models = discover_models_from_claude_dir(dir.path());
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["claude-fable-5-2", "claude-opus-5-6"]);
        assert_eq!(models[0].default_reasoning_effort.as_deref(), Some("high"));
        // Efforts the catalog does not report are never made up.
        assert!(models[0].reasoning_efforts.is_empty());
        assert!(models[1].is_default);
        assert_eq!(models[1].reasoning_efforts, ["low", "max"]);

        let empty = tempfile::tempdir().unwrap();
        assert!(discover_models_from_claude_dir(empty.path()).is_empty());
    }
}
