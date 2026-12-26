//! Console-only site administrator fuzzy-search multi-select TUI and SQLite persistence.
//!
//! Invoked via `chobits person admin` so operators can pick from already-registered
//! Studio users without dealing with raw OIDC `sub` UUIDs or declarative config files.

use crate::federation::db::FedDb;
use crate::federation::types::Address;
use anyhow::{Context, Result, bail};
use chrono::Utc;
use sqlx::Row;
use std::collections::HashSet;
use std::io::{Read, Write};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegisteredAdminCandidate {
    pub id: String,
    pub address: String,
    pub display_name: String,
    pub issuer: String,
    pub subject: String,
    pub is_admin: bool,
}

impl RegisteredAdminCandidate {
    pub fn label(&self) -> String {
        let short = Address::from_str(&self.address)
            .map(|a| format!("{}@{}", a.short_name(), a.site))
            .unwrap_or_else(|_| self.address.clone());
        if self.display_name.trim().is_empty() || self.display_name == short {
            format!("{short} ({})", self.issuer)
        } else {
            format!("{} <{short}> ({})", self.display_name, self.issuer)
        }
    }

    pub fn matches_principal(&self, query: &str) -> bool {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return false;
        }
        if let Some(spec) = trimmed.strip_prefix("oidc:") {
            return spec
                .split_once('|')
                .is_some_and(|(i, s)| i.trim() == self.issuer && s.trim() == self.subject);
        }
        if self.address.eq_ignore_ascii_case(trimmed)
            || self.subject == trimmed
            || self.display_name.eq_ignore_ascii_case(trimmed)
        {
            return true;
        }
        if let Ok(addr) = Address::from_str(&self.address) {
            return addr.matches_acl_pattern(trimmed)
                || addr.short_name().eq_ignore_ascii_case(trimmed)
                || format!("{}@{}", addr.short_name(), addr.site).eq_ignore_ascii_case(trimmed);
        }
        false
    }
}

/// Score a candidate against a fuzzy search query (`None` if not all query chars match in order
/// across any token, or `Some(score)` where higher is better).
pub fn fuzzy_match_score(candidate: &RegisteredAdminCandidate, query: &str) -> Option<i64> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let haystack = format!(
        "{} {} {} {}",
        candidate.display_name, candidate.address, candidate.issuer, candidate.subject
    )
    .to_ascii_lowercase();

    // Fast substring bonus first.
    if let Some(pos) = haystack.find(&q) {
        return Some(10_000 - (pos as i64));
    }

    // Subsequence fuzzy match across haystack characters.
    let mut score = 1_000i64;
    let mut last_idx: Option<usize> = None;
    let hay_chars: Vec<char> = haystack.chars().collect();
    let mut h_pos = 0usize;
    for qc in q.chars() {
        if qc.is_whitespace() {
            continue;
        }
        let mut found = None;
        while h_pos < hay_chars.len() {
            if hay_chars[h_pos] == qc {
                found = Some(h_pos);
                h_pos += 1;
                break;
            }
            h_pos += 1;
        }
        let idx = found?;
        if let Some(prev) = last_idx {
            if idx == prev + 1 {
                score += 15;
            } else {
                score -= (idx - prev) as i64;
            }
        } else {
            score -= idx as i64;
        }
        last_idx = Some(idx);
    }
    Some(score)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiOutcome {
    Confirmed(HashSet<String>),
    Cancelled,
}

/// Pure keystroke-driven fuzzy-search multi-select loop over any byte `Read` + ANSI `Write`.
///
/// Controls:
/// - Printable characters / Backspace / Ctrl-U: live fuzzy filter
/// - Up/Down (or Ctrl-P / Ctrl-N): move cursor
/// - Space: toggle selected user
/// - Ctrl-A: toggle select-all currently filtered users
/// - Enter (`\r` or `\n`): save selection
/// - Esc (standalone) or Ctrl-C: cancel without saving
pub fn run_admin_selector_stream(
    candidates: &[RegisteredAdminCandidate],
    reader: &mut dyn Read,
    writer: &mut dyn Write,
) -> Result<TuiOutcome> {
    let mut selected: HashSet<String> = candidates
        .iter()
        .filter(|c| c.is_admin)
        .map(|c| c.id.clone())
        .collect();
    let mut query = String::new();
    let mut cursor = 0usize;
    let mut prev_rendered_lines = 0usize;

    let compute_filtered = |q: &str| -> Vec<usize> {
        let mut scored: Vec<(i64, usize)> = candidates
            .iter()
            .enumerate()
            .filter_map(|(idx, c)| fuzzy_match_score(c, q).map(|s| (s, idx)))
            .collect();
        if !q.trim().is_empty() {
            scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        }
        scored.into_iter().map(|(_, idx)| idx).collect()
    };

    loop {
        let filtered = compute_filtered(&query);
        if filtered.is_empty() {
            cursor = 0;
        } else if cursor >= filtered.len() {
            cursor = filtered.len() - 1;
        }

        prev_rendered_lines = render_frame(
            writer,
            candidates,
            &filtered,
            &selected,
            &query,
            cursor,
            prev_rendered_lines,
        )?;

        let Some(b) = read_byte(reader)? else {
            clear_frame(writer, prev_rendered_lines)?;
            return Ok(TuiOutcome::Cancelled);
        };

        match b {
            // Ctrl-C
            0x03 => {
                clear_frame(writer, prev_rendered_lines)?;
                return Ok(TuiOutcome::Cancelled);
            }
            // Enter (\r or \n)
            b'\r' | b'\n' => {
                clear_frame(writer, prev_rendered_lines)?;
                return Ok(TuiOutcome::Confirmed(selected));
            }
            // Ctrl-A: toggle all visible
            0x01 => {
                let all_visible_selected = !filtered.is_empty()
                    && filtered
                        .iter()
                        .all(|&idx| selected.contains(&candidates[idx].id));
                for &idx in &filtered {
                    if all_visible_selected {
                        selected.remove(&candidates[idx].id);
                    } else {
                        selected.insert(candidates[idx].id.clone());
                    }
                }
            }
            // Ctrl-U: clear query
            0x15 => {
                query.clear();
                cursor = 0;
            }
            // Ctrl-P (Up)
            0x10 => {
                if !filtered.is_empty() {
                    cursor = if cursor == 0 {
                        filtered.len() - 1
                    } else {
                        cursor - 1
                    };
                }
            }
            // Ctrl-N (Down)
            0x0e => {
                if !filtered.is_empty() {
                    cursor = (cursor + 1) % filtered.len();
                }
            }
            // Space: toggle current item
            b' ' => {
                if let Some(&cand_idx) = filtered.get(cursor) {
                    let id = &candidates[cand_idx].id;
                    if !selected.remove(id) {
                        selected.insert(id.clone());
                    }
                }
            }
            // Backspace / DEL
            0x7f | 0x08 => {
                query.pop();
                cursor = 0;
            }
            // ESC or ANSI escape sequence
            0x1b => {
                let Some(next1) = read_byte(reader)? else {
                    clear_frame(writer, prev_rendered_lines)?;
                    return Ok(TuiOutcome::Cancelled);
                };
                if next1 == b'[' || next1 == b'O' {
                    if let Some(code) = read_byte(reader)? {
                        match code {
                            b'A' => {
                                if !filtered.is_empty() {
                                    cursor = if cursor == 0 {
                                        filtered.len() - 1
                                    } else {
                                        cursor - 1
                                    };
                                }
                            }
                            b'B' => {
                                if !filtered.is_empty() {
                                    cursor = (cursor + 1) % filtered.len();
                                }
                            }
                            _ => {}
                        }
                    }
                } else {
                    clear_frame(writer, prev_rendered_lines)?;
                    return Ok(TuiOutcome::Cancelled);
                }
            }
            ch if (0x21..=0x7e).contains(&ch) => {
                query.push(ch as char);
                cursor = 0;
            }
            // UTF-8 multi-byte leading byte
            ch if ch >= 0x80 => {
                let width = if ch & 0b1110_0000 == 0b1100_0000 {
                    2
                } else if ch & 0b1111_0000 == 0b1110_0000 {
                    3
                } else if ch & 0b1111_1000 == 0b1111_0000 {
                    4
                } else {
                    1
                };
                let mut buf = vec![ch];
                for _ in 1..width {
                    if let Some(nb) = read_byte(reader)? {
                        buf.push(nb);
                    }
                }
                if let Ok(s) = std::str::from_utf8(&buf) {
                    query.push_str(s);
                    cursor = 0;
                }
            }
            _ => {}
        }
    }
}

fn read_byte(reader: &mut dyn Read) -> Result<Option<u8>> {
    let mut b = [0u8; 1];
    match reader.read(&mut b) {
        Ok(0) => Ok(None),
        Ok(_) => Ok(Some(b[0])),
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => read_byte(reader),
        Err(e) => Err(e.into()),
    }
}

fn clear_frame(writer: &mut dyn Write, lines: usize) -> Result<()> {
    if lines > 0 {
        write!(writer, "\r")?;
        for i in 0..lines {
            if i > 0 {
                write!(writer, "\x1b[1A")?;
            }
            write!(writer, "\x1b[2K\r")?;
        }
    }
    writer.flush()?;
    Ok(())
}

fn render_frame(
    writer: &mut dyn Write,
    candidates: &[RegisteredAdminCandidate],
    filtered: &[usize],
    selected: &HashSet<String>,
    query: &str,
    cursor: usize,
    prev_lines: usize,
) -> Result<usize> {
    if prev_lines > 1 {
        write!(writer, "\r\x1b[{}A", prev_lines - 1)?;
    } else {
        write!(writer, "\r")?;
    }

    let max_rows = 12usize;
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!(
        "Select site administrators ({} selected) — ↑/↓ move, Space toggle, Ctrl-A all, Enter save, Esc cancel",
        selected.len()
    ));
    lines.push(format!("Filter: {query}█"));

    if filtered.is_empty() {
        lines.push("  (no matching users)".to_owned());
    } else {
        let start = if cursor >= max_rows {
            cursor + 1 - max_rows
        } else {
            0
        };
        let end = (start + max_rows).min(filtered.len());
        for (vis_pos, &cand_idx) in filtered[start..end].iter().enumerate() {
            let actual_pos = start + vis_pos;
            let cand = &candidates[cand_idx];
            let pointer = if actual_pos == cursor { ">" } else { " " };
            let mark = if selected.contains(&cand.id) {
                "[x]"
            } else {
                "[ ]"
            };
            lines.push(format!("{pointer} {mark} {}", cand.label()));
        }
        if filtered.len() > max_rows {
            lines.push(format!(
                "  … showing {}-{} of {}",
                start + 1,
                end,
                filtered.len()
            ));
        }
    }

    let total_to_draw = lines.len().max(prev_lines);
    for idx in 0..total_to_draw {
        if idx > 0 {
            write!(writer, "\r\n")?;
        }
        write!(writer, "\x1b[2K\r")?;
        if let Some(text) = lines.get(idx) {
            write!(writer, "{text}")?;
        }
    }
    if total_to_draw > lines.len() {
        let extra = total_to_draw - lines.len();
        write!(writer, "\x1b[{extra}A\r")?;
    }
    writer.flush()?;
    Ok(lines.len())
}

pub async fn load_registered_candidates(
    db: &FedDb,
    site_id: &str,
) -> Result<Vec<RegisteredAdminCandidate>> {
    let other_site: Option<String> = sqlx::query_scalar(
        "SELECT site_id FROM site_config WHERE site_id != $1 LIMIT 1",
    )
    .bind(site_id)
    .fetch_optional(db.pool())
    .await?;
    if let Some(other) = other_site {
        bail!(
            "Database is initialized for site domain '{other}', which does not match configured '{site_id}'"
        );
    }

    let rows = sqlx::query(
        "SELECT id, address, display_name, issuer, subject, is_admin
         FROM users
         WHERE site_id = $1 AND archived = 0 AND retired = 0
         ORDER BY created_at ASC",
    )
    .bind(site_id)
    .fetch_all(db.pool())
    .await?;

    Ok(rows
        .into_iter()
        .map(|r| RegisteredAdminCandidate {
            id: r.get(0),
            address: r.get(1),
            display_name: r.get(2),
            issuer: r.get(3),
            subject: r.get(4),
            is_admin: r.get::<i64, _>(5) != 0,
        })
        .collect())
}

pub async fn apply_selected_admins(
    db: &FedDb,
    site_id: &str,
    selected_ids: &HashSet<String>,
) -> Result<Vec<String>> {
    let mut tx = db.begin_write().await?;
    let rows = sqlx::query(
        "SELECT id, address FROM users WHERE site_id = $1 AND archived = 0 AND retired = 0 ORDER BY created_at ASC",
    )
    .bind(site_id)
    .fetch_all(&mut *tx)
    .await?;

    let mut active_admin_addrs = Vec::new();
    for r in rows {
        let id: String = r.get(0);
        let address: String = r.get(1);
        let flag = if selected_ids.contains(&id) {
            active_admin_addrs.push(address);
            1i64
        } else {
            0i64
        };
        sqlx::query("UPDATE users SET is_admin = $3 WHERE site_id = $1 AND id = $2")
            .bind(site_id)
            .bind(&id)
            .bind(flag)
            .execute(&mut *tx)
            .await?;
    }

    let now_ms = Utc::now().timestamp_millis();
    sqlx::query(
        "UPDATE worker_policy_states
         SET permission_policy_version = permission_policy_version + 1,
             permission_updated_at = $2
         WHERE site_id = $1",
    )
    .bind(site_id)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;

    tx.commit().await?;
    Ok(active_admin_addrs)
}

#[cfg(unix)]
struct RawTtyGuard {
    tty_path: PathBuf,
    saved_stty: String,
}

#[cfg(unix)]
use std::path::PathBuf;

#[cfg(unix)]
impl RawTtyGuard {
    fn enter(tty_path: &std::path::Path) -> Result<Self> {
        use std::fs::OpenOptions;
        use std::process::{Command, Stdio};

        let read_tty = OpenOptions::new()
            .read(true)
            .open(tty_path)
            .with_context(|| format!("Opening controlling terminal {}", tty_path.display()))?;
        let out = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::from(read_tty))
            .output()
            .context("Invoking `stty -g` on controlling terminal")?;
        if !out.status.success() {
            bail!(
                "`stty -g` failed (interactive terminal required, or pass `--admin <USER> --non-interactive`)"
            );
        }
        let saved = String::from_utf8_lossy(&out.stdout).trim().to_owned();

        let set_tty = OpenOptions::new()
            .read(true)
            .open(tty_path)
            .with_context(|| format!("Opening controlling terminal {}", tty_path.display()))?;
        let status = Command::new("stty")
            .args(["-icanon", "-echo", "-isig", "min", "1", "time", "0"])
            .stdin(Stdio::from(set_tty))
            .status()
            .context("Entering raw terminal mode via `stty`")?;
        if !status.success() {
            bail!("Failed setting raw terminal mode via `stty`");
        }
        Ok(Self {
            tty_path: tty_path.to_path_buf(),
            saved_stty: saved,
        })
    }
}

#[cfg(unix)]
impl Drop for RawTtyGuard {
    fn drop(&mut self) {
        if let Ok(tty) = std::fs::OpenOptions::new().read(true).open(&self.tty_path) {
            let _ = std::process::Command::new("stty")
                .arg(&self.saved_stty)
                .stdin(std::process::Stdio::from(tty))
                .status();
        }
    }
}

pub fn run_interactive_tty_selector(
    candidates: &[RegisteredAdminCandidate],
) -> Result<TuiOutcome> {
    #[cfg(unix)]
    {
        let tty_path = std::path::Path::new("/dev/tty");
        let _guard = RawTtyGuard::enter(tty_path)?;
        let mut tty_in = std::fs::OpenOptions::new()
            .read(true)
            .open(tty_path)
            .context("Opening /dev/tty for reading")?;
        let mut tty_out = std::fs::OpenOptions::new()
            .write(true)
            .open(tty_path)
            .context("Opening /dev/tty for writing")?;
        run_admin_selector_stream(candidates, &mut tty_in, &mut tty_out)
    }
    #[cfg(not(unix))]
    {
        let _ = candidates;
        bail!("Interactive TUI requires a Unix terminal; use `--admin <USER> --non-interactive`")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn sample_candidates() -> Vec<RegisteredAdminCandidate> {
        vec![
            RegisteredAdminCandidate {
                id: "u1".into(),
                address: "alice@team.example.com~11111111-1111-4111-8111-111111111111".into(),
                display_name: "Alice Chen".into(),
                issuer: "https://id.team.example.com".into(),
                subject: "sub-alice".into(),
                is_admin: true,
            },
            RegisteredAdminCandidate {
                id: "u2".into(),
                address: "bob@team.example.com~22222222-2222-4222-8222-222222222222".into(),
                display_name: "Bob Smith".into(),
                issuer: "https://id.team.example.com".into(),
                subject: "sub-bob".into(),
                is_admin: false,
            },
            RegisteredAdminCandidate {
                id: "u3".into(),
                address: "carol@team.example.com~33333333-3333-4333-8333-333333333333".into(),
                display_name: "Carol Ops".into(),
                issuer: "https://id.team.example.com".into(),
                subject: "sub-carol".into(),
                is_admin: false,
            },
        ]
    }

    #[test]
    fn fuzzy_search_and_multiselect_stream_toggles_and_confirms() {
        let cands = sample_candidates();
        // Pre-selected: u1.
        // Type "cr" -> filters to Carol Ops (u3), press Space to select u3,
        // Ctrl-U clears filter, press Space on first item (Alice u1) to uncheck u1,
        // Down arrow + Space to check Bob (u2), Enter to confirm -> expected {u2, u3}.
        let keys = b"cr \x15 \x1b[B \r";
        let mut out = Vec::new();
        let res = run_admin_selector_stream(&cands, &mut Cursor::new(&keys[..]), &mut out).unwrap();
        assert_eq!(
            res,
            TuiOutcome::Confirmed(HashSet::from(["u2".to_owned(), "u3".to_owned()]))
        );
    }

    #[test]
    fn escape_cancels_without_modifying_selection() {
        let cands = sample_candidates();
        let keys = b" \x1b";
        let mut out = Vec::new();
        let res = run_admin_selector_stream(&cands, &mut Cursor::new(&keys[..]), &mut out).unwrap();
        assert_eq!(res, TuiOutcome::Cancelled);
    }
}
