//! Worker Account Pool: blinded credential fingerprinting, normalized quota/rate-limit
//! translation, staging-to-slot atomic promotion, and interactive Web CLI-Login PTY driver.

use crate::client::WorkerApi;
use crate::config::{
    WorkerConfig, ensure_slot_home_dir, resolve_accounts_root, resolve_slot_dir, resolve_slot_home,
    validate_harness_segment, validate_slot_id,
};
use crate::pty::{PtyConfig, PtySession, ScreenSnapshot, TerminalKey};
use crate::runtime::HarnessAdapter;
use crate::types::{
    AccountControlPollRequest, BatchBalanceReportRequest, HarnessModelSpec,
    HarnessModelsReportRequest, LoginCompletePayload, LoginSnapshotPayload, LogoutSlotAckPayload,
    SlotBalanceReport, SlotHealth, WorkerAccountCommand, WorkerError, truncate_valid_utf8,
};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const MAX_CONCURRENT_LOGINS: usize = 4;
pub const DEFAULT_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
pub const DEFAULT_SNAPSHOT_DEBOUNCE: Duration = Duration::from_millis(60);
pub const DEFAULT_ACCOUNT_POLL_WAIT_MS: u64 = 20_000;
pub const DEFAULT_UNSUPPORTED_BACKOFF: Duration = Duration::from_secs(5);
pub const DEFAULT_COOLDOWN_CHECK_INTERVAL: Duration = Duration::from_secs(60);
pub const DEFAULT_FAST_RETRY_INTERVAL: Duration = Duration::from_secs(15);

fn resolve_cooldown_check_interval() -> Duration {
    std::env::var("CHOBITS_ACCOUNT_CHECK_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| Duration::from_secs(secs.max(10)))
        .unwrap_or(DEFAULT_COOLDOWN_CHECK_INTERVAL)
}

const INTERNAL_LOGIN_PTY_COLS: u16 = 120;
const INTERNAL_LOGIN_PTY_ROWS: u16 = 32;

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------
// Pure-Rust SHA-256 (FIPS 180-4) & Base64URL helpers (zero extra dependencies)
// ---------------------------------------------------------------------------

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Compute lowercase 64-character hex SHA-256 digest of `data`.
pub fn sha256_hex_bytes(data: &[u8]) -> String {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

/// Compute lowercase 64-character hex SHA-256 digest of a UTF-8 string.
pub fn sha256_hex(input: &str) -> String {
    sha256_hex_bytes(input.as_bytes())
}

/// Decode standard or URL-safe Base64 (with or without `=` padding).
pub fn decode_base64url(input: &str) -> Option<Vec<u8>> {
    let trimmed = input.trim().trim_end_matches('=');
    let mut vals = Vec::with_capacity(trimmed.len());
    for b in trimmed.bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        };
        vals.push(v);
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let mut i = 0;
    while i < vals.len() {
        let rem = vals.len() - i;
        if rem == 1 {
            return None;
        }
        let a = vals[i];
        let b = vals[i + 1];
        out.push((a << 2) | (b >> 4));
        if rem >= 3 {
            let c = vals[i + 2];
            out.push((b << 4) | (c >> 2));
            if rem >= 4 {
                let d = vals[i + 3];
                out.push((c << 6) | d);
            }
        }
        i += 4;
    }
    Some(out)
}

/// Safely decode the middle payload segment of a JWT without verifying signature or logging raw tokens.
pub fn decode_jwt_payload_claims(token: &str) -> Option<Map<String, Value>> {
    let mut parts = token.trim().split('.');
    let _header = parts.next()?;
    let payload_b64 = parts.next()?;
    let _sig = parts.next()?;
    if parts.next().is_some() || payload_b64.is_empty() {
        return None;
    }
    let raw = decode_base64url(payload_b64)?;
    match serde_json::from_slice::<Value>(&raw).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// Mask an email address (`alice@example.com` -> `a***@example.com`) or generic label safely.
pub fn mask_email_or_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((local, domain)) = trimmed.split_once('@') {
        let mut chars = local.chars();
        if let Some(first) = chars.next() {
            return format!("{first}***@{domain}");
        }
        return format!("***@{domain}");
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 2 {
        "***".to_owned()
    } else {
        format!("{}***{}", chars[0], chars[chars.len() - 1])
    }
}

/// Inspect a Codex `auth.json` file to compute a blinded 64-hex SHA-256 fingerprint
/// and an optional masked suggested label (never returning or logging raw tokens).
pub fn inspect_codex_auth_json(auth_path: &Path) -> Option<(String, Option<String>)> {
    let raw_bytes = fs::read(auth_path).ok()?;
    if raw_bytes.is_empty() {
        return None;
    }
    if let Ok(Value::Object(root)) = serde_json::from_slice::<Value>(&raw_bytes) {
        let tokens_obj = root.get("tokens").and_then(Value::as_object);
        let id_tok = tokens_obj
            .and_then(|t| t.get("id_token"))
            .and_then(Value::as_str)
            .or_else(|| root.get("id_token").and_then(Value::as_str));
        let access_tok = tokens_obj
            .and_then(|t| t.get("access_token"))
            .and_then(Value::as_str)
            .or_else(|| root.get("access_token").and_then(Value::as_str));

        let claims = id_tok
            .and_then(decode_jwt_payload_claims)
            .or_else(|| access_tok.and_then(decode_jwt_payload_claims));

        if let Some(claims) = claims {
            let auth_ns = claims
                .get("https://api.openai.com/auth")
                .and_then(Value::as_object);
            let profile_ns = claims
                .get("https://api.openai.com/profile")
                .and_then(Value::as_object);

            let email = claims
                .get("email")
                .and_then(Value::as_str)
                .or_else(|| {
                    profile_ns
                        .and_then(|p| p.get("email"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let sub = claims
                .get("sub")
                .and_then(Value::as_str)
                .or_else(|| {
                    auth_ns
                        .and_then(|a| a.get("chatgpt_user_id"))
                        .and_then(Value::as_str)
                })
                .or_else(|| {
                    auth_ns
                        .and_then(|a| a.get("user_id"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let account_id = auth_ns
                .and_then(|a| a.get("chatgpt_account_id"))
                .and_then(Value::as_str)
                .or_else(|| {
                    tokens_obj
                        .and_then(|t| t.get("account_id"))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let plan = auth_ns
                .and_then(|a| a.get("chatgpt_plan_type"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let identity_seed = match (sub, email, account_id) {
                (Some(s), _, Some(acct)) => format!("codex:{s}:{acct}"),
                (Some(s), _, None) => format!("codex:{s}"),
                (None, Some(e), Some(acct)) => format!("codex:{}:{acct}", e.to_ascii_lowercase()),
                (None, Some(e), None) => format!("codex:{}", e.to_ascii_lowercase()),
                (None, None, Some(acct)) => format!("codex:acct:{acct}"),
                (None, None, None) => format!("codex:raw:{}", sha256_hex_bytes(&raw_bytes)),
            };
            let fingerprint = sha256_hex(&identity_seed);

            let suggested_label = match (email, plan) {
                (Some(e), Some(p)) => Some(format!("{} ({p})", mask_email_or_label(e))),
                (Some(e), None) => Some(mask_email_or_label(e)),
                (None, Some(p)) => Some(format!("codex ({p})")),
                (None, None) => None,
            };
            return Some((fingerprint, suggested_label));
        }

        if let Some(api_key) = root
            .get("OPENAI_API_KEY")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let fingerprint = sha256_hex(&format!("codex:apikey:{api_key}"));
            return Some((fingerprint, Some("OpenAI API Key".to_owned())));
        }
    }

    let inner_hash = sha256_hex_bytes(&raw_bytes);
    Some((sha256_hex(&format!("codex:file:{inner_hash}")), None))
}

/// Deterministic blinded SHA-256 fingerprint across credential files in `slot_home` (excluding `sessions/`).
pub fn hash_slot_home_contents(slot_home: &Path, prefix: &str) -> Option<String> {
    if !slot_home.is_dir() {
        return None;
    }
    let mut files: Vec<PathBuf> = Vec::new();
    collect_files_excluding_sessions(slot_home, slot_home, &mut files);
    if files.is_empty() {
        return None;
    }
    files.sort();
    let mut acc = String::new();
    acc.push_str(prefix);
    for path in files {
        let rel = path.strip_prefix(slot_home).unwrap_or(&path);
        if let Ok(bytes) = fs::read(&path) {
            acc.push('|');
            acc.push_str(&rel.to_string_lossy());
            acc.push('=');
            acc.push_str(&sha256_hex_bytes(&bytes));
        }
    }
    Some(sha256_hex(&acc))
}

fn collect_files_excluding_sessions(root: &Path, cur: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(cur) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if cur == root && name == "sessions" {
            continue;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_dir() {
            collect_files_excluding_sessions(root, &path, out);
        } else if ft.is_file() {
            out.push(path);
        }
    }
}

/// Return `true` if `slot_home` exists and has at least one credential/config file (excluding `sessions/`).
pub fn slot_home_has_credentials(slot_home: &Path) -> bool {
    if !slot_home.is_dir() {
        return false;
    }
    let mut files = Vec::new();
    collect_files_excluding_sessions(slot_home, slot_home, &mut files);
    !files.is_empty()
}

/// Remove all files and subdirectories inside `dir` (safe even if `dir` does not exist).
pub fn wipe_dir_contents_safe(dir: &Path) -> Result<(), WorkerError> {
    if !dir.exists() {
        return Ok(());
    }
    let entries = fs::read_dir(dir).map_err(|e| {
        WorkerError::Config(format!("Failed to read slot dir '{}': {e}", dir.display()))
    })?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            fs::remove_dir_all(&p).map_err(|e| {
                WorkerError::Config(format!("Failed to remove '{}': {e}", p.display()))
            })?;
        } else {
            fs::remove_file(&p).map_err(|e| {
                WorkerError::Config(format!("Failed to remove '{}': {e}", p.display()))
            })?;
        }
    }
    Ok(())
}

/// Promote staging credentials from `staging_home` into `target_home`.
/// When `target_home` already exists (e.g. `is_relogin`), atomically replaces files while
/// preserving an existing `sessions/` subdirectory.
pub fn promote_staging_home(
    staging_home: &Path,
    target_home: &Path,
    is_relogin: bool,
) -> Result<(), WorkerError> {
    if !staging_home.is_dir() {
        return Err(WorkerError::Config(format!(
            "Staging home '{}' does not exist",
            staging_home.display()
        )));
    }

    if is_relogin || target_home.exists() {
        ensure_slot_home_dir(target_home)?;
        copy_dir_preserving_sessions(staging_home, target_home, true)?;
        let _ = fs::set_permissions(target_home, fs::Permissions::from_mode(0o700));
        return Ok(());
    }

    if let Some(parent) = target_home.parent() {
        fs::create_dir_all(parent).map_err(|e| {
            WorkerError::Config(format!(
                "Failed to create target slot dir '{}': {e}",
                parent.display()
            ))
        })?;
        let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
    }

    if fs::rename(staging_home, target_home).is_err() {
        ensure_slot_home_dir(target_home)?;
        copy_dir_preserving_sessions(staging_home, target_home, false)?;
    }
    let _ = fs::set_permissions(target_home, fs::Permissions::from_mode(0o700));
    Ok(())
}

fn copy_dir_preserving_sessions(
    src: &Path,
    dst: &Path,
    preserve_sessions: bool,
) -> Result<(), WorkerError> {
    let entries = fs::read_dir(src).map_err(|e| {
        WorkerError::Config(format!("Failed to read staging dir '{}': {e}", src.display()))
    })?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if preserve_sessions && name == "sessions" {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(&name);
        let ft = entry.file_type().map_err(|e| {
            WorkerError::Config(format!("Failed to stat '{}': {e}", src_path.display()))
        })?;
        if ft.is_dir() {
            fs::create_dir_all(&dst_path).map_err(|e| {
                WorkerError::Config(format!("Failed to create '{}': {e}", dst_path.display()))
            })?;
            copy_dir_preserving_sessions(&src_path, &dst_path, false)?;
        } else if ft.is_file() {
            let tmp_name = format!(
                ".{}.tmp-{}",
                name.to_string_lossy(),
                Uuid::new_v4().simple()
            );
            let tmp_dst = dst.join(tmp_name);
            fs::copy(&src_path, &tmp_dst).map_err(|e| {
                WorkerError::Config(format!(
                    "Failed to copy '{}' to '{}': {e}",
                    src_path.display(),
                    tmp_dst.display()
                ))
            })?;
            let _ = fs::set_permissions(&tmp_dst, fs::Permissions::from_mode(0o600));
            fs::rename(&tmp_dst, &dst_path).map_err(|e| {
                let _ = fs::remove_file(&tmp_dst);
                WorkerError::Config(format!(
                    "Failed to atomically promote '{}': {e}",
                    dst_path.display()
                ))
            })?;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Normalized Quota & Rate-Limit Translation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct ParsedRateLimit {
    pub remaining_pct: f64,
    pub reset_at: Option<String>,
    pub health: SlotHealth,
    pub quota_hint: Option<String>,
}

fn format_window_label(window_minutes: Option<u64>, fallback_name: &str) -> String {
    if let Some(mins) = window_minutes {
        if mins == 0 {
            return fallback_name.to_owned();
        }
        if mins % (24 * 60) == 0 {
            return format!("{}d", mins / (24 * 60));
        }
        if mins % 60 == 0 {
            return format!("{}h", mins / 60);
        }
        return format!("{mins}m");
    }
    fallback_name.to_owned()
}

fn parse_reset_timestamp(val: Option<&Value>) -> Option<String> {
    let v = val?;
    if let Some(s) = v.as_str() {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            return None;
        }
        if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
            return Some(dt.with_timezone(&Utc).to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
        }
        if let Ok(num) = trimmed.parse::<i64>() {
            return epoch_to_iso(num);
        }
        return None;
    }
    if let Some(num) = v.as_i64() {
        return epoch_to_iso(num);
    }
    if let Some(f) = v.as_f64()
        && f.is_finite()
        && f > 0.0
    {
        return epoch_to_iso(f as i64);
    }
    None
}

fn epoch_to_iso(raw: i64) -> Option<String> {
    if raw <= 0 {
        return None;
    }
    let secs = if raw > 10_000_000_000 { raw / 1000 } else { raw };
    DateTime::<Utc>::from_timestamp(secs, 0)
        .map(|dt| dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

struct ParsedWindow {
    label: String,
    remaining_pct: f64,
    reset_at: Option<String>,
}

fn parse_single_window(obj: &Map<String, Value>, fallback_name: &str) -> Option<ParsedWindow> {
    let remaining_pct = if let Some(rem) = obj
        .get("remaining_percent")
        .or_else(|| obj.get("remainingPercent"))
        .and_then(Value::as_f64)
    {
        rem.clamp(0.0, 100.0)
    } else if let Some(used) = obj
        .get("used_percent")
        .or_else(|| obj.get("usedPercent"))
        .and_then(Value::as_f64)
    {
        (100.0 - used).clamp(0.0, 100.0)
    } else {
        return None;
    };

    let window_mins = obj
        .get("window_minutes")
        .or_else(|| obj.get("windowDurationMins"))
        .or_else(|| obj.get("window_duration_mins"))
        .or_else(|| obj.get("windowMinutes"))
        .and_then(Value::as_u64);

    let reset_at = parse_reset_timestamp(
        obj.get("resets_at")
            .or_else(|| obj.get("resetsAt"))
            .or_else(|| obj.get("reset_at"))
            .or_else(|| obj.get("resetAt")),
    )
    .or_else(|| {
        obj.get("resets_in_seconds")
            .or_else(|| obj.get("resetsInSeconds"))
            .and_then(Value::as_i64)
            .filter(|&s| s > 0)
            .map(|s| {
                (Utc::now() + ChronoDuration::seconds(s))
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            })
    });

    let label = format_window_label(window_mins, fallback_name);
    Some(ParsedWindow {
        label,
        remaining_pct,
        reset_at,
    })
}

fn find_rate_limits_object(val: &Value) -> Option<&Map<String, Value>> {
    let obj = val.as_object()?;
    if let Some(by_id) = obj.get("rateLimitsByLimitId").and_then(Value::as_object) {
        if let Some(codex_bucket) = by_id.get("codex").and_then(Value::as_object)
            && (codex_bucket.contains_key("primary")
                || codex_bucket.contains_key("secondary")
                || codex_bucket.contains_key("individualLimit"))
        {
            return Some(codex_bucket);
        }
        for sub in by_id.values() {
            if let Some(sub_obj) = sub.as_object()
                && (sub_obj.contains_key("primary")
                    || sub_obj.contains_key("secondary")
                    || sub_obj.contains_key("individualLimit"))
            {
                return Some(sub_obj);
            }
        }
    }
    if obj.contains_key("primary") || obj.contains_key("secondary") {
        return Some(obj);
    }
    for key in ["rate_limits", "rateLimits"] {
        if let Some(sub) = obj.get(key).and_then(Value::as_object) {
            return Some(sub);
        }
    }
    for container in ["result", "params", "payload", "info", "msg", "data", "account"] {
        if let Some(sub) = obj.get(container)
            && let Some(found) = find_rate_limits_object(sub)
        {
            return Some(found);
        }
    }
    None
}

fn find_ordinary_usage_disallowed(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    if obj.get("ordinaryUsageAllowed").and_then(Value::as_bool) == Some(false) {
        return true;
    }
    for container in ["result", "params", "payload", "data"] {
        if let Some(sub) = obj.get(container)
            && find_ordinary_usage_disallowed(sub)
        {
            return true;
        }
    }
    false
}

/// Merge a sparse `account/rateLimits/updated` notification or fresh `account/rateLimits/read`
/// payload into an in-memory `RateLimitSnapshot` JSON object, preserving non-null fields.
pub fn merge_codex_rate_limit_snapshots(base: &mut Value, update: &Value) {
    let Some(upd_rl) = find_rate_limits_object(update) else {
        return;
    };
    if !base.is_object() {
        *base = Value::Object(Map::new());
    }
    let Some(base_map) = base.as_object_mut() else {
        return;
    };
    for (k, v) in upd_rl {
        if v.is_null() {
            continue;
        }
        if let (Some(existing_sub), Some(upd_sub)) =
            (base_map.get_mut(k).and_then(Value::as_object_mut), v.as_object())
        {
            for (sk, sv) in upd_sub {
                if !sv.is_null() {
                    existing_sub.insert(sk.clone(), sv.clone());
                }
            }
        } else {
            base_map.insert(k.clone(), v.clone());
        }
    }
    if find_ordinary_usage_disallowed(update) {
        base_map.insert("ordinaryUsageAllowed".to_owned(), Value::Bool(false));
    } else if update
        .as_object()
        .and_then(|o| {
            o.get("ordinaryUsageAllowed").or_else(|| {
                o.get("result")
                    .and_then(Value::as_object)
                    .and_then(|r| r.get("ordinaryUsageAllowed"))
            })
        })
        .and_then(Value::as_bool)
        == Some(true)
    {
        base_map.insert("ordinaryUsageAllowed".to_owned(), Value::Bool(true));
    }
}

/// Parse Codex JSON-RPC `account/rateLimits/read` responses, `account/rateLimits/updated`
/// notifications, or `token_count` `rate_limits` objects into a normalized `remaining_pct`
/// (`0.0..=100.0`), bottleneck `reset_at`, and human `quota_hint`.
pub fn parse_codex_rate_limits(val: &Value) -> Option<ParsedRateLimit> {
    let rl = find_rate_limits_object(val)?;
    let mut windows: Vec<ParsedWindow> = Vec::new();
    for (key, fallback) in [("primary", "primary"), ("secondary", "secondary")] {
        if let Some(win_obj) = rl.get(key).and_then(Value::as_object)
            && let Some(parsed) = parse_single_window(win_obj, fallback)
        {
            windows.push(parsed);
        }
    }
    if let Some(ind_obj) = rl.get("individualLimit").and_then(Value::as_object) {
        let is_unlimited = ind_obj
            .get("limit")
            .and_then(Value::as_str)
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("unlimited"));
        if !is_unlimited && let Some(parsed) = parse_single_window(ind_obj, "spend") {
            windows.push(parsed);
        }
    }

    let blocked_by_flag = find_ordinary_usage_disallowed(val)
        || rl.get("ordinaryUsageAllowed").and_then(Value::as_bool) == Some(false)
        || rl.get("spendControlReached").and_then(Value::as_bool) == Some(true)
        || rl
            .get("rateLimitReachedType")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.trim().is_empty());

    if windows.is_empty() {
        // Check if `rl` itself is a single window object.
        if let Some(single) = parse_single_window(rl, "quota") {
            windows.push(single);
        } else if blocked_by_flag {
            return Some(ParsedRateLimit {
                remaining_pct: 0.0,
                reset_at: None,
                health: SlotHealth::Exhausted,
                quota_hint: rl
                    .get("rateLimitReachedType")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            });
        } else {
            return None;
        }
    }

    let mut min_idx = 0usize;
    for (idx, w) in windows.iter().enumerate().skip(1) {
        if w.remaining_pct < windows[min_idx].remaining_pct {
            min_idx = idx;
        }
    }

    let raw_remaining = if blocked_by_flag {
        0.0
    } else {
        (windows[min_idx].remaining_pct * 10.0).round() / 10.0
    };
    let reset_at = windows[min_idx]
        .reset_at
        .clone()
        .or_else(|| windows.iter().find_map(|w| w.reset_at.clone()));

    let hint_parts: Vec<String> = windows
        .iter()
        .map(|w| {
            let pct = (w.remaining_pct * 10.0).round() / 10.0;
            if (pct - pct.trunc()).abs() < 0.05 {
                format!("{}: {:.0}% left", w.label, pct)
            } else {
                format!("{}: {:.1}% left", w.label, pct)
            }
        })
        .collect();
    let quota_hint = (!hint_parts.is_empty()).then(|| hint_parts.join(" · "));
    let health = if raw_remaining <= 0.0 {
        SlotHealth::Exhausted
    } else {
        SlotHealth::Ready
    };

    Some(ParsedRateLimit {
        remaining_pct: raw_remaining,
        reset_at,
        health,
        quota_hint,
    })
}

/// Parse `agy usage --json` output into a normalized `ParsedRateLimit`.
pub fn parse_agy_usage_json(val: &Value) -> Option<ParsedRateLimit> {
    let groups = val
        .get("command")
        .and_then(|c| c.get("data"))
        .and_then(|d| d.get("groups"))
        .or_else(|| val.get("groups"))
        .and_then(Value::as_array)?;

    struct GroupQuota {
        name: String,
        window: String,
        remaining_pct: f64,
        reset_at: Option<String>,
    }

    let mut parsed_groups: Vec<GroupQuota> = Vec::new();
    for g in groups {
        let Some(g_obj) = g.as_object() else {
            continue;
        };
        let g_name = g_obj
            .get("name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Quota");
        let Some(buckets) = g_obj.get("buckets").and_then(Value::as_array) else {
            continue;
        };
        let mut group_min: Option<GroupQuota> = None;
        for b in buckets {
            let Some(b_obj) = b.as_object() else {
                continue;
            };
            let Some(frac) = b_obj.get("remaining_fraction").and_then(Value::as_f64) else {
                continue;
            };
            let pct = (frac * 100.0).clamp(0.0, 100.0);
            let win = b_obj
                .get("window")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("quota")
                .to_owned();
            let reset_at = parse_reset_timestamp(b_obj.get("reset_time"));
            let candidate = GroupQuota {
                name: g_name.to_owned(),
                window: win,
                remaining_pct: pct,
                reset_at,
            };
            if group_min
                .as_ref()
                .is_none_or(|cur| candidate.remaining_pct < cur.remaining_pct)
            {
                group_min = Some(candidate);
            }
        }
        if let Some(gm) = group_min {
            parsed_groups.push(gm);
        }
    }

    if parsed_groups.is_empty() {
        return None;
    }

    let all_exhausted = parsed_groups.iter().all(|g| g.remaining_pct <= 0.0);
    let bottleneck_idx = parsed_groups
        .iter()
        .enumerate()
        .filter(|(_, g)| all_exhausted || g.remaining_pct > 0.0)
        .min_by(|(_, a), (_, b)| {
            a.remaining_pct
                .partial_cmp(&b.remaining_pct)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(i, _)| i)
        .unwrap_or(0);

    let remaining_pct = (parsed_groups[bottleneck_idx].remaining_pct * 10.0).round() / 10.0;
    let reset_at = parsed_groups[bottleneck_idx]
        .reset_at
        .clone()
        .or_else(|| parsed_groups.iter().find_map(|g| g.reset_at.clone()));

    let hint_parts: Vec<String> = parsed_groups
        .iter()
        .map(|g| {
            let pct = (g.remaining_pct * 10.0).round() / 10.0;
            if (pct - pct.trunc()).abs() < 0.05 {
                format!("{} ({}): {:.0}% left", g.name, g.window, pct)
            } else {
                format!("{} ({}): {:.1}% left", g.name, g.window, pct)
            }
        })
        .collect();

    Some(ParsedRateLimit {
        remaining_pct: if all_exhausted { 0.0 } else { remaining_pct },
        reset_at,
        health: if all_exhausted {
            SlotHealth::Exhausted
        } else {
            SlotHealth::Ready
        },
        quota_hint: Some(hint_parts.join(" · ")),
    })
}

/// Parse Anthropic's `/api/oauth/usage` JSON payload into a normalized [`ParsedRateLimit`].
pub fn parse_anthropic_oauth_usage_json(val: &Value) -> Option<ParsedRateLimit> {
    let obj = val.as_object()?;
    let windows_spec = [
        ("five_hour", "5h"),
        ("seven_day", "7d"),
        ("seven_day_sonnet", "7d sonnet"),
        ("seven_day_opus", "7d opus"),
        ("seven_day_oauth_apps", "7d oauth"),
    ];

    let mut windows: Vec<ParsedWindow> = Vec::new();
    for (key, label) in windows_spec {
        let Some(win_obj) = obj.get(key).and_then(Value::as_object) else {
            continue;
        };
        let remaining_pct = if let Some(rem) = win_obj
            .get("remaining_percent")
            .or_else(|| win_obj.get("remainingPercent"))
            .and_then(Value::as_f64)
        {
            rem.clamp(0.0, 100.0)
        } else if let Some(used) = win_obj
            .get("used_percent")
            .or_else(|| win_obj.get("usedPercent"))
            .and_then(Value::as_f64)
        {
            (100.0 - used).clamp(0.0, 100.0)
        } else if let Some(util) = win_obj.get("utilization").and_then(Value::as_f64) {
            if !util.is_finite() {
                continue;
            }
            (100.0 - util).clamp(0.0, 100.0)
        } else {
            continue;
        };
        let reset_at = parse_reset_timestamp(
            win_obj
                .get("resets_at")
                .or_else(|| win_obj.get("resetsAt"))
                .or_else(|| win_obj.get("reset_at"))
                .or_else(|| win_obj.get("resetAt")),
        );
        windows.push(ParsedWindow {
            label: label.to_owned(),
            remaining_pct,
            reset_at,
        });
    }

    if windows.is_empty() {
        return None;
    }

    let mut min_idx = 0usize;
    for (idx, w) in windows.iter().enumerate().skip(1) {
        if w.remaining_pct < windows[min_idx].remaining_pct {
            min_idx = idx;
        }
    }
    let remaining_pct = (windows[min_idx].remaining_pct * 10.0).round() / 10.0;
    let reset_at = windows[min_idx]
        .reset_at
        .clone()
        .or_else(|| windows.iter().find_map(|w| w.reset_at.clone()));

    let hint_parts: Vec<String> = windows
        .iter()
        .map(|w| {
            let pct = (w.remaining_pct * 10.0).round() / 10.0;
            if (pct - pct.trunc()).abs() < 0.05 {
                format!("{}: {:.0}% left", w.label, pct)
            } else {
                format!("{}: {:.1}% left", w.label, pct)
            }
        })
        .collect();

    Some(ParsedRateLimit {
        remaining_pct,
        reset_at,
        health: if remaining_pct <= 0.0 {
            SlotHealth::Exhausted
        } else {
            SlotHealth::Ready
        },
        quota_hint: Some(hint_parts.join(" · ")),
    })
}

/// Probe Anthropic's OAuth usage endpoint for a Claude OAuth access token.
///
/// Honors `CHOBITS_ANTHROPIC_USAGE_URL` (set to `"disabled"`/`"off"` to skip, or to a custom URL
/// for tests). When the env var is unset, only probes tokens starting with `"sk-ant-oat"` so
/// unit tests with fake stub tokens never make outbound network calls. Non-2xx or network errors
/// degrade gracefully to `None` so already-verified logins are never falsely marked expired.
pub fn probe_anthropic_oauth_usage(access_token: &str, slot_id: &str) -> Option<SlotBalanceReport> {
    probe_anthropic_oauth_usage_at(access_token, slot_id, None)
}

/// Same as [`probe_anthropic_oauth_usage`], allowing callers/tests to pass an explicit URL
/// override (or `"disabled"`/`"off"`) without mutating process-wide environment variables.
pub fn probe_anthropic_oauth_usage_at(
    access_token: &str,
    slot_id: &str,
    url_override: Option<&str>,
) -> Option<SlotBalanceReport> {
    let trimmed = access_token.trim();
    if trimmed.is_empty() {
        return None;
    }
    let resolved_override = url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("CHOBITS_ANTHROPIC_USAGE_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let url = match resolved_override.as_deref() {
        Some(raw) if raw.eq_ignore_ascii_case("disabled") || raw.eq_ignore_ascii_case("off") => {
            return None;
        }
        Some(custom) => custom.to_owned(),
        None => {
            if !trimmed.starts_with("sk-ant-oat") {
                return None;
            }
            "https://api.anthropic.com/api/oauth/usage".to_owned()
        }
    };

    let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5));
    if url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") {
        builder = builder.no_proxy();
    }
    let client = builder.build().ok()?;
    let resp = client
        .get(&url)
        .header("Authorization", format!("Bearer {trimmed}"))
        .header("anthropic-beta", "oauth-2025-04-20")
        .header("User-Agent", "claude-code/2.1")
        .send()
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().ok()?;
    let val: Value = serde_json::from_str(&body).ok()?;
    let parsed = parse_anthropic_oauth_usage_json(&val)?;
    Some(SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: parsed.remaining_pct,
        reset_at: parsed.reset_at,
        health: parsed.health,
        quota_hint: parsed.quota_hint,
        measured: true,
    })
}

/// Parse an Anthropic `GET /v1/models` JSON response into [`HarnessModelSpec`] items.
pub fn parse_anthropic_models_json(val: &Value) -> Vec<HarnessModelSpec> {
    let Some(items) = val.get("data").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for item in items {
        let Some(id) = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_ascii_lowercase()) {
            continue;
        }
        let display_name = item
            .get("display_name")
            .or_else(|| item.get("displayName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let mut reasoning_efforts = Vec::new();
        if let Some(arr) = item
            .get("supported_effort_levels")
            .or_else(|| item.get("effort_levels"))
            .or_else(|| {
                item.get("capabilities")
                    .and_then(|c| c.get("effort_levels").or_else(|| c.get("effort")))
            })
            .and_then(Value::as_array)
        {
            for eff in arr {
                if let Some(s) = eff.as_str().map(|v| v.trim().to_ascii_lowercase())
                    && !s.is_empty()
                    && !reasoning_efforts.contains(&s)
                {
                    reasoning_efforts.push(s);
                }
            }
        }
        let default_reasoning_effort = item
            .get("default_effort")
            .or_else(|| {
                item.get("capabilities")
                    .and_then(|c| c.get("default_effort"))
            })
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && reasoning_efforts.iter().any(|e| e == s));
        out.push(HarnessModelSpec {
            id: id.to_owned(),
            display_name,
            is_default: false,
            reasoning_efforts,
            default_reasoning_effort,
        });
    }
    out
}

/// Probe Anthropic's `GET /v1/models` endpoint using either an OAuth `access_token` or an API key.
/// Honors `url_override` / `CHOBITS_CLAUDE_MODELS_URL` (`"disabled"`/`"off"` skips the request).
pub fn probe_anthropic_models_at(
    oauth_token: Option<&str>,
    api_key: Option<&str>,
    url_override: Option<&str>,
) -> Vec<HarnessModelSpec> {
    let oauth = oauth_token.map(str::trim).filter(|s| !s.is_empty());
    let key = api_key.map(str::trim).filter(|s| !s.is_empty());
    if oauth.is_none() && key.is_none() {
        return Vec::new();
    }
    let resolved_override = url_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            std::env::var("CHOBITS_CLAUDE_MODELS_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let url = match resolved_override.as_deref() {
        Some(raw) if raw.eq_ignore_ascii_case("disabled") || raw.eq_ignore_ascii_case("off") => {
            return Vec::new();
        }
        Some(custom) => custom.to_owned(),
        None => {
            if let Some(tok) = oauth
                && !tok.starts_with("sk-ant-oat")
                && key.is_none()
            {
                return Vec::new();
            }
            "https://api.anthropic.com/v1/models".to_owned()
        }
    };

    let mut builder = reqwest::blocking::Client::builder().timeout(Duration::from_secs(10));
    if url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") {
        builder = builder.no_proxy();
    }
    let Ok(client) = builder.build() else {
        return Vec::new();
    };
    let mut req = client
        .get(&url)
        .header("anthropic-version", "2023-06-01")
        .header("User-Agent", "claude-code/2.1");
    if let Some(tok) = oauth
        && (resolved_override.is_some() || tok.starts_with("sk-ant-oat"))
    {
        req = req
            .header("Authorization", format!("Bearer {tok}"))
            .header("anthropic-beta", "oauth-2025-04-20");
    } else if let Some(k) = key {
        req = req.header("x-api-key", k);
    } else {
        return Vec::new();
    }
    let Ok(resp) = req.send() else {
        return Vec::new();
    };
    if !resp.status().is_success() {
        return Vec::new();
    }
    let Ok(body) = resp.text() else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&body) else {
        return Vec::new();
    };
    parse_anthropic_models_json(&val)
}

const RATE_LIMIT_MARKERS: &[&str] = &[
    "429",
    "usage_limit_reached",
    "rate_limit_exceeded",
    "usage limit",
    "quota exceeded",
    "quota reached",
    "too many requests",
    "rate limit",
    "resource_exhausted",
    "resource exhausted",
    "exhausted your capacity",
];

const AUTH_EXPIRED_MARKERS: &[&str] = &[
    "401",
    "unauthorized",
    "token expired",
    "token_expired",
    "not logged in",
    "not signed in",
    "invalid_api_key",
    "authentication required",
    "please sign in",
    "login required",
    "re-authenticate",
    "refresh_token_reused",
    "invalid authentication",
];

/// Return `true` when an error/stderr string indicates an upstream rate-limit or quota exhaustion.
pub fn is_rate_limit_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    RATE_LIMIT_MARKERS.iter().any(|m| lower.contains(m))
}

/// Return `true` when an error/stderr string indicates expired or invalid authentication credentials.
pub fn is_auth_expired_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    AUTH_EXPIRED_MARKERS.iter().any(|m| lower.contains(m))
}

static ISO_TS_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})")
        .expect("valid ISO timestamp regex")
});

static RETRY_DURATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:retry[- ]?after|try again in|resets? in|wait)\s*:?\s*(\d+)\s*(s|sec|secs|second|seconds|m|min|mins|minute|minutes|h|hr|hrs|hour|hours)\b")
        .expect("valid retry duration regex")
});

/// Best-effort extraction of a `reset_at` ISO-8601 timestamp from an error message.
pub fn extract_retry_reset_at(msg: &str) -> Option<String> {
    if let Some(m) = ISO_TS_RE.find(msg)
        && let Ok(dt) = DateTime::parse_from_rfc3339(m.as_str())
    {
        return Some(
            dt.with_timezone(&Utc)
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        );
    }
    if let Some(caps) = RETRY_DURATION_RE.captures(msg)
        && let Ok(val) = caps[1].parse::<i64>()
        && val > 0
    {
        let unit = caps[2].to_ascii_lowercase();
        let secs = match unit.as_str() {
            "h" | "hr" | "hrs" | "hour" | "hours" => val.saturating_mul(3600),
            "m" | "min" | "mins" | "minute" | "minutes" => val.saturating_mul(60),
            _ => val,
        };
        let dt = Utc::now() + ChronoDuration::seconds(secs);
        return Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }
    None
}

const TIMEOUT_OR_UNAVAILABLE_MARKERS: &[&str] = &[
    "timed out",
    "timeout",
    "failed to spawn",
    "binary not found",
    "connection refused",
    "connection reset",
    "temporarily unavailable",
    "context deadline exceeded",
];

pub fn is_timeout_or_unavailable_error(msg: &str) -> bool {
    let low = msg.to_ascii_lowercase();
    TIMEOUT_OR_UNAVAILABLE_MARKERS
        .iter()
        .any(|m| low.contains(m))
}

pub fn build_loading_balance_report(slot_id: &str, detail: &str) -> SlotBalanceReport {
    let trimmed = detail.trim();
    SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: 0.0,
        reset_at: None,
        health: SlotHealth::Loading,
        quota_hint: (!trimmed.is_empty()).then(|| truncate_valid_utf8(trimmed, 240)),
        measured: false,
    }
}

pub fn build_unavailable_balance_report(slot_id: &str, err_msg: &str) -> SlotBalanceReport {
    let trimmed = err_msg.trim();
    SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: 0.0,
        reset_at: None,
        health: SlotHealth::Unavailable,
        quota_hint: (!trimmed.is_empty()).then(|| truncate_valid_utf8(trimmed, 240)),
        measured: false,
    }
}

pub fn build_exhausted_balance_report(slot_id: &str, err_msg: &str) -> SlotBalanceReport {
    let trimmed = err_msg.trim();
    SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: 0.0,
        reset_at: extract_retry_reset_at(trimmed),
        health: SlotHealth::Exhausted,
        quota_hint: (!trimmed.is_empty()).then(|| truncate_valid_utf8(trimmed, 160)),
        measured: true,
    }
}

pub fn build_auth_expired_balance_report(slot_id: &str, err_msg: &str) -> SlotBalanceReport {
    let trimmed = err_msg.trim();
    SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: 0.0,
        reset_at: None,
        health: SlotHealth::AuthExpired,
        quota_hint: (!trimmed.is_empty()).then(|| truncate_valid_utf8(trimmed, 160)),
        measured: true,
    }
}

pub fn build_logged_out_balance_report(slot_id: &str, detail: &str) -> SlotBalanceReport {
    let trimmed = detail.trim();
    SlotBalanceReport {
        slot_id: slot_id.to_owned(),
        remaining_pct: 0.0,
        reset_at: None,
        health: SlotHealth::LoggedOut,
        quota_hint: (!trimmed.is_empty()).then(|| truncate_valid_utf8(trimmed, 160)),
        measured: true,
    }
}

// ---------------------------------------------------------------------------
// Terminal Key Mapping & Loopback OAuth Callback Helper
// ---------------------------------------------------------------------------

/// Parse a contract Section 2.2 key name (case-insensitive) into a [`TerminalKey`].
pub fn parse_terminal_key(raw: &str) -> Option<TerminalKey> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "enter" => Some(TerminalKey::Enter),
        "tab" => Some(TerminalKey::Tab),
        "back_tab" => Some(TerminalKey::BackTab),
        "backspace" => Some(TerminalKey::Backspace),
        "escape" => Some(TerminalKey::Escape),
        "up" => Some(TerminalKey::Up),
        "down" => Some(TerminalKey::Down),
        "left" => Some(TerminalKey::Left),
        "right" => Some(TerminalKey::Right),
        "home" => Some(TerminalKey::Home),
        "end" => Some(TerminalKey::End),
        "page_up" => Some(TerminalKey::PageUp),
        "page_down" => Some(TerminalKey::PageDown),
        "delete" => Some(TerminalKey::Delete),
        "ctrl_c" => Some(TerminalKey::CtrlC),
        "ctrl_d" => Some(TerminalKey::CtrlD),
        _ => None,
    }
}

/// Strictly check whether `raw` is a local loopback OAuth callback URL (`http://localhost:<port>/...`
/// or `http://127.0.0.1:<port>/...` containing `/auth/callback` or `code=`).
pub fn is_local_oauth_callback_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_ascii_control()) {
        return false;
    }
    let Some(rest) = trimmed
        .strip_prefix("http://localhost:")
        .or_else(|| trimmed.strip_prefix("http://127.0.0.1:"))
    else {
        return false;
    };
    let Some((port_str, path_and_query)) = rest.split_once('/') else {
        return false;
    };
    if port_str.is_empty() || port_str.contains('@') || port_str.parse::<u16>().is_err() {
        return false;
    }
    let full_path = format!("/{path_and_query}");
    full_path.contains("/auth/callback") || full_path.contains("code=")
}

/// Attempt to deliver a pasted localhost OAuth callback URL directly to a local loopback
/// listener running inside the worker. Returns `true` if a local server responded.
pub fn try_deliver_local_oauth_callback(url: &str) -> bool {
    if !is_local_oauth_callback_url(url) {
        return false;
    }
    let Ok(client) = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(2))
        .no_proxy()
        .build()
    else {
        return false;
    };
    client.get(url.trim()).send().is_ok()
}

static AUTH_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"https?://[^\s"'<>()\[\]]+"#).expect("valid auth URL regex")
});

static DEVICE_CODE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b([A-Z0-9]{4,5}-[A-Z0-9]{4,5})\b").expect("valid device code regex")
});

/// Validate a single-use OAuth authorization code or localhost OAuth callback URL submitted by a user.
/// Rejects newlines, control bytes, ANSI escapes, spaces, shell metacharacters, and non-localhost HTTP URLs.
pub fn validate_oauth_login_submission(raw: &str) -> Result<String, WorkerError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(WorkerError::Config(
            "Authorization code or callback URL must not be empty".to_owned(),
        ));
    }
    if trimmed.len() > 2048 {
        return Err(WorkerError::Config(
            "Authorization code or callback URL exceeds 2048 bytes".to_owned(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_ascii_control())
    {
        return Err(WorkerError::Config(
            "Authorization code must be a single token without spaces or control characters"
                .to_owned(),
        ));
    }
    if trimmed.contains("://") {
        if is_local_oauth_callback_url(trimmed) {
            return Ok(trimmed.to_owned());
        }
        return Err(WorkerError::Config(
            "Only localhost/127.0.0.1 OAuth callback URLs or authorization codes are accepted"
                .to_owned(),
        ));
    }
    if trimmed.len() < 4
        || !trimmed.bytes().all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(
                    b,
                    b'.' | b'_' | b'~' | b'+' | b'/' | b'=' | b'-' | b':' | b'@' | b'%' | b'#'
                )
        })
    {
        return Err(WorkerError::Config(
            "Authorization code contains invalid characters".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Extract ONLY sanitized structured OAuth challenge fields from the worker's internal virtual terminal.
/// Raw terminal output is never exposed outside the worker process.
pub fn extract_sanitized_login_challenge(
    visible_text: &str,
    exited: Option<i32>,
) -> LoginSnapshotPayload {
    let mut https_urls: Vec<String> = Vec::new();
    let mut fallback_urls: Vec<String> = Vec::new();

    for m in AUTH_URL_RE.find_iter(visible_text) {
        let cleaned = m
            .as_str()
            .trim_end_matches(['.', ',', ';', ':', '!', '?'])
            .to_owned();
        if cleaned.is_empty()
            || cleaned
                .chars()
                .any(|c| c.is_whitespace() || c.is_ascii_control())
        {
            continue;
        }
        if is_local_oauth_callback_url(&cleaned)
            || cleaned.starts_with("http://localhost:") && cleaned.contains("/auth/callback")
            || cleaned.starts_with("http://127.0.0.1:") && cleaned.contains("/auth/callback")
        {
            continue;
        }
        if cleaned.starts_with("https://") {
            if !https_urls.contains(&cleaned) {
                https_urls.push(cleaned);
            }
        } else if (cleaned.starts_with("http://localhost:")
            || cleaned.starts_with("http://127.0.0.1:"))
            && !fallback_urls.contains(&cleaned)
        {
            fallback_urls.push(cleaned);
        }
    }

    let auth_url = https_urls
        .into_iter()
        .next()
        .or_else(|| fallback_urls.into_iter().next());

    let stripped_urls = AUTH_URL_RE.replace_all(visible_text, " ");
    let mut device_code: Option<String> = None;
    for caps in DEVICE_CODE_RE.captures_iter(&stripped_urls) {
        let candidate = &caps[1];
        // Exclude all-numeric YYYY-MMDD date strings like 2026-1224
        if candidate.bytes().all(|b| b.is_ascii_digit() || b == b'-') {
            continue;
        }
        device_code = Some(candidate.to_owned());
        break;
    }

    let lower = visible_text.to_ascii_lowercase();
    let mentions_code_prompt = lower.contains("authorization code")
        || lower.contains("paste")
        || lower.contains("callback")
        || lower.contains("enter code");

    let (phase, awaiting_code) = if exited.is_some() {
        ("verifying".to_owned(), false)
    } else if device_code.is_some() {
        ("device_code".to_owned(), false)
    } else if auth_url.is_some() || mentions_code_prompt {
        ("oauth_code".to_owned(), true)
    } else {
        ("initializing".to_owned(), false)
    };

    LoginSnapshotPayload {
        phase,
        auth_url,
        device_code,
        awaiting_code,
        exited,
    }
}

// ---------------------------------------------------------------------------
// Inspected Slot Auth & Account Control Manager
// ---------------------------------------------------------------------------

/// Worker-side copy of the identity committed at login. Keep it outside
/// the CLI home and bind it to the requested slot, including after a restart.
pub fn slot_identity_matches(home: &Path, slot_id: &str, fingerprint: &str) -> bool {
    home.parent()
        .and_then(|dir| fs::read_to_string(dir.join("identity")).ok())
        .is_some_and(|saved| saved == sha256_hex(&format!("{slot_id}:{fingerprint}")))
}

/// Install a complete, verified directory. Re-login must not merge a new
/// provider login with the previous runtime, keyring, or cached settings.
fn install_verified_slot(staging: &Path, target: &Path, re_login: bool) -> std::io::Result<()> {
    let parent = target.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let mut previous = None;
    if target.try_exists()? {
        if !re_login || !fs::symlink_metadata(target)?.is_dir() {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let old = parent.join(format!(".previous-{}", Uuid::new_v4().simple()));
        fs::rename(target, &old)?;
        previous = Some(old);
    }
    if let Err(err) = fs::rename(staging, target) {
        if let Some(old) = previous {
            fs::rename(old, target)?;
        }
        return Err(err);
    }
    if let Some(old) = previous {
        let sessions = old.join("home/sessions");
        let dest = target.join("home/sessions");
        // Never carry the previous account's history to a new identity.
        let same_identity = fs::read(old.join("identity")).is_ok_and(|old_binding| {
            fs::read(target.join("identity")).is_ok_and(|binding| binding == old_binding)
        });
        if same_identity && sessions.is_dir() && !dest.exists() {
            fs::rename(sessions, dest)?;
        }
        fs::remove_dir_all(old)?;
    }
    Ok(())
}

/// Result of `HarnessAdapter::verify_and_inspect_slot`.
#[derive(Debug, Clone)]
pub struct InspectedSlotAuth {
    pub account_fingerprint: String,
    pub suggested_label: Option<String>,
    pub balance: SlotBalanceReport,
}

#[derive(Debug, Clone)]
pub struct AccountControlOptions {
    pub poll_wait_ms: u64,
    pub unsupported_backoff: Duration,
    pub login_timeout: Duration,
    pub snapshot_debounce: Duration,
    pub cooldown_check_interval: Duration,
}

impl Default for AccountControlOptions {
    fn default() -> Self {
        Self {
            poll_wait_ms: DEFAULT_ACCOUNT_POLL_WAIT_MS,
            unsupported_backoff: DEFAULT_UNSUPPORTED_BACKOFF,
            login_timeout: DEFAULT_LOGIN_TIMEOUT,
            snapshot_debounce: DEFAULT_SNAPSHOT_DEBOUNCE,
            cooldown_check_interval: resolve_cooldown_check_interval(),
        }
    }
}

struct ActiveLoginSession {
    pty: Option<Arc<PtySession>>,
    cancelled: Arc<AtomicBool>,
    code_submitted: Arc<AtomicBool>,
    confirm_submitted: Arc<AtomicBool>,
    monitor_thread: Option<JoinHandle<()>>,
}

/// Coordinates headless OAuth / API-key worker account login sessions, slot logouts, and slot balance probes.
pub struct AccountControlManager<A, C>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    config: WorkerConfig,
    client: Arc<C>,
    adapter: Arc<A>,
    opts: AccountControlOptions,
    active_logins: Arc<Mutex<HashMap<String, ActiveLoginSession>>>,
    // A probe begun before logout or re-login must not publish stale quota.
    account_change: Mutex<u64>,
    last_reported_models: Mutex<Option<Vec<HarnessModelSpec>>>,
    has_unhealthy_slot: AtomicBool,
    probe_in_flight: AtomicBool,
    model_sync_in_flight: AtomicBool,
    stop_flag: Arc<AtomicBool>,
}

fn snapshot_to_payload(snap: &ScreenSnapshot) -> LoginSnapshotPayload {
    extract_sanitized_login_challenge(&snap.visible_text, snap.exited)
}

impl<A, C> AccountControlManager<A, C>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    pub fn new(
        config: WorkerConfig,
        client: Arc<C>,
        adapter: Arc<A>,
        stop_flag: Arc<AtomicBool>,
        opts: AccountControlOptions,
    ) -> Arc<Self> {
        Arc::new(Self {
            config,
            client,
            adapter,
            opts,
            active_logins: Arc::new(Mutex::new(HashMap::new())),
            account_change: Mutex::new(0),
            last_reported_models: Mutex::new(None),
            has_unhealthy_slot: AtomicBool::new(false),
            probe_in_flight: AtomicBool::new(false),
            model_sync_in_flight: AtomicBool::new(false),
            stop_flag,
        })
    }

    pub fn has_unhealthy_slot(&self) -> bool {
        self.has_unhealthy_slot.load(Ordering::Acquire)
    }

    pub fn active_login_count(&self) -> usize {
        lock_unpoisoned(&self.active_logins).len()
    }

    /// Dispatch a single `WorkerAccountCommand` received from `/fed/v1/worker/accounts/poll`.
    pub fn handle_command(self: &Arc<Self>, cmd: WorkerAccountCommand) {
        match cmd {
            WorkerAccountCommand::StartLogin {
                login_id,
                target_slot_id,
                is_relogin,
                auth_method,
                api_key,
                provider,
            } => self.handle_start_login(
                login_id,
                target_slot_id,
                is_relogin,
                auth_method,
                api_key,
                provider,
            ),
            WorkerAccountCommand::SubmitLoginCode {
                login_id,
                code,
                confirm,
            } => self.handle_submit_login_code(&login_id, code.as_deref(), confirm),
            WorkerAccountCommand::CancelLogin { login_id } => self.handle_cancel_login(&login_id),
            WorkerAccountCommand::LogoutSlot { slot_id } => self.handle_logout_slot(&slot_id),
            WorkerAccountCommand::ProbeSlot { slot_id } => self.handle_probe_slot(&slot_id),
        }
    }

    fn post_login_failed(&self, login_id: &str, target_slot_id: &str, error: String) {
        let _ = self.client.post_login_complete(
            login_id,
            &LoginCompletePayload {
                outcome: "failed".to_owned(),
                target_slot_id: target_slot_id.to_owned(),
                account_fingerprint: None,
                suggested_label: None,
                balance: None,
                error: Some(error),
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_start_login(
        self: &Arc<Self>,
        login_id: String,
        target_slot_id: String,
        is_relogin: bool,
        auth_method: String,
        api_key: Option<String>,
        provider: Option<String>,
    ) {
        let valid_login_id = match validate_slot_id(&login_id) {
            Ok(id) => id.to_owned(),
            Err(err) => {
                self.post_login_failed(&login_id, &target_slot_id, err.to_string());
                return;
            }
        };
        let valid_slot_id = match validate_slot_id(&target_slot_id) {
            Ok(id) => id.to_owned(),
            Err(err) => {
                self.post_login_failed(&valid_login_id, &target_slot_id, err.to_string());
                return;
            }
        };
        let harness_seg = match validate_harness_segment(&self.config.harness_name) {
            Ok(h) => h.to_owned(),
            Err(err) => {
                self.post_login_failed(&valid_login_id, &valid_slot_id, err.to_string());
                return;
            }
        };
        let norm_method = auth_method.trim().to_ascii_lowercase();
        if !matches!(norm_method.as_str(), "" | "oauth" | "api_key") {
            self.post_login_failed(
                &valid_login_id,
                &valid_slot_id,
                format!("Unsupported login auth_method: {auth_method}"),
            );
            return;
        }

        {
            let logins = lock_unpoisoned(&self.active_logins);
            if logins.contains_key(&valid_login_id) {
                return;
            }
            if logins.len() >= MAX_CONCURRENT_LOGINS {
                drop(logins);
                self.post_login_failed(
                    &valid_login_id,
                    &valid_slot_id,
                    format!(
                        "Too many concurrent login sessions (limit {MAX_CONCURRENT_LOGINS})"
                    ),
                );
                return;
            }
        }

        let accounts_root = resolve_accounts_root(&self.config);
        let staging_dir = accounts_root
            .join(&harness_seg)
            .join(format!(".staging-{valid_login_id}"));
        let staging_home = staging_dir.join("home");
        if let Err(err) = ensure_slot_home_dir(&staging_home) {
            self.post_login_failed(&valid_login_id, &valid_slot_id, err.to_string());
            return;
        }

        // Non-interactive API-key flow: NEVER spawns a PTY.
        if norm_method == "api_key" {
            let Some(raw_key) = api_key.filter(|k| !k.trim().is_empty()) else {
                let _ = fs::remove_dir_all(&staging_dir);
                self.post_login_failed(
                    &valid_login_id,
                    &valid_slot_id,
                    "API key is required for api_key authentication".to_owned(),
                );
                return;
            };
            let cancelled = Arc::new(AtomicBool::new(false));
            let mgr = Arc::clone(self);
            let cancelled_bg = Arc::clone(&cancelled);
            let login_id_bg = valid_login_id.clone();
            let slot_id_bg = valid_slot_id.clone();

            let monitor_thread = thread::Builder::new()
                .name(format!(
                    "chobits-keyauth-{}",
                    valid_login_id.chars().take(8).collect::<String>()
                ))
                .spawn(move || {
                    mgr.run_api_key_login(
                        login_id_bg,
                        slot_id_bg,
                        is_relogin,
                        staging_dir,
                        staging_home,
                        raw_key,
                        provider,
                        cancelled_bg,
                    );
                })
                .ok();

            lock_unpoisoned(&self.active_logins).insert(
                valid_login_id,
                ActiveLoginSession {
                    pty: None,
                    cancelled,
                    code_submitted: Arc::new(AtomicBool::new(true)),
                    confirm_submitted: Arc::new(AtomicBool::new(true)),
                    monitor_thread,
                },
            );
            return;
        }

        let (raw_cmd, extra_env) = match self.adapter.build_login_command(&staging_home) {
            Ok(pair) => pair,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                self.post_login_failed(&valid_login_id, &valid_slot_id, err.to_string());
                return;
            }
        };
        if raw_cmd.is_empty() {
            let _ = fs::remove_dir_all(&staging_dir);
            self.post_login_failed(
                &valid_login_id,
                &valid_slot_id,
                "Login command is empty".to_owned(),
            );
            return;
        }

        let launch_cmd = match self.config.harness_utility_command(&raw_cmd, Some(&staging_home)) {
            Ok(cmd) => cmd,
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                self.post_login_failed(&valid_login_id, &valid_slot_id, err.to_string());
                return;
            }
        };

        let mut login_env = crate::sandbox::scrub_child_environment(None);
        login_env.extend(extra_env);
        crate::sandbox::apply_slot_environment(&mut login_env, &staging_home, &harness_seg);
        let pty_cfg = PtyConfig {
            cols: INTERNAL_LOGIN_PTY_COLS,
            rows: INTERNAL_LOGIN_PTY_ROWS,
            scrollback: 500,
            working_dir: Some(staging_home.clone()),
            env: login_env,
            scrub_env: true,
            replace_env: true,
            term: "xterm-256color".to_owned(),
        };

        let pty = match PtySession::spawn(&launch_cmd[0], &launch_cmd[1..], pty_cfg) {
            Ok(session) => Arc::new(session),
            Err(err) => {
                let _ = fs::remove_dir_all(&staging_dir);
                self.post_login_failed(
                    &valid_login_id,
                    &valid_slot_id,
                    format!("Failed to spawn login driver: {err}"),
                );
                return;
            }
        };

        let cancelled = Arc::new(AtomicBool::new(false));
        let code_submitted = Arc::new(AtomicBool::new(false));
        let mgr = Arc::clone(self);
        let pty_bg = Arc::clone(&pty);
        let cancelled_bg = Arc::clone(&cancelled);
        let code_submitted_bg = Arc::clone(&code_submitted);
        let login_id_bg = valid_login_id.clone();
        let slot_id_bg = valid_slot_id.clone();

        let monitor_thread = thread::Builder::new()
            .name(format!(
                "chobits-login-{}",
                valid_login_id.chars().take(8).collect::<String>()
            ))
            .spawn(move || {
                mgr.run_login_monitor(
                    login_id_bg,
                    slot_id_bg,
                    is_relogin,
                    staging_dir,
                    staging_home,
                    pty_bg,
                    cancelled_bg,
                    code_submitted_bg,
                );
            })
            .ok();

        lock_unpoisoned(&self.active_logins).insert(
            valid_login_id,
            ActiveLoginSession {
                pty: Some(pty),
                cancelled,
                code_submitted,
                confirm_submitted: Arc::new(AtomicBool::new(false)),
                monitor_thread,
            },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_api_key_login(
        &self,
        login_id: String,
        target_slot_id: String,
        is_relogin: bool,
        staging_dir: PathBuf,
        staging_home: PathBuf,
        api_key: String,
        provider: Option<String>,
        cancelled: Arc<AtomicBool>,
    ) {
        let _ = self.client.post_login_snapshot(
            &login_id,
            &LoginSnapshotPayload {
                phase: "verifying".to_owned(),
                auth_url: None,
                device_code: None,
                awaiting_code: false,
                exited: None,
            },
        );

        let auth_res = self.adapter.authenticate_with_api_key(
            &staging_home,
            &api_key,
            provider.as_deref(),
        );
        drop(api_key);

        {
            let mut map = lock_unpoisoned(&self.active_logins);
            map.remove(&login_id);
        }

        if cancelled.load(Ordering::Acquire) || self.stop_flag.load(Ordering::Acquire) {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = self.client.post_login_complete(
                &login_id,
                &LoginCompletePayload {
                    outcome: "cancelled".to_owned(),
                    target_slot_id,
                    account_fingerprint: None,
                    suggested_label: None,
                    balance: None,
                    error: Some("Login cancelled".to_owned()),
                },
            );
            return;
        }

        if let Err(err) = auth_res {
            let _ = fs::remove_dir_all(&staging_dir);
            self.post_login_failed(&login_id, &target_slot_id, err.to_string());
            return;
        }

        self.finalize_verified_slot(
            &login_id,
            &target_slot_id,
            is_relogin,
            &staging_dir,
            &staging_home,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn run_login_monitor(
        &self,
        login_id: String,
        target_slot_id: String,
        is_relogin: bool,
        staging_dir: PathBuf,
        staging_home: PathBuf,
        pty: Arc<PtySession>,
        cancelled: Arc<AtomicBool>,
        code_submitted: Arc<AtomicBool>,
    ) {
        let deadline = Instant::now() + self.opts.login_timeout;
        let mut last_sent_gen: Option<u64> = None;
        let mut last_sent_payload: Option<LoginSnapshotPayload> = None;
        let mut timed_out = false;
        let mut exit_code: Option<i32> = None;
        let mut adapter_error: Option<String> = None;

        loop {
            if self.stop_flag.load(Ordering::Acquire) {
                cancelled.store(true, Ordering::Release);
                pty.terminate(Duration::from_millis(300));
                break;
            }
            if cancelled.load(Ordering::Acquire) {
                pty.terminate(Duration::from_millis(300));
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                pty.terminate(Duration::from_millis(300));
                break;
            }

            let cur_gen = pty.screen_generation();
            let polled_exit = pty.try_wait().ok().flatten();
            if last_sent_gen != Some(cur_gen) {
                let snap = pty.snapshot();
                last_sent_gen = Some(cur_gen);
                if let Err(err_msg) = self.adapter.on_login_screen_snapshot(
                    &snap,
                    &pty,
                    code_submitted.load(Ordering::Acquire),
                ) {
                    adapter_error = Some(err_msg);
                    pty.terminate(Duration::from_millis(300));
                    break;
                }
                let payload = snapshot_to_payload(&snap);
                if last_sent_payload.as_ref() != Some(&payload) {
                    last_sent_payload = Some(payload.clone());
                    if let Ok(ack) = self.client.post_login_snapshot(&login_id, &payload)
                        && ack.cancel_requested
                    {
                        cancelled.store(true, Ordering::Release);
                        pty.terminate(Duration::from_millis(300));
                        break;
                    }
                    if !self.opts.snapshot_debounce.is_zero() {
                        thread::sleep(self.opts.snapshot_debounce);
                    }
                }
            }

            if let Some(code) = polled_exit {
                // Allow a brief window for final PTY output to flush into the virtual terminal.
                let (_, _, _) = pty.wait_screen_change(cur_gen, Duration::from_millis(120));
                exit_code = Some(code);
                break;
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            let wait_dur = remaining.min(Duration::from_millis(100));
            let (_, maybe_exit, reader_done) = pty.wait_screen_change(cur_gen, wait_dur);
            if let Some(code) = maybe_exit {
                exit_code = Some(code);
                break;
            }
            if reader_done {
                if let Ok(Some(code)) = pty.try_wait() {
                    exit_code = Some(code);
                    break;
                }
                if let Ok(code) = pty.wait_exit(Duration::from_millis(500)) {
                    exit_code = Some(code);
                    break;
                }
            }
        }

        // Send final screen snapshot with exit status.
        let mut final_snap = pty.snapshot();
        if final_snap.exited.is_none() {
            final_snap.exited = exit_code.or(Some(-1));
        }
        let _ = self
            .client
            .post_login_snapshot(&login_id, &snapshot_to_payload(&final_snap));

        // Remove from active logins map (monitor thread finishes right after).
        {
            let mut map = lock_unpoisoned(&self.active_logins);
            map.remove(&login_id);
        }

        if cancelled.load(Ordering::Acquire) {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = self.client.post_login_complete(
                &login_id,
                &LoginCompletePayload {
                    outcome: "cancelled".to_owned(),
                    target_slot_id,
                    account_fingerprint: None,
                    suggested_label: None,
                    balance: None,
                    error: Some("Login cancelled".to_owned()),
                },
            );
            return;
        }

        if let Some(err_msg) = adapter_error {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = self.client.post_login_complete(
                &login_id,
                &LoginCompletePayload {
                    outcome: "failed".to_owned(),
                    target_slot_id,
                    account_fingerprint: None,
                    suggested_label: None,
                    balance: None,
                    error: Some(err_msg),
                },
            );
            return;
        }

        if timed_out {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = self.client.post_login_complete(
                &login_id,
                &LoginCompletePayload {
                    outcome: "failed".to_owned(),
                    target_slot_id,
                    account_fingerprint: None,
                    suggested_label: None,
                    balance: None,
                    error: Some("Login session timed out after 5 minutes".to_owned()),
                },
            );
            return;
        }

        let code = exit_code.unwrap_or(-1);
        if code != 0 {
            let _ = fs::remove_dir_all(&staging_dir);
            let _ = self.client.post_login_complete(
                &login_id,
                &LoginCompletePayload {
                    outcome: "failed".to_owned(),
                    target_slot_id,
                    account_fingerprint: None,
                    suggested_label: None,
                    balance: None,
                    error: Some(format!("Login command exited with code {code}")),
                },
            );
            return;
        }

        self.finalize_verified_slot(
            &login_id,
            &target_slot_id,
            is_relogin,
            &staging_dir,
            &staging_home,
        );
    }

    fn finalize_verified_slot(
        &self,
        login_id: &str,
        target_slot_id: &str,
        is_relogin: bool,
        staging_dir: &Path,
        staging_home: &Path,
    ) {
        let _ = self.client.post_login_snapshot(
            login_id,
            &LoginSnapshotPayload {
                phase: "prefetching".to_owned(),
                auth_url: None,
                device_code: None,
                awaiting_code: false,
                exited: Some(0),
            },
        );
        let inspected = match self
            .adapter
            .verify_and_inspect_slot(staging_home, target_slot_id)
        {
            Ok(info) => info,
            Err(err) => {
                let _ = fs::remove_dir_all(staging_dir);
                let _ = self.client.post_login_complete(
                    login_id,
                    &LoginCompletePayload {
                        outcome: "failed".to_owned(),
                        target_slot_id: target_slot_id.to_owned(),
                        account_fingerprint: None,
                        suggested_label: None,
                        balance: None,
                        error: Some(err.to_string()),
                    },
                );
                return;
            }
        };

        let target_slot_dir =
            match resolve_slot_dir(&self.config, &self.config.harness_name, target_slot_id) {
                Ok(d) => d,
                Err(err) => {
                    let _ = fs::remove_dir_all(staging_dir);
                    self.post_login_failed(login_id, target_slot_id, err.to_string());
                    return;
                }
            };
        let target_home = target_slot_dir.join("home");

        let mut change = lock_unpoisoned(&self.account_change);
        let binding = sha256_hex(&format!("{target_slot_id}:{}", inspected.account_fingerprint));
        if let Err(err) = fs::write(staging_dir.join("identity"), binding) {
            let _ = fs::remove_dir_all(staging_dir);
            self.post_login_failed(login_id, target_slot_id, err.to_string());
            return;
        }

        // Commit the slot immediately in `loading` state so a slow or failing pre-fetch
        // never ejects the user's authenticated slot.
        let complete_payload = LoginCompletePayload {
            outcome: "completed".to_owned(),
            target_slot_id: target_slot_id.to_owned(),
            account_fingerprint: Some(inspected.account_fingerprint),
            suggested_label: inspected.suggested_label,
            balance: Some(build_loading_balance_report(
                target_slot_id,
                "Fetching models, efforts, and quota...",
            )),
            error: None,
        };
        // Never replace working credentials if the site rejected a duplicate,
        // cancelled the login, or acknowledged a different slot.
        let accepted = self.client.post_login_complete(login_id, &complete_payload)
            .is_ok_and(|ack| ack.ok && !ack.discard_slot_dir
                && ack.committed_slot_id.as_deref() == Some(target_slot_id));
        if !accepted {
            let _ = fs::remove_dir_all(staging_dir);
            return;
        }
        *change += 1;
        if is_relogin {
            self.adapter.on_slot_logged_out(target_slot_id);
        }
        if let Err(err) = install_verified_slot(staging_dir, &target_slot_dir, is_relogin) {
            let _ = fs::remove_dir_all(staging_dir);
            self.has_unhealthy_slot.store(true, Ordering::Release);
            let _ = self.client.report_slot_balances(&BatchBalanceReportRequest {
                harness: self.config.harness_name.clone(),
                reports: vec![build_unavailable_balance_report(
                    target_slot_id, &format!("Could not install verified account: {err}"),
                )],
            });
            return;
        }
        let generation = *change;
        drop(change);

        // Pre-fetch real models + efforts and quota for the promoted slot.
        let models_ok = self.sync_harness_models_force(Some(&target_home));
        let final_report = if !models_ok {
            self.has_unhealthy_slot.store(true, Ordering::Release);
            build_unavailable_balance_report(
                target_slot_id,
                "Pre-fetch failed: worker could not fetch model list; periodic check will retry",
            )
        } else if inspected.balance.measured {
            inspected.balance
        } else {
            match self
                .adapter
                .verify_and_inspect_slot(&target_home, target_slot_id)
            {
                Ok(info) => info.balance,
                Err(err) => {
                    let msg = err.to_string();
                    self.has_unhealthy_slot.store(true, Ordering::Release);
                    if is_auth_expired_error(&msg) {
                        build_auth_expired_balance_report(target_slot_id, &msg)
                    } else {
                        build_unavailable_balance_report(target_slot_id, &msg)
                    }
                }
            }
        };
        if matches!(
            final_report.health,
            SlotHealth::Loading | SlotHealth::Unavailable | SlotHealth::AuthExpired
        ) {
            self.has_unhealthy_slot.store(true, Ordering::Release);
        }
        let current = lock_unpoisoned(&self.account_change);
        if generation != *current {
            return;
        }
        let _ = self.client.report_slot_balances(&BatchBalanceReportRequest {
            harness: self.config.harness_name.clone(),
            reports: vec![final_report],
        });
    }

    fn handle_submit_login_code(&self, login_id: &str, code: Option<&str>, confirm: bool) {
        let entry = {
            let logins = lock_unpoisoned(&self.active_logins);
            logins.get(login_id).and_then(|s| {
                s.pty.as_ref().map(|p| {
                    (
                        Arc::clone(p),
                        Arc::clone(&s.code_submitted),
                        Arc::clone(&s.confirm_submitted),
                    )
                })
            })
        };
        let Some((pty, code_submitted, confirm_submitted)) = entry else {
            return;
        };

        if let Some(raw_code) = code.filter(|s| !s.trim().is_empty()) {
            let Ok(validated) = validate_oauth_login_submission(raw_code) else {
                return;
            };
            if code_submitted.swap(true, Ordering::AcqRel) {
                return;
            }
            if is_local_oauth_callback_url(&validated) && try_deliver_local_oauth_callback(&validated)
            {
                return;
            }
            let _ = pty.write_str(&validated);
            let _ = pty.send_key(TerminalKey::Enter);
        } else if confirm && !confirm_submitted.swap(true, Ordering::AcqRel) {
            let _ = pty.send_key(TerminalKey::Enter);
        }
    }

    fn handle_cancel_login(&self, login_id: &str) {
        let entry = {
            let logins = lock_unpoisoned(&self.active_logins);
            logins
                .get(login_id)
                .map(|s| (Arc::clone(&s.cancelled), s.pty.as_ref().map(Arc::clone)))
        };
        if let Some((cancelled, maybe_pty)) = entry {
            cancelled.store(true, Ordering::Release);
            if let Some(pty) = maybe_pty {
                pty.terminate(Duration::from_millis(300));
            }
        }
    }

    fn handle_logout_slot(&self, slot_id: &str) {
        let Ok(valid_slot) = validate_slot_id(slot_id) else {
            return;
        };
        let mut change = lock_unpoisoned(&self.account_change);
        *change += 1;
        self.adapter.on_slot_logged_out(valid_slot);
        let wiped = match resolve_slot_home(&self.config, &self.config.harness_name, valid_slot) {
            Ok(home) => self.adapter.wipe_slot_credentials(&home).is_ok(),
            Err(_) => false,
        };
        let _ = self.client.post_logout_ack(
            valid_slot,
            &LogoutSlotAckPayload {
                harness: self.config.harness_name.clone(),
                wiped,
            },
        );
    }

    fn handle_probe_slot(&self, slot_id: &str) {
        let generation = *lock_unpoisoned(&self.account_change);
        let Ok(valid_slot) = validate_slot_id(slot_id) else {
            return;
        };
        let report = match resolve_slot_home(&self.config, &self.config.harness_name, valid_slot) {
            Ok(home) if !slot_home_has_credentials(&home) => {
                build_auth_expired_balance_report(valid_slot, "Slot credentials missing. Sign in again.")
            }
            Ok(home) => match self.adapter.verify_and_inspect_slot(&home, valid_slot) {
                Ok(info) => {
                    let models_ok = self.sync_harness_models_force(Some(&home));
                    if !models_ok {
                        build_unavailable_balance_report(
                            valid_slot,
                            "Model catalog unavailable; retrying periodically",
                        )
                    } else {
                        info.balance
                    }
                }
                Err(err) => {
                    let msg = err.to_string();
                    if is_auth_expired_error(&msg) {
                        build_auth_expired_balance_report(valid_slot, &msg)
                    } else {
                        build_unavailable_balance_report(valid_slot, &msg)
                    }
                }
            },
            Err(err) => build_logged_out_balance_report(valid_slot, &err.to_string()),
        };
        if matches!(
            report.health,
            SlotHealth::Loading | SlotHealth::Unavailable | SlotHealth::AuthExpired
        ) {
            self.has_unhealthy_slot.store(true, Ordering::Release);
        }
        let current = lock_unpoisoned(&self.account_change);
        if generation != *current {
            return;
        }
        let _ = self.client.report_slot_balances(&BatchBalanceReportRequest {
            harness: self.config.harness_name.clone(),
            reports: vec![report],
        });
    }

    /// Probe all persisted `<accounts_root>/<harness>/<slot_id>/home` directories and report their balances.
    pub fn probe_all_slots(&self) {
        let generation = *lock_unpoisoned(&self.account_change);
        let Ok(harness_seg) = validate_harness_segment(&self.config.harness_name) else {
            return;
        };
        let harness_dir = resolve_accounts_root(&self.config).join(harness_seg);
        let Ok(entries) = fs::read_dir(&harness_dir) else {
            return;
        };
        let mut reports = Vec::new();
        let mut any_unhealthy = false;
        for entry in entries.flatten() {
            if self.stop_flag.load(Ordering::Acquire) {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if name.starts_with('.') {
                continue;
            }
            let Ok(valid_slot) = validate_slot_id(&name) else {
                continue;
            };
            let home = entry.path().join("home");
            if !slot_home_has_credentials(&home) {
                // Only an explicit logout changes server state to logged_out.
                any_unhealthy = true;
                reports.push(build_auth_expired_balance_report(
                    valid_slot,
                    "Slot credentials missing. Sign in again.",
                ));
                continue;
            }
            match self.adapter.verify_and_inspect_slot(&home, valid_slot) {
                Ok(info) => {
                    let models_ok = if !self.has_reported_models() {
                        self.sync_harness_models(Some(&home))
                    } else {
                        true
                    };
                    if !models_ok {
                        any_unhealthy = true;
                        reports.push(build_unavailable_balance_report(
                            valid_slot,
                            "Model catalog unavailable; retrying periodically",
                        ));
                    } else {
                        if matches!(
                            info.balance.health,
                            SlotHealth::Loading | SlotHealth::Unavailable | SlotHealth::AuthExpired
                        ) {
                            any_unhealthy = true;
                        }
                        reports.push(info.balance);
                    }
                }
                Err(err) => {
                    any_unhealthy = true;
                    let msg = err.to_string();
                    if is_auth_expired_error(&msg) {
                        reports.push(build_auth_expired_balance_report(valid_slot, &msg));
                    } else {
                        reports.push(build_unavailable_balance_report(valid_slot, &msg));
                    }
                }
            }
        }
        let current = lock_unpoisoned(&self.account_change);
        if generation != *current {
            return;
        }
        self.has_unhealthy_slot
            .store(any_unhealthy, Ordering::Release);
        if !reports.is_empty() {
            let _ = self.client.report_slot_balances(&BatchBalanceReportRequest {
                harness: self.config.harness_name.clone(),
                reports,
            });
        }
    }

    fn first_credentialed_slot_home(&self) -> Option<PathBuf> {
        let harness_seg = validate_harness_segment(&self.config.harness_name).ok()?;
        let harness_dir = resolve_accounts_root(&self.config).join(harness_seg);
        let entries = fs::read_dir(&harness_dir).ok()?;
        for entry in entries.flatten() {
            if !entry.file_type().ok().is_some_and(|ft| ft.is_dir()) {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(ToOwned::to_owned) else {
                continue;
            };
            if name.starts_with('.') || validate_slot_id(&name).is_err() {
                continue;
            }
            let home = entry.path().join("home");
            if slot_home_has_credentials(&home) {
                return Some(home);
            }
        }
        None
    }

    /// Re-report the already-discovered cached model list immediately (e.g. after a backend restart),
    /// or fall back to full discovery if no models have been discovered yet.
    pub fn push_cached_or_sync_harness_models(&self) -> bool {
        if self.stop_flag.load(Ordering::Acquire) {
            return false;
        }
        let cached = lock_unpoisoned(&self.last_reported_models).clone();
        if let Some(models) = cached
            && !models.is_empty()
        {
            let default_model = models
                .iter()
                .find(|m| m.is_default)
                .map(|m| m.id.clone());
            let req = HarnessModelsReportRequest {
                worker_id: self.config.worker_id.clone(),
                harness: self.config.harness_name.clone(),
                default_model,
                models,
            };
            if self.client.report_harness_models(&req).is_ok() {
                return true;
            }
            *lock_unpoisoned(&self.last_reported_models) = None;
            return false;
        }
        self.sync_harness_models_force(None)
    }

    /// Force rediscovery and re-report of models even when unchanged from the last cached report.
    /// Returns `true` if a non-empty model catalog is now reported to the server.
    pub fn sync_harness_models_force(&self, preferred_slot_home: Option<&Path>) -> bool {
        *lock_unpoisoned(&self.last_reported_models) = None;
        self.sync_harness_models(preferred_slot_home)
    }

    /// Return `true` if this manager has successfully pushed a non-empty model list to the server.
    pub fn has_reported_models(&self) -> bool {
        lock_unpoisoned(&self.last_reported_models).is_some()
    }

    /// Discover real model IDs and reasoning efforts from the harness and push them to the Site Server
    /// whenever non-empty and changed. Returns `true` if a non-empty catalog is reported.
    pub fn sync_harness_models(&self, preferred_slot_home: Option<&Path>) -> bool {
        if self.stop_flag.load(Ordering::Acquire) {
            return false;
        }
        let slot_home = preferred_slot_home
            .map(Path::to_path_buf)
            .or_else(|| self.first_credentialed_slot_home());
        let mut models = self.adapter.discover_models(slot_home.as_deref());
        if models.is_empty() && preferred_slot_home.is_none() && slot_home.is_some()
            && !self.stop_flag.load(Ordering::Acquire) {
            models = self.adapter.discover_models(None);
        }
        if models.is_empty() || self.stop_flag.load(Ordering::Acquire) {
            return false;
        }
        {
            let last = lock_unpoisoned(&self.last_reported_models);
            if last.as_ref() == Some(&models) {
                return true;
            }
        }
        let default_model = models
            .iter()
            .find(|m| m.is_default)
            .map(|m| m.id.clone());
        let req = HarnessModelsReportRequest {
            worker_id: self.config.worker_id.clone(),
            harness: self.config.harness_name.clone(),
            default_model,
            models: models.clone(),
        };
        if self.client.report_harness_models(&req).is_ok() {
            *lock_unpoisoned(&self.last_reported_models) = Some(models);
            true
        } else {
            false
        }
    }

    /// Terminate all active login PTYs and wait briefly for monitor threads to finish.
    pub fn shutdown_all(&self) {
        let sessions: Vec<ActiveLoginSession> = {
            let mut map = lock_unpoisoned(&self.active_logins);
            map.drain().map(|(_, v)| v).collect()
        };
        for s in &sessions {
            s.cancelled.store(true, Ordering::Release);
            if let Some(ref pty) = s.pty {
                pty.terminate(Duration::from_millis(200));
            }
        }
        for mut s in sessions {
            if let Some(h) = s.monitor_thread.take() {
                let _ = h.join();
            }
        }
    }
}

fn sleep_interruptible_flag(stop_flag: &AtomicBool, dur: Duration) {
    let deadline = Instant::now() + dur;
    while !stop_flag.load(Ordering::Acquire) {
        let now = Instant::now();
        if now >= deadline {
            return;
        }
        let slice = deadline
            .saturating_duration_since(now)
            .min(Duration::from_millis(25));
        thread::sleep(slice);
    }
}

/// Spawn the background account control long-poll thread alongside `worker_claim_loop`.
pub fn spawn_account_control_loop<A, C>(
    config: WorkerConfig,
    worker_instance_id: Uuid,
    client: Arc<C>,
    adapter: Arc<A>,
    stop_flag: Arc<AtomicBool>,
    opts: AccountControlOptions,
) -> Option<JoinHandle<()>>
where
    A: HarnessAdapter + 'static,
    C: WorkerApi + 'static,
{
    let mgr = AccountControlManager::new(
        config.clone(),
        Arc::clone(&client),
        Arc::clone(&adapter),
        Arc::clone(&stop_flag),
        opts.clone(),
    );

    thread::Builder::new()
        .name("chobits-acct-ctl".to_owned())
        .spawn(move || {
            let mgr_boot = Arc::clone(&mgr);
            mgr_boot.probe_in_flight.store(true, Ordering::Release);
            let boot_handle = thread::Builder::new()
                .name("chobits-acct-boot".to_owned())
                .spawn(move || {
                    mgr_boot.probe_all_slots();
                    mgr_boot.sync_harness_models(None);
                    mgr_boot.probe_in_flight.store(false, Ordering::Release);
                })
                .ok();
            if boot_handle.is_none() {
                mgr.probe_in_flight.store(false, Ordering::Release);
            }
            let spawn_periodic_probe = |mgr: &Arc<AccountControlManager<A, C>>| {
                if mgr
                    .probe_in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let mgr_bg = Arc::clone(mgr);
                    let spawned = thread::Builder::new()
                        .name("chobits-acct-probe".to_owned())
                        .spawn(move || {
                            mgr_bg.probe_all_slots();
                            mgr_bg.sync_harness_models(None);
                            mgr_bg.probe_in_flight.store(false, Ordering::Release);
                        });
                    if spawned.is_err() {
                        mgr.probe_in_flight.store(false, Ordering::Release);
                    }
                }
            };
            let spawn_model_resync = |mgr: &Arc<AccountControlManager<A, C>>| {
                if mgr
                    .model_sync_in_flight
                    .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
                {
                    let mgr_bg = Arc::clone(mgr);
                    let spawned = thread::Builder::new()
                        .name("chobits-acct-models".to_owned())
                        .spawn(move || {
                            mgr_bg.push_cached_or_sync_harness_models();
                            mgr_bg.model_sync_in_flight.store(false, Ordering::Release);
                        });
                    if spawned.is_err() {
                        mgr.model_sync_in_flight.store(false, Ordering::Release);
                    }
                }
            };
            let mut last_cooldown_probe = Instant::now();
            let mut initial_sync_done = false;
            let mut had_poll_error = false;
            while !stop_flag.load(Ordering::Acquire) {
                let effective_interval = if !mgr.has_reported_models() || mgr.has_unhealthy_slot() {
                    if opts.cooldown_check_interval.is_zero() {
                        Duration::ZERO
                    } else {
                        opts.cooldown_check_interval.min(DEFAULT_FAST_RETRY_INTERVAL)
                    }
                } else {
                    opts.cooldown_check_interval
                };
                if !effective_interval.is_zero()
                    && last_cooldown_probe.elapsed() >= effective_interval
                {
                    last_cooldown_probe = Instant::now();
                    spawn_periodic_probe(&mgr);
                }

                let req = AccountControlPollRequest {
                    worker_id: config.worker_id.clone(),
                    worker_instance_id,
                    harness: config.harness_name.clone(),
                    wait_ms: opts.poll_wait_ms,
                };

                let poll_res = {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let client_bg = Arc::clone(&client);
                    let _ = thread::Builder::new()
                        .name("chobits-acct-poll".to_owned())
                        .spawn(move || {
                            let _ = tx.send(client_bg.poll_account_commands(&req));
                        });
                    let mut got = None;
                    while !stop_flag.load(Ordering::Acquire) {
                        match rx.recv_timeout(Duration::from_millis(50)) {
                            Ok(res) => {
                                got = Some(res);
                                break;
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                got = Some(Ok(None));
                                break;
                            }
                        }
                    }
                    got
                };

                let Some(outcome) = poll_res else {
                    break;
                };

                match outcome {
                    Ok(Some(resp)) => {
                        let recovered_from_error = std::mem::take(&mut had_poll_error);
                        if !initial_sync_done {
                            initial_sync_done = true;
                            if !mgr.has_reported_models() {
                                spawn_periodic_probe(&mgr);
                            }
                        }
                        if resp.models_needed || recovered_from_error {
                            spawn_model_resync(&mgr);
                        }
                        if resp.commands.is_empty() {
                            sleep_interruptible_flag(&stop_flag, Duration::from_millis(100));
                        } else {
                            for cmd in resp.commands {
                                if stop_flag.load(Ordering::Acquire) {
                                    break;
                                }
                                if matches!(cmd, WorkerAccountCommand::ProbeSlot { .. }) {
                                    let mgr_cmd = Arc::clone(&mgr);
                                    let _ = thread::Builder::new()
                                        .name("chobits-acct-cmd-probe".to_owned())
                                        .spawn(move || {
                                            mgr_cmd.handle_command(cmd);
                                        });
                                } else {
                                    mgr.handle_command(cmd);
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        // Server returned 404 (unsupported) — back off politely.
                        sleep_interruptible_flag(&stop_flag, opts.unsupported_backoff);
                    }
                    Err(WorkerError::AuthFatal(_)) => {
                        break;
                    }
                    Err(_) => {
                        had_poll_error = true;
                        sleep_interruptible_flag(&stop_flag, Duration::from_secs(2));
                    }
                }
            }
            mgr.shutdown_all();
            if let Some(h) = boot_handle {
                let _ = h.join();
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        CheckpointResponse, ClaimTurnRequest, ClaimedTurn, LoginCompleteAck, LoginSnapshotAck,
        TurnResult,
    };
    use serde_json::json;

    #[test]
    fn sha256_nist_vectors() {
        assert_eq!(
            sha256_hex(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex("abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn jwt_blinded_fingerprint_and_masked_label() {
        // Construct a fake JWT with header.payload.signature (base64url, unpadded)
        let payload = json!({
            "sub": "auth0|user-42",
            "email": "alice@example.com",
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acct-99",
                "chatgpt_plan_type": "pro"
            }
        });
        let b64_encode = |bytes: &[u8]| -> String {
            const TABLE: &[u8] =
                b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
            let mut out = String::new();
            for chunk in bytes.chunks(3) {
                let b0 = chunk[0];
                let b1 = chunk.get(1).copied().unwrap_or(0);
                let b2 = chunk.get(2).copied().unwrap_or(0);
                out.push(TABLE[(b0 >> 2) as usize] as char);
                out.push(TABLE[(((b0 & 3) << 4) | (b1 >> 4)) as usize] as char);
                if chunk.len() > 1 {
                    out.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
                }
                if chunk.len() > 2 {
                    out.push(TABLE[(b2 & 0x3f) as usize] as char);
                }
            }
            out
        };
        let jwt = format!(
            "{}.{}.{}",
            b64_encode(br#"{"alg":"RS256"}"#),
            b64_encode(payload.to_string().as_bytes()),
            b64_encode(b"fakesig")
        );

        let dir = tempfile::tempdir().unwrap();
        let auth_path = dir.path().join("auth.json");
        fs::write(&auth_path, json!({ "tokens": { "id_token": jwt } }).to_string()).unwrap();

        let (fp, label) = inspect_codex_auth_json(&auth_path).unwrap();
        assert_eq!(fp.len(), 64);
        assert_eq!(fp, sha256_hex("codex:auth0|user-42:acct-99"));
        assert_eq!(label.as_deref(), Some("a***@example.com (pro)"));
        // Raw JWT and raw email must never appear in fingerprint or label
        assert!(!fp.contains("alice"));
        assert!(!label.unwrap().contains("alice@example.com"));
    }

    #[test]
    fn rate_limit_parser_and_error_classification() {
        let notif = json!({
            "method": "account/rateLimits/updated",
            "params": {
                "rateLimits": {
                    "primary": {
                        "usedPercent": 27.5,
                        "windowDurationMins": 300,
                        "resetsAt": 1798056000
                    },
                    "secondary": {
                        "usedPercent": 9.0,
                        "windowDurationMins": 10080,
                        "resetsAt": 1798500000
                    }
                }
            }
        });
        let parsed = parse_codex_rate_limits(&notif).unwrap();
        assert!((parsed.remaining_pct - 72.5).abs() < 0.01);
        assert_eq!(parsed.health, SlotHealth::Ready);
        assert!(parsed.reset_at.is_some());
        assert_eq!(
            parsed.quota_hint.as_deref(),
            Some("5h: 72.5% left · 7d: 91% left")
        );

        let exhausted = json!({
            "rate_limits": {
                "primary": { "used_percent": 100.0, "window_minutes": 300, "resets_at": "2026-12-23T20:00:00Z" }
            }
        });
        let parsed_ex = parse_codex_rate_limits(&exhausted).unwrap();
        assert_eq!(parsed_ex.remaining_pct, 0.0);
        assert_eq!(parsed_ex.health, SlotHealth::Exhausted);
        assert_eq!(parsed_ex.reset_at.as_deref(), Some("2026-12-23T20:00:00Z"));

        assert!(is_rate_limit_error("HTTP 429 usage_limit_reached: try again in 15 minutes"));
        assert!(is_rate_limit_error("Rate limit exceeded"));
        assert!(!is_rate_limit_error("Thread not found"));
        assert!(is_auth_expired_error("401 Unauthorized: token expired"));
        assert!(extract_retry_reset_at("Rate limit hit; try again in 10 minutes").is_some());
        assert_eq!(
            extract_retry_reset_at("Resets at 2026-12-23T20:00:00Z").as_deref(),
            Some("2026-12-23T20:00:00Z")
        );
    }

    #[test]
    fn key_parsing_and_callback_url_validation() {
        assert_eq!(parse_terminal_key("ENTER"), Some(TerminalKey::Enter));
        assert_eq!(parse_terminal_key("back_tab"), Some(TerminalKey::BackTab));
        assert_eq!(parse_terminal_key("ctrl_c"), Some(TerminalKey::CtrlC));
        assert_eq!(parse_terminal_key("unknown"), None);

        assert!(is_local_oauth_callback_url(
            "http://localhost:1455/auth/callback?code=abc&state=xyz"
        ));
        assert!(is_local_oauth_callback_url(
            "http://127.0.0.1:8765/cb?code=123"
        ));
        assert!(!is_local_oauth_callback_url("http://evil.com:1455/auth/callback?code=abc"));
        assert!(!is_local_oauth_callback_url("http://localhost:1455/other"));
        assert!(!is_local_oauth_callback_url("http://localhost:1455/auth/callback?code=a b"));

        assert_eq!(
            validate_oauth_login_submission("  4/0AeanS0b_example-code  ").unwrap(),
            "4/0AeanS0b_example-code"
        );
        assert_eq!(
            validate_oauth_login_submission("claudeCodePart123#statePart456").unwrap(),
            "claudeCodePart123#statePart456"
        );
        assert_eq!(
            validate_oauth_login_submission("http://localhost:1455/auth/callback?code=abc").unwrap(),
            "http://localhost:1455/auth/callback?code=abc"
        );
        for bad in [
            "",
            "   ",
            "abc",
            "code\nrm -rf /",
            "code with spaces",
            "code;id",
            "code`whoami`",
            "https://evil.example/cb?code=abc",
            "code\x1b[31m",
        ] {
            assert!(
                validate_oauth_login_submission(bad).is_err(),
                "expected error for {bad:?}"
            );
        }

        let challenge = extract_sanitized_login_challenge(
            "Codex CLI (2026-1224)\nLocal listener http://localhost:1455/auth/callback\nVisit https://auth.openai.com/codex/device. Enter code: WXYZ-9876\n/var/lib/chobits/secret-path",
            None,
        );
        assert_eq!(challenge.phase, "device_code");
        assert_eq!(
            challenge.auth_url.as_deref(),
            Some("https://auth.openai.com/codex/device")
        );
        assert_eq!(challenge.device_code.as_deref(), Some("WXYZ-9876"));
        assert!(!challenge.awaiting_code);
    }

    #[test]
    fn pty_login_driver_with_fake_cli_script_and_relogin_preserves_sessions() {
        struct MockAccountApi {
            snapshots: Mutex<Vec<LoginSnapshotPayload>>,
            completions: Mutex<Vec<(String, LoginCompletePayload)>>,
            logout_acks: Mutex<Vec<(String, LogoutSlotAckPayload)>>,
            balances: Mutex<Vec<BatchBalanceReportRequest>>,
        }

        impl MockAccountApi {
            fn new() -> Arc<Self> {
                Arc::new(Self {
                    snapshots: Mutex::new(Vec::new()),
                    completions: Mutex::new(Vec::new()),
                    logout_acks: Mutex::new(Vec::new()),
                    balances: Mutex::new(Vec::new()),
                })
            }
        }

        impl WorkerApi for MockAccountApi {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                Ok(None)
            }
            fn checkpoint(
                &self,
                _attempt_id: &str,
                _raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                Ok(CheckpointResponse::default())
            }
            fn post_login_snapshot(
                &self,
                _login_id: &str,
                payload: &LoginSnapshotPayload,
            ) -> Result<LoginSnapshotAck, WorkerError> {
                self.snapshots.lock().unwrap().push(payload.clone());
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
                slot_id: &str,
                payload: &LogoutSlotAckPayload,
            ) -> Result<crate::types::LogoutSlotAckResponse, WorkerError> {
                self.logout_acks
                    .lock()
                    .unwrap()
                    .push((slot_id.to_owned(), payload.clone()));
                Ok(crate::types::LogoutSlotAckResponse { ok: true })
            }
            fn report_slot_balances(
                &self,
                req: &BatchBalanceReportRequest,
            ) -> Result<crate::types::BatchBalanceReportResponse, WorkerError> {
                self.balances.lock().unwrap().push(req.clone());
                Ok(crate::types::BatchBalanceReportResponse {
                    updated: req.reports.len(),
                })
            }
        }

        struct FakeLoginAdapter {
            script_path: PathBuf,
            logged_out: Mutex<Vec<String>>,
        }

        impl HarnessAdapter for FakeLoginAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }
            fn execute_turn(&self, ctx: &crate::runtime::TurnContext) -> TurnResult {
                TurnResult::completed("ok", "", ctx.make_binding(""))
            }
            fn abort_execution(&self) {}
            fn build_login_command(
                &self,
                slot_home: &Path,
            ) -> Result<(Vec<String>, HashMap<String, String>), WorkerError> {
                let mut env = HashMap::new();
                env.insert(
                    "CODEX_HOME".to_owned(),
                    slot_home.to_string_lossy().into_owned(),
                );
                Ok((
                    vec![
                        "/bin/sh".to_owned(),
                        self.script_path.to_string_lossy().into_owned(),
                    ],
                    env,
                ))
            }
            fn verify_and_inspect_slot(
                &self,
                slot_home: &Path,
                slot_id: &str,
            ) -> Result<InspectedSlotAuth, WorkerError> {
                let auth_path = slot_home.join("auth.json");
                let (fp, label) = inspect_codex_auth_json(&auth_path).ok_or_else(|| {
                    WorkerError::Preflight("missing auth.json after login".to_owned())
                })?;
                Ok(InspectedSlotAuth {
                    account_fingerprint: fp,
                    suggested_label: label,
                    balance: SlotBalanceReport {
                        slot_id: slot_id.to_owned(),
                        remaining_pct: 100.0,
                        reset_at: None,
                        health: SlotHealth::Ready,
                        quota_hint: None,
                        measured: false,
                    },
                })
            }
            fn discover_models(&self, _slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
                vec![HarnessModelSpec {
                    id: "gpt-fake".to_owned(),
                    display_name: Some("GPT Fake".to_owned()),
                    is_default: true,
                    reasoning_efforts: vec!["high".to_owned()],
                    default_reasoning_effort: Some("high".to_owned()),
                }]
            }
            fn on_slot_logged_out(&self, slot_id: &str) {
                self.logged_out.lock().unwrap().push(slot_id.to_owned());
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("fake_login.sh");
        fs::write(
            &script_path,
            r#"#!/bin/sh
echo "Enter code to authenticate:"
IFS= read -r code
if [ "$code" = "GOOD-CODE" ]; then
  printf '{"OPENAI_API_KEY":"sk-fake-%s"}\n' "$code" > "$CODEX_HOME/auth.json"
  echo "Login succeeded!"
  exit 0
fi
echo "Invalid code"
exit 1
"#,
        )
        .unwrap();
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755)).unwrap();

        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(dir.path().join("state").to_string_lossy().into_owned());

        let api = MockAccountApi::new();
        let adapter = Arc::new(FakeLoginAdapter {
            script_path,
            logged_out: Mutex::new(Vec::new()),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let mgr = AccountControlManager::new(
            cfg.clone(),
            Arc::clone(&api),
            Arc::clone(&adapter),
            Arc::clone(&stop),
            AccountControlOptions {
                snapshot_debounce: Duration::from_millis(10),
                login_timeout: Duration::from_secs(10),
                ..Default::default()
            },
        );

        let slot_id = "slot-1111";
        let login_id = "login-1111";
        mgr.handle_command(WorkerAccountCommand::StartLogin {
            login_id: login_id.to_owned(),
            target_slot_id: slot_id.to_owned(),
            is_relogin: false,
            auth_method: "oauth".to_owned(),
            api_key: None,
            provider: None,
        });

        // Wait until sanitized oauth_code challenge appears in snapshots (or skip if PTY unavailable in sandbox).
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if !api.completions.lock().unwrap().is_empty() {
                break;
            }
            if api
                .snapshots
                .lock()
                .unwrap()
                .iter()
                .any(|s| s.awaiting_code && s.phase == "oauth_code")
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        // If PTY failed to spawn due to container restrictions, bail cleanly.
        if let Some((_, comp)) = api.completions.lock().unwrap().first()
            && comp.outcome == "failed"
            && comp
                .error
                .as_deref()
                .is_some_and(|e| e.contains("Failed to spawn login driver"))
        {
            return;
        }

        mgr.handle_command(WorkerAccountCommand::SubmitLoginCode {
            login_id: login_id.to_owned(),
            code: Some("GOOD-CODE".to_owned()),
            confirm: false,
        });

        let deadline2 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline2 {
            if !api.completions.lock().unwrap().is_empty() {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }

        let comps = api.completions.lock().unwrap().clone();
        assert_eq!(comps.len(), 1);
        assert_eq!(comps[0].0, login_id);
        assert_eq!(comps[0].1.outcome, "completed");
        assert_eq!(
            comps[0].1.account_fingerprint.as_deref(),
            Some(sha256_hex("codex:apikey:sk-fake-GOOD-CODE").as_str())
        );

        // Verify promoted auth.json exists and create a session file to verify relogin preservation.
        let slot_home = resolve_slot_home(&cfg, "codex", slot_id).unwrap();
        assert!(slot_home.join("auth.json").is_file());
        let sess_dir = slot_home.join("sessions");
        fs::create_dir_all(&sess_dir).unwrap();
        fs::write(sess_dir.join("rollout.jsonl"), "keep-me").unwrap();

        // Test relogin preserves sessions/
        let relogin_id = "login-2222";
        mgr.handle_command(WorkerAccountCommand::StartLogin {
            login_id: relogin_id.to_owned(),
            target_slot_id: slot_id.to_owned(),
            is_relogin: true,
            auth_method: "oauth".to_owned(),
            api_key: None,
            provider: None,
        });
        let dl3 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl3 {
            if api
                .snapshots
                .lock()
                .unwrap()
                .iter()
                .filter(|s| s.awaiting_code && s.phase == "oauth_code")
                .count()
                >= 2
            {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        mgr.handle_command(WorkerAccountCommand::SubmitLoginCode {
            login_id: relogin_id.to_owned(),
            code: Some("GOOD-CODE".to_owned()),
            confirm: false,
        });
        let dl4 = Instant::now() + Duration::from_secs(5);
        while Instant::now() < dl4 {
            if api.completions.lock().unwrap().len() >= 2 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(api.completions.lock().unwrap().len(), 2);
        assert_eq!(api.completions.lock().unwrap()[1].1.outcome, "completed");
        assert_eq!(
            fs::read_to_string(sess_dir.join("rollout.jsonl")).unwrap(),
            "keep-me"
        );

        // Test probe_slot reports ready balance
        let before_probe = api.balances.lock().unwrap().len();
        mgr.handle_command(WorkerAccountCommand::ProbeSlot {
            slot_id: slot_id.to_owned(),
        });
        assert_eq!(api.balances.lock().unwrap().len(), before_probe + 1);
        assert_eq!(
            api.balances.lock().unwrap().last().unwrap().reports[0].health,
            SlotHealth::Ready
        );

        // Test logout_slot triggers on_slot_logged_out, wipes credentials, and posts ack
        mgr.handle_command(WorkerAccountCommand::LogoutSlot {
            slot_id: slot_id.to_owned(),
        });
        assert_eq!(
            adapter.logged_out.lock().unwrap().as_slice(),
            &[slot_id.to_owned(), slot_id.to_owned()] // re-login, then explicit logout
        );
        assert!(!slot_home.join("auth.json").exists());
        assert_eq!(api.logout_acks.lock().unwrap().len(), 1);
        assert!(api.logout_acks.lock().unwrap()[0].1.wiped);

        mgr.shutdown_all();
    }

    #[test]
    fn parse_anthropic_oauth_usage_json_handles_windows_nulls_and_exhausted() {
        let normal = json!({
            "five_hour": { "utilization": 18.0, "resets_at": "2026-12-25T10:00:00Z" },
            "seven_day": { "utilization": 6.5, "resets_at": "2026-12-30T00:00:00Z" },
            "seven_day_sonnet": null,
            "seven_day_opus": { "utilization": 25.0, "resets_at": "2026-12-30T00:00:00Z" }
        });
        let parsed = parse_anthropic_oauth_usage_json(&normal).unwrap();
        assert_eq!(parsed.health, SlotHealth::Ready);
        assert!((parsed.remaining_pct - 75.0).abs() < 0.05);
        assert_eq!(parsed.reset_at.as_deref(), Some("2026-12-30T00:00:00Z"));
        let hint = parsed.quota_hint.unwrap();
        assert!(hint.contains("5h: 82% left"), "{hint}");
        assert!(hint.contains("7d: 93.5% left"), "{hint}");
        assert!(hint.contains("7d opus: 75% left"), "{hint}");

        let exhausted = json!({
            "five_hour": { "utilization": 100.0, "resets_at": "2026-12-25T10:00:00Z" },
            "seven_day": { "utilization": 10.0, "resets_at": "2026-12-30T00:00:00Z" }
        });
        let parsed_ex = parse_anthropic_oauth_usage_json(&exhausted).unwrap();
        assert_eq!(parsed_ex.health, SlotHealth::Exhausted);
        assert_eq!(parsed_ex.remaining_pct, 0.0);
        assert_eq!(parsed_ex.reset_at.as_deref(), Some("2026-12-25T10:00:00Z"));

        assert!(parse_anthropic_oauth_usage_json(&json!({ "five_hour": null })).is_none());
    }

    #[test]
    fn replacing_an_identity_does_not_transfer_its_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("slot");
        let staged = tmp.path().join("staged");
        fs::create_dir_all(old.join("home/sessions")).unwrap();
        fs::write(old.join("home/sessions/old"), "old").unwrap();
        fs::write(old.join("identity"), "first").unwrap();
        fs::create_dir_all(staged.join("home")).unwrap();
        fs::write(staged.join("identity"), "second").unwrap();
        install_verified_slot(&staged, &old, true).unwrap();
        assert!(!old.join("home/sessions/old").exists());
        assert_eq!(fs::read_to_string(old.join("identity")).unwrap(), "second");
    }

    #[test]
    fn rejected_relogin_keeps_previous_account_and_runtime() {
        struct Rejected;
        impl WorkerApi for Rejected {
            fn claim(&self, _: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                unreachable!()
            }
            fn checkpoint(&self, _: &str, _: &[u8]) -> Result<CheckpointResponse, WorkerError> {
                unreachable!()
            }
            fn post_login_complete(&self, _: &str, _: &LoginCompletePayload)
                -> Result<LoginCompleteAck, WorkerError>
            {
                Ok(LoginCompleteAck { ok: false, committed_slot_id: None, discard_slot_dir: false })
            }
        }
        struct Fake;
        impl HarnessAdapter for Fake {
            fn harness_name(&self) -> &str { "agy" }
            fn execute_turn(&self, _: &crate::runtime::TurnContext) -> TurnResult { unreachable!() }
            fn abort_execution(&self) {}
            fn on_slot_logged_out(&self, _: &str) { panic!("evicted a live account") }
        }
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        cfg.state_dir = Some(tmp.path().to_string_lossy().into_owned());
        let old = resolve_slot_home(&cfg, "agy", "one").unwrap();
        let stage = old.parent().unwrap().with_file_name(".staging-login");
        let home = stage.join("home");
        for (dir, name) in [(&old, "first"), (&home, "second")] {
            ensure_slot_home_dir(dir).unwrap();
            fs::write(dir.join("account"), name).unwrap();
        }
        let mgr = AccountControlManager::new(cfg, Arc::new(Rejected), Arc::new(Fake),
            Arc::new(AtomicBool::new(false)), AccountControlOptions::default());
        mgr.finalize_verified_slot("login", "one", true, &stage, &home);
        assert_eq!(fs::read_to_string(old.join("account")).unwrap(), "first");
        assert!(!stage.exists());
    }

    #[test]
    fn finalize_verified_slot_forces_model_sync_even_when_cached() {
        struct ModelSyncAdapter {
            models: Vec<HarnessModelSpec>,
        }
        impl HarnessAdapter for ModelSyncAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }
            fn execute_turn(&self, _ctx: &crate::runtime::TurnContext) -> TurnResult {
                unimplemented!()
            }
            fn abort_execution(&self) {}
            fn discover_models(&self, _slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
                self.models.clone()
            }
        }
        struct ModelSyncApi {
            model_reports: Mutex<Vec<HarnessModelsReportRequest>>,
        }
        impl WorkerApi for ModelSyncApi {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                Ok(None)
            }
            fn checkpoint(
                &self,
                _attempt_id: &str,
                _raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                unimplemented!()
            }
            fn post_login_complete(
                &self,
                _login_id: &str,
                payload: &LoginCompletePayload,
            ) -> Result<LoginCompleteAck, WorkerError> {
                Ok(LoginCompleteAck {
                    ok: true,
                    committed_slot_id: Some(payload.target_slot_id.clone()),
                    discard_slot_dir: false,
                })
            }
            fn report_harness_models(
                &self,
                req: &HarnessModelsReportRequest,
            ) -> Result<crate::types::HarnessModelsReportResponse, WorkerError> {
                self.model_reports.lock().unwrap().push(req.clone());
                Ok(crate::types::HarnessModelsReportResponse::default())
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(tmp.path().to_string_lossy().into_owned());
        let adapter = Arc::new(ModelSyncAdapter {
            models: vec![HarnessModelSpec {
                id: "gpt-test".to_owned(),
                display_name: Some("GPT Test".to_owned()),
                is_default: true,
                reasoning_efforts: vec!["low".to_owned(), "high".to_owned()],
                default_reasoning_effort: Some("high".to_owned()),
            }],
        });
        let api = Arc::new(ModelSyncApi {
            model_reports: Mutex::new(Vec::new()),
        });
        let mgr = AccountControlManager::new(
            cfg,
            Arc::clone(&api),
            adapter,
            Arc::new(AtomicBool::new(false)),
            AccountControlOptions::default(),
        );

        // Initial sync caches the model list.
        mgr.sync_harness_models(None);
        assert_eq!(api.model_reports.lock().unwrap().len(), 1);
        assert!(mgr.has_reported_models());

        // Subsequent non-forced sync is deduplicated.
        mgr.sync_harness_models(None);
        assert_eq!(api.model_reports.lock().unwrap().len(), 1);

        // finalize_verified_slot must force a fresh report even when models match cache.
        let staging = tmp.path().join("staging");
        let staging_home = staging.join("home");
        fs::create_dir_all(&staging_home).unwrap();
        fs::write(staging_home.join("cred.json"), "{}").unwrap();
        mgr.finalize_verified_slot("login-force", "slot-force-1", false, &staging, &staging_home);
        assert_eq!(api.model_reports.lock().unwrap().len(), 2);
    }

    #[test]
    fn finalize_verified_slot_commits_loading_and_marks_unavailable_without_ejecting() {
        struct EmptyModelAdapter {
            fail_probe: AtomicBool,
            return_models: AtomicBool,
        }
        impl HarnessAdapter for EmptyModelAdapter {
            fn harness_name(&self) -> &str {
                "agy"
            }
            fn execute_turn(&self, _ctx: &crate::runtime::TurnContext) -> TurnResult {
                unimplemented!()
            }
            fn abort_execution(&self) {}
            fn verify_and_inspect_slot(
                &self,
                _slot_home: &Path,
                slot_id: &str,
            ) -> Result<InspectedSlotAuth, WorkerError> {
                if self.fail_probe.load(Ordering::Acquire) {
                    return Err(WorkerError::Preflight(
                        "agy login --status timed out after 15s".to_owned(),
                    ));
                }
                Ok(InspectedSlotAuth {
                    account_fingerprint: "fp-1".to_owned(),
                    suggested_label: Some("alice".to_owned()),
                    balance: SlotBalanceReport {
                        slot_id: slot_id.to_owned(),
                        remaining_pct: 82.0,
                        reset_at: None,
                        health: SlotHealth::Ready,
                        quota_hint: Some("82% left".to_owned()),
                        measured: true,
                    },
                })
            }
            fn discover_models(&self, _slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
                if self.return_models.load(Ordering::Acquire) {
                    vec![HarnessModelSpec {
                        id: "gemini-4-neon-high".to_owned(),
                        display_name: Some("Gemini Neon (High)".to_owned()),
                        is_default: true,
                        reasoning_efforts: vec!["high".to_owned()],
                        default_reasoning_effort: Some("high".to_owned()),
                    }]
                } else {
                    Vec::new()
                }
            }
        }
        struct RecordingApi {
            completes: Mutex<Vec<LoginCompletePayload>>,
            balances: Mutex<Vec<BatchBalanceReportRequest>>,
            models: Mutex<Vec<HarnessModelsReportRequest>>,
        }
        impl WorkerApi for RecordingApi {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                Ok(None)
            }
            fn checkpoint(
                &self,
                _attempt_id: &str,
                _raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                unimplemented!()
            }
            fn post_login_complete(
                &self,
                _login_id: &str,
                payload: &LoginCompletePayload,
            ) -> Result<LoginCompleteAck, WorkerError> {
                self.completes.lock().unwrap().push(payload.clone());
                Ok(LoginCompleteAck {
                    ok: true,
                    committed_slot_id: Some(payload.target_slot_id.clone()),
                    discard_slot_dir: false,
                })
            }
            fn report_slot_balances(
                &self,
                req: &BatchBalanceReportRequest,
            ) -> Result<crate::types::BatchBalanceReportResponse, WorkerError> {
                self.balances.lock().unwrap().push(req.clone());
                Ok(crate::types::BatchBalanceReportResponse {
                    updated: req.reports.len(),
                })
            }
            fn report_harness_models(
                &self,
                req: &HarnessModelsReportRequest,
            ) -> Result<crate::types::HarnessModelsReportResponse, WorkerError> {
                self.models.lock().unwrap().push(req.clone());
                Ok(crate::types::HarnessModelsReportResponse {
                    updated: req.models.len(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("agy", "http://127.0.0.1:8787");
        cfg.state_dir = Some(tmp.path().to_string_lossy().into_owned());
        let adapter = Arc::new(EmptyModelAdapter {
            fail_probe: AtomicBool::new(false),
            return_models: AtomicBool::new(false),
        });
        let api = Arc::new(RecordingApi {
            completes: Mutex::new(Vec::new()),
            balances: Mutex::new(Vec::new()),
            models: Mutex::new(Vec::new()),
        });
        let mgr = AccountControlManager::new(
            cfg.clone(),
            Arc::clone(&api),
            Arc::clone(&adapter),
            Arc::new(AtomicBool::new(false)),
            AccountControlOptions::default(),
        );

        let slot_id = "slot-prefetch-1";
        let staging = tmp.path().join("staging");
        let staging_home = staging.join("home");
        fs::create_dir_all(&staging_home).unwrap();
        fs::write(staging_home.join("cred.json"), "{}").unwrap();

        mgr.finalize_verified_slot("login-pf", slot_id, false, &staging, &staging_home);

        // Slot must be committed as Loading first, and promoted slot dir kept intact.
        let slot_home = resolve_slot_home(&cfg, "agy", slot_id).unwrap();
        assert!(slot_home.join("cred.json").is_file());
        {
            let completes = api.completes.lock().unwrap();
            assert_eq!(completes.len(), 1);
            assert_eq!(completes[0].outcome, "completed");
            assert_eq!(
                completes[0].balance.as_ref().unwrap().health,
                SlotHealth::Loading
            );
        }
        // Empty model list transitions slot to Unavailable (never ejected).
        assert_eq!(
            api.balances.lock().unwrap().last().unwrap().reports[0].health,
            SlotHealth::Unavailable
        );
        assert!(mgr.has_unhealthy_slot());

        // Timeout during periodic probe reports Unavailable (not AuthExpired).
        adapter.fail_probe.store(true, Ordering::Release);
        mgr.probe_all_slots();
        assert_eq!(
            api.balances.lock().unwrap().last().unwrap().reports[0].health,
            SlotHealth::Unavailable
        );
        assert!(slot_home.join("cred.json").is_file());

        // Recovery: probe + real models transitions slot to Ready with measured quota.
        adapter.fail_probe.store(false, Ordering::Release);
        adapter.return_models.store(true, Ordering::Release);
        mgr.probe_all_slots();
        assert_eq!(api.models.lock().unwrap().len(), 1);
        let bals = api.balances.lock().unwrap();
        let last_bal = &bals.last().unwrap().reports[0];
        assert_eq!(last_bal.health, SlotHealth::Ready);
        assert_eq!(last_bal.remaining_pct, 82.0);
        assert!(!mgr.has_unhealthy_slot());
    }

    #[test]
    fn account_control_loop_resyncs_cached_models_on_models_needed_and_poll_recovery() {
        use std::sync::atomic::AtomicUsize;

        struct CountingAdapter {
            discover_calls: AtomicUsize,
        }
        impl HarnessAdapter for CountingAdapter {
            fn harness_name(&self) -> &str {
                "codex"
            }
            fn execute_turn(&self, _ctx: &crate::runtime::TurnContext) -> TurnResult {
                unimplemented!()
            }
            fn abort_execution(&self) {}
            fn discover_models(&self, _slot_home: Option<&Path>) -> Vec<HarnessModelSpec> {
                self.discover_calls.fetch_add(1, Ordering::AcqRel);
                vec![HarnessModelSpec {
                    id: "gpt-5.4".to_owned(),
                    display_name: Some("GPT 5.4".to_owned()),
                    is_default: true,
                    reasoning_efforts: vec!["medium".to_owned(), "high".to_owned()],
                    default_reasoning_effort: Some("medium".to_owned()),
                }]
            }
        }

        struct ScriptedPollApi {
            poll_step: AtomicUsize,
            model_reports: Mutex<Vec<HarnessModelsReportRequest>>,
        }
        impl WorkerApi for ScriptedPollApi {
            fn claim(&self, _req: &ClaimTurnRequest) -> Result<Option<ClaimedTurn>, WorkerError> {
                Ok(None)
            }
            fn checkpoint(
                &self,
                _attempt_id: &str,
                _raw_body: &[u8],
            ) -> Result<CheckpointResponse, WorkerError> {
                unimplemented!()
            }
            fn poll_account_commands(
                &self,
                _req: &AccountControlPollRequest,
            ) -> Result<Option<crate::types::AccountControlPollResponse>, WorkerError> {
                let step = self.poll_step.fetch_add(1, Ordering::AcqRel);
                match step {
                    // Wait briefly so boot sync finishes first, then signal models_needed.
                    0 => {
                        thread::sleep(Duration::from_millis(80));
                        Ok(Some(crate::types::AccountControlPollResponse {
                            commands: Vec::new(),
                            models_needed: true,
                        }))
                    }
                    // Simulate backend restart error.
                    1 => Err(WorkerError::Transient("connection refused".to_owned())),
                    // Backend back online without models_needed -> recovery still re-reports cached models.
                    _ => Ok(Some(crate::types::AccountControlPollResponse {
                        commands: Vec::new(),
                        models_needed: false,
                    })),
                }
            }
            fn report_harness_models(
                &self,
                req: &HarnessModelsReportRequest,
            ) -> Result<crate::types::HarnessModelsReportResponse, WorkerError> {
                self.model_reports.lock().unwrap().push(req.clone());
                Ok(crate::types::HarnessModelsReportResponse {
                    updated: req.models.len(),
                })
            }
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("codex", "http://127.0.0.1:8787");
        cfg.state_dir = Some(tmp.path().to_string_lossy().into_owned());
        let adapter = Arc::new(CountingAdapter {
            discover_calls: AtomicUsize::new(0),
        });
        let api = Arc::new(ScriptedPollApi {
            poll_step: AtomicUsize::new(0),
            model_reports: Mutex::new(Vec::new()),
        });
        let stop_flag = Arc::new(AtomicBool::new(false));
        let opts = AccountControlOptions {
            poll_wait_ms: 50,
            cooldown_check_interval: Duration::ZERO,
            ..AccountControlOptions::default()
        };

        let handle = spawn_account_control_loop(
            cfg,
            Uuid::new_v4(),
            Arc::clone(&api),
            Arc::clone(&adapter),
            Arc::clone(&stop_flag),
            opts,
        )
        .unwrap();

        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            if api.model_reports.lock().unwrap().len() >= 3 {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        stop_flag.store(true, Ordering::Release);
        let _ = handle.join();

        let reports = api.model_reports.lock().unwrap();
        assert!(
            reports.len() >= 3,
            "expected boot report + models_needed resync + post-error recovery resync, got {}",
            reports.len()
        );
        assert_eq!(reports[0].models[0].id, "gpt-5.4");
        assert_eq!(reports[1].models[0].id, "gpt-5.4");
        assert_eq!(reports[2].models[0].id, "gpt-5.4");
        // Cached re-reports should avoid re-running discovery when models are already cached.
        assert_eq!(adapter.discover_calls.load(Ordering::Acquire), 1);
    }
}
