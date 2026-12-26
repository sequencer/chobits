//! User-configured time-based Cronjobs and interval-based URL Event Pollers.
//!
//! Supports standard 5-field cron expressions (plus `@hourly`, `@daily`, `@weekly`, `@monthly`,
//! `@yearly`) with timezone evaluation (`UTC`, `LOCAL`, fixed offsets `±HH:MM`, and IANA zones
//! via system TZif or standard mappings), plus configurable HTTP/HTTPS URL polling (`on_change`
//! with Conditional GET `ETag`/`Last-Modified` + SHA-256 body diffing, `non_empty_2xx`,
//! `contains`, and `json_match`) that renders and submits prompts into an existing Studio Thread
//! or a newly created Studio Thread under the job owner's authenticated identity.

use crate::federation::FederationEngine;
use crate::federation::crypto::sha256_hex;
use crate::federation::db::{dt_to_ms, ms_to_dt, to_json};
use crate::federation::studio_store::{CreateThreadReq, SubmitPostReq};
use crate::federation::types::{Actor, Address, FedError, FedResult, same_account_id};
use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, FixedOffset, Local, LocalResult, NaiveDate,
    NaiveDateTime, SecondsFormat, TimeZone, Utc,
};
use reqwest::header::{ETAG, HeaderMap, HeaderName, HeaderValue, IF_MODIFIED_SINCE, IF_NONE_MATCH, LAST_MODIFIED};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

/// Minimum polling interval in seconds for `url_poll` jobs.
pub const MIN_POLL_INTERVAL_SECS: i64 = 5;
/// Maximum polling interval in seconds (30 days).
pub const MAX_POLL_INTERVAL_SECS: i64 = 30 * 24 * 3600;
/// Maximum HTTP response bytes buffered per URL poll (512 KiB).
pub const MAX_POLL_BODY_BYTES: usize = 512 * 1024;
/// Maximum UTF-8 response preview injected into a prompt template (16 KiB).
pub const MAX_PROMPT_RESPONSE_CHARS: usize = 16 * 1024;
/// Maximum stored response preview on the job/run record (4 KiB).
pub const MAX_STORED_PREVIEW_CHARS: usize = 4 * 1024;
/// Maximum run history records retained per cronjob.
pub const MAX_RUN_HISTORY_PER_JOB: i64 = 50;
/// Masked placeholder returned for sensitive HTTP header values in DTOs.
pub const REDACTED_HEADER_VALUE: &str = "••••••••";

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn dt_to_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn opt_ms_to_iso(ms: Option<i64>) -> Option<String> {
    ms.map(|v| dt_to_iso(ms_to_dt(v)))
}

fn truncate_chars(s: &str, max_bytes: usize) -> (String, usize) {
    if s.len() <= max_bytes {
        return (s.to_owned(), 0);
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let omitted = s.len().saturating_sub(end);
    (s[..end].to_owned(), omitted)
}

pub fn is_sensitive_header_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
    ) || lower.contains("token")
        || lower.contains("secret")
        || lower.contains("password")
        || lower.contains("api-key")
        || lower.contains("apikey")
}

fn mask_poll_headers(headers: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    headers
        .iter()
        .map(|(k, v)| {
            if is_sensitive_header_name(k) && !v.is_empty() {
                (k.clone(), REDACTED_HEADER_VALUE.to_owned())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

fn merge_updated_poll_headers(
    existing: &BTreeMap<String, String>,
    incoming: &BTreeMap<String, String>,
) -> FedResult<BTreeMap<String, String>> {
    let mut merged = BTreeMap::new();
    for (raw_k, raw_v) in incoming {
        let k = raw_k.trim();
        if k.is_empty() {
            continue;
        }
        HeaderName::from_bytes(k.as_bytes()).map_err(|_| {
            FedError::BadRequest(format!("Invalid HTTP header name '{k}'"))
        })?;
        let val = if raw_v == REDACTED_HEADER_VALUE {
            existing
                .iter()
                .find(|(ek, _)| ek.eq_ignore_ascii_case(k))
                .map(|(_, ev)| ev.clone())
                .unwrap_or_default()
        } else {
            raw_v.clone()
        };
        if val.bytes().any(|b| b == b'\r' || b == b'\n') {
            return Err(FedError::BadRequest(format!(
                "HTTP header '{k}' value must not contain CR/LF"
            )));
        }
        HeaderValue::from_str(&val).map_err(|_| {
            FedError::BadRequest(format!("Invalid HTTP header value for '{k}'"))
        })?;
        merged.insert(k.to_owned(), val);
    }
    Ok(merged)
}

// ============================================================================
// Cron Expression & Timezone Evaluator
// ============================================================================

#[derive(Debug, Clone)]
struct TzifTransition {
    unix_ts: i64,
    utoff_secs: i32,
}

#[derive(Debug, Clone)]
pub struct TzifZone {
    initial_utoff_secs: i32,
    transitions: Vec<TzifTransition>,
}

impl TzifZone {
    fn parse_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < 44 || &bytes[0..4] != b"TZif" {
            return None;
        }
        let version = bytes[4];
        let read_u32 = |off: usize| -> Option<usize> {
            let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
            Some(u32::from_be_bytes(arr) as usize)
        };
        let read_i32 = |off: usize| -> Option<i32> {
            let arr: [u8; 4] = bytes.get(off..off + 4)?.try_into().ok()?;
            Some(i32::from_be_bytes(arr))
        };
        let read_i64 = |off: usize| -> Option<i64> {
            let arr: [u8; 8] = bytes.get(off..off + 8)?.try_into().ok()?;
            Some(i64::from_be_bytes(arr))
        };

        let parse_v1_len = |base: usize| -> Option<usize> {
            let tzh_ttisutcnt = read_u32(base + 20)?;
            let tzh_ttisstdcnt = read_u32(base + 24)?;
            let tzh_leapcnt = read_u32(base + 28)?;
            let tzh_timecnt = read_u32(base + 32)?;
            let tzh_typecnt = read_u32(base + 36)?;
            let tzh_charcnt = read_u32(base + 40)?;
            base.checked_add(44)?
                .checked_add(tzh_timecnt.checked_mul(5)?)?
                .checked_add(tzh_typecnt.checked_mul(6)?)?
                .checked_add(tzh_charcnt)?
                .checked_add(tzh_leapcnt.checked_mul(8)?)?
                .checked_add(tzh_ttisstdcnt)?
                .checked_add(tzh_ttisutcnt)
        };

        if version == b'2' || version == b'3' || version == b'4' {
            let v2_base = parse_v1_len(0)?;
            if bytes.get(v2_base..v2_base + 4)? != b"TZif" {
                return None;
            }
            let timecnt = read_u32(v2_base + 32)?;
            let typecnt = read_u32(v2_base + 36)?;
            if typecnt == 0 {
                return None;
            }
            let times_off = v2_base.checked_add(44)?;
            let idx_off = times_off.checked_add(timecnt.checked_mul(8)?)?;
            let types_off = idx_off.checked_add(timecnt)?;
            let mut utoffs = Vec::with_capacity(typecnt);
            for i in 0..typecnt {
                utoffs.push(read_i32(types_off.checked_add(i.checked_mul(6)?)?)?);
            }
            let mut transitions = Vec::with_capacity(timecnt);
            for i in 0..timecnt {
                let ts = read_i64(times_off.checked_add(i.checked_mul(8)?)?)?;
                let type_idx = *bytes.get(idx_off.checked_add(i)?)? as usize;
                let utoff = *utoffs.get(type_idx)?;
                transitions.push(TzifTransition {
                    unix_ts: ts,
                    utoff_secs: utoff,
                });
            }
            let initial_utoff_secs = utoffs[0];
            Some(Self {
                initial_utoff_secs,
                transitions,
            })
        } else {
            let timecnt = read_u32(32)?;
            let typecnt = read_u32(36)?;
            if typecnt == 0 {
                return None;
            }
            let times_off = 44usize;
            let idx_off = times_off.checked_add(timecnt.checked_mul(4)?)?;
            let types_off = idx_off.checked_add(timecnt)?;
            let mut utoffs = Vec::with_capacity(typecnt);
            for i in 0..typecnt {
                utoffs.push(read_i32(types_off.checked_add(i.checked_mul(6)?)?)?);
            }
            let mut transitions = Vec::with_capacity(timecnt);
            for i in 0..timecnt {
                let ts = read_i32(times_off.checked_add(i.checked_mul(4)?)?)? as i64;
                let type_idx = *bytes.get(idx_off.checked_add(i)?)? as usize;
                let utoff = *utoffs.get(type_idx)?;
                transitions.push(TzifTransition {
                    unix_ts: ts,
                    utoff_secs: utoff,
                });
            }
            Some(Self {
                initial_utoff_secs: utoffs[0],
                transitions,
            })
        }
    }

    fn offset_at_utc(&self, unix_ts: i64) -> i32 {
        match self
            .transitions
            .binary_search_by_key(&unix_ts, |t| t.unix_ts)
        {
            Ok(idx) => self.transitions[idx].utoff_secs,
            Err(0) => self.initial_utoff_secs,
            Err(idx) => self.transitions[idx - 1].utoff_secs,
        }
    }

    fn utc_to_local_naive(&self, utc: DateTime<Utc>) -> NaiveDateTime {
        let off = self.offset_at_utc(utc.timestamp());
        (utc + ChronoDuration::seconds(off as i64)).naive_utc()
    }

    fn local_to_utc_candidates(&self, naive: NaiveDateTime) -> Vec<DateTime<Utc>> {
        let local_ts = naive.and_utc().timestamp();
        // UTC offset is always within [-14h, +14h]. Sample nearby transition offsets.
        let approx_idx = self
            .transitions
            .partition_point(|t| t.unix_ts <= local_ts + 16 * 3600);
        let start_idx = approx_idx.saturating_sub(4);
        let mut candidate_offsets = vec![self.initial_utoff_secs];
        for t in self
            .transitions
            .iter()
            .skip(start_idx)
            .take(8)
        {
            if !candidate_offsets.contains(&t.utoff_secs) {
                candidate_offsets.push(t.utoff_secs);
            }
        }
        if approx_idx > 0 {
            let prev = self.transitions[approx_idx - 1].utoff_secs;
            if !candidate_offsets.contains(&prev) {
                candidate_offsets.push(prev);
            }
        }
        let mut out = Vec::new();
        for off in candidate_offsets {
            let utc_ts = local_ts - (off as i64);
            if self.offset_at_utc(utc_ts) == off
                && let Some(dt) = DateTime::from_timestamp(utc_ts, 0)
                && !out.contains(&dt)
            {
                out.push(dt);
            }
        }
        out.sort();
        out
    }
}

fn load_system_tzif(iana_name: &str) -> Option<TzifZone> {
    if iana_name.is_empty()
        || iana_name.starts_with('/')
        || iana_name.contains("..")
        || iana_name.contains('\\')
    {
        return None;
    }
    let mut roots = Vec::new();
    if let Ok(tzdir) = std::env::var("TZDIR")
        && !tzdir.trim().is_empty()
    {
        roots.push(PathBuf::from(tzdir));
    }
    roots.push(PathBuf::from("/etc/zoneinfo"));
    roots.push(PathBuf::from("/usr/share/zoneinfo"));
    for root in roots {
        let candidate = root.join(iana_name);
        if let Ok(bytes) = std::fs::read(&candidate)
            && let Some(zone) = TzifZone::parse_bytes(&bytes)
        {
            return Some(zone);
        }
    }
    None
}

fn fallback_iana_fixed_offset_secs(name: &str) -> Option<i32> {
    match name {
        "Etc/UTC" | "Etc/GMT" | "Europe/London" => Some(0),
        "Europe/Berlin" | "Europe/Paris" | "Europe/Madrid" | "Europe/Rome" => Some(3600),
        "Europe/Athens" | "Africa/Cairo" | "Africa/Johannesburg" => Some(2 * 3600),
        "Europe/Moscow" | "Asia/Riyadh" | "Africa/Nairobi" => Some(3 * 3600),
        "Asia/Dubai" => Some(4 * 3600),
        "Asia/Karachi" => Some(5 * 3600),
        "Asia/Kolkata" | "Asia/Calcutta" => Some(5 * 3600 + 1800),
        "Asia/Dhaka" => Some(6 * 3600),
        "Asia/Bangkok" | "Asia/Jakarta" | "Asia/Ho_Chi_Minh" => Some(7 * 3600),
        "Asia/Shanghai" | "Asia/Hong_Kong" | "Asia/Taipei" | "Asia/Singapore" | "Australia/Perth" => {
            Some(8 * 3600)
        }
        "Asia/Tokyo" | "Asia/Seoul" => Some(9 * 3600),
        "Australia/Sydney" | "Australia/Melbourne" | "Australia/Brisbane" => Some(10 * 3600),
        "Pacific/Auckland" => Some(12 * 3600),
        "America/Sao_Paulo" | "America/Argentina/Buenos_Aires" => Some(-3 * 3600),
        "America/Halifax" => Some(-4 * 3600),
        "America/New_York" | "America/Toronto" | "America/Bogota" | "America/Lima" => {
            Some(-5 * 3600)
        }
        "America/Chicago" | "America/Mexico_City" => Some(-6 * 3600),
        "America/Denver" | "America/Phoenix" => Some(-7 * 3600),
        "America/Los_Angeles" | "America/Vancouver" => Some(-8 * 3600),
        "America/Anchorage" => Some(-9 * 3600),
        "Pacific/Honolulu" => Some(-10 * 3600),
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub enum CronTimezone {
    Utc,
    Local,
    Fixed(FixedOffset),
    Tzif(TzifZone),
}

impl CronTimezone {
    pub fn parse(raw: &str) -> FedResult<(Self, String)> {
        let trimmed = raw.trim();
        if trimmed.is_empty()
            || trimmed.eq_ignore_ascii_case("UTC")
            || trimmed.eq_ignore_ascii_case("Z")
            || trimmed.eq_ignore_ascii_case("GMT")
        {
            return Ok((Self::Utc, "UTC".to_owned()));
        }
        if trimmed.eq_ignore_ascii_case("LOCAL") {
            return Ok((Self::Local, "LOCAL".to_owned()));
        }
        let offset_str = trimmed
            .strip_prefix("UTC")
            .or_else(|| trimmed.strip_prefix("utc"))
            .or_else(|| trimmed.strip_prefix("GMT"))
            .or_else(|| trimmed.strip_prefix("gmt"))
            .unwrap_or(trimmed);
        if let Some(off) = parse_fixed_offset(offset_str) {
            let total = off.local_minus_utc();
            if total == 0 {
                return Ok((Self::Utc, "UTC".to_owned()));
            }
            let sign = if total >= 0 { '+' } else { '-' };
            let abs = total.unsigned_abs();
            let hh = abs / 3600;
            let mm = (abs % 3600) / 60;
            return Ok((Self::Fixed(off), format!("{sign}{hh:02}:{mm:02}")));
        }
        if let Some(tzif) = load_system_tzif(trimmed) {
            return Ok((Self::Tzif(tzif), trimmed.to_owned()));
        }
        if let Some(secs) = fallback_iana_fixed_offset_secs(trimmed)
            && let Some(off) = FixedOffset::east_opt(secs)
        {
            return Ok((Self::Fixed(off), trimmed.to_owned()));
        }
        Err(FedError::BadRequest(format!(
            "Unsupported timezone '{trimmed}' (use 'UTC', 'LOCAL', '+HH:MM' / '-HH:MM', or a valid IANA zone)"
        )))
    }

    pub fn utc_to_local_naive(&self, utc: DateTime<Utc>) -> NaiveDateTime {
        match self {
            Self::Utc => utc.naive_utc(),
            Self::Local => utc.with_timezone(&Local).naive_local(),
            Self::Fixed(off) => utc.with_timezone(off).naive_local(),
            Self::Tzif(tz) => tz.utc_to_local_naive(utc),
        }
    }

    pub fn local_to_utc_candidates(&self, naive: NaiveDateTime) -> Vec<DateTime<Utc>> {
        match self {
            Self::Utc => vec![naive.and_utc()],
            Self::Fixed(off) => match off.from_local_datetime(&naive) {
                LocalResult::Single(dt) => vec![dt.with_timezone(&Utc)],
                LocalResult::Ambiguous(a, b) => {
                    let mut v = vec![a.with_timezone(&Utc), b.with_timezone(&Utc)];
                    v.sort();
                    v
                }
                LocalResult::None => Vec::new(),
            },
            Self::Local => match Local.from_local_datetime(&naive) {
                LocalResult::Single(dt) => vec![dt.with_timezone(&Utc)],
                LocalResult::Ambiguous(a, b) => {
                    let mut v = vec![a.with_timezone(&Utc), b.with_timezone(&Utc)];
                    v.sort();
                    v
                }
                LocalResult::None => Vec::new(),
            },
            Self::Tzif(tz) => tz.local_to_utc_candidates(naive),
        }
    }
}

fn parse_fixed_offset(raw: &str) -> Option<FixedOffset> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let (sign, rest) = if let Some(r) = s.strip_prefix('+') {
        (1i32, r)
    } else if let Some(r) = s.strip_prefix('-') {
        (-1i32, r)
    } else {
        return None;
    };
    let (hh_str, mm_str) = if let Some((h, m)) = rest.split_once(':') {
        (h, m)
    } else if rest.len() == 4 && rest.bytes().all(|b| b.is_ascii_digit()) {
        (&rest[..2], &rest[2..])
    } else if (1..=2).contains(&rest.len()) && rest.bytes().all(|b| b.is_ascii_digit()) {
        (rest, "0")
    } else {
        return None;
    };
    let hh: i32 = hh_str.parse().ok()?;
    let mm: i32 = mm_str.parse().ok()?;
    if !(0..=14).contains(&hh) || !(0..=59).contains(&mm) || (hh == 14 && mm > 0) {
        return None;
    }
    let secs = sign * (hh * 3600 + mm * 60);
    FixedOffset::east_opt(secs)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    minutes: u64,
    hours: u32,
    days_of_month: u32,
    dom_wildcard: bool,
    months: u16,
    days_of_week: u8,
    dow_wildcard: bool,
}

impl CronSchedule {
    pub fn parse(raw: &str) -> FedResult<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(FedError::BadRequest(
                "Cron expression cannot be empty".into(),
            ));
        }
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@yearly" | "@annually" => "0 0 1 1 *",
            "@monthly" => "0 0 1 * *",
            "@weekly" => "0 0 * * 0",
            "@daily" | "@midnight" => "0 0 * * *",
            "@hourly" => "0 * * * *",
            _ => trimmed,
        };
        let fields: Vec<&str> = expanded.split_ascii_whitespace().collect();
        if fields.len() != 5 {
            return Err(FedError::BadRequest(format!(
                "Invalid cron expression '{trimmed}': expected 5 fields (minute hour day-of-month month day-of-week) or @hourly/@daily/@weekly/@monthly/@yearly"
            )));
        }

        let minutes = parse_cron_field(fields[0], 0, 59, CronFieldKind::Minute)?;
        let hours = parse_cron_field(fields[1], 0, 23, CronFieldKind::Hour)? as u32;
        let dom_wildcard = fields[2] == "*";
        let days_of_month = parse_cron_field(fields[2], 1, 31, CronFieldKind::DayOfMonth)? as u32;
        let months = parse_cron_field(fields[3], 1, 12, CronFieldKind::Month)? as u16;
        let dow_wildcard = fields[4] == "*";
        let raw_dow = parse_cron_field(fields[4], 0, 7, CronFieldKind::DayOfWeek)?;
        let mut days_of_week = (raw_dow & 0x7f) as u8;
        if (raw_dow & (1 << 7)) != 0 {
            days_of_week |= 1 << 0;
        }

        if minutes == 0 || hours == 0 || days_of_month == 0 || months == 0 || days_of_week == 0 {
            return Err(FedError::BadRequest(format!(
                "Cron expression '{trimmed}' selects an empty schedule"
            )));
        }
        // Reject impossible static month+day combinations such as `0 0 31 2 *` or `0 0 31 4 *`.
        if !dom_wildcard && dow_wildcard && !has_any_reachable_month_day(months, days_of_month) {
            return Err(FedError::BadRequest(format!(
                "Cron expression '{trimmed}' specifies a day-of-month that never occurs in the selected month(s)"
            )));
        }

        Ok(Self {
            minutes,
            hours,
            days_of_month,
            dom_wildcard,
            months,
            days_of_week,
            dow_wildcard,
        })
    }

    /// Compute the next fire timestamp strictly after `after`.
    pub fn next_after(&self, after: DateTime<Utc>, tz: &CronTimezone) -> Option<DateTime<Utc>> {
        let start_ts = (after.timestamp().div_euclid(60) + 1) * 60;
        let start_utc = DateTime::from_timestamp(start_ts, 0)?;
        let start_local_date = tz.utc_to_local_naive(start_utc).date();
        // Start 1 day prior in local civil time to handle negative-offset / DST fold edge cases,
        // filtering strictly on `candidate_utc >= start_utc`.
        let mut date = start_local_date.pred_opt().unwrap_or(start_local_date);
        let max_year = start_local_date.year() + 28;

        while date.year() <= max_year {
            let month = date.month();
            if (self.months & (1u16 << month)) == 0 {
                date = if month == 12 {
                    NaiveDate::from_ymd_opt(date.year() + 1, 1, 1)?
                } else {
                    NaiveDate::from_ymd_opt(date.year(), month + 1, 1)?
                };
                continue;
            }

            let dom_ok = (self.days_of_month & (1u32 << date.day())) != 0;
            let dow_bit = date.weekday().num_days_from_sunday();
            let dow_ok = (self.days_of_week & (1u8 << dow_bit)) != 0;
            let day_matches = if self.dom_wildcard && self.dow_wildcard {
                true
            } else if self.dom_wildcard {
                dow_ok
            } else if self.dow_wildcard {
                dom_ok
            } else {
                dom_ok || dow_ok
            };

            if day_matches {
                let mut best_on_day: Option<DateTime<Utc>> = None;
                let mut hours_mask = self.hours;
                while hours_mask != 0 {
                    let h = hours_mask.trailing_zeros();
                    hours_mask &= hours_mask - 1;

                    let mut mins_mask = self.minutes;
                    while mins_mask != 0 {
                        let m = mins_mask.trailing_zeros();
                        mins_mask &= mins_mask - 1;

                        if let Some(naive) = date.and_hms_opt(h, m, 0) {
                            for cand in tz.local_to_utc_candidates(naive) {
                                if cand >= start_utc {
                                    best_on_day = Some(match best_on_day {
                                        Some(prev) if prev <= cand => prev,
                                        _ => cand,
                                    });
                                    break;
                                }
                            }
                        }
                    }
                }
                if let Some(found) = best_on_day {
                    return Some(found);
                }
            }

            date = date.succ_opt()?;
        }
        None
    }
}

fn has_any_reachable_month_day(months: u16, dom: u32) -> bool {
    const MAX_DAYS_PER_MONTH: [u32; 13] = [0, 31, 29, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    for (m, &max_d) in MAX_DAYS_PER_MONTH.iter().enumerate().skip(1) {
        if (months & (1u16 << m)) != 0 {
            for d in 1..=max_d {
                if (dom & (1u32 << d)) != 0 {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Clone, Copy)]
enum CronFieldKind {
    Minute,
    Hour,
    DayOfMonth,
    Month,
    DayOfWeek,
}

impl CronFieldKind {
    fn label(self) -> &'static str {
        match self {
            Self::Minute => "minute",
            Self::Hour => "hour",
            Self::DayOfMonth => "day-of-month",
            Self::Month => "month",
            Self::DayOfWeek => "day-of-week",
        }
    }
}

fn parse_cron_atom(token: &str, kind: CronFieldKind) -> Option<u32> {
    if let Ok(n) = token.parse::<u32>() {
        return Some(n);
    }
    let upper = token.to_ascii_uppercase();
    match kind {
        CronFieldKind::Month => match upper.as_str() {
            "JAN" => Some(1),
            "FEB" => Some(2),
            "MAR" => Some(3),
            "APR" => Some(4),
            "MAY" => Some(5),
            "JUN" => Some(6),
            "JUL" => Some(7),
            "AUG" => Some(8),
            "SEP" => Some(9),
            "OCT" => Some(10),
            "NOV" => Some(11),
            "DEC" => Some(12),
            _ => None,
        },
        CronFieldKind::DayOfWeek => match upper.as_str() {
            "SUN" => Some(0),
            "MON" => Some(1),
            "TUE" => Some(2),
            "WED" => Some(3),
            "THU" => Some(4),
            "FRI" => Some(5),
            "SAT" => Some(6),
            _ => None,
        },
        _ => None,
    }
}

fn parse_cron_field(raw: &str, min: u32, max: u32, kind: CronFieldKind) -> FedResult<u64> {
    let mut mask = 0u64;
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(FedError::BadRequest(format!(
                "Empty list item in cron {} field '{raw}'",
                kind.label()
            )));
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                let st: u32 = s.parse().map_err(|_| {
                    FedError::BadRequest(format!(
                        "Invalid step '/{s}' in cron {} field '{raw}'",
                        kind.label()
                    ))
                })?;
                if st == 0 {
                    return Err(FedError::BadRequest(format!(
                        "Step cannot be 0 in cron {} field '{raw}'",
                        kind.label()
                    )));
                }
                (r, Some(st))
            }
            None => (part, None),
        };

        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a_raw, b_raw)) = range_part.split_once('-') {
            let a = parse_cron_atom(a_raw, kind).ok_or_else(|| {
                FedError::BadRequest(format!(
                    "Invalid value '{a_raw}' in cron {} field '{raw}'",
                    kind.label()
                ))
            })?;
            let b = parse_cron_atom(b_raw, kind).ok_or_else(|| {
                FedError::BadRequest(format!(
                    "Invalid value '{b_raw}' in cron {} field '{raw}'",
                    kind.label()
                ))
            })?;
            if a < min || b > max || a > b {
                return Err(FedError::BadRequest(format!(
                    "Out-of-bounds range '{a_raw}-{b_raw}' in cron {} field (allowed {min}..={max})",
                    kind.label()
                )));
            }
            (a, b)
        } else {
            let val = parse_cron_atom(range_part, kind).ok_or_else(|| {
                FedError::BadRequest(format!(
                    "Invalid value '{range_part}' in cron {} field '{raw}'",
                    kind.label()
                ))
            })?;
            if val < min || val > max {
                return Err(FedError::BadRequest(format!(
                    "Value '{val}' out of range in cron {} field (allowed {min}..={max})",
                    kind.label()
                )));
            }
            if step.is_some() {
                (val, max)
            } else {
                (val, val)
            }
        };

        let step_val = step.unwrap_or(1);
        let mut cur = start;
        while cur <= end {
            mask |= 1u64 << cur;
            match cur.checked_add(step_val) {
                Some(next) => cur = next,
                None => break,
            }
        }
    }
    Ok(mask)
}

// ============================================================================
// JSON Path Helper & Template Renderer
// ============================================================================

/// Extract a nested JSON value using dot/bracket notation (e.g. `data.items.0.status` or `$.items[0].id`).
pub fn extract_json_path<'a>(root: &'a Value, raw_path: &str) -> Option<&'a Value> {
    let trimmed = raw_path.trim();
    let stripped = trimmed
        .strip_prefix("$.")
        .or_else(|| trimmed.strip_prefix('$'))
        .unwrap_or(trimmed)
        .trim_matches('.');
    if stripped.is_empty() {
        return Some(root);
    }

    let mut current = root;
    for dot_seg in stripped.split('.') {
        if dot_seg.is_empty() {
            continue;
        }
        let mut rem = dot_seg;
        while !rem.is_empty() {
            if let Some(bracket_idx) = rem.find('[') {
                if bracket_idx > 0 {
                    let key = &rem[..bracket_idx];
                    current = step_json_segment(current, key)?;
                }
                let after_open = &rem[bracket_idx + 1..];
                let close_idx = after_open.find(']')?;
                let inner = after_open[..close_idx]
                    .trim()
                    .trim_matches('"')
                    .trim_matches('\'');
                current = step_json_segment(current, inner)?;
                rem = &after_open[close_idx + 1..];
            } else {
                current = step_json_segment(current, rem)?;
                break;
            }
        }
    }
    Some(current)
}

fn step_json_segment<'a>(val: &'a Value, seg: &str) -> Option<&'a Value> {
    match val {
        Value::Object(map) => map.get(seg),
        Value::Array(arr) => {
            let idx: usize = seg.parse().ok()?;
            arr.get(idx)
        }
        _ => None,
    }
}

fn json_value_to_match_string(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        Value::Array(_) | Value::Object(_) => serde_json::to_string(val).unwrap_or_default(),
    }
}

fn is_json_value_truthy(val: &Value) -> bool {
    match val {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.trim().is_empty(),
        Value::Array(a) => !a.is_empty(),
        Value::Object(o) => !o.is_empty(),
    }
}

struct PromptTemplateVars<'a> {
    job_name: &'a str,
    timestamp_iso: &'a str,
    url: &'a str,
    http_status: Option<u16>,
    content_type: &'a str,
    response_body: &'a str,
    matched_value: &'a str,
}

fn render_template_str(template: &str, vars: &PromptTemplateVars<'_>) -> String {
    let status_str = vars
        .http_status
        .map(|s| s.to_string())
        .unwrap_or_default();
    template
        .replace("{{job_name}}", vars.job_name)
        .replace("{{timestamp}}", vars.timestamp_iso)
        .replace("{{url}}", vars.url)
        .replace("{{status}}", &status_str)
        .replace("{{content_type}}", vars.content_type)
        .replace("{{matched_value}}", vars.matched_value)
        .replace("{{response}}", vars.response_body)
        .replace("{{body}}", vars.response_body)
}

fn build_rendered_prompt(
    template: &str,
    trigger_kind: &str,
    vars: &PromptTemplateVars<'_>,
) -> String {
    let has_body_placeholder =
        template.contains("{{response}}") || template.contains("{{body}}");
    let mut rendered = render_template_str(template, vars);
    if trigger_kind == "url_poll" && !has_body_placeholder && !vars.response_body.is_empty() {
        let status_label = vars
            .http_status
            .map(|s| format!("HTTP {s}"))
            .unwrap_or_else(|| "HTTP 200".to_owned());
        rendered.push_str(&format!(
            "\n\n---\n**[Polled URL Event]**\n- **Job:** {}\n- **URL:** `{}` ({})\n- **Timestamp:** `{}`\n\n```\n{}\n```",
            vars.job_name,
            vars.url,
            status_label,
            vars.timestamp_iso,
            vars.response_body
        ));
    }
    rendered
}

// ============================================================================
// DTOs & Requests
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronjobDto {
    pub id: String,
    pub site_id: String,
    pub owner_address: String,
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub trigger_kind: String,
    pub cron_expr: String,
    pub timezone: String,
    pub interval_secs: i64,
    pub target_mode: String,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    pub thread_title_template: String,
    pub agent_address: Option<String>,
    pub prompt_template: String,
    pub poll_url: String,
    pub poll_method: String,
    pub poll_headers: BTreeMap<String, String>,
    pub poll_body: String,
    pub poll_timeout_secs: i64,
    pub poll_condition: String,
    pub poll_match_pattern: String,
    pub poll_json_path: String,
    pub poll_fire_on_initial: bool,
    pub next_run_at: Option<String>,
    pub running: bool,
    pub last_run_at: Option<String>,
    pub last_triggered_at: Option<String>,
    pub last_status: String,
    pub last_error: Option<String>,
    pub last_thread_id: Option<String>,
    pub last_http_status: Option<i64>,
    pub last_response_preview: Option<String>,
    pub run_count: i64,
    pub trigger_count: i64,
    pub consecutive_failures: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronjobRunDto {
    pub id: String,
    pub job_id: String,
    pub trigger_source: String,
    pub outcome: String,
    pub started_at: String,
    pub finished_at: String,
    pub duration_ms: i64,
    pub thread_id: Option<String>,
    pub post_seq: Option<i64>,
    pub http_status: Option<i64>,
    pub response_sha256: Option<String>,
    pub response_preview: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronjobDetailDto {
    pub job: CronjobDto,
    pub runs: Vec<CronjobRunDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CronjobRunNowResponse {
    pub job: CronjobDto,
    pub run: CronjobRunDto,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCronjobReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_cron_kind")]
    pub trigger_kind: String,
    #[serde(default)]
    pub cron_expr: String,
    #[serde(default = "default_utc_tz")]
    pub timezone: String,
    #[serde(default = "default_interval_secs")]
    pub interval_secs: i64,
    #[serde(default = "default_target_mode")]
    pub target_mode: String,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    #[serde(default)]
    pub thread_title_template: String,
    pub agent_address: Option<String>,
    pub prompt_template: String,
    #[serde(default)]
    pub poll_url: String,
    #[serde(default = "default_poll_method")]
    pub poll_method: String,
    #[serde(default)]
    pub poll_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub poll_body: String,
    #[serde(default = "default_poll_timeout")]
    pub poll_timeout_secs: i64,
    #[serde(default = "default_poll_condition")]
    pub poll_condition: String,
    #[serde(default)]
    pub poll_match_pattern: String,
    #[serde(default)]
    pub poll_json_path: String,
    #[serde(default)]
    pub poll_fire_on_initial: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCronjobReq {
    pub name: Option<String>,
    pub description: Option<String>,
    pub enabled: Option<bool>,
    pub trigger_kind: Option<String>,
    pub cron_expr: Option<String>,
    pub timezone: Option<String>,
    pub interval_secs: Option<i64>,
    pub target_mode: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub thread_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub project_id: Option<Option<String>>,
    pub thread_title_template: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub agent_address: Option<Option<String>>,
    pub prompt_template: Option<String>,
    pub poll_url: Option<String>,
    pub poll_method: Option<String>,
    pub poll_headers: Option<BTreeMap<String, String>>,
    pub poll_body: Option<String>,
    pub poll_timeout_secs: Option<i64>,
    pub poll_condition: Option<String>,
    pub poll_match_pattern: Option<String>,
    pub poll_json_path: Option<String>,
    pub poll_fire_on_initial: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunCronjobNowReq {
    #[serde(default)]
    pub force_prompt: bool,
}

fn default_true() -> bool {
    true
}
fn default_cron_kind() -> String {
    "cron".to_owned()
}
fn default_utc_tz() -> String {
    "UTC".to_owned()
}
fn default_interval_secs() -> i64 {
    60
}
fn default_target_mode() -> String {
    "existing_thread".to_owned()
}
fn default_poll_method() -> String {
    "GET".to_owned()
}
fn default_poll_timeout() -> i64 {
    15
}
fn default_poll_condition() -> String {
    "on_change".to_owned()
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone)]
struct CronjobRecord {
    id: String,
    site_id: String,
    owner_address: String,
    name: String,
    description: String,
    enabled: bool,
    trigger_kind: String,
    cron_expr: String,
    timezone: String,
    interval_secs: i64,
    target_mode: String,
    thread_id: Option<String>,
    project_id: Option<String>,
    thread_title_template: String,
    agent_address: Option<String>,
    prompt_template: String,
    poll_url: String,
    poll_method: String,
    poll_headers: BTreeMap<String, String>,
    poll_body: String,
    poll_timeout_secs: i64,
    poll_condition: String,
    poll_match_pattern: String,
    poll_json_path: String,
    poll_fire_on_initial: bool,
    next_run_at: Option<i64>,
    running: bool,
    last_run_at: Option<i64>,
    last_triggered_at: Option<i64>,
    last_status: String,
    last_error: Option<String>,
    last_thread_id: Option<String>,
    last_http_status: Option<i64>,
    last_etag: Option<String>,
    last_modified: Option<String>,
    last_body_sha256: Option<String>,
    last_response_preview: Option<String>,
    run_count: i64,
    trigger_count: i64,
    consecutive_failures: i64,
    created_at: String,
    updated_at: String,
}

impl CronjobRecord {
    fn from_row(r: &sqlx::sqlite::SqliteRow) -> Self {
        let headers_raw: String = r.get("poll_headers_json");
        let poll_headers: BTreeMap<String, String> =
            serde_json::from_str(&headers_raw).unwrap_or_default();
        Self {
            id: r.get("id"),
            site_id: r.get("site_id"),
            owner_address: r.get("owner_address"),
            name: r.get("name"),
            description: r.get("description"),
            enabled: r.get::<i64, _>("enabled") != 0,
            trigger_kind: r.get("trigger_kind"),
            cron_expr: r.get("cron_expr"),
            timezone: r.get("timezone"),
            interval_secs: r.get("interval_secs"),
            target_mode: r.get("target_mode"),
            thread_id: r.get("thread_id"),
            project_id: r.get("project_id"),
            thread_title_template: r.get("thread_title_template"),
            agent_address: r.get("agent_address"),
            prompt_template: r.get("prompt_template"),
            poll_url: r.get("poll_url"),
            poll_method: r.get("poll_method"),
            poll_headers,
            poll_body: r.get("poll_body"),
            poll_timeout_secs: r.get("poll_timeout_secs"),
            poll_condition: r.get("poll_condition"),
            poll_match_pattern: r.get("poll_match_pattern"),
            poll_json_path: r.get("poll_json_path"),
            poll_fire_on_initial: r.get::<i64, _>("poll_fire_on_initial") != 0,
            next_run_at: r.get("next_run_at"),
            running: r.get::<i64, _>("running") != 0,
            last_run_at: r.get("last_run_at"),
            last_triggered_at: r.get("last_triggered_at"),
            last_status: r.get("last_status"),
            last_error: r.get("last_error"),
            last_thread_id: r.get("last_thread_id"),
            last_http_status: r.get("last_http_status"),
            last_etag: r.get("last_etag"),
            last_modified: r.get("last_modified"),
            last_body_sha256: r.get("last_body_sha256"),
            last_response_preview: r.get("last_response_preview"),
            run_count: r.get("run_count"),
            trigger_count: r.get("trigger_count"),
            consecutive_failures: r.get("consecutive_failures"),
            created_at: r.get("created_at"),
            updated_at: r.get("updated_at"),
        }
    }

    fn into_dto(self) -> CronjobDto {
        CronjobDto {
            id: self.id,
            site_id: self.site_id,
            owner_address: self.owner_address,
            name: self.name,
            description: self.description,
            enabled: self.enabled,
            trigger_kind: self.trigger_kind,
            cron_expr: self.cron_expr,
            timezone: self.timezone,
            interval_secs: self.interval_secs,
            target_mode: self.target_mode,
            thread_id: self.thread_id,
            project_id: self.project_id,
            thread_title_template: self.thread_title_template,
            agent_address: self.agent_address,
            prompt_template: self.prompt_template,
            poll_url: self.poll_url,
            poll_method: self.poll_method,
            poll_headers: mask_poll_headers(&self.poll_headers),
            poll_body: self.poll_body,
            poll_timeout_secs: self.poll_timeout_secs,
            poll_condition: self.poll_condition,
            poll_match_pattern: self.poll_match_pattern,
            poll_json_path: self.poll_json_path,
            poll_fire_on_initial: self.poll_fire_on_initial,
            next_run_at: opt_ms_to_iso(self.next_run_at),
            running: self.running,
            last_run_at: opt_ms_to_iso(self.last_run_at),
            last_triggered_at: opt_ms_to_iso(self.last_triggered_at),
            last_status: self.last_status,
            last_error: self.last_error,
            last_thread_id: self.last_thread_id,
            last_http_status: self.last_http_status,
            last_response_preview: self.last_response_preview,
            run_count: self.run_count,
            trigger_count: self.trigger_count,
            consecutive_failures: self.consecutive_failures,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

struct ValidatedCronjobSpec {
    name: String,
    description: String,
    enabled: bool,
    trigger_kind: String,
    cron_expr: String,
    timezone: String,
    interval_secs: i64,
    target_mode: String,
    thread_id: Option<String>,
    project_id: Option<String>,
    thread_title_template: String,
    agent_address: Option<String>,
    prompt_template: String,
    poll_url: String,
    poll_method: String,
    poll_headers: BTreeMap<String, String>,
    poll_body: String,
    poll_timeout_secs: i64,
    poll_condition: String,
    poll_match_pattern: String,
    poll_json_path: String,
    poll_fire_on_initial: bool,
    next_run_at: Option<i64>,
}

fn compute_next_run_at_ms(
    enabled: bool,
    trigger_kind: &str,
    cron_expr: &str,
    timezone: &str,
    interval_secs: i64,
    after: DateTime<Utc>,
) -> FedResult<Option<i64>> {
    if !enabled {
        return Ok(None);
    }
    if trigger_kind == "cron" || !cron_expr.trim().is_empty() {
        let sched = CronSchedule::parse(cron_expr)?;
        let (tz, _) = CronTimezone::parse(timezone)?;
        let next = sched.next_after(after, &tz).ok_or_else(|| {
            FedError::BadRequest(format!(
                "Cron expression '{}' has no upcoming execution within 28 years",
                cron_expr.trim()
            ))
        })?;
        Ok(Some(dt_to_ms(next)))
    } else {
        let clamped = interval_secs.clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);
        Ok(Some(dt_to_ms(after) + clamped * 1000))
    }
}

// ============================================================================
// FederationEngine Cronjob Methods
// ============================================================================

impl FederationEngine {
    pub fn notify_cronjobs(&self) {
        self.cronjob_notify.notify_one();
    }

    pub(crate) async fn recover_cronjobs_on_startup_tx(
        &self,
        tx: &mut SqliteConnection,
        now: DateTime<Utc>,
    ) -> FedResult<()> {
        sqlx::query(
            "UPDATE cronjobs
             SET running = 0, running_since = NULL
             WHERE site_id = $1 AND running <> 0",
        )
        .bind(self.site_id())
        .execute(&mut *tx)
        .await?;

        let rows = sqlx::query(
            "SELECT id, trigger_kind, cron_expr, timezone, interval_secs, next_run_at
             FROM cronjobs
             WHERE site_id = $1 AND enabled = 1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        let now_ms = dt_to_ms(now);
        for row in rows {
            let id: String = row.get(0);
            let trigger_kind: String = row.get(1);
            let cron_expr: String = row.get(2);
            let timezone: String = row.get(3);
            let interval_secs: i64 = row.get(4);
            let next_run_at: Option<i64> = row.get(5);
            if next_run_at.is_none() || next_run_at.is_some_and(|t| t < now_ms - 60_000) {
                if let Ok(Some(next_ms)) = compute_next_run_at_ms(
                    true,
                    &trigger_kind,
                    &cron_expr,
                    &timezone,
                    interval_secs,
                    now,
                ) {
                    sqlx::query(
                        "UPDATE cronjobs SET next_run_at = $2 WHERE site_id = $1 AND id = $3",
                    )
                    .bind(self.site_id())
                    .bind(next_ms)
                    .bind(&id)
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn next_cronjob_due_ms(&self) -> FedResult<Option<i64>> {
        let next: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(next_run_at)
             FROM cronjobs
             WHERE site_id = $1 AND enabled = 1 AND running = 0 AND next_run_at IS NOT NULL",
        )
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;
        Ok(next)
    }

    /// Claim and spawn due cronjobs asynchronously so slow external HTTP polls never block
    /// other due jobs or the scheduler loop.
    pub(crate) async fn dispatch_due_cronjobs(&self, now: DateTime<Utc>) -> FedResult<usize> {
        if self.is_shutting_down() {
            return Ok(0);
        }
        let now_ms = dt_to_ms(now);
        let mut tx = self.db.begin_write().await?;
        // Reclaim any abnormally stuck in-flight marker older than 10 minutes.
        let stale_cutoff = now_ms - 10 * 60 * 1000;
        sqlx::query(
            "UPDATE cronjobs
             SET running = 0, running_since = NULL
             WHERE site_id = $1 AND running = 1 AND running_since IS NOT NULL AND running_since < $2",
        )
        .bind(self.site_id())
        .bind(stale_cutoff)
        .execute(&mut *tx)
        .await?;

        let due_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id
             FROM cronjobs
             WHERE site_id = $1 AND enabled = 1 AND running = 0
               AND next_run_at IS NOT NULL AND next_run_at <= $2
             ORDER BY next_run_at ASC
             LIMIT 16",
        )
        .bind(self.site_id())
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;

        let mut claimed = Vec::with_capacity(due_ids.len());
        for job_id in due_ids {
            let res = sqlx::query(
                "UPDATE cronjobs
                 SET running = 1, running_since = $3
                 WHERE site_id = $1 AND id = $2 AND enabled = 1 AND running = 0",
            )
            .bind(self.site_id())
            .bind(&job_id)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if res.rows_affected() == 1 {
                claimed.push(job_id);
            }
        }
        tx.commit().await?;

        let count = claimed.len();
        for job_id in claimed {
            let engine = self.clone();
            tokio::spawn(async move {
                let _ = engine.execute_claimed_cronjob(&job_id, "scheduled", false).await;
                engine.notify_cronjobs();
            });
        }
        Ok(count)
    }

    async fn load_cronjob_record(&self, job_id: &str) -> FedResult<CronjobRecord> {
        let row = sqlx::query(
            "SELECT * FROM cronjobs WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(job_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Cronjob '{job_id}' not found")))?;
        Ok(CronjobRecord::from_row(&row))
    }

    async fn can_manage_cronjob(&self, actor: &Actor, job: &CronjobRecord) -> FedResult<bool> {
        if !actor.is_human {
            return Ok(false);
        }
        if let Ok(owner_addr) = Address::from_str(&job.owner_address)
            && same_account_id(&owner_addr, &actor.address)
        {
            return Ok(true);
        }
        self.is_site_admin_async(actor).await
    }

    pub async fn list_cronjobs(&self, viewer: &Actor) -> FedResult<Vec<CronjobDto>> {
        if !viewer.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may list cronjobs".into(),
            ));
        }
        let is_admin = self.is_site_admin_async(viewer).await?;
        let rows = sqlx::query(
            "SELECT * FROM cronjobs WHERE site_id = $1 ORDER BY created_at DESC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut out = Vec::new();
        for row in rows {
            let rec = CronjobRecord::from_row(&row);
            let is_owner = Address::from_str(&rec.owner_address)
                .is_ok_and(|o| same_account_id(&o, &viewer.address));
            if is_owner || is_admin {
                out.push(rec.into_dto());
            }
        }
        Ok(out)
    }

    pub async fn get_cronjob_detail(
        &self,
        viewer: &Actor,
        job_id: &str,
    ) -> FedResult<CronjobDetailDto> {
        let rec = self.load_cronjob_record(job_id).await?;
        if !self.can_manage_cronjob(viewer, &rec).await? {
            return Err(FedError::Forbidden(
                "Not authorized to view this cronjob".into(),
            ));
        }
        let runs = self.list_cronjob_runs_internal(job_id).await?;
        Ok(CronjobDetailDto {
            job: rec.into_dto(),
            runs,
        })
    }

    async fn list_cronjob_runs_internal(&self, job_id: &str) -> FedResult<Vec<CronjobRunDto>> {
        let rows = sqlx::query(
            "SELECT id, job_id, trigger_source, outcome, started_at, finished_at, duration_ms,
                    thread_id, post_seq, http_status, response_sha256, response_preview, detail
             FROM cronjob_runs
             WHERE site_id = $1 AND job_id = $2
             ORDER BY started_at DESC
             LIMIT 50",
        )
        .bind(self.site_id())
        .bind(job_id)
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| CronjobRunDto {
                id: r.get(0),
                job_id: r.get(1),
                trigger_source: r.get(2),
                outcome: r.get(3),
                started_at: r.get(4),
                finished_at: r.get(5),
                duration_ms: r.get(6),
                thread_id: r.get(7),
                post_seq: r.get(8),
                http_status: r.get(9),
                response_sha256: r.get(10),
                response_preview: r.get(11),
                detail: r.get(12),
            })
            .collect())
    }

    async fn validate_cronjob_spec(
        &self,
        owner: &Actor,
        existing_headers: Option<&BTreeMap<String, String>>,
        req: CreateCronjobReq,
    ) -> FedResult<ValidatedCronjobSpec> {
        let name = req.name.trim().to_owned();
        if name.is_empty() || name.len() > 128 {
            return Err(FedError::BadRequest(
                "Cronjob name must be 1..=128 characters".into(),
            ));
        }
        let description = req.description.trim().to_owned();
        let prompt_template = req.prompt_template.trim().to_owned();
        if prompt_template.is_empty() {
            return Err(FedError::BadRequest(
                "Prompt template cannot be empty".into(),
            ));
        }

        let trigger_kind = req.trigger_kind.trim().to_ascii_lowercase();
        if !matches!(trigger_kind.as_str(), "cron" | "url_poll") {
            return Err(FedError::BadRequest(format!(
                "Invalid triggerKind '{}': expected 'cron' or 'url_poll'",
                req.trigger_kind
            )));
        }

        let (_, canonical_tz) = CronTimezone::parse(&req.timezone)?;
        let cron_expr = req.cron_expr.trim().to_owned();
        if trigger_kind == "cron" {
            CronSchedule::parse(&cron_expr)?;
        } else if !cron_expr.is_empty() {
            CronSchedule::parse(&cron_expr)?;
        }

        let interval_secs = req.interval_secs;
        if trigger_kind == "url_poll"
            && cron_expr.is_empty()
            && !(MIN_POLL_INTERVAL_SECS..=MAX_POLL_INTERVAL_SECS).contains(&interval_secs)
        {
            return Err(FedError::BadRequest(format!(
                "Poll intervalSecs must be between {MIN_POLL_INTERVAL_SECS} and {MAX_POLL_INTERVAL_SECS} seconds"
            )));
        }
        let normalized_interval =
            interval_secs.clamp(MIN_POLL_INTERVAL_SECS, MAX_POLL_INTERVAL_SECS);

        let target_mode = req.target_mode.trim().to_ascii_lowercase();
        if !matches!(target_mode.as_str(), "existing_thread" | "new_thread") {
            return Err(FedError::BadRequest(format!(
                "Invalid targetMode '{}': expected 'existing_thread' or 'new_thread'",
                req.target_mode
            )));
        }

        let mut thread_id = req
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let mut project_id = req
            .project_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if target_mode == "existing_thread" {
            let tid = thread_id.as_deref().ok_or_else(|| {
                FedError::BadRequest(
                    "threadId is required when targetMode is 'existing_thread'".into(),
                )
            })?;
            let (_lid, tref) = self.resolve_thread_ref(tid).await?;
            let mut conn = self.db.pool().acquire().await?;
            let role = self.get_actor_thread_role_tx(&mut conn, &tref, owner).await?;
            match role {
                Some((_, r)) if r.can_talk() => {}
                _ => {
                    return Err(FedError::Forbidden(
                        "Cronjob owner lacks active talk permission on target thread".into(),
                    ));
                }
            }
            project_id = None;
        } else {
            thread_id = None;
            if let Some(ref pid) = project_id {
                let mut conn = self.db.pool().acquire().await?;
                let proj_exists: Option<i64> = sqlx::query_scalar(
                    "SELECT 1 FROM projects WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(pid)
                .fetch_optional(&mut *conn)
                .await?;
                if proj_exists.is_none() {
                    return Err(FedError::NotFound(format!("Project '{pid}' not found")));
                }
            }
        }

        let agent_address = match req
            .agent_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw_agent) => {
                let resolved = self.resolve_local_active_agent_address(raw_agent).await?;
                self.validate_cronjob_agent_thread_scope(
                    &resolved,
                    &target_mode,
                    thread_id.as_deref(),
                )
                .await?;
                Some(resolved)
            }
            None => None,
        };

        let mut poll_url = req.poll_url.trim().to_owned();
        let poll_method = req.poll_method.trim().to_ascii_uppercase();
        if !matches!(poll_method.as_str(), "GET" | "POST") {
            return Err(FedError::BadRequest(format!(
                "Invalid pollMethod '{}': expected 'GET' or 'POST'",
                req.poll_method
            )));
        }
        let poll_condition = req.poll_condition.trim().to_ascii_lowercase();
        if !matches!(
            poll_condition.as_str(),
            "on_change" | "non_empty_2xx" | "contains" | "json_match"
        ) {
            return Err(FedError::BadRequest(format!(
                "Invalid pollCondition '{}': expected 'on_change', 'non_empty_2xx', 'contains', or 'json_match'",
                req.poll_condition
            )));
        }
        let poll_timeout_secs = req.poll_timeout_secs.clamp(1, 120);
        let poll_match_pattern = req.poll_match_pattern.clone();
        let poll_json_path = req.poll_json_path.trim().to_owned();
        let empty_map = BTreeMap::new();
        let poll_headers =
            merge_updated_poll_headers(existing_headers.unwrap_or(&empty_map), &req.poll_headers)?;

        if trigger_kind == "url_poll" {
            if poll_url.is_empty() {
                return Err(FedError::BadRequest(
                    "pollUrl is required when triggerKind is 'url_poll'".into(),
                ));
            }
            let parsed_url = reqwest::Url::parse(&poll_url).map_err(|e| {
                FedError::BadRequest(format!("Invalid pollUrl '{poll_url}': {e}"))
            })?;
            if !matches!(parsed_url.scheme(), "http" | "https") || parsed_url.host_str().is_none()
            {
                return Err(FedError::BadRequest(
                    "pollUrl must be a valid http:// or https:// URL".into(),
                ));
            }
            poll_url = parsed_url.to_string();
            if poll_condition == "contains" && poll_match_pattern.trim().is_empty() {
                return Err(FedError::BadRequest(
                    "pollMatchPattern is required when pollCondition is 'contains'".into(),
                ));
            }
            if poll_condition == "json_match" && poll_json_path.is_empty() {
                return Err(FedError::BadRequest(
                    "pollJsonPath is required when pollCondition is 'json_match'".into(),
                ));
            }
        }

        let next_run_at = compute_next_run_at_ms(
            req.enabled,
            &trigger_kind,
            &cron_expr,
            &canonical_tz,
            normalized_interval,
            Utc::now(),
        )?;

        Ok(ValidatedCronjobSpec {
            name,
            description,
            enabled: req.enabled,
            trigger_kind,
            cron_expr,
            timezone: canonical_tz,
            interval_secs: normalized_interval,
            target_mode,
            thread_id,
            project_id,
            thread_title_template: req.thread_title_template.trim().to_owned(),
            agent_address,
            prompt_template,
            poll_url,
            poll_method,
            poll_headers,
            poll_body: req.poll_body,
            poll_timeout_secs,
            poll_condition,
            poll_match_pattern,
            poll_json_path,
            poll_fire_on_initial: req.poll_fire_on_initial,
            next_run_at,
        })
    }

    pub async fn create_cronjob(
        &self,
        actor: &Actor,
        req: CreateCronjobReq,
    ) -> FedResult<CronjobDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may create cronjobs".into(),
            ));
        }
        let spec = self.validate_cronjob_spec(actor, None, req).await?;
        let id = format!("cj-{}", Uuid::new_v4().simple());
        let owner_address = actor.address.as_canonical();
        let created_at = now_iso();
        let headers_json = to_json(&spec.poll_headers)?;

        sqlx::query(
            "INSERT INTO cronjobs (
                id, site_id, owner_address, name, description, enabled,
                trigger_kind, cron_expr, timezone, interval_secs,
                target_mode, thread_id, project_id, thread_title_template,
                agent_address, prompt_template,
                poll_url, poll_method, poll_headers_json, poll_body, poll_timeout_secs,
                poll_condition, poll_match_pattern, poll_json_path, poll_fire_on_initial,
                next_run_at, created_at, updated_at
             ) VALUES (
                $1, $2, $3, $4, $5, $6,
                $7, $8, $9, $10,
                $11, $12, $13, $14,
                $15, $16,
                $17, $18, $19, $20, $21,
                $22, $23, $24, $25,
                $26, $27, $27
             )",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&owner_address)
        .bind(&spec.name)
        .bind(&spec.description)
        .bind(i64::from(spec.enabled))
        .bind(&spec.trigger_kind)
        .bind(&spec.cron_expr)
        .bind(&spec.timezone)
        .bind(spec.interval_secs)
        .bind(&spec.target_mode)
        .bind(&spec.thread_id)
        .bind(&spec.project_id)
        .bind(&spec.thread_title_template)
        .bind(&spec.agent_address)
        .bind(&spec.prompt_template)
        .bind(&spec.poll_url)
        .bind(&spec.poll_method)
        .bind(&headers_json)
        .bind(&spec.poll_body)
        .bind(spec.poll_timeout_secs)
        .bind(&spec.poll_condition)
        .bind(&spec.poll_match_pattern)
        .bind(&spec.poll_json_path)
        .bind(i64::from(spec.poll_fire_on_initial))
        .bind(spec.next_run_at)
        .bind(&created_at)
        .execute(self.db.pool())
        .await?;

        self.notify_cronjobs();
        let dto = self.load_cronjob_record(&id).await?.into_dto();
        self.publish_studio_event_with_audience(
            "cronjob_updated",
            dto.thread_id.as_deref(),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
            crate::federation::EventAudience::users_or_admin(vec![dto.owner_address.clone()]),
        );
        Ok(dto)
    }

    pub async fn update_cronjob(
        &self,
        actor: &Actor,
        job_id: &str,
        req: UpdateCronjobReq,
    ) -> FedResult<CronjobDto> {
        let existing = self.load_cronjob_record(job_id).await?;
        if !self.can_manage_cronjob(actor, &existing).await? {
            return Err(FedError::Forbidden(
                "Not authorized to update this cronjob".into(),
            ));
        }

        let owner_actor = self
            .load_active_human_actor(&existing.owner_address)
            .await
            .unwrap_or_else(|_| actor.clone());

        let merged_req = CreateCronjobReq {
            name: req.name.unwrap_or_else(|| existing.name.clone()),
            description: req
                .description
                .unwrap_or_else(|| existing.description.clone()),
            enabled: req.enabled.unwrap_or(existing.enabled),
            trigger_kind: req
                .trigger_kind
                .unwrap_or_else(|| existing.trigger_kind.clone()),
            cron_expr: req.cron_expr.unwrap_or_else(|| existing.cron_expr.clone()),
            timezone: req.timezone.unwrap_or_else(|| existing.timezone.clone()),
            interval_secs: req.interval_secs.unwrap_or(existing.interval_secs),
            target_mode: req
                .target_mode
                .unwrap_or_else(|| existing.target_mode.clone()),
            thread_id: match req.thread_id {
                Some(v) => v,
                None => existing.thread_id.clone(),
            },
            project_id: match req.project_id {
                Some(v) => v,
                None => existing.project_id.clone(),
            },
            thread_title_template: req
                .thread_title_template
                .unwrap_or_else(|| existing.thread_title_template.clone()),
            agent_address: match req.agent_address {
                Some(v) => v,
                None => existing.agent_address.clone(),
            },
            prompt_template: req
                .prompt_template
                .unwrap_or_else(|| existing.prompt_template.clone()),
            poll_url: req.poll_url.unwrap_or_else(|| existing.poll_url.clone()),
            poll_method: req
                .poll_method
                .unwrap_or_else(|| existing.poll_method.clone()),
            poll_headers: req
                .poll_headers
                .unwrap_or_else(|| existing.poll_headers.clone()),
            poll_body: req.poll_body.unwrap_or_else(|| existing.poll_body.clone()),
            poll_timeout_secs: req.poll_timeout_secs.unwrap_or(existing.poll_timeout_secs),
            poll_condition: req
                .poll_condition
                .unwrap_or_else(|| existing.poll_condition.clone()),
            poll_match_pattern: req
                .poll_match_pattern
                .unwrap_or_else(|| existing.poll_match_pattern.clone()),
            poll_json_path: req
                .poll_json_path
                .unwrap_or_else(|| existing.poll_json_path.clone()),
            poll_fire_on_initial: req
                .poll_fire_on_initial
                .unwrap_or(existing.poll_fire_on_initial),
        };

        let spec = self
            .validate_cronjob_spec(&owner_actor, Some(&existing.poll_headers), merged_req)
            .await?;
        let url_changed = spec.poll_url != existing.poll_url;
        let updated_at = now_iso();
        let headers_json = to_json(&spec.poll_headers)?;

        sqlx::query(
            "UPDATE cronjobs
             SET name = $3,
                 description = $4,
                 enabled = $5,
                 trigger_kind = $6,
                 cron_expr = $7,
                 timezone = $8,
                 interval_secs = $9,
                 target_mode = $10,
                 thread_id = $11,
                 project_id = $12,
                 thread_title_template = $13,
                 agent_address = $14,
                 prompt_template = $15,
                 poll_url = $16,
                 poll_method = $17,
                 poll_headers_json = $18,
                 poll_body = $19,
                 poll_timeout_secs = $20,
                 poll_condition = $21,
                 poll_match_pattern = $22,
                 poll_json_path = $23,
                 poll_fire_on_initial = $24,
                 next_run_at = $25,
                 last_etag = CASE WHEN $26 THEN NULL ELSE last_etag END,
                 last_modified = CASE WHEN $26 THEN NULL ELSE last_modified END,
                 last_body_sha256 = CASE WHEN $26 THEN NULL ELSE last_body_sha256 END,
                 updated_at = $27
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(job_id)
        .bind(&spec.name)
        .bind(&spec.description)
        .bind(i64::from(spec.enabled))
        .bind(&spec.trigger_kind)
        .bind(&spec.cron_expr)
        .bind(&spec.timezone)
        .bind(spec.interval_secs)
        .bind(&spec.target_mode)
        .bind(&spec.thread_id)
        .bind(&spec.project_id)
        .bind(&spec.thread_title_template)
        .bind(&spec.agent_address)
        .bind(&spec.prompt_template)
        .bind(&spec.poll_url)
        .bind(&spec.poll_method)
        .bind(&headers_json)
        .bind(&spec.poll_body)
        .bind(spec.poll_timeout_secs)
        .bind(&spec.poll_condition)
        .bind(&spec.poll_match_pattern)
        .bind(&spec.poll_json_path)
        .bind(i64::from(spec.poll_fire_on_initial))
        .bind(spec.next_run_at)
        .bind(url_changed)
        .bind(&updated_at)
        .execute(self.db.pool())
        .await?;

        self.notify_cronjobs();
        let dto = self.load_cronjob_record(job_id).await?.into_dto();
        self.publish_studio_event_with_audience(
            "cronjob_updated",
            dto.thread_id.as_deref(),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
            crate::federation::EventAudience::users_or_admin(vec![dto.owner_address.clone()]),
        );
        Ok(dto)
    }

    pub async fn delete_cronjob(&self, actor: &Actor, job_id: &str) -> FedResult<Value> {
        let existing = self.load_cronjob_record(job_id).await?;
        if !self.can_manage_cronjob(actor, &existing).await? {
            return Err(FedError::Forbidden(
                "Not authorized to delete this cronjob".into(),
            ));
        }

        sqlx::query("DELETE FROM cronjobs WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(job_id)
            .execute(self.db.pool())
            .await?;

        self.notify_cronjobs();
        self.publish_studio_event_with_audience(
            "cronjob_deleted",
            existing.thread_id.as_deref(),
            existing.project_id.as_deref(),
            &json!({
                "id": job_id,
                "ownerAddress": existing.owner_address,
            }),
            crate::federation::EventAudience::users_or_admin(vec![existing.owner_address.clone()]),
        );
        Ok(json!({ "deleted": true, "id": job_id }))
    }

    pub async fn run_cronjob_now(
        &self,
        actor: &Actor,
        job_id: &str,
        req: RunCronjobNowReq,
    ) -> FedResult<CronjobRunNowResponse> {
        let existing = self.load_cronjob_record(job_id).await?;
        if !self.can_manage_cronjob(actor, &existing).await? {
            return Err(FedError::Forbidden(
                "Not authorized to trigger this cronjob".into(),
            ));
        }

        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        let res = sqlx::query(
            "UPDATE cronjobs
             SET running = 1, running_since = $3
             WHERE site_id = $1 AND id = $2 AND running = 0",
        )
        .bind(self.site_id())
        .bind(job_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if res.rows_affected() == 0 {
            return Err(FedError::conflict(
                "Cronjob is already running; wait for the in-flight execution to complete",
            ));
        }

        let result = self
            .execute_claimed_cronjob(job_id, "manual", req.force_prompt)
            .await;
        self.notify_cronjobs();
        result
    }

    async fn execute_claimed_cronjob(
        &self,
        job_id: &str,
        trigger_source: &str,
        force_prompt: bool,
    ) -> FedResult<CronjobRunNowResponse> {
        let started_dt = Utc::now();
        let started_iso = dt_to_iso(started_dt);
        let started_inst = std::time::Instant::now();

        let job = match self.load_cronjob_record(job_id).await {
            Ok(j) => j,
            Err(err) => {
                let _ = sqlx::query(
                    "UPDATE cronjobs SET running = 0, running_since = NULL WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(job_id)
                .execute(self.db.pool())
                .await;
                return Err(err);
            }
        };

        // Persist a durable occurrence_id BEFORE dispatching so retries reuse the same idempotency key (Finding 14).
        let existing_occ: Option<String> = sqlx::query_scalar(
            "SELECT active_occurrence_id FROM cronjobs WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(job_id)
        .fetch_optional(self.db.pool())
        .await
        .ok()
        .flatten()
        .flatten();
        let occurrence_id = existing_occ
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("occ-{job_id}-{}", Uuid::new_v4().simple()));
        let _ = sqlx::query(
            "UPDATE cronjobs SET active_occurrence_id = $3 WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(job_id)
        .bind(&occurrence_id)
        .execute(self.db.pool())
        .await;

        let outcome_res = self
            .evaluate_and_dispatch_cronjob(&job, started_dt, force_prompt, &occurrence_id)
            .await;

        // Keep active_occurrence_id on uncertain error so retries reuse the same idempotency key (R12).
        if outcome_res.is_ok() {
            let _ = sqlx::query(
                "UPDATE cronjobs SET active_occurrence_id = NULL WHERE site_id = $1 AND id = $2",
            )
            .bind(self.site_id())
            .bind(job_id)
            .execute(self.db.pool())
            .await;
        }

        let finished_dt = Utc::now();
        let finished_ms = dt_to_ms(finished_dt);
        let finished_iso = dt_to_iso(finished_dt);
        let duration_ms = started_inst.elapsed().as_millis() as i64;
        let run_id = occurrence_id.clone();

        let (
            outcome,
            detail,
            thread_id,
            post_seq,
            http_status,
            new_etag,
            new_last_modified,
            new_sha256,
            stored_preview,
            error_opt,
            auto_disable,
        ) = match outcome_res {
            Ok(exec) => (
                exec.outcome,
                exec.detail,
                exec.thread_id,
                exec.post_seq,
                exec.http_status.map(i64::from),
                exec.etag,
                exec.last_modified,
                exec.body_sha256,
                exec.stored_preview,
                None,
                false,
            ),
            Err((err_msg, disable, status_opt, preview_opt)) => (
                "error".to_owned(),
                err_msg.clone(),
                None,
                None,
                status_opt.map(i64::from),
                job.last_etag.clone(),
                job.last_modified.clone(),
                job.last_body_sha256.clone(),
                preview_opt,
                Some(err_msg),
                disable,
            ),
        };

        // Reload current schedule settings in case user edited or disabled while running.
        let latest = self.load_cronjob_record(job_id).await.ok();
        let still_enabled = latest.as_ref().map(|r| r.enabled).unwrap_or(job.enabled) && !auto_disable;
        let next_run_at = if trigger_source == "manual" {
            // Keep existing scheduled next_run_at if still in the future; otherwise advance.
            match latest.as_ref().and_then(|r| r.next_run_at) {
                Some(ms) if still_enabled && ms > finished_ms => Some(ms),
                _ => compute_next_run_at_ms(
                    still_enabled,
                    latest
                        .as_ref()
                        .map(|r| r.trigger_kind.as_str())
                        .unwrap_or(&job.trigger_kind),
                    latest
                        .as_ref()
                        .map(|r| r.cron_expr.as_str())
                        .unwrap_or(&job.cron_expr),
                    latest
                        .as_ref()
                        .map(|r| r.timezone.as_str())
                        .unwrap_or(&job.timezone),
                    latest
                        .as_ref()
                        .map(|r| r.interval_secs)
                        .unwrap_or(job.interval_secs),
                    finished_dt,
                )
                .ok()
                .flatten(),
            }
        } else {
            compute_next_run_at_ms(
                still_enabled,
                latest
                    .as_ref()
                    .map(|r| r.trigger_kind.as_str())
                    .unwrap_or(&job.trigger_kind),
                latest
                    .as_ref()
                    .map(|r| r.cron_expr.as_str())
                    .unwrap_or(&job.cron_expr),
                latest
                    .as_ref()
                    .map(|r| r.timezone.as_str())
                    .unwrap_or(&job.timezone),
                latest
                    .as_ref()
                    .map(|r| r.interval_secs)
                    .unwrap_or(job.interval_secs),
                finished_dt,
            )
            .ok()
            .flatten()
        };

        let is_triggered = outcome == "triggered";
        let is_error = outcome == "error";

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE cronjobs
             SET enabled = $3,
                 running = 0,
                 running_since = NULL,
                 next_run_at = $4,
                 last_run_at = $5,
                 last_triggered_at = CASE WHEN $6 THEN $5 ELSE last_triggered_at END,
                 last_status = $7,
                 last_error = $8,
                 last_thread_id = COALESCE($9, last_thread_id),
                 last_http_status = COALESCE($10, last_http_status),
                 last_etag = $11,
                 last_modified = $12,
                 last_body_sha256 = $13,
                 last_response_preview = COALESCE($14, last_response_preview),
                 run_count = run_count + 1,
                 trigger_count = trigger_count + CASE WHEN $6 THEN 1 ELSE 0 END,
                 consecutive_failures = CASE WHEN $15 THEN consecutive_failures + 1 ELSE 0 END,
                 updated_at = $16
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(job_id)
        .bind(i64::from(still_enabled))
        .bind(next_run_at)
        .bind(finished_ms)
        .bind(is_triggered)
        .bind(&outcome)
        .bind(&error_opt)
        .bind(&thread_id)
        .bind(http_status)
        .bind(&new_etag)
        .bind(&new_last_modified)
        .bind(&new_sha256)
        .bind(&stored_preview)
        .bind(is_error)
        .bind(&finished_iso)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO cronjob_runs (
                id, occurrence_id, job_id, site_id, trigger_source, outcome,
                started_at, finished_at, duration_ms,
                thread_id, post_seq, http_status,
                response_sha256, response_preview, detail
             ) VALUES (
                $1, $1, $2, $3, $4, $5,
                $6, $7, $8,
                $9, $10, $11,
                $12, $13, $14
             )",
        )
        .bind(&run_id)
        .bind(job_id)
        .bind(self.site_id())
        .bind(trigger_source)
        .bind(&outcome)
        .bind(&started_iso)
        .bind(&finished_iso)
        .bind(duration_ms)
        .bind(&thread_id)
        .bind(post_seq)
        .bind(http_status)
        .bind(&new_sha256)
        .bind(&stored_preview)
        .bind(&detail)
        .execute(&mut *tx)
        .await?;

        // Retain bounded run history per job.
        sqlx::query(
            "DELETE FROM cronjob_runs
             WHERE site_id = $1 AND job_id = $2
               AND id NOT IN (
                   SELECT id FROM cronjob_runs
                   WHERE site_id = $1 AND job_id = $2
                   ORDER BY started_at DESC
                   LIMIT $3
               )",
        )
        .bind(self.site_id())
        .bind(job_id)
        .bind(MAX_RUN_HISTORY_PER_JOB)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let updated_dto = self.load_cronjob_record(job_id).await?.into_dto();
        let run_dto = CronjobRunDto {
            id: run_id,
            job_id: job_id.to_owned(),
            trigger_source: trigger_source.to_owned(),
            outcome,
            started_at: started_iso,
            finished_at: finished_iso,
            duration_ms,
            thread_id,
            post_seq,
            http_status,
            response_sha256: new_sha256,
            response_preview: stored_preview,
            detail,
        };

        self.publish_studio_event_with_audience(
            "cronjob_updated",
            updated_dto.thread_id.as_deref(),
            updated_dto.project_id.as_deref(),
            &serde_json::to_value(&updated_dto).unwrap_or(Value::Null),
            crate::federation::EventAudience::users_or_admin(vec![updated_dto.owner_address.clone()]),
        );

        Ok(CronjobRunNowResponse {
            job: updated_dto,
            run: run_dto,
        })
    }

    async fn evaluate_and_dispatch_cronjob(
        &self,
        job: &CronjobRecord,
        started_dt: DateTime<Utc>,
        force_prompt: bool,
        occurrence_id: &str,
    ) -> Result<CronjobExecutionResult, (String, bool, Option<u16>, Option<String>)> {
        let owner_actor = self
            .load_active_human_actor(&job.owner_address)
            .await
            .map_err(|e| (format!("Job owner account unavailable: {e}"), true, None, None))?;

        let timestamp_iso = dt_to_iso(started_dt);

        if job.trigger_kind == "url_poll" {
            let poll = self
                .perform_url_poll(job, force_prompt)
                .await
                .map_err(|(msg, code, prev)| (msg, false, code, prev))?;

            if !poll.should_trigger && !force_prompt {
                return Ok(CronjobExecutionResult {
                    outcome: "polled_noop".to_owned(),
                    detail: poll.reason,
                    thread_id: None,
                    post_seq: None,
                    http_status: Some(poll.status_code),
                    etag: poll.etag,
                    last_modified: poll.last_modified,
                    body_sha256: poll.body_sha256,
                    stored_preview: poll.stored_preview,
                });
            }

            let vars = PromptTemplateVars {
                job_name: &job.name,
                timestamp_iso: &timestamp_iso,
                url: &job.poll_url,
                http_status: Some(poll.status_code),
                content_type: &poll.content_type,
                response_body: &poll.prompt_body,
                matched_value: &poll.matched_value,
            };
            let (tid, seq_opt) = self
                .dispatch_cronjob_prompt(&owner_actor, job, &vars, occurrence_id)
                .await
                .map_err(|e| {
                    (
                        format!("Prompt dispatch failed: {e}"),
                        false,
                        Some(poll.status_code),
                        poll.stored_preview.clone(),
                    )
                })?;

            let detail_msg = match seq_opt {
                Some(seq) => format!("{} -> posted to {tid} (#{seq})", poll.reason),
                None => format!("{} -> queued pending submission to {tid}", poll.reason),
            };
            Ok(CronjobExecutionResult {
                outcome: "triggered".to_owned(),
                detail: detail_msg,
                thread_id: Some(tid),
                post_seq: seq_opt,
                http_status: Some(poll.status_code),
                etag: poll.etag,
                last_modified: poll.last_modified,
                body_sha256: poll.body_sha256,
                stored_preview: poll.stored_preview,
            })
        } else {
            let vars = PromptTemplateVars {
                job_name: &job.name,
                timestamp_iso: &timestamp_iso,
                url: "",
                http_status: None,
                content_type: "",
                response_body: "",
                matched_value: "",
            };
            let (tid, seq_opt) = self
                .dispatch_cronjob_prompt(&owner_actor, job, &vars, occurrence_id)
                .await
                .map_err(|e| (format!("Prompt dispatch failed: {e}"), false, None, None))?;

            let detail_msg = match seq_opt {
                Some(seq) => format!("Scheduled prompt posted to {tid} (#{seq})"),
                None => format!("Scheduled prompt queued pending submission to {tid}"),
            };
            Ok(CronjobExecutionResult {
                outcome: "triggered".to_owned(),
                detail: detail_msg,
                thread_id: Some(tid),
                post_seq: seq_opt,
                http_status: None,
                etag: None,
                last_modified: None,
                body_sha256: None,
                stored_preview: None,
            })
        }
    }

    async fn perform_url_poll(
        &self,
        job: &CronjobRecord,
        force_prompt: bool,
    ) -> Result<UrlPollEvaluation, (String, Option<u16>, Option<String>)> {
        let timeout = Duration::from_secs(job.poll_timeout_secs.clamp(1, 120) as u64);
        let method = if job.poll_method.eq_ignore_ascii_case("POST") {
            reqwest::Method::POST
        } else {
            reqwest::Method::GET
        };

        let mut header_map = HeaderMap::new();
        for (k, v) in &job.poll_headers {
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(k.as_bytes()),
                HeaderValue::from_str(v),
            ) {
                header_map.insert(hn, hv);
            }
        }

        let send_conditional = !force_prompt
            && method == reqwest::Method::GET
            && job.poll_condition == "on_change";
        if send_conditional {
            if !header_map.contains_key(IF_NONE_MATCH)
                && let Some(ref etag) = job.last_etag
                && let Ok(hv) = HeaderValue::from_str(etag)
            {
                header_map.insert(IF_NONE_MATCH, hv);
            }
            if !header_map.contains_key(IF_MODIFIED_SINCE)
                && let Some(ref lm) = job.last_modified
                && let Ok(hv) = HeaderValue::from_str(lm)
            {
                header_map.insert(IF_MODIFIED_SINCE, hv);
            }
        }

        let mut req_builder = self
            .poll_http_client
            .request(method.clone(), &job.poll_url)
            .timeout(timeout)
            .headers(header_map);
        if method == reqwest::Method::POST && !job.poll_body.is_empty() {
            req_builder = req_builder.body(job.poll_body.clone());
        }

        let mut res = req_builder
            .send()
            .await
            .map_err(|e| (format!("Poll request failed: {e}"), None, None))?;

        let status = res.status();
        let status_code = status.as_u16();
        let content_type = res
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_owned();
        let resp_etag = res
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| job.last_etag.clone());
        let resp_last_modified = res
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned)
            .or_else(|| job.last_modified.clone());

        if status == reqwest::StatusCode::NOT_MODIFIED && send_conditional {
            return Ok(UrlPollEvaluation {
                should_trigger: false,
                reason: "HTTP 304 Not Modified".to_owned(),
                status_code,
                content_type,
                etag: resp_etag,
                last_modified: resp_last_modified,
                body_sha256: job.last_body_sha256.clone(),
                prompt_body: String::new(),
                stored_preview: job.last_response_preview.clone(),
                matched_value: String::new(),
            });
        }

        let mut buf = Vec::new();
        let mut body_truncated_at_cap = false;
        while let Some(chunk) = res
            .chunk()
            .await
            .map_err(|e| (format!("Failed reading poll response body: {e}"), Some(status_code), None))?
        {
            let remaining = MAX_POLL_BODY_BYTES.saturating_sub(buf.len());
            if chunk.len() > remaining {
                buf.extend_from_slice(&chunk[..remaining]);
                body_truncated_at_cap = true;
                break;
            }
            buf.extend_from_slice(&chunk);
        }

        let body_text = String::from_utf8_lossy(&buf).into_owned();
        let (mut stored_preview_str, _) = truncate_chars(&body_text, MAX_STORED_PREVIEW_CHARS);
        if body_truncated_at_cap && stored_preview_str.len() == body_text.len() {
            stored_preview_str.push_str("\n...[response capped at 512 KiB]");
        }
        let stored_preview = (!stored_preview_str.is_empty()).then_some(stored_preview_str);

        if !status.is_success() {
            let snippet = stored_preview
                .as_deref()
                .map(|s| s.lines().next().unwrap_or("").trim())
                .filter(|s| !s.is_empty())
                .map(|s| format!(": {s}"))
                .unwrap_or_default();
            return Err((
                format!("HTTP {status_code}{snippet}"),
                Some(status_code),
                stored_preview,
            ));
        }

        let body_sha = sha256_hex(&buf);
        let (mut prompt_body, omitted) = truncate_chars(&body_text, MAX_PROMPT_RESPONSE_CHARS);
        if omitted > 0 || body_truncated_at_cap {
            prompt_body.push_str(&format!(
                "\n...[truncated {} additional bytes]",
                omitted
            ));
        }

        let mut matched_value = String::new();
        let (should_trigger, reason) = match job.poll_condition.as_str() {
            "on_change" => {
                let has_baseline = job.last_body_sha256.is_some() || job.last_etag.is_some();
                if !has_baseline {
                    if job.poll_fire_on_initial {
                        (true, format!("Initial poll captured (HTTP {status_code}, fireOnInitial=true)"))
                    } else {
                        (false, format!("Initial baseline captured (HTTP {status_code}, sha256={})", &body_sha[..12]))
                    }
                } else {
                    let sha_changed = job.last_body_sha256.as_deref() != Some(body_sha.as_str());
                    let etag_changed = match (&job.last_etag, &resp_etag) {
                        (Some(old_e), Some(new_e)) if !old_e.is_empty() && !new_e.is_empty() => {
                            old_e != new_e
                        }
                        _ => false,
                    };
                    if sha_changed || etag_changed {
                        (true, format!("Content changed (HTTP {status_code}, sha256={})", &body_sha[..12]))
                    } else {
                        (false, format!("Content unchanged (HTTP {status_code}, sha256={})", &body_sha[..12]))
                    }
                }
            }
            "non_empty_2xx" => {
                if body_text.trim().is_empty() {
                    (false, format!("HTTP {status_code} returned empty body"))
                } else {
                    (true, format!("HTTP {status_code} non-empty response ({} bytes)", buf.len()))
                }
            }
            "contains" => {
                let needle = job.poll_match_pattern.as_str();
                if !needle.is_empty() && body_text.contains(needle) {
                    matched_value = needle.to_owned();
                    (true, format!("HTTP {status_code} body matched substring '{needle}'"))
                } else {
                    (false, format!("HTTP {status_code} body did not contain '{needle}'"))
                }
            }
            "json_match" => {
                let parsed: Value = serde_json::from_str(&body_text).map_err(|e| {
                    (
                        format!("HTTP {status_code} response is not valid JSON for json_match: {e}"),
                        Some(status_code),
                        stored_preview.clone(),
                    )
                })?;
                match extract_json_path(&parsed, &job.poll_json_path) {
                    Some(val) => {
                        let actual_str = json_value_to_match_string(val);
                        let expected = job.poll_match_pattern.trim();
                        let matched = if expected.is_empty() {
                            is_json_value_truthy(val)
                        } else {
                            actual_str == expected
                        };
                        if matched {
                            matched_value = actual_str.clone();
                            (
                                true,
                                format!(
                                    "JSON path '{}' matched value '{}'",
                                    job.poll_json_path, actual_str
                                ),
                            )
                        } else {
                            (
                                false,
                                format!(
                                    "JSON path '{}' value '{}' did not match",
                                    job.poll_json_path, actual_str
                                ),
                            )
                        }
                    }
                    None => (
                        false,
                        format!("JSON path '{}' not found in response", job.poll_json_path),
                    ),
                }
            }
            other => (false, format!("Unsupported condition '{other}'")),
        };

        let reason = if force_prompt && !should_trigger {
            format!("Manual forced prompt ({reason})")
        } else {
            reason
        };

        Ok(UrlPollEvaluation {
            should_trigger,
            reason,
            status_code,
            content_type,
            etag: resp_etag,
            last_modified: resp_last_modified,
            body_sha256: Some(body_sha),
            prompt_body,
            stored_preview,
            matched_value,
        })
    }

    async fn dispatch_cronjob_prompt(
        &self,
        owner: &Actor,
        job: &CronjobRecord,
        vars: &PromptTemplateVars<'_>,
        occurrence_id: &str,
    ) -> FedResult<(String, Option<i64>)> {
        let mut body = build_rendered_prompt(&job.prompt_template, &job.trigger_kind, vars);
        if let Some(ref raw_agent) = job.agent_address {
            let resolved_agent = self.resolve_local_active_agent_address(raw_agent).await?;
            self.validate_cronjob_agent_thread_scope(
                &resolved_agent,
                &job.target_mode,
                job.thread_id.as_deref(),
            )
            .await?;
            let short_handle = format!("@{}", resolved_agent.split('@').next().unwrap_or(&resolved_agent));
            let canonical_mention = format!("@{resolved_agent}");
            if !body.contains(&canonical_mention) && !body.contains(&short_handle) {
                body = format!("{canonical_mention} {body}");
            }
        }

        let (result_thread_id, post_seq) = if job.target_mode == "existing_thread" {
            let tid = job.thread_id.as_deref().ok_or_else(|| {
                FedError::BadRequest("Cronjob has no target threadId configured".into())
            })?;
            let resp = self
                .submit_studio_post_idempotent(
                    owner,
                    tid,
                    SubmitPostReq {
                        body: Some(body),
                        text: None,
                        in_reply_to: None,
                        attachments: Vec::new(),
                        attach_refs: Vec::new(),
                        secret_lease_ids: Vec::new(),
                    },
                    None,
                    0,
                    Some(occurrence_id),
                )
                .await?;
            // Do NOT invent provisional canonical seq 1 on pending remote submissions (Finding 14).
            let seq = resp
                .get("seq")
                .or_else(|| resp.get("postSeq"))
                .and_then(Value::as_i64);
            (tid.to_owned(), seq)
        } else {
            let title = if job.thread_title_template.trim().is_empty() {
                String::new()
            } else {
                render_template_str(&job.thread_title_template, vars)
            };
            let resp = self
                .create_studio_thread_idempotent(
                    owner,
                    CreateThreadReq {
                        title,
                        prompt: Some(body),
                        project_id: job.project_id.clone(),
                        summary_agent: None,
                        ..Default::default()
                    },
                    Some(occurrence_id),
                )
                .await?;
            let tid = resp
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let seq = resp
                .get("posts")
                .and_then(Value::as_array)
                .and_then(|arr| arr.iter().filter_map(|p| p.get("seq").and_then(Value::as_i64)).max());
            (tid, seq)
        };

        Ok((result_thread_id, post_seq))
    }

    async fn load_active_human_actor(&self, raw_addr: &str) -> FedResult<Actor> {
        let parsed = Address::from_str(raw_addr)?;
        let rows = sqlx::query(
            "SELECT id, address, archived FROM users WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        for r in rows {
            let uid_raw: String = r.get(0);
            let addr_str: String = r.get(1);
            let archived: i64 = r.get(2);
            if let Ok(a) = Address::from_str(&addr_str)
                && same_account_id(&a, &parsed)
            {
                if archived != 0 {
                    return Err(FedError::Forbidden(format!(
                        "Owner account '{addr_str}' is archived"
                    )));
                }
                return Ok(Actor {
                    address: a,
                    is_human: true,
                    user_id: Uuid::parse_str(&uid_raw).ok(),
                });
            }
        }
        Err(FedError::NotFound(format!(
            "Owner account '{raw_addr}' no longer exists"
        )))
    }

    async fn validate_cronjob_agent_thread_scope(
        &self,
        agent_address: &str,
        target_mode: &str,
        thread_id: Option<&str>,
    ) -> FedResult<()> {
        let origin_tid: Option<String> = sqlx::query_scalar::<_, Option<String>>(
            "SELECT NULLIF(TRIM(thread_id), '')
             FROM agents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(agent_address)
        .fetch_optional(self.db.pool())
        .await?
        .flatten();

        if let Some(origin) = origin_tid {
            if target_mode == "new_thread" {
                return Err(FedError::conflict(
                    "Cannot reuse a thread-bound agent for a new_thread cronjob",
                ));
            }
            if target_mode == "existing_thread"
                && let Some(tid) = thread_id
                && origin != tid
            {
                return Err(FedError::conflict(
                    "Agent belongs to another thread and cannot be used in this thread",
                ));
            }
        }
        Ok(())
    }

    async fn resolve_local_active_agent_address(&self, raw_agent: &str) -> FedResult<String> {
        let trimmed = raw_agent.trim().trim_start_matches('@');
        if let Ok(parsed) = Address::from_str(trimmed) {
            if parsed.site != self.site_id() {
                return Err(FedError::BadRequest(format!(
                    "Cronjob target agent '{trimmed}' must belong to local site '{}'",
                    self.site_id()
                )));
            }
            if let Some(id) = parsed.discriminator_id() {
                if let Some(row) = sqlx::query(
                    "SELECT address, archived FROM agents WHERE site_id = $1 AND agent_id = $2",
                )
                .bind(self.site_id())
                .bind(id)
                .fetch_optional(self.db.pool())
                .await?
                {
                    let archived: i64 = row.get(1);
                    if archived != 0 {
                        return Err(FedError::conflict(format!(
                            "Target agent '{}' is archived",
                            row.get::<String, _>(0)
                        )));
                    }
                    return Ok(row.get(0));
                }
            }
        }
        let short_name = trimmed.split('@').next().unwrap_or(trimmed);
        if let Some(row) = sqlx::query(
            "SELECT address, archived FROM agents WHERE site_id = $1 AND LOWER(name) = LOWER($2)",
        )
        .bind(self.site_id())
        .bind(short_name)
        .fetch_optional(self.db.pool())
        .await?
        {
            let archived: i64 = row.get(1);
            if archived != 0 {
                return Err(FedError::conflict(format!(
                    "Target agent '{}' is archived",
                    row.get::<String, _>(0)
                )));
            }
            return Ok(row.get(0));
        }
        Err(FedError::NotFound(format!(
            "Active local agent '{raw_agent}' not found"
        )))
    }
}

struct CronjobExecutionResult {
    outcome: String,
    detail: String,
    thread_id: Option<String>,
    post_seq: Option<i64>,
    http_status: Option<u16>,
    etag: Option<String>,
    last_modified: Option<String>,
    body_sha256: Option<String>,
    stored_preview: Option<String>,
}

struct UrlPollEvaluation {
    should_trigger: bool,
    reason: String,
    status_code: u16,
    content_type: String,
    etag: Option<String>,
    last_modified: Option<String>,
    body_sha256: Option<String>,
    prompt_body: String,
    stored_preview: Option<String>,
    matched_value: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn cron_parser_handles_standard_expressions_macros_and_timezones() {
        let sched = CronSchedule::parse("*/15 9-17 * * MON-FRI").unwrap();
        let (tz, canon_tz) = CronTimezone::parse("+08:00").unwrap();
        assert_eq!(canon_tz, "+08:00");

        // Friday 2026-12-25 09:30:00 +08:00 == 2026-12-25 01:30:00 UTC
        let base = Utc.with_ymd_and_hms(2026, 12, 25, 1, 30, 0).unwrap();
        let next = sched.next_after(base, &tz).unwrap();
        assert_eq!(next, Utc.with_ymd_and_hms(2026, 12, 25, 1, 45, 0).unwrap());

        // Friday 17:45 +08:00 (09:45 UTC) -> next weekday Monday 2026-12-28 09:00 +08:00 (01:00 UTC)
        let fri_end = Utc.with_ymd_and_hms(2026, 12, 25, 9, 45, 0).unwrap();
        let mon_next = sched.next_after(fri_end, &tz).unwrap();
        assert_eq!(
            mon_next,
            Utc.with_ymd_and_hms(2026, 12, 28, 1, 0, 0).unwrap()
        );

        // Leap year Feb 29
        let leap = CronSchedule::parse("0 0 29 2 *").unwrap();
        let (utc_tz, _) = CronTimezone::parse("UTC").unwrap();
        let next_leap = leap
            .next_after(Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(), &utc_tz)
            .unwrap();
        assert_eq!(
            next_leap,
            Utc.with_ymd_and_hms(2028, 2, 29, 0, 0, 0).unwrap()
        );

        // Macros
        assert!(CronSchedule::parse("@hourly").is_ok());
        assert!(CronSchedule::parse("@daily").is_ok());
        assert!(CronSchedule::parse("@weekly").is_ok());
        assert!(CronSchedule::parse("@monthly").is_ok());
        assert!(CronSchedule::parse("@yearly").is_ok());

        // Invalid expressions rejected
        assert!(CronSchedule::parse("0 0 31 2 *").is_err());
        assert!(CronSchedule::parse("60 * * * *").is_err());
        assert!(CronSchedule::parse("*/0 * * * *").is_err());
        assert!(CronSchedule::parse("* * *").is_err());
    }

    #[test]
    fn json_path_extraction_handles_nested_objects_and_arrays() {
        let doc = json!({
            "status": "degraded",
            "data": {
                "events": [
                    { "id": "ev-1", "severity": "critical" },
                    { "id": "ev-2", "severity": "low" }
                ]
            }
        });
        assert_eq!(extract_json_path(&doc, "status"), Some(&json!("degraded")));
        assert_eq!(
            extract_json_path(&doc, "$.data.events[0].severity"),
            Some(&json!("critical"))
        );
        assert_eq!(
            extract_json_path(&doc, "data.events.1.id"),
            Some(&json!("ev-2"))
        );
        assert_eq!(extract_json_path(&doc, "data.missing"), None);
    }

    #[test]
    fn sensitive_headers_are_masked_and_preserved_on_update() {
        let mut orig = BTreeMap::new();
        orig.insert("Authorization".to_owned(), "Bearer secret-123".to_owned());
        orig.insert("Accept".to_owned(), "application/json".to_owned());

        let masked = mask_poll_headers(&orig);
        assert_eq!(masked.get("Authorization").unwrap(), REDACTED_HEADER_VALUE);
        assert_eq!(masked.get("Accept").unwrap(), "application/json");

        let mut incoming = masked.clone();
        incoming.insert("X-Custom".to_owned(), "ok".to_owned());
        let merged = merge_updated_poll_headers(&orig, &incoming).unwrap();
        assert_eq!(merged.get("Authorization").unwrap(), "Bearer secret-123");
        assert_eq!(merged.get("X-Custom").unwrap(), "ok");
    }
}
