//! Chobits v3 Studio Domain, Threads, Memberships, Invitations, Mentions, Fuse,
//! Summaries, Worker Catalog, Agent Spawn Requests & Activity Views
//! (`docs/architecture.md`, `docs/server-spec.md` §3, §5, §8.1).

use crate::federation::FederationEngine;
use crate::federation::blobs::markdown_code_ranges;
use crate::federation::crypto::sha256_hex;
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, to_json};
use crate::federation::gate::HoldEventNotice;
use crate::federation::studio_replay::EventAudience;
use crate::federation::types::{
    Actor, Address, AttachmentManifest, FedError, FedResult, HarnessModelSpec,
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

const DERIVED_MEMBERSHIP_ID: &str = "project-grant";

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

#[derive(Clone, Debug)]
pub(crate) struct InvitationEventNotice {
    pub kind: &'static str,
    pub invitation_id: String,
    pub thread: ThreadRef,
    pub thread_title: String,
    pub inviter: String,
    pub invitee: String,
    pub role: String,
    pub status: String,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: Option<String>,
}

impl FederationEngine {
    pub(crate) fn publish_invitation_event(&self, notice: &InvitationEventNotice) {
        let mut payload = json!({
            "invitationId": notice.invitation_id,
            "homeSite": notice.thread.home_site,
            "threadId": notice.thread.thread_id,
            "threadTitle": notice.thread_title,
            "inviter": notice.inviter,
            "invitee": notice.invitee,
            "role": notice.role,
            "status": notice.status,
            "expiresAt": notice.expires_at,
            "createdAt": notice.created_at,
        });
        if let Some(ref ua) = notice.updated_at {
            payload["updatedAt"] = json!(ua);
        }
        self.publish_studio_event_with_audience(
            notice.kind,
            None,
            None,
            &payload,
            EventAudience::user(notice.invitee.clone()),
        );
    }
}

struct ViewerThreadAttention {
    unread_count: i64,
    post_count: usize,
    read_up_to_seq: i64,
    first_unread_seq: Option<i64>,
    mentions: Vec<Value>,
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
pub struct PostEditDto {
    pub edit_seq: i64,
    pub revision: i64,
    pub editor: String,
    pub body: String,
    pub mentions: Vec<String>,
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default)]
    pub skipped_targets: Vec<String>,
    pub created_at: String,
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
    #[serde(default)]
    pub edit_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_attachments: Option<Vec<AttachmentManifest>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<PostEditDto>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "unreadFor")]
    pub unread_for: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "unhandledMentionFor")]
    pub unhandled_mention_for: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateThreadReq {
    #[serde(default)]
    pub auto_title: bool,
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
    pub repositories: Vec<crate::federation::repositories::ThreadRepositoryInitReq>,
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

/// Attachment element on `SubmitPostReq`: structured `AttachmentManifest` is required;
/// retired string `Ref` inputs are deserialized only so they can be rejected with a clear `400 BadRequest`.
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EditPostReq {
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub attachments: Option<Vec<AttachmentInput>>,
    #[serde(default, alias = "attach_refs")]
    pub attach_refs: Vec<String>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default, alias = "skipped_targets")]
    pub skipped_targets: Vec<String>,
    #[serde(default, alias = "expected_edit_seq")]
    pub expected_edit_seq: Option<i64>,
}

impl EditPostReq {
    pub fn split_attachments(&self) -> Option<(Vec<String>, Vec<AttachmentManifest>)> {
        let has_refs = !self.attach_refs.is_empty();
        if self.attachments.is_none() && !has_refs {
            return None;
        }
        let mut refs = self.attach_refs.clone();
        let mut manifests = Vec::new();
        if let Some(ref list) = self.attachments {
            for item in list {
                match item {
                    AttachmentInput::Ref(r) => refs.push(r.clone()),
                    AttachmentInput::Manifest(m) => manifests.push(m.clone()),
                }
            }
        }
        Some((refs, manifests))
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

pub const MAX_ACTIVE_RESERVATIONS_PER_THREAD: i64 = 10;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReserveAgentReq {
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
    pub display_name: Option<String>,
    #[serde(default)]
    pub account_slot_id: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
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
    pub repositories: Vec<crate::federation::repositories::ThreadRepositoryInitReq>,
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

#[derive(Debug, Clone)]
pub(crate) struct ActiveReservationRow {
    pub id: String,
    pub agent_id: String,
    pub address: Address,
    pub name: String,
    pub display_name: String,
    pub worker_address: String,
    pub target_site: String,
    pub harness: String,
    pub model: String,
    pub reasoning_effort: Option<String>,
    pub sandbox_mode: String,
    pub account_slot_id: String,
    pub trigger_policy: String,
    pub reason: String,
    pub requester_address: String,
    pub requester_is_human: bool,
    pub status: String,
}

#[derive(Debug, Clone)]
enum MentionTarget {
    Member {
        membership_id: String,
        address: Address,
        kind: String,
        trigger_policy: String,
    },
    Reservation(ActiveReservationRow),
}

impl MentionTarget {
    fn address(&self) -> &Address {
        match self {
            MentionTarget::Member { address, .. } => address,
            MentionTarget::Reservation(r) => &r.address,
        }
    }
    fn dedup_key(&self) -> String {
        match self {
            MentionTarget::Member { membership_id, .. } => format!("m:{membership_id}"),
            MentionTarget::Reservation(r) => format!("r:{}", r.id),
        }
    }
}

/// Resolve a mention token against active thread memberships and unmaterialized reservations.
fn resolve_mention_target<'a>(
    token: &str,
    targets: &'a [MentionTarget],
) -> Option<&'a MentionTarget> {
    if let Ok(parsed) = Address::from_str(token) {
        if parsed.is_account() {
            return targets.iter().find(|t| same_account_id(t.address(), &parsed));
        }
        let matches: Vec<_> = targets
            .iter()
            .filter(|t| {
                t.address().site == parsed.site
                    && t.address().short_name().eq_ignore_ascii_case(parsed.short_name())
            })
            .collect();
        return if matches.len() == 1 { Some(matches[0]) } else { None };
    }
    let matches: Vec<_> = targets
        .iter()
        .filter(|t| t.address().short_name().eq_ignore_ascii_case(token))
        .collect();
    if matches.len() == 1 { Some(matches[0]) } else { None }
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

    /// Validate and resolve structured attachment manifests against private actor+thread staging
    /// or prior publication in the exact same ThreadRef (`server-spec.md` §7.2).
    /// Retired string `attach_refs` (e.g. `chobits-blob://`) are rejected with `400 BadRequest`.
    pub(crate) async fn validate_and_resolve_attachments_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Address,
        attach_refs: &[String],
        raw_manifests: &[AttachmentManifest],
    ) -> FedResult<Vec<AttachmentManifest>> {
        use crate::federation::blobs::sanitize_attachment_name;
        if !attach_refs.is_empty() {
            return Err(FedError::BadRequest(
                "String attachment references (attach_refs / chobits-blob://) are retired; pass structured attachment manifests in `attachments`".into(),
            ));
        }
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

            // 1. Check private staging for this actor + thread (enforcing 24h TTL per server-spec §7.5).
            let mut expired_stage_found = false;
            if let Some(sr) = sqlx::query(
                "SELECT name, media_type, size_bytes, format, file_count, base_commit,
                        COALESCE(staged_at, created_at) AS effective_staged_at
                 FROM blob_stages
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND lower(actor_address) = lower($4) AND sha256 = $5
                 ORDER BY COALESCE(staged_at, created_at) DESC, created_at DESC LIMIT 1",
            )
            .bind(site_id)
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(actor_canon)
            .bind(sha)
            .fetch_optional(&mut *tx)
            .await?
            {
                let staged_at: i64 = sr.try_get("effective_staged_at")?;
                let now_ms = crate::federation::db::dt_to_ms(chrono::Utc::now());
                if now_ms >= staged_at.saturating_add(crate::federation::blobs::BLOB_STAGE_TTL_MS) {
                    expired_stage_found = true;
                } else {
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
            }

            // 2. Check prior publication in this exact thread (original posts and append-only edits).
            if let Some(pr) = sqlx::query(
                "SELECT p.attachments_json,
                        (SELECT e.attachments_json FROM thread_post_edits e
                         WHERE e.site_id = r.site_id AND e.home_site = r.home_site
                           AND e.thread_id = r.thread_id AND e.post_seq = r.post_seq
                           AND instr(lower(e.attachments_json), $4) > 0
                         ORDER BY e.edit_seq DESC LIMIT 1) AS edit_attachments_json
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
                let edit_atts_json: Option<String> = pr.try_get("edit_attachments_json")?;
                let mut existing_atts: Vec<AttachmentManifest> = edit_atts_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<Vec<AttachmentManifest>>(raw).ok())
                    .unwrap_or_default();
                let post_atts: Vec<AttachmentManifest> =
                    serde_json::from_str(&pr.try_get::<String, _>("attachments_json")?)
                        .unwrap_or_default();
                existing_atts.extend(post_atts);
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

            if expired_stage_found {
                return Err(FedError::with_code(
                    409,
                    "stage_expired",
                    format!(
                        "Staged attachment '{sha}' expired after 24 hours; stage the copy again before sending"
                    ),
                    None,
                ));
            }
            Err(FedError::Forbidden(format!(
                "Attachment '{sha}' is not staged for this actor and thread or published in this thread"
            )))
        }

        let actor_canon = actor.as_canonical();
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
            (None, Some(dr)) => Ok(Some((DERIVED_MEMBERSHIP_ID.into(), dr))),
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
                "create-thread|{}|{}|{}|{}|{}|{}|{}|{}|{}",
                title,
                initial_body,
                req.project_id.as_deref().unwrap_or(""),
                req.summary_agent.as_deref().unwrap_or(""),
                to_json(&req.labels).unwrap_or_default(),
                to_json(&req.participants).unwrap_or_default(),
                to_json(&req.repositories).unwrap_or_default(),
                to_json(&req.attach_refs).unwrap_or_default(),
                to_json(&req.spawn_agent).unwrap_or_default(),
            )
            .as_bytes(),
        );

        let intent_hash = if req.auto_title {
            sha256_hex(format!("auto-title|{intent_hash}").as_bytes())
        } else {
            intent_hash
        };
        let intent_hash = if req.secret_lease_ids.is_empty() {
            intent_hash
        } else {
            sha256_hex(to_json(&(intent_hash, &req.secret_lease_ids))?.as_bytes())
        };

        // Validate optional spawnAgent before opening DB write lock so invalid selections
        // cannot leave an orphan thread (R14).
        let prepared_spawn = if let Some(ref spawn_req) = req.spawn_agent {
            Some(self.resolve_and_validate_direct_spawn(actor, spawn_req).await?)
        } else {
            None
        };

        // Validate per-thread repository registrations & caller secrets before opening DB write lock.
        let validated_repos = self
            .validate_thread_repo_inits(actor, &req.repositories)
            .await?;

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
                sync_state, summary_agent, created_at, updated_at, auto_title
             ) VALUES ($1, $2, $2, $1, $3, $4, $5, 'open', $6, $7, 0, 0, 'home', $8, $9, $9, $10)",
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
        .bind(req.auto_title)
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
        if !validated_repos.is_empty() {
            self.insert_thread_repos_and_history_tx(
                &mut *tx,
                &ws_id.hyphenated().to_string(),
                &actor_canon,
                &validated_repos,
            )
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

        // Reserve optional `spawnAgent` atomically BEFORE the opening post so mentions materialize it lazily (R14).
        if let Some(ref prepared) = prepared_spawn {
            self.insert_human_reservation_tx(&mut tx, &tref, actor, prepared, true)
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
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        if !initial_body.is_empty() || !validated_atts.is_empty() {
            let (seq, _, wakes, post_holds) = self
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
            hold_events.extend(post_holds);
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
            self.bind_secret_leases_tx(
                &mut tx,
                &actor_canon,
                &tref,
                first_seq.ok_or_else(|| FedError::BadRequest(
                    "A secret grant requires an opening post".into(),
                ))?,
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
        self.publish_hold_events(&hold_events).await;
        if validated_repos.iter().any(|r| r.auto_clone) {
            let _ = self.ensure_workspace_initialized(&tref).await;
        }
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
    /// WITHOUT advancing the thread revision, so callers can bundle it into a single atomic revision.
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
    ) -> FedResult<(i64, Vec<RevisionEffect>, Vec<(Uuid, String, Address)>, Vec<HoldEventNotice>)> {
        validate_skipped_targets(skipped_targets)?;
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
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

        // Load active memberships and unmaterialized reservations for mention resolution & auto trigger policy.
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
        let mut all_targets: Vec<MentionTarget> = Vec::with_capacity(mrows.len());
        for mr in mrows {
            if let Ok(addr) = Address::from_str(&mr.try_get::<String, _>("member_address")?) {
                all_targets.push(MentionTarget::Member {
                    membership_id: mr.try_get::<String, _>("membership_id")?,
                    address: addr,
                    kind: mr.try_get::<String, _>("member_kind")?,
                    trigger_policy: mr.try_get::<String, _>("trigger_policy")?,
                });
            }
        }
        let res_rows = sqlx::query(
            "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, account_slot_id,
                    trigger_policy, reason, requester_address, requester_is_human,
                    triggered_by_seq, source_wake_id, source_hop_depth, status
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for rr in res_rows {
            if let Ok(addr) = Address::from_str(&rr.try_get::<String, _>("address")?) {
                all_targets.push(MentionTarget::Reservation(ActiveReservationRow {
                    id: rr.try_get("id")?,
                    agent_id: rr.try_get("agent_id")?,
                    address: addr,
                    name: rr.try_get("name")?,
                    display_name: rr.try_get("display_name")?,
                    worker_address: rr.try_get("worker_address")?,
                    target_site: rr.try_get("target_site")?,
                    harness: rr.try_get("harness")?,
                    model: rr.try_get("model")?,
                    reasoning_effort: rr.try_get("reasoning_effort")?,
                    sandbox_mode: rr.try_get("sandbox_mode")?,
                    account_slot_id: rr.try_get("account_slot_id")?,
                    trigger_policy: rr.try_get("trigger_policy")?,
                    reason: rr.try_get("reason")?,
                    requester_address: rr.try_get("requester_address")?,
                    requester_is_human: rr.try_get::<i64, _>("requester_is_human")? != 0,
                    status: rr.try_get("status")?,
                }));
            }
        }

        let mut mentioned_addrs: Vec<String> = Vec::new();
        let mut wake_targets: BTreeMap<String, (String, Address)> = BTreeMap::new();
        let mut res_targets: BTreeMap<String, ActiveReservationRow> = BTreeMap::new();

        if !is_agreement {
            for tok in parse_mention_tokens(body) {
                if let Some(target) = resolve_mention_target(&tok, &all_targets) {
                    let canon = target.address().as_canonical();
                    if !mentioned_addrs.contains(&canon) {
                        mentioned_addrs.push(canon);
                    }
                    if same_account_id(target.address(), author)
                        || post_attention_suppressed(silent, skipped_targets, target.address())
                    {
                        continue;
                    }
                    match target {
                        MentionTarget::Member { membership_id, address, kind, .. } if kind == "agent" => {
                            wake_targets.insert(target.dedup_key(), (membership_id.clone(), address.clone()));
                        }
                        MentionTarget::Reservation(res) => {
                            res_targets.insert(res.id.clone(), res.clone());
                        }
                        _ => {}
                    }
                }
            }
            // Add agents and reservations with automatic trigger policy.
            for target in &all_targets {
                if same_account_id(target.address(), author)
                    || post_attention_suppressed(silent, skipped_targets, target.address())
                {
                    continue;
                }
                match target {
                    MentionTarget::Member { membership_id, address, kind, trigger_policy }
                        if kind == "agent" && trigger_policy == "auto" =>
                    {
                        wake_targets.insert(target.dedup_key(), (membership_id.clone(), address.clone()));
                    }
                    MentionTarget::Reservation(res) if res.trigger_policy == "auto" => {
                        res_targets.insert(res.id.clone(), res.clone());
                    }
                    _ => {}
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
        // Lazily materialize or hold unmaterialized reservations triggered by this post.
        let author_is_human_admin: bool = {
            let role_row = sqlx::query(
                "SELECT member_kind, role FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND LOWER(member_address) = LOWER($4) AND active = 1",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(author.as_canonical())
            .fetch_optional(&mut *tx)
            .await?;
            match role_row {
                Some(rr) => {
                    let k: String = rr.try_get("member_kind")?;
                    let r: String = rr.try_get("role")?;
                    k == "human" && matches!(r.as_str(), "admin" | "creator")
                }
                None => false,
            }
        };
        let author_is_site_admin: bool = {
            let a_row: Option<i64> = sqlx::query_scalar(
                "SELECT is_admin FROM users WHERE site_id = $1 AND LOWER(address) = LOWER($2) AND archived = 0 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(author.as_canonical())
            .fetch_optional(&mut *tx)
            .await?;
            a_row.unwrap_or(0) != 0
        };

        for res in res_targets.into_values() {
            if hop_depth >= self.config.max_agent_hop_depth {
                suppressed_by_hop_limit = true;
                continue;
            }
            let is_local_target = res.target_site.eq_ignore_ascii_case(self.site_id());
            let has_standing_share = if is_local_target && author.site.eq_ignore_ascii_case(self.site_id()) {
                let waddr = Address::from_str(&res.worker_address).ok();
                if let Some(wa) = waddr {
                    self.find_active_resource_share_tx(&mut *tx, &wa, author).await?.is_some()
                } else {
                    false
                }
            } else {
                false
            };
            let auto_materialize =
                res.requester_is_human || author_is_human_admin || author_is_site_admin || has_standing_share;

            if auto_materialize && is_local_target && res.status == "reserved" {
                let (mid, mat_addr, mut mat_effects) = self
                    .materialize_local_reservation_tx(&mut *tx, thread, &res, None)
                    .await?;
                effects.append(&mut mat_effects);
                wake_targets.insert(format!("m:{mid}"), (mid, mat_addr));
                continue;
            }

            let wid = new_uuid_v4();
            let wid_str = wid.hyphenated().to_string();
            let input_hash = crate::federation::worker_api::compute_wake_input_hash(
                &wid_str,
                "thread_wake",
                Some(seq),
                author,
                body,
                attachments,
                "{}",
            )?;

            if auto_materialize && !is_local_target {
                // Remote auto-materialize: mark provisioning and enqueue /threads/provision carrying pre-allocated agent_id.
                if res.status == "reserved" {
                    let prov_op_id = new_uuid_v4();
                    let prov_op = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: prov_op_id,
                        origin_site: self.site_id().to_owned(),
                        destination_site: res.target_site.clone(),
                        thread: thread.clone(),
                        actor: None,
                        membership_id: None,
                        kind: "provision".into(),
                        issued_at: Utc::now(),
                        body: json!({
                            "request_id": res.id,
                            "agent_id": res.agent_id,
                            "requester": res.requester_address,
                            "approver": author.as_canonical(),
                            "worker_address": res.worker_address,
                            "harness": res.harness,
                            "model": res.model,
                            "reasoning_effort": res.reasoning_effort,
                            "sandbox_mode": res.sandbox_mode,
                            "requested_name": res.name,
                        }),
                    };
                    let prov_json = to_json(&prov_op)?;
                    sqlx::query(
                        "UPDATE thread_agent_reservations
                         SET status = 'provisioning', provision_operation_id = $5,
                             provision_payload_json = $6, decided_by = $7, decided_at = $8, updated_at = $8
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&res.id)
                    .bind(prov_op_id.hyphenated().to_string())
                    .bind(&prov_json)
                    .bind(author.as_canonical())
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    let _ = self.enqueue_peer_op_tx(&mut *tx, "/threads/provision", prov_op).await?;
                    if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, &res.id).await? {
                        effects.push(eff);
                    }
                }
                sqlx::query(
                    "INSERT INTO thread_wakes (
                        wake_id, site_id, home_site, thread_id, target_membership_id,
                        target_address, reservation_id, executing_site, trigger_post_seq, min_revision,
                        wake_mode, requester_address, hop_depth, request_payload_json,
                        authorized_input_hash, permission_auth_json, status, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, '', $5, $6, $7, $8, 0, 'thread_wake', $9, $10, '{}', $11, '{}', 'waiting', $12, $12)",
                )
                .bind(&wid_str)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(res.address.as_canonical())
                .bind(&res.id)
                .bind(&res.target_site)
                .bind(seq)
                .bind(author.as_canonical())
                .bind(hop_depth as i64)
                .bind(&input_hash)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                let run_id = format!("run-{}", wid.simple());
                sqlx::query(
                    "INSERT INTO thread_runs (
                        id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                        kind, agent, executing_site, triggered_by_seq, hop_depth, status,
                        started_at, duration, summary
                     ) VALUES ($1, $2, $3, $4, $5, $6, '', 'thread_wake', $7, $8, $9, $10, 'waiting', $11, '0s', 'Provisioning remote agent')",
                )
                .bind(new_uuid_v4().to_string())
                .bind(&run_id)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wid_str)
                .bind(res.address.as_canonical())
                .bind(&res.target_site)
                .bind(seq)
                .bind(hop_depth as i64)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                effects.push(RevisionEffect {
                    collection: "runs".into(),
                    key: run_id.clone(),
                    value: json!({
                        "run_id": run_id,
                        "wake_id": wid_str,
                        "membership_id": "",
                        "kind": "thread_wake",
                        "agent": res.address.as_canonical(),
                        "executing_site": res.target_site,
                        "triggered_by_seq": seq,
                        "hop_depth": hop_depth,
                        "status": "waiting",
                        "publication_status": null,
                        "started_at": now,
                        "finished_at": null,
                        "duration": "0s",
                        "summary": "Provisioning remote agent",
                        "produced_post_seq": null,
                    }),
                });
                scheduled_wakes.push((wid, String::new(), res.address.clone()));
                continue;
            }

            // Hold via unified Execution Gate (`resource_kind = 'spawn'`). ZERO accounts or remote disclosures yet!
            if res.status == "reserved" {
                sqlx::query(
                    "UPDATE thread_agent_reservations SET status = 'pending_approval', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4 AND status = 'reserved'",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&res.id)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, &res.id).await? {
                    effects.push(eff);
                }
            }
            let wake_status = if res.status == "provisioning" { "waiting" } else { "held" };
            let run_summary = if res.status == "provisioning" {
                "Provisioning remote agent"
            } else {
                "Awaiting spawn approval"
            };
            sqlx::query(
                "INSERT INTO thread_wakes (
                    wake_id, site_id, home_site, thread_id, target_membership_id,
                    target_address, reservation_id, executing_site, trigger_post_seq, min_revision,
                    wake_mode, requester_address, hop_depth, request_payload_json,
                    authorized_input_hash, permission_auth_json, status, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, '', $5, $6, $7, $8, 0, 'thread_wake', $9, $10, '{}', $11, '{}', $12, $13, $13)",
            )
            .bind(&wid_str)
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(res.address.as_canonical())
            .bind(&res.id)
            .bind(&res.target_site)
            .bind(seq)
            .bind(author.as_canonical())
            .bind(hop_depth as i64)
            .bind(&input_hash)
            .bind(wake_status)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            let run_id = format!("run-{}", wid.simple());
            sqlx::query(
                "INSERT INTO thread_runs (
                    id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                    kind, agent, executing_site, triggered_by_seq, hop_depth, status,
                    started_at, duration, summary
                 ) VALUES ($1, $2, $3, $4, $5, $6, '', 'thread_wake', $7, $8, $9, $10, $11, $12, '0s', $13)",
            )
            .bind(new_uuid_v4().to_string())
            .bind(&run_id)
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wid_str)
            .bind(res.address.as_canonical())
            .bind(&res.target_site)
            .bind(seq)
            .bind(hop_depth as i64)
            .bind(wake_status)
            .bind(&now)
            .bind(run_summary)
            .execute(&mut *tx)
            .await?;
            effects.push(RevisionEffect {
                collection: "runs".into(),
                key: run_id.clone(),
                value: json!({
                    "run_id": run_id,
                    "wake_id": wid_str,
                    "membership_id": "",
                    "kind": "thread_wake",
                    "agent": res.address.as_canonical(),
                    "executing_site": res.target_site,
                    "triggered_by_seq": seq,
                    "hop_depth": hop_depth,
                    "status": wake_status,
                    "publication_status": null,
                    "started_at": now,
                    "finished_at": null,
                    "duration": "0s",
                    "summary": run_summary,
                    "produced_post_seq": null,
                }),
            });

            if res.status != "provisioning" {
                let hold_id = new_uuid_v4().hyphenated().to_string();
                let hold_exp = now_ms + 24 * 3600 * 1000;
                let preview: String = body.chars().take(280).collect();
                let spawn_cfg = json!({
                    "workerAddress": res.worker_address,
                    "harness": res.harness,
                    "targetSite": res.target_site,
                    "model": res.model,
                    "reasoningEffort": res.reasoning_effort,
                    "sandboxMode": res.sandbox_mode,
                    "requestedName": res.name,
                    "reason": res.reason,
                });
                sqlx::query(
                    "INSERT INTO execution_holds (
                        id, site_id, wake_id, home_site, thread_id, trigger_post_seq,
                        target_membership_id, target_address, resource_address, resource_kind,
                        reservation_id, spawn_config_json, policy_version, requester_address,
                        authorized_input_hash, permission_ceiling, approvers_json, reason,
                        payload_preview, attachments_json, status, expires_at, created_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, '', $7, $8, 'spawn', $9, $10, 1, $11, $12, $13, '[]', $14, $15, $16, 'pending', $17, $18)",
                )
                .bind(&hold_id)
                .bind(self.site_id())
                .bind(&wid_str)
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(seq)
                .bind(res.address.as_canonical())
                .bind(&res.worker_address)
                .bind(&res.id)
                .bind(to_json(&spawn_cfg)?)
                .bind(author.as_canonical())
                .bind(&input_hash)
                .bind(&res.sandbox_mode)
                .bind(if res.reason.trim().is_empty() {
                    format!("Approve spawning {} on {}", res.name, res.worker_address)
                } else {
                    res.reason.clone()
                })
                .bind(preview)
                .bind(to_json(&attachments)?)
                .bind(hold_exp)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                hold_events.push(HoldEventNotice::created(
                    hold_id,
                    thread.clone(),
                    Vec::new(),
                    author.as_canonical(),
                ));
            }
            scheduled_wakes.push((wid, String::new(), res.address.clone()));
        }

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

        Ok((seq, effects, scheduled_wakes, hold_events))
    }

    /// Finalize scheduled wakes after `append_home_revision_tx` commits a revision number.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn finalize_scheduled_wakes_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        author: &Address,
        seq: i64,
        trigger_edit_seq: i64,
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
            // Only dispatch remote `/threads/wake` for already-materialized memberships;
            // unmaterialized reservation wakes (`mid.is_empty()`) are dispatched once
            // provisioning or execution-gate release creates their membership.
            if !mid.is_empty() && target_addr.site != self.site_id() {
                let mut body = json!({
                    "wake_id": wid_str,
                    "target_membership_id": mid,
                    "target_address": target_addr.as_canonical(),
                    "trigger_post_seq": seq,
                    "min_revision": revision,
                    "wake_mode": "thread_wake",
                    "requester_address": author.as_canonical(),
                    "hop_depth": hop_depth,
                });
                if trigger_edit_seq > 0 {
                    body["trigger_edit_seq"] = json!(trigger_edit_seq);
                }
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
                    body,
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
    ) -> FedResult<(i64, u64, Vec<String>, Vec<HoldEventNotice>)> {
        let (seq, effects, scheduled_wakes, hold_events) = self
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
                0,
                change.revision,
                hop_depth,
                scheduled_wakes,
            )
            .await?;
        Ok((seq, change.revision, wake_ids, hold_events))
    }

    /// Commit an append-only edit for an existing human post on the home site inside the caller's write tx.
    ///
    /// Side effects are append-only:
    /// - Original `thread_posts` row stays strictly immutable; a new `(post_seq, edit_seq)` row is appended to `thread_post_edits`.
    /// - `blob_post_refs` only gains new attachment digests (`INSERT OR IGNORE`); historical attachments stay retained.
    /// - Removed agent mentions cancel their uncompleted wakes/turns from this post (local or via `/threads/control`).
    /// - Still-targeted agents with unstarted wakes (`held`/`waiting`/`queued`) supersede the unstarted wake;
    ///   already `claimed`/`running` turns are left running so the new edit wake auto-steers into them.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn commit_home_post_edit_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Address,
        seq: i64,
        body: &str,
        attachments_override: Option<&[AttachmentManifest]>,
        silent: bool,
        skipped_targets: &[String],
        expected_edit_seq: Option<i64>,
    ) -> FedResult<(PostEditDto, u64, Vec<String>, Vec<String>, Vec<HoldEventNotice>)> {
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();

        let trow = sqlx::query(
            "SELECT status, current_revision FROM threads
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread {thread} not found")))?;
        let tstatus: String = trow.try_get("status")?;
        if tstatus != "open" {
            return Err(FedError::with_code(
                409,
                "thread_closed",
                "Thread is closed",
                None,
            ));
        }
        let prev_rev: i64 = trow.try_get("current_revision")?;
        let expected_rev = prev_rev + 1;

        let prow = sqlx::query(
            "SELECT author, body, attachments_json, is_agreement, fused_into_seq
             FROM thread_posts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Post #{seq} not found")))?;

        let post_author_str: String = prow.try_get("author")?;
        let post_author = Address::from_str(&post_author_str)
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Stored post author address is invalid: {e}")))?;
        if !same_account_id(&post_author, actor) {
            return Err(FedError::Forbidden(
                "Only the original post author may edit a post".into(),
            ));
        }
        if prow.try_get::<i64, _>("is_agreement")? != 0 {
            return Err(FedError::conflict("Fuse agreements cannot be edited"));
        }
        if prow.try_get::<Option<i64>, _>("fused_into_seq")?.is_some() {
            return Err(FedError::conflict("Folded posts cannot be edited"));
        }

        let orig_body: String = prow.try_get("body")?;
        let orig_atts: Vec<AttachmentManifest> =
            serde_json::from_str(&prow.try_get::<String, _>("attachments_json")?)
                .unwrap_or_default();

        let latest_edit = sqlx::query(
            "SELECT edit_seq, body, attachments_json
             FROM thread_post_edits
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND post_seq = $4
             ORDER BY edit_seq DESC LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .fetch_optional(&mut *tx)
        .await?;

        let (current_edit_seq, current_body, current_atts) = match latest_edit {
            Some(er) => (
                er.try_get::<i64, _>("edit_seq")?,
                er.try_get::<String, _>("body")?,
                serde_json::from_str::<Vec<AttachmentManifest>>(
                    &er.try_get::<String, _>("attachments_json")?,
                )
                .unwrap_or_default(),
            ),
            None => (0, orig_body, orig_atts),
        };

        if let Some(exp) = expected_edit_seq
            && exp != current_edit_seq
        {
            let mut details = serde_json::Map::new();
            details.insert("currentEditSeq".into(), json!(current_edit_seq));
            return Err(FedError::with_code(
                409,
                "edit_conflict",
                "Post was edited concurrently; reload and retry",
                Some(details),
            ));
        }

        let final_attachments: Vec<AttachmentManifest> = match attachments_override {
            Some(atts) => atts.to_vec(),
            None => current_atts.clone(),
        };
        if body.trim().is_empty() && final_attachments.is_empty() {
            return Err(FedError::BadRequest(
                "Post must contain text or attachments".into(),
            ));
        }
        if body == current_body && final_attachments == current_atts {
            return Err(FedError::BadRequest(
                "Post content and attachments are unchanged".into(),
            ));
        }

        let next_edit_seq = current_edit_seq + 1;

        // Collect active memberships & reservations to resolve mentions and wake targets.
        let mut all_targets: Vec<MentionTarget> = Vec::new();
        let mem_rows = sqlx::query(
            "SELECT membership_id, member_address, member_kind, trigger_policy
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for mr in mem_rows {
            if let Ok(addr) = Address::from_str(&mr.try_get::<String, _>("member_address")?) {
                all_targets.push(MentionTarget::Member {
                    membership_id: mr.try_get::<String, _>("membership_id")?,
                    address: addr,
                    kind: mr.try_get::<String, _>("member_kind")?,
                    trigger_policy: mr.try_get::<String, _>("trigger_policy")?,
                });
            }
        }
        let res_rows = sqlx::query(
            "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, account_slot_id,
                    trigger_policy, reason, requester_address, requester_is_human,
                    triggered_by_seq, source_wake_id, source_hop_depth, status
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_all(&mut *tx)
        .await?;
        for rr in res_rows {
            if let Ok(addr) = Address::from_str(&rr.try_get::<String, _>("address")?) {
                all_targets.push(MentionTarget::Reservation(ActiveReservationRow {
                    id: rr.try_get("id")?,
                    agent_id: rr.try_get("agent_id")?,
                    address: addr,
                    name: rr.try_get("name")?,
                    display_name: rr.try_get("display_name")?,
                    worker_address: rr.try_get("worker_address")?,
                    target_site: rr.try_get("target_site")?,
                    harness: rr.try_get("harness")?,
                    model: rr.try_get("model")?,
                    reasoning_effort: rr.try_get("reasoning_effort")?,
                    sandbox_mode: rr.try_get("sandbox_mode")?,
                    account_slot_id: rr.try_get("account_slot_id")?,
                    trigger_policy: rr.try_get("trigger_policy")?,
                    reason: rr.try_get("reason")?,
                    requester_address: rr.try_get("requester_address")?,
                    requester_is_human: rr.try_get::<i64, _>("requester_is_human")? != 0,
                    status: rr.try_get("status")?,
                }));
            }
        }

        let mut mentioned_addrs: Vec<String> = Vec::new();
        let mut all_targeted_members: BTreeSet<String> = BTreeSet::new();
        let mut all_targeted_reservations: BTreeSet<String> = BTreeSet::new();
        let mut wake_targets: BTreeMap<String, (String, Address)> = BTreeMap::new();
        let mut res_targets: BTreeMap<String, ActiveReservationRow> = BTreeMap::new();

        for tok in parse_mention_tokens(body) {
            if let Some(target) = resolve_mention_target(&tok, &all_targets) {
                let canon = target.address().as_canonical();
                if !mentioned_addrs.contains(&canon) {
                    mentioned_addrs.push(canon);
                }
                if same_account_id(target.address(), actor) {
                    continue;
                }
                let skipped_explicitly = post_attention_suppressed(false, skipped_targets, target.address());
                if skipped_explicitly {
                    continue;
                }
                match target {
                    MentionTarget::Member { membership_id, address, kind, .. } if kind == "agent" => {
                        all_targeted_members.insert(membership_id.clone());
                        if !silent {
                            wake_targets.insert(target.dedup_key(), (membership_id.clone(), address.clone()));
                        }
                    }
                    MentionTarget::Reservation(res) => {
                        all_targeted_reservations.insert(res.id.clone());
                        if !silent {
                            res_targets.insert(res.id.clone(), res.clone());
                        }
                    }
                    _ => {}
                }
            }
        }
        for target in &all_targets {
            if same_account_id(target.address(), actor)
                || post_attention_suppressed(false, skipped_targets, target.address())
            {
                continue;
            }
            match target {
                MentionTarget::Member { membership_id, address, kind, trigger_policy }
                    if kind == "agent" && trigger_policy == "auto" =>
                {
                    all_targeted_members.insert(membership_id.clone());
                    if !silent {
                        wake_targets.insert(target.dedup_key(), (membership_id.clone(), address.clone()));
                    }
                }
                MentionTarget::Reservation(res) if res.trigger_policy == "auto" => {
                    all_targeted_reservations.insert(res.id.clone());
                    if !silent {
                        res_targets.insert(res.id.clone(), res.clone());
                    }
                }
                _ => {}
            }
        }

        // Insert append-only edit row and retain any newly attached blob digests.
        sqlx::query(
            "INSERT INTO thread_post_edits (
                site_id, home_site, thread_id, post_seq, edit_seq, revision,
                editor, body, mentions_json, attachments_json, silent,
                skipped_targets_json, created_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .bind(next_edit_seq)
        .bind(expected_rev)
        .bind(actor.as_canonical())
        .bind(body)
        .bind(to_json(&mentioned_addrs)?)
        .bind(to_json(&final_attachments)?)
        .bind(silent)
        .bind(to_json(&skipped_targets)?)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE threads SET updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for att in &final_attachments {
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

        let edit_dto = PostEditDto {
            edit_seq: next_edit_seq,
            revision: expected_rev,
            editor: actor.as_canonical(),
            body: body.to_owned(),
            mentions: mentioned_addrs.clone(),
            attachments: final_attachments.clone(),
            silent,
            skipped_targets: skipped_targets.to_vec(),
            created_at: now.clone(),
        };

        let mut effects = vec![RevisionEffect {
            collection: "post_edits".into(),
            key: format!("{seq}:{next_edit_seq}"),
            value: json!({
                "post_seq": seq,
                "edit_seq": next_edit_seq,
                "revision": expected_rev,
                "editor": actor.as_canonical(),
                "body": body,
                "mentions": mentioned_addrs,
                "attachments": final_attachments,
                "silent": silent,
                "skipped_targets": skipped_targets,
                "created_at": now,
            }),
        }];

        // Reconcile prior non-terminal wakes triggered by this post:
        // 1) Removed mention -> cancel directly (including claimed/running turns, local or remote).
        // 2) Still targeted & non-silent -> supersede unstarted (held/waiting/queued) wakes only;
        //    leave claimed/running turns alive so the new edit wake auto-steers into them.
        let prior_wakes = sqlx::query(
            "SELECT wake_id, target_membership_id, reservation_id, executing_site,
                    status, admitted_turn_id
             FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND trigger_post_seq = $4 AND trigger_edit_seq < $5
               AND wake_mode = 'thread_wake'
               AND status IN ('held', 'waiting', 'admitted')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(seq)
        .bind(next_edit_seq)
        .fetch_all(&mut *tx)
        .await?;

        let mut cancelled_wake_ids: Vec<String> = Vec::new();
        let mut remote_cancels: Vec<(String, String, String)> = Vec::new();
        let mut affected_reservations: BTreeSet<String> = BTreeSet::new();

        for pw in prior_wakes {
            let pw_id: String = pw.try_get("wake_id")?;
            let pw_mid: String = pw.try_get("target_membership_id")?;
            let pw_res_id: Option<String> = pw.try_get("reservation_id")?;
            let pw_exec_site: String = pw.try_get("executing_site")?;
            let pw_status: String = pw.try_get("status")?;
            let pw_turn_id: Option<String> = pw.try_get("admitted_turn_id")?;

            let is_removed = if !pw_mid.is_empty() {
                !all_targeted_members.contains(&pw_mid)
            } else if let Some(ref rid) = pw_res_id {
                !all_targeted_reservations.contains(rid)
            } else {
                false
            };

            if is_removed {
                let reason = "Mention removed in post edit";
                if pw_exec_site == self.site_id() {
                    let mut cancel_immediately = true;
                    let mut skip_turn_cancel = false;
                    if let Some(ref tid) = pw_turn_id {
                        let tstatus: Option<String> = sqlx::query_scalar(
                            "SELECT status FROM turns WHERE site_id = $1 AND id = $2",
                        )
                        .bind(self.site_id())
                        .bind(tid)
                        .fetch_optional(&mut *tx)
                        .await?;
                        if matches!(tstatus.as_deref(), Some("claimed" | "running")) {
                            // Do not kill an active turn if it already absorbed an acked steer from another post.
                            let has_other_steer: Option<i64> = sqlx::query_scalar(
                                "SELECT 1 FROM turn_steers
                                 WHERE turn_id = $1 AND post_seq != $2 AND delivered_at IS NOT NULL
                                 LIMIT 1",
                            )
                            .bind(tid)
                            .bind(seq)
                            .fetch_optional(&mut *tx)
                            .await?;
                            if has_other_steer.is_some() {
                                skip_turn_cancel = true;
                                cancel_immediately = false;
                            } else {
                                cancel_immediately = false;
                                sqlx::query(
                                    "UPDATE turns
                                     SET cancel_requested_at = COALESCE(cancel_requested_at, $2),
                                         cancel_reason = COALESCE(cancel_reason, $3),
                                         cancel_requested_by = COALESCE(cancel_requested_by, $4),
                                         updated_at = $2
                                     WHERE id = $1 AND status IN ('claimed', 'running')",
                                )
                                .bind(tid)
                                .bind(now_ms)
                                .bind(reason)
                                .bind(actor.as_canonical())
                                .execute(&mut *tx)
                                .await?;
                            }
                        } else if matches!(tstatus.as_deref(), Some("queued" | "reconciling")) {
                            sqlx::query(
                                "UPDATE turns
                                 SET status = 'cancelled',
                                     cancel_requested_at = COALESCE(cancel_requested_at, $2),
                                     cancel_reason = COALESCE(cancel_reason, $3),
                                     cancel_requested_by = COALESCE(cancel_requested_by, $4),
                                     current_attempt_id = NULL,
                                     finished_at = $2,
                                     updated_at = $2
                                 WHERE id = $1 AND status IN ('queued', 'reconciling')",
                            )
                            .bind(tid)
                            .bind(now_ms)
                            .bind(reason)
                            .bind(actor.as_canonical())
                            .execute(&mut *tx)
                            .await?;
                        }
                    }

                    if !skip_turn_cancel {
                        let inv_rows = sqlx::query(
                            "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                               AND status = 'pending'
                             RETURNING id, home_site, thread_id, approvers_json, requester_address",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&pw_id)
                        .bind(now_ms)
                        .fetch_all(&mut *tx)
                        .await?;
                        for r in &inv_rows {
                            hold_events.push(HoldEventNotice::invalidated(r)?);
                        }

                        if cancel_immediately {
                            sqlx::query(
                                "UPDATE thread_wakes SET status = 'cancelled', final_summary = $5, updated_at = $6
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&pw_id)
                            .bind(reason)
                            .bind(now_ms)
                            .execute(&mut *tx)
                            .await?;
                            let rids: Vec<String> = sqlx::query_scalar(
                                "UPDATE thread_runs
                                 SET status = 'cancelled', summary = $5, finished_at = $6
                                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                                   AND status IN ('held', 'waiting', 'queued', 'reconciling')
                                 RETURNING run_id",
                            )
                            .bind(self.site_id())
                            .bind(&thread.home_site)
                            .bind(&thread.thread_id)
                            .bind(&pw_id)
                            .bind(reason)
                            .bind(&now)
                            .fetch_all(&mut *tx)
                            .await?;
                            for rid in rids {
                                if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &rid).await? {
                                    effects.push(eff);
                                }
                            }
                        }
                        if let Some(ref res_id) = pw_res_id {
                            affected_reservations.insert(res_id.clone());
                        }
                        cancelled_wake_ids.push(pw_id);
                    }
                } else {
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(reason)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let inv_rows = sqlx::query(
                        "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status = 'pending'
                         RETURNING id, home_site, thread_id, approvers_json, requester_address",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(now_ms)
                    .fetch_all(&mut *tx)
                    .await?;
                    for r in &inv_rows {
                        hold_events.push(HoldEventNotice::invalidated(r)?);
                    }
                    let rids: Vec<String> = sqlx::query_scalar(
                        "UPDATE thread_runs
                         SET status = 'cancelled', summary = $5, finished_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status IN ('held', 'waiting', 'queued', 'running', 'reconciling')
                         RETURNING run_id",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(reason)
                    .bind(&now)
                    .fetch_all(&mut *tx)
                    .await?;
                    for rid in rids {
                        if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &rid).await? {
                            effects.push(eff);
                        }
                    }
                    if !pw_mid.is_empty() {
                        remote_cancels.push((pw_exec_site, pw_id.clone(), reason.to_owned()));
                    }
                    if let Some(ref res_id) = pw_res_id {
                        affected_reservations.insert(res_id.clone());
                    }
                    cancelled_wake_ids.push(pw_id);
                }
            } else if !silent {
                // Option A: supersede unstarted wakes/holds only; leave claimed/running turns untouched for auto-steer.
                let reason = "Superseded by post edit";
                if pw_exec_site == self.site_id() {
                    let is_unstarted = if pw_status == "held" || pw_status == "waiting" {
                        true
                    } else if let Some(ref tid) = pw_turn_id {
                        let tstatus: Option<String> = sqlx::query_scalar(
                            "SELECT status FROM turns WHERE site_id = $1 AND id = $2",
                        )
                        .bind(self.site_id())
                        .bind(tid)
                        .fetch_optional(&mut *tx)
                        .await?;
                        matches!(tstatus.as_deref(), Some("queued"))
                    } else {
                        false
                    };
                    if is_unstarted {
                        if let Some(ref tid) = pw_turn_id {
                            sqlx::query(
                                "UPDATE turns
                                 SET status = 'cancelled',
                                     cancel_requested_at = COALESCE(cancel_requested_at, $2),
                                     cancel_reason = COALESCE(cancel_reason, $3),
                                     cancel_requested_by = COALESCE(cancel_requested_by, $4),
                                     current_attempt_id = NULL,
                                     finished_at = $2,
                                     updated_at = $2
                                 WHERE id = $1 AND status = 'queued'",
                            )
                            .bind(tid)
                            .bind(now_ms)
                            .bind(reason)
                            .bind(actor.as_canonical())
                            .execute(&mut *tx)
                            .await?;
                        }
                        sqlx::query(
                            "UPDATE thread_wakes SET status = 'cancelled', final_summary = $5, updated_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&pw_id)
                        .bind(reason)
                        .bind(now_ms)
                        .execute(&mut *tx)
                        .await?;
                        let inv_rows = sqlx::query(
                            "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                               AND status = 'pending'
                             RETURNING id, home_site, thread_id, approvers_json, requester_address",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&pw_id)
                        .bind(now_ms)
                        .fetch_all(&mut *tx)
                        .await?;
                        for r in &inv_rows {
                            hold_events.push(HoldEventNotice::invalidated(r)?);
                        }
                        let rids: Vec<String> = sqlx::query_scalar(
                            "UPDATE thread_runs
                             SET status = 'cancelled', summary = $5, finished_at = $6
                             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                               AND status IN ('held', 'waiting', 'queued')
                             RETURNING run_id",
                        )
                        .bind(self.site_id())
                        .bind(&thread.home_site)
                        .bind(&thread.thread_id)
                        .bind(&pw_id)
                        .bind(reason)
                        .bind(&now)
                        .fetch_all(&mut *tx)
                        .await?;
                        for rid in rids {
                            if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &rid).await? {
                                effects.push(eff);
                            }
                        }
                        cancelled_wake_ids.push(pw_id);
                    }
                } else if pw_status == "held" {
                    // Unapproved home spawn hold for a remote target has never been dispatched.
                    sqlx::query(
                        "UPDATE thread_wakes SET status = 'cancelled', final_summary = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(reason)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let inv_rows = sqlx::query(
                        "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status = 'pending'
                         RETURNING id, home_site, thread_id, approvers_json, requester_address",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(now_ms)
                    .fetch_all(&mut *tx)
                    .await?;
                    for r in &inv_rows {
                        hold_events.push(HoldEventNotice::invalidated(r)?);
                    }
                    let rids: Vec<String> = sqlx::query_scalar(
                        "UPDATE thread_runs
                         SET status = 'cancelled', summary = $5, finished_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status = 'held'
                         RETURNING run_id",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&pw_id)
                    .bind(reason)
                    .bind(&now)
                    .fetch_all(&mut *tx)
                    .await?;
                    for rid in rids {
                        if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &rid).await? {
                            effects.push(eff);
                        }
                    }
                    cancelled_wake_ids.push(pw_id);
                }
            }
        }

        // Revert any pending_approval reservation back to 'reserved' if all its wakes were removed.
        for res_id in affected_reservations {
            let remaining: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_wakes
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND reservation_id = $4 AND status IN ('held', 'waiting', 'admitted')",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&res_id)
            .fetch_one(&mut *tx)
            .await?;
            if remaining == 0 {
                let upd = sqlx::query(
                    "UPDATE thread_agent_reservations
                     SET status = 'reserved', updated_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND id = $4 AND status = 'pending_approval'",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&res_id)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                if upd.rows_affected() > 0
                    && let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, &res_id).await?
                {
                    effects.push(eff);
                }
            }
        }

        // Schedule new wakes for reservations and active agent memberships (human edit starts at hop_depth = 0).
        let mut scheduled_wakes: Vec<(Uuid, String, Address)> = Vec::new();
        if !res_targets.is_empty() {
            let author_is_human_admin: bool = {
                let role_row = sqlx::query(
                    "SELECT member_kind, role FROM thread_memberships
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND LOWER(member_address) = LOWER($4) AND active = 1",
                )
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(actor.as_canonical())
                .fetch_optional(&mut *tx)
                .await?;
                match role_row {
                    Some(rr) => {
                        let k: String = rr.try_get("member_kind")?;
                        let r: String = rr.try_get("role")?;
                        k == "human" && matches!(r.as_str(), "admin" | "creator")
                    }
                    None => false,
                }
            };
            let author_is_site_admin: bool = sqlx::query_scalar::<_, i64>(
                "SELECT is_admin FROM users WHERE site_id = $1 AND LOWER(address) = LOWER($2) AND archived = 0 AND retired = 0",
            )
            .bind(self.site_id())
            .bind(actor.as_canonical())
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0) != 0;

            for res in res_targets.into_values() {
                let is_local_target = res.target_site.eq_ignore_ascii_case(self.site_id());
                let has_standing_share = if is_local_target && actor.site.eq_ignore_ascii_case(self.site_id()) {
                    if let Ok(wa) = Address::from_str(&res.worker_address) {
                        self.find_active_resource_share_tx(&mut *tx, &wa, actor).await?.is_some()
                    } else {
                        false
                    }
                } else {
                    false
                };
                let auto_materialize =
                    res.requester_is_human || author_is_human_admin || author_is_site_admin || has_standing_share;

                if auto_materialize && is_local_target && res.status == "reserved" {
                    let (mid, mat_addr, mut mat_effects) = self
                        .materialize_local_reservation_tx(&mut *tx, thread, &res, None)
                        .await?;
                    effects.append(&mut mat_effects);
                    wake_targets.insert(format!("m:{mid}"), (mid, mat_addr));
                    continue;
                }

                let wid = new_uuid_v4();
                let wid_str = wid.hyphenated().to_string();
                let input_hash = crate::federation::worker_api::compute_wake_input_hash_with_edit(
                    &wid_str,
                    "thread_wake",
                    Some(seq),
                    next_edit_seq,
                    actor,
                    body,
                    &final_attachments,
                    "{}",
                )?;
                if auto_materialize && !is_local_target && res.status == "reserved" {
                    let op_id = new_uuid_v4();
                    let prov_payload = json!({
                        "reservation_id": res.id,
                        "agent_id": res.agent_id,
                        "name": res.name,
                        "display_name": res.display_name,
                        "worker_address": res.worker_address,
                        "harness": res.harness,
                        "model": res.model,
                        "reasoning_effort": res.reasoning_effort,
                        "sandbox_mode": res.sandbox_mode,
                        "requester": actor.as_canonical(),
                        "reason": res.reason,
                    });
                    let op = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: op_id,
                        origin_site: self.site_id().to_owned(),
                        destination_site: res.target_site.clone(),
                        thread: thread.clone(),
                        actor: None,
                        membership_id: None,
                        kind: "provision".into(),
                        issued_at: Utc::now(),
                        body: prov_payload.clone(),
                    };
                    self.enqueue_peer_op_tx(&mut *tx, "/threads/provision", op).await?;
                    sqlx::query(
                        "UPDATE thread_agent_reservations
                         SET status = 'provisioning', triggered_by_seq = COALESCE(triggered_by_seq, $5),
                             provision_operation_id = $6, provision_payload_json = $7, updated_at = $8
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&res.id)
                    .bind(seq)
                    .bind(op_id.hyphenated().to_string())
                    .bind(to_json(&prov_payload)?)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, &res.id).await? {
                        effects.push(eff);
                    }
                    sqlx::query(
                        "INSERT INTO thread_wakes (
                            wake_id, site_id, home_site, thread_id, target_membership_id,
                            target_address, reservation_id, executing_site, trigger_post_seq,
                            trigger_edit_seq, min_revision, wake_mode, requester_address, hop_depth,
                            request_payload_json, authorized_input_hash, permission_auth_json,
                            status, created_at, updated_at
                         ) VALUES ($1, $2, $3, $4, '', $5, $6, $7, $8, $9, 0, 'thread_wake', $10, 0, '{}', $11, '{}', 'waiting', $12, $12)",
                    )
                    .bind(&wid_str)
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(res.address.as_canonical())
                    .bind(&res.id)
                    .bind(&res.target_site)
                    .bind(seq)
                    .bind(next_edit_seq)
                    .bind(actor.as_canonical())
                    .bind(&input_hash)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    let run_id = format!("run-{}", wid.simple());
                    sqlx::query(
                        "INSERT INTO thread_runs (
                            id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                            kind, agent, executing_site, triggered_by_seq, triggered_by_edit_seq,
                            hop_depth, status, started_at, duration, summary
                         ) VALUES ($1, $2, $3, $4, $5, $6, '', 'thread_wake', $7, $8, $9, $10, 0, 'waiting', $11, '0s', 'Provisioning remote agent')",
                    )
                    .bind(new_uuid_v4().to_string())
                    .bind(&run_id)
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wid_str)
                    .bind(res.address.as_canonical())
                    .bind(&res.target_site)
                    .bind(seq)
                    .bind(next_edit_seq)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &run_id).await? {
                        effects.push(eff);
                    }
                    scheduled_wakes.push((wid, String::new(), res.address.clone()));
                    continue;
                }

                if res.status == "reserved" {
                    sqlx::query(
                        "UPDATE thread_agent_reservations
                         SET status = 'pending_approval', triggered_by_seq = COALESCE(triggered_by_seq, $5), updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&res.id)
                    .bind(seq)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, &res.id).await? {
                        effects.push(eff);
                    }
                }
                let wake_status = if res.status == "provisioning" { "waiting" } else { "held" };
                let run_summary = if res.status == "provisioning" {
                    "Provisioning remote agent"
                } else {
                    "Awaiting spawn approval"
                };
                sqlx::query(
                    "INSERT INTO thread_wakes (
                        wake_id, site_id, home_site, thread_id, target_membership_id,
                        target_address, reservation_id, executing_site, trigger_post_seq,
                        trigger_edit_seq, min_revision, wake_mode, requester_address, hop_depth,
                        request_payload_json, authorized_input_hash, permission_auth_json,
                        status, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, '', $5, $6, $7, $8, $9, 0, 'thread_wake', $10, 0, '{}', $11, '{}', $12, $13, $13)",
                )
                .bind(&wid_str)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(res.address.as_canonical())
                .bind(&res.id)
                .bind(&res.target_site)
                .bind(seq)
                .bind(next_edit_seq)
                .bind(actor.as_canonical())
                .bind(&input_hash)
                .bind(wake_status)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                let run_id = format!("run-{}", wid.simple());
                sqlx::query(
                    "INSERT INTO thread_runs (
                        id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                        kind, agent, executing_site, triggered_by_seq, triggered_by_edit_seq,
                        hop_depth, status, started_at, duration, summary
                     ) VALUES ($1, $2, $3, $4, $5, $6, '', 'thread_wake', $7, $8, $9, $10, 0, $11, $12, '0s', $13)",
                )
                .bind(new_uuid_v4().to_string())
                .bind(&run_id)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(&wid_str)
                .bind(res.address.as_canonical())
                .bind(&res.target_site)
                .bind(seq)
                .bind(next_edit_seq)
                .bind(wake_status)
                .bind(&now)
                .bind(run_summary)
                .execute(&mut *tx)
                .await?;
                if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &run_id).await? {
                    effects.push(eff);
                }
                if res.status != "provisioning" {
                    let hold_id = new_uuid_v4().hyphenated().to_string();
                    let hold_exp = now_ms + 24 * 3600 * 1000;
                    let preview: String = body.chars().take(280).collect();
                    let spawn_cfg = json!({
                        "workerAddress": res.worker_address,
                        "harness": res.harness,
                        "targetSite": res.target_site,
                        "model": res.model,
                        "reasoningEffort": res.reasoning_effort,
                        "sandboxMode": res.sandbox_mode,
                        "requestedName": res.name,
                        "reason": res.reason,
                    });
                    sqlx::query(
                        "INSERT INTO execution_holds (
                            id, site_id, wake_id, home_site, thread_id, trigger_post_seq,
                            trigger_edit_seq, target_membership_id, target_address,
                            resource_address, resource_kind, reservation_id, spawn_config_json,
                            policy_version, requester_address, authorized_input_hash,
                            permission_ceiling, approvers_json, reason, payload_preview,
                            attachments_json, status, expires_at, created_at
                         ) VALUES ($1, $2, $3, $4, $5, $6, $7, '', $8, $9, 'spawn', $10, $11, 1, $12, $13, $14, '[]', $15, $16, $17, 'pending', $18, $19)",
                    )
                    .bind(&hold_id)
                    .bind(self.site_id())
                    .bind(&wid_str)
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(seq)
                    .bind(next_edit_seq)
                    .bind(res.address.as_canonical())
                    .bind(&res.worker_address)
                    .bind(&res.id)
                    .bind(to_json(&spawn_cfg)?)
                    .bind(actor.as_canonical())
                    .bind(&input_hash)
                    .bind(&res.sandbox_mode)
                    .bind(if res.reason.trim().is_empty() {
                        format!("Approve spawning {} on {}", res.name, res.worker_address)
                    } else {
                        res.reason.clone()
                    })
                    .bind(preview)
                    .bind(to_json(&final_attachments)?)
                    .bind(hold_exp)
                    .bind(now_ms)
                    .execute(&mut *tx)
                    .await?;
                    hold_events.push(HoldEventNotice::created(
                        hold_id,
                        thread.clone(),
                        Vec::new(),
                        actor.as_canonical(),
                    ));
                }
                scheduled_wakes.push((wid, String::new(), res.address.clone()));
            }
        }

        for (mid, target_addr) in wake_targets.into_values() {
            let wid = new_uuid_v4();
            let inserted = sqlx::query(
                "INSERT OR IGNORE INTO thread_wakes (
                    wake_id, site_id, home_site, thread_id, target_membership_id,
                    target_address, executing_site, trigger_post_seq, trigger_edit_seq,
                    min_revision, wake_mode, requester_address, hop_depth, request_payload_json,
                    authorized_input_hash, permission_auth_json, status, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 0, 'thread_wake', $10, 0, '{}', '', '{}', 'waiting', $11, $11)",
            )
            .bind(wid.hyphenated().to_string())
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&mid)
            .bind(target_addr.as_canonical())
            .bind(&target_addr.site)
            .bind(seq)
            .bind(next_edit_seq)
            .bind(actor.as_canonical())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if inserted.rows_affected() > 0 {
                scheduled_wakes.push((wid, mid.clone(), target_addr.clone()));
                let run_id = format!("run-{}", wid.simple());
                sqlx::query(
                    "INSERT INTO thread_runs (
                        id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                        kind, agent, executing_site, triggered_by_seq, triggered_by_edit_seq,
                        hop_depth, status, started_at, duration, summary
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'thread_wake', $8, $9, $10, $11, 0, 'waiting', $12, '0s', '')",
                )
                .bind(new_uuid_v4().to_string())
                .bind(&run_id)
                .bind(self.site_id())
                .bind(&thread.home_site)
                .bind(&thread.thread_id)
                .bind(wid.hyphenated().to_string())
                .bind(&mid)
                .bind(target_addr.as_canonical())
                .bind(&target_addr.site)
                .bind(seq)
                .bind(next_edit_seq)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
                if let Some(eff) = self.build_run_effect_tx(&mut *tx, thread, &run_id).await? {
                    effects.push(eff);
                }
            }
        }

        let change = self
            .append_home_revision_tx(tx, thread, effects, &[])
            .await?;
        debug_assert_eq!(change.revision as i64, expected_rev);

        // Enqueue remote cancel controls for removed mentions after revision commit.
        for (dest_site, wake_id, reason) in remote_cancels {
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: dest_site,
                thread: thread.clone(),
                actor: None,
                membership_id: None,
                kind: "control".into(),
                issued_at: Utc::now(),
                body: json!({
                    "wake_id": wake_id,
                    "action": "cancel",
                    "reason": reason,
                }),
            };
            self.enqueue_peer_op_tx(tx, "/threads/control", op).await?;
        }

        let wake_ids = self
            .finalize_scheduled_wakes_tx(
                tx,
                thread,
                actor,
                seq,
                next_edit_seq,
                change.revision,
                0,
                scheduled_wakes,
            )
            .await?;

        Ok((edit_dto, change.revision, wake_ids, cancelled_wake_ids, hold_events))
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

    /// Build a complete `RevisionEffect` for a `thread_agent_reservations` row matching `build_thread_snapshot_tx`.
    pub(crate) async fn build_reservation_effect_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        reservation_id: &str,
    ) -> FedResult<Option<RevisionEffect>> {
        let Some(r) = sqlx::query(
            "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, trigger_policy, reason,
                    requester_address, requester_is_human, triggered_by_seq, source_wake_id,
                    source_hop_depth, status, materialized_membership_id, decided_by, decided_at,
                    decision_note, created_at, updated_at
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(reservation_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        Ok(Some(RevisionEffect {
            collection: "reservations".into(),
            key: reservation_id.to_owned(),
            value: json!({
                "id": reservation_id,
                "agent_id": r.try_get::<String, _>("agent_id")?,
                "address": r.try_get::<String, _>("address")?,
                "name": r.try_get::<String, _>("name")?,
                "display_name": r.try_get::<String, _>("display_name")?,
                "worker_address": r.try_get::<String, _>("worker_address")?,
                "target_site": r.try_get::<String, _>("target_site")?,
                "harness": r.try_get::<String, _>("harness")?,
                "model": r.try_get::<String, _>("model")?,
                "reasoning_effort": r.try_get::<Option<String>, _>("reasoning_effort")?,
                "sandbox_mode": r.try_get::<String, _>("sandbox_mode")?,
                "trigger_policy": r.try_get::<String, _>("trigger_policy")?,
                "reason": r.try_get::<String, _>("reason")?,
                "requester_address": r.try_get::<String, _>("requester_address")?,
                "requester_is_human": r.try_get::<i64, _>("requester_is_human")? != 0,
                "triggered_by_seq": r.try_get::<Option<i64>, _>("triggered_by_seq")?,
                "source_wake_id": r.try_get::<Option<String>, _>("source_wake_id")?,
                "source_hop_depth": r.try_get::<i64, _>("source_hop_depth")?,
                "status": r.try_get::<String, _>("status")?,
                "materialized_membership_id": r.try_get::<Option<String>, _>("materialized_membership_id")?,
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
    ) -> FedResult<(Vec<String>, Vec<String>, Vec<HoldEventNotice>)> {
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

        let inv_rows = sqlx::query(
            "UPDATE execution_holds SET status = 'invalidated', decided_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND status = 'pending'
             RETURNING id, home_site, thread_id, approvers_json, requester_address",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;
        let mut hold_events = Vec::with_capacity(inv_rows.len());
        for r in &inv_rows {
            hold_events.push(HoldEventNotice::invalidated(r)?);
        }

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
            "UPDATE thread_agent_reservations
             SET status = 'cancelled', decision_note = 'Thread closed', decided_at = $4, updated_at = $4
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')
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

        Ok((run_ids, spawn_ids, hold_events))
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
    ) -> FedResult<(Vec<String>, Vec<String>, bool, Vec<HoldEventNotice>)> {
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

        let inv_rows = sqlx::query(
            "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND target_membership_id = $4 AND status = 'pending'
             RETURNING id, home_site, thread_id, approvers_json, requester_address",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(membership_id)
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;
        let mut hold_events = Vec::with_capacity(inv_rows.len());
        for r in &inv_rows {
            hold_events.push(HoldEventNotice::invalidated(r)?);
        }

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
            "UPDATE thread_agent_reservations
             SET status = 'cancelled', decision_note = 'Requester membership revoked', decided_at = $5, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND requester_membership_id = $4 AND status IN ('reserved', 'pending_approval', 'provisioning')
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

        Ok((run_ids, spawn_ids, cleared_summary_agent, hold_events))
    }

    pub(crate) async fn set_thread_status_home_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        actor: &Address,
        new_status: &str,
    ) -> FedResult<(u64, Vec<HoldEventNotice>)> {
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
        let mut hold_events = Vec::new();
        if new_status == "closed" {
            let (run_ids, spawn_ids, retired_holds) = self
                .retire_thread_work_on_close_tx(tx, thread, &now, now_ms)
                .await?;
            hold_events.extend(retired_holds);
            for rid in run_ids {
                if let Some(eff) = self.build_run_effect_tx(tx, thread, &rid).await? {
                    effects.push(eff);
                }
            }
            for sid in spawn_ids {
                if let Some(eff) = self.build_reservation_effect_tx(tx, thread, &sid).await? {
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
        Ok((change.revision, hold_events))
    }

    pub(crate) async fn remove_membership_home_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        membership_id: Uuid,
        _actor: &Address,
    ) -> FedResult<(u64, Vec<HoldEventNotice>)> {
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

        let (run_ids, spawn_ids, cleared_summary_agent, hold_events) = self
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
            if let Some(eff) = self.build_reservation_effect_tx(tx, thread, &sid).await? {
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
        Ok((change.revision, hold_events))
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
    ) -> FedResult<(i64, u64, Vec<HoldEventNotice>)> {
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
        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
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
                    if let Ok(inv_rows) = sqlx::query(
                        "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                           AND status = 'pending'
                         RETURNING id, home_site, thread_id, approvers_json, requester_address",
                    )
                    .bind(self.site_id())
                    .bind(&thread.home_site)
                    .bind(&thread.thread_id)
                    .bind(&wid)
                    .bind(now_ms)
                    .fetch_all(&mut *tx)
                    .await
                    {
                        for r in &inv_rows {
                            if let Ok(notice) = HoldEventNotice::invalidated(r) {
                                hold_events.push(notice);
                            }
                        }
                    }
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

        let (seq, rev, _, post_holds) = self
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
        hold_events.extend(post_holds);
        Ok((seq, rev, hold_events))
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
                    t.last_synced_at, t.summary_agent, t.summary_author, t.summary, t.summary_updated_at,
                    t.summary_revision, t.summary_post_seq, t.created_at, t.updated_at,
                    tm.role AS explicit_role, COALESCE(sub.subscribed, 0) AS viewer_subscribed,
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
            let attention = self
                .compute_viewer_thread_unread_and_mentions(&tref_item, &actor.address)
                .await?;
            out.push(json!({
                "id": local_id,
                "localSiteId": self.site_id(),
                "homeSite": home_site,
                "threadId": thread_id,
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
                "summaryAuthor": r.try_get::<Option<String>, _>("summary_author")?,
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
                "unreadCount": attention.unread_count,
                "readUpToSeq": attention.read_up_to_seq,
                "firstUnreadSeq": attention.first_unread_seq,
                "postCount": attention.post_count,
                "runningAgents": parse_json(&r.try_get::<String, _>("running_agents")?)?,
                "unhandledMentionSeqs": attention.mentions.iter().map(|p| &p["seq"]).collect::<Vec<_>>(),
                "unhandledMentions": attention.mentions,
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
        let mut participants: Vec<Value> = mrows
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
        let res_p_rows = sqlx::query(
            "SELECT id, address, trigger_policy, status
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        for rr in res_p_rows {
            participants.push(json!({
                "membershipId": rr.get::<String, _>(0),
                "address": rr.get::<String, _>(1),
                "kind": "agent",
                "role": "talk",
                "triggerPolicy": rr.get::<String, _>(2),
                "subscribed": false,
                "reserved": true,
                "reservationStatus": rr.get::<String, _>(3),
            }));
        }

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
              AND t.thread_id = r.thread_id AND t.wake_id = r.wake_id AND t.id = r.turn_id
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

        let workspace_id: Option<String> = sqlx::query_scalar(
            "SELECT workspace_id FROM thread_workspaces
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await?;

        let attention = self
            .compute_viewer_thread_unread_and_mentions(&tref, &actor.address)
            .await?;
        Ok(json!({
            "unreadCount": attention.unread_count,
            "readUpToSeq": attention.read_up_to_seq,
            "firstUnreadSeq": attention.first_unread_seq,
            "postCount": attention.post_count,
            "unhandledMentionSeqs": attention.mentions.iter().map(|p| &p["seq"]).collect::<Vec<_>>(),
            "unhandledMentions": attention.mentions,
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
            "workspaceId": workspace_id,
            "summaryAgent": trow.try_get::<Option<String>, _>("summary_agent")?,
            "summaryAuthor": trow.try_get::<Option<String>, _>("summary_author")?,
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

    async fn compute_viewer_thread_unread_and_mentions(
        &self,
        tref: &ThreadRef,
        viewer: &Address,
    ) -> FedResult<ViewerThreadAttention> {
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
            "SELECT p.seq, p.author,
                    COALESCE(le.mentions_json, p.mentions_json) AS mentions_json,
                    p.created_at,
                    CASE WHEN COALESCE(le.mentions_json, p.mentions_json) != '[]'
                         THEN substr(COALESCE(le.body, p.body), 1, 300) END AS preview,
                    CASE WHEN le.edit_seq IS NOT NULL THEN (p.silent AND le.silent) ELSE p.silent END AS silent,
                    p.skipped_targets_json, r.unread, r.unhandled_mention, r.read_at, r.mention_handled_at
             FROM thread_posts p
             LEFT JOIN thread_post_edits le
               ON le.site_id = p.site_id AND le.home_site = p.home_site
              AND le.thread_id = p.thread_id AND le.post_seq = p.seq
              AND le.edit_seq = (
                  SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                  WHERE e2.site_id = p.site_id AND e2.home_site = p.home_site
                    AND e2.thread_id = p.thread_id AND e2.post_seq = p.seq
              )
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
        let mut first_unread_seq: Option<i64> = None;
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
                // Rows span the whole thread in ascending order, even for paged detail.
                first_unread_seq.get_or_insert(seq);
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
        Ok(ViewerThreadAttention {
            unread_count: unread,
            post_count,
            read_up_to_seq: watermark,
            first_unread_seq,
            mentions,
        })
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
                edit_seq: 0,
                edited_at: None,
                original_body: None,
                original_attachments: None,
                edits: Vec::new(),
                unread_for: Vec::new(),
                unhandled_mention_for: Vec::new(),
            });
        }
        self.attach_post_edits_to_dtos(tref, &mut out).await?;
        Ok(out)
    }

    /// Overlay append-only `thread_post_edits` onto post DTOs so callers see latest content
    /// alongside the immutable original content and complete edit history.
    pub(crate) async fn attach_post_edits_to_dtos(
        &self,
        tref: &ThreadRef,
        posts: &mut [ThreadTimelineItemDto],
    ) -> FedResult<()> {
        if posts.is_empty() {
            return Ok(());
        }
        let min_seq = posts.iter().map(|p| p.seq).min().unwrap_or(0);
        let max_seq = posts.iter().map(|p| p.seq).max().unwrap_or(0);
        let seq_set: std::collections::HashSet<i64> = posts.iter().map(|p| p.seq).collect();
        let erows = sqlx::query(
            "SELECT post_seq, edit_seq, revision, editor, body, mentions_json,
                    attachments_json, silent, skipped_targets_json, created_at
             FROM thread_post_edits
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND post_seq >= $4 AND post_seq <= $5
             ORDER BY post_seq ASC, edit_seq ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(min_seq)
        .bind(max_seq)
        .fetch_all(self.db.pool())
        .await?;

        if erows.is_empty() {
            return Ok(());
        }

        let mut edits_by_seq: std::collections::HashMap<i64, Vec<PostEditDto>> =
            std::collections::HashMap::new();
        for er in erows {
            let pseq: i64 = er.try_get("post_seq")?;
            if !seq_set.contains(&pseq) {
                continue;
            }
            edits_by_seq.entry(pseq).or_default().push(PostEditDto {
                edit_seq: er.try_get("edit_seq")?,
                revision: er.try_get("revision")?,
                editor: er.try_get("editor")?,
                body: er.try_get("body")?,
                mentions: serde_json::from_str(&er.try_get::<String, _>("mentions_json")?)
                    .unwrap_or_default(),
                attachments: serde_json::from_str(&er.try_get::<String, _>("attachments_json")?)
                    .unwrap_or_default(),
                silent: er.try_get("silent")?,
                skipped_targets: serde_json::from_str(
                    &er.try_get::<String, _>("skipped_targets_json")?,
                )
                .unwrap_or_default(),
                created_at: er.try_get("created_at")?,
            });
        }

        for p in posts.iter_mut() {
            if let Some(edits) = edits_by_seq.remove(&p.seq)
                && let Some(latest) = edits.last()
            {
                let any_non_silent = !p.silent || edits.iter().any(|e| !e.silent);
                p.original_body = Some(std::mem::replace(&mut p.body, latest.body.clone()));
                p.original_attachments = Some(std::mem::replace(
                    &mut p.attachments,
                    latest.attachments.clone(),
                ));
                p.mentions = latest.mentions.clone();
                p.silent = !any_non_silent;
                p.edit_seq = latest.edit_seq;
                p.edited_at = Some(latest.created_at.clone());
                p.edits = edits;
            }
        }
        Ok(())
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
        if !req.secret_lease_ids.is_empty() {
            if !actor.is_human || actor.address.site != self.site_id() {
                return Err(FedError::Forbidden("Only local humans may grant secrets".into()));
            }
            intent["secret_lease_ids"] = json!(req.secret_lease_ids);
        }
        let intent_hash = sha256_hex(to_json(&intent)?.as_bytes());
        let route_key = if source_wake_id.is_some() { "agent-reply" } else { "post" };
        let actor_canon = actor.address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (membership_id, role) = role_opt.ok_or_else(|| {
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
            let (seq, rev, wakes, hold_events) = self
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
            if membership_id == DERIVED_MEMBERSHIP_ID {
                // A saved preference includes an explicit opt-out.
                sqlx::query(
                    "INSERT INTO user_thread_subscriptions
                        (site_id, home_site, thread_id, viewer_address, subscribed)
                     VALUES ($1, $2, $3, $4, 1)
                     ON CONFLICT (site_id, home_site, thread_id, viewer_address) DO NOTHING",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(&actor_canon)
                .execute(&mut *tx)
                .await?;
            }
            if !req.secret_lease_ids.is_empty() {
                self.bind_secret_leases_tx(
                    &mut tx,
                    &actor_canon,
                    &tref,
                    seq,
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
            self.publish_hold_events(&hold_events).await;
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
            let sha_lower = att.sha256.to_ascii_lowercase();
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
            .bind(&sha_lower)
            .bind(now_ms + 300_000)
            .execute(&mut *tx)
            .await?;

            // Atomically promote stage to durable pending hold so offline GC & stage expiry
            // retain pending bytes until settlement (`server-spec.md` §7.5).
            sqlx::query(
                "INSERT OR IGNORE INTO blob_pending_holds (site_id, operation_id, home_site, thread_id, sha256, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(self.site_id())
            .bind(op_id.hyphenated().to_string())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&sha_lower)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }
        if !req.secret_lease_ids.is_empty() {
            self.stage_remote_grants_tx(&mut tx, &tref, &actor_canon, op_id, &req.secret_lease_ids)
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
        let _signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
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

        // Route immediate dispatch through the single per-stream outbox FIFO head dispatcher
        // so later entries never bypass an earlier unresolved operation (`server-spec.md` §4.4).
        match self
            .dispatch_outbox_stream_head(&tref.home_site, &tref.home_site, &tref.thread_id, Some(op_id))
            .await
        {
            Ok(Some(receipt)) if receipt.payload.status == "committed" => {
                let committed_seq = receipt.payload.result.get("seq").and_then(Value::as_i64);
                let result = json!({
                    "threadId": local_id,
                    "homeSite": tref.home_site,
                    "operationId": op_id,
                    "seq": committed_seq,
                    "revision": receipt.payload.revision,
                    "status": "committed",
                });
                if idempotency_key.is_some() {
                    let mut tx = self.db.begin_write().await?;
                    self.settle_idempotency_key_tx(&mut *tx, op_id, 200, &result)
                        .await?;
                    tx.commit().await?;
                }
                let _ = self.sync_remote_thread(&tref).await;
                Ok(result)
            }
            Ok(Some(receipt)) if receipt.payload.status == "pending" => {
                self.notify_outbox();
                Ok(pending_result)
            }
            Ok(Some(receipt)) => {
                let err_msg = receipt.payload.result.to_string();
                Err(FedError::conflict(format!(
                    "Home rejected submission: {err_msg}"
                )))
            }
            Ok(None) | Err(_) => {
                self.notify_outbox();
                Ok(pending_result)
            }
        }
    }

    pub async fn edit_studio_post_idempotent(
        &self,
        actor: &Actor,
        route_id: &str,
        seq: i64,
        req: EditPostReq,
        idempotency_key: Option<&str>,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human authors may edit posts".into(),
            ));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let body = req
            .body
            .as_deref()
            .or(req.text.as_deref())
            .ok_or_else(|| FedError::BadRequest("Edited post body is required".into()))?
            .to_owned();
        Self::reject_raw_secret_uris(&body)?;
        validate_skipped_targets(&req.skipped_targets)?;

        let att_split = req.split_attachments();
        let mut intent = json!({
            "seq": seq,
            "body": body,
            "expected_edit_seq": req.expected_edit_seq,
        });
        if let Some((ref refs, ref manifests)) = att_split {
            intent["attach_refs"] = json!(refs);
            intent["attachments"] = json!(manifests);
        }
        if req.silent {
            intent["silent"] = json!(true);
        }
        if !req.skipped_targets.is_empty() {
            intent["skipped_targets"] = json!(req.skipped_targets);
        }
        let intent_hash = sha256_hex(to_json(&intent)?.as_bytes());
        let route_key = format!("edit-post:{seq}");
        let actor_canon = actor.address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (_membership_id, role) = role_opt
            .ok_or_else(|| FedError::Forbidden("Not an active member of this thread".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Insufficient role to edit post".into()));
        }

        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, status_code, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = $3
                   AND home_site = $4 AND thread_id = $5 AND idempotency_key = $6",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(&route_key)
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
                        "Idempotency-Key reused with different edit content",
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
                    return Err(FedError::conflict(format!("Home rejected edit: {msg}")));
                }
                return Ok(cached);
            }
        }

        let validated_atts = match att_split {
            Some((ref refs, ref manifests)) => Some(
                self.validate_and_resolve_attachments_tx(
                    &mut *tx,
                    &tref,
                    &actor.address,
                    refs,
                    manifests,
                )
                .await?,
            ),
            None => None,
        };

        if tref.home_site == self.site_id() {
            let (edit_dto, rev, wakes, cancelled_wakes, hold_events) = self
                .commit_home_post_edit_tx(
                    &mut *tx,
                    &tref,
                    &actor.address,
                    seq,
                    &body,
                    validated_atts.as_deref(),
                    req.silent,
                    &req.skipped_targets,
                    req.expected_edit_seq,
                )
                .await?;
            let result = json!({
                "threadId": local_id,
                "homeSite": tref.home_site,
                "seq": seq,
                "editSeq": edit_dto.edit_seq,
                "revision": rev,
                "status": "committed",
                "edit": edit_dto,
                "wakes": wakes,
                "cancelledWakes": cancelled_wakes,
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
                .bind(&route_key)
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
            self.publish_hold_events(&hold_events).await;
            if !wakes.is_empty() || !cancelled_wakes.is_empty() {
                let _ = self.admit_waiting_wakes_for_thread(&tref).await;
                self.notify_wake_admission();
            }
            self.notify_outbox();
            self.publish_studio_event_with_audience(
                "post_edited",
                Some(&local_id),
                None,
                &result,
                crate::federation::EventAudience::Thread(tref.clone()),
            );
            return Ok(result);
        }

        // Non-home site: verify v3 peer capability and forward signed `edit_post` to home.
        drop(tx);
        self.require_peer_supports_v3(&tref.home_site).await?;
        let mut tx = self.db.begin_write().await?;
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (membership_id, role) = role_opt
            .ok_or_else(|| FedError::Forbidden("Not an active member of this thread".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Insufficient role to edit post".into()));
        }
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = $3
                   AND home_site = $4 AND thread_id = $5 AND idempotency_key = $6",
            )
            .bind(self.site_id())
            .bind(&actor_canon)
            .bind(&route_key)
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
                        "Idempotency-Key reused with different edit content",
                        None,
                    ));
                }
                let cached: Value = parse_json(&row.try_get::<String, _>("response_json")?)?;
                tx.commit().await?;
                return Ok(cached);
            }
        }

        let validated_atts = match att_split {
            Some((ref refs, ref manifests)) => Some(
                self.validate_and_resolve_attachments_tx(
                    &mut *tx,
                    &tref,
                    &actor.address,
                    refs,
                    manifests,
                )
                .await?,
            ),
            None => None,
        };

        let op_id = new_uuid_v4();
        let mid_uuid = Uuid::parse_str(&membership_id)
            .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
        let now_ms = dt_to_ms(Utc::now());
        if let Some(ref atts) = validated_atts {
            for att in atts {
                let sha_lower = att.sha256.to_ascii_lowercase();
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
                .bind(&sha_lower)
                .bind(now_ms + 300_000)
                .execute(&mut *tx)
                .await?;
                sqlx::query(
                    "INSERT OR IGNORE INTO blob_pending_holds (site_id, operation_id, home_site, thread_id, sha256, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(self.site_id())
                .bind(op_id.hyphenated().to_string())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(&sha_lower)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
        }

        let mut op_body = json!({
            "seq": seq,
            "text": body,
            "silent": req.silent,
            "skipped_targets": req.skipped_targets,
            "expected_edit_seq": req.expected_edit_seq,
        });
        if let Some(ref atts) = validated_atts {
            op_body["attachments"] = json!(atts);
        }
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: op_id,
            origin_site: self.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref.clone(),
            actor: Some(actor.address.clone()),
            membership_id: Some(mid_uuid),
            kind: "edit_post".into(),
            issued_at: Utc::now(),
            body: op_body,
        };
        let _signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
        let pending_result = json!({
            "threadId": local_id,
            "homeSite": tref.home_site,
            "seq": seq,
            "operationId": op_id,
            "status": "pending",
        });
        sqlx::query(
            "INSERT INTO thread_pending_submissions (operation_id, site_id, home_site, thread_id, actor_address, kind, payload_json, status, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, 'edit_post', $6, 'pending', $7, $7)",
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
            .bind(&route_key)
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

        match self
            .dispatch_outbox_stream_head(&tref.home_site, &tref.home_site, &tref.thread_id, Some(op_id))
            .await
        {
            Ok(Some(receipt)) if receipt.payload.status == "committed" => {
                let edit_seq = receipt.payload.result.get("editSeq").and_then(Value::as_i64);
                let result = json!({
                    "threadId": local_id,
                    "homeSite": tref.home_site,
                    "operationId": op_id,
                    "seq": seq,
                    "editSeq": edit_seq,
                    "revision": receipt.payload.revision,
                    "edit": receipt.payload.result.get("edit").cloned().unwrap_or(Value::Null),
                    "status": "committed",
                });
                if idempotency_key.is_some() {
                    let mut tx = self.db.begin_write().await?;
                    self.settle_idempotency_key_tx(&mut *tx, op_id, 200, &result)
                        .await?;
                    tx.commit().await?;
                }
                let _ = self.sync_remote_thread(&tref).await;
                Ok(result)
            }
            Ok(Some(receipt)) if receipt.payload.status == "pending" => {
                self.notify_outbox();
                Ok(pending_result)
            }
            Ok(Some(receipt)) => {
                let err_msg = receipt.payload.result.to_string();
                Err(FedError::conflict(format!(
                    "Home rejected edit: {err_msg}"
                )))
            }
            Ok(None) | Err(_) => {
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

        let mut hold_events: Vec<HoldEventNotice> = Vec::new();
        if let Some(ref st) = req.status
            && st != &status
        {
            let (_, status_holds) = self
                .set_thread_status_home_tx(&mut *tx, &tref, &actor.address, st)
                .await?;
            hold_events.extend(status_holds);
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
                "UPDATE threads SET auto_title = CASE WHEN $6 THEN 0 ELSE auto_title END,
                     title = $2, labels_json = $3, project_id = $4, updated_at = $5
                 WHERE local_id = $1",
            )
            .bind(&local_id)
            .bind(&title)
            .bind(to_json(&labels_val)?)
            .bind(project_id.as_deref())
            .bind(&now)
            .bind(req.title.is_some())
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
        self.publish_hold_events(&hold_events).await;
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
        self.publish_invitation_event(&InvitationEventNotice {
            kind: "invitation_created",
            invitation_id: inv_id.clone(),
            thread: tref.clone(),
            thread_title: title.clone(),
            inviter: actor.address.as_canonical(),
            invitee: invitee.as_canonical(),
            role: role.as_str().to_owned(),
            status: "pending".to_owned(),
            expires_at: req.expires_at.clone(),
            created_at: now.clone(),
            updated_at: Some(now.clone()),
        });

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
                        invitee_account_id, invitee_address, role, status, expires_at, created_at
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
                        invitee_account_id, invitee_address, role, status, expires_at, created_at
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
        let invitee_str: String = row.try_get("invitee_address")?;
        let expires_at_val: Option<String> = row.try_get("expires_at")?;
        let created_at_str: String = row.try_get("created_at")?;
        if inv_site != actor.address.site || Some(inv_acc.as_str()) != actor.address.discriminator_id() {
            return Err(FedError::Forbidden("Only the invitee may decide".into()));
        }
        let title: String = row.try_get("thread_title")?;
        let inviter_str: String = row.try_get("inviter_address")?;
        let role_str: String = row.try_get("role")?;
        if let Some(ref exp_str) = expires_at_val
            && let Ok(exp_dt) = chrono::DateTime::parse_from_rfc3339(exp_str)
            && exp_dt.with_timezone(&Utc) <= Utc::now()
        {
            let exp_now = now_iso();
            sqlx::query(
                "UPDATE thread_invitations SET status = 'expired', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND invitation_id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(invitation_id)
            .bind(&exp_now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            self.publish_invitation_event(&InvitationEventNotice {
                kind: "invitation_updated",
                invitation_id: invitation_id.to_owned(),
                thread: tref,
                thread_title: title,
                inviter: inviter_str,
                invitee: invitee_str,
                role: role_str,
                status: "expired".to_owned(),
                expires_at: expires_at_val,
                created_at: created_at_str,
                updated_at: Some(exp_now),
            });
            return Err(FedError::conflict("Invitation has expired"));
        }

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
                self.publish_invitation_event(&InvitationEventNotice {
                    kind: "invitation_updated",
                    invitation_id: invitation_id.to_owned(),
                    thread: tref,
                    thread_title: title,
                    inviter: inviter_str,
                    invitee: invitee_str,
                    role: role_str,
                    status: "declined".to_owned(),
                    expires_at: expires_at_val,
                    created_at: created_at_str,
                    updated_at: Some(now),
                });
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
            self.publish_invitation_event(&InvitationEventNotice {
                kind: "invitation_updated",
                invitation_id: invitation_id.to_owned(),
                thread: tref,
                thread_title: title,
                inviter: inviter_str,
                invitee: invitee_str,
                role: role_str,
                status: "accepted".to_owned(),
                expires_at: expires_at_val,
                created_at: created_at_str,
                updated_at: Some(now),
            });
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
            self.publish_invitation_event(&InvitationEventNotice {
                kind: "invitation_updated",
                invitation_id: invitation_id.to_owned(),
                thread: tref.clone(),
                thread_title: title,
                inviter: inviter_str,
                invitee: invitee_str,
                role: role_str,
                status: "accepted".to_owned(),
                expires_at: expires_at_val,
                created_at: created_at_str,
                updated_at: Some(now),
            });
            return Ok(json!({
                "invitationId": invitation_id,
                "status": "accepted",
                "membershipId": membership_id,
                "threadLocalId": local_id,
                "homeSite": tref.home_site,
                "threadId": tref.thread_id,
            }));
        }

        self.publish_invitation_event(&InvitationEventNotice {
            kind: "invitation_updated",
            invitation_id: invitation_id.to_owned(),
            thread: tref,
            thread_title: title,
            inviter: inviter_str,
            invitee: invitee_str,
            role: role_str,
            status: "declined".to_owned(),
            expires_at: expires_at_val,
            created_at: created_at_str,
            updated_at: Some(now),
        });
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

    /// Studio's Site Console includes mirrored services for discovery, even when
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
             FROM site_resources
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

        // Include active unmaterialized reservations so Studio autocomplete/roster/editing works seamlessly.
        let rrows = sqlx::query(
            "SELECT r.*, t.local_id, t.iid, t.title
             FROM thread_agent_reservations r
             LEFT JOIN threads t
               ON t.site_id = r.site_id AND t.home_site = r.home_site AND t.thread_id = r.thread_id
             WHERE r.site_id = $1
               AND r.status IN ('reserved', 'pending_approval', 'provisioning')
               AND ($2 IS NULL OR lower(r.address) = lower($2))
             ORDER BY lower(r.name)",
        )
        .bind(self.site_id())
        .bind(address)
        .fetch_all(self.db.pool())
        .await?;
        for r in rrows {
            let tref = ThreadRef { home_site: r.get("home_site"), thread_id: r.get("thread_id") };
            let role = self.get_actor_thread_role_pool(&tref, actor).await?;
            let creator: String = r.get("requester_address");
            let is_creator = Address::from_str(&creator).ok().is_some_and(|a| same_account_id(&a, &actor.address))
                || creator.eq_ignore_ascii_case(&actor.address.as_canonical());
            if !is_admin && !is_creator && role.is_none() {
                continue;
            }
            let name: String = r.get("name");
            let display_name: String = r.get("display_name");
            let target_site: String = r.get("target_site");
            let can_manage = actor.is_human && (is_admin || is_creator || role.is_some_and(|(_, r)| r.can_admin()));
            identities.push(json!({
                "address": r.get::<String, _>("address"),
                "name": name,
                "displayName": if display_name.is_empty() { name } else { display_name },
                "kind": "agent",
                "site": target_site,
                "status": "reserved",
                "reserved": true,
                "reservationId": r.get::<String, _>("id"),
                "reservationStatus": r.get::<String, _>("status"),
                "harness": r.get::<String, _>("harness"),
                "workerAddress": r.get::<String, _>("worker_address"),
                "model": r.get::<String, _>("model"),
                "reasoningEffort": r.get::<Option<String>, _>("reasoning_effort").unwrap_or_default(),
                "sandboxMode": r.get::<String, _>("sandbox_mode"),
                "accountSlotId": r.get::<String, _>("account_slot_id"),
                "homeSite": tref.home_site,
                "threadId": tref.thread_id,
                "originThreadId": r.get::<Option<String>, _>("local_id"),
                "originThreadIid": r.get::<Option<i64>, _>("iid"),
                "originThreadTitle": r.get::<Option<String>, _>("title"),
                "creator": creator,
                "archived": false,
                "canManage": can_manage,
                "canRename": can_manage && tref.home_site == self.site_id(),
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

    pub async fn reserve_agent_for_thread(
        &self,
        requester: &Actor,
        thread: &ThreadRef,
        triggered_by_seq: Option<i64>,
        source_wake_id: Option<String>,
        source_hop_depth: u32,
        read_only: bool,
        idempotency_key: Option<&str>,
        req: ReserveAgentReq,
    ) -> FedResult<Value> {
        if read_only {
            return Err(FedError::with_code(
                403,
                "spawn_forbidden",
                "Agent spawn reservations are forbidden from read-only or side-query attempts",
                None,
            ));
        }

        // Check idempotency key before applying defaults.
        let req_hash = sha256_hex(to_json(&req)?.as_bytes());
        if let Some(ikey) = idempotency_key {
            let existing = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = 'agent-spawn'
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
                        "Idempotency-Key reused with different spawn parameters",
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

        let agent_id = new_uuid_v4();
        let name = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => validate_agent_name(n)?,
            None => format!("{}-{}", chosen.harness, &agent_id.simple().to_string()[..6]),
        };
        let display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&name)
            .to_owned();
        let res_addr = Address::with_id(&name, &agent_id, &chosen.site)
            .map_err(|e| FedError::with_code(400, "invalid_name", e.to_string(), None))?;
        let res_id = format!("res-{}", &new_uuid_v4().simple().to_string()[..10]);
        let handle = format!("@{}", res_addr.as_canonical());
        let now = now_iso();
        let resp = json!({
            "id": res_id,
            "status": "reserved",
            "agentId": agent_id.hyphenated().to_string(),
            "address": res_addr.as_canonical(),
            "handle": handle,
            "name": name,
            "displayName": display_name,
            "workerAddress": chosen.address,
            "site": chosen.site,
            "harness": chosen.harness,
            "model": model_id,
            "reasoningEffort": effort,
            "sandboxMode": sandbox_mode,
            "reason": req.reason.as_deref().unwrap_or(""),
            "reserved": true,
        });

        let mut wtx = self.db.begin_write().await?;
        if let Some(ikey) = idempotency_key {
            if let Some(row) = sqlx::query(
                "SELECT intent_hash, response_json FROM idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND route = 'agent-spawn'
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
                        "Idempotency-Key reused with different spawn parameters",
                        None,
                    ));
                }
                let cached = parse_json(&row.try_get::<String, _>("response_json")?)?;
                wtx.commit().await?;
                return Ok(cached);
            }
        }

        if thread.home_site != self.site_id() {
            let op_id = new_uuid_v4();
            let mid_opt = self
                .get_actor_thread_role_tx(&mut *wtx, thread, requester)
                .await?
                .map(|(m, _)| m);
            let Some(mid_str) = mid_opt else {
                return Err(FedError::Forbidden(
                    "Active thread membership required to reserve an agent".into(),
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
                kind: "reserve_agent".into(),
                issued_at: Utc::now(),
                body: json!({
                    "reservation_id": res_id,
                    "agent_id": agent_id.hyphenated().to_string(),
                    "address": res_addr.as_canonical(),
                    "name": name,
                    "display_name": display_name,
                    "worker_address": chosen.address,
                    "target_site": chosen.site,
                    "harness": chosen.harness,
                    "model": model_id,
                    "reasoning_effort": effort,
                    "sandbox_mode": sandbox_mode,
                    "reason": req.reason.as_deref().unwrap_or(""),
                    "triggered_by_seq": triggered_by_seq,
                    "source_wake_id": source_wake_id,
                    "source_hop_depth": source_hop_depth,
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *wtx, "/threads/submit", op).await?;
            wtx.commit().await?;
            self.require_peer_supports_v3(&thread.home_site).await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "rejected" {
                let code = receipt
                    .payload
                    .result
                    .get("code")
                    .and_then(Value::as_str)
                    .unwrap_or("reservation_rejected");
                let msg = receipt
                    .payload
                    .result
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Home rejected agent reservation");
                let http_status = match code {
                    "name_taken" | "reservation_limit_exceeded" | "thread_closed" => 409,
                    "invalid_name" | "invalid_worker" => 400,
                    _ => 409,
                };
                return Err(FedError::with_code(http_status, code, msg, None));
            }
            if receipt.payload.status == "committed" {
                let _ = self.sync_remote_thread(thread).await;
            }
            if let Some(ikey) = idempotency_key {
                let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
                let mut ktx = self.db.begin_write().await?;
                sqlx::query(
                    "INSERT OR REPLACE INTO idempotency_keys (
                        site_id, actor_key, route, home_site, thread_id, idempotency_key,
                        intent_hash, peer_operation_id, status_code, response_json, expires_at
                     ) VALUES ($1, $2, 'agent-spawn', $3, $4, $5, $6, $7, 201, $8, $9)",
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
                .execute(&mut *ktx)
                .await?;
                ktx.commit().await?;
            }
            return Ok(resp);
        }

        // Home site: verify open thread, reservation cap, and name uniqueness.
        let tstatus: Option<String> = sqlx::query_scalar(
            "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_optional(&mut *wtx)
        .await?;
        if tstatus.as_deref() != Some("open") {
            return Err(FedError::with_code(
                409,
                "thread_closed",
                "Cannot reserve an agent in a closed thread",
                None,
            ));
        }

        let active_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .fetch_one(&mut *wtx)
        .await?;
        if active_count >= MAX_ACTIVE_RESERVATIONS_PER_THREAD {
            return Err(FedError::with_code(
                409,
                "reservation_limit_exceeded",
                format!("Thread already has {MAX_ACTIVE_RESERVATIONS_PER_THREAD} active agent reservations"),
                None,
            ));
        }

        let local_target = chosen.site.eq_ignore_ascii_case(self.site_id());
        self.ensure_reservation_name_available_tx(&mut *wtx, thread, &name, local_target, None)
            .await?;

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
            "INSERT INTO thread_agent_reservations (
                id, site_id, home_site, thread_id, agent_id, address, name, display_name,
                worker_address, target_site, harness, model, reasoning_effort, sandbox_mode,
                account_slot_id, trigger_policy, reason, requester_address,
                requester_membership_id, requester_is_human, triggered_by_seq, source_wake_id,
                source_hop_depth, status, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, 'mention', $16, $17, $18, $19, $20, $21, $22, 'reserved', $23, $23)",
        )
        .bind(&res_id)
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(agent_id.hyphenated().to_string())
        .bind(res_addr.as_canonical())
        .bind(&name)
        .bind(&display_name)
        .bind(&chosen.address)
        .bind(&chosen.site)
        .bind(&chosen.harness)
        .bind(model_id)
        .bind(effort.as_deref())
        .bind(sandbox_mode)
        .bind(req.account_slot_id.as_deref().unwrap_or(""))
        .bind(req.reason.as_deref().unwrap_or(""))
        .bind(requester.address.as_canonical())
        .bind(req_membership_id.as_deref())
        .bind(if requester.is_human { 1 } else { 0 })
        .bind(triggered_by_seq)
        .bind(source_wake_id.as_deref())
        .bind(source_hop_depth as i64)
        .bind(&now)
        .execute(&mut *wtx)
        .await?;

        if let Some(eff) = self.build_reservation_effect_tx(&mut *wtx, thread, &res_id).await? {
            self.append_home_revision_tx(&mut *wtx, thread, vec![eff], &[])
                .await?;
        }

        if let Some(ikey) = idempotency_key {
            let exp = dt_to_ms(Utc::now()) + 24 * 3600 * 1000;
            sqlx::query(
                "INSERT INTO idempotency_keys (
                    site_id, actor_key, route, home_site, thread_id, idempotency_key,
                    intent_hash, status_code, response_json, expires_at
                 ) VALUES ($1, $2, 'agent-spawn', $3, $4, $5, $6, 201, $7, $8)",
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

    pub(crate) async fn ensure_reservation_name_available_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        name: &str,
        check_local_accounts: bool,
        exclude_res_id: Option<&str>,
    ) -> FedResult<()> {
        let res_taken: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(name) = lower($4)
               AND status IN ('reserved', 'pending_approval', 'provisioning')
               AND ($5 IS NULL OR id != $5)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(name)
        .bind(exclude_res_id)
        .fetch_one(&mut *tx)
        .await?;
        if res_taken > 0 {
            return Err(FedError::with_code(
                409,
                "name_taken",
                format!("Name '{name}' is already reserved in this thread"),
                None,
            ));
        }
        if check_local_accounts {
            let taken: i64 = sqlx::query_scalar(
                "SELECT (SELECT COUNT(*) FROM users WHERE site_id = $1 AND lower(name) = lower($2))
                      + (SELECT COUNT(*) FROM agents WHERE site_id = $1 AND lower(name) = lower($2))",
            )
            .bind(self.site_id())
            .bind(name)
            .fetch_one(&mut *tx)
            .await?;
            if taken > 0 {
                return Err(FedError::with_code(
                    409,
                    "name_taken",
                    format!("Name '{name}' is already taken"),
                    None,
                ));
            }
        }
        Ok(())
    }

    /// Insert a thread-local namespace reservation for a human admin (`spawn_direct_agent` / `create_thread`).
    /// Does NOT insert into `agents` or `thread_memberships` until first mention!
    pub(crate) async fn insert_human_reservation_tx(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        tref: &ThreadRef,
        actor: &Actor,
        prepared: &crate::federation::studio_extras::PreparedDirectSpawn,
        append_revision: bool,
    ) -> FedResult<Value> {
        let active_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut **tx)
        .await?;
        if active_count >= MAX_ACTIVE_RESERVATIONS_PER_THREAD {
            return Err(FedError::with_code(
                409,
                "reservation_limit_exceeded",
                format!("Thread already has {MAX_ACTIVE_RESERVATIONS_PER_THREAD} active agent reservations"),
                None,
            ));
        }

        let parsed_worker_addr = Address::from_str(&prepared.worker_addr)?;
        let selected_slot = self
            .select_or_validate_slot_for_spawn_tx(
                tx,
                &actor.address,
                None,
                &parsed_worker_addr,
                &prepared.harness,
                prepared.account_slot_id.as_deref(),
                false,
                Utc::now(),
            )
            .await?;
        let bound_slot_id = selected_slot
            .as_ref()
            .map(|s| s.slot_id.clone())
            .or_else(|| {
                prepared
                    .account_slot_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_default();

        self.ensure_reservation_name_available_tx(&mut **tx, tref, &prepared.name, true, None)
            .await?;

        let addr = Address::with_id(&prepared.name, &prepared.agent_id, self.site_id())?;
        let res_id = format!("res-{}", &new_uuid_v4().simple().to_string()[..10]);
        let now = now_iso();
        let effort_opt = (!prepared.reasoning_effort.trim().is_empty())
            .then(|| prepared.reasoning_effort.trim().to_owned());

        let req_membership_id: Option<String> = sqlx::query_scalar(
            "SELECT membership_id FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND LOWER(member_address) = LOWER($4) AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(actor.address.as_canonical())
        .fetch_optional(&mut **tx)
        .await?;

        sqlx::query(
            "INSERT INTO thread_agent_reservations (
                id, site_id, home_site, thread_id, agent_id, address, name, display_name,
                worker_address, target_site, harness, model, reasoning_effort, sandbox_mode,
                account_slot_id, trigger_policy, reason, requester_address,
                requester_membership_id, requester_is_human, source_hop_depth, status,
                created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, 'mention', '', $16, $17, 1, 0, 'reserved', $18, $18)",
        )
        .bind(&res_id)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(prepared.agent_id.hyphenated().to_string())
        .bind(addr.as_canonical())
        .bind(&prepared.name)
        .bind(&prepared.display_name)
        .bind(&prepared.worker_addr)
        .bind(self.site_id())
        .bind(&prepared.harness)
        .bind(&prepared.model)
        .bind(effort_opt.as_deref())
        .bind(&prepared.sandbox)
        .bind(&bound_slot_id)
        .bind(actor.address.as_canonical())
        .bind(req_membership_id.as_deref())
        .bind(&now)
        .execute(&mut **tx)
        .await?;

        if append_revision && tref.home_site == self.site_id() {
            if let Some(eff) = self.build_reservation_effect_tx(&mut **tx, tref, &res_id).await? {
                self.append_home_revision_tx(&mut **tx, tref, vec![eff], &[])
                    .await?;
            }
        }

        Ok(json!({
            "id": res_id,
            "reservationId": res_id,
            "address": addr.as_canonical(),
            "handle": format!("@{}", addr.as_canonical()),
            "site": self.site_id(),
            "kind": "agent",
            "status": "reserved",
            "reserved": true,
            "archived": false,
            "creator": actor.address.as_canonical(),
            "canManage": true,
            "canRename": true,
            "originThreadId": tref.thread_id,
            "name": prepared.name,
            "displayName": prepared.display_name,
            "harness": prepared.harness,
            "workerAddress": prepared.worker_addr,
            "model": prepared.model,
            "reasoningEffort": prepared.reasoning_effort,
            "sandboxMode": prepared.sandbox,
            "accountSlotId": if bound_slot_id.is_empty() { Value::Null } else { Value::String(bound_slot_id) },
            "homeSite": tref.home_site,
            "threadId": tref.thread_id,
            "membershipId": Value::Null,
        }))
    }

    /// Atomically materialize a local reservation into `agents` (empty `session_id`) and
    /// `thread_memberships` (`active = 1`). Optionally applies reviewer overrides while keeping
    /// the exact immutable `agent_id` UUID.
    pub(crate) async fn materialize_local_reservation_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        res: &ActiveReservationRow,
        overrides: Option<(Option<&str>, Option<&str>, Option<&str>, Option<&str>)>, // (name, model, effort, sandbox_mode)
    ) -> FedResult<(String, Address, Vec<RevisionEffect>)> {
        let final_name = match overrides.and_then(|o| o.0).map(str::trim).filter(|s| !s.is_empty()) {
            Some(n) => validate_agent_name(n)?,
            None => res.name.clone(),
        };
        let final_display_name = if final_name != res.name && res.display_name == res.name {
            final_name.clone()
        } else if res.display_name.is_empty() {
            final_name.clone()
        } else {
            res.display_name.clone()
        };
        let final_model = overrides
            .and_then(|o| o.1)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&res.model)
            .to_owned();
        let final_effort = match overrides.and_then(|o| o.2) {
            Some(raw) => raw.trim().to_owned(),
            None => res.reasoning_effort.as_deref().unwrap_or("").trim().to_owned(),
        };
        let final_sandbox = overrides
            .and_then(|o| o.3)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&res.sandbox_mode)
            .to_owned();

        let agent_uuid = Uuid::parse_str(&res.agent_id)
            .map_err(|_| FedError::Internal(anyhow::anyhow!("Invalid reservation agent_id '{}'", res.agent_id)))?;
        let final_addr = Address::with_id(&final_name, &agent_uuid, self.site_id())?;
        let taken: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM users WHERE site_id = $1 AND lower(name) = lower($2))
                  + (SELECT COUNT(*) FROM agents WHERE site_id = $1 AND lower(name) = lower($2))",
        )
        .bind(self.site_id())
        .bind(&final_name)
        .fetch_one(&mut *tx)
        .await?;
        if taken > 0 {
            return Err(FedError::with_code(
                409,
                "name_taken",
                format!("Name '{final_name}' is already taken"),
                None,
            ));
        }

        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        let binding = to_json(&json!({
            "session_id": "",
            "harness": res.harness,
            "worker_id": "",
            "permission": final_sandbox,
        }))?;

        sqlx::query(
            "INSERT INTO agents (
                address, site_id, agent_id, name, display_name, home_site, thread_id,
                worker_address, harness, model, reasoning_effort, sandbox_mode,
                permission_policy_version, permission_updated_at, creator_address,
                account_slot_id, provision_request_id, harness_binding_json,
                archived, retired, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, 1, $13, $14, $15, $16, $17, 0, 0, $18, $18)",
        )
        .bind(final_addr.as_canonical())
        .bind(self.site_id())
        .bind(&res.agent_id)
        .bind(&final_name)
        .bind(&final_display_name)
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&res.worker_address)
        .bind(&res.harness)
        .bind(&final_model)
        .bind(&final_effort)
        .bind(&final_sandbox)
        .bind(now_ms)
        .bind(&res.requester_address)
        .bind(&res.account_slot_id)
        .bind(&res.id)
        .bind(&binding)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let mid = new_uuid_v4().to_string();
        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'agent', 'talk', $8, 1, 0, $9, $9)",
        )
        .bind(&mid)
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(final_addr.as_canonical())
        .bind(self.site_id())
        .bind(&res.agent_id)
        .bind(&res.trigger_policy)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let _ = crate::federation::workspace_fs::ensure_thread_workspace_tx(&mut *tx, self.site_id(), thread).await?;

        sqlx::query(
            "UPDATE thread_agent_reservations
             SET status = 'materialized', name = $5, display_name = $6, address = $7,
                 model = $8, reasoning_effort = NULLIF($9, ''), sandbox_mode = $10,
                 materialized_membership_id = $11, updated_at = $12
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&res.id)
        .bind(&final_name)
        .bind(&final_display_name)
        .bind(final_addr.as_canonical())
        .bind(&final_model)
        .bind(&final_effort)
        .bind(&final_sandbox)
        .bind(&mid)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        // Rebind any existing wakes/runs for this reservation to the new membership & address.
        sqlx::query(
            "UPDATE thread_wakes SET target_membership_id = $5, target_address = $6, updated_at = $7
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&res.id)
        .bind(&mid)
        .bind(final_addr.as_canonical())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE thread_runs SET membership_id = $5, agent = $6
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND wake_id IN (SELECT wake_id FROM thread_wakes WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&res.id)
        .bind(&mid)
        .bind(final_addr.as_canonical())
        .execute(&mut *tx)
        .await?;

        let mut effects = vec![RevisionEffect {
            collection: "memberships".into(),
            key: mid.clone(),
            value: json!({
                "membership_id": mid,
                "member_address": final_addr.as_canonical(),
                "member_site": self.site_id(),
                "member_account_id": res.agent_id,
                "member_kind": "agent",
                "role": "talk",
                "trigger_policy": res.trigger_policy,
                "active": true,
                "admitted_revision": 0,
                "revoked_revision": null,
                "created_at": now,
                "updated_at": now,
            }),
        }];
        if let Some(reff) = self.build_reservation_effect_tx(&mut *tx, thread, &res.id).await? {
            effects.push(reff);
        }
        Ok((mid, final_addr, effects))
    }

    /// Complete a remote `/threads/provision` receipt on the home site inside `tx`.
    pub(crate) async fn complete_remote_provision_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        reservation_id: &str,
        committed: bool,
        result: &Value,
    ) -> FedResult<()> {
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        let Some(rr) = sqlx::query(
            "SELECT * FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(reservation_id)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(());
        };
        let status: String = rr.try_get("status")?;
        if status != "provisioning" {
            return Ok(());
        }

        if !committed {
            let reason = result
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Remote provisioning failed");
            sqlx::query(
                "UPDATE thread_agent_reservations
                 SET status = 'failed', decision_note = $5, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(reservation_id)
            .bind(reason)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_wakes SET status = 'failed', final_summary = $5, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4
                   AND status IN ('waiting', 'held')",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(reservation_id)
            .bind(reason)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_runs SET status = 'failed', summary = $5, finished_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND wake_id IN (SELECT wake_id FROM thread_wakes WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4)
                   AND status IN ('waiting', 'held')",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(reservation_id)
            .bind(reason)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, thread, reservation_id).await? {
                self.append_home_revision_tx(&mut *tx, thread, vec![eff], &[])
                    .await?;
            }
            return Ok(());
        }

        let spawned_addr_str = result
            .get("agent_address")
            .and_then(Value::as_str)
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Provision receipt missing agent_address")))?;
        let spawned_addr = Address::from_str(spawned_addr_str)?;
        let spawned_id = spawned_addr
            .discriminator_id()
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Provisioned address missing account ID")))?;
        let trigger_policy: String = rr.try_get("trigger_policy")?;
        let mid = new_uuid_v4().to_string();

        sqlx::query(
            "INSERT INTO thread_memberships (
                membership_id, site_id, home_site, thread_id, member_address,
                member_site, member_account_id, member_kind, role, trigger_policy,
                active, admitted_revision, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'agent', 'talk', $8, 1, 0, $9, $9)",
        )
        .bind(&mid)
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(spawned_addr.as_canonical())
        .bind(&spawned_addr.site)
        .bind(spawned_id)
        .bind(&trigger_policy)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE thread_agent_reservations
             SET status = 'materialized', address = $5, materialized_membership_id = $6, updated_at = $7
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(reservation_id)
        .bind(spawned_addr.as_canonical())
        .bind(&mid)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE thread_wakes SET target_membership_id = $5, target_address = $6, updated_at = $7
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(reservation_id)
        .bind(&mid)
        .bind(spawned_addr.as_canonical())
        .bind(now_ms)
        .execute(&mut *tx)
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
                "trigger_policy": trigger_policy,
                "active": true,
                "admitted_revision": 0,
                "revoked_revision": null,
                "created_at": now,
                "updated_at": now,
            }),
        }];
        if let Some(reff) = self.build_reservation_effect_tx(&mut *tx, thread, reservation_id).await? {
            effects.push(reff);
        }
        let change = self
            .append_home_revision_tx(&mut *tx, thread, effects, &[spawned_addr.site.clone()])
            .await?;

        // Deliver waiting wakes referencing this reservation to the remote executing site now that membership exists.
        let waiting_wakes = sqlx::query(
            "SELECT wake_id, trigger_post_seq, requester_address, hop_depth
             FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND reservation_id = $4 AND status = 'waiting'",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(reservation_id)
        .fetch_all(&mut *tx)
        .await?;
        for wr in waiting_wakes {
            let wid_str: String = wr.try_get("wake_id")?;
            let trig_seq: Option<i64> = wr.try_get("trigger_post_seq")?;
            let req_addr: String = wr.try_get("requester_address")?;
            let hop: i64 = wr.try_get("hop_depth")?;
            sqlx::query(
                "UPDATE thread_wakes SET min_revision = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&wid_str)
            .bind(change.revision as i64)
            .execute(&mut *tx)
            .await?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: spawned_addr.site.clone(),
                thread: thread.clone(),
                actor: None,
                membership_id: None,
                kind: "wake".into(),
                issued_at: Utc::now(),
                body: json!({
                    "wake_id": wid_str,
                    "target_membership_id": mid,
                    "target_address": spawned_addr.as_canonical(),
                    "trigger_post_seq": trig_seq,
                    "min_revision": change.revision,
                    "wake_mode": "thread_wake",
                    "requester_address": req_addr,
                    "hop_depth": hop,
                }),
            };
            let _ = self.enqueue_peer_op_tx(&mut *tx, "/threads/wake", op).await?;
        }
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Bootstrap & Personal Views
    // -----------------------------------------------------------------------

    pub async fn get_studio_bootstrap(&self, actor: &Actor) -> FedResult<Value> {
        // Sample SSE cursor BEFORE reading DB state so concurrent events are replayed without gaps (Finding 13).
        let boot_id = self.boot_id().to_string();
        let current_seq = self.current_studio_event_seq();

        let threads = self.list_studio_threads(actor).await?;
        let holds = self.list_execution_holds(actor, Some("pending")).await?;
        let gate_policy = self.get_gate_policy().await?;
        let invitations = self.list_invitations_for_actor(actor).await?;
        let is_admin = self.is_site_admin_async(actor).await.unwrap_or(false);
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
             FROM peer_sites d LEFT JOIN site_pins p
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
        .unwrap_or_else(|| json!({ "theme": "auto", "locale": "auto", "editorWordWrap": false, "compareSideBySide": true }));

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
            "SELECT id, title, prompt, project_id, summary_agent, updated_at, spawn_agent_json, repositories_json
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
                let repos_raw: String = r.get(7);
                let repositories: Value = parse_json(&repos_raw).unwrap_or_else(|_| json!([]));
                Ok(json!({
                    "id": r.get::<String, _>(0),
                    "title": r.get::<String, _>(1),
                    "prompt": r.get::<String, _>(2),
                    "projectId": r.get::<Option<String>, _>(3),
                    "summaryAgent": r.get::<Option<String>, _>(4),
                    "updatedAt": r.get::<String, _>(5),
                    "repositories": repositories,
                    "spawnAgent": r.get::<Option<&str>, _>(6).map(parse_json).transpose()?,
                }))
            })
            .collect::<FedResult<_>>()?;

        let (accounts, teams, cronjobs, secrets, git_clone_history, shares, history) = tokio::try_join!(
            self.list_worker_account_slots(actor),
            self.list_studio_teams(actor),
            self.list_cronjobs(actor),
            self.list_user_secrets(actor),
            self.list_user_git_history(actor),
            self.list_resource_shares(actor),
            self.list_approval_history(actor),
        )?;
        Ok(json!({
            "workerAccounts": accounts,
            "teams": teams,
            "cronjobs": cronjobs,
            "secrets": secrets,
            "gitCloneHistory": git_clone_history,
            "resourceShares": shares,
            "approvalHistory": history,
            "bootId": boot_id,
            "studioBanner": self.config.studio_banner,
            "currentSeq": current_seq,
            "eventSeq": current_seq,
            "siteId": self.site_id(),
            "viewer": actor.address.as_canonical(),
            "isSiteAdmin": is_admin,
            "peeringEnabled": self.config.spiffe_svid.is_some(),
            "previewsConfigured": self.config.previews_configured_hint,
            "aigisOrigin": self.effective_aigis_origin(),
            "babylonOrigin": self.effective_babylon_origin(),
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
