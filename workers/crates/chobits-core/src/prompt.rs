//! Prompt construction, blob URI rewriting, wake-up context formatting, and `/btw` parsing.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::types::{AttachmentManifest, ClaimedTurn, CorrespondenceItem, InputSnapshot};

const CHOBITS_BLOB_PREFIX: &str = "chobits-blob://sha256/";
const MIN_BLOB_URI_WITH_PATH: usize = CHOBITS_BLOB_PREFIX.len() + 64 + 2;

static CHOBITS_BLOB_URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"chobits-blob://sha256/([0-9a-f]{64})/([^\s\)\]\}>"'`,;]+)"#)
        .expect("CHOBITS_BLOB_URI_RE must compile")
});

static CHOBITS_SECRET_URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"chobits-secret://([A-Za-z0-9_-]{16,128})/([A-Za-z_][A-Za-z0-9_]*)([^\s\)\]\}>"'`,;.:?!]*)"#)
        .expect("CHOBITS_SECRET_URI_RE must compile")
});

static LEADING_MENTIONS_BTW_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)^\s*(?:@[^\s]+\s+)*/btw(?:\s+(.*))?$")
        .expect("LEADING_MENTIONS_BTW_RE must compile")
});

pub const BTW_WAKE_MODES: &[&str] = &[
    "summary_refresh",
    "fuse_draft",
    "btw",
    "next_prompt",
    "suggest_next_prompt",
    "prompt_guess",
    "quote_ask",
    "btw_quote",
];

pub const BTW_PURPOSES: &[&str] = &[
    "summary",
    "fuse_draft",
    "next_prompt",
    "quote_ask",
    "question",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtwRequest {
    pub purpose: String,
    pub question: String,
    pub quote: String,
    pub preserve_session: bool,
    pub read_only: bool,
    pub minimize_effort: bool,
}

fn is_sha256_lower(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn meta_str<'a>(meta: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a str> {
    meta?.get(key)?.as_str()
}

fn meta_nonempty_trimmed<'a>(meta: Option<&'a Map<String, Value>>, key: &str) -> Option<&'a str> {
    meta_str(meta, key).map(str::trim).filter(|s| !s.is_empty())
}

fn meta_i64(meta: Option<&Map<String, Value>>, key: &str) -> Option<i64> {
    meta?.get(key)?.as_i64()
}

fn format_scalar_value(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => {
            if *b {
                "True".to_owned()
            } else {
                "False".to_owned()
            }
        }
        other => other.to_string(),
    }
}

fn resolve_raw_sender<'a>(meta: Option<&'a Map<String, Value>>, snap: &'a InputSnapshot) -> Option<&'a str> {
    meta_str(meta, "invoked_by")
        .filter(|s| !s.is_empty())
        .or_else(|| (!snap.from.is_empty()).then_some(snap.from.as_str()))
}

pub(crate) struct ParticipantDirectory {
    ordered: Vec<(String, String)>,
    short_by_canonical: HashMap<String, String>,
}

impl ParticipantDirectory {
    pub(crate) fn from_addresses<'a>(addrs: impl IntoIterator<Item = &'a str>) -> Self {
        let mut canonicals: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for raw in addrs {
            let trimmed = raw.trim();
            if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
                canonicals.push(trimmed.to_owned());
            }
        }

        let mut base_counts: HashMap<String, usize> = HashMap::new();
        let mut site_counts: HashMap<String, usize> = HashMap::new();
        for addr in &canonicals {
            let base = addr.split('@').next().unwrap_or(addr.as_str()).to_owned();
            *base_counts.entry(base).or_insert(0) += 1;
            let name_site = if let Some((name, rest)) = addr.split_once('@') {
                let site = rest.split('~').next().unwrap_or(rest);
                format!("{name}@{site}")
            } else {
                addr.clone()
            };
            *site_counts.entry(name_site).or_insert(0) += 1;
        }

        let mut ordered = Vec::with_capacity(canonicals.len());
        let mut short_by_canonical = HashMap::with_capacity(canonicals.len());
        for addr in canonicals {
            let base = addr.split('@').next().unwrap_or(addr.as_str());
            let name_site = if let Some((name, rest)) = addr.split_once('@') {
                let site = rest.split('~').next().unwrap_or(rest);
                format!("{name}@{site}")
            } else {
                addr.clone()
            };
            let short = if base_counts.get(base).copied().unwrap_or(0) <= 1 && !base.is_empty() {
                base.to_owned()
            } else if site_counts.get(&name_site).copied().unwrap_or(0) <= 1 {
                name_site
            } else {
                addr.clone()
            };
            short_by_canonical.insert(addr.clone(), short.clone());
            ordered.push((short, addr));
        }

        Self {
            ordered,
            short_by_canonical,
        }
    }

    pub(crate) fn from_snapshot(snap: &InputSnapshot) -> Self {
        let meta = snap.payload.metadata_map();
        let mut canonicals: Vec<&str> = Vec::new();
        if let Some(arr) = meta.and_then(|m| m.get("studio_participants")).and_then(Value::as_array) {
            for v in arr {
                if let Some(s) = v.as_str() {
                    canonicals.push(s);
                }
            }
        }
        canonicals.push(&snap.conversation_address);
        canonicals.push(&snap.from);
        if let Some(inv) = meta_str(meta, "invoked_by") {
            canonicals.push(inv);
        }
        if let Some(sp) = meta_str(meta, "sponsored_by") {
            canonicals.push(sp);
        }
        for p in &snap.thread_context {
            canonicals.push(&p.author);
        }
        for c in &snap.correspondence {
            canonicals.push(&c.from);
        }
        Self::from_addresses(canonicals)
    }

    pub(crate) fn ordered(&self) -> &[(String, String)] {
        &self.ordered
    }

    pub(crate) fn short<'a>(&'a self, addr: &'a str) -> &'a str {
        let trimmed = addr.trim();
        self.short_by_canonical
            .get(trimmed)
            .map(String::as_str)
            .unwrap_or_else(|| {
                if trimmed.is_empty() {
                    "unknown"
                } else {
                    trimmed.split('@').next().unwrap_or(trimmed)
                }
            })
    }

    pub(crate) fn append_xml_lines(&self, lines: &mut Vec<String>) {
        if self.ordered.is_empty() {
            return;
        }
        lines.push("<participants>".to_owned());
        for (short, canonical) in &self.ordered {
            lines.push(format!("- {short}: {canonical}"));
        }
        lines.push("</participants>".to_owned());
    }
}

fn format_correspondence_section(
    corrs: &[CorrespondenceItem],
    allowed_hashes: &HashSet<String>,
    names_by_sha: &HashMap<String, String>,
    participants: &ParticipantDirectory,
) -> String {
    let mut lines = Vec::with_capacity(corrs.len() + 2);
    lines.push("<correspondence>".to_owned());
    for c in corrs {
        let c_text = rewrite_turn_uris_for_cli(&c.payload.text, allowed_hashes, names_by_sha);
        let c_from = if c.from.trim().is_empty() {
            "unknown"
        } else {
            participants.short(&c.from)
        };
        let c_kind = if c.kind.is_empty() {
            "message"
        } else {
            c.kind.as_str()
        };
        if c_kind == "result" {
            let outcome = c.payload.outcome.as_deref().unwrap_or("unknown");
            let req_tag = c
                .payload
                .request_message_id
                .as_deref()
                .map(|id| format!(" request_message_id={id}"))
                .unwrap_or_default();
            lines.push(format!(
                "- [result outcome={outcome}{req_tag}] from {c_from}: {c_text}"
            ));
        } else {
            lines.push(format!("- [{c_kind}] from {c_from}: {c_text}"));
        }
    }
    lines.push("</correspondence>".to_owned());
    lines.join("\n")
}

fn format_thread_context_section(
    snap: &InputSnapshot,
    allowed_hashes: &HashSet<String>,
    names_by_sha: &HashMap<String, String>,
    participants: &ParticipantDirectory,
) -> String {
    let mut tc_lines = Vec::with_capacity(snap.thread_context.len() + 4);
    tc_lines.push(format!(
        "<thread_history omitted=\"{}\">",
        snap.omitted_thread_context_count
    ));
    if snap.omitted_thread_context_count > 0 {
        let hint = match snap.thread_context.first() {
            Some(first) => format!(
                "<!-- {} older posts omitted; run: chobits-agent thread --before {} -->",
                snap.omitted_thread_context_count, first.seq
            ),
            None => format!(
                "<!-- {} older posts omitted; run: chobits-agent thread -->",
                snap.omitted_thread_context_count
            ),
        };
        tc_lines.push(hint);
    }
    for p in &snap.thread_context {
        let reply_attr = p
            .in_reply_to
            .map(|r| format!(" reply_to=\"{r}\""))
            .unwrap_or_default();
        let p_text = rewrite_turn_uris_for_cli(&p.body, allowed_hashes, names_by_sha);
        let author = participants.short(&p.author);
        tc_lines.push(format!(
            "<post seq=\"{}\" author=\"{author}\"{reply_attr}>\n{}\n</post>",
            p.seq,
            p_text.trim()
        ));
    }
    tc_lines.push("</thread_history>".to_owned());
    tc_lines.join("\n")
}

fn format_attachments_section(all_attachments: &[AttachmentManifest]) -> String {
    let mut name_counts: HashMap<&str, usize> = HashMap::new();
    for att in all_attachments {
        *name_counts.entry(att.name.as_str()).or_insert(0) += 1;
    }
    let mut att_lines = Vec::with_capacity(all_attachments.len() + 2);
    att_lines.push("<attachments>".to_owned());
    for att in all_attachments {
        let fetch_arg = if name_counts.get(att.name.as_str()).copied().unwrap_or(0) > 1 {
            &att.sha256[..12]
        } else {
            att.name.as_str()
        };
        att_lines.push(format!(
            "- {} (size={} bytes, type={}, sha256={}; run: `chobits-agent blob {fetch_arg}`)",
            att.name, att.size_bytes, att.media_type, att.sha256
        ));
    }
    att_lines.push("</attachments>".to_owned());
    att_lines.join("\n")
}

/// Deduplicate `AttachmentManifest` items by lowercase 64-hex sha256 across snapshot.
pub fn unique_attachments(snap: &InputSnapshot) -> Vec<AttachmentManifest> {
    let raw_items = snap
        .attachments
        .iter()
        .chain(snap.correspondence.iter().flat_map(|c| c.attachments.iter()))
        .chain(snap.thread_context.iter().flat_map(|p| p.attachments.iter()));

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for att in raw_items {
        let sha = att.sha256.trim().to_ascii_lowercase();
        if !is_sha256_lower(&sha) || !seen.insert(sha.clone()) {
            continue;
        }
        out.push(AttachmentManifest {
            name: if att.name.is_empty() {
                "attachment.bin".to_owned()
            } else {
                att.name.clone()
            },
            size_bytes: att.size_bytes,
            media_type: if att.media_type.is_empty() {
                "application/octet-stream".to_owned()
            } else {
                att.media_type.clone()
            },
            sha256: sha,
        });
    }
    out
}

/// Rewrite strictly lowercase 64-hex `chobits-blob://sha256/<hash>/<path>` in `allowed_hashes`.
pub fn rewrite_blobs_to_http(
    text: &str,
    server_url: &str,
    allowed_hashes: &HashSet<String>,
) -> String {
    if text.is_empty() || allowed_hashes.is_empty() {
        return text.to_owned();
    }
    let base = server_url.trim_end_matches('/');

    CHOBITS_BLOB_URI_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let sha = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if !allowed_hashes.contains(sha) {
                return full.to_owned();
            }
            let mut end = full.len();
            while end >= MIN_BLOB_URI_WITH_PATH {
                let last = full.as_bytes()[end - 1];
                if matches!(last, b'.' | b':' | b'?' | b'!') {
                    end -= 1;
                } else {
                    break;
                }
            }
            let suffix = &full[end..];
            format!("{base}/fed/v1/blobs/{sha}{suffix}")
        })
        .into_owned()
}

/// Rewrite `chobits-secret://<lease_token>/<SECRET_NAME>` capability URIs into
/// `$<SECRET_NAME> ({server_url}/fed/v1/secret-leases/<lease_token>)`.
pub fn rewrite_secrets_to_http(text: &str, server_url: &str) -> String {
    if !text.contains("chobits-secret://") {
        return text.to_owned();
    }
    let base = server_url.trim_end_matches('/');
    CHOBITS_SECRET_URI_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let extra = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if !extra.is_empty() {
                return full.to_owned();
            }
            let token = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let url = if base.is_empty() {
                format!("/fed/v1/secret-leases/{token}")
            } else {
                format!("{base}/fed/v1/secret-leases/{token}")
            };
            format!("${name} ({url})")
        })
        .into_owned()
}

/// Rewrite strictly lowercase 64-hex `chobits-blob://sha256/<hash>/<path>` in `allowed_hashes`
/// to `<name> (sha256:<short12>)` for CLI-driven agent prompts.
pub fn rewrite_blobs_for_cli(
    text: &str,
    allowed_hashes: &HashSet<String>,
    names_by_sha: &HashMap<String, String>,
) -> String {
    if text.is_empty() || allowed_hashes.is_empty() {
        return text.to_owned();
    }
    CHOBITS_BLOB_URI_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let sha = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let raw_path = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if !allowed_hashes.contains(sha) {
                return full.to_owned();
            }
            let mut end = full.len();
            while end >= MIN_BLOB_URI_WITH_PATH {
                let last = full.as_bytes()[end - 1];
                if matches!(last, b'.' | b':' | b'?' | b'!') {
                    end -= 1;
                } else {
                    break;
                }
            }
            let suffix = &full[end..];
            let path_trimmed = raw_path.strip_suffix(suffix).unwrap_or(raw_path);
            let name = names_by_sha
                .get(sha)
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    path_trimmed
                        .rsplit('/')
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or("blob");
            let short = &sha[..12];
            format!("{name} (sha256:{short}){suffix}")
        })
        .into_owned()
}

/// Rewrite `chobits-secret://<lease_token>/<SECRET_NAME>` capability URIs into `$<SECRET_NAME>`
/// with no URL or lease token exposed in the prompt.
pub fn rewrite_secrets_for_cli(text: &str) -> String {
    if !text.contains("chobits-secret://") {
        return text.to_owned();
    }
    CHOBITS_SECRET_URI_RE
        .replace_all(text, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let extra = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if !extra.is_empty() {
                return full.to_owned();
            }
            let name = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("${name}")
        })
        .into_owned()
}

/// Extract deduplicated `(secret_name, raw_lease_token)` pairs for valid `chobits-secret://` URIs.
pub fn extract_secret_lease_tokens(text: &str) -> Vec<(String, String)> {
    if !text.contains("chobits-secret://") {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for caps in CHOBITS_SECRET_URI_RE.captures_iter(text) {
        let extra = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        if !extra.is_empty() {
            continue;
        }
        let token = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let name = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        if seen.insert((name.to_owned(), token.to_owned())) {
            out.push((name.to_owned(), token.to_owned()));
        }
    }
    out
}

/// Extract deduplicated `(secret_name, http_url)` pairs for valid `chobits-secret://` URIs.
pub fn extract_secret_leases(text: &str, server_url: &str) -> Vec<(String, String)> {
    if !text.contains("chobits-secret://") {
        return Vec::new();
    }
    let base = server_url.trim_end_matches('/');
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for caps in CHOBITS_SECRET_URI_RE.captures_iter(text) {
        let extra = caps.get(3).map(|m| m.as_str()).unwrap_or("");
        if !extra.is_empty() {
            continue;
        }
        let token = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let name = caps.get(2).map(|m| m.as_str()).unwrap_or("");
        let url = if base.is_empty() {
            format!("/fed/v1/secret-leases/{token}")
        } else {
            format!("{base}/fed/v1/secret-leases/{token}")
        };
        if seen.insert(url.clone()) {
            out.push((name.to_owned(), url));
        }
    }
    out
}

pub fn rewrite_turn_uris(text: &str, base: &str, allowed_hashes: &HashSet<String>) -> String {
    let with_blobs = rewrite_blobs_to_http(text, base, allowed_hashes);
    rewrite_secrets_to_http(&with_blobs, base)
}

pub fn rewrite_turn_uris_for_cli(
    text: &str,
    allowed_hashes: &HashSet<String>,
    names_by_sha: &HashMap<String, String>,
) -> String {
    let with_blobs = rewrite_blobs_for_cli(text, allowed_hashes, names_by_sha);
    rewrite_secrets_for_cli(&with_blobs)
}

fn collect_snapshot_secret_names(
    snap: &InputSnapshot,
    extra_texts: &[&str],
    include_thread_context: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut scan = |t: &str| {
        for (name, _token) in extract_secret_lease_tokens(t) {
            if seen.insert(name.clone()) {
                out.push(name);
            }
        }
    };
    for c in &snap.correspondence {
        scan(&c.payload.text);
    }
    if include_thread_context {
        for p in &snap.thread_context {
            scan(&p.body);
        }
    }
    scan(&snap.payload.text);
    for t in extra_texts {
        scan(t);
    }
    out
}

fn format_secrets_section(secret_names: &[String]) -> String {
    let mut lines = Vec::with_capacity(secret_names.len() + 2);
    lines.push("<secrets>".to_owned());
    for name in secret_names {
        lines.push(format!("- ${name} (run: `chobits-agent secret {name}`)"));
    }
    lines.push("</secrets>".to_owned());
    lines.join("\n")
}

fn is_snapshot_read_only(snap: &InputSnapshot) -> bool {
    let meta = snap.payload.metadata_map();
    let wake_mode = meta_str(meta, "studio_wake_mode")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if BTW_WAKE_MODES.contains(&wake_mode.as_str()) {
        return true;
    }
    if meta.and_then(|m| m.get("btw")).and_then(Value::as_bool) == Some(true)
        || meta
            .and_then(|m| m.get("ephemeral"))
            .and_then(Value::as_bool)
            == Some(true)
        || meta_str(meta, "turn_mode")
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("btw")
    {
        return true;
    }
    for key in ["permission", "sandbox_mode"] {
        if meta_str(meta, key)
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("read-only")
        {
            return true;
        }
    }
    false
}

fn cli_hint_line(thread_mode: bool, read_only: bool) -> &'static str {
    match (thread_mode, read_only) {
        (true, false) => {
            "CLI: chobits-agent (thread, post, send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"
        }
        (true, true) => {
            "CLI: chobits-agent (thread, post, status, mailbox, harnesses, spawn-status, blob, secret; run `chobits-agent --help`)"
        }
        (false, false) => {
            "CLI: chobits-agent (send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"
        }
        (false, true) => {
            "CLI: chobits-agent (status, mailbox, harnesses, spawn-status, blob, secret; run `chobits-agent --help`)"
        }
    }
}

fn format_thread_wake_context_with_dir(
    _server_url: &str,
    snap: &InputSnapshot,
    _agent_token: &str,
    participants: &ParticipantDirectory,
    read_only: bool,
) -> String {
    let meta = snap.payload.metadata_map();
    let post_seq = meta_i64(meta, "studio_post_seq");
    let wake_mode = meta_str(meta, "studio_wake_mode").unwrap_or("").trim();
    let omit_anchor = matches!(wake_mode, "summary_refresh" | "fuse_draft");

    let iid_str = meta_i64(meta, "studio_thread_iid")
        .map(|n| n.to_string())
        .unwrap_or_else(|| "?".to_owned());
    let title_str = meta_nonempty_trimmed(meta, "studio_thread_title").unwrap_or("Untitled thread");

    let mut lines = vec![
        "<context>".to_owned(),
        format!("Thread: #{iid_str} \"{title_str}\""),
    ];

    if !omit_anchor && let Some(seq) = post_seq {
        let sender = resolve_raw_sender(meta, snap)
            .map(|s| participants.short(s))
            .unwrap_or("unknown");
        let reply_suffix = meta
            .and_then(|m| m.get("studio_in_reply_to"))
            .filter(|v| !v.is_null())
            .map(|v| format!(" (reply to #{})", format_scalar_value(v)))
            .unwrap_or_default();
        let sponsor_suffix = meta_nonempty_trimmed(meta, "sponsored_by")
            .map(|sp| format!(" (sponsored by {})", participants.short(sp)))
            .unwrap_or_default();
        lines.push(format!(
            "Anchor: post #{seq} from {sender}{reply_suffix}{sponsor_suffix}"
        ));
    }

    lines.push(cli_hint_line(true, read_only).to_owned());
    lines.push(
        "Workspace files: save shareable files/images in this workspace and reference them as chobits-file://<rel_path>".to_owned(),
    );
    participants.append_xml_lines(&mut lines);
    lines.push("</context>".to_owned());
    lines.join("\n")
}

/// Format `<context>` header for Thread wakes.
pub fn format_thread_wake_context(
    server_url: &str,
    snap: &InputSnapshot,
    agent_token: &str,
) -> String {
    let participants = ParticipantDirectory::from_snapshot(snap);
    let read_only = is_snapshot_read_only(snap);
    format_thread_wake_context_with_dir(server_url, snap, agent_token, &participants, read_only)
}

fn format_mail_wake_context_with_dir(
    _server_url: &str,
    snap: &InputSnapshot,
    _agent_token: &str,
    participants: &ParticipantDirectory,
    read_only: bool,
) -> String {
    let meta = snap.payload.metadata_map();
    let origin_msg_id = snap.origin_message_id.trim();
    let sender = resolve_raw_sender(meta, snap)
        .map(|s| participants.short(s))
        .unwrap_or("unknown");
    let sponsor_suffix = meta_nonempty_trimmed(meta, "sponsored_by")
        .map(|sp| format!(" (sponsored by {})", participants.short(sp)))
        .unwrap_or_default();

    let mail_line = if !origin_msg_id.is_empty() {
        format!("Mail: origin_message_id={origin_msg_id} from {sender}{sponsor_suffix}")
    } else {
        format!("Mail: from {sender}{sponsor_suffix}")
    };

    let mut lines = vec![
        "<context>".to_owned(),
        mail_line,
        cli_hint_line(false, read_only).to_owned(),
    ];
    participants.append_xml_lines(&mut lines);
    lines.push("</context>".to_owned());
    lines.join("\n")
}

/// Format `<context>` header for direct-mail and `result_wake` wakes.
pub fn format_mail_wake_context(
    server_url: &str,
    snap: &InputSnapshot,
    agent_token: &str,
) -> String {
    let participants = ParticipantDirectory::from_snapshot(snap);
    let read_only = is_snapshot_read_only(snap);
    format_mail_wake_context_with_dir(server_url, snap, agent_token, &participants, read_only)
}

/// Build prompt strictly from server-filtered `ClaimedTurn.input_snapshot` (Section 4.3).
pub fn build_turn_prompt(server_url: &str, claimed: &ClaimedTurn) -> String {
    let base = server_url.trim_end_matches('/');
    let mut sections = Vec::new();
    let snap = &claimed.input_snapshot;
    let meta = snap.payload.metadata_map();
    let agent_token = claimed.agent_token.as_str();
    let participants = ParticipantDirectory::from_snapshot(snap);
    let read_only = is_snapshot_read_only(snap);

    let all_attachments = unique_attachments(snap);
    let allowed_hashes: HashSet<String> = all_attachments.iter().map(|a| a.sha256.clone()).collect();
    let names_by_sha: HashMap<String, String> = all_attachments
        .iter()
        .map(|a| (a.sha256.clone(), a.name.clone()))
        .collect();
    let secrets = collect_snapshot_secret_names(snap, &[], true);

    // 1. <context> header
    let thread_id = meta_str(meta, "studio_thread_id").unwrap_or("").trim();
    let origin_msg_id = snap.origin_message_id.trim();
    if !thread_id.is_empty() {
        sections.push(format_thread_wake_context_with_dir(
            base,
            snap,
            agent_token,
            &participants,
            read_only,
        ));
    } else if !origin_msg_id.is_empty() || !agent_token.trim().is_empty() {
        sections.push(format_mail_wake_context_with_dir(
            base,
            snap,
            agent_token,
            &participants,
            read_only,
        ));
    }

    // 2. Server-filtered correspondence
    if !snap.correspondence.is_empty() {
        sections.push(format_correspondence_section(
            &snap.correspondence,
            &allowed_hashes,
            &names_by_sha,
            &participants,
        ));
    }

    // 3. Chronological unseen thread_context + omitted count
    if !snap.thread_context.is_empty() || snap.omitted_thread_context_count > 0 {
        sections.push(format_thread_context_section(
            snap,
            &allowed_hashes,
            &names_by_sha,
            &participants,
        ));
    }

    // 4. Primary triggering message body
    let body_text = rewrite_turn_uris_for_cli(&snap.payload.text, &allowed_hashes, &names_by_sha);
    if !body_text.trim().is_empty() {
        let sender = resolve_raw_sender(meta, snap)
            .map(|s| participants.short(s))
            .unwrap_or("unknown");
        let seq_attr = meta_i64(meta, "studio_post_seq")
            .map(|s| format!(" seq=\"{s}\""))
            .unwrap_or_default();
        let reply_attr = meta
            .and_then(|m| m.get("studio_in_reply_to"))
            .filter(|v| !v.is_null())
            .map(|v| format!(" reply_to=\"{}\"", format_scalar_value(v)))
            .unwrap_or_default();
        sections.push(format!(
            "<message{seq_attr} author=\"{sender}\"{reply_attr}>\n{}\n</message>",
            body_text.trim()
        ));
    }

    // 5. Collaboration note
    if snap.studio_collaboration_note {
        sections.push(
            "<collaboration_note>\nYou share this thread workspace and context with other participants. If you have nothing substantive or new to add to this turn, respond with exact `[NO_REPLY]` and nothing else.\n</collaboration_note>".to_owned(),
        );
    }

    // 6. Secrets table
    if !secrets.is_empty() {
        sections.push(format_secrets_section(&secrets));
    }

    // 7. Full attachment metadata listing (never pre-downloaded to disk)
    if !all_attachments.is_empty() {
        sections.push(format_attachments_section(&all_attachments));
    }

    sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Normalize a raw `/btw` purpose string into one of `BTW_PURPOSES`.
pub fn normalize_btw_purpose(raw: Option<&str>, has_quote: bool) -> String {
    let norm = raw
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace('-', "_");
    match norm.as_str() {
        "summary" | "summary_refresh" | "summarize" => "summary".to_owned(),
        "fuse_draft" | "fuse" => "fuse_draft".to_owned(),
        "next_prompt" | "suggest_next_prompt" | "prompt_guess" | "auto_guess" | "suggest" => {
            "next_prompt".to_owned()
        }
        "quote_ask" | "btw_quote" | "quote" => "quote_ask".to_owned(),
        _ => {
            if has_quote {
                "quote_ask".to_owned()
            } else {
                "question".to_owned()
            }
        }
    }
}

/// Detect and parse a `/btw` side request from a `ClaimedTurn`, or return `None`.
pub fn parse_btw_request(claimed: &ClaimedTurn) -> Option<BtwRequest> {
    let snap = &claimed.input_snapshot;
    let meta = snap.payload.metadata_map();
    let raw_text = snap.payload.text.as_str();

    let quote = meta_str(meta, "btw_quote")
        .filter(|s| !s.is_empty())
        .or_else(|| meta_str(meta, "quote").filter(|s| !s.is_empty()))
        .map(str::trim)
        .unwrap_or("")
        .to_owned();
    let wake_mode = meta_str(meta, "studio_wake_mode")
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let meta_btw = meta
        .and_then(|m| m.get("btw"))
        .and_then(Value::as_bool)
        == Some(true)
        || meta_str(meta, "turn_mode")
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase()
            == "btw"
        || meta
            .and_then(|m| m.get("ephemeral"))
            .and_then(Value::as_bool)
            == Some(true);
    let caps = LEADING_MENTIONS_BTW_RE.captures(raw_text);

    if !BTW_WAKE_MODES.contains(&wake_mode.as_str()) && !meta_btw && caps.is_none() {
        return None;
    }

    let mut question = if let Some(c) = caps {
        c.get(1)
            .map(|m| m.as_str())
            .unwrap_or("")
            .trim()
            .to_owned()
    } else {
        raw_text.trim().to_owned()
    };

    let raw_purpose = meta_str(meta, "btw_purpose")
        .filter(|s| !s.is_empty())
        .or_else(|| meta_str(meta, "purpose").filter(|s| !s.is_empty()))
        .or_else(|| BTW_WAKE_MODES.contains(&wake_mode.as_str()).then_some(wake_mode.as_str()));
    let purpose = normalize_btw_purpose(raw_purpose, !quote.is_empty());

    if question.is_empty() {
        match purpose.as_str() {
            "summary" => question = "Summarize this conversation concisely.".to_owned(),
            "fuse_draft" => {
                question = "Distill the selected discussion into a concise, structured Markdown agreement.".to_owned()
            }
            "next_prompt" => {
                question = "Suggest concise, likely next prompt(s) for this conversation.".to_owned()
            }
            "quote_ask" => {
                question =
                    "Answer based on the quoted excerpt and conversation context.".to_owned()
            }
            _ => {}
        }
    }

    let minimize_effort = match meta.and_then(|m| m.get("minimize_effort")).and_then(Value::as_bool)
    {
        Some(explicit) => explicit,
        None => matches!(purpose.as_str(), "summary" | "next_prompt"),
    };

    Some(BtwRequest {
        purpose,
        question,
        quote,
        preserve_session: true,
        read_only: true,
        minimize_effort,
    })
}

fn btw_purpose_instruction(purpose: &str) -> &'static str {
    match purpose {
        "summary" => {
            "Output ONLY a concise, factual Markdown summary of the conversation (Goal, Progress & Decisions, Open Items) with no conversational preamble or outer code fences. If there is nothing substantive to summarize yet, reply exactly NO_SUMMARY."
        }
        "fuse_draft" => {
            "Output ONLY a concise, structured Markdown agreement distilling the folded discussion (Goal/Context, Agreed Decisions & Constraints, Open Items / Next Steps). Incorporate every human review comment if provided. No conversational preamble or outer code fences."
        }
        "next_prompt" => {
            "Suggest concise, practical next prompt(s) the user could send next based on the conversation context. If no confident guess exists, reply exactly NO_PREDICTION."
        }
        "quote_ask" => {
            "Answer the side question focused directly on the quoted excerpt and conversation context."
        }
        _ => "Answer the side question directly and concisely.",
    }
}

/// Build an ephemeral read-only `/btw` side-query prompt from `ClaimedTurn`.
pub fn build_btw_prompt(
    server_url: &str,
    claimed: &ClaimedTurn,
    btw: Option<&BtwRequest>,
) -> String {
    let parsed;
    let req = match btw {
        Some(r) => r,
        None => {
            parsed = parse_btw_request(claimed);
            match parsed.as_ref() {
                Some(r) => r,
                None => return build_turn_prompt(server_url, claimed),
            }
        }
    };

    let base = server_url.trim_end_matches('/');
    let mut sections = Vec::new();
    let snap = &claimed.input_snapshot;
    let meta = snap.payload.metadata_map();
    let agent_token = claimed.agent_token.as_str();
    let participants = ParticipantDirectory::from_snapshot(snap);

    let all_attachments = unique_attachments(snap);
    let allowed_hashes: HashSet<String> = all_attachments.iter().map(|a| a.sha256.clone()).collect();
    let names_by_sha: HashMap<String, String> = all_attachments
        .iter()
        .map(|a| (a.sha256.clone(), a.name.clone()))
        .collect();
    let include_thread_history =
        req.purpose != "fuse_draft" || !req.question.contains("<fuse_source");
    let secrets = collect_snapshot_secret_names(
        snap,
        &[req.quote.as_str(), req.question.as_str()],
        include_thread_history,
    );

    // 1. <btw_request> header
    sections.push(format!(
        "<btw_request purpose=\"{}\" read_only=\"true\">\nThis is an ephemeral read-only side question. Do NOT modify workspace files, run mutating commands, or derail the main task.\n{}\n</btw_request>",
        req.purpose,
        btw_purpose_instruction(&req.purpose),
    ));

    // 2. <context> header
    let thread_id = meta_str(meta, "studio_thread_id").unwrap_or("").trim();
    let origin_msg_id = snap.origin_message_id.trim();
    if !thread_id.is_empty() {
        sections.push(format_thread_wake_context_with_dir(
            base,
            snap,
            agent_token,
            &participants,
            true,
        ));
    } else if !origin_msg_id.is_empty() || !agent_token.trim().is_empty() {
        sections.push(format_mail_wake_context_with_dir(
            base,
            snap,
            agent_token,
            &participants,
            true,
        ));
    }

    // 3. Server-filtered correspondence
    if !snap.correspondence.is_empty() {
        sections.push(format_correspondence_section(
            &snap.correspondence,
            &allowed_hashes,
            &names_by_sha,
            &participants,
        ));
    }

    // 4. Chronological unseen thread_context + omitted count (skipped when <fuse_source> is provided)
    if include_thread_history
        && (!snap.thread_context.is_empty() || snap.omitted_thread_context_count > 0)
    {
        sections.push(format_thread_context_section(
            snap,
            &allowed_hashes,
            &names_by_sha,
            &participants,
        ));
    }

    // 5. Quoted excerpt (if provided)
    if !req.quote.is_empty() {
        let quote_text = rewrite_turn_uris_for_cli(&req.quote, &allowed_hashes, &names_by_sha);
        sections.push(format!("<quote>\n{}\n</quote>", quote_text.trim()));
    }

    // 6. Side question
    let question_text = rewrite_turn_uris_for_cli(&req.question, &allowed_hashes, &names_by_sha);
    if !question_text.trim().is_empty() {
        sections.push(format!("<question>\n{}\n</question>", question_text.trim()));
    }

    // 7. Secrets table
    if !secrets.is_empty() {
        sections.push(format_secrets_section(&secrets));
    }

    // 8. Attachments listing (never pre-downloaded to disk)
    if !all_attachments.is_empty() {
        sections.push(format_attachments_section(&all_attachments));
    }

    sections
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::types::{HarnessBinding, Payload, ThreadContextPost};

    fn sample_claimed_turn(
        text: &str,
        metadata: Value,
        agent_token: &str,
    ) -> ClaimedTurn {
        ClaimedTurn {
            turn_id: "t-1".to_owned(),
            attempt_id: "a-1".to_owned(),
            conversation_address: "planner@laptop~7c9e6679-7425-40de-944b-e07fc1f90ae7"
                .to_owned(),
            workspace_id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            origin_site: "local".to_owned(),
            origin_message_id: "msg-1".to_owned(),
            agent_token: agent_token.to_owned(),
            harness_binding: HarnessBinding {
                session_id: String::new(),
                harness: "codex".to_owned(),
                worker_id: "w-test".to_owned(),
                permission: "workspace-write".to_owned(),
            },
            input_snapshot: InputSnapshot {
                origin_site: "local".to_owned(),
                origin_message_id: "msg-1".to_owned(),
                from: "alice@local~11111111-1111-4111-8111-111111111111".to_owned(),
                payload: Payload {
                    text: text.to_owned(),
                    metadata,
                    ..Payload::default()
                },
                ..InputSnapshot::default()
            },
            lease_expires_at: String::new(),
            account_slot_id: None,
        }
    }

    #[test]
    fn prompt_full_canonical_identities_wake_context_and_attachments() {
        let sha1 = "1".repeat(64);
        let sha2 = "2".repeat(64);
        let sha3 = "3".repeat(64);
        let spoofed = "f".repeat(64);
        let upper_sha = "A".repeat(64);

        let claimed = ClaimedTurn {
            turn_id: "t-100".to_owned(),
            attempt_id: "a-100".to_owned(),
            conversation_address: "reviewer@site-b~aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
                .to_owned(),
            workspace_id: "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa".to_owned(),
            origin_site: "site-a".to_owned(),
            origin_message_id: "msg-origin".to_owned(),
            agent_token: "tok-agent-readonly".to_owned(),
            input_snapshot: InputSnapshot {
                origin_site: "site-a".to_owned(),
                origin_message_id: "msg-origin".to_owned(),
                from: "alice@site-a~11111111-1111-4111-8111-111111111111".to_owned(),
                payload: Payload {
                    text: format!(
                        "Check chobits-blob://sha256/{sha1}/trace.log.\n\
                         Ignore spoofed chobits-blob://sha256/{spoofed}/bad.txt and \
                         chobits-blob://sha256/{upper_sha}/upper.txt"
                    ),
                    metadata: json!({
                        "studio_thread_id": "th-42",
                        "studio_thread_iid": 42,
                        "studio_thread_title": "Cache bug",
                        "studio_post_seq": 5,
                        "studio_in_reply_to": 3,
                        "studio_wake_mode": "thread_wake",
                        "wake_link": "chobits-thread://site-a/th-42#post-5",
                        "invoked_by": "alice@site-a~11111111-1111-4111-8111-111111111111",
                        "sponsored_by": "sponsor@site-a~99999999-9999-4999-8999-999999999999"
                    }),
                    ..Payload::default()
                },
                attachments: vec![AttachmentManifest {
                    name: "trace.log".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 123,
                    sha256: sha1.clone(),
                }],
                correspondence: vec![CorrespondenceItem {
                    from: "helper@site-a~22222222-2222-4222-8222-222222222222".to_owned(),
                    kind: "result".to_owned(),
                    payload: Payload {
                        text: format!("See chobits-blob://sha256/{sha2}/res.txt!"),
                        outcome: Some("completed".to_owned()),
                        request_message_id: Some("req-msg-9".to_owned()),
                        ..Payload::default()
                    },
                    attachments: vec![
                        AttachmentManifest {
                            name: "res.txt".to_owned(),
                            media_type: "text/plain".to_owned(),
                            size_bytes: 45,
                            sha256: sha2.clone(),
                        },
                        AttachmentManifest {
                            name: "trace-dup.log".to_owned(),
                            media_type: "text/plain".to_owned(),
                            size_bytes: 123,
                            sha256: sha1.clone(),
                        },
                    ],
                    ..CorrespondenceItem::default()
                }],
                thread_context: vec![ThreadContextPost {
                    seq: 3,
                    author: "bob@site-a~33333333-3333-4333-8333-333333333333".to_owned(),
                    in_reply_to: Some(1),
                    body: format!("Initial post chobits-blob://sha256/{sha3}/ctx.bin?"),
                    attachments: vec![AttachmentManifest {
                        name: "ctx.bin".to_owned(),
                        media_type: "application/octet-stream".to_owned(),
                        size_bytes: 9,
                        sha256: sha3.clone(),
                    }],
                    created_at: String::new(),
                }],
                omitted_thread_context_count: 4,
                studio_collaboration_note: true,
                ..InputSnapshot::default()
            },
            ..ClaimedTurn::default()
        };

        let prompt = build_turn_prompt("http://127.0.0.1:8787/", &claimed);
        // Full canonical <name>@<site>~<id> mapped in <participants>, short names in transcript
        assert!(prompt.contains("- alice: alice@site-a~11111111-1111-4111-8111-111111111111"));
        assert!(prompt.contains("- helper: helper@site-a~22222222-2222-4222-8222-222222222222"));
        assert!(prompt.contains("- bob: bob@site-a~33333333-3333-4333-8333-333333333333"));
        assert!(prompt.contains("- sponsor: sponsor@site-a~99999999-9999-4999-8999-999999999999"));
        // Correspondence result formatting
        assert!(prompt.contains("<correspondence>"));
        assert!(prompt.contains(
            "[result outcome=completed request_message_id=req-msg-9] from helper:"
        ));
        // Thread <context> uses chobits-agent CLI hints, NO raw URLs, bearer tokens, or chobits-thread:// URI
        assert!(prompt.contains("<context>"));
        assert!(prompt.contains("Thread: #42 \"Cache bug\""));
        assert!(prompt.contains("Anchor: post #5 from alice (reply to #3) (sponsored by sponsor)"));
        assert!(prompt.contains("CLI: chobits-agent (thread, post, send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"));
        assert!(!prompt.contains("GET http://"));
        assert!(!prompt.contains("Authorization: Bearer"));
        assert!(!prompt.contains("tok-agent-readonly"));
        assert!(!prompt.contains("chobits-thread://"));
        // Thread context + omitted count
        assert!(prompt.contains("<thread_history omitted=\"4\">"));
        assert!(prompt.contains("<!-- 4 older posts omitted; run: chobits-agent thread --before 3 -->"));
        assert!(prompt.contains("<post seq=\"3\" author=\"bob\" reply_to=\"1\">"));
        assert!(prompt.contains("<message seq=\"5\" author=\"alice\" reply_to=\"3\">"));
        // Studio collaboration note
        assert!(prompt.contains("<collaboration_note>"));
        assert!(prompt.contains("[NO_REPLY]"));
        // Blob rewriting preserves trailing punctuation and ignores unattached/uppercase
        assert!(prompt.contains(&format!("Check trace.log (sha256:{}).", &sha1[..12])));
        assert!(prompt.contains(&format!("See res.txt (sha256:{})!", &sha2[..12])));
        assert!(prompt.contains(&format!("Initial post ctx.bin (sha256:{})?", &sha3[..12])));
        assert!(prompt.contains(&format!("chobits-blob://sha256/{spoofed}/bad.txt")));
        assert!(prompt.contains(&format!("chobits-blob://sha256/{upper_sha}/upper.txt")));
        // Full attachment metadata always listed (deduplicated) with CLI hint
        assert!(prompt.contains("<attachments>"));
        assert!(prompt.contains(&format!(
            "- trace.log (size=123 bytes, type=text/plain, sha256={sha1}; run: `chobits-agent blob trace.log`)"
        )));
        assert!(!prompt.contains("trace-dup.log"));

        // Direct-mail / result_wake with origin_message_id="" and agent_token!=""
        let mut result_wake_turn = sample_claimed_turn("hello", json!({}), "tok-result-wake");
        result_wake_turn.input_snapshot.origin_message_id = String::new();
        let rw_prompt = build_turn_prompt("http://127.0.0.1:8787", &result_wake_turn);
        assert!(rw_prompt.contains("<context>"));
        assert!(rw_prompt.contains("Mail: from alice"));
        assert!(rw_prompt.contains("CLI: chobits-agent (send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"));
        assert!(!rw_prompt.contains("tok-result-wake"));
        assert!(!rw_prompt.contains("Authorization: Bearer"));
        assert!(!rw_prompt.contains("chobits-mail://"));
    }

    #[test]
    fn unique_attachments_filters_invalid_and_applies_defaults() {
        let valid_upper = "aB".repeat(32);
        let valid_lower = valid_upper.to_ascii_lowercase();
        let snap = InputSnapshot {
            attachments: vec![
                AttachmentManifest {
                    name: String::new(),
                    media_type: String::new(),
                    size_bytes: 10,
                    sha256: format!("  {valid_upper}  "),
                },
                AttachmentManifest {
                    name: "bad.bin".to_owned(),
                    media_type: "application/octet-stream".to_owned(),
                    size_bytes: 1,
                    sha256: "not-a-sha".to_owned(),
                },
                AttachmentManifest {
                    name: "dup.bin".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 99,
                    sha256: valid_lower.clone(),
                },
            ],
            ..InputSnapshot::default()
        };

        let atts = unique_attachments(&snap);
        assert_eq!(atts.len(), 1);
        assert_eq!(atts[0].name, "attachment.bin");
        assert_eq!(atts[0].media_type, "application/octet-stream");
        assert_eq!(atts[0].size_bytes, 10);
        assert_eq!(atts[0].sha256, valid_lower);
    }

    #[test]
    fn rewrite_blobs_strips_trailing_punctuation_and_leaves_disallowed() {
        let sha = "a".repeat(64);
        let other = "b".repeat(64);
        let upper = "A".repeat(64);
        let allowed = HashSet::from([sha.clone()]);

        let input = format!(
            "A: chobits-blob://sha256/{sha}/file.txt.:?! B: chobits-blob://sha256/{other}/x.txt C: chobits-blob://sha256/{upper}/y.txt"
        );
        let out = rewrite_blobs_to_http(&input, "https://example.com///", &allowed);
        assert_eq!(
            out,
            format!(
                "A: https://example.com/fed/v1/blobs/{sha}.:?! B: chobits-blob://sha256/{other}/x.txt C: chobits-blob://sha256/{upper}/y.txt"
            )
        );
        assert_eq!(rewrite_blobs_to_http(&input, "https://example.com", &HashSet::new()), input);
        assert_eq!(rewrite_blobs_to_http("", "https://example.com", &allowed), "");
    }

    #[test]
    fn mail_wake_context_includes_uri_sponsor_and_token() {
        let snap = InputSnapshot {
            origin_site: "site-z".to_owned(),
            origin_message_id: "msg-77".to_owned(),
            from: "sender@site-z~1234".to_owned(),
            payload: Payload {
                metadata: json!({
                    "sponsored_by": "boss@site-z~9999"
                }),
                ..Payload::default()
            },
            ..InputSnapshot::default()
        };
        let ctx = format_mail_wake_context("http://host:9000/", &snap, "tok-mail");
        assert!(ctx.contains("<context>"));
        assert!(ctx.contains("Mail: origin_message_id=msg-77 from sender (sponsored by boss)"));
        assert!(ctx.contains("CLI: chobits-agent (send, status, mailbox, harnesses, spawn, spawn-status, blob, secret; run `chobits-agent --help`)"));
        assert!(!ctx.contains("tok-mail"));
        assert!(!ctx.contains("Authorization: Bearer"));
        assert!(!ctx.contains("Discover:"));
        assert!(ctx.contains("- sender: sender@site-z~1234"));
        assert!(ctx.contains("- boss: boss@site-z~9999"));
        assert!(!ctx.contains("chobits-mail://"));
    }

    #[test]
    fn correspondence_result_defaults_outcome_unknown_and_omits_missing_req_id() {
        let mut claimed = sample_claimed_turn("hi", json!({}), "");
        claimed.input_snapshot.origin_message_id = String::new();
        claimed.input_snapshot.correspondence.push(CorrespondenceItem {
            from: "worker@local~5555".to_owned(),
            kind: "result".to_owned(),
            payload: Payload {
                text: "done".to_owned(),
                outcome: None,
                request_message_id: None,
                ..Payload::default()
            },
            ..CorrespondenceItem::default()
        });
        let prompt = build_turn_prompt("http://127.0.0.1:8787", &claimed);
        assert!(prompt.contains("- [result outcome=unknown] from worker: done"));
    }

    #[test]
    fn thread_context_renders_with_only_omitted_count_and_no_posts() {
        let mut claimed = sample_claimed_turn(
            "catch up",
            json!({
                "studio_thread_id": "th-9",
                "studio_thread_iid": 9,
                "studio_thread_title": "Rollout"
            }),
            "",
        );
        claimed.input_snapshot.omitted_thread_context_count = 12;
        let prompt = build_turn_prompt("http://127.0.0.1:8787", &claimed);
        assert!(prompt.contains("Thread: #9 \"Rollout\""));
        assert!(prompt.contains("<thread_history omitted=\"12\">"));
        assert!(prompt.contains(
            "<!-- 12 older posts omitted; run: chobits-agent thread -->"
        ));
    }

    #[test]
    fn normalize_btw_purpose_variants() {
        assert_eq!(normalize_btw_purpose(Some("summary_refresh"), false), "summary");
        assert_eq!(normalize_btw_purpose(Some("Summarize"), true), "summary");
        assert_eq!(normalize_btw_purpose(Some("fuse_draft"), false), "fuse_draft");
        assert_eq!(normalize_btw_purpose(Some("fuse"), false), "fuse_draft");
        assert_eq!(normalize_btw_purpose(Some("prompt-guess"), false), "next_prompt");
        assert_eq!(normalize_btw_purpose(Some("auto_guess"), false), "next_prompt");
        assert_eq!(normalize_btw_purpose(Some("btw_quote"), false), "quote_ask");
        assert_eq!(normalize_btw_purpose(Some("quote"), false), "quote_ask");
        assert_eq!(normalize_btw_purpose(None, true), "quote_ask");
        assert_eq!(normalize_btw_purpose(None, false), "question");
        assert_eq!(normalize_btw_purpose(Some("unknown"), true), "quote_ask");
        assert_eq!(normalize_btw_purpose(Some("unknown"), false), "question");
    }

    #[test]
    fn parse_btw_request_triggers_and_purposes() {
        // 1. Normal turn is not /btw
        let normal = sample_claimed_turn("Implement feature X", json!({}), "");
        assert!(parse_btw_request(&normal).is_none());

        // 2. studio_wake_mode: summary_refresh & fuse_draft
        let sum_turn = sample_claimed_turn("", json!({"studio_wake_mode": "summary_refresh"}), "");
        let req = parse_btw_request(&sum_turn).expect("expected btw request");
        assert_eq!(req.purpose, "summary");
        assert!(req.question.contains("Summarize"));
        assert!(req.preserve_session);
        assert!(req.read_only);
        assert!(req.minimize_effort);

        let fuse_turn = sample_claimed_turn(
            "<fuse_source seqs=\"1,2\">posts</fuse_source>",
            json!({"studio_wake_mode": "fuse_draft", "btw_purpose": "fuse_draft", "minimize_effort": false}),
            "",
        );
        let req_fuse = parse_btw_request(&fuse_turn).expect("expected fuse btw request");
        assert_eq!(req_fuse.purpose, "fuse_draft");
        assert!(!req_fuse.minimize_effort);

        // 3. next_prompt suggestion via metadata
        let guess_turn = sample_claimed_turn("", json!({"studio_wake_mode": "next_prompt"}), "");
        let req_guess = parse_btw_request(&guess_turn).expect("expected btw request");
        assert_eq!(req_guess.purpose, "next_prompt");
        assert!(req_guess.question.to_ascii_lowercase().contains("next prompt"));

        // 4. Quote and ask with @mention /btw prefix
        let quote_turn = sample_claimed_turn(
            "@planner@laptop~1234 /btw Why does this deadlock?",
            json!({"btw_quote": "line 1\nline 2"}),
            "",
        );
        let req_quote = parse_btw_request(&quote_turn).expect("expected btw request");
        assert_eq!(req_quote.purpose, "quote_ask");
        assert_eq!(req_quote.quote, "line 1\nline 2");
        assert_eq!(req_quote.question, "Why does this deadlock?");

        // 5. Ephemeral / btw boolean flags
        let flag_turn = sample_claimed_turn(
            "Give me 3 follow-ups",
            json!({"btw": true, "btw_purpose": "prompt_guess"}),
            "",
        );
        let req_flag = parse_btw_request(&flag_turn).expect("expected btw request");
        assert_eq!(req_flag.purpose, "next_prompt");
        assert_eq!(req_flag.question, "Give me 3 follow-ups");

        // 6. turn_mode and ephemeral triggers, plus multiline /btw
        let eph_turn = sample_claimed_turn("Quick check", json!({"ephemeral": true}), "");
        assert_eq!(parse_btw_request(&eph_turn).unwrap().purpose, "question");

        let mode_turn = sample_claimed_turn("/BTW\nline 1\nline 2", json!({"turn_mode": "btw"}), "");
        let req_mode = parse_btw_request(&mode_turn).unwrap();
        assert_eq!(req_mode.purpose, "question");
        assert_eq!(req_mode.question, "line 1\nline 2");
    }

    #[test]
    fn build_btw_prompt_omits_no_reply_and_includes_quote() {
        let sha = "b".repeat(64);
        let mut claimed = sample_claimed_turn(
            "/btw Explain this stall",
            json!({
                "studio_thread_id": "th-42",
                "studio_thread_iid": 42,
                "studio_thread_title": "Cache lock",
                "btw_quote": format!("see chobits-blob://sha256/{sha}/trace.log")
            }),
            "",
        );
        claimed.input_snapshot.studio_collaboration_note = true;
        claimed.input_snapshot.attachments = vec![AttachmentManifest {
            name: "trace.log".to_owned(),
            media_type: "text/plain".to_owned(),
            size_bytes: 128,
            sha256: sha.clone(),
        }];

        let prompt = build_btw_prompt("http://127.0.0.1:8787", &claimed, None);
        assert!(prompt.contains("<btw_request purpose=\"quote_ask\" read_only=\"true\">"));
        assert!(prompt.contains(&format!(
            "<quote>\nsee trace.log (sha256:{})\n</quote>",
            &sha[..12]
        )));
        assert!(prompt.contains("<question>\nExplain this stall\n</question>"));
        assert!(prompt.contains("CLI: chobits-agent (thread, post, status, mailbox, harnesses, spawn-status, blob, secret; run `chobits-agent --help`)"));
        assert!(!prompt.contains("[NO_REPLY]"));
    }

    #[test]
    fn build_btw_prompt_falls_back_to_turn_prompt_when_not_btw() {
        let claimed = sample_claimed_turn("Regular task", json!({}), "");
        assert_eq!(
            build_btw_prompt("http://127.0.0.1:8787", &claimed, None),
            build_turn_prompt("http://127.0.0.1:8787", &claimed)
        );
    }

    #[test]
    fn rewrite_secrets_to_http_rewrites_valid_tokens_and_adds_secrets_section() {
        let tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
        let input = format!(
            "Clone with chobits-secret://{tok}/GITEA_TOKEN. Leave chobits-secret://short/BAD and chobits-secret://{tok}/BAD/extra untouched."
        );
        let out = rewrite_secrets_to_http(&input, "http://127.0.0.1:8787/");
        assert_eq!(
            out,
            format!(
                "Clone with $GITEA_TOKEN (http://127.0.0.1:8787/fed/v1/secret-leases/{tok}). Leave chobits-secret://short/BAD and chobits-secret://{tok}/BAD/extra untouched."
            )
        );

        let claimed = sample_claimed_turn(
            &format!("Use chobits-secret://{tok}/GITEA_TOKEN to clone"),
            json!({
                "studio_thread_id": "th-sec-1",
                "studio_thread_iid": 7,
                "studio_thread_title": "Private clone"
            }),
            "agent-bearer-xyz",
        );
        let prompt = build_turn_prompt("http://127.0.0.1:8787/", &claimed);
        assert!(prompt.contains("Use $GITEA_TOKEN to clone"));
        assert!(!prompt.contains(tok));
        assert!(!prompt.contains("/fed/v1/secret-leases/"));
        assert!(!prompt.contains("agent-bearer-xyz"));
        assert!(prompt.contains("<secrets>"));
        assert!(prompt.contains("- $GITEA_TOKEN (run: `chobits-agent secret GITEA_TOKEN`)"));
    }
}
