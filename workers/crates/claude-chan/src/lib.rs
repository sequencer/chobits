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
    BtwRequest, HarnessAdapter, HarnessModelSpec, InspectedSlotAuth, LoginSnapshotPayload,
    MAX_FRAME_LINE_BYTES, ParsedRateLimit, PtyConfig, PtySession, ScreenSnapshot,
    SlotBalanceReport, SlotHealth, TerminalKey, TurnContext, TurnResult, TurnState, WorkerConfig,
    WorkerError, WorkerStatusEvent, build_auth_expired_balance_report,
    build_exhausted_balance_report, build_logged_out_balance_report, build_login_sandboxed_command,
    build_sandboxed_command_for_slot, claude_flags_for_permission, decode_base64url,
    ensure_slot_home_dir, expand_user, extract_sanitized_login_challenge, hash_slot_home_contents,
    is_auth_expired_error, is_local_oauth_callback_url, is_rate_limit_error, make_status_event,
    mask_email_or_label, resolve_accounts_root, resolve_slot_home, resolve_workspaces_root,
    sha256_hex, slot_home_has_credentials, try_deliver_local_oauth_callback,
    validate_oauth_login_submission, validate_slot_id, which, wipe_dir_contents_safe,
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
const LOGIN_PTY_COLS: u16 = 120;
const LOGIN_PTY_ROWS: u16 = 32;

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

/// Return `claude` CLI flags for a normalized Chobits permission tier.
pub fn claude_cli_flags_for_permission(permission: Option<&str>) -> Result<Vec<String>, WorkerError> {
    claude_flags_for_permission(permission)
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

/// Parse a Claude Code `published-*.json` model catalog wrapper (`documentBytes` base64 JSON)
/// or raw decoded catalog JSON into [`HarnessModelSpec`] records.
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

    let Some(cc) = doc
        .get("surfaces")
        .and_then(Value::as_object)
        .and_then(|s| s.get("cc").or_else(|| s.get("claude_code")))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };

    let default_model_id = cc
        .get("model_selector_state")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|st| st.get("model"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut default_effort_by_model: HashMap<String, String> = HashMap::new();
    if let Some(thinking_arr) = cc
        .get("model_selector_state")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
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

    let Some(models_arr) = cc
        .get("model_selector_config")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|cfg| cfg.get("models"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };

    let fallback_efforts: Vec<String> = VALID_CLAUDE_EFFORTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for item in models_arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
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
        if efforts.is_empty() {
            efforts = fallback_efforts.clone();
        }

        let default_reasoning_effort = runtime
            .and_then(|rt| rt.get("default_effort"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| default_effort_by_model.get(&key).cloned())
            .or_else(|| Some("medium".to_owned()));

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

fn fallback_claude_models() -> Vec<HarnessModelSpec> {
    let efforts: Vec<String> = VALID_CLAUDE_EFFORTS
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    [
        ("claude-opus-4-6", "Claude Opus 4.6", true, "high"),
        ("claude-sonnet-4-6", "Claude Sonnet 4.6", false, "medium"),
        ("claude-haiku-4-5", "Claude Haiku 4.5", false, "medium"),
    ]
    .into_iter()
    .map(|(id, label, is_def, def_eff)| HarnessModelSpec {
        id: id.to_owned(),
        display_name: Some(label.to_owned()),
        is_default: is_def,
        reasoning_efforts: efforts.clone(),
        default_reasoning_effort: Some(def_eff.to_owned()),
    })
    .collect()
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
            name.starts_with("published-")
                && name.ends_with(".json")
                && name != "published-floor.json"
        })
        .collect();
    candidates.sort();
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
    let ws_root = resolve_workspaces_root(&adapter.cfg);
    let accounts_root = resolve_accounts_root(&adapter.cfg);
    let state_dir = adapter.cfg.state_dir.as_deref().map(Path::new);
    let launch_cmd = build_login_sandboxed_command(
        &raw_cmd,
        slot_home,
        &ws_root,
        state_dir,
        Some(&accounts_root),
        adapter.cfg.bwrap_bin.as_deref(),
        &adapter.cfg.sandbox_mask_paths,
        Some(&adapter.cfg.working_dir),
    )?;

    let pty_cfg = PtyConfig {
        cols: LOGIN_PTY_COLS,
        rows: LOGIN_PTY_ROWS,
        scrollback: 500,
        working_dir: Some(slot_home.to_path_buf()),
        env: extra_env,
        scrub_env: true,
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

/// Chobits worker adapter for Anthropic Claude Code CLI (`claude`).
pub struct ClaudeWorkerAdapter {
    pub cfg: WorkerConfig,
    pub harness_name: String,
    pub claude_bin: String,
    active_aborts: Mutex<(u64, HashMap<u64, (Option<String>, AbortCallback)>)>,
    login_auto_prompts: Mutex<HashSet<String>>,
    #[cfg(test)]
    env_override: Mutex<Option<HashMap<String, String>>>,
}

impl ClaudeWorkerAdapter {
    pub fn new(cfg: WorkerConfig, claude_bin: impl Into<String>) -> Self {
        let harness_name = cfg.harness_name.clone();
        Self {
            cfg,
            harness_name,
            claude_bin: claude_bin.into(),
            active_aborts: Mutex::new((0, HashMap::new())),
            login_auto_prompts: Mutex::new(HashSet::new()),
            #[cfg(test)]
            env_override: Mutex::new(None),
        }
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
            return Err(WorkerError::Preflight(format!(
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
            let (h, rx) = spawn_line_reader(
                stdout,
                move |line: String| {
                    let mut to_emit: Vec<String> = Vec::new();
                    let mut status_to_emit: Vec<WorkerStatusEvent> = Vec::new();
                    let mut sid_to_bind: Option<String> = None;
                    let mut rate_limit_report: Option<SlotBalanceReport> = None;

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
                                        if !ev_sid.is_empty() && !st.suppress_session_bind {
                                            st.observed_sid = ev_sid.clone();
                                            sid_to_bind = Some(ev_sid);
                                        }
                                        st.emit_or_hold(line, &mut to_emit);
                                    }
                                    "assistant" => {
                                        let is_api_err = map
                                            .get("is_api_error_message")
                                            .and_then(Value::as_bool)
                                            .unwrap_or(false);
                                        if let Some(code) =
                                            map.get("api_error_status").and_then(Value::as_u64)
                                        {
                                            st.api_error_status = Some(code);
                                        }
                                        let (ff, fs) = st.confirm_resume();
                                        to_emit.extend(ff);
                                        status_to_emit.extend(fs);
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
                },
                MAX_FRAME_LINE_BYTES,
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
}

impl HarnessAdapter for ClaudeWorkerAdapter {
    fn harness_name(&self) -> &str {
        &self.harness_name
    }

    fn supports_steer(&self) -> bool {
        false
    }

    fn supports_per_attempt_abort(&self) -> bool {
        true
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
        let ws_root = resolve_workspaces_root(&self.cfg);
        let accounts_root = resolve_accounts_root(&self.cfg);
        let state_dir = self.cfg.state_dir.as_deref().map(Path::new);
        let launch_cmd = build_login_sandboxed_command(
            &raw_cmd,
            slot_home,
            &ws_root,
            state_dir,
            Some(&accounts_root),
            self.cfg.bwrap_bin.as_deref(),
            &self.cfg.sandbox_mask_paths,
            Some(&self.cfg.working_dir),
        )?;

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
                balance: SlotBalanceReport::unmeasured_ready(slot_id),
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
            balance: SlotBalanceReport::unmeasured_ready(slot_id),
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
        fallback_claude_models()
    }

    fn wipe_slot_credentials(&self, slot_home: &Path) -> Result<(), WorkerError> {
        wipe_dir_contents_safe(slot_home)
    }

    fn on_slot_logged_out(&self, slot_id: &str) {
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
        let perm_flags = match claude_cli_flags_for_permission(Some(&ctx.effective_permission)) {
            Ok(flags) => flags,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };

        let bound_sid = ctx.bound_session_id().trim().to_owned();
        let active_slot_home = match self.resolve_active_slot_home(ctx) {
            Ok(home) => home,
            Err(msg) => return TurnResult::failed(msg, ctx.make_binding(&bound_sid)),
        };
        let is_resume = !bound_sid.is_empty();

        let mut raw_cmd = Vec::with_capacity(perm_flags.len() + 8);
        raw_cmd.push(resolved_bin);
        raw_cmd.extend(perm_flags);
        if is_resume {
            raw_cmd.push("--resume".to_owned());
            raw_cmd.push(bound_sid.clone());
            raw_cmd.push("--allow-account-switch".to_owned());
        }
        if let Some(model) = ctx.model_hint() {
            raw_cmd.push("--model".to_owned());
            raw_cmd.push(model);
        }
        if let Some(effort) = effort_val {
            raw_cmd.push("--effort".to_owned());
            raw_cmd.push(effort);
        }

        let sandboxed_cmd =
            match ctx.build_sandboxed_command_for_slot(&raw_cmd, active_slot_home.as_deref()) {
                Ok(cmd) => cmd,
                Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
            };
        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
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
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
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

    fn execute_btw(&self, ctx: &TurnContext, _btw: &BtwRequest) -> TurnResult {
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
        let perm_flags = match claude_cli_flags_for_permission(Some("read-only")) {
            Ok(flags) => flags,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };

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

        let ws_root = resolve_workspaces_root(&ctx.config);
        let accounts_root = resolve_accounts_root(&ctx.config);
        let state_dir = ctx.config.state_dir.as_deref().map(Path::new);
        let wrap_readonly = |raw: &[String]| -> Result<Vec<String>, WorkerError> {
            build_sandboxed_command_for_slot(
                raw,
                "read-only",
                &ctx.working_dir,
                &ws_root,
                state_dir,
                Some(&accounts_root),
                active_slot_home.as_deref(),
                ctx.config.bwrap_bin.as_deref(),
                &ctx.config.sandbox_mask_paths,
                &ctx.config.harness_state_dirs,
                Some(&ctx.config.working_dir),
            )
        };

        let try_fork = !bound_sid.is_empty();
        let primary_cmd = match wrap_readonly(&build_btw_raw_cmd(try_fork)) {
            Ok(cmd) => cmd,
            Err(err) => return TurnResult::failed(err.to_string(), ctx.make_binding("")),
        };

        let mut child_env = self.scrubbed_env_for_child(Some(ctx));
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
        let mut cleanup = TurnCleanup {
            adapter: self,
            ctx,
            abort_tok,
            proc_slot: Arc::clone(&proc_slot),
            out_join: None,
            out_done: None,
            err_join: None,
            err_done: None,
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
            let fallback_cmd = match wrap_readonly(&build_btw_raw_cmd(false)) {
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
            Ok(CheckpointResponse {
                attempt_id: attempt_id.to_owned(),
                turn_id: "turn-1".to_owned(),
                state,
                last_checkpoint_seq: seq,
                lease_expires_at: "2026-12-25T00:00:00Z".to_owned(),
                cancel_requested: cancel,
                cancel_reason: cancel.then(|| "User cancelled".to_owned()),
                steers: Vec::new(),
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
        ClaimedTurn {
            turn_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            attempt_id: "660e8400-e29b-41d4-a716-446655440001".to_owned(),
            conversation_address: "clauder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            workspace_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            origin_site: "laptop".to_owned(),
            origin_message_id: "msg-1".to_owned(),
            input_snapshot: InputSnapshot {
                request_id: Some("req-1".to_owned()),
                origin_site: "laptop".to_owned(),
                origin_message_id: "msg-1".to_owned(),
                from: "alice@laptop~11111111-2222-4333-8444-555555555555".to_owned(),
                target_address: "clauder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
                conversation_address: "clauder@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7"
                    .to_owned(),
                revision: 1,
                content_hash: "0".repeat(64),
                payload: Payload {
                    text: text.to_owned(),
                    model: Some("claude-opus-4-6".to_owned()),
                    harness: Some("claude".to_owned()),
                    reasoning_effort: Some("high".to_owned()),
                    outcome: None,
                    turn_id: None,
                    request_message_id: None,
                    metadata: json!({
                        "studio_thread_id": "th-claude-1",
                        "studio_thread_iid": 1,
                        "studio_thread_title": "Claude test",
                        "studio_post_seq": 1,
                        "permission": permission,
                    }),
                },
                attachments: Vec::new(),
                correspondence: Vec::new(),
                thread_context: Vec::new(),
                omitted_thread_context_count: 0,
                studio_collaboration_note: false,
                permission_auth: None,
                included_delivery_seqs: Vec::new(),
                mailbox_cursor_after: 0,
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
        cfg.workspaces_dir = Some(dir.path().join("workspaces").to_string_lossy().into_owned());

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

if "[BTW Side Request]" in prompt:
    assert "--permission-mode" in args and "plan" in args, args
    assert no_persist, args
    sid = f"fork-{resume_sid}" if (is_fork and resume_sid) else "ephem-btw"
    print(json.dumps({"type": "system", "subtype": "init", "session_id": sid}), flush=True)
    print(json.dumps({
        "type": "result",
        "subtype": "success",
        "is_error": False,
        "session_id": sid,
        "result": f"CLAUDE BTW SUMMARY ({sid})",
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
        cfg.workspaces_dir = Some(dir.path().join("workspaces").to_string_lossy().into_owned());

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
        let api_btw = RecordingApi::new();
        let mut claimed_btw =
            make_claimed_turn("claude-sess-001", "Summarize thread", "full-access");
        claimed_btw.input_snapshot.payload.metadata = json!({
            "studio_thread_id": "th-claude-1",
            "studio_wake_mode": "summary_refresh",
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
            "CLAUDE BTW SUMMARY (fork-claude-sess-001)"
        );
        assert_eq!(
            btw_term["harness_binding"]["session_id"],
            "claude-sess-001"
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
}
