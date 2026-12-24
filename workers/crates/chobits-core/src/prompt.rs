//! Prompt construction, blob URI rewriting, wake-up context formatting, and `/btw` parsing.

use std::collections::HashSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::types::{AttachmentManifest, ClaimedTurn, CorrespondenceItem, InputSnapshot};

const CHOBITS_BLOB_PREFIX: &str = "chobits-blob://sha256/";
const MIN_BLOB_URI_WITH_PATH: usize = CHOBITS_BLOB_PREFIX.len() + 64 + 2;

static CHOBITS_BLOB_URI_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"chobits-blob://sha256/([0-9a-f]{64})/[^\s\)\]\}>"'`,;]+"#)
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
    "btw",
    "next_prompt",
    "suggest_next_prompt",
    "prompt_guess",
    "quote_ask",
    "btw_quote",
];

pub const BTW_PURPOSES: &[&str] = &["summary", "next_prompt", "quote_ask", "question"];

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

fn effective_origin_site(snap: &InputSnapshot) -> &str {
    let site = snap.origin_site.trim();
    if site.is_empty() { "local" } else { site }
}

fn resolve_raw_sender<'a>(meta: Option<&'a Map<String, Value>>, snap: &'a InputSnapshot) -> Option<&'a str> {
    meta_str(meta, "invoked_by")
        .filter(|s| !s.is_empty())
        .or_else(|| (!snap.from.is_empty()).then_some(snap.from.as_str()))
}

fn format_correspondence_section(
    header: &str,
    corrs: &[CorrespondenceItem],
    base: &str,
    allowed_hashes: &HashSet<String>,
) -> String {
    let mut lines = Vec::with_capacity(corrs.len() + 1);
    lines.push(header.to_owned());
    for c in corrs {
        let c_text = rewrite_turn_uris(&c.payload.text, base, allowed_hashes);
        let c_from = if c.from.is_empty() {
            "unknown"
        } else {
            c.from.as_str()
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
    lines.join("\n")
}

fn format_thread_context_section(
    snap: &InputSnapshot,
    meta: Option<&Map<String, Value>>,
    thread_id: &str,
    base: &str,
    allowed_hashes: &HashSet<String>,
    header_label: &str,
) -> String {
    let iid_str = meta
        .and_then(|m| m.get("studio_thread_iid"))
        .filter(|v| !v.is_null())
        .map(format_scalar_value)
        .unwrap_or_else(|| "?".to_owned());
    let title_str = meta_str(meta, "studio_thread_title").unwrap_or("");

    let mut tc_lines = Vec::with_capacity(snap.thread_context.len() + 3);
    tc_lines.push(format!("Thread #{iid_str} ({title_str}) — {header_label}:"));
    if snap.omitted_thread_context_count > 0 {
        tc_lines.push(format!(
            "[{} older unseen post(s) omitted due to context cap; GET {base}/fed/v1/threads/{thread_id} for full history]",
            snap.omitted_thread_context_count
        ));
    }
    for p in &snap.thread_context {
        let reply_tag = p
            .in_reply_to
            .map(|r| format!(" (reply to #{r})"))
            .unwrap_or_default();
        let p_text = rewrite_turn_uris(&p.body, base, allowed_hashes);
        tc_lines.push(format!(
            "[#{}{reply_tag} @{}]: {}",
            p.seq,
            p.author,
            p_text.trim()
        ));
    }
    tc_lines.push("---".to_owned());
    tc_lines.join("\n")
}

fn format_attachments_section(all_attachments: &[AttachmentManifest], base: &str) -> String {
    let mut att_lines = Vec::with_capacity(all_attachments.len() + 1);
    att_lines.push("Attachments (download via curl from url if needed):".to_owned());
    for att in all_attachments {
        att_lines.push(format!(
            "- {} (size={} bytes, type={}, sha256={}, url={base}/fed/v1/blobs/{})",
            att.name, att.size_bytes, att.media_type, att.sha256, att.sha256
        ));
    }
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

/// Rewrite `chobits-secret://<lease_token>/<SECRET_NAME>` capability URIs into Markdown links
/// `[${SECRET_NAME}]({server_url}/fed/v1/secret-leases/<lease_token>)`.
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
            format!("[${name}]({base}/fed/v1/secret-leases/{token})")
        })
        .into_owned()
}

fn rewrite_turn_uris(text: &str, base: &str, allowed_hashes: &HashSet<String>) -> String {
    let with_blobs = rewrite_blobs_to_http(text, base, allowed_hashes);
    rewrite_secrets_to_http(&with_blobs, base)
}

fn has_valid_secret_uri(text: &str) -> bool {
    text.contains("chobits-secret://")
        && CHOBITS_SECRET_URI_RE
            .captures_iter(text)
            .any(|caps| caps.get(3).map(|m| m.as_str()).unwrap_or("").is_empty())
}

fn snapshot_contains_secret_leases(snap: &InputSnapshot, extra_texts: &[&str]) -> bool {
    has_valid_secret_uri(&snap.payload.text)
        || snap
            .correspondence
            .iter()
            .any(|c| has_valid_secret_uri(&c.payload.text))
        || snap
            .thread_context
            .iter()
            .any(|p| has_valid_secret_uri(&p.body))
        || extra_texts.iter().any(|t| has_valid_secret_uri(t))
}

fn append_secret_lease_auth_hint(mut wake_ctx: String, agent_token: &str, has_secrets: bool) -> String {
    if has_secrets && !agent_token.is_empty() {
        wake_ctx.push_str(&format!(
            "\nSecret leases: curl -fsSL -H \"Authorization: Bearer {agent_token}\" <secret_lease_url> returns the raw text/plain secret value (time- and access-count bounded)"
        ));
    }
    wake_ctx
}

/// Format `[Wake-up Context]` header for Thread wakes.
pub fn format_thread_wake_context(
    server_url: &str,
    snap: &InputSnapshot,
    agent_token: &str,
) -> String {
    let base = server_url.trim_end_matches('/');
    let meta = snap.payload.metadata_map();
    let thread_id = meta_str(meta, "studio_thread_id").unwrap_or("").trim();
    let post_seq = meta_i64(meta, "studio_post_seq");
    let frag = post_seq.map(|s| format!("#post-{s}")).unwrap_or_default();
    let origin_site = effective_origin_site(snap);

    let canonical_uri = meta_nonempty_trimmed(meta, "wake_link")
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("chobits-thread://{origin_site}/{thread_id}{frag}"));
    let http_api_url = if !base.is_empty() {
        format!("{base}/fed/v1/threads/{thread_id}{frag}")
    } else {
        canonical_uri.clone()
    };
    let thread_get_url = if !base.is_empty() {
        format!("{base}/fed/v1/threads/{thread_id}")
    } else {
        canonical_uri.clone()
    };
    let discover_url = if !base.is_empty() {
        format!("{base}/fed/v1/discover")
    } else {
        "/fed/v1/discover".to_owned()
    };

    let mut details = vec![format!("URI: {canonical_uri}")];
    if let Some(iid) = meta_i64(meta, "studio_thread_iid") {
        let title_part = meta_nonempty_trimmed(meta, "studio_thread_title")
            .map(|t| format!(" \"{t}\""))
            .unwrap_or_default();
        details.push(format!("Thread #{iid}{title_part}"));
    }
    if let Some(seq) = post_seq {
        details.push(format!("post #{seq}"));
    }
    if let Some(in_reply_to) = meta
        .and_then(|m| m.get("studio_in_reply_to"))
        .filter(|v| !v.is_null())
    {
        details.push(format!("in reply to #{}", format_scalar_value(in_reply_to)));
    }
    if let Some(sender) = resolve_raw_sender(meta, snap)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        details.push(format!("from {sender}"));
    }
    if let Some(sponsor) = meta_nonempty_trimmed(meta, "sponsored_by") {
        details.push(format!("sponsored by {sponsor}"));
    }

    let mut lines = vec![
        "[Wake-up Context]".to_owned(),
        format!(
            "Original wake-up message: {http_api_url} ({})",
            details.join(" · ")
        ),
        format!("Thread API: GET {thread_get_url}"),
        format!("Discover API: GET {discover_url}"),
        "Workspace files: save shareable files/images in this workspace and reference them as chobits-file://<rel_path>".to_owned(),
    ];
    if !agent_token.is_empty() {
        lines.push(format!(
            "Authorization: Bearer {agent_token} (use for read-only Thread, discover, and blob GET requests)"
        ));
    }
    lines.join("\n")
}

/// Format `[Wake-up Context]` header for direct-mail and `result_wake` wakes.
pub fn format_mail_wake_context(
    server_url: &str,
    snap: &InputSnapshot,
    agent_token: &str,
) -> String {
    let base = server_url.trim_end_matches('/');
    let meta = snap.payload.metadata_map();
    let origin_site = effective_origin_site(snap);
    let origin_msg_id = snap.origin_message_id.trim();
    let sender = resolve_raw_sender(meta, snap)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown");
    let sponsor = meta_nonempty_trimmed(meta, "sponsored_by");
    let discover_url = if !base.is_empty() {
        format!("{base}/fed/v1/discover")
    } else {
        "/fed/v1/discover".to_owned()
    };

    let mut details = Vec::new();
    if !origin_msg_id.is_empty() {
        details.push(format!("origin_message_id={origin_msg_id}"));
    }
    details.push(format!("from {sender}"));
    if let Some(sp) = sponsor {
        details.push(format!("sponsored by {sp}"));
    }

    let mut lines = vec!["[Wake-up Context]".to_owned()];
    if !origin_msg_id.is_empty() {
        let mail_uri = format!("chobits-mail://{origin_site}/{origin_msg_id}");
        lines.push(format!(
            "Original wake-up message: {mail_uri} ({})",
            details.join(" · ")
        ));
    } else {
        lines.push(format!("Wake-up context: {}", details.join(" · ")));
    }
    lines.push(format!("Discover API: GET {discover_url}"));
    if !agent_token.is_empty() {
        lines.push(format!(
            "Authorization: Bearer {agent_token} (use for read-only /fed/v1/blobs/{{sha256}} and /fed/v1/discover GET requests)"
        ));
    }
    lines.join("\n")
}

/// Build prompt strictly from server-filtered `ClaimedTurn.input_snapshot` (Section 4.3).
pub fn build_turn_prompt(server_url: &str, claimed: &ClaimedTurn) -> String {
    let base = server_url.trim_end_matches('/');
    let mut sections = Vec::new();
    let snap = &claimed.input_snapshot;
    let meta = snap.payload.metadata_map();
    let agent_token = claimed.agent_token.as_str();

    let all_attachments = unique_attachments(snap);
    let allowed_hashes: HashSet<String> = all_attachments.iter().map(|a| a.sha256.clone()).collect();

    // 1. Server-filtered correspondence
    if !snap.correspondence.is_empty() {
        sections.push(format_correspondence_section(
            "New mailbox correspondence since last turn:",
            &snap.correspondence,
            base,
            &allowed_hashes,
        ));
    }

    // 2. [Wake-up Context] header
    let has_secrets = snapshot_contains_secret_leases(snap, &[]);
    let thread_id = meta_str(meta, "studio_thread_id").unwrap_or("").trim();
    let origin_msg_id = snap.origin_message_id.trim();
    if !thread_id.is_empty() {
        sections.push(append_secret_lease_auth_hint(
            format_thread_wake_context(base, snap, agent_token),
            agent_token,
            has_secrets,
        ));
    } else if !origin_msg_id.is_empty() || !agent_token.is_empty() {
        sections.push(append_secret_lease_auth_hint(
            format_mail_wake_context(base, snap, agent_token),
            agent_token,
            has_secrets,
        ));
    }

    // 3. Chronological unseen thread_context + omitted count
    if !snap.thread_context.is_empty() || snap.omitted_thread_context_count > 0 {
        sections.push(format_thread_context_section(
            snap,
            meta,
            thread_id,
            base,
            &allowed_hashes,
            "unseen thread context since your last turn (chronological)",
        ));
    }

    // 4. Primary turn message body
    let body_text = rewrite_turn_uris(&snap.payload.text, base, &allowed_hashes);
    if !body_text.is_empty() {
        sections.push(body_text);
    }

    // 5. Studio collaboration note
    if snap.studio_collaboration_note {
        sections.push(
            "[Studio Collaboration Note: You share this thread workspace and context with other participants. If you have nothing substantive or new to add to this turn, respond with exact `[NO_REPLY]` and nothing else.]".to_owned(),
        );
    }

    // 6. Full attachment metadata listing (never pre-downloaded to disk)
    if !all_attachments.is_empty() {
        sections.push(format_attachments_section(&all_attachments, base));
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

    let all_attachments = unique_attachments(snap);
    let allowed_hashes: HashSet<String> = all_attachments.iter().map(|a| a.sha256.clone()).collect();

    // 1. [BTW Side Request] header
    sections.push(
        [
            format!(
                "[BTW Side Request] (purpose={}, ephemeral, read-only)",
                req.purpose
            ),
            "This is an ephemeral read-only side question. Do NOT modify workspace files, run mutating commands, or derail the main task.".to_owned(),
            btw_purpose_instruction(&req.purpose).to_owned(),
        ]
        .join("\n"),
    );

    // 2. Server-filtered correspondence
    if !snap.correspondence.is_empty() {
        sections.push(format_correspondence_section(
            "Mailbox correspondence context:",
            &snap.correspondence,
            base,
            &allowed_hashes,
        ));
    }

    // 3. [Wake-up Context] header
    let has_secrets =
        snapshot_contains_secret_leases(snap, &[req.quote.as_str(), req.question.as_str()]);
    let thread_id = meta_str(meta, "studio_thread_id").unwrap_or("").trim();
    let origin_msg_id = snap.origin_message_id.trim();
    if !thread_id.is_empty() {
        sections.push(append_secret_lease_auth_hint(
            format_thread_wake_context(base, snap, agent_token),
            agent_token,
            has_secrets,
        ));
    } else if !origin_msg_id.is_empty() || !agent_token.is_empty() {
        sections.push(append_secret_lease_auth_hint(
            format_mail_wake_context(base, snap, agent_token),
            agent_token,
            has_secrets,
        ));
    }

    // 4. Chronological unseen thread_context + omitted count
    if !snap.thread_context.is_empty() || snap.omitted_thread_context_count > 0 {
        sections.push(format_thread_context_section(
            snap,
            meta,
            thread_id,
            base,
            &allowed_hashes,
            "thread context (chronological)",
        ));
    }

    // 5. Quoted excerpt (if provided)
    if !req.quote.is_empty() {
        let quote_text = rewrite_turn_uris(&req.quote, base, &allowed_hashes);
        let quoted_lines = quote_text
            .lines()
            .map(|ln| format!("> {ln}"))
            .collect::<Vec<_>>()
            .join("\n");
        sections.push(format!("Quoted excerpt:\n{quoted_lines}"));
    }

    // 6. Side question
    let question_text = rewrite_turn_uris(&req.question, base, &allowed_hashes);
    if !question_text.is_empty() {
        sections.push(format!("Side question:\n{question_text}"));
    }

    // 7. Attachments listing (never pre-downloaded to disk)
    if !all_attachments.is_empty() {
        sections.push(format_attachments_section(&all_attachments, base));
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
        // Full canonical <name>@<site>~<id> preserved everywhere
        assert!(prompt.contains("alice@site-a~11111111-1111-4111-8111-111111111111"));
        assert!(prompt.contains("helper@site-a~22222222-2222-4222-8222-222222222222"));
        assert!(prompt.contains("bob@site-a~33333333-3333-4333-8333-333333333333"));
        assert!(prompt.contains("sponsor@site-a~99999999-9999-4999-8999-999999999999"));
        // Correspondence result formatting
        assert!(prompt.contains(
            "[result outcome=completed request_message_id=req-msg-9] from helper@site-a~22222222-2222-4222-8222-222222222222"
        ));
        // Thread Wake-up Context + Bearer token
        assert!(prompt.contains("[Wake-up Context]"));
        assert!(prompt.contains("http://127.0.0.1:8787/fed/v1/threads/th-42#post-5"));
        assert!(prompt.contains("chobits-thread://site-a/th-42#post-5"));
        assert!(prompt.contains("Thread #42 \"Cache bug\""));
        assert!(prompt.contains("in reply to #3"));
        assert!(prompt.contains("http://127.0.0.1:8787/fed/v1/discover"));
        assert!(prompt.contains("Authorization: Bearer tok-agent-readonly"));
        // Thread context + omitted count
        assert!(prompt.contains("4 older unseen post(s) omitted"));
        assert!(prompt.contains(
            "[#3 (reply to #1) @bob@site-a~33333333-3333-4333-8333-333333333333]:"
        ));
        // Studio collaboration note
        assert!(prompt.contains("[NO_REPLY]"));
        // Blob rewriting preserves trailing punctuation and ignores unattached/uppercase
        assert!(prompt.contains(&format!("Check http://127.0.0.1:8787/fed/v1/blobs/{sha1}.")));
        assert!(prompt.contains(&format!("See http://127.0.0.1:8787/fed/v1/blobs/{sha2}!")));
        assert!(
            prompt.contains(&format!(
                "Initial post http://127.0.0.1:8787/fed/v1/blobs/{sha3}?"
            ))
        );
        assert!(prompt.contains(&format!("chobits-blob://sha256/{spoofed}/bad.txt")));
        assert!(prompt.contains(&format!("chobits-blob://sha256/{upper_sha}/upper.txt")));
        // Full attachment metadata always listed (deduplicated)
        assert!(prompt.contains(&format!(
            "- trace.log (size=123 bytes, type=text/plain, sha256={sha1}, url=http://127.0.0.1:8787/fed/v1/blobs/{sha1})"
        )));
        assert!(!prompt.contains("trace-dup.log"));

        // Direct-mail / result_wake with origin_message_id="" and agent_token!=""
        let mut result_wake_turn = sample_claimed_turn("hello", json!({}), "tok-result-wake");
        result_wake_turn.input_snapshot.origin_message_id = String::new();
        let rw_prompt = build_turn_prompt("http://127.0.0.1:8787", &result_wake_turn);
        assert!(rw_prompt.contains("[Wake-up Context]"));
        assert!(rw_prompt.contains("Wake-up context: from alice@local~11111111-1111-4111-8111-111111111111"));
        assert!(rw_prompt.contains("Authorization: Bearer tok-result-wake"));
        assert!(rw_prompt.contains("http://127.0.0.1:8787/fed/v1/discover"));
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
        assert!(ctx.contains("[Wake-up Context]"));
        assert!(ctx.contains(
            "Original wake-up message: chobits-mail://site-z/msg-77 (origin_message_id=msg-77 · from sender@site-z~1234 · sponsored by boss@site-z~9999)"
        ));
        assert!(ctx.contains("Discover API: GET http://host:9000/fed/v1/discover"));
        assert!(ctx.contains(
            "Authorization: Bearer tok-mail (use for read-only /fed/v1/blobs/{sha256} and /fed/v1/discover GET requests)"
        ));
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
        assert!(prompt.contains("- [result outcome=unknown] from worker@local~5555: done"));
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
        assert!(prompt.contains(
            "Thread #9 (Rollout) — unseen thread context since your last turn (chronological):"
        ));
        assert!(prompt.contains(
            "[12 older unseen post(s) omitted due to context cap; GET http://127.0.0.1:8787/fed/v1/threads/th-9 for full history]"
        ));
    }

    #[test]
    fn normalize_btw_purpose_variants() {
        assert_eq!(normalize_btw_purpose(Some("summary_refresh"), false), "summary");
        assert_eq!(normalize_btw_purpose(Some("Summarize"), true), "summary");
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

        // 2. studio_wake_mode: summary_refresh
        let sum_turn = sample_claimed_turn("", json!({"studio_wake_mode": "summary_refresh"}), "");
        let req = parse_btw_request(&sum_turn).expect("expected btw request");
        assert_eq!(req.purpose, "summary");
        assert!(req.question.contains("Summarize"));
        assert!(req.preserve_session);
        assert!(req.read_only);
        assert!(req.minimize_effort);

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
        assert!(prompt.contains("[BTW Side Request] (purpose=quote_ask, ephemeral, read-only)"));
        assert!(prompt.contains("Quoted excerpt:"));
        assert!(prompt.contains(&format!("> see http://127.0.0.1:8787/fed/v1/blobs/{sha}")));
        assert!(prompt.contains("Side question:\nExplain this stall"));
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
    fn rewrite_secrets_to_http_rewrites_valid_tokens_and_adds_wake_hint() {
        let tok = "AbCdEfGhIjKlMnOpQrStUvWxYz0123456789_-abcd";
        let input = format!(
            "Clone with chobits-secret://{tok}/GITEA_TOKEN. Leave chobits-secret://short/BAD and chobits-secret://{tok}/BAD/extra untouched."
        );
        let out = rewrite_secrets_to_http(&input, "http://127.0.0.1:8787/");
        assert_eq!(
            out,
            format!(
                "Clone with [$GITEA_TOKEN](http://127.0.0.1:8787/fed/v1/secret-leases/{tok}). Leave chobits-secret://short/BAD and chobits-secret://{tok}/BAD/extra untouched."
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
        assert!(prompt.contains(&format!(
            "[$GITEA_TOKEN](http://127.0.0.1:8787/fed/v1/secret-leases/{tok})"
        )));
        assert!(prompt.contains(
            "Secret leases: curl -fsSL -H \"Authorization: Bearer agent-bearer-xyz\" <secret_lease_url>"
        ));
    }
}
