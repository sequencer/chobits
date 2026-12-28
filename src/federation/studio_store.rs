//! Chobits v3 Studio Domain, Threads, Memberships, Invitations, Mentions, Fuse,
//! Summaries, Worker Catalog, Agent Spawn Requests & Activity Views
//! (`docs/architecture.md`, `docs/server-spec.md` §3, §5, §8.1).

use crate::federation::FederationEngine;
use crate::federation::blobs::markdown_code_ranges;
use crate::federation::crypto::sha256_hex;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, to_json};
use crate::federation::types::{
    Actor, Address, AttachmentManifest, FedError, FedResult, HarnessBinding, HarnessModelSpec,
    PROTOCOL_VERSION, RevisionEffect, ThreadOpPayload, ThreadRef, ThreadRole, WorkerCatalogEntry,
    new_uuid_v4, same_account_id,
};
use crate::federation::workspace_fs::ensure_thread_workspace_tx;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use uuid::Uuid;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

pub fn validate_idempotency_key_header(raw: Option<&str>) -> FedResult<Option<String>> {
    let Some(val) = raw else {
        return Ok(None);
    };
    let trimmed = val.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed.bytes().all(|b| (0x20..=0x7e).contains(&b))
    {
        return Err(FedError::BadRequest(
            "Idempotency-Key must be 1..=128 printable ASCII characters".into(),
        ));
    }
    Ok(Some(trimmed.to_owned()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioLiveEvent {
    pub seq: i64,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    pub payload: Value,
    pub emitted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadTimelineItemDto {
    pub seq: i64,
    pub author: String,
    pub in_reply_to: Option<i64>,
    pub body: String,
    pub mentions: Vec<String>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default)]
    pub skipped_targets: Vec<String>,
    pub attachments: Vec<AttachmentManifest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_wake_id: Option<String>,
    pub hop_depth: u32,
    pub is_agreement: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fused_into_seq: Option<i64>,
    pub fused_source_seqs: Vec<i64>,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "unreadFor")]
    pub unread_for: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "unhandledMentionFor")]
    pub unhandled_mention_for: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateThreadReq {
    pub title: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub participants: Vec<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub summary_agent: Option<String>,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default, alias = "attach_refs")]
    pub attach_refs: Vec<String>,
    #[serde(default, alias = "secret_lease_ids")]
    pub secret_lease_ids: Vec<String>,
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub empty_workspace: bool,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub spawn_agent: Option<SpawnAgentDirectReq>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateThreadReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
    #[serde(default)]
    pub pinned: Option<bool>,
}

/// Attachment element accepted on `SubmitPostReq`: either a safe `chobits-blob://` URI reference
/// or a manifest object (both validated against private staging or prior thread publication).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttachmentInput {
    Ref(String),
    Manifest(AttachmentManifest),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitPostReq {
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default, alias = "in_reply_to")]
    pub in_reply_to: Option<i64>,
    #[serde(default)]
    pub attachments: Vec<AttachmentInput>,
    #[serde(default, alias = "attach_refs")]
    pub attach_refs: Vec<String>,
    #[serde(default, alias = "secret_lease_ids")]
    pub secret_lease_ids: Vec<String>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default, alias = "skipped_targets")]
    pub skipped_targets: Vec<String>,
}

impl SubmitPostReq {
    pub fn split_attachments(&self) -> (Vec<String>, Vec<AttachmentManifest>) {
        let mut refs = self.attach_refs.clone();
        let mut manifests = Vec::new();
        for item in &self.attachments {
            match item {
                AttachmentInput::Ref(r) => refs.push(r.clone()),
                AttachmentInput::Manifest(m) => manifests.push(m.clone()),
            }
        }
        (refs, manifests)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateInvitationReq {
    pub invitee: String,
    #[serde(default = "default_talk")]
    pub role: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub disclose_history_confirmed: bool,
}

fn default_talk() -> String {
    "talk".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideInvitationReq {
    pub decision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateParticipantReq {
    #[serde(default)]
    pub role: Option<String>,
    #[serde(default)]
    pub trigger_policy: Option<String>,
    #[serde(default)]
    pub subscribed: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateFuseDraftReq {
    pub source_seqs: Vec<i64>,
    #[serde(default)]
    pub agent_address: Option<String>,
    #[serde(default)]
    pub draft_markdown: Option<String>,
    #[serde(default)]
    pub instruction: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateFuseDraftReq {
    pub draft_markdown: String,
    #[serde(default)]
    pub comments: Option<Vec<Value>>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReviseFuseDraftReq {
    #[serde(default)]
    pub comment: Option<String>,
    #[serde(default)]
    pub comments: Vec<Value>,
    #[serde(default)]
    pub draft_markdown: Option<String>,
    #[serde(default)]
    pub instruction: Option<String>,
    #[serde(default)]
    pub agent_address: Option<String>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitFuseDraftReq {
    #[serde(default)]
    pub draft_markdown: Option<String>,
    #[serde(default)]
    pub expected_version: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAgentSpawnReq {
    #[serde(default)]
    pub worker_address: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub initial_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideSpawnRequestReq {
    pub decision: String,
    #[serde(default)]
    pub decision_note: Option<String>,
    #[serde(default)]
    pub worker_address: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnAgentDirectReq {
    #[serde(default)]
    pub thread_id: String,
    #[serde(default)]
    pub worker_address: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default)]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub account_slot_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub initial_members: Vec<UpsertMemberReq>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProjectReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default, deserialize_with = "super::types::deserialize_double_option", skip_serializing_if = "Option::is_none")]
    pub color: Option<Option<String>>,
    #[serde(default)]
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMemberReq {
    pub address: String,
    #[serde(default = "default_talk")]
    pub permission: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertWikiPageReq {
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default, alias = "group")]
    pub group_name: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatePreferencesReq {
    #[serde(default)]
    pub theme: Option<String>,
    #[serde(default)]
    pub locale: Option<String>,
    #[serde(default)]
    pub editor_word_wrap: Option<bool>,
    #[serde(default)]
    pub compare_side_by_side: Option<bool>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertDraftReq {
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub empty_workspace: bool,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub summary_agent: Option<String>,
    #[serde(default)]
    pub spawn_agent: Option<SpawnAgentDirectReq>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSummaryReq {
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSummaryAgentReq {
    pub summary_agent: Option<String>,
}

/// Extract mention tokens outside inline code spans and fenced code blocks (`server-spec.md` §5.1).
/// An `@` preceded by `[A-Za-z0-9._~-]` is part of an existing token and ignored.
pub fn parse_mention_tokens(text: &str) -> Vec<String> {
    let code_ranges = markdown_code_ranges(text);
    let in_code = |off: usize| code_ranges.iter().any(|&(s, e)| off >= s && off < e);
    let is_addr_char = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'@' | b'~');
    let is_prev_word = |b: u8| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'~');

    let bytes = text.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    while i < bytes.len() {
        if bytes[i] == b'@' && !in_code(i) {
            if i > 0 && is_prev_word(bytes[i - 1]) {
                i += 1;
                continue;
            }
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && is_addr_char(bytes[end]) {
                end += 1;
            }
            // Trim trailing sentence punctuation like `.`, `-` if followed by whitespace/end.
            let mut token = &text[start..end];
            while token.ends_with('.') {
                token = &token[..token.len() - 1];
            }
            if !token.is_empty() {
                out.push(token.to_owned());
            }
            i = end;
        } else {
            i += 1;
        }
    }
    out
}

/// Resolve a mention token against active thread memberships (`@name@site~id`, `@name@site`, `@name`).
fn resolve_mention_membership<'a>(
    token: &str,
    members: &'a [(String, Address, String, String)], // (membership_id, addr, kind, trigger_policy)
) -> Option<&'a (String, Address, String, String)> {
    // 1. Exact full canonical address `<name>@<site>~<id>` (matched by immutable (site, id)).
    if let Ok(parsed) = Address::from_str(token) {
        if parsed.is_account() {
            return members.iter().find(|(_, addr, _, _)| same_account_id(addr, &parsed));
        }
        // 2. `<name>@<site>` (must be unique among active members at `site`).
        let matches: Vec<_> = members
            .iter()
            .filter(|(_, addr, _, _)| {
                addr.site == parsed.site && addr.short_name().eq_ignore_ascii_case(parsed.short_name())
            })
            .collect();
        return if matches.len() == 1 {
            Some(matches[0])
        } else {
            None
        };
    }

    // 3. Bare `<name>` (must be unique among active members).
    let matches: Vec<_> = members
        .iter()
        .filter(|(_, addr, _, _)| addr.short_name().eq_ignore_ascii_case(token))
        .collect();
    if matches.len() == 1 {
        Some(matches[0])
    } else {
        None
    }
}

fn post_attention_suppressed(silent: bool, skipped_targets: &[String], viewer: &Address) -> bool {
    silent
        || skipped_targets.iter().any(|target| {
            Address::from_str(target).is_ok_and(|addr| same_account_id(&addr, viewer))
        })
}

fn validate_skipped_targets(targets: &[String]) -> FedResult<()> {
    for target in targets {
        if !Address::from_str(target).is_ok_and(|addr| addr.is_account()) {
            return Err(FedError::BadRequest(
                "skippedTargets must contain canonical account addresses".into(),
            ));
        }
    }
    Ok(())
}

pub(crate) fn validate_agent_name(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(FedError::with_code(
            400,
            "invalid_name",
            format!("Invalid agent name '{trimmed}': allowed [A-Za-z0-9._-]"),
            None,
        ));
    }
    if trimmed.eq_ignore_ascii_case("deleted") {
        return Err(FedError::with_code(
            409,
            "name_taken",
            "Account name 'deleted' is permanently reserved",
            None,
        ));
    }
    Ok(trimmed.to_owned())
}

impl FederationEngine {
    /// Resolve a local route thread identifier (`local_id` or home `thread_id`) inside an existing tx.
    pub(crate) async fn resolve_thread_ref_tx(
        &self,
        tx: &mut SqliteConnection,
        route_id: &str,
    ) -> FedResult<(String, ThreadRef)> {
        if let Some((tref, _)) = ThreadRef::parse_uri(route_id) {
            let local_id: Option<String> = sqlx::query_scalar(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            let lid = local_id.ok_or_else(|| FedError::NotFound(format!("Thread '{route_id}' not found")))?;
            return Ok((lid, tref));
        }

        let row = sqlx::query(
            "SELECT local_id, home_site, thread_id FROM threads
             WHERE site_id = $1 AND (local_id = $2 OR (home_site = $1 AND thread_id = $2))
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(route_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread '{route_id}' not found")))?;

        Ok((
            row.try_get("local_id")?,
            ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            },
        ))
    }

    /// Resolve a local route thread identifier (`local_id` or home `thread_id`) into `(local_id, ThreadRef)`.
    pub async fn resolve_thread_ref(&self, route_id: &str) -> FedResult<(String, ThreadRef)> {
        let mut conn = self.db.pool().acquire().await?;
        self.resolve_thread_ref_tx(&mut conn, route_id).await
    }

    /// Reject raw `chobits-secret://` capability URIs in shared text (Finding 5).
    pub(crate) fn reject_raw_secret_uris(text: &str) -> FedResult<()> {
        if text.to_ascii_lowercase().contains("chobits-secret://") {
            return Err(FedError::BadRequest(
                "Raw chobits-secret:// lease credentials must not be placed in shared thread text; \
                 reference secret names and bind leases locally."
                    .into(),
            ));
        }
        Ok(())
    }

    /// Look up `(target_address, wake_id)` pairs for scheduled wake IDs within a thread (R07).
    pub(crate) async fn resolve_wake_targets_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        wake_ids: &[String],
    ) -> FedResult<Vec<(String, String)>> {
        let mut out = Vec::with_capacity(wake_ids.len());
        for wid in wake_ids {
            if let Some(addr) = sqlx::query_scalar::<_, String>(
                "SELECT target_address FROM thread_wakes
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(wid)
            .fetch_optional(&mut *tx)
            .await?
            {
                out.push((addr, wid.clone()));
            }
        }
        Ok(out)
    }

    /// Bind actor-owned local secret leases out-of-band to a concrete thread, post/wake, and recipient (R07, S §2.1).
    pub(crate) async fn bind_secret_leases_tx(
        &self,
        tx: &mut SqliteConnection,
        actor: &Actor,
        thread: &ThreadRef,
        post_seq: Option<i64>,
        wake_targets: &[(String, String)],
        lease_ids: &[String],
    ) -> FedResult<()> {
        if lease_ids.is_empty() {
            return Ok(());
        }
        let owner = actor.address.as_canonical();
        for lid in lease_ids {
            let trimmed = lid.trim();
            if trimmed.is_empty() {
                continue;
            }
            let row = sqlx::query(
                "SELECT home_site, thread_id, post_seq, target_agent_address, wake_id
                 FROM secret_leases
                 WHERE site_id = $1 AND id = $2 AND lower(owner_address) = lower($3) AND revoked = 0",
            )
            .bind(self.site_id())
            .bind(trimmed)
            .bind(&owner)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                FedError::Forbidden(format!(
                    "Secret lease '{trimmed}' does not exist, is revoked, or is not owned by caller"
                ))
            })?;
            let existing_hs: Option<String> = row.try_get("home_site")?;
            let existing_tid: Option<String> = row.try_get("thread_id")?;
            let existing_seq: Option<i64> = row.try_get("post_seq")?;
            let existing_target: Option<String> = row.try_get("target_agent_address")?;
            let existing_wake: Option<String> = row.try_get("wake_id")?;

            // Never allow re-binding a lease to a different thread or different post_seq (R07).
            if let (Some(ehs), Some(etid)) = (existing_hs.as_deref(), existing_tid.as_deref())
                && (ehs != thread.home_site || etid != thread.thread_id)
            {
                return Err(FedError::conflict(format!(
                    "Secret lease '{trimmed}' is already bound to a different thread"
                )));
            }
            if let (Some(es), Some(ps)) = (existing_seq, post_seq)
                && es != ps
            {
                return Err(FedError::conflict(format!(
                    "Secret lease '{trimmed}' is already bound to post #{es}"
                )));
            }

            let (bind_target, bind_wake) = if let Some(ref cur_t) = existing_target {
                let matched_wake = wake_targets
                    .iter()
                    .find(|(addr, _)| addr.eq_ignore_ascii_case(cur_t))
                    .map(|(_, wid)| wid.clone());
                (cur_t.clone(), existing_wake.or(matched_wake))
            } else if wake_targets.len() == 1 {
                (wake_targets[0].0.clone(), Some(wake_targets[0].1.clone()))
            } else if wake_targets.is_empty() {
                return Err(FedError::BadRequest(format!(
                    "Secret lease '{trimmed}' requires an explicit target agent recipient"
                )));
            } else {
                return Err(FedError::conflict(format!(
                    "Secret lease '{trimmed}' is ambiguous across multiple target agents; specify targetAgentAddress when minting"
                )));
            };

            sqlx::query(
                "UPDATE secret_leases
                 SET home_site = $4, thread_id = $5,
                     post_seq = COALESCE($6, post_seq),
                     target_agent_address = $7,
                     wake_id = COALESCE($8, wake_id)
                 WHERE site_id = $1 AND id = $2 AND lower(owner_address) = lower($3) AND revoked = 0",
            )
            .bind(self.site_id())
            .bind(trimmed)
            .bind(&owner)
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(post_seq)
            .bind(&bind_target)
            .bind(bind_wake.as_deref())
            .execute(&mut *tx)
            .await?;
        }
        Ok(())
    }

    /// Validate and resolve every attachment reference and manifest against private actor+thread staging
    /// or prior publication in the exact same ThreadRef (Finding 10).
    pub(crate) async fn validate_and_resolve_attachments_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Address,
        attach_refs: &[String],
        raw_manifests: &[AttachmentManifest],
    ) -> FedResult<Vec<AttachmentManifest>> {
        use crate::federation::blobs::{CHOBITS_BLOB_PREFIX, sanitize_attachment_name};
        let mut out: Vec<AttachmentManifest> = Vec::new();
        let mut seen: BTreeSet<String> = BTreeSet::new();

        let validate_sha = |raw: &str| -> FedResult<String> {
            let s = raw.trim().to_ascii_lowercase();
            if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                return Err(FedError::BadRequest(format!(
                    "Invalid attachment sha256 digest: '{raw}'"
                )));
            }
            Ok(s)
        };

        // Helper: look up authoritative backing record in blob_stages (actor+thread) or blob_post_refs (thread).
        async fn lookup_backed(
            tx: &mut SqliteConnection,
            site_id: &str,
            thread: &ThreadRef,
            actor_canon: &str,
            sha: &str,
            fallback_name: Option<&str>,
            expected_size: Option<u64>,
        ) -> FedResult<AttachmentManifest> {
            let blob_row = sqlx::query(
                "SELECT media_type, size_bytes FROM blobs WHERE site_id = $1 AND sha256 = $2",
            )
            .bind(site_id)
            .bind(sha)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                FedError::BadRequest(format!(
                    "Attachment blob '{sha}' is not stored locally; upload it before attaching"
                ))
            })?;
            let stored_media: String = blob_row.try_get("media_type")?;
            let stored_size = blob_row.try_get::<i64, _>("size_bytes")?.max(0) as u64;
            if let Some(exp) = expected_size
                && exp != stored_size
            {
                return Err(FedError::BadRequest(format!(
                    "Attachment '{sha}' size mismatch: declared {exp} bytes, stored {stored_size} bytes"
                )));
            }

            // 1. Check private staging for this actor + thread.
            if let Some(sr) = sqlx::query(
                "SELECT name, media_type, size_bytes, format, file_count, base_commit
                 FROM blob_stages
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND lower(actor_address) = lower($4) AND sha256 = $5
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(site_id)
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(actor_canon)
            .bind(sha)
            .fetch_optional(&mut *tx)
            .await?
            {
                let staged_size = sr.try_get::<i64, _>("size_bytes")?.max(0) as u64;
                if staged_size != stored_size {
                    return Err(FedError::BadRequest(format!(
                        "Staged attachment '{sha}' size mismatch"
                    )));
                }
                let name_raw: String = sr.try_get("name")?;
                let effective_name = if !name_raw.trim().is_empty() {
                    name_raw.as_str()
                } else {
                    fallback_name.unwrap_or("attachment.bin")
                };
                return Ok(AttachmentManifest {
                    name: sanitize_attachment_name(effective_name),
                    media_type: sr.try_get("media_type")?,
                    size_bytes: stored_size,
                    sha256: sha.to_owned(),
                    format: sr.try_get("format")?,
                    file_count: sr.try_get::<Option<i64>, _>("file_count")?.map(|v| v as u64),
                    base_commit: sr.try_get("base_commit")?,
                });
            }

            // 2. Check prior publication in this exact thread.
            if let Some(pr) = sqlx::query(
                "SELECT p.attachments_json
                 FROM blob_post_refs r
                 JOIN thread_posts p
                   ON p.site_id = r.site_id AND p.home_site = r.home_site
                  AND p.thread_id = r.thread_id AND p.seq = r.post_seq
                 WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3 AND r.sha256 = $4
                 ORDER BY r.post_seq DESC LIMIT 1",
            )
            .bind(site_id)
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(sha)
            .fetch_optional(&mut *tx)
            .await?
            {
                let existing_atts: Vec<AttachmentManifest> =
                    serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                        .unwrap_or_default();
                if let Some(matched) = existing_atts
                    .into_iter()
                    .find(|a| a.sha256.eq_ignore_ascii_case(sha))
                {
                    let effective_name = if !matched.name.trim().is_empty() {
                        matched.name.as_str()
                    } else {
                        fallback_name.unwrap_or("attachment.bin")
                    };
                    return Ok(AttachmentManifest {
                        name: sanitize_attachment_name(effective_name),
                        media_type: if matched.media_type.trim().is_empty() {
                            stored_media
                        } else {
                            matched.media_type
                        },
                        size_bytes: stored_size,
                        sha256: sha.to_owned(),
                        format: matched.format,
                        file_count: matched.file_count,
                        base_commit: matched.base_commit,
                    });
                }
                return Ok(AttachmentManifest {
                    name: sanitize_attachment_name(fallback_name.unwrap_or("attachment.bin")),
                    media_type: stored_media,
                    size_bytes: stored_size,
                    sha256: sha.to_owned(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                });
            }

            Err(FedError::Forbidden(format!(
                "Attachment '{sha}' is not staged for this actor and thread or published in this thread"
            )))
        }

        let actor_canon = actor.as_canonical();
        for raw_ref in attach_refs {
            let trimmed = raw_ref.trim();
            if trimmed.is_empty() {
                continue;
            }
            let Some(rest) = trimmed.strip_prefix(CHOBITS_BLOB_PREFIX) else {
                return Err(FedError::BadRequest(format!(
                    "Invalid attachment reference '{trimmed}'; expected {CHOBITS_BLOB_PREFIX}<sha256>/<name>"
                )));
            };
            let (sha_raw, name_opt) = match rest.split_once('/') {
                Some((s, n)) => (s, Some(n)),
                None => (rest, None),
            };
            let sha = validate_sha(sha_raw)?;
            if seen.contains(&sha) {
                continue;
            }
            let manifest = lookup_backed(
                tx,
                self.site_id(),
                thread,
                &actor_canon,
                &sha,
                name_opt,
                None,
            )
            .await?;
            seen.insert(sha);
            out.push(manifest);
        }

        for m in raw_manifests {
            let sha = validate_sha(&m.sha256)?;
            if seen.contains(&sha) {
                continue;
            }
            let mut manifest = lookup_backed(
                tx,
                self.site_id(),
                thread,
                &actor_canon,
                &sha,
                Some(&m.name),
                Some(m.size_bytes),
            )
            .await?;
            if m.format.is_some() {
                manifest.format = m.format.clone();
            }
            if m.file_count.is_some() {
                manifest.file_count = m.file_count;
            }
            if m.base_commit.is_some() {
                manifest.base_commit = m.base_commit.clone();
            }
            seen.insert(sha);
            out.push(manifest);
        }

        Ok(out)
    }

    pub(crate) async fn get_project_permission_tx(
        &self,
        tx: &mut SqliteConnection,
        project_id: &str,
        actor: &Actor,
    ) -> FedResult<Option<ThreadRole>> {
        if !actor.is_human {
            return Ok(None);
        }
        let prow = sqlx::query(
            "SELECT creator FROM projects WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(pr) = prow else {
            return Ok(None);
        };
        let creator: String = pr.try_get("creator")?;
        if creator.eq_ignore_ascii_case(&actor.address.as_canonical())
            || Address::from_str(&creator)
                .ok()
                .is_some_and(|c| c.same_account_id(&actor.address))
        {
            return Ok(Some(ThreadRole::Creator));
        }
        if self.is_site_admin_tx(tx, actor).await.unwrap_or(false) {
            return Ok(Some(ThreadRole::Admin));
        }
        let mrows = sqlx::query(
            "SELECT address, permission FROM project_members WHERE project_id = $1",
        )
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut best: Option<ThreadRole> = None;
        for mr in mrows {
            let maddr: String = mr.try_get("address")?;
            let matched = maddr.eq_ignore_ascii_case(&actor.address.as_canonical())
                || Address::from_str(&maddr)
                    .ok()
                    .is_some_and(|a| a.same_account_id(&actor.address));
            if matched {
                let p: String = mr.try_get("permission")?;
                let role = ThreadRole::from_str(&p).unwrap_or(ThreadRole::Read);
                best = Some(match best {
                    Some(prev) => prev.max(role),
                    None => role,
                });
            }
        }
        Ok(best)
    }

    pub(crate) async fn get_project_permission_pool(
        &self,
        project_id: &str,
        actor: &Actor,
    ) -> FedResult<Option<ThreadRole>> {
        let mut conn = self.db.pool().acquire().await?;
        self.get_project_permission_tx(&mut conn, project_id, actor)
            .await
    }

    pub(crate) async fn get_actor_thread_role_pool(
        &self,
        thread: &ThreadRef,
        actor: &Actor,
    ) -> FedResult<Option<(String, ThreadRole)>> {
        let mut conn = self.db.pool().acquire().await?;
        self.get_actor_thread_role_tx(&mut conn, thread, actor)
            .await
    }

    pub(crate) async fn get_actor_thread_role_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Actor,
    ) -> FedResult<Option<(String, ThreadRole)>> {
        let Some(actor_id) = actor.address.discriminator_id() else {
            return Ok(None);
        };
        if thread.home_site != self.site_id() {
            let sync_state: Option<String> = sqlx::query_scalar(
                "SELECT sync_state FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            if sync_state.as_deref() == Some("revoked") {
                return Ok(None);
            }
        }

        let explicit = sqlx::query(
            "SELECT membership_id, role FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND member_site = $4 AND member_account_id = $5 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&actor.address.site)
        .bind(actor_id)
        .fetch_optional(&mut *tx)
        .await?
        .map(|r| {
            let mid: String = r.get("membership_id");
            let role_s: String = r.get("role");
            let role = ThreadRole::from_str(&role_s).unwrap_or(ThreadRole::Read);
            (mid, role)
        });

        // Home project role and site admin grants combine with explicit membership (never override lower or short-circuit).
        let mut derived_role: Option<ThreadRole> = None;
        if thread.home_site == self.site_id() && actor.is_human {
            if self.is_site_admin_tx(tx, actor).await.unwrap_or(false) {
                derived_role = Some(ThreadRole::Admin);
            }
            if let Some(proj_id) = sqlx::query_scalar::<_, Option<String>>(
                "SELECT project_id FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
                && let Some(pr) = self
                    .get_project_permission_tx(tx, &proj_id, actor)
                    .await?
            {
                let mapped = if pr == ThreadRole::Creator {
                    ThreadRole::Admin
                } else {
                    pr
                };
                derived_role = Some(match derived_role {
                    Some(prev) => prev.max(mapped),
                    None => mapped,
                });
            }
        }

        match (explicit, derived_role) {
            (Some((mid, er)), Some(dr)) => Ok(Some((mid, er.max(dr)))),
            (Some(exp), None) => Ok(Some(exp)),
            (None, Some(dr)) => Ok(Some(("project-grant".into(), dr))),
            (None, None) => Ok(None),
        }
    }

    /// Create a new home-hosted thread and optionally publish its opening post.
    pub async fn create_studio_thread(
        &self,
        actor: &Actor,
        req: CreateThreadReq,
    ) -> FedResult<Value> {
        self.create_studio_thread_idempotent(actor, req, None).await
    }

    /// Create a new home-hosted thread idempotently using an optional `Idempotency-Key` (R12, S §4.4).
    pub async fn create_studio_thread_idempotent(
        &self,
        actor: &Actor,
        req: CreateThreadReq,
        idempotency_key: Option<&str>,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human actors may create threads".into(),
            ));
        }
        let title = req.title.trim();
        if title.is_empty() {
            return Err(FedError::BadRequest("Thread title must not be empty".into()));
        }

        let initial_body = req.body.as_deref().or(req.prompt.as_deref()).unwrap_or("").trim();
        if !initial_body.is_empty() {
            Self::reject_raw_secret_uris(initial_body)?;
        }

        let actor_canon = actor.address.as_canonical();
        let intent_hash = sha256_hex(
            format!(
                "{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
                if req.empty_workspace { "create-thread-empty" } else { "create-thread" },
                title,
                initial_body,
                req.project_id.as_deref().unwrap_or(""),
                req.summary_agent.as_deref().unwrap_or(""),
                to_json(&req.labels).unwrap_or_default(),
                to_json(&req.participants).unwrap_or_default(),
                req.repo_url.as_deref().unwrap_or(""),
                req.base_ref.as_deref().unwrap_or(""),
                to_json(&req.attach_refs).unwrap_or_default(),
                to_json(&req.spawn_agent).unwrap_or_default(),
            )
            .as_bytes(),
        );

        // Validate optional spawnAgent before opening DB write lock so invalid selections
        // cannot leave an orphan thread (R14).
        let prepared_spawn = if let Some(ref spawn_req) = req.spawn_agent {
            Some(self.resolve_and_validate_direct_spawn(actor, spawn_req).await?)
        } else {
            None
        };

        // Validate optional git repo_url and base_ref before opening DB write lock (Finding 23).
        let mut validated_repo_url = match req.repo_url.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(u) => {
                crate::federation::workspace_fs::validate_git_repo_url(u)?;
                Some(u.to_owned())
            }
            None => None,
        };
        let mut validated_base_ref = match req.base_ref.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(br) => {
                super::workspace_fs::validate_git_ref(br)?;
                Some(br.to_owned())
            }
            None => None,
        };

        let thread_id = format!("th-{}", &new_uuid_v4().simple().to_string()[..12]);
        let tref = ThreadRef::new(self.site_id(), &thread_id)
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let now = now_iso();
        let creator_id = actor
            .address
            .discriminator_id()
            .ok_or_else(|| FedError::BadRequest("Creator must be an account".into()))?;
        let membership_id = new_uuid_v4().to_string();

        let mut tx = self.db.begin_write().await?;
        // Enforce Idempotency-Key atomically inside creation write tx (R12, S §4.4).
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, status_code, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = 'create-thread'
                   AND home_site = $1 AND thread_id = '' AND idempotency_key = $3",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(ikey)
            .fetch_optional(&mut *tx)
            .await?
            {
                let stored_hash: String = row.try_get("intent_hash")?;
                if stored_hash != intent_hash {
                    return Err(FedError::with_code(
                        409,
                        "idempotency_conflict",
                        "Idempotency-Key reused with different thread creation parameters",
                        None,
                    ));
                }
                let cached: Value = parse_json(&row.try_get::<String, _>("response_json")?)?;
                let existing_id = cached
                    .get("id")
                    .or_else(|| cached.get("threadId"))
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                tx.commit().await?;
                if let Some(eid) = existing_id
                    && let Ok(detail) = self.get_studio_thread_detail(actor, &eid, false).await
                {
                    return Ok(detail);
                }
                return Ok(cached);
            }
        }
        // Validate project access when assigning the new thread to a project (Finding 3).
        if let Some(ref pid) = req.project_id {
            let proj_exists: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM projects WHERE site_id = $1 AND id = $2",
            )
            .bind(self.site_id())
            .bind(pid)
            .fetch_optional(&mut *tx)
            .await?;
            if proj_exists.is_none() {
                return Err(FedError::NotFound(format!("Project '{pid}' not found")));
            }
            let pr = self.get_project_permission_tx(&mut *tx, pid, actor).await?;
            if !pr.is_some_and(|r| r.can_talk()) {
                return Err(FedError::Forbidden(
                    "Talk or admin permission on project required to create a thread in it".into(),
                ));
            }
        }

        let next_iid: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(iid), 0) + 1 FROM threads WHERE site_id = $1 AND home_site = $1",
        )
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO threads (
                local_id, site_id, home_site, thread_id, iid, project_id, title,
                status, creator, labels_json, current_seq, current_revision,
                sync_state, summary_agent, created_at, updated_at
             ) VALUES ($1, $2, $2, $1, $3, $4, $5, 'open', $6, $7, 0, 0, 'home', $8, $9, $9)",
        )
        .bind(&thread_id)
        .bind(self.site_id())
        .bind(next_iid)
        .bind(req.project_id.as_deref())
        .bind(title)
        .bind(actor.address.as_canonical())
        .bind(to_json(&req.labels)?)
        .bind(req.summary_agent.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $2, $3, $4, $5, $6, 'human', 'creator', 'mention', 1, 1, $7, $7)",
        )
        .bind(&membership_id)
        .bind(self.site_id())
        .bind(&thread_id)
        .bind(actor.address.as_canonical())
        .bind(&actor.address.site)
        .bind(creator_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let ws_id = ensure_thread_workspace_tx(&mut *tx, self.site_id(), &tref).await?;
        if req.empty_workspace && (validated_repo_url.is_some() || validated_base_ref.is_some()) {
            return Err(FedError::BadRequest("Empty workspace cannot specify a Git source".into()));
        }
        // Explicit URLs are always anonymous, even if they match the project.
        if !req.empty_workspace && validated_repo_url.is_none()
            && let Some(project) = &req.project_id
            && let Some(row) = sqlx::query("SELECT repo_url, base_ref, shallow FROM project_repositories WHERE project_id=$1")
                .bind(project).fetch_optional(&mut *tx).await?
        {
            validated_repo_url = Some(row.try_get("repo_url")?);
            validated_base_ref.get_or_insert(row.try_get("base_ref")?);
            sqlx::query("INSERT INTO workspace_repositories (workspace_id, project_id, shallow) VALUES ($1,$2,$3)")
                .bind(ws_id.to_string()).bind(project).bind(row.try_get::<bool,_>("shallow")?)
                .execute(&mut *tx).await?;
        }
        if validated_base_ref.is_some() && validated_repo_url.is_none() {
            return Err(FedError::BadRequest("Git branch requires a repository".into()));
        }
        if validated_repo_url.is_some() || validated_base_ref.is_some() {
            sqlx::query(
                "UPDATE thread_workspaces SET repo_url = $4, base_ref = $5, initialized = 0
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(validated_repo_url.as_deref())
            .bind(validated_base_ref.as_deref())
            .execute(&mut *tx)
            .await?;
        }

        // Build initial revision effects including any same-site local human initial participants
        // so replica delta replay matches a fresh snapshot (Findings 7, 16).
        let init_meta = self
            .build_thread_meta_effect_value_tx(&mut *tx, &tref)
            .await?;
        let mut init_effects = vec![
            RevisionEffect {
                collection: "thread".into(),
                key: "meta".into(),
                value: init_meta,
            },
            RevisionEffect {
                collection: "memberships".into(),
                key: membership_id.clone(),
                value: json!({
                    "membership_id": membership_id,
                    "member_address": actor.address.as_canonical(),
                    "member_site": actor.address.site,
                    "member_account_id": creator_id,
                    "member_kind": "human",
                    "role": "creator",
                    "trigger_policy": "mention",
                    "active": true,
                    "admitted_revision": 1,
                    "revoked_revision": null,
                    "created_at": now,
                    "updated_at": now,
                }),
            },
        ];

        // Admit same-site local human initial participants. Existing agents are bound to exactly
        // one ThreadRef and cannot be enrolled in another thread (Finding 7).
        for raw_p in &req.participants {
            if let Ok(paddr) = Address::from_str(raw_p)
                && paddr.is_account()
                && paddr.site == self.site_id()
                && !same_account_id(&paddr, &actor.address)
                && let Some(pid) = paddr.discriminator_id()
            {
                let is_agent = sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM agents WHERE site_id = $1 AND agent_id = $2",
                )
                .bind(self.site_id())
                .bind(pid)
                .fetch_one(&mut *tx)
                .await?
                    > 0;
                if is_agent {
                    return Err(FedError::Forbidden(format!(
                        "Existing agent '{}' is bound to another thread and cannot be added as an initial participant",
                        paddr.as_canonical()
                    )));
                }
                let mid = new_uuid_v4().to_string();
                let res = sqlx::query(
                    "INSERT OR IGNORE INTO thread_memberships (
                        membership_id, site_id, home_site, thread_id, member_address,
                        member_site, member_account_id, member_kind, role, trigger_policy,
                        active, admitted_revision, created_at, updated_at
                     ) VALUES ($1, $2, $2, $3, $4, $5, $6, 'human', 'talk', 'mention', 1, 1, $7, $7)",
                )
                .bind(&mid)
                .bind(self.site_id())
                .bind(&thread_id)
                .bind(paddr.as_canonical())
                .bind(&paddr.site)
                .bind(pid)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                if res.rows_affected() > 0 {
                    init_effects.push(RevisionEffect {
                        collection: "memberships".into(),
                        key: mid.clone(),
                        value: json!({
                            "membership_id": mid,
                            "member_address": paddr.as_canonical(),
                            "member_site": paddr.site,
                            "member_account_id": pid,
                            "member_kind": "human",
                            "role": "talk",
                            "trigger_policy": "mention",
                            "active": true,
                            "admitted_revision": 1,
                            "revoked_revision": null,
                            "created_at": now,
                            "updated_at": now,
                        }),
                    });
                }
            }
        }

        self.append_home_revision_tx(&mut *tx, &tref, init_effects, &[])
            .await?;

        // Enroll optional `spawnAgent` atomically BEFORE the opening post so mentions wake it (R14).
        if let Some(ref prepared) = prepared_spawn {
            self.insert_direct_agent_tx(&mut tx, &tref, actor, prepared, true)
                .await?;
        }

        // Validate opening post attachments strictly against pre-thread human staging
        // (home_site = local site, thread_id = '', scoped to creating actor) (Finding 10).
        let validated_atts = if !req.attach_refs.is_empty() || !req.attachments.is_empty() {
            let pre_thread = ThreadRef {
                home_site: self.site_id().to_owned(),
                thread_id: String::new(),
            };
            self.validate_and_resolve_attachments_tx(
                &mut *tx,
                &pre_thread,
                &actor.address,
                &req.attach_refs,
                &req.attachments,
            )
            .await?
        } else {
            Vec::new()
        };

        // Optional opening post.
        let mut wake_admit = false;
        let mut first_seq: Option<i64> = None;
        let mut first_wakes: Vec<String> = Vec::new();
        if !initial_body.is_empty() || !validated_atts.is_empty() {
            let (seq, _, wakes) = self
                .commit_home_post_tx(
                    &mut *tx,
                    &tref,
                    &actor.address,
                    None,
                    initial_body,
                    &validated_atts,
                    None,
                    0,
                    false,
                    None,
                    vec![],
                    false,
                    &[],
                )
                .await?;
            first_seq = Some(seq);
            wake_admit = !wakes.is_empty();
            first_wakes = wakes;
            // Consume pre-thread staging rows so they cannot be reused on another thread.
            for att in &validated_atts {
                sqlx::query(
                    "DELETE FROM blob_stages
                     WHERE site_id = $1 AND home_site = $1 AND thread_id = ''
                       AND lower(actor_address) = lower($2) AND sha256 = $3",
                )
                .bind(self.site_id())
                .bind(actor.address.as_canonical())
                .bind(&att.sha256)
                .execute(&mut *tx)
                .await?;
            }
        }
        if !req.secret_lease_ids.is_empty() {
            let wake_targets = self
                .resolve_wake_targets_tx(&mut *tx, &tref, &first_wakes)
                .await?;
            self.bind_secret_leases_tx(
                &mut *tx,
                actor,
                &tref,
                first_seq,
                &wake_targets,
                &req.secret_lease_ids,
            )
            .await?;
        }
        if let Some(ikey) = idempotency_key {
            let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
            let cache_val = json!({
                "id": thread_id,
                "homeSite": tref.home_site,
                "threadId": tref.thread_id,
            });
            sqlx::query(
                "INSERT INTO idempotency_keys (
                    site_id, actor_key, route, home_site, thread_id, idempotency_key,
                    intent_hash, peer_operation_id, status_code, response_json, expires_at
                 ) VALUES ($1, $2, 'create-thread', $1, '', $3, $4, NULL, 200, $5, $6)",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(ikey)
            .bind(&intent_hash)
            .bind(to_json(&cache_val)?)
            .bind(exp)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        if wake_admit {
            let _ = self.admit_waiting_wakes_for_thread(&tref).await;
            self.notify_wake_admission();
        }
        self.notify_outbox();
        let audience = if let Some(ref pid) = req.project_id {
            crate::federation::EventAudience::Project(pid.clone())
        } else {
            crate::federation::EventAudience::Thread(tref.clone())
        };
        self.publish_studio_event_with_audience(
            "thread_created",
            Some(&thread_id),
            req.project_id.as_deref(),
            &json!({ "id": thread_id, "homeSite": tref.home_site, "threadId": tref.thread_id }),
            audience,
        );
        self.get_studio_thread_detail(actor, &thread_id, false).await
    }

    /// Plan and insert a home post (mentions, auto wakes, thread_runs, hop limit pause) inside `tx`
    /// WITHOUT advancing the thread revision, so callers like `decide_spawn_request` can bundle it
    /// into a single atomic revision (R14, R20.1).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn plan_and_insert_home_post_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        author: &Address,
        in_reply_to: Option<i64>,
        body: &str,
        attachments: &[AttachmentManifest],
        source_wake_id: Option<&str>,
        hop_depth: u32,
        is_agreement: bool,
        reviewer: Option<&str>,
        fused_source_seqs: Vec<i64>,
        silent: bool,
        skipped_targets: &[String],
    ) -> FedResult<(i64, Vec<RevisionEffect>, Vec<(Uuid, String, Address)>)> {
        validate_skipped_targets(skipped_targets)?;
        let trow = sqlx::query(
            "SELECT status, current_seq FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread {thread} not found")))?;

        let status: String = trow.try_get("status")?;
        if status != "open" {
            return Err(FedError::with_code(
                409,
                "thread_closed",
                "Cannot post to a closed thread",
                None,
            ));
        }

        if let Some(parent_seq) = in_reply_to {
            let parent_exists: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_posts
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(parent_seq)
            .fetch_one(&mut *tx)
            .await?;
            if parent_exists == 0 {
                return Err(FedError::BadRequest(format!(
                    "Parent post #{parent_seq} does not exist in thread {thread}"
                )));
            }
        }

        let seq = trow.try_get::<i64, _>("current_seq")? + 1;
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());

        // Load active memberships for mention resolution & auto trigger policy.
        let mrows = sqlx::query(
            "SELECT membership_id, member_address, member_kind, trigger_policy
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut active_members = Vec::with_capacity(mrows.len());
        for mr in mrows {
            if let Ok(addr) = Address::from_str(&mr.try_get::<String, _>("member_address")?) {
                active_members.push((
                    mr.try_get::<String, _>("membership_id")?,
                    addr,
                    mr.try_get::<String, _>("member_kind")?,
                    mr.try_get::<String, _>("trigger_policy")?,
                ));
            }
        }

        let mut mentioned_addrs: Vec<String> = Vec::new();
        let mut wake_targets: BTreeMap<String, (String, Address)> = BTreeMap::new(); // membership_id -> (membership_id, addr)

        if !is_agreement {
            for tok in parse_mention_tokens(body) {
                if let Some((mid, maddr, mkind, _)) = resolve_mention_membership(&tok, &active_members) {
                    let canon = maddr.as_canonical();
                    if !mentioned_addrs.contains(&canon) {
                        mentioned_addrs.push(canon);
                    }
                    // Exclude self-mentions for execution.
                    if mkind == "agent"
                        && !same_account_id(maddr, author)
                        && !post_attention_suppressed(silent, skipped_targets, maddr)
                    {
                        wake_targets.insert(mid.clone(), (mid.clone(), maddr.clone()));
                    }
                }
            }
            // Add agents with automatic trigger policy.
            for (mid, maddr, mkind, tpol) in &active_members {
                if mkind == "agent"
                    && tpol == "auto"
                    && !same_account_id(maddr, author)
                    && !post_attention_suppressed(silent, skipped_targets, maddr)
                {
                    wake_targets.insert(mid.clone(), (mid.clone(), maddr.clone()));
                }
            }
        }

        sqlx::query(
            "INSERT INTO thread_posts (
                site_id, home_site, thread_id, seq, author, in_reply_to, body,
                mentions_json, attachments_json, source_wake_id, hop_depth,
                is_agreement, reviewer, fused_into_seq, fused_source_seqs_json, created_at,
                silent, skipped_targets_json
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, NULL, $14, $15, $16, $17)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .bind(author.as_canonical())
        .bind(in_reply_to)
        .bind(body)
        .bind(to_json(&mentioned_addrs)?)
        .bind(to_json(&attachments)?)
        .bind(source_wake_id)
        .bind(hop_depth as i64)
        .bind(if is_agreement { 1 } else { 0 })
        .bind(reviewer)
        .bind(to_json(&fused_source_seqs)?)
        .bind(&now)
        .bind(silent)
        .bind(to_json(&skipped_targets)?)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE threads SET current_seq = $4, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for att in attachments {
            let sha = att.sha256.trim().to_ascii_lowercase();
            sqlx::query(
                "INSERT OR IGNORE INTO blob_post_refs (site_id, home_site, thread_id, post_seq, sha256)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(seq)
            .bind(&sha)
            .execute(&mut *tx)
            .await?;
        }

        // Build revision effects (post + optional Fuse source updates + hop limit event).
        let mut effects = vec![RevisionEffect {
            collection: "posts".into(),
            key: seq.to_string(),
            value: json!({
                "seq": seq,
                "author": author.as_canonical(),
                "in_reply_to": in_reply_to,
                "body": body,
                "mentions": mentioned_addrs,
                "silent": silent,
                "skipped_targets": skipped_targets,
                "attachments": attachments,
                "source_wake_id": source_wake_id,
                "hop_depth": hop_depth,
                "is_agreement": is_agreement,
                "reviewer": reviewer,
                "fused_into_seq": null,
                "fused_source_seqs": fused_source_seqs,
                "created_at": now,
            }),
        }];

        if is_agreement {
            for src_seq in &fused_source_seqs {
                sqlx::query(
                    "UPDATE thread_posts SET fused_into_seq = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(src_seq)
                .bind(seq)
                .execute(&mut *tx)
                .await?;
                effects.push(RevisionEffect {
                    collection: "posts".into(),
                    key: src_seq.to_string(),
                    value: json!({ "seq": src_seq, "fused_into_seq": seq }),
                });
            }
        }

        let mut suppressed_by_hop_limit = false;
        let mut scheduled_wakes: Vec<(Uuid, String, Address)> = Vec::new();
        for (mid, target_addr) in wake_targets.into_values() {
            if hop_depth >= self.config.max_agent_hop_depth {
                suppressed_by_hop_limit = true;
                continue;
            }
            let wid = new_uuid_v4();
            let inserted = sqlx::query(
                "INSERT OR IGNORE INTO thread_wakes (
                    wake_id, site_id, home_site, thread_id, target_membership_id,
                    target_address, executing_site, trigger_post_seq, min_revision,
                    wake_mode, requester_address, hop_depth, request_payload_json,
                    authorized_input_hash, permission_auth_json, status, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, 'thread_wake', $9, $10, '{}', '', '{}', 'waiting', $11, $11)",
            )
            .bind(wid.hyphenated().to_string())
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&mid)
            .bind(target_addr.as_canonical())
            .bind(&target_addr.site)
            .bind(seq)
            .bind(author.as_canonical())
            .bind(hop_depth as i64)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() > 0 {
                scheduled_wakes.push((wid, mid.clone(), target_addr.clone()));
                sqlx::query(
                    "INSERT INTO thread_runs (
                        id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                        kind, agent, executing_site, triggered_by_seq, hop_depth, status,
                        started_at, duration, summary
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'thread_wake', $8, $9, $10, $11, 'waiting', $12, '0s', '')",
                )
                .bind(new_uuid_v4().to_string())
                .bind(format!("run-{}", wid.simple()))
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(wid.hyphenated().to_string())
                .bind(&mid)
                .bind(target_addr.as_canonical())
                .bind(&target_addr.site)
                .bind(seq)
                .bind(hop_depth as i64)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                effects.push(RevisionEffect {
                    collection: "runs".into(),
                    key: format!("run-{}", wid.simple()),
                    value: json!({
                        "run_id": format!("run-{}", wid.simple()),
                        "wake_id": wid.hyphenated().to_string(),
                        "membership_id": mid,
                        "kind": "thread_wake",
                        "agent": target_addr.as_canonical(),
                        "executing_site": target_addr.site,
                        "triggered_by_seq": seq,
                        "hop_depth": hop_depth,
                        "status": "waiting",
                        "publication_status": null,
                        "started_at": now,
                        "finished_at": null,
                        "duration": "0s",
                        "summary": "",
                        "produced_post_seq": null,
                    }),
                });
            }
        }

        if suppressed_by_hop_limit {
            let ev_id = new_uuid_v4().to_string();
            let detail = format!(
                "Agent hop depth limit ({}) reached at post #{seq}; downstream wakes paused.",
                self.config.max_agent_hop_depth
            );
            sqlx::query(
                "INSERT INTO thread_events (id, site_id, home_site, thread_id, revision, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, 0, $5, 'hop_depth_paused', $6, $7)",
            )
            .bind(&ev_id)
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(author.as_canonical())
            .bind(&detail)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            effects.push(RevisionEffect {
                collection: "events".into(),
                key: ev_id.clone(),
                value: json!({
                    "id": ev_id,
                    "revision": 0,
                    "actor": author.as_canonical(),
                    "action": "hop_depth_paused",
                    "detail": detail,
                    "created_at": now,
                }),
            });
        }

        Ok((seq, effects, scheduled_wakes))
    }

    /// Finalize scheduled wakes after `append_home_revision_tx` commits a revision number.
    pub(crate) async fn finalize_scheduled_wakes_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        author: &Address,
        seq: i64,
        revision: u64,
        hop_depth: u32,
        scheduled_wakes: Vec<(Uuid, String, Address)>,
    ) -> FedResult<Vec<String>> {
        let mut wake_ids = Vec::with_capacity(scheduled_wakes.len());
        for (wid, mid, target_addr) in scheduled_wakes {
            let wid_str = wid.hyphenated().to_string();
            sqlx::query(
                "UPDATE thread_wakes SET min_revision = $2
                 WHERE site_id = $3 AND home_site = $4 AND thread_id = $5 AND wake_id = $1",
            )
            .bind(&wid_str)
            .bind(revision as i64)
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .execute(&mut *tx)
            .await?;
            if target_addr.site != self.site_id() {
                let op = ThreadOpPayload {
                    version: PROTOCOL_VERSION,
                    operation_id: new_uuid_v4(),
                    origin_site: self.site_id().to_owned(),
                    destination_site: target_addr.site.clone(),
                    thread: thread.clone(),
                    actor: None,
                    membership_id: None,
                    kind: "wake".into(),
                    issued_at: Utc::now(),
                    body: json!({
                        "wake_id": wid_str,
                        "target_membership_id": mid,
                        "target_address": target_addr.as_canonical(),
                        "trigger_post_seq": seq,
                        "min_revision": revision,
                        "wake_mode": "thread_wake",
                        "requester_address": author.as_canonical(),
                        "hop_depth": hop_depth,
                    }),
                };
                self.enqueue_peer_op_tx(tx, "/threads/wake", op).await?;
            }
            wake_ids.push(wid_str);
        }
        Ok(wake_ids)
    }

    /// Commit an authored post or Fuse agreement on the home site inside the caller's write tx.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_home_post_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        author: &Address,
        in_reply_to: Option<i64>,
        body: &str,
        attachments: &[AttachmentManifest],
        source_wake_id: Option<&str>,
        hop_depth: u32,
        is_agreement: bool,
        reviewer: Option<&str>,
        fused_source_seqs: Vec<i64>,
        silent: bool,
        skipped_targets: &[String],
    ) -> FedResult<(i64, u64, Vec<String>)> {
        let (seq, effects, scheduled_wakes) = self
            .plan_and_insert_home_post_tx(
                tx,
                thread,
                author,
                in_reply_to,
                body,
                attachments,
                source_wake_id,
                hop_depth,
                is_agreement,
                reviewer,
                fused_source_seqs,
                silent,
                skipped_targets,
            )
            .await?;
        let change = self
            .append_home_revision_tx(tx, thread, effects, &[])
            .await?;
        let wake_ids = self
            .finalize_scheduled_wakes_tx(
                tx,
                thread,
                author,
                seq,
                change.revision,
                hop_depth,
                scheduled_wakes,
            )
            .await?;
        Ok((seq, change.revision, wake_ids))
    }

    /// Build a complete `RevisionEffect` for a `thread_runs` row matching `build_thread_snapshot_tx`.
    pub(crate) async fn build_run_effect_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        run_id: &str,
    ) -> FedResult<Option<RevisionEffect>> {
        let Some(r) = sqlx::query(
            "SELECT run_id, wake_id, membership_id, kind, agent, executing_site,
                    triggered_by_seq, hop_depth, status, publication_status, started_at,
                    finished_at, duration, summary, produced_post_seq
             FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND run_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(RevisionEffect {
            collection: "runs".into(),
            key: run_id.to_owned(),
            value: json!({
                "run_id": run_id,
                "wake_id": r.try_get::<Option<String>, _>("wake_id")?,
                "membership_id": r.try_get::<Option<String>, _>("membership_id")?,
                "kind": r.try_get::<String, _>("kind")?,
                "agent": r.try_get::<String, _>("agent")?,
                "executing_site": r.try_get::<String, _>("executing_site")?,
                "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                "hop_depth": r.try_get::<i64, _>("hop_depth")?,
                "status": r.try_get::<String, _>("status")?,
                "publication_status": r.try_get::<Option<String>, _>("publication_status")?,
                "started_at": r.try_get::<String, _>("started_at")?,
                "finished_at": r.try_get::<Option<String>, _>("finished_at")?,
                "duration": r.try_get::<String, _>("duration")?,
                "summary": r.try_get::<String, _>("summary")?,
                "produced_post_seq": r.try_get::<Option<i64>, _>("produced_post_seq")?,
            }),
        }))
    }

    /// Build a complete `RevisionEffect` for an `agent_spawn_requests` row matching `build_thread_snapshot_tx`.
    pub(crate) async fn build_spawn_effect_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        spawn_id: &str,
    ) -> FedResult<Option<RevisionEffect>> {
        let Some(r) = sqlx::query(
            "SELECT id, triggered_by_seq, requester_address, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, requested_name, reason,
                    initial_prompt, status, spawned_agent_address, spawned_membership_id,
                    initial_post_seq, decided_by, decided_at, decision_note, created_at, updated_at
             FROM agent_spawn_requests
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(spawn_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(RevisionEffect {
            collection: "spawn_requests".into(),
            key: spawn_id.to_owned(),
            value: json!({
                "id": spawn_id,
                "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                "requester_address": r.try_get::<String, _>("requester_address")?,
                "worker_address": r.try_get::<String, _>("worker_address")?,
                "target_site": r.try_get::<String, _>("target_site")?,
                "harness": r.try_get::<String, _>("harness")?,
                "model": r.try_get::<String, _>("model")?,
                "reasoning_effort": r.try_get::<Option<String>, _>("reasoning_effort")?,
                "sandbox_mode": r.try_get::<String, _>("sandbox_mode")?,
                "requested_name": r.try_get::<Option<String>, _>("requested_name")?,
                "reason": r.try_get::<String, _>("reason")?,
                "initial_prompt": r.try_get::<String, _>("initial_prompt")?,
                "status": r.try_get::<String, _>("status")?,
                "spawned_agent_address": r.try_get::<Option<String>, _>("spawned_agent_address")?,
                "spawned_membership_id": r.try_get::<Option<String>, _>("spawned_membership_id")?,
                "initial_post_seq": r.try_get::<Option<i64>, _>("initial_post_seq")?,
                "decided_by": r.try_get::<Option<String>, _>("decided_by")?,
                "decided_at": r.try_get::<Option<String>, _>("decided_at")?,
                "decision_note": r.try_get::<Option<String>, _>("decision_note")?,
                "created_at": r.try_get::<String, _>("created_at")?,
                "updated_at": r.try_get::<String, _>("updated_at")?,
            }),
        }))
    }

    /// Retire all outstanding work (wakes, holds, turns, runs, pending spawns, drafting Fuse drafts)
    /// when a thread closes on home or replica (R06, S §§4.4, 5.1).
    pub(crate) async fn retire_thread_work_on_close_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        now_str: &str,
        now_ms: i64,
    ) -> FedResult<(Vec<String>, Vec<String>)> {
        sqlx::query(
            "UPDATE thread_wakes SET status = 'cancelled', updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('held', 'waiting', 'admitted')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE execution_holds SET status = 'invalidated', decided_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        // Fence in-flight attempts by clearing agent_token_hash; cancel queued/reconciling turns immediately.
        sqlx::query(
            "UPDATE turn_attempts SET agent_token_hash = NULL
             WHERE site_id = $1 AND turn_id IN (
                 SELECT id FROM turns WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND status IN ('queued', 'claimed', 'running', 'reconciling')
             )",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE turns SET cancel_requested_at = COALESCE(cancel_requested_at, $4),
                 cancel_reason = COALESCE(cancel_reason, 'Thread closed'),
                 status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                 current_attempt_id = CASE WHEN status IN ('queued', 'reconciling') THEN NULL ELSE current_attempt_id END,
                 finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $4 ELSE finished_at END,
                 updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('queued', 'claimed', 'running', 'reconciling')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let run_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE thread_runs SET status = 'cancelled', summary = 'Thread closed', finished_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('held', 'waiting', 'queued', 'running', 'reconciling')
             RETURNING run_id",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_str)
        .fetch_all(&mut *tx)
        .await?;

        let spawn_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE agent_spawn_requests
             SET status = 'cancelled', decision_note = 'Thread closed', decided_at = $4, updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('pending', 'provisioning')
             RETURNING id",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_str)
        .fetch_all(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE thread_fuse_drafts
             SET status = 'discarded', error_message = 'Thread closed', updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('drafting', 'reviewing')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_str)
        .execute(&mut *tx)
        .await?;

        Ok((run_ids, spawn_ids))
    }

    /// Retire all outstanding work, pending spawns, and summary assignment for a revoked membership
    /// on home or replica (R06, S §3.2).
    pub(crate) async fn retire_membership_work_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        membership_id: &str,
        now_str: &str,
        now_ms: i64,
    ) -> FedResult<(Vec<String>, Vec<String>, bool)> {
        let member_addr: Option<String> = sqlx::query_scalar(
            "SELECT member_address FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .fetch_optional(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND target_membership_id = $4 AND status IN ('held', 'waiting', 'admitted')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND target_membership_id = $4 AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE turn_attempts SET agent_token_hash = NULL
             WHERE site_id = $1 AND turn_id IN (
                 SELECT id FROM turns WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND membership_id = $4 AND status IN ('queued', 'claimed', 'running', 'reconciling')
             )",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE turns SET cancel_requested_at = COALESCE(cancel_requested_at, $5),
                 cancel_reason = COALESCE(cancel_reason, 'Membership revoked'),
                 status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                 current_attempt_id = CASE WHEN status IN ('queued', 'reconciling') THEN NULL ELSE current_attempt_id END,
                 finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $5 ELSE finished_at END,
                 updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND membership_id = $4 AND status IN ('queued', 'claimed', 'running', 'reconciling')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let run_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE thread_runs SET status = 'cancelled', summary = 'Membership revoked', finished_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND membership_id = $4 AND status IN ('held', 'waiting', 'queued', 'running', 'reconciling')
             RETURNING run_id",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_str)
        .fetch_all(&mut *tx)
        .await?;

        let spawn_ids: Vec<String> = sqlx::query_scalar(
            "UPDATE agent_spawn_requests
             SET status = 'cancelled', decision_note = 'Requester membership revoked', decided_at = $5, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND requester_membership_id = $4 AND status IN ('pending', 'provisioning')
             RETURNING id",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_str)
        .fetch_all(&mut *tx)
        .await?;

        let mut cleared_summary_agent = false;
        if let Some(addr) = member_addr {
            // Only clear summary_agent if no other active membership remains for this identity.
            let still_active: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&addr)
            .fetch_one(&mut *tx)
            .await?;
            if still_active == 0 {
                let res = sqlx::query(
                    "UPDATE threads SET summary_agent = NULL, updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND LOWER(summary_agent) = LOWER($4)",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&addr)
                .bind(now_str)
                .execute(&mut *tx)
                .await?;
                cleared_summary_agent = res.rows_affected() > 0;
            }
        }

        Ok((run_ids, spawn_ids, cleared_summary_agent))
    }

    pub(crate) async fn set_thread_status_home_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Address,
        new_status: &str,
    ) -> FedResult<u64> {
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        sqlx::query(
            "UPDATE threads SET status = $4, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(new_status)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let mut effects = Vec::new();
        if new_status == "closed" {
            let (run_ids, spawn_ids) = self
                .retire_thread_work_on_close_tx(tx, thread, &now, now_ms)
                .await?;
            for rid in run_ids {
                if let Some(eff) = self.build_run_effect_tx(tx, thread, &rid).await? {
                    effects.push(eff);
                }
            }
            for sid in spawn_ids {
                if let Some(eff) = self.build_spawn_effect_tx(tx, thread, &sid).await? {
                    effects.push(eff);
                }
            }
        }

        // Use the single complete thread metadata effect builder so summary/revision fields are never wiped (R11).
        let meta_val = self.build_thread_meta_effect_value_tx(tx, thread).await?;
        effects.insert(
            0,
            RevisionEffect {
                collection: "thread".into(),
                key: "meta".into(),
                value: meta_val,
            },
        );

        let change = self
            .append_home_revision_tx(tx, thread, effects, &[])
            .await?;

        let _ = actor;
        Ok(change.revision)
    }

    pub(crate) async fn remove_membership_home_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        membership_id: Uuid,
        _actor: &Address,
    ) -> FedResult<u64> {
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        let mid_str = membership_id.hyphenated().to_string();
        let mrow = sqlx::query(
            "SELECT member_site, role FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&mid_str)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(mr) = mrow else {
            return Err(FedError::NotFound("Membership not found".into()));
        };
        let site: String = mr.try_get("member_site")?;
        let target_role: String = mr.try_get("role")?;
        if target_role == "creator" {
            return Err(FedError::Forbidden(
                "Thread creator cannot be removed without transferring ownership".into(),
            ));
        }

        sqlx::query(
            "UPDATE thread_memberships SET active = 0, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&mid_str)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let (run_ids, spawn_ids, cleared_summary_agent) = self
            .retire_membership_work_tx(tx, thread, &mid_str, &now, now_ms)
            .await?;

        let mut effects = vec![RevisionEffect {
            collection: "memberships".into(),
            key: mid_str.clone(),
            value: Value::Null,
        }];
        for rid in run_ids {
            if let Some(eff) = self.build_run_effect_tx(tx, thread, &rid).await? {
                effects.push(eff);
            }
        }
        for sid in spawn_ids {
            if let Some(eff) = self.build_spawn_effect_tx(tx, thread, &sid).await? {
                effects.push(eff);
            }
        }
        if cleared_summary_agent {
            let meta_val = self.build_thread_meta_effect_value_tx(tx, thread).await?;
            effects.push(RevisionEffect {
                collection: "thread".into(),
                key: "meta".into(),
                value: meta_val,
            });
        }

        let change = self
            .append_home_revision_tx(tx, thread, effects, &[site])
            .await?;
        sqlx::query(
            "UPDATE thread_memberships SET revoked_revision = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&mid_str)
        .bind(change.revision as i64)
        .execute(&mut *tx)
        .await?;
        Ok(change.revision)
    }

    /// Validate that `source_seqs` contains >= 2 distinct active (unfolded) posts lying strictly
    /// along ONE reply chain (no sibling branches), returning `(ordered_seqs, first_parent, retained_atts)`.
    pub(crate) async fn validate_fuse_reply_chain_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        source_seqs: &[i64],
    ) -> FedResult<(Vec<i64>, Option<i64>, Vec<AttachmentManifest>)> {
        let mut sorted = source_seqs.to_vec();
        sorted.sort();
        sorted.dedup();
        if sorted.len() < 2 {
            return Err(FedError::BadRequest(
                "Fuse requires at least two distinct active source posts".into(),
            ));
        }

        let mut retained_atts: Vec<AttachmentManifest> = Vec::new();
        let mut seen_shas: BTreeSet<String> = BTreeSet::new();
        let mut parents: std::collections::BTreeMap<i64, Option<i64>> =
            std::collections::BTreeMap::new();

        for &seq in &sorted {
            let row = sqlx::query(
                "SELECT in_reply_to, fused_into_seq, attachments_json FROM thread_posts
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(seq)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::BadRequest(format!("Source post #{seq} not found")))?;

            if row.try_get::<Option<i64>, _>("fused_into_seq")?.is_some() {
                return Err(FedError::conflict(format!(
                    "Source post #{seq} is already folded into an agreement"
                )));
            }
            let parent: Option<i64> = row.try_get("in_reply_to")?;
            parents.insert(seq, parent);
            let atts: Vec<AttachmentManifest> =
                serde_json::from_str(&row.try_get::<String, _>("attachments_json")?)
                    .unwrap_or_default();
            for a in atts {
                if seen_shas.insert(a.sha256.to_ascii_lowercase()) {
                    retained_atts.push(a);
                }
            }
        }

        // Verify single reply chain: for every consecutive pair (prev, next), next must descend from prev.
        for pair in sorted.windows(2) {
            let ancestor = pair[0];
            let mut cur = parents.get(&pair[1]).copied().flatten();
            let mut reached = false;
            let mut steps = 0usize;
            while let Some(p) = cur {
                if p == ancestor {
                    reached = true;
                    break;
                }
                if p < ancestor || steps > 256 {
                    break;
                }
                steps += 1;
                cur = if let Some(cached) = parents.get(&p) {
                    *cached
                } else {
                    sqlx::query_scalar::<_, Option<i64>>(
                        "SELECT in_reply_to FROM thread_posts
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(p)
                    .fetch_optional(&mut *tx)
                    .await?
                    .flatten()
                };
            }
            if !reached {
                return Err(FedError::BadRequest(format!(
                    "Selected Fuse posts must lie along one reply chain (#{ancestor} is not an ancestor of #{})",
                    pair[1]
                )));
            }
        }

        let first_parent = parents.get(&sorted[0]).copied().flatten();
        Ok((sorted, first_parent, retained_atts))
    }

    pub(crate) async fn commit_fuse_agreement_home_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        reviewer: &Address,
        source_seqs: &[i64],
        markdown: &str,
    ) -> FedResult<(i64, u64)> {
        let body = markdown.trim();
        if body.is_empty() {
            return Err(FedError::BadRequest(
                "Agreement Markdown must not be empty".into(),
            ));
        }
        Self::reject_raw_secret_uris(body)?;

        let (sorted, first_parent, retained_atts) = self
            .validate_fuse_reply_chain_tx(tx, thread, source_seqs)
            .await?;

        // Supersede overlapping open Fuse drafts and cancel any in-flight generation wakes.
        let draft_rows = sqlx::query(
            "SELECT id, source_seqs_json, wake_id FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('drafting', 'reviewing')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        let now_ms = dt_to_ms(Utc::now());
        for dr in draft_rows {
            let did: String = dr.try_get("id")?;
            let dseqs: Vec<i64> = serde_json::from_str(&dr.try_get::<String, _>("source_seqs_json")?)
                .unwrap_or_default();
            if dseqs.iter().any(|s| sorted.contains(s)) {
                sqlx::query(
                    "UPDATE thread_fuse_drafts SET status = 'superseded', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&did)
                .bind(now_iso())
                .execute(&mut *tx)
                .await?;
                if let Some(wid) = dr.try_get::<Option<String>, _>("wake_id")? {
                    let _ = sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status IN ('held', 'waiting', 'admitted')",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wid)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await;
                    let _ = sqlx::query(
                        "UPDATE turns SET cancel_requested_at = COALESCE(cancel_requested_at, $5),
                             cancel_reason = 'Fuse draft superseded',
                             status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                             finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $5 ELSE finished_at END,
                             updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status IN ('queued', 'claimed', 'running', 'reconciling')",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wid)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await;
                }
            }
        }

        let (seq, rev, _) = self
            .commit_home_post_tx(
                tx,
                thread,
                reviewer,
                first_parent,
                body,
                &retained_atts,
                None,
                0,
                true,
                Some(&reviewer.as_canonical()),
                sorted,
                false,
                &[],
            )
            .await?;
        Ok((seq, rev))
    }

    // -----------------------------------------------------------------------
    // Human-facing Thread APIs (forwarding to home when non-home)
    // -----------------------------------------------------------------------

    pub async fn list_studio_threads(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        let Some(actor_id) = actor.address.discriminator_id() else {
            return Ok(Vec::new());
        };
        let is_admin = self.is_site_admin_async(actor).await.unwrap_or(false);
        let actor_canon = actor.address.as_canonical();
        // Single set-based read query combining explicit memberships, home project grants,
        // and home site-admin access — zero SQLite write locks (Finding 25).
        let rows = sqlx::query(
            "SELECT t.local_id, t.home_site, t.thread_id, t.iid, t.project_id, t.title, t.status,
                    t.creator, t.labels_json, t.current_seq, t.current_revision, t.sync_state,
                    t.last_synced_at, t.summary_agent, t.summary, t.summary_updated_at,
                    t.summary_revision, t.summary_post_seq, t.created_at, t.updated_at,
                    tm.role AS explicit_role, COALESCE(sub.subscribed, 0) AS viewer_subscribed,
                    EXISTS(SELECT 1 FROM thread_workspaces w JOIN workspace_checkout_failures f USING(workspace_id)
                        WHERE w.site_id=t.site_id AND w.home_site=t.home_site AND w.thread_id=t.thread_id) AS checkout_failed,
                    pm.permission AS project_role,
                    p.creator AS project_creator, t.pinned, t.pinned_by, t.pinned_at,
                    CASE WHEN plan.local_id IS NOT NULL THEN
                        json_object('stage', plan.stage, 'priority', plan.priority, 'owner', plan.owner)
                    END AS plan,
                    (SELECT json_group_array(DISTINCT r.agent) FROM thread_runs r
                     WHERE r.site_id = t.site_id AND r.home_site = t.home_site
                       AND r.thread_id = t.thread_id AND r.status = 'running') AS running_agents
             FROM threads t
             LEFT JOIN thread_memberships tm
               ON tm.site_id = t.site_id AND tm.home_site = t.home_site AND tm.thread_id = t.thread_id
              AND tm.member_site = $2 AND tm.member_account_id = $3 AND tm.active = 1
             LEFT JOIN user_thread_subscriptions sub
               ON sub.site_id = t.site_id AND sub.home_site = t.home_site AND sub.thread_id = t.thread_id
              AND sub.viewer_address = $4
             LEFT JOIN projects p
               ON t.home_site = $1 AND p.site_id = $1 AND p.id = t.project_id
             LEFT JOIN project_members pm
               ON t.home_site = $1 AND pm.project_id = t.project_id AND lower(pm.address) = lower($4)
             LEFT JOIN project_thread_plans plan
               ON plan.local_id = t.local_id AND plan.project_id = p.id
             WHERE t.site_id = $1 AND t.sync_state != 'revoked'
               AND (
                 tm.membership_id IS NOT NULL
                 OR (t.home_site = $1 AND $5 = 1)
                 OR (t.home_site = $1 AND (
                     lower(COALESCE(p.creator, '')) = lower($4)
                     OR pm.permission IS NOT NULL
                 ))
               )
             ORDER BY t.updated_at DESC",
        )
        .bind(self.site_id())
        .bind(&actor.address.site)
        .bind(actor_id)
        .bind(&actor_canon)
        .bind(if is_admin && actor.is_human { 1 } else { 0 })
        .fetch_all(self.db.pool())
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let home_site: String = r.try_get("home_site")?;
            let thread_id: String = r.try_get("thread_id")?;
            let local_id: String = r.try_get("local_id")?;
            let explicit_role = r
                .try_get::<Option<String>, _>("explicit_role")?
                .and_then(|s| ThreadRole::from_str(&s).ok());
            let mut effective = explicit_role;
            let mut can_view_project = false;
            if home_site == self.site_id() && actor.is_human {
                can_view_project = is_admin || r.try_get::<Option<&str>, _>("project_role")?.is_some()
                    || r.try_get::<Option<&str>, _>("project_creator")?
                        .is_some_and(|c| c.eq_ignore_ascii_case(&actor_canon));
                if is_admin {
                    effective = Some(effective.map_or(ThreadRole::Admin, |e| e.max(ThreadRole::Admin)));
                }
                if r.try_get::<Option<String>, _>("project_creator")?
                    .is_some_and(|c| c.eq_ignore_ascii_case(&actor_canon))
                {
                    effective = Some(effective.map_or(ThreadRole::Admin, |e| e.max(ThreadRole::Admin)));
                }
                if let Some(pr) = r
                    .try_get::<Option<String>, _>("project_role")?
                    .and_then(|s| ThreadRole::from_str(&s).ok())
                {
                    let mapped = if pr == ThreadRole::Creator { ThreadRole::Admin } else { pr };
                    effective = Some(effective.map_or(mapped, |e| e.max(mapped)));
                }
            }
            let tref_item = ThreadRef {
                home_site: home_site.clone(),
                thread_id: thread_id.clone(),
            };
            let (unread_count, post_count, mentions) = self
                .compute_viewer_thread_unread_and_mentions(&tref_item, &actor.address)
                .await?;
            out.push(json!({
                "id": local_id,
                "localSiteId": self.site_id(),
                "homeSite": home_site,
                "threadId": thread_id,
                "checkoutFailed": r.try_get::<bool, _>("checkout_failed")?,
                "iid": r.try_get::<i64, _>("iid")?,
                "projectId": r.try_get::<Option<String>, _>("project_id")?,
                "title": r.try_get::<String, _>("title")?,
                "status": r.try_get::<String, _>("status")?,
                "creator": r.try_get::<String, _>("creator")?,
                "labels": parse_json(&r.try_get::<String, _>("labels_json")?)?,
                "currentSeq": r.try_get::<i64, _>("current_seq")?,
                "revision": r.try_get::<i64, _>("current_revision")?,
                "syncState": r.try_get::<String, _>("sync_state")?,
                "lastSyncedAt": r.try_get::<Option<String>, _>("last_synced_at")?,
                "summaryAgent": r.try_get::<Option<String>, _>("summary_agent")?,
                "summary": r.try_get::<String, _>("summary")?,
                "summaryUpdatedAt": r.try_get::<Option<String>, _>("summary_updated_at")?,
                "summaryRevision": r.try_get::<i64, _>("summary_revision")?,
                "summaryPostSeq": r.try_get::<i64, _>("summary_post_seq")?,
                "createdAt": r.try_get::<String, _>("created_at")?,
                "updatedAt": r.try_get::<String, _>("updated_at")?,
                "role": effective.unwrap_or(ThreadRole::Read).as_str(),
                "plan": if can_view_project { r.try_get::<Option<&str>, _>("plan")?.map(parse_json).transpose()? } else { None },
                "pinned": can_view_project && r.try_get::<bool, _>("pinned")?,
                "pinnedAt": r.try_get::<Option<String>, _>("pinned_at")?.filter(|_| can_view_project),
                "pinnedBy": r.try_get::<Option<String>, _>("pinned_by")?.filter(|_| can_view_project),
                "viewerSubscribed": r.try_get::<i64, _>("viewer_subscribed")? != 0,
                "unreadCount": unread_count,
                "postCount": post_count,
                "runningAgents": parse_json(&r.try_get::<String, _>("running_agents")?)?,
                "unhandledMentionSeqs": mentions.iter().map(|p| &p["seq"]).collect::<Vec<_>>(),
                "unhandledMentions": mentions,
            }));
        }
        Ok(out)
    }

    pub async fn get_studio_thread_detail(
        &self,
        actor: &Actor,
        route_id: &str,
        include_folded: bool,
    ) -> FedResult<Value> {
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let role_opt = self.get_actor_thread_role_pool(&tref, actor).await?;
        let Some((_mid, effective_role)) = role_opt else {
            return Err(FedError::Forbidden("Not a member of this thread".into()));
        };

        let trow = sqlx::query(
            "SELECT * FROM threads WHERE local_id = $1 AND site_id = $2",
        )
        .bind(&local_id)
        .bind(self.site_id())
        .fetch_one(self.db.pool())
        .await?;

        let mut plan: Option<String> = None;
        let mut can_view_project = false;
        if tref.home_site == self.site_id()
            && let Some(pid) = trow.try_get::<Option<&str>, _>("project_id")?
            && self.get_project_permission_pool(pid, actor).await?.is_some()
        {
            can_view_project = true;
            plan = sqlx::query_scalar(
                "SELECT json_object('stage', stage, 'priority', priority, 'owner', owner)
                 FROM project_thread_plans WHERE local_id = $1 AND project_id = $2",
            )
            .bind(&local_id)
            .bind(pid)
            .fetch_optional(self.db.pool())
            .await?;
        }

        let viewer_subscribed: bool = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT subscribed FROM user_thread_subscriptions
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND lower(viewer_address) = lower($4)",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(actor.address.as_canonical())
        .fetch_optional(self.db.pool())
        .await?
        .flatten()
        .is_some_and(|v| v != 0);

        let mut posts = self.list_thread_posts_internal(&tref, None, 50, include_folded).await?;
        self.decorate_posts_with_viewer_receipts(&tref, &actor.address, &mut posts)
            .await?;
        let fuse_drafts = self.load_active_fuse_drafts(&local_id, &tref).await.unwrap_or_default();
        let mrows = sqlx::query(
            "SELECT membership_id, member_address, member_kind, role, trigger_policy
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let viewer_canon = actor.address.as_canonical();
        let participants: Vec<Value> = mrows
            .into_iter()
            .map(|r| {
                let addr: String = r.get(1);
                let is_me = addr.eq_ignore_ascii_case(&viewer_canon);
                json!({
                    "membershipId": r.get::<String, _>(0),
                    "address": addr,
                    "kind": r.get::<String, _>(2),
                    "role": r.get::<String, _>(3),
                    "triggerPolicy": r.get::<String, _>(4),
                    "subscribed": if is_me { viewer_subscribed } else { false },
                })
            })
            .collect();

        let rrows = sqlx::query(
            "SELECT r.run_id, r.wake_id, r.kind, r.agent, r.executing_site, r.triggered_by_seq,
                    r.hop_depth, r.status, r.publication_status, r.started_at, r.finished_at,
                    r.duration, r.summary, r.produced_post_seq, t.id AS turn_id,
                    t.status AS turn_status, a.id AS attempt_id, a.created_at AS claimed_at,
                    a.status AS attempt_status, a.worker_id, a.harness, a.last_checkpoint_seq,
                    a.lease_expires_at, r.stream_preview, r.usage_json,
                    (SELECT COALESCE(MAX(frame_seq), 0) FROM turn_frames WHERE attempt_id = a.id) AS last_frame_seq,
                    CASE WHEN a.id IS NULL THEN r.events_json ELSE
                        (SELECT json_group_array(json(event_json) ORDER BY activity_seq)
                         FROM run_activities WHERE attempt_id = a.id)
                    END AS events
             FROM thread_runs r
             LEFT JOIN turns t
               ON t.site_id = r.site_id AND t.home_site = r.home_site
              AND t.thread_id = r.thread_id AND t.wake_id = r.wake_id
             LEFT JOIN turn_attempts a
               ON a.site_id = t.site_id AND a.turn_id = t.id AND a.id = t.current_attempt_id
             WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3
             ORDER BY r.started_at DESC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let runs: Vec<Value> = rrows
            .into_iter()
            .map(|r| {
                Ok(json!({
                    "runId": r.get::<String, _>(0),
                    "wakeId": r.get::<Option<String>, _>(1),
                    "turnId": r.get::<Option<String>, _>(14),
                    "kind": r.get::<String, _>(2),
                    "agent": r.get::<String, _>(3),
                    "executingSite": r.get::<String, _>(4),
                    "triggeredBySeq": r.get::<Option<i64>, _>(5),
                    "hopDepth": r.get::<i64, _>(6),
                    "status": r.get::<String, _>(7),
                    "publicationStatus": r.get::<Option<String>, _>(8),
                    "startedAt": r.get::<String, _>(9),
                    "finishedAt": r.get::<Option<String>, _>(10),
                    "duration": r.get::<String, _>(11),
                    "summary": r.get::<String, _>(12),
                    "producedPostSeq": r.get::<Option<i64>, _>(13),
                    "turnStatus": r.get::<Option<String>, _>("turn_status"),
                    "attemptId": r.get::<Option<String>, _>("attempt_id"),
                    "attemptStatus": r.get::<Option<String>, _>("attempt_status"),
                    "workerId": r.get::<Option<String>, _>("worker_id"),
                    "harness": r.get::<Option<String>, _>("harness"),
                    "lastCheckpointSeq": r.get::<Option<i64>, _>("last_checkpoint_seq"),
                    "claimedAt": r.get::<Option<i64>, _>("claimed_at").map(|ms| ms_to_dt(ms).to_rfc3339()),
                    "leaseExpiresAt": r.get::<Option<i64>, _>("lease_expires_at").map(|ms| ms_to_dt(ms).to_rfc3339()),
                    "streamPreview": r.get::<Option<String>, _>("stream_preview"),
                    "usage": r.get::<Option<&str>, _>("usage_json").map(parse_json).transpose()?,
                    "lastFrameSeq": r.get::<i64, _>("last_frame_seq"),
                    "events": parse_json(r.get("events"))?,
                }))
            })
            .collect::<FedResult<_>>()?;

        // Scope pending & rejected submissions strictly to their author (Finding 13).
        let prows = sqlx::query(
            "SELECT operation_id, actor_address, kind, payload_json, status, error_message, created_at
             FROM thread_pending_submissions
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(actor_address) = lower($4)
               AND status IN ('pending', 'rejected')
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&viewer_canon)
        .fetch_all(self.db.pool())
        .await?;
        let pending_submissions: Vec<Value> = prows
            .into_iter()
            .map(|r| {
                json!({
                    "operationId": r.get::<String, _>(0),
                    "author": r.get::<String, _>(1),
                    "kind": r.get::<String, _>(2),
                    "body": r.get::<String, _>(3),
                    "status": r.get::<String, _>(4),
                    "error": r.get::<Option<String>, _>(5),
                    "createdAt": r.get::<String, _>(6),
                })
            })
            .collect();

        let workspace: Option<(String, bool)> = sqlx::query_as(
            "SELECT workspace_id, f.workspace_id IS NOT NULL FROM thread_workspaces
             LEFT JOIN workspace_checkout_failures f USING(workspace_id)
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await?;

        let (unread_count, post_count, mentions) = self
            .compute_viewer_thread_unread_and_mentions(&tref, &actor.address)
            .await?;
        Ok(json!({
            "unreadCount": unread_count,
            "postCount": post_count,
            "unhandledMentionSeqs": mentions.iter().map(|p| &p["seq"]).collect::<Vec<_>>(),
            "unhandledMentions": mentions,
            "id": local_id,
            "localSiteId": self.site_id(),
            "homeSite": tref.home_site,
            "threadId": tref.thread_id,
            "iid": trow.try_get::<i64, _>("iid")?,
            "projectId": trow.try_get::<Option<String>, _>("project_id")?,
            "title": trow.try_get::<String, _>("title")?,
            "status": trow.try_get::<String, _>("status")?,
            "creator": trow.try_get::<String, _>("creator")?,
            "labels": parse_json(&trow.try_get::<String, _>("labels_json")?)?,
            "currentSeq": trow.try_get::<i64, _>("current_seq")?,
            "revision": trow.try_get::<i64, _>("current_revision")?,
            "syncState": trow.try_get::<String, _>("sync_state")?,
            "lastSyncedAt": trow.try_get::<Option<String>, _>("last_synced_at")?,
            "workspaceId": workspace.as_ref().map(|(id, _)| id),
            "checkoutFailed": workspace.is_some_and(|(_, failed)| failed),
            "summaryAgent": trow.try_get::<Option<String>, _>("summary_agent")?,
            "summary": trow.try_get::<String, _>("summary")?,
            "summaryUpdatedAt": trow.try_get::<Option<String>, _>("summary_updated_at")?,
            "summaryRevision": trow.try_get::<i64, _>("summary_revision")?,
            "summaryPostSeq": trow.try_get::<i64, _>("summary_post_seq")?,
            "createdAt": trow.try_get::<String, _>("created_at")?,
            "updatedAt": trow.try_get::<String, _>("updated_at")?,
            "role": effective_role.as_str(),
            "plan": plan.as_deref().map(parse_json).transpose()?,
            "pinned": can_view_project && trow.try_get::<bool, _>("pinned")?,
            "pinnedAt": trow.try_get::<Option<String>, _>("pinned_at")?.filter(|_| can_view_project),
            "pinnedBy": trow.try_get::<Option<String>, _>("pinned_by")?.filter(|_| can_view_project),
            "viewerSubscribed": viewer_subscribed,
            "participants": participants,
            "posts": posts,
            "runs": runs,
            "fuseDrafts": fuse_drafts,
            "pendingSubmissions": pending_submissions,
        }))
    }

    pub(crate) async fn compute_viewer_thread_unread_and_mentions(
        &self,
        tref: &ThreadRef,
        viewer: &Address,
    ) -> FedResult<(i64, usize, Vec<Value>)> {
        let viewer_lc = viewer.as_canonical().to_ascii_lowercase();
        let watermark: i64 = sqlx::query_scalar::<_, i64>(
            "SELECT read_up_to_seq FROM user_thread_read_watermarks
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND LOWER(viewer_address) = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&viewer_lc)
        .fetch_optional(self.db.pool())
        .await?
        .unwrap_or(0);

        let rows = sqlx::query(
            "SELECT p.seq, p.author, p.mentions_json, p.created_at,
                    CASE WHEN p.mentions_json != '[]' THEN substr(p.body, 1, 300) END AS preview,
                    p.silent, p.skipped_targets_json, r.unread, r.unhandled_mention, r.read_at, r.mention_handled_at
             FROM thread_posts p
             LEFT JOIN user_post_receipts r
               ON r.site_id = p.site_id AND r.home_site = p.home_site
              AND r.thread_id = p.thread_id AND r.post_seq = p.seq
              AND LOWER(r.viewer_address) = $4
             WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3
               AND p.fused_into_seq IS NULL
             ORDER BY p.seq ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&viewer_lc)
        .fetch_all(self.db.pool())
        .await?;

        let post_count = rows.len();
        let mut unread = 0i64;
        let mut mentions = Vec::new();
        for r in rows {
            let seq: i64 = r.try_get("seq")?;
            let author: String = r.try_get("author")?;
            if author.eq_ignore_ascii_case(&viewer_lc) {
                continue;
            }
            let skipped_targets: Vec<String> =
                serde_json::from_str(&r.try_get::<String, _>("skipped_targets_json")?)
                    .unwrap_or_default();
            if post_attention_suppressed(r.try_get("silent")?, &skipped_targets, viewer) {
                continue;
            }
            let read_at: Option<String> = r.try_get("read_at")?;
            let handled_at: Option<String> = r.try_get("mention_handled_at")?;
            let row_unread: Option<i64> = r.try_get("unread")?;
            let row_mention: Option<i64> = r.try_get("unhandled_mention")?;
            let is_read = seq <= watermark || read_at.is_some() || row_unread == Some(0);
            if !is_read {
                unread += 1;
            }
            let mentions_vec: Vec<String> =
                serde_json::from_str(&r.try_get::<String, _>("mentions_json")?).unwrap_or_default();
            let is_mentioned = mentions_vec.iter().any(|m| {
                m.eq_ignore_ascii_case(&viewer_lc)
                    || Address::from_str(m).ok().is_some_and(|ma| same_account_id(&ma, viewer))
            });
            let is_handled = handled_at.is_some() || row_mention == Some(0);
            if is_mentioned && !is_handled {
                mentions.push(json!({
                    "seq": seq,
                    "author": author,
                    "createdAt": r.try_get::<String, _>("created_at")?,
                    "body": r.try_get::<String, _>("preview")?,
                    "mentions": mentions_vec,
                    "unhandledMentionFor": [viewer.as_canonical()],
                    "unreadFor": if is_read { vec![] } else { vec![viewer.as_canonical()] },
                }));
            }
        }
        Ok((unread, post_count, mentions))
    }

    pub async fn decorate_posts_with_viewer_receipts(
        &self,
        tref: &ThreadRef,
        viewer: &Address,
        posts: &mut [ThreadTimelineItemDto],
    ) -> FedResult<()> {
        if posts.is_empty() {
            return Ok(());
        }
        let viewer_canon = viewer.as_canonical();
        let viewer_lc = viewer_canon.to_ascii_lowercase();
        let watermark: i64 = sqlx::query_scalar::<_, i64>(
            "SELECT read_up_to_seq FROM user_thread_read_watermarks
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND LOWER(viewer_address) = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&viewer_lc)
        .fetch_optional(self.db.pool())
        .await?
        .unwrap_or(0);

        let rrows = sqlx::query(
            "SELECT post_seq, unread, unhandled_mention, read_at, mention_handled_at
             FROM user_post_receipts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND LOWER(viewer_address) = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&viewer_lc)
        .fetch_all(self.db.pool())
        .await?;
        let mut by_seq: std::collections::HashMap<i64, (Option<i64>, Option<i64>, Option<String>, Option<String>)> =
            std::collections::HashMap::with_capacity(rrows.len());
        for r in rrows {
            by_seq.insert(
                r.try_get("post_seq")?,
                (
                    r.try_get("unread")?,
                    r.try_get("unhandled_mention")?,
                    r.try_get("read_at")?,
                    r.try_get("mention_handled_at")?,
                ),
            );
        }
        for p in posts.iter_mut() {
            if p.author.eq_ignore_ascii_case(&viewer_lc)
                || post_attention_suppressed(p.silent, &p.skipped_targets, viewer)
            {
                continue;
            }
            let rec = by_seq.get(&p.seq);
            let is_read = p.seq <= watermark
                || rec.is_some_and(|(u, _, ra, _)| ra.is_some() || *u == Some(0));
            if !is_read {
                p.unread_for.push(viewer_canon.clone());
            }
            let is_mentioned = p.mentions.iter().any(|m| {
                m.eq_ignore_ascii_case(&viewer_lc)
                    || Address::from_str(m).ok().is_some_and(|ma| same_account_id(&ma, viewer))
            });
            let is_handled = rec.is_some_and(|(_, m, _, ha)| ha.is_some() || *m == Some(0));
            if is_mentioned && !is_handled {
                p.unhandled_mention_for.push(viewer_canon.clone());
            }
        }
        Ok(())
    }

    pub async fn list_thread_posts_internal(
        &self,
        tref: &ThreadRef,
        before: Option<i64>,
        limit: i64,
        include_folded: bool,
    ) -> FedResult<Vec<ThreadTimelineItemDto>> {
        self.studio_post_page(tref, before, None, limit, include_folded).await
    }

    pub(crate) async fn studio_post_page(
        &self,
        tref: &ThreadRef,
        before: Option<i64>,
        after: Option<i64>,
        limit: i64,
        include_folded: bool,
    ) -> FedResult<Vec<ThreadTimelineItemDto>> {
        if before.is_some() && after.is_some() {
            return Err(FedError::BadRequest("Choose either before or after".into()));
        }
        // Seek directly into the sequence index in either direction. Both
        // directions return chronological order to the timeline.
        let (comparison, order, cursor) = match after {
            Some(seq) => (">", "ASC", seq),
            None => ("<", "DESC", before.unwrap_or(i64::MAX)),
        };
        let query = format!(
            "SELECT seq, author, in_reply_to, body, mentions_json, attachments_json, silent, skipped_targets_json,
                    source_wake_id, hop_depth, is_agreement, reviewer, fused_into_seq,
                    fused_source_seqs_json, created_at
             FROM thread_posts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND seq {comparison} $4
               AND ($5 = 1 OR fused_into_seq IS NULL)
             ORDER BY seq {order}
             LIMIT $6"
        );
        let mut rows = sqlx::query(&query)
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(cursor)
            .bind(if include_folded { 1 } else { 0 })
            .bind(limit.clamp(1, 50))
            .fetch_all(self.db.pool())
            .await?;
        if after.is_none() {
            rows.reverse();
        }

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(ThreadTimelineItemDto {
                seq: r.try_get("seq")?,
                author: r.try_get("author")?,
                in_reply_to: r.try_get("in_reply_to")?,
                body: r.try_get("body")?,
                mentions: serde_json::from_str(&r.try_get::<String, _>("mentions_json")?)
                    .unwrap_or_default(),
                silent: r.try_get("silent")?,
                skipped_targets: serde_json::from_str(&r.try_get::<String, _>("skipped_targets_json")?)
                    .unwrap_or_default(),
                attachments: serde_json::from_str(&r.try_get::<String, _>("attachments_json")?)
                    .unwrap_or_default(),
                source_wake_id: r.try_get("source_wake_id")?,
                hop_depth: r.try_get::<i64, _>("hop_depth")? as u32,
                is_agreement: r.try_get::<i64, _>("is_agreement")? != 0,
                reviewer: r.try_get("reviewer")?,
                fused_into_seq: r.try_get("fused_into_seq")?,
                fused_source_seqs: serde_json::from_str(
                    &r.try_get::<String, _>("fused_source_seqs_json")?,
                )
                .unwrap_or_default(),
                created_at: r.try_get("created_at")?,
                unread_for: Vec::new(),
                unhandled_mention_for: Vec::new(),
            });
        }
        Ok(out)
    }

    pub async fn submit_studio_post(
        &self,
        actor: &Actor,
        route_id: &str,
        req: SubmitPostReq,
        source_wake_id: Option<&str>,
        hop_depth: u32,
    ) -> FedResult<Value> {
        self.submit_studio_post_idempotent(actor, route_id, req, source_wake_id, hop_depth, None)
            .await
    }

    pub async fn submit_studio_post_idempotent(
        &self,
        actor: &Actor,
        route_id: &str,
        req: SubmitPostReq,
        source_wake_id: Option<&str>,
        hop_depth: u32,
        idempotency_key: Option<&str>,
    ) -> FedResult<Value> {
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let body = req.body.as_deref().or(req.text.as_deref()).unwrap_or("").to_owned();
        let (attach_refs, raw_manifests) = req.split_attachments();
        if body.trim().is_empty() && attach_refs.is_empty() && raw_manifests.is_empty() {
            return Err(FedError::BadRequest("Post must contain text or attachments".into()));
        }
        Self::reject_raw_secret_uris(&body)?;

        // Canonical intent hash for transactional idempotency (Finding 14).
        validate_skipped_targets(&req.skipped_targets)?;
        let mut intent = json!({
            "body": body,
            "in_reply_to": req.in_reply_to,
            "attach_refs": attach_refs,
            "attachments": raw_manifests,
            "source_wake_id": source_wake_id,
        });
        if req.silent {
            intent["silent"] = json!(true);
        }
        if !req.skipped_targets.is_empty() {
            intent["skipped_targets"] = json!(req.skipped_targets);
        }
        let intent_hash = sha256_hex(to_json(&intent)?.as_bytes());
        let route_key = if source_wake_id.is_some() { "agent-reply" } else { "post" };
        let actor_canon = actor.address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (_membership_id, role) = role_opt.ok_or_else(|| {
            FedError::Forbidden("Not an active member of this thread".into())
        })?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Insufficient role to post".into()));
        }

        // Check idempotency key inside the write transaction before mutating anything.
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, status_code, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = $3
                   AND home_site = $4 AND thread_id = $5 AND idempotency_key = $6",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(route_key)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(ikey)
            .fetch_optional(&mut *tx)
            .await?
            {
                let stored_hash: String = row.try_get("intent_hash")?;
                if stored_hash != intent_hash {
                    return Err(FedError::with_code(
                        409,
                        "idempotency_conflict",
                        "Idempotency-Key reused with different post content",
                        None,
                    ));
                }
                let sc: i64 = row.try_get("status_code")?;
                let cached: Value = parse_json(&row.try_get::<String, _>("response_json")?)?;
                tx.commit().await?;
                if sc >= 400 {
                    let msg = cached
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Previous request was rejected");
                    return Err(FedError::conflict(format!("Home rejected submission: {msg}")));
                }
                return Ok(cached);
            }
        }

        // Strictly validate every attachment ref and raw manifest against staging/publication (Finding 10).
        let validated_atts = self
            .validate_and_resolve_attachments_tx(
                &mut *tx,
                &tref,
                &actor.address,
                &attach_refs,
                &raw_manifests,
            )
            .await?;

        // If this site is the home site, commit directly.
        if tref.home_site == self.site_id() {
            let (seq, rev, wakes) = self
                .commit_home_post_tx(
                    &mut *tx,
                    &tref,
                    &actor.address,
                    req.in_reply_to,
                    &body,
                    &validated_atts,
                    source_wake_id,
                    hop_depth,
                    false,
                    None,
                    vec![],
                    req.silent,
                    &req.skipped_targets,
                )
                .await?;
            if !req.secret_lease_ids.is_empty() {
                let wake_targets = self
                    .resolve_wake_targets_tx(&mut *tx, &tref, &wakes)
                    .await?;
                self.bind_secret_leases_tx(
                    &mut *tx,
                    actor,
                    &tref,
                    Some(seq),
                    &wake_targets,
                    &req.secret_lease_ids,
                )
                .await?;
            }
            let result = json!({
                "threadId": local_id,
                "homeSite": tref.home_site,
                "seq": seq,
                "revision": rev,
                "status": "committed",
                "wakes": wakes,
            });
            if let Some(ikey) = idempotency_key {
                let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
                sqlx::query(
                    "INSERT INTO idempotency_keys (
                        site_id, actor_key, route, home_site, thread_id, idempotency_key,
                        intent_hash, peer_operation_id, status_code, response_json, expires_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 200, $8, $9)",
                )
                .bind(self.site_id())
                .bind(&actor_canon)
                .bind(route_key)
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(ikey)
                .bind(&intent_hash)
                .bind(to_json(&result)?)
                .bind(exp)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            if !wakes.is_empty() {
                let _ = self.admit_waiting_wakes_for_thread(&tref).await;
                self.notify_wake_admission();
            }
            self.notify_outbox();
            self.publish_studio_event_with_audience(
                "post_created",
                Some(&local_id),
                None,
                &result,
                crate::federation::EventAudience::Thread(tref.clone()),
            );
            return Ok(result);
        }

        // Non-home site: require v3 peer capability before forwarding (Finding 17).
        drop(tx);
        self.require_peer_supports_v3(&tref.home_site).await?;
        let mut tx = self.db.begin_write().await?;
        // Re-check role & idempotency inside write tx after capability check.
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (membership_id, role) = role_opt.ok_or_else(|| {
            FedError::Forbidden("Not an active member of this thread".into())
        })?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Insufficient role to post".into()));
        }
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = $3
                   AND home_site = $4 AND thread_id = $5 AND idempotency_key = $6",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(route_key)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(ikey)
            .fetch_optional(&mut *tx)
            .await?
            {
                let stored_hash: String = row.try_get("intent_hash")?;
                if stored_hash != intent_hash {
                    return Err(FedError::with_code(
                        409,
                        "idempotency_conflict",
                        "Idempotency-Key reused with different post content",
                        None,
                    ));
                }
                let cached: Value = parse_json(&row.try_get::<String, _>("response_json")?)?;
                tx.commit().await?;
                return Ok(cached);
            }
        }
        let validated_atts = self
            .validate_and_resolve_attachments_tx(
                &mut *tx,
                &tref,
                &actor.address,
                &attach_refs,
                &raw_manifests,
            )
            .await?;

        // Enqueue signed /threads/submit without assigning provisional canonical seq.
        let op_id = new_uuid_v4();
        let mid_uuid = Uuid::parse_str(&membership_id)
            .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
        let now_ms = dt_to_ms(Utc::now());
        for att in &validated_atts {
            sqlx::query(
                "INSERT INTO blob_transfer_grants (id, site_id, peer_site_id, home_site, thread_id, operation_id, sha256, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
            )
            .bind(new_uuid_v4().to_string())
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(op_id.hyphenated().to_string())
            .bind(att.sha256.to_ascii_lowercase())
            .bind(now_ms + 300_000)
            .execute(&mut *tx)
            .await?;
        }
        if !req.secret_lease_ids.is_empty() {
            self.bind_secret_leases_tx(&mut *tx, actor, &tref, None, &[], &req.secret_lease_ids)
                .await?;
        }

        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: op_id,
            origin_site: self.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref.clone(),
            actor: Some(actor.address.clone()),
            membership_id: Some(mid_uuid),
            kind: "post".into(),
            issued_at: Utc::now(),
            body: json!({
                "in_reply_to": req.in_reply_to,
                "text": body,
                "attachments": validated_atts,
                "source_wake_id": source_wake_id,
                "hop_depth": hop_depth,
                "silent": req.silent,
                "skipped_targets": req.skipped_targets,
            }),
        };
        let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
        let pending_result = json!({
            "threadId": local_id,
            "homeSite": tref.home_site,
            "operationId": op_id,
            "status": "pending",
        });
        sqlx::query(
            "INSERT INTO thread_pending_submissions (operation_id, site_id, home_site, thread_id, actor_address, kind, payload_json, status, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'post', $6, 'pending', $7, $7)",
        )
        .bind(op_id.hyphenated().to_string())
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&actor_canon)
        .bind(&body)
        .bind(now_iso())
        .execute(&mut *tx)
        .await?;
        if let Some(ikey) = idempotency_key {
            let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
            sqlx::query(
                "INSERT INTO idempotency_keys (
                    site_id, actor_key, route, home_site, thread_id, idempotency_key,
                    intent_hash, peer_operation_id, status_code, response_json, expires_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 202, $9, $10)",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(route_key)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(ikey)
            .bind(&intent_hash)
            .bind(op_id.hyphenated().to_string())
            .bind(to_json(&pending_result)?)
            .bind(exp)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        // Attempt immediate forward; settle outbox + pending + idempotency atomically (R12, Finding 27).
        match self.send_signed_peer_op("/threads/submit", &signed).await {
            Ok(receipt) if receipt.payload.status == "committed" => {
                let committed_seq = receipt.payload.result.get("seq").and_then(Value::as_i64);
                let result = json!({
                    "threadId": local_id,
                    "homeSite": tref.home_site,
                    "operationId": op_id,
                    "seq": committed_seq,
                    "revision": receipt.payload.revision,
                    "status": "committed",
                });
                let mut stx = self.db.begin_write().await?;
                sqlx::query(
                    "UPDATE peer_outbox SET status = 'delivered', receipt_json = $3, updated_at = $4
                     WHERE site_id = $1 AND operation_id = $2",
                )
                .bind(self.site_id())
                .bind(op_id.hyphenated().to_string())
                .bind(to_json(&receipt)?)
                .bind(dt_to_ms(Utc::now()))
                .execute(&mut *stx)
                .await?;
                sqlx::query(
                    "UPDATE thread_pending_submissions SET status = 'committed', committed_seq = $2, committed_revision = $3, updated_at = $4
                     WHERE operation_id = $1",
                )
                .bind(op_id.hyphenated().to_string())
                .bind(committed_seq)
                .bind(receipt.payload.revision.map(|r| r as i64))
                .bind(now_iso())
                .execute(&mut *stx)
                .await?;
                self.settle_idempotency_key_tx(&mut *stx, op_id, 200, &result)
                    .await?;
                stx.commit().await?;
                let _ = self.sync_remote_thread(&tref).await;
                Ok(result)
            }
            Ok(receipt) if receipt.payload.status == "pending" => {
                self.notify_outbox();
                Ok(pending_result)
            }
            Ok(receipt) => {
                let err_msg = receipt.payload.result.to_string();
                let rej_resp = json!({
                    "threadId": local_id,
                    "homeSite": tref.home_site,
                    "operationId": op_id,
                    "status": "rejected",
                    "error": err_msg,
                });
                let mut stx = self.db.begin_write().await?;
                sqlx::query(
                    "UPDATE peer_outbox SET status = 'failed_permanent', receipt_json = $3, last_error = $4, updated_at = $5
                     WHERE site_id = $1 AND operation_id = $2",
                )
                .bind(self.site_id())
                .bind(op_id.hyphenated().to_string())
                .bind(to_json(&receipt)?)
                .bind(&err_msg)
                .bind(dt_to_ms(Utc::now()))
                .execute(&mut *stx)
                .await?;
                sqlx::query(
                    "UPDATE thread_pending_submissions SET status = 'rejected', error_message = $2, updated_at = $3
                     WHERE operation_id = $1",
                )
                .bind(op_id.hyphenated().to_string())
                .bind(&err_msg)
                .bind(now_iso())
                .execute(&mut *stx)
                .await?;
                self.settle_idempotency_key_tx(&mut *stx, op_id, 409, &rej_resp)
                    .await?;
                stx.commit().await?;
                Err(FedError::conflict(format!(
                    "Home rejected submission: {err_msg}"
                )))
            }
            Err(_) => {
                self.notify_outbox();
                Ok(pending_result)
            }
        }
    }

    pub async fn update_studio_thread(
        &self,
        actor: &Actor,
        route_id: &str,
        req: UpdateThreadReq,
    ) -> FedResult<Value> {
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let Some((mid_str, role)) = role_opt else {
            return Err(FedError::Forbidden("Admin role required".into()));
        };
        if !role.can_admin() {
            return Err(FedError::Forbidden("Admin role required".into()));
        }
        if let Some(ref st) = req.status
            && !matches!(st.as_str(), "open" | "closed")
        {
            return Err(FedError::BadRequest("Status must be open or closed".into()));
        }

        // Non-home sites MUST funnel shared mutations through home (Finding 16).
        if tref.home_site != self.site_id() {
            if req.project_id.is_some() {
                return Err(FedError::Forbidden(
                    "Project moves are only supported on the thread's home site".into(),
                ));
            }
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op_id = new_uuid_v4();
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: op_id,
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "thread_update".into(),
                issued_at: Utc::now(),
                body: json!({
                    "title": req.title.as_deref().map(str::trim),
                    "status": req.status,
                    "labels": req.labels,
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            self.require_peer_supports_v3(&tref.home_site).await?;
            match self.send_signed_peer_op("/threads/submit", &signed).await {
                Ok(receipt) if receipt.payload.status == "committed" => {
                    let _ = self.sync_remote_thread(&tref).await;
                }
                Ok(receipt) if receipt.payload.status == "pending" => {
                    self.notify_outbox();
                }
                Ok(receipt) => {
                    return Err(FedError::conflict(format!(
                        "Home rejected thread update: {}",
                        receipt.payload.result
                    )));
                }
                Err(_) => {
                    self.notify_outbox();
                }
            }
            return self.get_studio_thread_detail(actor, &local_id, false).await;
        }

        // Home site: update status, title, labels, project_id atomically in one home revision.
        let mut changed_meta = false;
        let cur_row = sqlx::query(
            "SELECT project_id, title, status, labels_json, iid, creator, current_seq, created_at
             FROM threads WHERE local_id = $1 AND site_id = $2",
        )
        .bind(&local_id)
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;
        let old_project_id: Option<String> = cur_row.try_get("project_id")?;
        let mut title: String = cur_row.try_get("title")?;
        let status: String = cur_row.try_get("status")?;
        let mut labels_val: Value = parse_json(&cur_row.try_get::<String, _>("labels_json")?)?;
        let mut project_id = old_project_id.clone();

        if let Some(ref st) = req.status
            && st != &status
        {
            self.set_thread_status_home_tx(&mut *tx, &tref, &actor.address, st)
                .await?;
        }
        if let Some(ref new_title) = req.title {
            let trimmed = new_title.trim();
            if trimmed.is_empty() {
                return Err(FedError::BadRequest("Thread title must not be empty".into()));
            }
            title = trimmed.to_owned();
            changed_meta = true;
        }
        if let Some(ref new_labels) = req.labels {
            labels_val = json!(new_labels);
            changed_meta = true;
        }
        if let Some(ref new_proj_raw) = req.project_id {
            let new_proj = if new_proj_raw.trim().is_empty() {
                None
            } else {
                Some(new_proj_raw.trim().to_owned())
            };
            if new_proj != old_project_id {
                // Moving requires admin on both source (if any) and destination (if any) projects (Finding 3).
                if let Some(ref src_pid) = old_project_id {
                    let sr = self.get_project_permission_tx(&mut *tx, src_pid, actor).await?;
                    if !sr.is_some_and(|r| r.can_admin()) {
                        return Err(FedError::Forbidden(
                            "Admin permission on source project required to move thread".into(),
                        ));
                    }
                }
                if let Some(ref dst_pid) = new_proj {
                    let exists: Option<i64> = sqlx::query_scalar(
                        "SELECT 1 FROM projects WHERE site_id = $1 AND id = $2",
                    )
                    .bind(self.site_id())
                    .bind(dst_pid)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if exists.is_none() {
                        return Err(FedError::NotFound(format!("Target project '{dst_pid}' not found")));
                    }
                    let dr = self.get_project_permission_tx(&mut *tx, dst_pid, actor).await?;
                    if !dr.is_some_and(|r| r.can_admin()) {
                        return Err(FedError::Forbidden(
                            "Admin permission on destination project required to move thread".into(),
                        ));
                    }
                }
                sqlx::query("DELETE FROM project_thread_plans WHERE local_id = $1")
                    .bind(&local_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("UPDATE threads SET pinned = 0, pinned_at = NULL, pinned_by = NULL WHERE local_id = $1")
                    .bind(&local_id)
                    .execute(&mut *tx)
                    .await?;
                project_id = new_proj;
                changed_meta = true;
            }
        }

        if changed_meta {
            let now = now_iso();
            sqlx::query(
                "UPDATE threads SET title = $2, labels_json = $3, project_id = $4, updated_at = $5
                 WHERE local_id = $1",
            )
            .bind(&local_id)
            .bind(&title)
            .bind(to_json(&labels_val)?)
            .bind(project_id.as_deref())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            // Use the single complete thread/meta effect builder so summary state is preserved on replicas (R11).
            let meta_val = self
                .build_thread_meta_effect_value_tx(&mut *tx, &tref)
                .await?;
            self.append_home_revision_tx(
                &mut *tx,
                &tref,
                vec![RevisionEffect {
                    collection: "thread".into(),
                    key: "meta".into(),
                    value: meta_val,
                }],
                &[],
            )
            .await?;
        }
        tx.commit().await?;
        self.notify_outbox();
        self.get_studio_thread_detail(actor, &local_id, false).await
    }

    // -----------------------------------------------------------------------
    // Invitations (`server-spec.md` §3.2)
    // -----------------------------------------------------------------------

    pub async fn create_invitation(
        &self,
        actor: &Actor,
        route_id: &str,
        req: CreateInvitationReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human administrators may send invitations".into(),
            ));
        }
        let (_local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let invitee = Address::from_str(req.invitee.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid invitee address: {e}")))?;
        if !invitee.is_account() {
            return Err(FedError::BadRequest(
                "Invitee must be a canonical account (<name>@<site>~<id>)".into(),
            ));
        }
        let role = ThreadRole::from_str(&req.role)
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        if role == ThreadRole::Creator {
            return Err(FedError::BadRequest("Cannot invite with creator role".into()));
        }

        if tref.home_site != self.site_id() {
            self.require_peer_supports_v3(&tref.home_site).await?;
            let mut tx = self.db.begin_write().await?;
            let Some((mid_str, actor_role)) =
                self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?
            else {
                return Err(FedError::Forbidden(
                    "Thread admin authority required to invite participants".into(),
                ));
            };
            if !actor_role.can_admin() {
                return Err(FedError::Forbidden(
                    "Thread admin authority required to invite participants".into(),
                ));
            }
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "invite".into(),
                issued_at: Utc::now(),
                body: json!({
                    "invitee": invitee.as_canonical(),
                    "role": role.as_str(),
                    "expires_at": req.expires_at,
                    "disclose_history_confirmed": req.disclose_history_confirmed,
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "rejected" {
                return Err(FedError::conflict(format!(
                    "Home rejected invitation: {}",
                    receipt.payload.result
                )));
            }
            let inv_id = receipt
                .payload
                .result
                .get("invitation_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            return Ok(json!({
                "invitationId": inv_id,
                "homeSite": tref.home_site,
                "threadId": tref.thread_id,
                "inviter": actor.address.as_canonical(),
                "invitee": invitee.as_canonical(),
                "role": role.as_str(),
                "status": if receipt.payload.status == "committed" { "pending" } else { receipt.payload.status.as_str() },
            }));
        }

        if invitee.site != self.site_id() {
            self.require_peer_supports_v3(&invitee.site).await?;
        }

        let mut tx = self.db.begin_write().await?;
        let actor_role = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        if !actor_role.is_some_and(|(_, r)| r.can_admin()) {
            return Err(FedError::Forbidden(
                "Thread admin authority required to invite participants".into(),
            ));
        }

        let title: String = sqlx::query_scalar(
            "SELECT title FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut *tx)
        .await?;

        let inv_id = new_uuid_v4().hyphenated().to_string();
        let now = now_iso();
        sqlx::query(
            "INSERT INTO thread_invitations (
                invitation_id, site_id, home_site, thread_id, thread_title,
                inviter_address, invitee_address, invitee_site, invitee_account_id,
                role, status, expires_at, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'pending', $11, $12, $12)",
        )
        .bind(&inv_id)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&title)
        .bind(actor.address.as_canonical())
        .bind(invitee.as_canonical())
        .bind(&invitee.site)
        .bind(invitee.discriminator_id().unwrap_or(""))
        .bind(role.as_str())
        .bind(req.expires_at.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        if invitee.site != self.site_id() {
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: invitee.site.clone(),
                thread: tref.clone(),
                actor: None,
                membership_id: None,
                kind: "invite".into(),
                issued_at: Utc::now(),
                body: json!({
                    "invitation_id": inv_id,
                    "invitee": invitee.as_canonical(),
                    "inviter": actor.address.as_canonical(),
                    "role": role.as_str(),
                    "title": title,
                    "expires_at": req.expires_at,
                }),
            };
            self.enqueue_peer_op_tx(&mut *tx, "/threads/invite", op).await?;
        }
        tx.commit().await?;
        self.notify_outbox();

        Ok(json!({
            "invitationId": inv_id,
            "homeSite": tref.home_site,
            "threadId": tref.thread_id,
            "threadTitle": title,
            "inviter": actor.address.as_canonical(),
            "invitee": invitee.as_canonical(),
            "role": role.as_str(),
            "status": "pending",
        }))
    }

    pub async fn list_invitations_for_actor(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        let aid = actor.address.discriminator_id().unwrap_or("");
        let rows = sqlx::query(
            "SELECT invitation_id, home_site, thread_id, thread_title, inviter_address,
                    invitee_address, role, status, expires_at, created_at
             FROM thread_invitations
             WHERE site_id = $1 AND invitee_site = $2 AND invitee_account_id = $3
             ORDER BY created_at DESC",
        )
        .bind(self.site_id())
        .bind(&actor.address.site)
        .bind(aid)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "invitationId": r.get::<String, _>(0),
                    "homeSite": r.get::<String, _>(1),
                    "threadId": r.get::<String, _>(2),
                    "threadTitle": r.get::<String, _>(3),
                    "inviter": r.get::<String, _>(4),
                    "invitee": r.get::<String, _>(5),
                    "role": r.get::<String, _>(6),
                    "status": r.get::<String, _>(7),
                    "expiresAt": r.get::<Option<String>, _>(8),
                    "createdAt": r.get::<String, _>(9),
                })
            })
            .collect())
    }

    pub async fn decide_invitation(
        &self,
        actor: &Actor,
        invitation_id: &str,
        decision: &str,
    ) -> FedResult<Value> {
        self.decide_invitation_scoped(actor, None, invitation_id, decision)
            .await
    }

    /// ThreadRef-scoped invitation decision (R15). When `thread` is None (global `/me/invitations/{id}`),
    /// fails closed with 409 if the bare invitation_id collides across multiple homes.
    pub async fn decide_invitation_scoped(
        &self,
        actor: &Actor,
        thread: Option<&ThreadRef>,
        invitation_id: &str,
        decision: &str,
    ) -> FedResult<Value> {
        if !matches!(decision, "accept" | "decline") {
            return Err(FedError::BadRequest("Decision must be accept or decline".into()));
        }
        // Perform status, expiry, and inviter-authority checks INSIDE the write transaction (Finding 17).
        let mut tx = self.db.begin_write().await?;
        let row = if let Some(tref) = thread {
            sqlx::query(
                "SELECT home_site, thread_id, thread_title, inviter_address, invitee_site,
                        invitee_account_id, invitee_address, role, status, expires_at
                 FROM thread_invitations
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(invitation_id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound("Invitation not found".into()))?
        } else {
            let mut rows = sqlx::query(
                "SELECT home_site, thread_id, thread_title, inviter_address, invitee_site,
                        invitee_account_id, invitee_address, role, status, expires_at
                 FROM thread_invitations
                 WHERE site_id = $1 AND invitation_id = $2
                 LIMIT 2",
            )
            .bind(self.site_id())
            .bind(invitation_id)
            .fetch_all(&mut *tx)
            .await?;
            if rows.len() > 1 {
                return Err(FedError::with_code(
                    409,
                    "ambiguous_invitation_id",
                    format!("Invitation '{invitation_id}' matches multiple threads; specify homeSite and threadId"),
                    None,
                ));
            }
            rows.pop()
                .ok_or_else(|| FedError::NotFound("Invitation not found".into()))?
        };

        let status: String = row.try_get("status")?;
        if status != "pending" {
            return Err(FedError::conflict(format!("Invitation already '{status}'")));
        }
        let tref = ThreadRef {
            home_site: row.try_get("home_site")?,
            thread_id: row.try_get("thread_id")?,
        };
        let inv_site: String = row.try_get("invitee_site")?;
        let inv_acc: String = row.try_get("invitee_account_id")?;
        if inv_site != actor.address.site || Some(inv_acc.as_str()) != actor.address.discriminator_id() {
            return Err(FedError::Forbidden("Only the invitee may decide".into()));
        }
        if let Some(exp_str) = row.try_get::<Option<String>, _>("expires_at")?
            && let Ok(exp_dt) = chrono::DateTime::parse_from_rfc3339(&exp_str)
            && exp_dt.with_timezone(&Utc) <= Utc::now()
        {
            sqlx::query(
                "UPDATE thread_invitations SET status = 'expired', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(invitation_id)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Err(FedError::conflict("Invitation has expired"));
        }
        let title: String = row.try_get("thread_title")?;
        let inviter_str: String = row.try_get("inviter_address")?;
        let role_str: String = row.try_get("role")?;

        if tref.home_site == self.site_id() {
            let now = now_iso();
            if decision == "decline" {
                sqlx::query(
                    "UPDATE thread_invitations SET status = 'declined', decided_at = $5, decided_by = $6, updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(invitation_id)
                .bind(&now)
                .bind(actor.address.as_canonical())
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(json!({ "invitationId": invitation_id, "status": "declined" }));
            }
            // Verify inviter still holds active thread/site admin authority before admitting (Finding 17).
            let inviter_addr = Address::from_str(&inviter_str)
                .map_err(|_| FedError::Forbidden("Inviter address is invalid".into()))?;
            let inviter_actor = Actor {
                address: inviter_addr,
                is_human: true,
                user_id: None,
            };
            let inviter_role = self
                .get_actor_thread_role_tx(&mut *tx, &tref, &inviter_actor)
                .await?;
            if !inviter_role.is_some_and(|(_, r)| r.can_admin()) {
                return Err(FedError::Forbidden(
                    "Inviter no longer holds admin authority for this thread".into(),
                ));
            }

            let mid = new_uuid_v4().to_string();
            let next_rev: i64 = sqlx::query_scalar(
                "SELECT current_revision + 1 FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .fetch_one(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO thread_memberships (
                    membership_id, site_id, home_site, thread_id, member_address,
                    member_site, member_account_id, member_kind, role, trigger_policy,
                    active, admitted_revision, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 'mention', 1, $10, $11, $11)",
            )
            .bind(&mid)
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(actor.address.as_canonical())
            .bind(&actor.address.site)
            .bind(&inv_acc)
            .bind(if actor.is_human { "human" } else { "agent" })
            .bind(&role_str)
            .bind(next_rev)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_invitations SET status = 'accepted', decided_at = $5, decided_by = $6, membership_id = $7, updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(invitation_id)
            .bind(&now)
            .bind(actor.address.as_canonical())
            .bind(&mid)
            .execute(&mut *tx)
            .await?;
            let _change = self
                .append_home_revision_tx(
                    &mut *tx,
                    &tref,
                    vec![RevisionEffect {
                        collection: "memberships".into(),
                        key: mid.clone(),
                        value: json!({
                            "membership_id": mid,
                            "member_address": actor.address.as_canonical(),
                            "member_site": actor.address.site,
                            "member_account_id": inv_acc,
                            "member_kind": if actor.is_human { "human" } else { "agent" },
                            "role": role_str,
                            "trigger_policy": "mention",
                            "active": true,
                            "admitted_revision": next_rev,
                            "revoked_revision": null,
                            "created_at": now,
                            "updated_at": now,
                        }),
                    }],
                    &[],
                )
                .await?;
            tx.commit().await?;
            self.notify_outbox();
            return Ok(json!({
                "invitationId": invitation_id,
                "status": "accepted",
                "membershipId": mid,
            }));
        }

        // Remote invitation: durably enqueue signed /threads/decide in peer_outbox BEFORE sending (Finding 27).
        let op_id = new_uuid_v4();
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: op_id,
            origin_site: self.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref.clone(),
            actor: Some(actor.address.clone()),
            membership_id: None,
            kind: "decide".into(),
            issued_at: Utc::now(),
            body: json!({
                "invitation_id": invitation_id,
                "decision": decision,
                "member_kind": if actor.is_human { "human" } else { "agent" },
            }),
        };
        let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/decide", op).await?;
        tx.commit().await?;

        let receipt = match self.send_signed_peer_op("/threads/decide", &signed).await {
            Ok(r) => r,
            Err(_) => {
                self.notify_outbox();
                return Ok(json!({
                    "invitationId": invitation_id,
                    "operationId": op_id,
                    "status": "pending",
                }));
            }
        };

        let now = now_iso();
        if receipt.payload.status == "pending" {
            self.notify_outbox();
            return Ok(json!({
                "invitationId": invitation_id,
                "operationId": op_id,
                "status": "pending",
            }));
        }
        if receipt.payload.status != "committed" {
            let err_msg = receipt.payload.result.to_string();
            let _ = sqlx::query(
                "UPDATE peer_outbox SET status = 'failed_permanent', receipt_json = $3, last_error = $4, updated_at = $5
                 WHERE site_id = $1 AND operation_id = $2",
            )
            .bind(self.site_id())
            .bind(op_id.hyphenated().to_string())
            .bind(to_json(&receipt).unwrap_or_default())
            .bind(&err_msg)
            .bind(dt_to_ms(Utc::now()))
            .execute(self.db.pool())
            .await;
            return Err(FedError::conflict(format!(
                "Home rejected invitation decision: {err_msg}"
            )));
        }

        let _ = sqlx::query(
            "UPDATE peer_outbox SET status = 'delivered', receipt_json = $3, updated_at = $4
             WHERE site_id = $1 AND operation_id = $2",
        )
        .bind(self.site_id())
        .bind(op_id.hyphenated().to_string())
        .bind(to_json(&receipt).unwrap_or_default())
        .bind(dt_to_ms(Utc::now()))
        .execute(self.db.pool())
        .await;

        let new_status = if decision == "accept" { "accepted" } else { "declined" };
        let membership_id = receipt.payload.result.get("membership_id").and_then(Value::as_str);
        sqlx::query(
            "UPDATE thread_invitations SET status = $5, decided_at = $6, decided_by = $7, membership_id = $8, updated_at = $6
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(invitation_id)
        .bind(new_status)
        .bind(&now)
        .bind(actor.address.as_canonical())
        .bind(membership_id)
        .execute(self.db.pool())
        .await?;

        if decision == "accept" {
            let mut tx = self.db.begin_write().await?;
            let local_id = self
                .ensure_replica_thread_row_tx(&mut *tx, &tref, &title, "", "open", 0)
                .await?;
            let _ = ensure_thread_workspace_tx(&mut *tx, self.site_id(), &tref).await?;
            tx.commit().await?;
            let _ = self.sync_remote_thread(&tref).await;
            return Ok(json!({
                "invitationId": invitation_id,
                "status": "accepted",
                "membershipId": membership_id,
                "threadLocalId": local_id,
                "homeSite": tref.home_site,
                "threadId": tref.thread_id,
            }));
        }

        Ok(json!({ "invitationId": invitation_id, "status": "declined" }))
    }

    // -----------------------------------------------------------------------
    // Worker Catalog & Agent Spawn Requests (`server-spec.md` §5.2)
    // -----------------------------------------------------------------------

    pub(crate) fn catalog_permissions(&self, harness: &str) -> (String, Vec<String>) {
        let ceiling = crate::federation::gate::resolve_worker_ceiling(
            self.harness_permission(harness),
            self.config.default_worker_permission.as_deref(),
        );
        let mut allowed = vec!["read-only".to_owned()];
        if matches!(ceiling, "workspace-write" | "full-access") {
            allowed.push("workspace-write".to_owned());
        }
        if ceiling == "full-access" {
            allowed.push("full-access".to_owned());
        }
        (ceiling.to_owned(), allowed)
    }

    pub async fn build_local_worker_catalog(
        &self,
        site_filter: Option<&str>,
    ) -> FedResult<Vec<WorkerCatalogEntry>> {
        if let Some(sf) = site_filter
            && sf != self.site_id()
        {
            return Ok(Vec::new());
        }
        // Idle polls establish presence without taking ownership. Unexpired
        // execution leases also survive restarts and long, fully occupied turns.
        let leased: Vec<String> = sqlx::query_scalar(
            "SELECT harness FROM harness_worker_leases WHERE site_id = $1 AND lease_expires_at > $2",
        )
        .bind(self.site_id())
        .bind(dt_to_ms(Utc::now()))
        .fetch_all(self.db.pool())
        .await?;
        let harnesses: std::collections::BTreeSet<_> = leased
            .into_iter()
            .chain(self.active_worker_harnesses())
            .map(|name| name.to_ascii_lowercase())
            .collect();
        let mut out = Vec::with_capacity(harnesses.len());
        for harness in harnesses {
            let (default_model, models) = self
                .account_pool
                .harness_models(&harness)
                .unwrap_or((None, Vec::new()));
            let (default_perm, allowed) = self.catalog_permissions(&harness);
            let models_loading = models.is_empty() && !self.account_pool.has_models_loaded(&harness);
            out.push(WorkerCatalogEntry {
                address: format!("{harness}@{}", self.site_id()),
                site: self.site_id().to_owned(),
                harness,
                status: "online".into(),
                models_loading,
                permission: default_perm,
                allowed_permissions: allowed,
                default_model,
                models,
            });
        }

        Ok(out)
    }

    /// Studio's directory includes mirrored services for discovery, even when
    /// their current availability and permissions have not been verified.
    pub async fn studio_worker_catalog(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        let local = self.build_local_worker_catalog_for_requester(Some(&actor.address), None).await?;
        let mut workers: Vec<Value> = local.into_iter().map(|entry| {
            let mut value = json!(entry);
            value["id"] = json!(entry.address);
            value["name"] = json!(entry.harness);
            value["owners"] = json!([]);
            value["isLocal"] = json!(true);
            value
        }).collect();
        let rows = sqlx::query(
            "SELECT address, resource_site, description, capabilities
             FROM directory_resources
             WHERE site_id = $1 AND resource_site != $1 AND kind = 'service' AND blocked = 0
             ORDER BY address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        for row in rows {
            let address: String = row.get(0);
            let site: String = row.get(1);
            let capabilities: Value = serde_json::from_str(&row.get::<String, _>(3)).unwrap_or_default();
            let harness = capabilities.get("harness").and_then(Value::as_str)
                .unwrap_or_else(|| address.split('@').next().unwrap_or(&address));
            let models: Vec<HarnessModelSpec> = capabilities.get("models").cloned()
                .and_then(|m| serde_json::from_value(m).ok()).unwrap_or_default();
            let default_model = capabilities.get("defaultModel").or_else(|| capabilities.get("default_model"))
                .or_else(|| capabilities.get("model")).and_then(Value::as_str)
                .filter(|id| models.iter().any(|m| m.id == *id));
            workers.push(json!({
                "id": address, "address": address, "name": harness, "harness": harness,
                "site": site, "description": row.get::<String, _>(2), "owners": [],
                "status": "unknown", "modelsLoading": models.is_empty(), "models": models,
                "defaultModel": default_model, "allowedPermissions": [], "isLocal": false,
            }));
        }
        Ok(workers)
    }

    /// Serialize local agents consistently for bootstrap and mutation responses.
    pub(crate) async fn studio_agent_identities(&self, actor: &Actor, address: Option<&str>) -> FedResult<Vec<Value>> {
        let is_admin = self.is_site_admin_async(actor).await?;
        let workers = self.build_local_worker_catalog(None).await?;
        let rows = sqlx::query(
            "SELECT a.*, t.local_id, t.iid, t.title,
                    EXISTS(SELECT 1 FROM turns r JOIN turn_attempts x ON x.id = r.current_attempt_id
                        WHERE r.site_id = a.site_id AND r.conversation_address = a.address
                        AND r.status IN ('claimed', 'running') AND x.lease_expires_at > $3) AS busy
             FROM agents a LEFT JOIN threads t
               ON t.site_id = a.site_id AND t.home_site = a.home_site AND t.thread_id = a.thread_id
             WHERE a.site_id = $1 AND a.retired = 0
               AND ($2 IS NULL OR lower(a.address) = lower($2))
               AND (a.provision_request_id IS NULL OR EXISTS(
                   SELECT 1 FROM thread_memberships m WHERE m.site_id = a.site_id
                   AND m.home_site = a.home_site AND m.thread_id = a.thread_id
                   AND m.member_account_id = a.agent_id AND m.member_site = a.site_id))
             ORDER BY lower(a.name)",
        )
        .bind(self.site_id())
        .bind(address)
        .bind(dt_to_ms(Utc::now()))
        .fetch_all(self.db.pool())
        .await?;
        let mut identities = Vec::new();
        for r in rows {
            let tref = ThreadRef { home_site: r.get("home_site"), thread_id: r.get("thread_id") };
            let role = self.get_actor_thread_role_pool(&tref, actor).await?;
            let creator: String = r.get("creator_address");
            let is_creator = Address::from_str(&creator).ok().is_some_and(|a| same_account_id(&a, &actor.address))
                || creator.eq_ignore_ascii_case(&actor.address.as_canonical());
            if !is_admin && !is_creator && role.is_none() {
                continue;
            }
            let archived = r.get::<i64, _>("archived") != 0;
            let worker_address: String = r.get("worker_address");
            let worker_online = workers.iter().any(|w| w.address.eq_ignore_ascii_case(&worker_address));
            let status = if archived { "archived" } else if r.get::<i64, _>("busy") != 0 { "busy" }
                else if worker_online { "idle" } else { "offline" };
            let display_name: String = r.get("display_name");
            let name: String = r.get("name");
            let can_manage = actor.is_human && (is_admin || is_creator || role.is_some_and(|(_, r)| r.can_admin()));
            identities.push(json!({
                "address": r.get::<String, _>("address"), "name": name,
                "displayName": if display_name.is_empty() { name } else { display_name },
                "kind": "agent", "site": self.site_id(), "status": status,
                "harness": r.get::<String, _>("harness"), "workerAddress": worker_address,
                "model": r.get::<String, _>("model"), "reasoningEffort": r.get::<String, _>("reasoning_effort"),
                "sandboxMode": r.get::<String, _>("sandbox_mode"),
                "accountSlotId": r.get::<String, _>("account_slot_id"),
                "permissionPolicyVersion": r.get::<i64, _>("permission_policy_version"),
                "homeSite": tref.home_site, "threadId": tref.thread_id,
                "originThreadId": r.get::<Option<String>, _>("local_id"),
                "originThreadIid": r.get::<Option<i64>, _>("iid"),
                "originThreadTitle": r.get::<Option<String>, _>("title"),
                "creator": creator, "archived": archived, "archivedAt": r.get::<Option<String>, _>("archived_at"),
                "canManage": can_manage, "canRename": can_manage && tref.home_site == self.site_id(),
            }));
        }
        Ok(identities)
    }

    pub(crate) async fn studio_agent_identity(&self, actor: &Actor, address: &str) -> FedResult<Value> {
        self.studio_agent_identities(actor, Some(address)).await?.pop()
            .ok_or_else(|| FedError::NotFound(format!("Agent '{address}' not found")))
    }

    pub async fn list_agent_workers(
        &self,
        requester: &Address,
        thread: &ThreadRef,
        site_filter: Option<&str>,
    ) -> FedResult<Vec<WorkerCatalogEntry>> {
        // On non-home sites, route catalog discovery through home with actor's membership_id (Finding 18).
        if thread.home_site != self.site_id() {
            let mid_opt: Option<String> = if let Some(rid) = requester.discriminator_id() {
                sqlx::query_scalar(
                    "SELECT membership_id FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND member_site = $4 AND member_account_id = $5 AND active = 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&requester.site)
                .bind(rid)
                .fetch_optional(self.db.pool())
                .await?
            } else {
                None
            };
            let Some(mid_str) = mid_opt else {
                return Err(FedError::Forbidden(
                    "Active thread membership required to inspect worker catalog".into(),
                ));
            };
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: thread.home_site.clone(),
                thread: thread.clone(),
                actor: Some(requester.clone()),
                membership_id: Some(mid_uuid),
                kind: "workers".into(),
                issued_at: Utc::now(),
                body: json!({
                    "requester": requester.as_canonical(),
                    "site_filter": site_filter,
                }),
            };
            let signed = self.identity.sign_thread_op(op)?;
            let receipt = self.send_signed_peer_op("/threads/workers", &signed).await?;
            if let Some(arr) = receipt.payload.result.get("workers")
                && let Ok(entries) = serde_json::from_value::<Vec<WorkerCatalogEntry>>(arr.clone())
            {
                return Ok(entries);
            }
            return Ok(Vec::new());
        }

        // Home site: combine requester-filtered local catalog with paired resource sites.
        let mut catalog = self.build_local_worker_catalog_for_requester(Some(requester), site_filter).await?;
        let peers = self.list_pinned_peers().await.unwrap_or_default();
        for peer in peers {
            if peer.blocked {
                continue;
            }
            if let Some(sf) = site_filter
                && sf != peer.site_id
            {
                continue;
            }
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: peer.site_id.clone(),
                thread: thread.clone(),
                actor: None,
                membership_id: None,
                kind: "workers".into(),
                issued_at: Utc::now(),
                body: json!({
                    "requester": requester.as_canonical(),
                    "site_filter": peer.site_id,
                }),
            };
            if let Ok(signed) = self.identity.sign_thread_op(op)
                && let Ok(receipt) = self.send_signed_peer_op("/threads/workers", &signed).await
                && let Some(arr) = receipt.payload.result.get("workers")
                && let Ok(remote_entries) = serde_json::from_value::<Vec<WorkerCatalogEntry>>(arr.clone())
            {
                catalog.extend(remote_entries);
            }
        }
        Ok(catalog)
    }

}

/// Shared strict worker-catalog validation for spawn requests, provisioning, and direct spawn (R14, S §5.2).
/// Rejects offline workers, loading catalogs, empty model inventories, unknown models,
/// unsupported or empty-list reasoning efforts, and disallowed permission tiers.
pub(crate) fn validate_worker_selection_against_catalog(
    catalog: &[WorkerCatalogEntry],
    harness: &str,
    model: &str,
    reasoning_effort: Option<&str>,
    sandbox_mode: &str,
) -> Option<String> {
    let Some(w) = catalog
        .iter()
        .find(|w| w.harness.eq_ignore_ascii_case(harness))
    else {
        return Some(format!("Worker harness '{harness}' is not available"));
    };
    if !w.status.eq_ignore_ascii_case("online") {
        return Some(format!("Worker harness '{harness}' is offline"));
    }
    if w.models_loading {
        return Some(format!("Worker '{harness}' models are still loading"));
    }
    if w.allowed_permissions.is_empty() || !w.allowed_permissions.iter().any(|p| p == sandbox_mode) {
        return Some(format!(
            "Permission '{sandbox_mode}' is not allowed for '{harness}'"
        ));
    }
    if w.models.is_empty() {
        return Some(format!(
            "Worker '{harness}' has no eligible models available"
        ));
    }
    let model_trimmed = model.trim();
    let Some(mspec) = w.models.iter().find(|m| m.id == model_trimmed) else {
        return Some(format!("Model '{model_trimmed}' is not advertised by '{harness}'"));
    };
    if let Some(eff) = reasoning_effort.map(str::trim).filter(|s| !s.is_empty()) {
        if mspec.reasoning_efforts.is_empty()
            || !mspec.reasoning_efforts.iter().any(|e| e == eff)
        {
            return Some(format!(
                "Reasoning effort '{eff}' is not supported by model '{model_trimmed}'"
            ));
        }
    }
    None
}

impl FederationEngine {
    pub(crate) async fn build_local_worker_catalog_for_requester(
        &self,
        requester: Option<&Address>,
        site_filter: Option<&str>,
    ) -> FedResult<Vec<WorkerCatalogEntry>> {
        let mut entries = self.build_local_worker_catalog(site_filter).await?;
        let Some(req_addr) = requester else {
            return Ok(entries);
        };
        // Fail closed on policy evaluation errors and pass accurate `is_local` (R14, S §5.2).
        let is_local = req_addr.site.eq_ignore_ascii_case(self.site_id());
        let mut conn = self.db.pool().acquire().await?;
        let mut allowed_entries = Vec::with_capacity(entries.len());
        for entry in entries.drain(..) {
            let Ok(waddr) = Address::from_str(&entry.address) else {
                continue;
            };
            let (decision, _) = self
                .evaluate_single_resource_policy_tx(&mut conn, &waddr, req_addr, is_local)
                .await?;
            if matches!(
                decision,
                crate::federation::types::AgentAccessDecision::Reject { .. }
            ) {
                continue;
            }
            if !entry.allowed_permissions.is_empty() {
                allowed_entries.push(entry);
            }
        }
        Ok(allowed_entries)
    }

    pub async fn create_agent_spawn_request(
        &self,
        requester: &Actor,
        thread: &ThreadRef,
        triggered_by_seq: Option<i64>,
        source_wake_id: Option<String>,
        source_hop_depth: u32,
        read_only: bool,
        idempotency_key: Option<&str>,
        req: CreateAgentSpawnReq,
    ) -> FedResult<Value> {
        if read_only {
            return Err(FedError::with_code(
                403,
                "spawn_forbidden",
                "Spawn requests are forbidden from read-only or side-query attempts",
                None,
            ));
        }

        // Check idempotency key before applying defaults.
        let req_hash = sha256_hex(to_json(&req)?.as_bytes());
        if let Some(ikey) = idempotency_key {
            let existing = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = 'spawn-request'
                   AND home_site = $3 AND thread_id = $4 AND idempotency_key = $5",
            )
            .bind(self.site_id())
            .bind(requester.address.as_canonical())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(ikey)
            .fetch_optional(self.db.pool())
            .await?;
            if let Some(row) = existing {
                let stored: String = row.try_get("intent_hash")?;
                if stored != req_hash {
                    return Err(FedError::with_code(
                        409,
                        "idempotency_conflict",
                        "Idempotency-Key reused with different spawn request parameters",
                        None,
                    ));
                }
                return parse_json(&row.try_get::<String, _>("response_json")?);
            }
        }

        // Require exactly one of workerAddress or harness.
        let wa = req.worker_address.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let ha = req.harness.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if wa.is_some() == ha.is_some() {
            return Err(FedError::with_code(
                400,
                "invalid_worker",
                "Specify exactly one of workerAddress or harness",
                None,
            ));
        }

        let catalog = self.list_agent_workers(&requester.address, thread, None).await?;
        let chosen = if let Some(addr) = wa {
            catalog
                .iter()
                .find(|w| w.address.eq_ignore_ascii_case(addr))
                .ok_or_else(|| {
                    FedError::with_code(
                        400,
                        "invalid_worker",
                        format!("Worker '{addr}' not found in authorized catalog"),
                        None,
                    )
                })?
        } else {
            let h = ha.unwrap();
            let local_matches: Vec<_> = catalog
                .iter()
                .filter(|w| w.site == self.site_id() && w.harness.eq_ignore_ascii_case(h))
                .collect();
            if local_matches.len() == 1 {
                local_matches[0]
            } else {
                let remote_matches: Vec<_> = catalog
                    .iter()
                    .filter(|w| w.harness.eq_ignore_ascii_case(h))
                    .collect();
                if remote_matches.is_empty() {
                    return Err(FedError::with_code(
                        400,
                        "invalid_worker",
                        format!("No worker offers harness '{h}'"),
                        None,
                    ));
                }
                if remote_matches.len() > 1 {
                    let mut extra = Map::new();
                    extra.insert(
                        "alternatives".into(),
                        json!(remote_matches.iter().map(|w| w.address.clone()).collect::<Vec<_>>()),
                    );
                    return Err(FedError::with_code(
                        409,
                        "ambiguous_worker",
                        format!("Multiple workers offer harness '{h}'; specify workerAddress"),
                        Some(extra),
                    ));
                }
                remote_matches[0]
            }
        };

        if chosen.status != "online" {
            return Err(FedError::with_code(
                409,
                "worker_unavailable",
                format!("Worker '{}' is offline", chosen.address),
                None,
            ));
        }
        if chosen.models_loading {
            return Err(FedError::with_code(
                409,
                "models_loading",
                format!("Model catalog for '{}' is still loading", chosen.address),
                None,
            ));
        }

        let model_id = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or(chosen.default_model.as_deref())
            .ok_or_else(|| {
                FedError::with_code(
                    400,
                    "invalid_model",
                    "No default model advertised; specify model explicitly",
                    None,
                )
            })?;
        let model_spec: &HarnessModelSpec = chosen
            .models
            .iter()
            .find(|m| m.id == model_id)
            .ok_or_else(|| {
                FedError::with_code(
                    400,
                    "invalid_model",
                    format!("Model '{model_id}' is not advertised by '{}'", chosen.address),
                    None,
                )
            })?;

        let effort: Option<String> = match req.reasoning_effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(e) => {
                if !model_spec.reasoning_efforts.iter().any(|x| x == e) {
                    return Err(FedError::with_code(
                        400,
                        "invalid_effort",
                        format!("Reasoning effort '{e}' is not supported by model '{model_id}' on '{}'", chosen.address),
                        None,
                    ));
                }
                Some(e.to_owned())
            }
            None => model_spec.default_reasoning_effort.clone(),
        };

        let sandbox_mode = req
            .sandbox_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&chosen.permission);
        if !chosen.allowed_permissions.iter().any(|p| p == sandbox_mode) {
            return Err(FedError::with_code(
                400,
                "invalid_permission",
                format!("Permission '{sandbox_mode}' is not allowed on '{}'", chosen.address),
                None,
            ));
        }

        let requested_name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => Some(validate_agent_name(n)?),
            None => None,
        };

        let req_id = format!("sr-{}", &new_uuid_v4().simple().to_string()[..10]);
        let now = now_iso();
        let resp = json!({
            "id": req_id,
            "status": "pending",
            "workerAddress": chosen.address,
            "harness": chosen.harness,
            "model": model_id,
            "reasoningEffort": effort,
            "sandboxMode": sandbox_mode,
            "requestedName": requested_name,
            "spawnedAgentAddress": null,
            "initialPostSeq": null,
            "decisionNote": null,
        });

        // Atomically recheck idempotency key, insert spawn request, and save key in ONE write tx (Finding 14).
        let mut wtx = self.db.begin_write().await?;
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = 'spawn-request'
                   AND home_site = $3 AND thread_id = $4 AND idempotency_key = $5",
            )
            .bind(self.site_id())
            .bind(requester.address.as_canonical())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(ikey)
            .fetch_optional(&mut *wtx)
            .await?
            {
                let stored: String = row.try_get("intent_hash")?;
                if stored != req_hash {
                    return Err(FedError::with_code(
                        409,
                        "idempotency_conflict",
                        "Idempotency-Key reused with different spawn request parameters",
                        None,
                    ));
                }
                let cached = parse_json(&row.try_get::<String, _>("response_json")?)?;
                wtx.commit().await?;
                return Ok(cached);
            }
        }

        if thread.home_site != self.site_id() {
            // Non-home site: forward spawn request to home via durable outbox (Finding 18).
            let op_id = new_uuid_v4();
            let mid_opt = self
                .get_actor_thread_role_tx(&mut *wtx, thread, requester)
                .await?
                .map(|(m, _)| m);
            let Some(mid_str) = mid_opt else {
                return Err(FedError::Forbidden(
                    "Active thread membership required to request spawn".into(),
                ));
            };
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: op_id,
                origin_site: self.site_id().to_owned(),
                destination_site: thread.home_site.clone(),
                thread: thread.clone(),
                actor: Some(requester.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "spawn_request".into(),
                issued_at: Utc::now(),
                body: json!({
                    "request_id": req_id,
                    "triggered_by_seq": triggered_by_seq,
                    "source_wake_id": source_wake_id,
                    "source_hop_depth": source_hop_depth,
                    "worker_address": chosen.address,
                    "target_site": chosen.site,
                    "harness": chosen.harness,
                    "model": model_id,
                    "reasoning_effort": effort,
                    "sandbox_mode": sandbox_mode,
                    "requested_name": requested_name,
                    "reason": req.reason.as_deref().unwrap_or(""),
                    "initial_prompt": req.initial_prompt.as_deref().unwrap_or(""),
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *wtx, "/threads/submit", op).await?;
            if let Some(ikey) = idempotency_key {
                let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
                sqlx::query(
                    "INSERT INTO idempotency_keys (
                        site_id, actor_key, route, home_site, thread_id, idempotency_key,
                        intent_hash, peer_operation_id, status_code, response_json, expires_at
                     ) VALUES ($1, $2, 'spawn-request', $3, $4, $5, $6, $7, 202, $8, $9)",
                )
                .bind(self.site_id())
                .bind(requester.address.as_canonical())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(ikey)
                .bind(&req_hash)
                .bind(op_id.hyphenated().to_string())
                .bind(to_json(&resp)?)
                .bind(exp)
                .execute(&mut *wtx)
                .await?;
            }
            wtx.commit().await?;
            self.require_peer_supports_v3(&thread.home_site).await?;
            match self.send_signed_peer_op("/threads/submit", &signed).await {
                Ok(receipt) if receipt.payload.status == "committed" => {
                    let _ = self.sync_remote_thread(thread).await;
                }
                Ok(receipt) if receipt.payload.status == "rejected" => {
                    return Err(FedError::conflict(format!(
                        "Home rejected spawn request: {}",
                        receipt.payload.result
                    )));
                }
                _ => {
                    self.notify_outbox();
                }
            }
            return Ok(resp);
        }

        let req_membership_id: Option<String> = sqlx::query_scalar(
            "SELECT membership_id FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND LOWER(member_address) = LOWER($4) AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(requester.address.as_canonical())
        .fetch_optional(&mut *wtx)
        .await?;

        sqlx::query(
            "INSERT INTO agent_spawn_requests (
                id, site_id, home_site, thread_id, triggered_by_seq, source_wake_id,
                source_hop_depth, requester_address, requester_membership_id, worker_address, target_site,
                harness, model, reasoning_effort, sandbox_mode, requested_name,
                reason, initial_prompt, status, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17, $18, 'pending', $19, $19)",
        )
        .bind(&req_id)
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(triggered_by_seq)
        .bind(source_wake_id.as_deref())
        .bind(source_hop_depth as i64)
        .bind(requester.address.as_canonical())
        .bind(req_membership_id.as_deref())
        .bind(&chosen.address)
        .bind(&chosen.site)
        .bind(&chosen.harness)
        .bind(model_id)
        .bind(effort.as_deref())
        .bind(sandbox_mode)
        .bind(requested_name.as_deref())
        .bind(req.reason.as_deref().unwrap_or(""))
        .bind(req.initial_prompt.as_deref().unwrap_or(""))
        .bind(&now)
        .execute(&mut *wtx)
        .await?;

        // Home creation emits a shared revision so joined sites stay synchronized (R13).
        if let Some(spawn_eff) = self.build_spawn_effect_tx(&mut *wtx, thread, &req_id).await? {
            self.append_home_revision_tx(&mut *wtx, thread, vec![spawn_eff], &[])
                .await?;
        }

        if let Some(ikey) = idempotency_key {
            let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
            sqlx::query(
                "INSERT INTO idempotency_keys (
                    site_id, actor_key, route, home_site, thread_id, idempotency_key,
                    intent_hash, status_code, response_json, expires_at
                 ) VALUES ($1, $2, 'spawn-request', $3, $4, $5, $6, 202, $7, $8)",
            )
            .bind(self.site_id())
            .bind(requester.address.as_canonical())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(ikey)
            .bind(&req_hash)
            .bind(to_json(&resp)?)
            .bind(exp)
            .execute(&mut *wtx)
            .await?;
        }
        wtx.commit().await?;
        self.notify_outbox();
        Ok(resp)
    }

    pub async fn list_spawn_requests_for_actor(
        &self,
        requester: Option<&Address>,
        thread: Option<&ThreadRef>,
    ) -> FedResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT id, home_site, thread_id, triggered_by_seq, requester_address,
                    worker_address, target_site, harness, model, reasoning_effort,
                    sandbox_mode, requested_name, reason, initial_prompt, status,
                    spawned_agent_address, initial_post_seq, decided_by, decided_at,
                    decision_note, created_at, updated_at
             FROM agent_spawn_requests
             WHERE site_id = $1
               AND ($2 IS NULL OR requester_address = $2)
               AND ($3 IS NULL OR (home_site = $3 AND thread_id = $4))
             ORDER BY created_at DESC",
        )
        .bind(self.site_id())
        .bind(requester.map(|a| a.as_canonical()))
        .bind(thread.map(|t| t.home_site.clone()))
        .bind(thread.map(|t| t.thread_id.clone()))
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>(0),
                    "homeSite": r.get::<String, _>(1),
                    "threadId": r.get::<String, _>(2),
                    "triggeredBySeq": r.get::<Option<i64>, _>(3),
                    "requesterAddress": r.get::<String, _>(4),
                    "workerAddress": r.get::<String, _>(5),
                    "targetSite": r.get::<String, _>(6),
                    "harness": r.get::<String, _>(7),
                    "model": r.get::<String, _>(8),
                    "reasoningEffort": r.get::<Option<String>, _>(9),
                    "sandboxMode": r.get::<String, _>(10),
                    "requestedName": r.get::<Option<String>, _>(11),
                    "reason": r.get::<String, _>(12),
                    "initialPrompt": r.get::<String, _>(13),
                    "status": r.get::<String, _>(14),
                    "spawnedAgentAddress": r.get::<Option<String>, _>(15),
                    "initialPostSeq": r.get::<Option<i64>, _>(16),
                    "decidedBy": r.get::<Option<String>, _>(17),
                    "decidedAt": r.get::<Option<String>, _>(18),
                    "decisionNote": r.get::<Option<String>, _>(19),
                    "createdAt": r.get::<String, _>(20),
                    "updatedAt": r.get::<String, _>(21),
                })
            })
            .collect())
    }

    pub async fn get_spawn_request_by_id(&self, id: &str) -> FedResult<Value> {
        self.get_spawn_request_by_id_scoped(None, id).await
    }

    /// ThreadRef-scoped spawn request lookup (R15). When `thread` is None, fails closed with 409
    /// if the bare request ID collides across multiple homes.
    pub async fn get_spawn_request_by_id_scoped(
        &self,
        thread: Option<&ThreadRef>,
        id: &str,
    ) -> FedResult<Value> {
        let r = if let Some(tref) = thread {
            sqlx::query(
                "SELECT id, home_site, thread_id, triggered_by_seq, requester_address,
                        worker_address, target_site, harness, model, reasoning_effort,
                        sandbox_mode, requested_name, reason, initial_prompt, status,
                        spawned_agent_address, initial_post_seq, decided_by, decided_at,
                        decision_note, created_at, updated_at
                 FROM agent_spawn_requests
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(id)
            .fetch_optional(self.db.pool())
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Spawn request '{id}' not found")))?
        } else {
            let mut rows = sqlx::query(
                "SELECT id, home_site, thread_id, triggered_by_seq, requester_address,
                        worker_address, target_site, harness, model, reasoning_effort,
                        sandbox_mode, requested_name, reason, initial_prompt, status,
                        spawned_agent_address, initial_post_seq, decided_by, decided_at,
                        decision_note, created_at, updated_at
                 FROM agent_spawn_requests WHERE site_id = $1 AND id = $2
                 LIMIT 2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_all(self.db.pool())
            .await?;
            if rows.len() > 1 {
                return Err(FedError::with_code(
                    409,
                    "ambiguous_spawn_request_id",
                    format!("Spawn request '{id}' matches multiple threads; specify homeSite and threadId"),
                    None,
                ));
            }
            rows.pop()
                .ok_or_else(|| FedError::NotFound(format!("Spawn request '{id}' not found")))?
        };
        Ok(json!({
            "id": r.get::<String, _>(0),
            "homeSite": r.get::<String, _>(1),
            "threadId": r.get::<String, _>(2),
            "triggeredBySeq": r.get::<Option<i64>, _>(3),
            "requesterAddress": r.get::<String, _>(4),
            "workerAddress": r.get::<String, _>(5),
            "targetSite": r.get::<String, _>(6),
            "harness": r.get::<String, _>(7),
            "model": r.get::<String, _>(8),
            "reasoningEffort": r.get::<Option<String>, _>(9),
            "sandboxMode": r.get::<String, _>(10),
            "requestedName": r.get::<Option<String>, _>(11),
            "reason": r.get::<String, _>(12),
            "initialPrompt": r.get::<String, _>(13),
            "status": r.get::<String, _>(14),
            "spawnedAgentAddress": r.get::<Option<String>, _>(15),
            "initialPostSeq": r.get::<Option<i64>, _>(16),
            "decidedBy": r.get::<Option<String>, _>(17),
            "decidedAt": r.get::<Option<String>, _>(18),
            "decisionNote": r.get::<Option<String>, _>(19),
            "createdAt": r.get::<String, _>(20),
            "updatedAt": r.get::<String, _>(21),
        }))
    }

    /// Human approve/reject spawn request (`pending -> provisioning -> approved/failed`, never waking requester).
    pub async fn decide_spawn_request(
        &self,
        approver: &Actor,
        request_id: &str,
        req: DecideSpawnRequestReq,
    ) -> FedResult<Value> {
        self.decide_spawn_request_scoped(approver, None, request_id, req)
            .await
    }

    /// ThreadRef-scoped spawn decision with single durable home outcome, serialized provisioning,
    /// pinned requester membership, exact stored provision payload (`actor: None`), and unified
    /// post planning (R13, R14, R15, R20.1).
    pub async fn decide_spawn_request_scoped(
        &self,
        approver: &Actor,
        thread_scope: Option<&ThreadRef>,
        request_id: &str,
        req: DecideSpawnRequestReq,
    ) -> FedResult<Value> {
        if !approver.is_human {
            return Err(FedError::Forbidden(
                "Only human administrators may decide spawn requests".into(),
            ));
        }
        if !matches!(req.decision.as_str(), "approve" | "reject") {
            return Err(FedError::BadRequest("decision must be approve or reject".into()));
        }

        // Resolve target ThreadRef unambiguously before acquiring the per-request provisioning lock.
        let tref = if let Some(ts) = thread_scope {
            ts.clone()
        } else {
            let mut rows = sqlx::query(
                "SELECT home_site, thread_id FROM agent_spawn_requests
                 WHERE site_id = $1 AND id = $2 LIMIT 2",
            )
            .bind(self.site_id())
            .bind(request_id)
            .fetch_all(self.db.pool())
            .await?;
            if rows.len() > 1 {
                return Err(FedError::with_code(
                    409,
                    "ambiguous_spawn_request_id",
                    format!("Spawn request '{request_id}' matches multiple threads; specify homeSite and threadId"),
                    None,
                ));
            }
            let Some(row) = rows.pop() else {
                return Err(FedError::NotFound(format!("Spawn request '{request_id}' not found")));
            };
            ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            }
        };

        // Serialize concurrent decisions/retries for the same request outside the DB write lock (R13).
        let spawn_lock = self.workspace_lock(&format!("spawn:{tref}:{request_id}"));
        let _spawn_guard = spawn_lock.lock().await;

        let mut tx = self.db.begin_write().await?;
        let r = sqlx::query(
            "SELECT home_site, thread_id, triggered_by_seq, source_wake_id, source_hop_depth,
                    requester_address, requester_membership_id, worker_address, target_site, harness, model,
                    reasoning_effort, sandbox_mode, requested_name, initial_prompt, status,
                    provision_operation_id, provision_payload_json
             FROM agent_spawn_requests
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(request_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Spawn request '{request_id}' not found")))?;

        // Enforce human thread admin authority on decision (Finding 18).
        let approver_role = self
            .get_actor_thread_role_tx(&mut *tx, &tref, approver)
            .await?;
        if !approver_role.as_ref().is_some_and(|(_, role)| role.can_admin()) {
            return Err(FedError::Forbidden(
                "Thread admin authority required to decide spawn requests".into(),
            ));
        }

        // Route ALL decisions (both approve AND reject) through the thread home (R13).
        if tref.home_site != self.site_id() {
            let Some((mid_str, _)) = approver_role else {
                return Err(FedError::Forbidden("Thread admin required".into()));
            };
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(approver.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "spawn_decision".into(),
                issued_at: Utc::now(),
                body: json!({
                    "request_id": request_id,
                    "decision": req.decision,
                    "decision_note": req.decision_note,
                    "worker_address": req.worker_address,
                    "model": req.model,
                    "reasoning_effort": req.reasoning_effort,
                    "sandbox_mode": req.sandbox_mode,
                    "name": req.name,
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "committed" {
                let _ = self.sync_remote_thread(&tref).await;
            }
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }

        let status: String = r.try_get("status")?;
        if !matches!(status.as_str(), "pending" | "provisioning") {
            tx.commit().await?;
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }

        let now = now_iso();
        if req.decision == "reject" {
            let upd = sqlx::query(
                "UPDATE agent_spawn_requests
                 SET status = 'rejected', decided_by = $5, decided_at = $6,
                     decision_note = $7, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                   AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(request_id)
            .bind(approver.address.as_canonical())
            .bind(&now)
            .bind(req.decision_note.as_deref().unwrap_or("Rejected by reviewer"))
            .execute(&mut *tx)
            .await?;
            if upd.rows_affected() == 0 {
                return Err(FedError::conflict("Cannot reject a spawn request already provisioning or decided"));
            }
            if let Some(eff) = self.build_spawn_effect_tx(&mut *tx, &tref, request_id).await? {
                self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[])
                    .await?;
            }
            tx.commit().await?;
            self.notify_outbox();
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }

        // Strict CAS `pending -> provisioning` (no concurrent double-entry); existing `'provisioning'`
        // rows may ONLY reconcile the exact previously stored `provision_payload_json` (R13).
        let triggered_by_seq: Option<i64> = r.try_get("triggered_by_seq")?;
        let source_wake_id: Option<String> = r.try_get("source_wake_id")?;
        let source_hop_depth: i64 = r.try_get("source_hop_depth")?;
        let requester_str: String = r.try_get("requester_address")?;
        let requester_membership_id: Option<String> = r.try_get("requester_membership_id")?;
        let target_site: String = r.try_get("target_site")?;
        let worker_address: String = r.try_get("worker_address")?;
        if req.worker_address.as_ref().is_some_and(|worker| !worker.eq_ignore_ascii_case(&worker_address)) {
            return Err(FedError::BadRequest("The selected worker cannot change during approval".into()));
        }
        let harness: String = r.try_get("harness")?;
        let mut model: String = r.try_get("model")?;
        let mut effort: Option<String> = r.try_get("reasoning_effort")?;
        let mut sandbox_mode: String = r.try_get("sandbox_mode")?;
        let mut requested_name: Option<String> = r.try_get("requested_name")?;
        if status == "pending" {
            if let Some(ref selected_model) = req.model {
                if selected_model != &model {
                    effort = None;
                }
                model = selected_model.trim().to_owned();
            }
            if let Some(ref selected_effort) = req.reasoning_effort {
                effort = (!selected_effort.trim().is_empty()).then(|| selected_effort.trim().to_owned());
            }
            if let Some(ref selected_permission) = req.sandbox_mode {
                sandbox_mode = selected_permission.trim().to_owned();
            }
            if let Some(ref selected_name) = req.name {
                requested_name = if selected_name.trim().is_empty() { None } else { Some(validate_agent_name(selected_name)?) };
            }
        } else if req.model.as_ref().is_some_and(|value| value != &model)
            || req.reasoning_effort.as_deref().is_some_and(|value| Some(value) != effort.as_deref())
            || req.sandbox_mode.as_ref().is_some_and(|value| value != &sandbox_mode)
            || req.name.as_deref().is_some_and(|value| Some(value) != requested_name.as_deref())
        {
            return Err(FedError::conflict("Provisioning configuration is already fixed"));
        }
        let initial_prompt: String = r.try_get("initial_prompt")?;
        let existing_prov_op_id: Option<String> = r.try_get("provision_operation_id")?;
        let existing_prov_payload_json: Option<String> = r.try_get("provision_payload_json")?;

        let prov_op_id = existing_prov_op_id
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| new_uuid_v4().hyphenated().to_string());

        // Build/persist exact site-operation `/threads/provision` payload (`actor: None` per S §4.2,
        // fixed `issued_at`) so every retry hashes identically (R13).
        let prov_payload_json = if let Some(stored) = existing_prov_payload_json.filter(|s| !s.is_empty()) {
            stored
        } else if target_site != self.site_id() {
            let prov_uuid = Uuid::parse_str(&prov_op_id).unwrap_or_else(|_| new_uuid_v4());
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: prov_uuid,
                origin_site: self.site_id().to_owned(),
                destination_site: target_site.clone(),
                thread: tref.clone(),
                actor: None,
                membership_id: None,
                kind: "provision".into(),
                issued_at: Utc::now(),
                body: json!({
                    "request_id": request_id,
                    "requester": requester_str,
                    "approver": approver.address.as_canonical(),
                    "worker_address": format!("{harness}@{target_site}"),
                    "harness": harness,
                    "model": model,
                    "reasoning_effort": effort,
                    "sandbox_mode": sandbox_mode,
                    "requested_name": requested_name,
                }),
            };
            to_json(&op)?
        } else {
            String::new()
        };

        if status == "pending" {
            let upd = sqlx::query(
                "UPDATE agent_spawn_requests
                 SET status = 'provisioning', provision_operation_id = $5,
                     provision_payload_json = NULLIF($6, ''),
                     decided_by = COALESCE(decided_by, $7), decided_at = COALESCE(decided_at, $8), updated_at = $8,
                     model = $9, reasoning_effort = $10, sandbox_mode = $11, requested_name = $12, decision_note = $13
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                   AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(request_id)
            .bind(&prov_op_id)
            .bind(&prov_payload_json)
            .bind(approver.address.as_canonical())
            .bind(&now)
            .bind(&model)
            .bind(&effort)
            .bind(&sandbox_mode)
            .bind(&requested_name)
            .bind(req.decision_note.as_deref())
            .execute(&mut *tx)
            .await?;
            if upd.rows_affected() == 0 {
                return Err(FedError::conflict("Spawn request state changed concurrently"));
            }
            if let Some(eff) = self.build_spawn_effect_tx(&mut *tx, &tref, request_id).await? {
                self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[])
                    .await?;
            }
        }

        // Helper closure-like block: revalidate thread open and pinned requester membership.
        let thread_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(&mut *tx)
        .await?;
        let req_active: Option<i64> = if let Some(ref rmid) = requester_membership_id {
            sqlx::query_scalar(
                "SELECT 1 FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND membership_id = $4 AND LOWER(member_address) = LOWER($5) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(rmid)
            .bind(&requester_str)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT 1 FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&requester_str)
            .fetch_optional(&mut *tx)
            .await?
        };
        if thread_status.as_deref() != Some("open") || req_active.is_none() {
            let reason = if thread_status.as_deref() != Some("open") {
                "Thread is no longer open"
            } else {
                "Requesting membership is no longer active in this thread"
            };
            sqlx::query(
                "UPDATE agent_spawn_requests SET status = 'cancelled', decision_note = $5, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                   AND status = 'provisioning'",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(request_id)
            .bind(reason)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            // Release any unused local inactive reservation.
            sqlx::query(
                "DELETE FROM agents WHERE site_id = $1 AND provision_request_id = $2 AND archived = 1 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(request_id)
            .execute(&mut *tx)
            .await?;
            if let Some(eff) = self.build_spawn_effect_tx(&mut *tx, &tref, request_id).await? {
                self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[])
                    .await?;
            }
            tx.commit().await?;
            self.notify_outbox();
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }
        tx.commit().await?;

        // Revalidate local worker catalog against requester policy (strict online/loaded/models/effort, R14).
        if target_site == self.site_id() {
            let req_addr_parsed = Address::from_str(&requester_str).ok();
            let catalog = self
                .build_local_worker_catalog_for_requester(req_addr_parsed.as_ref(), Some(self.site_id()))
                .await?;
            let validation_err = validate_worker_selection_against_catalog(
                &catalog,
                &harness,
                &model,
                effort.as_deref(),
                &sandbox_mode,
            );
            if let Some(reason) = validation_err {
                let mut ftx = self.db.begin_write().await?;
                sqlx::query(
                    "UPDATE agent_spawn_requests SET status = 'failed', decision_note = $5, updated_at = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                       AND status = 'provisioning'",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(request_id)
                .bind(&reason)
                .bind(now_iso())
                .execute(&mut *ftx)
                .await?;
                if let Some(eff) = self.build_spawn_effect_tx(&mut *ftx, &tref, request_id).await? {
                    self.append_home_revision_tx(&mut *ftx, &tref, vec![eff], &[])
                        .await?;
                }
                ftx.commit().await?;
                self.notify_outbox();
                return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
            }
        }

        // Provision locally (single inactive reservation keyed by `provision_request_id`) or via remote
        // `/threads/provision` using the exact persisted `provision_payload_json` (R13).
        let spawned_addr = if target_site == self.site_id() {
            let mut ptx = self.db.begin_write().await?;
            if let Some(existing_addr) = sqlx::query_scalar::<_, String>(
                "SELECT address FROM agents WHERE site_id = $1 AND provision_request_id = $2",
            )
            .bind(self.site_id())
            .bind(request_id)
            .fetch_optional(&mut *ptx)
            .await?
            {
                ptx.commit().await?;
                Address::from_str(&existing_addr)?
            } else {
                let agent_id = new_uuid_v4();
                let raw_name = requested_name
                    .clone()
                    .unwrap_or_else(|| format!("{harness}-{}", &agent_id.simple().to_string()[..6]));
                if let Err(e) = self.ensure_local_name_unique_tx(&mut ptx, &raw_name, None).await {
                    sqlx::query(
                        "UPDATE agent_spawn_requests SET status = 'failed', decision_note = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                           AND status = 'provisioning'",
                    )
                    .bind(self.site_id())
                    .bind(&tref.home_site)
                    .bind(&tref.thread_id)
                    .bind(request_id)
                    .bind(e.to_string())
                    .bind(now_iso())
                    .execute(&mut *ptx)
                    .await?;
                    if let Some(eff) = self.build_spawn_effect_tx(&mut *ptx, &tref, request_id).await? {
                        self.append_home_revision_tx(&mut *ptx, &tref, vec![eff], &[])
                            .await?;
                    }
                    ptx.commit().await?;
                    self.notify_outbox();
                    return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
                }
                let addr = Address::with_id(&raw_name, &agent_id, self.site_id())
                    .map_err(|e| FedError::BadRequest(e.to_string()))?;
                let worker_addr = format!("{harness}@{}", self.site_id());
                let binding = to_json(&HarnessBinding {
                    session_id: String::new(),
                    harness: harness.clone(),
                    worker_id: String::new(),
                    permission: sandbox_mode.clone(),
                })?;
                // Reserve INACTIVE (`archived = 1`) until home enrollment commits in `etx` (R13, S §5.2).
                sqlx::query(
                    "INSERT INTO agents (
                        address, site_id, agent_id, name, display_name, home_site, thread_id,
                        worker_address, harness, model, reasoning_effort, sandbox_mode,
                        permission_policy_version, permission_updated_at, creator_address,
                        harness_binding_json, archived, retired, provision_request_id, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $4, $5, $6, $7, $8, $9, $10, $11, 1, $12, $13, $14, 1, 0, $15, $16, $16)",
                )
                .bind(addr.as_canonical())
                .bind(self.site_id())
                .bind(agent_id.hyphenated().to_string())
                .bind(&raw_name)
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(&worker_addr)
                .bind(&harness)
                .bind(&model)
                .bind(effort.as_deref().unwrap_or(""))
                .bind(&sandbox_mode)
                .bind(dt_to_ms(Utc::now()))
                .bind(&requester_str)
                .bind(&binding)
                .bind(request_id)
                .bind(now_iso())
                .execute(&mut *ptx)
                .await?;
                ptx.commit().await?;
                addr
            }
        } else {
            self.require_peer_supports_v3(&target_site).await?;
            let op: ThreadOpPayload = serde_json::from_str(&prov_payload_json)
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Corrupt provision_payload_json: {e}")))?;
            let signed = self.identity.sign_thread_op(op)?;
            match self.send_signed_peer_op("/threads/provision", &signed).await {
                Ok(receipt) if receipt.payload.status == "committed" => {
                    let s = receipt
                        .payload
                        .result
                        .get("agent_address")
                        .and_then(Value::as_str)
                        .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Missing agent_address")))?;
                    Address::from_str(s)?
                }
                Ok(receipt) if receipt.payload.status == "pending" => {
                    // Keep status='provisioning' so retry reconciles the same request_id/operation_id (Finding 18).
                    return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
                }
                Ok(receipt) => {
                    let reason = receipt
                        .payload
                        .result
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("Remote provisioning rejected");
                    let mut ftx = self.db.begin_write().await?;
                    sqlx::query(
                        "UPDATE agent_spawn_requests SET status = 'failed', decision_note = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                           AND status = 'provisioning'",
                    )
                    .bind(self.site_id())
                    .bind(&tref.home_site)
                    .bind(&tref.thread_id)
                    .bind(request_id)
                    .bind(reason)
                    .bind(now_iso())
                    .execute(&mut *ftx)
                    .await?;
                    if let Some(eff) = self.build_spawn_effect_tx(&mut *ftx, &tref, request_id).await? {
                        self.append_home_revision_tx(&mut *ftx, &tref, vec![eff], &[])
                            .await?;
                    }
                    ftx.commit().await?;
                    self.notify_outbox();
                    return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
                }
                Err(_) => {
                    // Transport failure: keep status='provisioning' for reconciliation (Finding 18).
                    return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
                }
            }
        };

        // Revalidate authority + CAS `status = 'provisioning'` and commit membership + decision +
        // optional initial post (via shared planner!) in ONE single home revision (R13, R14, R20.1).
        let mut etx = self.db.begin_write().await?;
        let cur_req_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM agent_spawn_requests
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(request_id)
        .fetch_optional(&mut *etx)
        .await?;
        if cur_req_status.as_deref() != Some("provisioning") {
            etx.commit().await?;
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }
        let cur_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(&mut *etx)
        .await?;
        let req_still_active: Option<i64> = if let Some(ref rmid) = requester_membership_id {
            sqlx::query_scalar(
                "SELECT 1 FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND membership_id = $4 AND LOWER(member_address) = LOWER($5) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(rmid)
            .bind(&requester_str)
            .fetch_optional(&mut *etx)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT 1 FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&requester_str)
            .fetch_optional(&mut *etx)
            .await?
        };
        let approver_still_admin = self
            .get_actor_thread_role_tx(&mut *etx, &tref, approver)
            .await?
            .is_some_and(|(_, role)| role.can_admin());
        if cur_status.as_deref() != Some("open") || req_still_active.is_none() || !approver_still_admin {
            let reason = if cur_status.as_deref() != Some("open") {
                "Thread closed during provisioning"
            } else if req_still_active.is_none() {
                "Requester removed during provisioning"
            } else {
                "Approver lost admin authority during provisioning"
            };
            sqlx::query(
                "UPDATE agent_spawn_requests SET status = 'cancelled', decision_note = $5, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
                   AND status = 'provisioning'",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(request_id)
            .bind(reason)
            .bind(now_iso())
            .execute(&mut *etx)
            .await?;
            // Release unused local inactive reservation on cancellation (R13).
            sqlx::query(
                "DELETE FROM agents WHERE site_id = $1 AND provision_request_id = $2 AND archived = 1 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(request_id)
            .execute(&mut *etx)
            .await?;
            if let Some(eff) = self.build_spawn_effect_tx(&mut *etx, &tref, request_id).await? {
                self.append_home_revision_tx(&mut *etx, &tref, vec![eff], &[])
                    .await?;
            }
            etx.commit().await?;
            self.notify_outbox();
            return self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await;
        }

        // Activate local reserved agent inside the enrollment commit tx.
        if target_site == self.site_id() {
            sqlx::query(
                "UPDATE agents SET archived = 0, updated_at = $3
                 WHERE site_id = $1 AND provision_request_id = $2 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(request_id)
            .bind(now_iso())
            .execute(&mut *etx)
            .await?;
        }

        let mid = new_uuid_v4().to_string();
        let spawned_id = spawned_addr.discriminator_id().unwrap_or("");
        let now2 = now_iso();
        let next_rev: i64 = sqlx::query_scalar(
            "SELECT current_revision + 1 FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut *etx)
        .await?;

        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'agent', 'talk', 'mention', 1, $8, $9, $9)",
        )
        .bind(&mid)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(spawned_addr.as_canonical())
        .bind(&spawned_addr.site)
        .bind(spawned_id)
        .bind(next_rev)
        .bind(&now2)
        .execute(&mut *etx)
        .await?;

        let mut effects = vec![RevisionEffect {
            collection: "memberships".into(),
            key: mid.clone(),
            value: json!({
                "membership_id": mid,
                "member_address": spawned_addr.as_canonical(),
                "member_site": spawned_addr.site,
                "member_account_id": spawned_id,
                "member_kind": "agent",
                "role": "talk",
                "trigger_policy": "mention",
                "active": true,
                "admitted_revision": next_rev,
                "revoked_revision": null,
                "created_at": now2,
                "updated_at": now2,
            }),
        }];

        // Reuse the ordinary post planner inside the single enrollment revision (R14, R20.1).
        let mut initial_post_seq: Option<i64> = None;
        let mut planned_wakes: Vec<(Uuid, String, Address)> = Vec::new();
        let mut requester_addr_for_wakes = approver.address.clone();
        let post_hop_depth = (source_hop_depth + 1) as u32;
        if !initial_prompt.trim().is_empty() {
            let requester_addr = Address::from_str(&requester_str)
                .unwrap_or_else(|_| approver.address.clone());
            requester_addr_for_wakes = requester_addr.clone();
            let post_text = format!("@{} {}", spawned_addr.as_canonical(), initial_prompt.trim());
            let (pseq, post_effects, sched_wakes) = self
                .plan_and_insert_home_post_tx(
                    &mut *etx,
                    &tref,
                    &requester_addr,
                    triggered_by_seq,
                    &post_text,
                    &[],
                    source_wake_id.as_deref(),
                    post_hop_depth,
                    false,
                    None,
                    vec![],
                    false,
                    &[],
                )
                .await?;
            initial_post_seq = Some(pseq);
            effects.extend(post_effects);
            planned_wakes = sched_wakes;
        }

        let upd = sqlx::query(
            "UPDATE agent_spawn_requests
             SET status = 'approved', spawned_agent_address = $5, spawned_membership_id = $6,
                 initial_post_seq = $7, decision_note = COALESCE($8, decision_note), updated_at = $9
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4
               AND status = 'provisioning'",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(request_id)
        .bind(spawned_addr.as_canonical())
        .bind(&mid)
        .bind(initial_post_seq)
        .bind(req.decision_note.as_deref())
        .bind(&now2)
        .execute(&mut *etx)
        .await?;
        if upd.rows_affected() == 0 {
            return Err(FedError::conflict("Spawn request state changed during enrollment"));
        }

        if let Some(spawn_eff) = self.build_spawn_effect_tx(&mut *etx, &tref, request_id).await? {
            effects.push(spawn_eff);
        }

        let extra_sites = [spawned_addr.site.clone()];
        let change = self
            .append_home_revision_tx(&mut *etx, &tref, effects, &extra_sites)
            .await?;

        let wakes_to_admit = if let Some(pseq) = initial_post_seq {
            self.finalize_scheduled_wakes_tx(
                &mut *etx,
                &tref,
                &requester_addr_for_wakes,
                pseq,
                change.revision,
                post_hop_depth,
                planned_wakes,
            )
            .await?
        } else {
            Vec::new()
        };

        etx.commit().await?;

        if !wakes_to_admit.is_empty() {
            let _ = self.admit_waiting_wakes_for_thread(&tref).await;
            self.notify_wake_admission();
        }
        self.notify_outbox();
        self.get_spawn_request_by_id_scoped(Some(&tref), request_id).await
    }

    // -----------------------------------------------------------------------
    // Bootstrap & Personal Views
    // -----------------------------------------------------------------------

    pub async fn get_studio_bootstrap(&self, actor: &Actor) -> FedResult<Value> {
        // Sample SSE cursor BEFORE reading DB state so concurrent events are replayed without gaps (Finding 13).
        let boot_id = self.boot_id().to_string();
        let current_seq = self.current_studio_event_seq();

        let threads = self.list_studio_threads(actor).await?;
        let visible_thread_keys: std::collections::HashSet<(String, String)> = threads
            .iter()
            .filter_map(|t| {
                Some((
                    t.get("homeSite")?.as_str()?.to_owned(),
                    t.get("threadId")?.as_str()?.to_owned(),
                ))
            })
            .collect();
        let holds = self.list_execution_holds(actor, Some("pending")).await?;
        let gate_policy = self.get_gate_policy().await?;
        let invitations = self.list_invitations_for_actor(actor).await?;
        let is_admin = self.is_site_admin_async(actor).await.unwrap_or(false);
        let spawn_requests: Vec<_> = self
            .list_spawn_requests_for_actor(None, None)
            .await?
            .into_iter()
            .filter(|s| {
                if is_admin {
                    return true;
                }
                let hs = s.get("homeSite").and_then(Value::as_str).unwrap_or("");
                let tid = s.get("threadId").and_then(Value::as_str).unwrap_or("");
                visible_thread_keys.contains(&(hs.to_owned(), tid.to_owned()))
            })
            .collect();
        let projects = self.list_projects(actor).await?;
        let mut wiki_by_project: BTreeMap<String, Vec<Value>> = BTreeMap::new();
        for mut page in self.list_project_wiki(actor, None).await? {
            if let Some(pid) = page["projectId"].as_str().map(str::to_owned) {
                page["group"] = page.as_object_mut().unwrap().remove("groupName").unwrap_or_default();
                wiki_by_project.entry(pid).or_default().push(page);
            }
        }
        let workers = self.studio_worker_catalog(actor).await?;

        let local = self.local_site_entry();
        let mut sites = vec![json!({
            "id": local.site_id, "label": local.site_id, "endpoint": local.endpoint,
            "description": local.description, "trustDomain": local.trust_domain,
            "transport": if self.config.spiffe_svid.is_some() { Some("SPIFFE mTLS") } else { None },
            "status": "online", "isLocal": true,
        })];
        let site_rows = sqlx::query(
            "SELECT d.remote_site_id, d.endpoint, d.description, d.blocked, COALESCE(p.trust_domain, d.trust_domain),
                    p.remote_site_id IS NOT NULL AS paired
             FROM directory_sites d LEFT JOIN site_pins p
               ON p.site_id = d.site_id AND p.remote_site_id = d.remote_site_id
             WHERE d.site_id = $1 AND d.remote_site_id != $1 ORDER BY d.remote_site_id ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        for r in site_rows {
            let sid: String = r.get(0);
            let blocked = r.get::<i64, _>(3) != 0;
            let paired = r.get::<bool, _>(5);
            let status = if blocked { "offline".to_owned() }
                else if paired { self.resolve_peer_site_status(&sid, false).await } else { "unknown".to_owned() };
            sites.push(json!({
                "id": sid, "label": sid, "endpoint": r.get::<String, _>(1),
                "description": r.get::<String, _>(2), "status": status,
                "trustDomain": r.get::<Option<String>, _>(4), "isLocal": false,
            }));
        }

        let user_rows = sqlx::query(
            "SELECT address, name, display_name, is_admin FROM users
             WHERE site_id = $1 AND archived = 0 AND retired = 0 ORDER BY lower(name) ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        let mut identities: Vec<Value> = user_rows
            .into_iter()
            .map(|r| {
                json!({
                    "address": r.get::<String, _>(0),
                    "name": r.get::<String, _>(1),
                    "displayName": r.get::<String, _>(2),
                    "kind": "human",
                    "status": if self.is_human_online(r.get(0)) { "online" } else { "offline" },
                    "site": self.site_id(),
                    "isAdmin": r.get::<i64, _>(3) != 0,
                })
            })
            .collect();
        identities.extend(self.studio_agent_identities(actor, None).await?);

        let prefs = sqlx::query(
            "SELECT theme, locale, editor_word_wrap, compare_side_by_side FROM user_preferences
             WHERE site_id = $1 AND user_address = $2",
        )
        .bind(self.site_id())
        .bind(actor.address.as_canonical())
        .fetch_optional(self.db.pool())
        .await?
        .map(|r| {
            json!({
                "theme": r.get::<String, _>(0),
                "locale": r.get::<String, _>(1),
                "editorWordWrap": r.get::<i64, _>(2) != 0,
                "compareSideBySide": r.get::<i64, _>(3) != 0,
            })
        })
        .unwrap_or_else(|| json!({ "theme": "light", "locale": "zh-CN", "editorWordWrap": false, "compareSideBySide": true }));

        let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
        let pin_rows = sqlx::query(
            "SELECT COALESCE(t.local_id, p.thread_id)
             FROM user_pins p
             LEFT JOIN threads t
               ON t.site_id = p.site_id AND t.home_site = p.home_site AND t.thread_id = p.thread_id
             WHERE p.site_id = $1 AND LOWER(p.viewer_address) = $2",
        )
        .bind(self.site_id())
        .bind(&viewer_lc)
        .fetch_all(self.db.pool())
        .await
        .unwrap_or_default();
        let user_pinned_threads: Vec<String> = pin_rows.into_iter().map(|r| r.get::<String, _>(0)).collect();
        let draft_rows = sqlx::query(
            "SELECT id, title, prompt, project_id, summary_agent, updated_at, spawn_agent_json, base_ref, empty_workspace
             FROM user_thread_drafts
             WHERE site_id = $1 AND LOWER(viewer_address) = $2
             ORDER BY updated_at DESC",
        )
        .bind(self.site_id())
        .bind(&viewer_lc)
        .fetch_all(self.db.pool())
        .await?;
        let user_thread_drafts: Vec<Value> = draft_rows
            .into_iter()
            .map(|r| {
                Ok(json!({
                    "id": r.get::<String, _>(0),
                    "title": r.get::<String, _>(1),
                    "prompt": r.get::<String, _>(2),
                    "projectId": r.get::<Option<String>, _>(3),
                    "summaryAgent": r.get::<Option<String>, _>(4),
                    "updatedAt": r.get::<String, _>(5),
                    "baseRef": r.get::<Option<String>, _>(7),
                    "emptyWorkspace": r.get::<bool, _>(8),
                    "spawnAgent": r.get::<Option<&str>, _>(6).map(parse_json).transpose()?,
                }))
            })
            .collect::<FedResult<_>>()?;

        let (accounts, teams, cronjobs, secrets, shares, history) = tokio::try_join!(
            self.list_worker_account_slots(actor),
            self.list_studio_teams(actor),
            self.list_cronjobs(actor),
            self.list_user_secrets(actor),
            self.list_resource_shares(actor),
            self.list_approval_history(actor),
        )?;
        Ok(json!({
            "workerAccounts": accounts,
            "teams": teams,
            "cronjobs": cronjobs,
            "secrets": secrets,
            "resourceShares": shares,
            "approvalHistory": history,
            "bootId": boot_id,
            "currentSeq": current_seq,
            "eventSeq": current_seq,
            "siteId": self.site_id(),
            "viewer": actor.address.as_canonical(),
            "isSiteAdmin": is_admin,
            "peeringEnabled": self.config.spiffe_svid.is_some(),
            "previewsConfigured": self.previews.is_some(),
            "me": {
                "address": actor.address.as_canonical(),
                "name": actor.address.short_name(),
                "isAdmin": is_admin,
            },
            "preferences": prefs,
            "userPinnedThreads": user_pinned_threads,
            "userThreadDrafts": user_thread_drafts,
            "sites": sites,
            "identities": identities,
            "projects": projects,
            "wikiByProject": wiki_by_project,
            "threads": threads,
            "invitations": invitations,
            "executionHolds": holds,
            "executionGatePolicy": gate_policy,
            "completionModel": self.completion_model().await?,
            "spawnRequests": spawn_requests,
            "workers": workers,
            "workerResources": workers,
        }))
    }

    pub async fn list_projects(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        let is_admin = self.is_site_admin_async(actor).await.unwrap_or(false);
        let me = actor.address.as_canonical();
        let rows = if is_admin && actor.is_human {
            sqlx::query(
                "SELECT id, name, description, icon, color, status, creator, created_at
                 FROM projects WHERE site_id = $1 ORDER BY name ASC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT DISTINCT p.id, p.name, p.description, p.icon, p.color, p.status, p.creator, p.created_at
                 FROM projects p
                 LEFT JOIN project_members pm ON pm.project_id = p.id
                 WHERE p.site_id = $1
                   AND (lower(p.creator) = lower($2) OR lower(pm.address) = lower($2))
                 ORDER BY p.name ASC",
            )
            .bind(self.site_id())
            .bind(&me)
            .fetch_all(self.db.pool())
            .await?
        };
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let pid: String = r.get(0);
            let mrows = sqlx::query(
                "SELECT address, permission, added_at FROM project_members
                 WHERE project_id = $1 ORDER BY added_at ASC",
            )
            .bind(&pid)
            .fetch_all(self.db.pool())
            .await?;
            let members: Vec<Value> = mrows
                .into_iter()
                .map(|mr| {
                    json!({
                        "address": mr.get::<String, _>(0),
                        "permission": mr.get::<String, _>(1),
                        "addedAt": mr.get::<String, _>(2),
                    })
                })
                .collect();
            out.push(json!({
                "id": pid,
                "name": r.get::<String, _>(1),
                "description": r.get::<String, _>(2),
                "icon": r.get::<Option<String>, _>(3),
                "color": r.get::<Option<String>, _>(4),
                "status": r.get::<String, _>(5),
                "creator": r.get::<String, _>(6),
                "createdAt": r.get::<String, _>(7),
                "members": members,
            }));
        }
        Ok(out)
    }

    pub async fn create_project(&self, actor: &Actor, req: CreateProjectReq) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human actors may create projects".into(),
            ));
        }
        let id = format!("proj-{}", &new_uuid_v4().simple().to_string()[..10]);
        let now = now_iso();
        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO projects (id, site_id, name, description, icon, color, status, creator, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, 'active', $7, $8)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(req.name.trim())
        .bind(&req.description)
        .bind(req.icon.as_deref())
        .bind(req.color.as_deref())
        .bind(actor.address.as_canonical())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO project_members (project_id, address, permission, added_at)
             VALUES ($1, $2, 'admin', $3)",
        )
        .bind(&id)
        .bind(actor.address.as_canonical())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        for member in req.initial_members {
            Self::write_project_member_tx(&mut tx, &id, &actor.address.as_canonical(), &member).await?;
        }
        tx.commit().await?;
        self.get_project(actor, &id).await
    }
}
