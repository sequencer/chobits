//! Misakas Studio backend data & execution service.
//!
//! Owns collaborative projects, ACLs, project wikis, threads, posts, unread/mention receipts,
//! participant subscriptions, agent spawn/archive lifecycle, mail gate holds, resource shares,
//! approval history, user preferences, virtual directories, and thread drafts backed by `sql/003_studio_backend.sql`.

use crate::federation::FederationEngine;
use crate::federation::blobs::guess_media_type;
use crate::federation::db::{ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::gate::{HoldDecisionAction, HoldDecisionRequest};
use crate::federation::mail::SubmitMessageRequest;
use crate::federation::peering::{OutboundResourceDecision, is_valid_share_policy};
use crate::federation::types::{
    Actor, Address, AttachmentManifest, CorrespondentKind, FedError, FedResult, MessageKind,
    Payload, SenderState,
};
use crate::federation::worker_api::{
    CancelTurnRequest, CompactConversationRequest, CompactConversationResponse, SteerTurnRequest,
};
use crate::supervisor::WorkerSupervisorSnapshot;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::str::FromStr;
use std::time::Duration;
use uuid::Uuid;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn short_hex(len: usize) -> String {
    let raw = Uuid::new_v4().simple().to_string();
    raw.chars().take(len).collect()
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn normalize_trigger_policy(raw: Option<String>) -> Option<String> {
    raw.map(|p| match p.trim() {
        "auto" | "free" => "free".to_owned(),
        "mention" | "" => "mention".to_owned(),
        other => other.to_owned(),
    })
}

// ============================================================================
// Public DTOs (camelCase JSON matching `studio/src/types/models.ts`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserPreferencesDto {
    pub theme: String,
    pub locale: String,
    pub editor_word_wrap: bool,
    pub compare_side_by_side: bool,
}

impl Default for UserPreferencesDto {
    fn default() -> Self {
        Self {
            theme: "light".into(),
            locale: "zh-CN".into(),
            editor_word_wrap: false,
            compare_side_by_side: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioSiteDto {
    pub id: String,
    pub label: String,
    pub trust_domain: String,
    pub subnet: String,
    pub transport: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentThreadRefDto {
    pub id: String,
    pub iid: i64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioIdentityDto {
    pub address: String,
    pub name: String,
    pub site: String,
    pub kind: String,
    pub display_name: String,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worker_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator: Option<String>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_iid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_thread_title: Option<String>,
    #[serde(default)]
    pub working_threads: Vec<AgentThreadRefDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerResourceDto {
    pub id: String,
    pub address: String,
    pub name: String,
    pub site: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    pub status: String,
    pub description: String,
    #[serde(default)]
    pub owners: Vec<String>,
    #[serde(default)]
    pub sharable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalHistoryItemDto {
    pub id: String,
    pub hold_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_iid: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_title: Option<String>,
    pub resource_address: String,
    pub requester_address: String,
    pub approver_address: String,
    pub decision: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_applied: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectMemberDto {
    pub address: String,
    pub permission: String,
    pub added_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDto {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: String,
    pub creator: String,
    pub created_at: String,
    pub members: Vec<ProjectMemberDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectWikiPageDto {
    pub slug: String,
    pub group: String,
    pub title: String,
    pub body: String,
    pub updated_at: String,
    pub updated_by: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachmentDto {
    pub name: String,
    pub uri: String,
    pub path: String,
    pub size: String,
    pub kind: String,
    pub is_text: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunToolEventDto {
    pub time: String,
    pub kind: String,
    pub label: String,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunUsageMetricsDto {
    pub input_tokens: u64,
    pub cached_input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub context_used_tokens: u64,
    pub context_limit_tokens: u64,
    pub cost_usd: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tokens_per_sec: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadPostItemDto {
    pub id: String,
    pub seq: i64,
    pub author: String,
    pub created_at: String,
    pub in_reply_to: Option<i64>,
    pub body: String,
    pub mentions: Vec<String>,
    pub attachments: Vec<AttachmentDto>,
    pub triggered_runs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unread_for: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unhandled_mention_for: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadEventItemDto {
    pub id: String,
    pub created_at: String,
    pub actor: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadRunItemDto {
    pub id: String,
    pub run_id: String,
    pub agent: String,
    pub triggered_by_seq: i64,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_stage: Option<String>,
    pub started_at: String,
    pub duration: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_preview: Option<String>,
    pub events: Vec<RunToolEventDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub produced_post_seq: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<RunUsageMetricsDto>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ThreadTimelineItemDto {
    Post(ThreadPostItemDto),
    Event(ThreadEventItemDto),
    Run(ThreadRunItemDto),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParticipantSubscriptionDto {
    pub address: String,
    pub subscribed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_policy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadDto {
    pub id: String,
    pub iid: i64,
    pub project_id: Option<String>,
    pub host_site: String,
    pub title: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_by: Option<String>,
    pub starter: String,
    pub created_at: String,
    pub updated_at: String,
    pub labels: Vec<String>,
    pub summary_agent: Option<String>,
    pub summary: String,
    pub summary_updated_at: Option<String>,
    pub participants: Vec<ParticipantSubscriptionDto>,
    pub items: Vec<ThreadTimelineItemDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailGateHoldDto {
    pub id: String,
    pub thread_id: String,
    pub triggered_by_seq: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    pub direction: String,
    pub message_id: String,
    pub sender: String,
    pub sender_harness: String,
    pub sender_site: String,
    pub recipient: String,
    pub recipient_harness: String,
    pub recipient_site: String,
    pub scope: String,
    pub payload_preview: String,
    pub attachment_paths: Vec<String>,
    pub revision: i32,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
    pub reason: String,
    pub status: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decided_at: Option<String>,
    #[serde(default)]
    pub approvers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PausedSenderPolicyDto {
    pub paused: bool,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MailGatePolicyDto {
    pub gate_cross_harness: bool,
    pub gate_cross_site: bool,
    pub paused_senders: BTreeMap<String, PausedSenderPolicyDto>,
    pub inbound_hold_targets: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VirtualThreadDirectoryDto {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewThreadDraftDto {
    pub id: String,
    pub title: String,
    pub prompt: String,
    pub project_id: Option<String>,
    pub summary_agent: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioBootstrapDto {
    pub viewer: String,
    pub deployment_mode: String,
    pub is_site_admin: bool,
    pub preferences: UserPreferencesDto,
    pub sites: Vec<StudioSiteDto>,
    pub identities: Vec<StudioIdentityDto>,
    pub worker_resources: Vec<WorkerResourceDto>,
    pub projects: Vec<ProjectDto>,
    pub threads: Vec<ThreadDto>,
    #[serde(rename = "wikiByProject", alias = "wikisByProject")]
    pub wikis_by_project: BTreeMap<String, Vec<ProjectWikiPageDto>>,
    #[serde(rename = "userPinnedThreads", alias = "userPinnedIds")]
    pub user_pinned_ids: Vec<String>,
    #[serde(default, rename = "userArchivedThreads", alias = "userArchivedIds")]
    pub user_archived_ids: Vec<String>,
    pub user_virtual_dirs: Vec<VirtualThreadDirectoryDto>,
    pub user_thread_dirs: BTreeMap<String, String>,
    pub user_thread_drafts: Vec<NewThreadDraftDto>,
    pub mail_holds: Vec<MailGateHoldDto>,
    pub mail_gate_policy: MailGatePolicyDto,
    pub resource_shares: Vec<Value>,
    pub approval_history: Vec<ApprovalHistoryItemDto>,
    pub peer_requests: Vec<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioLiveEvent {
    pub seq: i64,
    pub kind: String,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
    pub payload: serde_json::Value,
    pub emitted_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingHoldDashboardItemDto {
    pub hold: MailGateHoldDto,
    pub thread_id: String,
    pub thread_iid: i64,
    pub thread_title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnhandledMentionDashboardItemDto {
    pub thread_id: String,
    pub thread_iid: i64,
    pub thread_title: String,
    pub post: ThreadPostItemDto,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubscribedUpdateDashboardItemDto {
    pub thread_id: String,
    pub thread_iid: i64,
    pub thread_title: String,
    pub unread_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioInboxDashboardDto {
    pub pending_holds: Vec<PendingHoldDashboardItemDto>,
    pub unhandled_mentions: Vec<UnhandledMentionDashboardItemDto>,
    pub subscribed_updates: Vec<SubscribedUpdateDashboardItemDto>,
    pub actionable_count: usize,
}

// ============================================================================
// Request DTOs
// ============================================================================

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

fn map_turn_delivery_stage(run_status: &str, turn_status: Option<&str>) -> Option<String> {
    if run_status != "running" {
        return None;
    }
    match turn_status {
        Some("running") => Some("dispatched".into()),
        Some("claimed") => Some("claimed".into()),
        _ => Some("queued".into()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertMemberReq {
    pub address: String,
    pub permission: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProjectReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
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
    pub status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertWikiPageReq {
    #[serde(default)]
    pub slug: Option<String>,
    #[serde(default)]
    pub group: Option<String>,
    pub title: String,
    #[serde(default)]
    pub body: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpawnAgentReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub worker_address: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default, alias = "permission", alias = "sandbox_mode")]
    pub sandbox_mode: Option<String>,
    #[serde(default)]
    pub origin_thread_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAgentReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub worker_address: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub reasoning_effort: Option<String>,
    #[serde(default, alias = "permission", alias = "sandbox_mode")]
    pub sandbox_mode: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateThreadReq {
    #[serde(default)]
    pub title: String,
    pub prompt: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub summary_agent: Option<String>,
    #[serde(default)]
    pub labels: Vec<String>,
    #[serde(default)]
    pub spawn_agent: Option<SpawnAgentReq>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateThreadReq {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub project_id: Option<Option<String>>,
    #[serde(default)]
    pub labels: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitPostReq {
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub in_reply_to: Option<i64>,
    #[serde(default)]
    pub attachments: Vec<AttachmentDto>,
    #[serde(default)]
    pub skipped_agents: Vec<String>,
    #[serde(default)]
    pub skipped_humans: Vec<String>,
    #[serde(default)]
    pub skipped_targets: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetSummaryAgentReq {
    #[serde(default, alias = "agentAddress")]
    pub summary_agent: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateSummaryReq {
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateParticipantReq {
    #[serde(default)]
    pub address: String,
    #[serde(default)]
    pub subscribed: Option<bool>,
    #[serde(default)]
    pub trigger_policy: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVirtualDirReq {
    pub name: String,
    #[serde(default)]
    pub parent_id: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateVirtualDirReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub parent_id: Option<Option<String>>,
    #[serde(default)]
    pub collapsed: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub icon: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub color: Option<Option<String>>,
    #[serde(default)]
    pub sort_order: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertDraftReq {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub prompt: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub summary_agent: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateGatePolicyReq {
    #[serde(default)]
    pub gate_cross_harness: Option<bool>,
    #[serde(default)]
    pub gate_cross_site: Option<bool>,
    #[serde(default)]
    pub paused_senders: Option<BTreeMap<String, PausedSenderPolicyDto>>,
    #[serde(default)]
    pub inbound_hold_targets: Option<BTreeMap<String, bool>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DecideHoldReq {
    pub action: String,
    #[serde(default)]
    pub revision: Option<i32>,
    #[serde(default)]
    pub content_hash: Option<String>,
    #[serde(default)]
    pub recipients_hash: Option<String>,
    #[serde(default)]
    pub attachments_hash: Option<String>,
    #[serde(default)]
    pub grant_policy: Option<String>,
}

// ============================================================================
// Pure Domain Helpers
// ============================================================================

fn normalize_agent_permission_opt(raw: Option<&str>) -> FedResult<Option<String>> {
    let Some(trimmed) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let lower = trimmed.to_ascii_lowercase().replace('_', "-");
    match lower.as_str() {
        "default" | "inherit" => Ok(None),
        "read-only" | "readonly" | "read" | "ro" => Ok(Some("read-only".to_owned())),
        "workspace-write" | "write" | "rw" => Ok(Some("workspace-write".to_owned())),
        "full-access" | "danger-full-access" | "full" | "admin" => {
            Ok(Some("full-access".to_owned()))
        }
        _ => Err(FedError::BadRequest(format!(
            "Unsupported agent permission '{trimmed}' (expected 'read-only', 'workspace-write', or 'full-access')"
        ))),
    }
}

fn sanitize_local_part(raw: &str, fallback: &str) -> String {
    let mut clean = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            clean.push(ch);
        } else {
            clean.push('-');
        }
    }
    let trimmed = clean.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.chars().take(48).collect()
    }
}

fn sanitize_slug(raw: &str, fallback: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        fallback.to_owned()
    } else {
        trimmed.chars().take(64).collect()
    }
}

fn decode_percent_str(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (
                (bytes[i + 1] as char).to_digit(16),
                (bytes[i + 2] as char).to_digit(16),
            )
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_thread_wake_link(raw: &str) -> (Option<String>, Option<i64>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (None, None);
    }
    let (base_part, frag_part) = match trimmed.split_once('#') {
        Some((b, f)) => (b.trim(), Some(f.trim())),
        None => (trimmed, None),
    };
    let post_seq = frag_part.and_then(|frag| {
        frag.strip_prefix("post-")
            .unwrap_or(frag)
            .parse::<i64>()
            .ok()
    });
    let no_query = base_part.split('?').next().unwrap_or(base_part).trim();
    let raw_tid = if let Some(rest) = no_query.strip_prefix("misaka-thread://") {
        rest.split_once('/').map(|(_, tid)| tid).unwrap_or("")
    } else if let Some(idx) = no_query.find("/fed/v1/threads/") {
        let after = &no_query[idx + "/fed/v1/threads/".len()..];
        after.split('/').next().unwrap_or("")
    } else if let Some(idx) = no_query.find("/threads/") {
        let after = &no_query[idx + "/threads/".len()..];
        after.split('/').next().unwrap_or("")
    } else {
        no_query.trim_matches('/')
    };
    let clean_tid = decode_percent_str(raw_tid.trim_matches('/')).trim().to_owned();
    let tid_opt = if clean_tid.is_empty() {
        None
    } else {
        Some(clean_tid)
    };
    (tid_opt, post_seq)
}

fn derive_thread_title(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    if first_line.is_empty() {
        return "New Thread".into();
    }
    let mut rest = first_line;
    loop {
        let trimmed = rest.trim_start();
        if !trimmed.starts_with('@') {
            rest = trimmed;
            break;
        }
        if let Some(idx) = trimmed.find(|c: char| c.is_whitespace() || matches!(c, ',' | ':' | ';')) {
            rest = trimmed[idx..].trim_start_matches(|c: char| {
                c.is_whitespace() || matches!(c, ',' | ':' | ';')
            });
        } else {
            rest = "";
            break;
        }
    }
    let candidate = if rest.trim().is_empty() {
        first_line
    } else {
        rest.trim()
    };
    let capped: String = candidate.chars().take(68).collect();
    let trimmed = capped.trim();
    if trimmed.is_empty() {
        "New Thread".into()
    } else {
        let mut chars = trimmed.chars();
        match chars.next() {
            Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
            None => "New Thread".into(),
        }
    }
}

fn strip_markdown_code(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if input[i..].starts_with("```") {
            out.push(' ');
            i += 3;
            if let Some(end) = input[i..].find("```") {
                i += end + 3;
            } else {
                break;
            }
        } else if bytes[i] == b'`' {
            out.push(' ');
            i += 1;
            if let Some(end) = input[i..].find('`') {
                i += end + 1;
            } else {
                break;
            }
        } else {
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn is_ident_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '~')
}

fn is_name_cont_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '~')
}

fn is_valid_after_token(rest: &str, byte_len: usize) -> bool {
    if byte_len >= rest.len() {
        return true;
    }
    let tail = &rest[byte_len..];
    let Some(next) = tail.chars().next() else {
        return true;
    };
    if next == '@' || is_name_cont_char(next) {
        return false;
    }
    if next == '.'
        && let Some(after_dot) = tail[next.len_utf8()..].chars().next()
        && is_name_cont_char(after_dot)
    {
        return false;
    }
    true
}

/// Format an identity address for human-facing prose without exposing the `~<uuid>` discriminator.
fn visible_identity_addr(addr: &str) -> String {
    let trimmed = addr.trim().trim_start_matches('@');
    if let Some((local, site)) = trimmed.split_once('@') {
        let name = local.split('~').next().unwrap_or(local);
        format!("{name}@{site}")
    } else {
        trimmed.split('~').next().unwrap_or(trimmed).to_owned()
    }
}

/// Parse `@mentions` from markdown text (ignoring fenced and inline code spans).
///
/// Matches in priority order:
/// 1. Full `<name>~<uuid>@<site>` (or exact canonical address)
/// 2. `<name>@<site>` (resolved uniquely when `<name>~<uuid>@<site>` shares `<name>` and `<site>`)
/// 3. Unique bare `<name>` (only if exactly one identity matches that short name)
pub fn parse_studio_mentions(text: &str, identities: &[StudioIdentityDto]) -> Vec<String> {
    if text.is_empty() || identities.is_empty() {
        return Vec::new();
    }
    let stripped = strip_markdown_code(text);

    let mut by_address: Vec<&StudioIdentityDto> = identities.iter().collect();
    by_address.sort_by(|a, b| b.address.len().cmp(&a.address.len()));

    // Precompute `<name>@<site>` aliases sorted longest-first.
    let mut short_site_pairs: Vec<(String, &StudioIdentityDto)> = identities
        .iter()
        .map(|id| (format!("{}@{}", id.name, id.site), id))
        .collect();
    short_site_pairs.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    let mut by_name: Vec<&StudioIdentityDto> = identities.iter().collect();
    by_name.sort_by(|a, b| b.name.len().cmp(&a.name.len()));

    let mut found = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;

    while i < stripped.len() {
        let ch = stripped[i..].chars().next().unwrap();
        if ch != '@' {
            i += ch.len_utf8();
            continue;
        }
        if i > 0
            && let Some(prev) = stripped[..i].chars().next_back()
            && (prev == '@' || is_ident_char(prev))
        {
            i += 1;
            continue;
        }

        let rest = &stripped[i + 1..];
        let rest_lower = rest.to_ascii_lowercase();
        let mut matched: Option<(&StudioIdentityDto, usize)> = None;

        // 1. Exact full address `<name>~<uuid>@<site>` or `<name>@<site>`
        for id in &by_address {
            if rest.starts_with(&id.address) && is_valid_after_token(rest, id.address.len()) {
                matched = Some((id, id.address.len()));
                break;
            }
        }
        if matched.is_none() {
            for id in &by_address {
                let lower = id.address.to_ascii_lowercase();
                if rest_lower.starts_with(&lower) && is_valid_after_token(rest, id.address.len()) {
                    matched = Some((id, id.address.len()));
                    break;
                }
            }
        }

        // 2. `<name>@<site>` resolving uniquely to `<name>~<uuid>@<site>`
        if matched.is_none() {
            for (alias, _) in &short_site_pairs {
                let alias_lower = alias.to_ascii_lowercase();
                let is_match = (rest.starts_with(alias.as_str())
                    || rest_lower.starts_with(&alias_lower))
                    && is_valid_after_token(rest, alias.len());
                if is_match {
                    let exact_matches: Vec<&StudioIdentityDto> = short_site_pairs
                        .iter()
                        .filter(|(a, _)| a == alias)
                        .map(|(_, id)| *id)
                        .collect();
                    if exact_matches.len() == 1 {
                        matched = Some((exact_matches[0], alias.len()));
                    } else {
                        let ci_matches: Vec<&StudioIdentityDto> = short_site_pairs
                            .iter()
                            .filter(|(a, _)| a.eq_ignore_ascii_case(alias))
                            .map(|(_, id)| *id)
                            .collect();
                        if ci_matches.len() == 1 {
                            matched = Some((ci_matches[0], alias.len()));
                        }
                    }
                    break;
                }
            }
        }

        // 3. Unique bare `<name>`
        if matched.is_none() {
            for id in &by_name {
                let name_lower = id.name.to_ascii_lowercase();
                let is_match = (rest.starts_with(&id.name) || rest_lower.starts_with(&name_lower))
                    && is_valid_after_token(rest, id.name.len());
                if is_match {
                    let exact_count = identities.iter().filter(|x| x.name == id.name).count();
                    if exact_count == 1 && rest.starts_with(&id.name) {
                        matched = Some((id, id.name.len()));
                    } else {
                        let ci_matches: Vec<&StudioIdentityDto> = identities
                            .iter()
                            .filter(|x| x.name.eq_ignore_ascii_case(&id.name))
                            .collect();
                        if ci_matches.len() == 1 {
                            matched = Some((ci_matches[0], id.name.len()));
                        }
                    }
                    break;
                }
            }
        }

        if let Some((id, len)) = matched {
            if seen.insert(id.address.clone()) {
                found.push(id.address.clone());
            }
            i += 1 + len;
        } else {
            i += 1;
        }
    }

    found
}

fn can_view_project_dto(project: &ProjectDto, viewer: &str) -> bool {
    project.creator == viewer || project.members.iter().any(|m| m.address == viewer)
}

fn can_manage_project_dto(project: &ProjectDto, viewer: &str) -> bool {
    project.creator == viewer
        || project
            .members
            .iter()
            .any(|m| m.address == viewer && m.permission == "admin")
}

fn can_talk_project_dto(project: &ProjectDto, viewer: &str) -> bool {
    project.creator == viewer
        || project
            .members
            .iter()
            .any(|m| m.address == viewer && matches!(m.permission.as_str(), "talk" | "admin"))
}

fn validate_permission(perm: &str) -> FedResult<&str> {
    match perm.trim() {
        "read" => Ok("read"),
        "talk" => Ok("talk"),
        "admin" => Ok("admin"),
        other => Err(FedError::BadRequest(format!(
            "Invalid project permission '{other}' (expected read|talk|admin)"
        ))),
    }
}

fn format_bytes_human(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn attachment_from_manifest(m: &AttachmentManifest) -> AttachmentDto {
    let mt = if m.media_type.trim().is_empty() {
        guess_media_type(&m.name).to_owned()
    } else {
        m.media_type.clone()
    };
    let lower_name = m.name.to_ascii_lowercase();
    let is_image = mt.starts_with("image/");
    let is_diff = lower_name.ends_with(".diff") || lower_name.ends_with(".patch");
    let is_code = lower_name.ends_with(".rs")
        || lower_name.ends_with(".ts")
        || lower_name.ends_with(".tsx")
        || lower_name.ends_with(".js")
        || lower_name.ends_with(".py")
        || lower_name.ends_with(".sv")
        || lower_name.ends_with(".v")
        || lower_name.ends_with(".sql")
        || lower_name.ends_with(".toml")
        || lower_name.ends_with(".json");
    let is_text = !is_image
        && (is_diff
            || is_code
            || mt.starts_with("text/")
            || mt.contains("json")
            || mt.contains("yaml")
            || mt.contains("toml")
            || mt.contains("python")
            || mt.contains("rust")
            || mt.contains("javascript"));
    let kind = if is_image {
        "image"
    } else if is_diff {
        "diff"
    } else if is_code {
        "code"
    } else if is_text {
        "text"
    } else {
        "binary"
    };
    AttachmentDto {
        name: m.name.clone(),
        uri: crate::federation::blobs::format_blob_uri(&m.sha256, &m.name),
        path: m.name.clone(),
        size: format_bytes_human(m.size_bytes),
        kind: kind.into(),
        is_text,
    }
}

fn format_duration_secs(started_at: DateTime<Utc>, finished_at: DateTime<Utc>) -> String {
    let secs = (finished_at - started_at).num_milliseconds().max(0) as f64 / 1000.0;
    if secs < 60.0 {
        format!("{secs:.1}s")
    } else {
        let mins = (secs / 60.0).floor() as u64;
        let rem = secs % 60.0;
        format!("{mins}m {rem:.0}s")
    }
}

fn turn_event_to_tool_event(ev_kind: &str, payload: &Value, created_at: DateTime<Utc>) -> RunToolEventDto {
    let time = created_at.to_rfc3339_opts(SecondsFormat::Micros, true);
    let kind = match ev_kind {
        "thought" | "reasoning" => "thought",
        "blob" | "blob_import" => "blob",
        "mail" | "misaka_send" | "steer_directive" => "mail",
        _ => "tool",
    };
    let label = payload
        .get("label")
        .or_else(|| payload.get("tool"))
        .and_then(Value::as_str)
        .unwrap_or(ev_kind)
        .to_owned();
    let detail = payload
        .get("detail")
        .or_else(|| payload.get("message"))
        .or_else(|| payload.get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| payload.to_string());
    RunToolEventDto {
        time,
        kind: kind.into(),
        label,
        detail,
    }
}

fn build_thread_summary_markdown(thread: &ThreadDto) -> String {
    let posts: Vec<&ThreadPostItemDto> = thread
        .items
        .iter()
        .filter_map(|item| match item {
            ThreadTimelineItemDto::Post(p) => Some(p),
            _ => None,
        })
        .collect();
    let first_post = posts.first();
    let latest_posts = if posts.len() > 3 {
        &posts[posts.len() - 3..]
    } else {
        &posts[..]
    };
    let subs: Vec<String> = thread
        .participants
        .iter()
        .filter(|p| p.subscribed)
        .map(|p| format!("@{}", visible_identity_addr(&p.address)))
        .collect();

    let mut lines = Vec::new();
    let goal: String = first_post
        .map(|p| {
            p.body
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(140)
                .collect()
        })
        .unwrap_or_else(|| thread.title.clone());
    lines.push(format!("**Goal:** {goal}"));
    if !subs.is_empty() {
        lines.push(format!("\n- **Participants:** {}", subs.join(", ")));
    }
    for post in latest_posts {
        let collapsed = post.body.split_whitespace().collect::<Vec<_>>().join(" ");
        let snippet: String = collapsed.chars().take(120).collect();
        let ellipsis = if collapsed.chars().count() > 120 {
            "..."
        } else {
            ""
        };
        lines.push(format!(
            "- **#{} (@{}):** {}{}",
            post.seq,
            visible_identity_addr(&post.author),
            snippet,
            ellipsis
        ));
    }
    let att_paths: Vec<String> = posts
        .iter()
        .flat_map(|p| p.attachments.iter().map(|a| format!("`{}`", a.path)))
        .collect();
    if !att_paths.is_empty() {
        lines.push(format!("- **Artifacts:** {}", att_paths.join(", ")));
    }
    lines.join("\n")
}

// ============================================================================
// FederationEngine Studio Store Implementation
// ============================================================================

impl FederationEngine {
    /// Resolve the local Studio owner `<os_user>~<actor_uuid>@<site_id>`, inserting into
    /// `fed_users` / `fed_correspondents` if missing, and seeding 1 starter project + welcome
    /// thread on a brand-new empty database.
    pub async fn resolve_or_seed_local_owner(&self) -> FedResult<Actor> {
        let raw_user = std::env::var("USER")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| std::env::var("LOGNAME").ok().filter(|s| !s.trim().is_empty()))
            .unwrap_or_else(|| "owner".into());
        let local_name = sanitize_local_part(&raw_user, "owner");
        let actor_uuid = self.identity.actor_uuid("human", "local-owner");
        let addr = Address::with_id(&local_name, &actor_uuid, self.site_id())
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let canonical = addr.as_canonical();
        let display_name = raw_user.trim().to_owned();

        let mut tx = self.db.begin_write().await?;
        let existing_owner = sqlx::query(
            "SELECT id, address FROM fed_users
             WHERE site_id = $1 AND issuer = 'local' AND subject = 'local-owner'",
        )
        .bind(self.site_id())
        .fetch_optional(&mut *tx)
        .await?;
        if existing_owner.is_none() {
            self.ensure_local_name_unique_tx(&mut tx, addr.short_name(), Some(&canonical))
                .await?;
        }
        let user_id_str = actor_uuid.to_string();
        let row = sqlx::query(
            "INSERT INTO fed_users (id, site_id, issuer, subject, address, display_name)
             VALUES ($1, $2, 'local', 'local-owner', $3, $4)
             ON CONFLICT (site_id, issuer, subject) DO UPDATE SET
                display_name = excluded.display_name
             RETURNING id, address",
        )
        .bind(&user_id_str)
        .bind(self.site_id())
        .bind(&canonical)
        .bind(&display_name)
        .fetch_one(&mut *tx)
        .await?;

        let resolved_id = parse_uuid(row.get::<&str, _>(0))?;
        let resolved_addr_str: String = row.get(1);
        let resolved_addr = Address::from_str(&resolved_addr_str)?;

        sqlx::query(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, published)
             VALUES ($1, $2, $3, 'human', $4, 0)
             ON CONFLICT (site_id, address) DO NOTHING",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(self.site_id())
        .bind(&resolved_addr_str)
        .bind(&display_name)
        .execute(&mut *tx)
        .await?;

        // Seed 1 starter project + welcome thread ONLY on brand-new empty DBs.
        let project_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM studio_projects WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;
        let thread_count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM studio_threads WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;

        if project_count == 0 && thread_count == 0 {
            let now = now_iso();
            let proj_id = format!("proj-starter-{}", &user_id_str[..8]);
            sqlx::query(
                "INSERT INTO studio_projects
                    (id, site_id, name, description, status, creator, created_at)
                 VALUES ($1, $2, $3, $4, 'active', $5, $6)",
            )
            .bind(&proj_id)
            .bind(self.site_id())
            .bind("Misakas Studio Workspace")
            .bind("Starter collaborative workspace for human-agent threads and project wiki.")
            .bind(&resolved_addr_str)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO studio_project_wiki
                    (project_id, slug, group_name, title, body, updated_at, updated_by)
                 VALUES ($1, 'home', 'Getting Started', $2, $3, $4, $5)",
            )
            .bind(&proj_id)
            .bind("Welcome to Misakas Studio")
            .bind(format!(
                "# Misakas Studio Workspace\n\nManaged by `@{}` on site `{}`.\n\nMention an agent with `@name` or `@address` in any thread to dispatch a federated run.\n",
                visible_identity_addr(&resolved_addr_str),
                self.site_id()
            ))
            .bind(&now)
            .bind(&resolved_addr_str)
            .execute(&mut *tx)
            .await?;

            let thread_id = "th-1";
            sqlx::query(
                "INSERT INTO studio_threads
                    (id, site_id, iid, project_id, host_site, title, status, starter,
                     labels_json, created_at, updated_at)
                 VALUES ($1, $2, 1, $3, $4, $5, 'open', $6, '[\"welcome\"]', $7, $7)",
            )
            .bind(thread_id)
            .bind(self.site_id())
            .bind(&proj_id)
            .bind(self.site_id())
            .bind("Welcome to Misakas Studio")
            .bind(&resolved_addr_str)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO studio_thread_participants
                    (thread_id, address, subscribed, trigger_policy)
                 VALUES ($1, $2, 1, NULL)",
            )
            .bind(thread_id)
            .bind(&resolved_addr_str)
            .execute(&mut *tx)
            .await?;

            let post_id = format!("msg-{}", short_hex(6));
            sqlx::query(
                "INSERT INTO studio_thread_posts
                    (id, thread_id, seq, author, in_reply_to, body,
                     mentions_json, attachments_json, triggered_runs_json, created_at)
                 VALUES ($1, $2, 1, $3, NULL, $4, '[]', '[]', '[]', $5)",
            )
            .bind(&post_id)
            .bind(thread_id)
            .bind(&resolved_addr_str)
            .bind("Welcome to Misakas Studio! Spawn an agent from a worker resource and mention it with `@name` to start a run.")
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        Ok(Actor {
            address: resolved_addr,
            is_human: true,
            user_id: Some(resolved_id),
        })
    }

    /// Build the full bootstrap payload for the Misakas Studio SPA.
    pub async fn studio_bootstrap(
        &self,
        viewer: &Actor,
        workers: Option<&WorkerSupervisorSnapshot>,
    ) -> FedResult<StudioBootstrapDto> {
        let viewer_addr = viewer.address.as_canonical();
        let preferences = self.get_user_preferences(viewer).await?;
        let sites = self.list_studio_sites().await?;
        let identities = self.list_studio_identities(workers).await?;
        let worker_resources = self.list_studio_worker_resources(workers).await?;
        let projects = self.list_visible_projects(viewer).await?;
        let threads = self.list_visible_threads(viewer).await?;
        let wikis_by_project = self.list_global_wikis(viewer).await?;
        let user_pinned_ids = self.list_user_pinned_threads(viewer).await?;
        let user_archived_ids = self.list_user_archived_threads(viewer).await?;
        let user_virtual_dirs = self.list_user_virtual_dirs(viewer).await?;
        let user_thread_dirs = self.list_user_thread_dirs(viewer).await?;
        let user_thread_drafts = self.list_user_thread_drafts(viewer).await?;
        let mail_holds = self.list_studio_holds(viewer, None).await?;
        let mail_gate_policy = self.get_studio_gate_policy().await?;
        let approval_history = self.list_approval_history(viewer).await?;

        let raw_shares = self.list_resource_shares(viewer).await?;
        let resource_shares = raw_shares
            .into_iter()
            .map(|item| serde_json::to_value(item).map_err(anyhow::Error::from))
            .collect::<Result<Vec<Value>, _>>()?;

        let raw_peers = self.list_peer_requests(None).await?;
        let peer_requests = raw_peers
            .into_iter()
            .map(|item| serde_json::to_value(item).map_err(anyhow::Error::from))
            .collect::<Result<Vec<Value>, _>>()?;

        Ok(StudioBootstrapDto {
            viewer: viewer_addr,
            deployment_mode: if self.is_local_mode() {
                "local".into()
            } else {
                "federation".into()
            },
            is_site_admin: self.is_site_admin(viewer),
            preferences,
            sites,
            identities,
            worker_resources,
            projects,
            threads,
            wikis_by_project,
            user_pinned_ids,
            user_archived_ids,
            user_virtual_dirs,
            user_thread_dirs,
            user_thread_drafts,
            mail_holds,
            mail_gate_policy,
            resource_shares,
            approval_history,
            peer_requests,
        })
    }

    async fn list_studio_sites(&self) -> FedResult<Vec<StudioSiteDto>> {
        let rows = sqlx::query(
            "SELECT remote_site_id, endpoint, description, features, blocked
             FROM fed_directory_sites
             WHERE site_id = $1
             ORDER BY CASE WHEN remote_site_id = $1 THEN 0 ELSE 1 END, remote_site_id ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut sites = Vec::new();
        let mut seen_local = false;
        for row in rows {
            let id: String = row.get(0);
            let endpoint: String = row.get(1);
            let desc: String = row.get(2);
            let blocked: bool = row.get::<i64, _>(4) != 0;
            if id == self.site_id() {
                seen_local = true;
            }
            sites.push(StudioSiteDto {
                label: if desc.trim().is_empty() {
                    id.clone()
                } else {
                    desc
                },
                trust_domain: format!("spiffe://misakas.mesh/site/{id}"),
                subnet: endpoint,
                transport: if self.config.require_spiffe_peers {
                    "SPIFFE mTLS".into()
                } else {
                    "HTTP/JSON".into()
                },
                status: if blocked {
                    "offline".into()
                } else {
                    "online".into()
                },
                id,
            });
        }
        if !seen_local {
            let local_id = self.site_id().to_owned();
            sites.insert(
                0,
                StudioSiteDto {
                    label: if self.config.description.trim().is_empty() {
                        local_id.clone()
                    } else {
                        self.config.description.clone()
                    },
                    trust_domain: format!("spiffe://misakas.mesh/site/{local_id}"),
                    subnet: self.config.endpoint.clone(),
                    transport: if self.config.require_spiffe_peers {
                        "SPIFFE mTLS".into()
                    } else {
                        "HTTP/JSON".into()
                    },
                    status: "online".into(),
                    id: local_id,
                },
            );
        }
        Ok(sites)
    }

    /// Build `<name>~<uuid>@<site>` (and published) identities from `fed_users`,
    /// `fed_correspondents`, `fed_directory_resources`, and live `workers`.
    pub async fn list_studio_identities(
        &self,
        workers: Option<&WorkerSupervisorSnapshot>,
    ) -> FedResult<Vec<StudioIdentityDto>> {
        let owned_workers = if workers.is_none() {
            self.worker_supervisor_snapshot().await
        } else {
            None
        };
        let workers = workers.or(owned_workers.as_ref());

        let mut map: BTreeMap<String, StudioIdentityDto> = BTreeMap::new();

        // Active turns or running studio runs indicate busy agents.
        let mut busy_convs: HashSet<String> = sqlx::query_scalar::<_, String>(
            "SELECT DISTINCT conversation_address
             FROM fed_turns
             WHERE site_id = $1 AND status IN ('queued', 'claimed', 'running', 'reconciling')",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?
        .into_iter()
        .collect();
        let busy_agents: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT r.agent
             FROM studio_thread_runs r
             JOIN studio_threads t ON t.id = r.thread_id
             WHERE t.site_id = $1 AND r.status = 'running'",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        busy_convs.extend(busy_agents);

        // 1. Local authenticated users (`fed_users`).
        let user_rows = sqlx::query(
            "SELECT issuer, subject, address, display_name
             FROM fed_users
             WHERE site_id = $1
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for row in user_rows {
            let issuer: String = row.get(0);
            let subject: String = row.get(1);
            let addr_str: String = row.get(2);
            let display_name: String = row.get(3);
            if let Ok(addr) = Address::from_str(&addr_str) {
                let role = if issuer == "local" && subject == "local-owner" {
                    "Local Owner"
                } else {
                    "Site Member"
                };
                map.insert(
                    addr_str.clone(),
                    StudioIdentityDto {
                        address: addr_str,
                        name: addr.short_name().to_owned(),
                        site: addr.site.clone(),
                        kind: "human".into(),
                        display_name: if display_name.trim().is_empty() {
                            addr.short_name().to_owned()
                        } else {
                            display_name
                        },
                        role: role.into(),
                        harness: None,
                        model: None,
                        context_window: None,
                        sandbox_mode: None,
                        reasoning_effort: None,
                        status: "online".into(),
                        worker_address: None,
                        creator: None,
                        archived: false,
                        archived_at: None,
                        origin_thread_id: None,
                        origin_thread_iid: None,
                        origin_thread_title: None,
                        working_threads: Vec::new(),
                    },
                );
            }
        }

        // 2. Local human correspondents (`fed_correspondents`, skipping services and spawned agents).
        let corr_rows = sqlx::query(
            "SELECT address, description
             FROM fed_correspondents
             WHERE site_id = $1 AND parent_service_address IS NULL AND kind = 'human'
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for row in corr_rows {
            let addr_str: String = row.get(0);
            let description: String = row.get(1);
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            map.entry(addr_str.clone()).or_insert_with(|| StudioIdentityDto {
                address: addr_str,
                name: addr.short_name().to_owned(),
                site: addr.site.clone(),
                kind: "human".into(),
                display_name: if description.trim().is_empty() {
                    addr.short_name().to_owned()
                } else {
                    description
                },
                role: "Member".into(),
                harness: None,
                model: None,
                context_window: None,
                sandbox_mode: None,
                reasoning_effort: None,
                status: "online".into(),
                worker_address: None,
                creator: None,
                archived: false,
                archived_at: None,
                origin_thread_id: None,
                origin_thread_iid: None,
                origin_thread_title: None,
                working_threads: Vec::new(),
            });
        }

        // Collect active thread references per agent for profile provenance.
        let mut working_map: BTreeMap<String, Vec<AgentThreadRefDto>> = BTreeMap::new();
        let mut seen_work: HashSet<(String, String)> = HashSet::new();
        let work_rows = sqlx::query(
            "SELECT p.address, t.id, t.iid, t.title
             FROM studio_thread_participants p
             JOIN studio_threads t ON t.id = p.thread_id
             WHERE t.site_id = $1 AND p.subscribed = 1
             UNION
             SELECT r.agent, t.id, t.iid, t.title
             FROM studio_thread_runs r
             JOIN studio_threads t ON t.id = r.thread_id
             WHERE t.site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        for wr in work_rows {
            let addr: String = wr.get(0);
            let tid: String = wr.get(1);
            let tiid: i64 = wr.get(2);
            let ttitle: String = wr.get(3);
            if seen_work.insert((addr.clone(), tid.clone())) {
                working_map
                    .entry(addr)
                    .or_default()
                    .push(AgentThreadRefDto {
                        id: tid,
                        iid: tiid,
                        title: ttitle,
                    });
            }
        }
        for list in working_map.values_mut() {
            list.sort_by_key(|t| t.iid);
        }

        let worker_state_by_name: HashMap<String, (&str, &str)> = workers
            .map(|snap| {
                snap.workers
                    .iter()
                    .map(|w| (w.name.clone(), (w.harness.as_str(), w.state.as_str())))
                    .collect()
            })
            .unwrap_or_default();
        let worker_running_by_harness: HashSet<&str> = workers
            .map(|snap| {
                snap.workers
                    .iter()
                    .filter(|w| w.state == "running")
                    .map(|w| w.harness.as_str())
                    .collect()
            })
            .unwrap_or_default();

        // 3. Explicitly spawned local agent mailboxes (`studio_agents`).
        // Fresh sites have ZERO local agents until spawned.
        let agent_rows = sqlx::query(
            "SELECT a.address, a.name, a.display_name, a.worker_address, a.harness,
                    a.model, a.reasoning_effort, a.sandbox_mode, a.creator_address, a.origin_thread_id,
                    a.archived, a.archived_at, t.iid, t.title
             FROM studio_agents a
             LEFT JOIN studio_threads t ON t.id = a.origin_thread_id
             WHERE a.site_id = $1
             ORDER BY a.created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for row in agent_rows {
            let addr_str: String = row.get(0);
            let short_name: String = row.get(1);
            let display_name: String = row.get(2);
            let worker_address: String = row.get(3);
            let harness: String = row.get(4);
            let model: String = row.get(5);
            let reasoning_effort: String = row.get(6);
            let sandbox_mode: String = row.get(7);
            let creator_address: String = row.get(8);
            let origin_thread_id: Option<String> = row.get(9);
            let archived: bool = row.get::<i64, _>(10) != 0;
            let archived_at: Option<String> = row.get(11);
            let origin_thread_iid: Option<i64> = row.get(12);
            let origin_thread_title: Option<String> = row.get(13);

            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let worker_short = Address::from_str(&worker_address)
                .map(|a| a.short_name().to_owned())
                .unwrap_or_else(|_| worker_address.clone());
            let worker_is_online = worker_state_by_name
                .get(&worker_short)
                .map(|(_, st)| *st == "running")
                .unwrap_or_else(|| worker_running_by_harness.contains(harness.as_str()));

            let status = if archived {
                "archived"
            } else if busy_convs.contains(&addr_str) {
                "busy"
            } else if workers.is_some() && !worker_is_online {
                "idle"
            } else {
                "online"
            };

            let working_threads = working_map.remove(&addr_str).unwrap_or_default();
            map.insert(
                addr_str.clone(),
                StudioIdentityDto {
                    address: addr_str,
                    name: short_name.clone(),
                    site: addr.site,
                    kind: "agent".into(),
                    display_name: if display_name.trim().is_empty() {
                        short_name
                    } else {
                        display_name
                    },
                    role: format!(
                        "{} agent{}",
                        if harness.is_empty() { "misaka" } else { &harness },
                        if model.is_empty() {
                            String::new()
                        } else {
                            format!(" · {model}")
                        }
                    ),
                    harness: (!harness.is_empty()).then_some(harness),
                    model: (!model.is_empty()).then_some(model),
                    context_window: None,
                    sandbox_mode: (!sandbox_mode.is_empty()).then_some(sandbox_mode),
                    reasoning_effort: (!reasoning_effort.is_empty()).then_some(reasoning_effort),
                    status: status.into(),
                    worker_address: (!worker_address.is_empty()).then_some(worker_address),
                    creator: (!creator_address.is_empty()).then_some(creator_address),
                    archived,
                    archived_at,
                    origin_thread_id,
                    origin_thread_iid,
                    origin_thread_title,
                    working_threads,
                },
            );
        }

        // 4. Cached REMOTE directory identities (`fed_directory_resources` from peer sites).
        // Local resources stay in `worker_resources` until explicitly spawned into `studio_agents`.
        let dir_rows = sqlx::query(
            "SELECT address, resource_site, kind, description, capabilities
             FROM fed_directory_resources
             WHERE site_id = $1 AND resource_site <> $1 AND blocked = 0
               AND kind IN ('human', 'agent', 'conversation')
             ORDER BY address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for row in dir_rows {
            let addr_str: String = row.get(0);
            if map.contains_key(&addr_str) {
                continue;
            }
            let resource_site: String = row.get(1);
            let kind_raw: String = row.get(2);
            let description: String = row.get(3);
            let caps = parse_json(row.get::<&str, _>(4)).unwrap_or_else(|_| json!({}));
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let is_human = kind_raw == "human";
            let harness = caps
                .get("harness")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let model = caps
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let context_window = caps
                .get("contextWindow")
                .or_else(|| caps.get("context_window"))
                .and_then(Value::as_u64);
            let sandbox_mode = caps
                .get("sandboxMode")
                .or_else(|| caps.get("sandbox_mode"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let reasoning_effort = caps
                .get("reasoningEffort")
                .or_else(|| caps.get("reasoning_effort"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let display_name = caps
                .get("displayName")
                .or_else(|| caps.get("display_name"))
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| addr.short_name().to_owned());
            let role = if description.trim().is_empty() {
                if is_human {
                    format!("Remote Member @ {resource_site}")
                } else {
                    format!("Remote Agent @ {resource_site}")
                }
            } else {
                description
            };

            let working_threads = working_map.remove(&addr_str).unwrap_or_default();
            map.insert(
                addr_str.clone(),
                StudioIdentityDto {
                    address: addr_str,
                    name: addr.short_name().to_owned(),
                    site: addr.site,
                    kind: if is_human { "human".into() } else { "agent".into() },
                    display_name,
                    role,
                    harness,
                    model,
                    context_window,
                    sandbox_mode,
                    reasoning_effort,
                    status: "online".into(),
                    worker_address: None,
                    creator: None,
                    archived: false,
                    archived_at: None,
                    origin_thread_id: None,
                    origin_thread_iid: None,
                    origin_thread_title: None,
                    working_threads,
                },
            );
        }

        Ok(map.into_values().collect())
    }

    /// List spawnable worker / harness resources on the local site and published remote sites.
    pub async fn list_studio_worker_resources(
        &self,
        workers: Option<&WorkerSupervisorSnapshot>,
    ) -> FedResult<Vec<WorkerResourceDto>> {
        let mut out_map: BTreeMap<String, WorkerResourceDto> = BTreeMap::new();
        let spawned_addrs: HashSet<String> = sqlx::query_scalar::<_, String>(
            "SELECT address FROM studio_agents WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?
        .into_iter()
        .collect();

        // 1. Local registered services/agent resources (`fed_correspondents`), skipping spawned mailboxes & conversations.
        let corr_rows = sqlx::query(
            "SELECT id, address, kind, description, capabilities, last_harness
             FROM fed_correspondents
             WHERE site_id = $1 AND parent_service_address IS NULL
               AND kind IN ('service', 'agent')
             ORDER BY address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for row in corr_rows {
            let id: String = row.get(0);
            let addr_str: String = row.get(1);
            if spawned_addrs.contains(&addr_str) {
                continue;
            }
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let description: String = row.get(3);
            let caps = parse_json(row.get::<&str, _>(4)).unwrap_or_else(|_| json!({}));
            let last_harness: Option<String> = row.get(5);
            let harness = caps
                .get("harness")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or(last_harness)
                .unwrap_or_else(|| "misaka".into());
            let default_model = caps
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let owners: Vec<String> = self
                .resolve_local_resource_owners(&addr)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|a| a.as_canonical())
                .collect();
            let sharable = caps
                .get("acl")
                .and_then(|a| a.get("sharable"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            out_map.insert(
                addr_str.clone(),
                WorkerResourceDto {
                    id,
                    address: addr_str,
                    name: addr.short_name().to_owned(),
                    site: addr.site,
                    harness,
                    default_model,
                    status: "online".into(),
                    description,
                    owners,
                    sharable,
                },
            );
        }

        // 2. Overlay or append locally supervised workers from `WorkerSupervisorSnapshot`.
        if let Some(snap) = workers {
            for w in &snap.workers {
                let clean_name = sanitize_local_part(&w.name, "worker");
                let mut matched_addr: Option<String> = out_map
                    .values()
                    .find(|res| res.site == self.site_id() && res.name == clean_name)
                    .map(|res| res.address.clone());
                let status = if w.state == "running" {
                    "online"
                } else {
                    "idle"
                };
                if let Some(ref addr_key) = matched_addr {
                    if let Some(entry) = out_map.get_mut(addr_key) {
                        entry.status = status.into();
                        if entry.harness == "misaka" || entry.harness.is_empty() {
                            entry.harness = w.harness.clone();
                        }
                    }
                    continue;
                }
                let addr_str = format!("{clean_name}@{}", self.site_id());
                let parsed = Address::from_str(&addr_str).ok();
                let owners = match parsed {
                    Some(ref a) => self
                        .resolve_local_resource_owners(a)
                        .await
                        .unwrap_or_default()
                        .into_iter()
                        .map(|o| o.as_canonical())
                        .collect(),
                    None => Vec::new(),
                };
                let _ = matched_addr.take();
                out_map.insert(
                    addr_str.clone(),
                    WorkerResourceDto {
                        id: format!("worker-{}", clean_name),
                        address: addr_str,
                        name: clean_name,
                        site: self.site_id().to_owned(),
                        harness: w.harness.clone(),
                        default_model: None,
                        status: status.into(),
                        description: format!("Local {} worker ({})", w.harness, w.state),
                        owners,
                        sharable: true,
                    },
                );
            }
        }

        // 3. Cached remote directory resources (`fed_directory_resources`).
        let dir_rows = sqlx::query(
            "SELECT address, resource_site, description, capabilities
             FROM fed_directory_resources
             WHERE site_id = $1 AND resource_site <> $1 AND blocked = 0
               AND kind IN ('service', 'agent')
             ORDER BY address ASC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;
        for row in dir_rows {
            let addr_str: String = row.get(0);
            if out_map.contains_key(&addr_str) {
                continue;
            }
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let description: String = row.get(2);
            let caps = parse_json(row.get::<&str, _>(3)).unwrap_or_else(|_| json!({}));
            let harness = caps
                .get("harness")
                .and_then(Value::as_str)
                .unwrap_or("misaka")
                .to_owned();
            let default_model = caps
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let owners = self
                .resolve_local_resource_owners(&addr)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|a| a.as_canonical())
                .collect();
            let sharable = caps
                .get("acl")
                .and_then(|a| a.get("sharable"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            out_map.insert(
                addr_str.clone(),
                WorkerResourceDto {
                    id: format!("dir-{}", short_hex(8)),
                    address: addr_str,
                    name: addr.short_name().to_owned(),
                    site: addr.site,
                    harness,
                    default_model,
                    status: "online".into(),
                    description,
                    owners,
                    sharable,
                },
            );
        }

        Ok(out_map.into_values().collect())
    }

    /// Spawn a persistent local agent mailbox (`<name>~<uuid>@<site>`) backed by a worker resource.
    pub async fn spawn_studio_agent(
        &self,
        actor: &Actor,
        req: SpawnAgentReq,
        workers: Option<&WorkerSupervisorSnapshot>,
    ) -> FedResult<StudioIdentityDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans can spawn agent accounts".into(),
            ));
        }
        let worker_addr_raw = req.worker_address.trim();
        if worker_addr_raw.is_empty() {
            return Err(FedError::BadRequest("workerAddress is required".into()));
        }
        let resources = self.list_studio_worker_resources(workers).await?;
        let resource = resources
            .into_iter()
            .find(|r| r.address == worker_addr_raw || r.name == worker_addr_raw);
        let (worker_address, harness, default_model) = match resource {
            Some(r) => (r.address, r.harness, r.default_model),
            None => {
                let parsed = Address::from_str(worker_addr_raw).map_err(|_| {
                    FedError::NotFound(format!("Worker resource '{worker_addr_raw}' not found"))
                })?;
                (parsed.as_canonical(), "misaka".into(), None)
            }
        };

        let base_harness = sanitize_local_part(&harness, "agent");
        let chosen_short = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_name) => {
                let clean = sanitize_local_part(raw_name, &base_harness);
                if clean.len() < 2 {
                    return Err(FedError::BadRequest(
                        "Agent name must contain at least 2 valid characters".into(),
                    ));
                }
                clean
            }
            None => {
                // Auto-generate a readable unique `<harness>-<adj>-<hex>` name.
                const ADJECTIVES: &[&str] = &[
                    "amber", "brisk", "calm", "delta", "ember", "frost", "hazel", "ivory",
                    "lumen", "nova", "orbit", "prism", "pulse", "quark", "relay", "solar",
                ];
                let existing_names: HashSet<String> = self
                    .list_studio_identities(None)
                    .await?
                    .into_iter()
                    .filter(|i| i.site == self.site_id())
                    .map(|i| i.name.to_ascii_lowercase())
                    .collect();
                let mut picked = format!("{base_harness}-{}", short_hex(4));
                for _ in 0..16 {
                    let adj = ADJECTIVES[(Uuid::new_v4().as_u128() as usize) % ADJECTIVES.len()];
                    let cand = format!("{base_harness}-{adj}-{}", short_hex(3));
                    if !existing_names.contains(&cand.to_ascii_lowercase()) {
                        picked = cand;
                        break;
                    }
                }
                picked
            }
        };

        let agent_uuid = Uuid::new_v4();
        let addr = Address::with_id(&chosen_short, &agent_uuid, self.site_id())
            .map_err(|e| FedError::BadRequest(format!("Invalid agent name: {e}")))?;
        let canonical = addr.as_canonical();
        let display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(&chosen_short)
            .to_owned();
        let model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or(default_model)
            .unwrap_or_default();
        let reasoning_effort = req
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_default();
        let sandbox_mode = normalize_agent_permission_opt(req.sandbox_mode.as_deref())?
            .unwrap_or_default();
        let origin_thread_id = req
            .origin_thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let creator_addr = actor.address.as_canonical();
        let now = now_iso();

        let mut tx = self.db.begin_write().await?;
        self.ensure_local_name_unique_tx(&mut tx, addr.short_name(), None)
            .await?;

        if let Some(ref tid) = origin_thread_id {
            let exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(SELECT 1 FROM studio_threads WHERE site_id = $1 AND id = $2)",
            )
            .bind(self.site_id())
            .bind(tid)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if !exists {
                return Err(FedError::NotFound(format!("Origin thread '{tid}' not found")));
            }
        }

        sqlx::query(
            "INSERT INTO studio_agents
                (address, site_id, name, display_name, worker_address, harness,
                 model, reasoning_effort, sandbox_mode, creator_address, origin_thread_id,
                 archived, archived_at, archived_by, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 0, NULL, NULL, $12, $12)",
        )
        .bind(&canonical)
        .bind(self.site_id())
        .bind(&chosen_short)
        .bind(&display_name)
        .bind(&worker_address)
        .bind(&harness)
        .bind(&model)
        .bind(&reasoning_effort)
        .bind(&sandbox_mode)
        .bind(&creator_addr)
        .bind(&origin_thread_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let caps = json!({
            "harness": harness,
            "model": (!model.is_empty()).then_some(&model),
            "reasoningEffort": (!reasoning_effort.is_empty()).then_some(&reasoning_effort),
            "sandboxMode": (!sandbox_mode.is_empty()).then_some(&sandbox_mode),
            "workerAddress": worker_address,
            "creator": creator_addr,
            "displayName": display_name,
        });
        sqlx::query(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, capabilities, published, last_harness)
             VALUES ($1, $2, $3, $4, $5, $6, 0, $7)
             ON CONFLICT (site_id, address) DO NOTHING",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(self.site_id())
        .bind(&canonical)
        .bind(CorrespondentKind::Conversation.as_str())
        .bind(&display_name)
        .bind(to_json(&caps)?)
        .bind((!harness.is_empty()).then_some(&harness))
        .execute(&mut *tx)
        .await?;

        if let Some(ref tid) = origin_thread_id {
            sqlx::query(
                "INSERT INTO studio_thread_participants
                    (thread_id, address, subscribed, trigger_policy)
                 VALUES ($1, $2, 1, 'mention')
                 ON CONFLICT (thread_id, address) DO UPDATE SET
                    subscribed = 1",
            )
            .bind(tid)
            .bind(&canonical)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(tid)
            .bind(&creator_addr)
            .bind(format!(
                "Spawned agent @{} ({})",
                visible_identity_addr(&canonical),
                harness
            ))
            .bind((!model.is_empty()).then(|| format!("model: {model}")))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        let identity = self
            .list_studio_identities(workers)
            .await?
            .into_iter()
            .find(|i| i.address == canonical)
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Spawned agent missing after commit")))?;

        self.publish_studio_event(
            "agent_spawned",
            origin_thread_id.as_deref(),
            None,
            &serde_json::to_value(&identity).unwrap_or(Value::Null),
        );
        Ok(identity)
    }

    /// Archive an active agent mailbox, preventing future wakes while keeping its `<name>` reserved.
    pub async fn archive_studio_agent(
        &self,
        actor: &Actor,
        agent_address: &str,
    ) -> FedResult<StudioIdentityDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans can archive agent accounts".into(),
            ));
        }
        let target = Address::from_str(agent_address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid agent address: {e}")))?;
        let canonical = target.as_canonical();
        let row = sqlx::query(
            "SELECT creator_address, worker_address, origin_thread_id, archived
             FROM studio_agents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&canonical)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Spawned agent '{canonical}' not found")))?;

        let creator_addr: String = row.get(0);
        let worker_address: String = row.get(1);
        let origin_thread_id: Option<String> = row.get(2);
        let actor_addr = actor.address.as_canonical();

        let is_worker_owner = match Address::from_str(&worker_address) {
            Ok(wa) => self
                .resolve_local_resource_owners(&wa)
                .await
                .unwrap_or_default()
                .iter()
                .any(|o| o.as_canonical() == actor_addr),
            Err(_) => false,
        };
        if creator_addr != actor_addr && !is_worker_owner && !self.is_site_admin(actor) {
            return Err(FedError::Forbidden(
                "Only the agent creator, resource owner, or site admin may archive this agent"
                    .into(),
            ));
        }

        let now = now_iso();
        sqlx::query(
            "UPDATE studio_agents
             SET archived = 1,
                 archived_at = COALESCE(archived_at, $3),
                 archived_by = COALESCE(archived_by, $4),
                 updated_at = $3
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&canonical)
        .bind(&now)
        .bind(&actor_addr)
        .execute(self.db.pool())
        .await?;

        let updated = self
            .list_studio_identities(None)
            .await?
            .into_iter()
            .find(|i| i.address == canonical)
            .ok_or_else(|| FedError::NotFound(format!("Spawned agent '{canonical}' not found")))?;

        self.publish_studio_event(
            "agent_archived",
            origin_thread_id.as_deref(),
            None,
            &serde_json::to_value(&updated).unwrap_or(Value::Null),
        );
        Ok(updated)
    }

    /// Update an active local spawned agent mailbox (name, worker binding, model, or effort).
    /// Renaming preserves the canonical UUID component and cascades the address across local state.
    pub async fn update_studio_agent(
        &self,
        actor: &Actor,
        agent_address: &str,
        req: UpdateAgentReq,
        workers: Option<&WorkerSupervisorSnapshot>,
    ) -> FedResult<StudioIdentityDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans can edit agent accounts".into(),
            ));
        }
        let old_parsed = Address::from_str(agent_address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid agent address: {e}")))?;
        let old_canonical = old_parsed.as_canonical();

        let row = sqlx::query(
            "SELECT name, display_name, worker_address, harness, model, reasoning_effort,
                    sandbox_mode, creator_address, origin_thread_id, archived
             FROM studio_agents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&old_canonical)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Spawned agent '{old_canonical}' not found")))?;

        let old_short: String = row.get(0);
        let old_display_name: String = row.get(1);
        let old_worker_address: String = row.get(2);
        let old_harness: String = row.get(3);
        let old_model: String = row.get(4);
        let old_effort: String = row.get(5);
        let old_sandbox_mode: String = row.get(6);
        let creator_addr: String = row.get(7);
        let origin_thread_id: Option<String> = row.get(8);
        let archived: bool = row.get::<i64, _>(9) != 0;

        if archived {
            return Err(FedError::BadRequest(
                "Archived agents cannot be edited".into(),
            ));
        }

        let actor_addr = actor.address.as_canonical();
        let is_worker_owner = match Address::from_str(&old_worker_address) {
            Ok(wa) => self
                .resolve_local_resource_owners(&wa)
                .await
                .unwrap_or_default()
                .iter()
                .any(|o| o.as_canonical() == actor_addr),
            Err(_) => false,
        };
        if creator_addr != actor_addr && !is_worker_owner && !self.is_site_admin(actor) {
            return Err(FedError::Forbidden(
                "Only the agent creator, resource owner, or site admin may edit this agent".into(),
            ));
        }

        let resources = self.list_studio_worker_resources(workers).await?;
        let requested_worker = req
            .worker_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let (next_worker_address, next_harness, worker_default_model) = match requested_worker {
            Some(w_raw) => match resources
                .into_iter()
                .find(|r| r.address == w_raw || r.name == w_raw)
            {
                Some(r) => (r.address, r.harness, r.default_model),
                None => {
                    return Err(FedError::NotFound(format!(
                        "Worker resource '{w_raw}' not found"
                    )));
                }
            },
            None => {
                let matched_default = resources
                    .into_iter()
                    .find(|r| r.address == old_worker_address || r.name == old_worker_address)
                    .and_then(|r| r.default_model);
                (old_worker_address.clone(), old_harness.clone(), matched_default)
            }
        };

        let base_harness = sanitize_local_part(&next_harness, "agent");
        let next_short = match req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw_name) => {
                let clean = sanitize_local_part(raw_name, &base_harness);
                if clean.len() < 2 {
                    return Err(FedError::BadRequest(
                        "Agent name must contain at least 2 valid characters".into(),
                    ));
                }
                clean
            }
            None => old_short.clone(),
        };

        let existing_disc = old_parsed.discriminator_id();
        let new_canonical = if next_short == old_short {
            old_canonical.clone()
        } else {
            let rebuilt = match existing_disc {
                Some(disc) => Address::new(format!("{next_short}~{disc}"), self.site_id()),
                None => Address::with_id(&next_short, &Uuid::new_v4(), self.site_id()),
            };
            rebuilt
                .map_err(|e| FedError::BadRequest(format!("Invalid agent name: {e}")))?
                .as_canonical()
        };

        let next_display_name = match req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(d) => d.to_owned(),
            None if old_display_name.trim().is_empty() || old_display_name == old_short => {
                next_short.clone()
            }
            None => old_display_name,
        };

        let next_model = match req.model.as_deref().map(str::trim) {
            Some(m) if !m.is_empty() => m.to_owned(),
            Some(_) => worker_default_model.unwrap_or_default(),
            None => old_model,
        };
        let next_effort = match req.reasoning_effort.as_deref().map(str::trim) {
            Some(e) => e.to_owned(),
            None => old_effort,
        };
        let next_sandbox_mode = match req.sandbox_mode.as_deref() {
            Some(raw) => normalize_agent_permission_opt(Some(raw))?.unwrap_or_default(),
            None => old_sandbox_mode,
        };
        let now = now_iso();

        let mut tx = self.db.begin_write().await?;
        if !next_short.eq_ignore_ascii_case(&old_short) {
            self.ensure_local_name_unique_tx(&mut tx, &next_short, Some(&old_canonical))
                .await?;
        }
        if new_canonical != old_canonical {
            let has_active_turn: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS(
                    SELECT 1 FROM fed_turns
                    WHERE site_id = $1 AND conversation_address = $2
                      AND status IN ('queued', 'claimed', 'running', 'reconciling')
                )",
            )
            .bind(self.site_id())
            .bind(&old_canonical)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if has_active_turn {
                return Err(FedError::conflict(
                    "Cannot rename agent while a turn is active",
                ));
            }
        }

        sqlx::query(
            "UPDATE studio_agents
             SET address = $1,
                 name = $2,
                 display_name = $3,
                 worker_address = $4,
                 harness = $5,
                 model = $6,
                 reasoning_effort = $7,
                 sandbox_mode = $8,
                 updated_at = $9
             WHERE site_id = $10 AND address = $11",
        )
        .bind(&new_canonical)
        .bind(&next_short)
        .bind(&next_display_name)
        .bind(&next_worker_address)
        .bind(&next_harness)
        .bind(&next_model)
        .bind(&next_effort)
        .bind(&next_sandbox_mode)
        .bind(&now)
        .bind(self.site_id())
        .bind(&old_canonical)
        .execute(&mut *tx)
        .await?;

        let caps = json!({
            "harness": next_harness,
            "model": (!next_model.is_empty()).then_some(&next_model),
            "reasoningEffort": (!next_effort.is_empty()).then_some(&next_effort),
            "sandboxMode": (!next_sandbox_mode.is_empty()).then_some(&next_sandbox_mode),
            "workerAddress": next_worker_address,
            "creator": creator_addr,
            "displayName": next_display_name,
        });
        sqlx::query(
            "UPDATE fed_correspondents
             SET address = $1,
                 description = $2,
                 capabilities = $3,
                 last_harness = $4
             WHERE site_id = $5 AND address = $6",
        )
        .bind(&new_canonical)
        .bind(&next_display_name)
        .bind(to_json(&caps)?)
        .bind((!next_harness.is_empty()).then_some(&next_harness))
        .bind(self.site_id())
        .bind(&old_canonical)
        .execute(&mut *tx)
        .await?;

        if new_canonical != old_canonical {
            sqlx::query("UPDATE studio_thread_participants SET address = $1 WHERE address = $2")
                .bind(&new_canonical)
                .bind(&old_canonical)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE studio_threads SET summary_agent = $1 WHERE site_id = $2 AND summary_agent = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE studio_user_thread_drafts SET summary_agent = $1 WHERE site_id = $2 AND summary_agent = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE studio_thread_runs SET agent = $1 WHERE agent = $2")
                .bind(&new_canonical)
                .bind(&old_canonical)
                .execute(&mut *tx)
                .await?;
            sqlx::query("UPDATE studio_thread_posts SET author = $1 WHERE author = $2")
                .bind(&new_canonical)
                .bind(&old_canonical)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE fed_turns SET conversation_address = $1 WHERE site_id = $2 AND conversation_address = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_turn_events SET conversation_address = $1 WHERE site_id = $2 AND conversation_address = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_canonical_history SET conversation_address = $1 WHERE site_id = $2 AND conversation_address = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_compactions SET conversation_address = $1 WHERE site_id = $2 AND conversation_address = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_mailbox_deliveries SET local_recipient = $1 WHERE site_id = $2 AND local_recipient = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE fed_agent_policies SET agent_address = $1 WHERE site_id = $2 AND agent_address = $3",
            )
            .bind(&new_canonical)
            .bind(self.site_id())
            .bind(&old_canonical)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        let updated = self
            .list_studio_identities(workers)
            .await?
            .into_iter()
            .find(|i| i.address == new_canonical)
            .ok_or_else(|| {
                FedError::NotFound(format!("Spawned agent '{new_canonical}' not found"))
            })?;

        self.publish_studio_event(
            "agent_updated",
            origin_thread_id.as_deref(),
            None,
            &serde_json::to_value(&updated).unwrap_or(Value::Null),
        );
        Ok(updated)
    }

    pub async fn list_approval_history(
        &self,
        viewer: &Actor,
    ) -> FedResult<Vec<ApprovalHistoryItemDto>> {
        let viewer_addr = viewer.address.as_canonical();
        let is_admin = self.is_site_admin(viewer);
        let rows = if is_admin {
            sqlx::query(
                "SELECT h.id, h.hold_id, h.thread_id, t.iid, t.title,
                        h.resource_address, h.requester_address, h.approver_address,
                        h.decision, h.policy_applied, h.reason, h.created_at
                 FROM studio_approval_history h
                 LEFT JOIN studio_threads t ON t.id = h.thread_id
                 WHERE h.site_id = $1
                 ORDER BY h.created_at DESC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT h.id, h.hold_id, h.thread_id, t.iid, t.title,
                        h.resource_address, h.requester_address, h.approver_address,
                        h.decision, h.policy_applied, h.reason, h.created_at
                 FROM studio_approval_history h
                 LEFT JOIN studio_threads t ON t.id = h.thread_id
                 WHERE h.site_id = $1
                   AND (h.approver_address = $2 OR h.requester_address = $2)
                 ORDER BY h.created_at DESC",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .fetch_all(self.db.pool())
            .await?
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(ApprovalHistoryItemDto {
                id: r.get(0),
                hold_id: r.get(1),
                thread_id: r.get(2),
                thread_iid: r.get(3),
                thread_title: r.get(4),
                resource_address: r.get(5),
                requester_address: r.get(6),
                approver_address: r.get(7),
                decision: r.get(8),
                policy_applied: r.get(9),
                reason: r.get(10),
                created_at: r.get(11),
            });
        }
        Ok(out)
    }

    // ========================================================================
    // User Preferences
    // ========================================================================

    pub async fn get_user_preferences(&self, viewer: &Actor) -> FedResult<UserPreferencesDto> {
        let row = sqlx::query(
            "SELECT theme, locale, editor_word_wrap, compare_side_by_side
             FROM studio_user_preferences
             WHERE site_id = $1 AND user_address = $2",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_optional(self.db.pool())
        .await?;

        Ok(match row {
            Some(r) => UserPreferencesDto {
                theme: r.get(0),
                locale: r.get(1),
                editor_word_wrap: r.get::<i64, _>(2) != 0,
                compare_side_by_side: r.get::<i64, _>(3) != 0,
            },
            None => UserPreferencesDto::default(),
        })
    }

    pub async fn update_user_preferences(
        &self,
        viewer: &Actor,
        req: UpdatePreferencesReq,
    ) -> FedResult<UserPreferencesDto> {
        let mut prefs = self.get_user_preferences(viewer).await?;
        if let Some(theme) = req.theme {
            let trimmed = theme.trim();
            if !matches!(trimmed, "light" | "dark") {
                return Err(FedError::BadRequest(format!(
                    "Invalid theme '{trimmed}' (expected 'light' or 'dark')"
                )));
            }
            prefs.theme = trimmed.to_owned();
        }
        if let Some(locale) = req.locale {
            let trimmed = locale.trim();
            if trimmed.is_empty() {
                return Err(FedError::BadRequest("Locale cannot be empty".into()));
            }
            prefs.locale = trimmed.to_owned();
        }
        if let Some(wrap) = req.editor_word_wrap {
            prefs.editor_word_wrap = wrap;
        }
        if let Some(side_by_side) = req.compare_side_by_side {
            prefs.compare_side_by_side = side_by_side;
        }

        sqlx::query(
            "INSERT INTO studio_user_preferences
                (site_id, user_address, theme, locale, editor_word_wrap, compare_side_by_side)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (site_id, user_address) DO UPDATE SET
                theme = excluded.theme,
                locale = excluded.locale,
                editor_word_wrap = excluded.editor_word_wrap,
                compare_side_by_side = excluded.compare_side_by_side,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .bind(&prefs.theme)
        .bind(&prefs.locale)
        .bind(prefs.editor_word_wrap)
        .bind(prefs.compare_side_by_side)
        .execute(self.db.pool())
        .await?;

        Ok(prefs)
    }

    // ========================================================================
    // Projects & ACLs
    // ========================================================================

    async fn load_project_by_id(&self, project_id: &str) -> FedResult<ProjectDto> {
        let row = sqlx::query(
            "SELECT id, name, description, status, creator, created_at
             FROM studio_projects
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Project '{project_id}' not found")))?;

        let member_rows = sqlx::query(
            "SELECT address, permission, added_at
             FROM studio_project_members
             WHERE project_id = $1
             ORDER BY added_at ASC, address ASC",
        )
        .bind(project_id)
        .fetch_all(self.db.pool())
        .await?;

        let members = member_rows
            .into_iter()
            .map(|r| ProjectMemberDto {
                address: r.get(0),
                permission: r.get(1),
                added_at: r.get(2),
            })
            .collect();

        Ok(ProjectDto {
            id: row.get(0),
            name: row.get(1),
            description: row.get(2),
            status: row.get(3),
            creator: row.get(4),
            created_at: row.get(5),
            members,
        })
    }

    pub async fn list_visible_projects(&self, viewer: &Actor) -> FedResult<Vec<ProjectDto>> {
        let viewer_addr = viewer.address.as_canonical();
        let rows = sqlx::query(
            "SELECT id, name, description, status, creator, created_at
             FROM studio_projects p
             WHERE p.site_id = $1
               AND (
                    p.creator = $2
                    OR EXISTS (
                        SELECT 1 FROM studio_project_members m
                        WHERE m.project_id = p.id AND m.address = $2
                    )
               )
             ORDER BY p.created_at DESC, p.id ASC",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .fetch_all(self.db.pool())
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let pid: String = row.get(0);
            let member_rows = sqlx::query(
                "SELECT address, permission, added_at
                 FROM studio_project_members
                 WHERE project_id = $1
                 ORDER BY added_at ASC, address ASC",
            )
            .bind(&pid)
            .fetch_all(self.db.pool())
            .await?;
            let members = member_rows
                .into_iter()
                .map(|r| ProjectMemberDto {
                    address: r.get(0),
                    permission: r.get(1),
                    added_at: r.get(2),
                })
                .collect();
            out.push(ProjectDto {
                id: pid,
                name: row.get(1),
                description: row.get(2),
                status: row.get(3),
                creator: row.get(4),
                created_at: row.get(5),
                members,
            });
        }
        Ok(out)
    }

    pub async fn create_studio_project(
        &self,
        actor: &Actor,
        req: CreateProjectReq,
    ) -> FedResult<ProjectDto> {
        let name = if req.name.trim().is_empty() {
            return Err(FedError::BadRequest("Project name cannot be empty".into()));
        } else {
            req.name.trim().to_owned()
        };
        let creator = actor.address.as_canonical();
        let visible_creator = visible_identity_addr(&creator);
        let description = if req.description.trim().is_empty() {
            format!("Collaborative workspace managed by @{visible_creator}")
        } else {
            req.description.trim().to_owned()
        };
        let created_at = now_iso();
        let project_id = format!("proj-{}", short_hex(8));

        let mut seen = HashSet::new();
        seen.insert(creator.clone());
        let mut clean_members = Vec::new();
        for m in req.initial_members {
            let addr = Address::from_str(m.address.trim())
                .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?
                .as_canonical();
            if !seen.insert(addr.clone()) {
                continue;
            }
            let perm = validate_permission(&m.permission)?;
            clean_members.push((addr, perm.to_owned()));
        }

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO studio_projects
                (id, site_id, name, description, status, creator, created_at)
             VALUES ($1, $2, $3, $4, 'active', $5, $6)",
        )
        .bind(&project_id)
        .bind(self.site_id())
        .bind(&name)
        .bind(&description)
        .bind(&creator)
        .bind(&created_at)
        .execute(&mut *tx)
        .await?;

        for (addr, perm) in &clean_members {
            sqlx::query(
                "INSERT INTO studio_project_members (project_id, address, permission, added_at)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(&project_id)
            .bind(addr)
            .bind(perm)
            .bind(&created_at)
            .execute(&mut *tx)
            .await?;
        }

        // Seed initial Wiki home page.
        sqlx::query(
            "INSERT INTO studio_project_wiki
                (project_id, slug, group_name, title, body, updated_at, updated_by)
             VALUES ($1, 'home', 'Overview', $2, $3, $4, $5)",
        )
        .bind(&project_id)
        .bind(format!("{name} · Wiki Home"))
        .bind(format!("# {name}\n\n{description}\n\n- Creator: `@{visible_creator}`\n"))
        .bind(&created_at)
        .bind(&creator)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let dto = self.load_project_by_id(&project_id).await?;
        self.publish_studio_event(
            "project_created",
            None,
            Some(&project_id),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn update_studio_project(
        &self,
        actor: &Actor,
        project_id: &str,
        req: UpdateProjectReq,
    ) -> FedResult<ProjectDto> {
        let project = self.load_project_by_id(project_id).await?;
        if !can_manage_project_dto(&project, &actor.address.as_canonical()) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may update project settings".into(),
            ));
        }
        let next_name = match req.name {
            Some(n) => {
                let t = n.trim();
                if t.is_empty() {
                    return Err(FedError::BadRequest("Project name cannot be empty".into()));
                }
                t.to_owned()
            }
            None => project.name,
        };
        let next_desc = match req.description {
            Some(d) => d.trim().to_owned(),
            None => project.description,
        };
        let next_status = match req.status {
            Some(s) => {
                let t = s.trim();
                if !matches!(t, "active" | "archived") {
                    return Err(FedError::BadRequest(format!(
                        "Invalid project status '{t}' (expected active|archived)"
                    )));
                }
                t.to_owned()
            }
            None => project.status,
        };

        sqlx::query(
            "UPDATE studio_projects
             SET name = $3, description = $4, status = $5,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .bind(&next_name)
        .bind(&next_desc)
        .bind(&next_status)
        .execute(self.db.pool())
        .await?;

        let dto = self.load_project_by_id(project_id).await?;
        self.publish_studio_event(
            "project_updated",
            None,
            Some(project_id),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    async fn append_project_threads_event_tx(
        tx: &mut SqliteConnection,
        site_id: &str,
        project_id: &str,
        actor_addr: &str,
        action: &str,
    ) -> FedResult<()> {
        let thread_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM studio_threads WHERE site_id = $1 AND project_id = $2",
        )
        .bind(site_id)
        .bind(project_id)
        .fetch_all(&mut *tx)
        .await?;
        let now = now_iso();
        for tid in thread_ids {
            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, NULL, $5)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(&tid)
            .bind(actor_addr)
            .bind(action)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        Ok(())
    }

    pub async fn add_studio_project_member(
        &self,
        actor: &Actor,
        project_id: &str,
        req: UpsertMemberReq,
    ) -> FedResult<ProjectDto> {
        let project = self.load_project_by_id(project_id).await?;
        let actor_addr = actor.address.as_canonical();
        if !can_manage_project_dto(&project, &actor_addr) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may manage members".into(),
            ));
        }
        let target_addr = Address::from_str(req.address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?
            .as_canonical();
        if target_addr == project.creator {
            return Err(FedError::BadRequest(
                "Project creator already owns full permissions".into(),
            ));
        }
        let perm = validate_permission(&req.permission)?;
        let now = now_iso();

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO studio_project_members (project_id, address, permission, added_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (project_id, address) DO UPDATE SET
                permission = excluded.permission",
        )
        .bind(project_id)
        .bind(&target_addr)
        .bind(perm)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        Self::append_project_threads_event_tx(
            &mut *tx,
            self.site_id(),
            project_id,
            &actor_addr,
            &format!(
                "Granted @{} '{perm}' permission in {}",
                visible_identity_addr(&target_addr),
                project.name
            ),
        )
        .await?;
        tx.commit().await?;

        let dto = self.load_project_by_id(project_id).await?;
        self.publish_studio_event(
            "project_member_updated",
            None,
            Some(project_id),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn update_studio_project_member(
        &self,
        actor: &Actor,
        project_id: &str,
        member_address: &str,
        permission: &str,
    ) -> FedResult<ProjectDto> {
        let project = self.load_project_by_id(project_id).await?;
        let actor_addr = actor.address.as_canonical();
        if !can_manage_project_dto(&project, &actor_addr) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may manage members".into(),
            ));
        }
        let perm = validate_permission(permission)?;
        let target_addr = Address::from_str(member_address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?
            .as_canonical();

        let mut tx = self.db.begin_write().await?;
        let updated = sqlx::query(
            "UPDATE studio_project_members
             SET permission = $3
             WHERE project_id = $1 AND address = $2",
        )
        .bind(project_id)
        .bind(&target_addr)
        .bind(perm)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated == 0 {
            return Err(FedError::NotFound(format!(
                "Member '{target_addr}' not found in project '{project_id}'"
            )));
        }

        Self::append_project_threads_event_tx(
            &mut *tx,
            self.site_id(),
            project_id,
            &actor_addr,
            &format!(
                "Updated @{} permission to '{perm}' in {}",
                visible_identity_addr(&target_addr),
                project.name
            ),
        )
        .await?;
        tx.commit().await?;

        let dto = self.load_project_by_id(project_id).await?;
        self.publish_studio_event(
            "project_member_updated",
            None,
            Some(project_id),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn remove_studio_project_member(
        &self,
        actor: &Actor,
        project_id: &str,
        member_address: &str,
    ) -> FedResult<ProjectDto> {
        let project = self.load_project_by_id(project_id).await?;
        let actor_addr = actor.address.as_canonical();
        if !can_manage_project_dto(&project, &actor_addr) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may remove members".into(),
            ));
        }
        let target_addr = Address::from_str(member_address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?
            .as_canonical();
        if target_addr == project.creator {
            return Err(FedError::BadRequest(
                "Cannot remove the project creator".into(),
            ));
        }

        let mut tx = self.db.begin_write().await?;
        let deleted = sqlx::query(
            "DELETE FROM studio_project_members WHERE project_id = $1 AND address = $2",
        )
        .bind(project_id)
        .bind(&target_addr)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if deleted == 0 {
            return Err(FedError::NotFound(format!(
                "Member '{target_addr}' not found in project '{project_id}'"
            )));
        }

        Self::append_project_threads_event_tx(
            &mut *tx,
            self.site_id(),
            project_id,
            &actor_addr,
            &format!(
                "Removed @{} from project {}",
                visible_identity_addr(&target_addr),
                project.name
            ),
        )
        .await?;
        tx.commit().await?;

        let dto = self.load_project_by_id(project_id).await?;
        self.publish_studio_event(
            "project_member_updated",
            None,
            Some(project_id),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    // ========================================================================
    // Project Wiki
    // ========================================================================

    pub async fn list_global_wikis(
        &self,
        viewer: &Actor,
    ) -> FedResult<BTreeMap<String, Vec<ProjectWikiPageDto>>> {
        let visible_projects = self.list_visible_projects(viewer).await?;
        let mut out = BTreeMap::new();
        for proj in visible_projects {
            let pages = self.fetch_project_wiki_pages(&proj.id).await?;
            out.insert(proj.id, pages);
        }
        Ok(out)
    }

    async fn fetch_project_wiki_pages(&self, project_id: &str) -> FedResult<Vec<ProjectWikiPageDto>> {
        let rows = sqlx::query(
            "SELECT slug, group_name, title, body, updated_at, updated_by
             FROM studio_project_wiki
             WHERE project_id = $1
             ORDER BY CASE WHEN slug = 'home' THEN 0 ELSE 1 END, group_name ASC, slug ASC",
        )
        .bind(project_id)
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| ProjectWikiPageDto {
                slug: r.get(0),
                group: r.get(1),
                title: r.get(2),
                body: r.get(3),
                updated_at: r.get(4),
                updated_by: r.get(5),
            })
            .collect())
    }

    pub async fn list_project_wiki(
        &self,
        viewer: &Actor,
        project_id: &str,
    ) -> FedResult<Vec<ProjectWikiPageDto>> {
        let project = self.load_project_by_id(project_id).await?;
        if !can_view_project_dto(&project, &viewer.address.as_canonical()) {
            return Err(FedError::Forbidden(format!(
                "No read access to project '{project_id}'"
            )));
        }
        self.fetch_project_wiki_pages(project_id).await
    }

    pub async fn upsert_project_wiki_page(
        &self,
        actor: &Actor,
        project_id: &str,
        req: UpsertWikiPageReq,
    ) -> FedResult<ProjectWikiPageDto> {
        let project = self.load_project_by_id(project_id).await?;
        let actor_addr = actor.address.as_canonical();
        if !can_talk_project_dto(&project, &actor_addr) {
            return Err(FedError::Forbidden(
                "Read-only project members cannot edit wiki pages".into(),
            ));
        }

        let group = req
            .group
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Overview")
            .to_owned();
        let title = if req.title.trim().is_empty() {
            "Untitled Wiki Page".to_owned()
        } else {
            req.title.trim().to_owned()
        };
        let updated_at = now_iso();

        let existing_slugs: HashSet<String> = sqlx::query_scalar::<_, String>(
            "SELECT slug FROM studio_project_wiki WHERE project_id = $1",
        )
        .bind(project_id)
        .fetch_all(self.db.pool())
        .await?
        .into_iter()
        .collect();

        let slug = match req.slug.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(explicit) => sanitize_slug(explicit, "page"),
            None => {
                let base = sanitize_slug(&title, &format!("page-{}", short_hex(4)));
                if existing_slugs.contains(&base) {
                    format!("{base}-{}", short_hex(4))
                } else {
                    base
                }
            }
        };

        sqlx::query(
            "INSERT INTO studio_project_wiki
                (project_id, slug, group_name, title, body, updated_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (project_id, slug) DO UPDATE SET
                group_name = excluded.group_name,
                title = excluded.title,
                body = excluded.body,
                updated_at = excluded.updated_at,
                updated_by = excluded.updated_by",
        )
        .bind(project_id)
        .bind(&slug)
        .bind(&group)
        .bind(&title)
        .bind(&req.body)
        .bind(&updated_at)
        .bind(&actor_addr)
        .execute(self.db.pool())
        .await?;

        let page = ProjectWikiPageDto {
            slug,
            group,
            title,
            body: req.body,
            updated_at,
            updated_by: actor_addr,
        };
        self.publish_studio_event(
            "wiki_updated",
            None,
            Some(project_id),
            &serde_json::to_value(&page).unwrap_or(Value::Null),
        );
        Ok(page)
    }

    pub async fn delete_project_wiki_page(
        &self,
        actor: &Actor,
        project_id: &str,
        slug: &str,
    ) -> FedResult<()> {
        let project = self.load_project_by_id(project_id).await?;
        if !can_manage_project_dto(&project, &actor.address.as_canonical()) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may delete wiki pages".into(),
            ));
        }
        let mut tx = self.db.begin_write().await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM studio_project_wiki WHERE project_id = $1",
        )
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
        if count <= 1 {
            return Err(FedError::BadRequest(
                "Cannot delete the last wiki page of a project".into(),
            ));
        }
        let deleted = sqlx::query(
            "DELETE FROM studio_project_wiki WHERE project_id = $1 AND slug = $2",
        )
        .bind(project_id)
        .bind(slug)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if deleted == 0 {
            return Err(FedError::NotFound(format!(
                "Wiki page '{slug}' not found in project '{project_id}'"
            )));
        }
        tx.commit().await?;

        self.publish_studio_event(
            "wiki_deleted",
            None,
            Some(project_id),
            &json!({ "projectId": project_id, "slug": slug }),
        );
        Ok(())
    }

    // ========================================================================
    // Thread Hydration & Access Control
    // ========================================================================

    async fn hydrate_thread(&self, thread_id: &str) -> FedResult<ThreadDto> {
        let row = sqlx::query(
            "SELECT id, iid, project_id, host_site, title, status,
                    pinned, pinned_at, pinned_by, starter, labels_json,
                    summary_agent, summary, summary_updated_at,
                    created_at, updated_at
             FROM studio_threads
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread '{thread_id}' not found")))?;

        let part_rows = sqlx::query(
            "SELECT address, subscribed, trigger_policy
             FROM studio_thread_participants
             WHERE thread_id = $1
             ORDER BY rowid ASC",
        )
        .bind(thread_id)
        .fetch_all(self.db.pool())
        .await?;

        let participants: Vec<ParticipantSubscriptionDto> = part_rows
            .into_iter()
            .map(|r| ParticipantSubscriptionDto {
                address: r.get(0),
                subscribed: r.get::<i64, _>(1) != 0,
                trigger_policy: normalize_trigger_policy(r.get(2)),
            })
            .collect();

        // Receipts indexed by post_seq -> (unreadFor, unhandledMentionFor)
        let receipt_rows = sqlx::query(
            "SELECT post_seq, viewer_address, unread, unhandled_mention
             FROM studio_thread_post_receipts
             WHERE thread_id = $1 AND (unread != 0 OR unhandled_mention != 0)",
        )
        .bind(thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let mut unread_map: HashMap<i64, Vec<String>> = HashMap::new();
        let mut mention_map: HashMap<i64, Vec<String>> = HashMap::new();
        for rr in receipt_rows {
            let pseq: i64 = rr.get(0);
            let viewer: String = rr.get(1);
            if rr.get::<i64, _>(2) != 0 {
                unread_map.entry(pseq).or_default().push(viewer.clone());
            }
            if rr.get::<i64, _>(3) != 0 {
                mention_map.entry(pseq).or_default().push(viewer);
            }
        }

        let mut timeline_with_sort: Vec<(String, u8, i64, ThreadTimelineItemDto)> = Vec::new();

        let post_rows = sqlx::query(
            "SELECT rowid, id, seq, author, in_reply_to, body,
                    mentions_json, attachments_json, triggered_runs_json, created_at
             FROM studio_thread_posts
             WHERE thread_id = $1
             ORDER BY seq ASC",
        )
        .bind(thread_id)
        .fetch_all(self.db.pool())
        .await?;

        for pr in post_rows {
            let rowid: i64 = pr.get(0);
            let seq: i64 = pr.get(2);
            let created_at: String = pr.get(9);
            let mentions: Vec<String> =
                serde_json::from_str(pr.get::<&str, _>(6)).unwrap_or_default();
            let attachments: Vec<AttachmentDto> =
                serde_json::from_str(pr.get::<&str, _>(7)).unwrap_or_default();
            let triggered_runs: Vec<String> =
                serde_json::from_str(pr.get::<&str, _>(8)).unwrap_or_default();
            let unread_for = unread_map.remove(&seq);
            let unhandled_mention_for = mention_map.remove(&seq);

            timeline_with_sort.push((
                created_at.clone(),
                0,
                rowid,
                ThreadTimelineItemDto::Post(ThreadPostItemDto {
                    id: pr.get(1),
                    seq,
                    author: pr.get(3),
                    created_at,
                    in_reply_to: pr.get(4),
                    body: pr.get(5),
                    mentions,
                    attachments,
                    triggered_runs,
                    unread_for,
                    unhandled_mention_for,
                }),
            ));
        }

        let event_rows = sqlx::query(
            "SELECT rowid, id, actor, action, detail, created_at
             FROM studio_thread_events
             WHERE thread_id = $1
             ORDER BY created_at ASC, rowid ASC",
        )
        .bind(thread_id)
        .fetch_all(self.db.pool())
        .await?;

        for er in event_rows {
            let rowid: i64 = er.get(0);
            let created_at: String = er.get(5);
            timeline_with_sort.push((
                created_at.clone(),
                1,
                rowid,
                ThreadTimelineItemDto::Event(ThreadEventItemDto {
                    id: er.get(1),
                    created_at,
                    actor: er.get(2),
                    action: er.get(3),
                    detail: er.get(4),
                }),
            ));
        }

        let run_rows = sqlx::query(
            "SELECT r.rowid, r.id, r.run_id, r.agent, r.triggered_by_seq, r.status,
                    r.started_at, r.duration, r.summary, r.stream_preview, r.events_json,
                    r.produced_post_seq, r.usage_json, ft.status
             FROM studio_thread_runs r
             LEFT JOIN fed_turns ft ON ft.site_id = $2 AND ft.id = r.turn_id
             WHERE r.thread_id = $1
             ORDER BY r.started_at ASC, r.rowid ASC",
        )
        .bind(thread_id)
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        for rr in run_rows {
            let rowid: i64 = rr.get(0);
            let run_status: String = rr.get(5);
            let started_at: String = rr.get(6);
            let turn_status: Option<String> = rr.get(13);
            let events: Vec<RunToolEventDto> =
                serde_json::from_str(rr.get::<&str, _>(10)).unwrap_or_default();
            let usage: Option<RunUsageMetricsDto> = rr
                .get::<Option<String>, _>(12)
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok());
            timeline_with_sort.push((
                started_at.clone(),
                2,
                rowid,
                ThreadTimelineItemDto::Run(ThreadRunItemDto {
                    id: rr.get(1),
                    run_id: rr.get(2),
                    agent: rr.get(3),
                    triggered_by_seq: rr.get(4),
                    delivery_stage: map_turn_delivery_stage(&run_status, turn_status.as_deref()),
                    status: run_status,
                    started_at,
                    duration: rr.get(7),
                    summary: rr.get(8),
                    stream_preview: rr.get(9),
                    events,
                    produced_post_seq: rr.get(11),
                    usage,
                }),
            ));
        }

        timeline_with_sort.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)).then(a.2.cmp(&b.2)));
        let items = timeline_with_sort.into_iter().map(|t| t.3).collect();

        let labels: Vec<String> = serde_json::from_str(row.get::<&str, _>(10)).unwrap_or_default();
        let pinned_val = row.get::<i64, _>(6) != 0;

        Ok(ThreadDto {
            id: row.get(0),
            iid: row.get(1),
            project_id: row.get(2),
            host_site: row.get(3),
            title: row.get(4),
            status: row.get(5),
            pinned: if pinned_val { Some(true) } else { None },
            pinned_at: row.get(7),
            pinned_by: row.get(8),
            starter: row.get(9),
            created_at: row.get(14),
            updated_at: row.get(15),
            labels,
            summary_agent: row.get(11),
            summary: row.get(12),
            summary_updated_at: row.get(13),
            participants,
            items,
        })
    }

    async fn check_thread_access(
        &self,
        thread: &ThreadDto,
        viewer_addr: &str,
    ) -> FedResult<(bool, bool, Option<ProjectDto>)> {
        let first_post_author = thread.items.iter().find_map(|item| match item {
            ThreadTimelineItemDto::Post(p) => Some(p.author.as_str()),
            _ => None,
        });
        let is_participant = thread.starter == viewer_addr
            || first_post_author == Some(viewer_addr)
            || thread
                .participants
                .iter()
                .any(|p| p.address == viewer_addr && p.subscribed)
            || thread.items.iter().any(|item| match item {
                ThreadTimelineItemDto::Post(p) => p.mentions.iter().any(|m| m == viewer_addr),
                _ => false,
            });

        if let Some(pid) = thread.project_id.as_deref() {
            let Ok(proj) = self.load_project_by_id(pid).await else {
                return Ok((false, false, None));
            };
            let mut can_read = can_view_project_dto(&proj, viewer_addr);
            let mut can_talk = can_talk_project_dto(&proj, viewer_addr);
            if !can_read && is_participant {
                let is_local_agent: bool = sqlx::query_scalar::<_, i64>(
                    "SELECT (
                        EXISTS(SELECT 1 FROM studio_agents WHERE site_id = $1 AND address = $2)
                        OR EXISTS(SELECT 1 FROM fed_correspondents WHERE site_id = $1 AND address = $2 AND kind = 'conversation')
                    )",
                )
                .bind(self.site_id())
                .bind(viewer_addr)
                .fetch_one(self.db.pool())
                .await
                .unwrap_or(0)
                    != 0;
                if is_local_agent {
                    can_read = true;
                    can_talk = true;
                }
            }
            return Ok((can_read, can_talk, Some(proj)));
        }

        Ok((is_participant, is_participant, None))
    }

    pub async fn get_agent_thread_context(
        &self,
        actor: &Actor,
        input_snapshot_json: &str,
        link_or_thread_id: Option<&str>,
        before_seq: Option<i64>,
        limit: i64,
    ) -> FedResult<Value> {
        let snap: Value = serde_json::from_str(input_snapshot_json).unwrap_or(Value::Null);
        let meta = snap.get("payload").and_then(|p| p.get("metadata"));
        let snap_thread_id = meta
            .and_then(|m| m.get("studio_thread_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let snap_post_seq = meta
            .and_then(|m| m.get("studio_post_seq"))
            .and_then(Value::as_i64);

        let (parsed_tid, parsed_seq) = link_or_thread_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(parse_thread_wake_link)
            .unwrap_or((None, None));

        let target_thread_id = parsed_tid
            .or_else(|| snap_thread_id.clone())
            .ok_or_else(|| {
                FedError::BadRequest(
                    "No thread_id or wake link provided and current turn has no Studio thread metadata"
                        .into(),
                )
            })?;
        let focus_seq = parsed_seq.or_else(|| {
            if snap_thread_id.as_deref() == Some(target_thread_id.as_str()) {
                snap_post_seq
            } else {
                None
            }
        });

        let thread = self.hydrate_thread(&target_thread_id).await?;
        let same_wake_thread = snap_thread_id.as_deref() == Some(target_thread_id.as_str());
        if !same_wake_thread {
            let (can_read, _, _) = self
                .check_thread_access(&thread, &actor.address.as_canonical())
                .await?;
            if !can_read {
                return Err(FedError::Forbidden(format!(
                    "Agent '{}' does not have read access to thread '{}'",
                    actor.address, target_thread_id
                )));
            }
        }

        let mut all_posts: Vec<ThreadPostItemDto> = thread
            .items
            .iter()
            .filter_map(|item| match item {
                ThreadTimelineItemDto::Post(p) => Some(p.clone()),
                _ => None,
            })
            .collect();
        let total_posts = all_posts.len();
        let wake_post = focus_seq.and_then(|seq| all_posts.iter().find(|p| p.seq == seq).cloned());

        if let Some(upper) = before_seq {
            all_posts.retain(|p| p.seq <= upper);
        }
        let max_posts = limit.clamp(1, 200) as usize;
        if all_posts.len() > max_posts {
            all_posts = all_posts.split_off(all_posts.len() - max_posts);
        }

        let frag = focus_seq
            .map(|seq| format!("#post-{seq}"))
            .unwrap_or_default();
        let wake_link = format!("misaka-thread://{}/{}{}", self.site_id(), thread.id, frag);
        let thread_path = format!("/threads/{}{}", thread.id, frag);

        Ok(json!({
            "thread_id": thread.id,
            "iid": thread.iid,
            "title": thread.title,
            "status": thread.status,
            "project_id": thread.project_id,
            "host_site": thread.host_site,
            "summary": thread.summary,
            "wake_link": wake_link,
            "thread_path": thread_path,
            "wake_post_seq": focus_seq,
            "wake_post": wake_post,
            "participants": thread.participants,
            "total_posts": total_posts,
            "posts": all_posts,
        }))
    }

    pub async fn list_visible_threads(&self, viewer: &Actor) -> FedResult<Vec<ThreadDto>> {
        let viewer_addr = viewer.address.as_canonical();
        let thread_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM studio_threads
             WHERE site_id = $1
             ORDER BY updated_at DESC, iid DESC",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut visible = Vec::new();
        for tid in thread_ids {
            let dto = self.hydrate_thread(&tid).await?;
            let (can_read, _, _) = self.check_thread_access(&dto, &viewer_addr).await?;
            if can_read {
                visible.push(dto);
            }
        }
        Ok(visible)
    }

    pub async fn require_thread_access(
        &self,
        viewer: &Actor,
        thread_id: &str,
        write: bool,
    ) -> FedResult<ThreadDto> {
        let dto = self.hydrate_thread(thread_id).await?;
        let (can_read, can_talk, _) = self
            .check_thread_access(&dto, &viewer.address.as_canonical())
            .await?;
        if !can_read || (write && !can_talk) {
            return Err(FedError::Forbidden(format!(
                "No {} access to thread '{thread_id}'",
                if write { "talk" } else { "read" }
            )));
        }
        Ok(dto)
    }

    pub async fn get_studio_thread(&self, viewer: &Actor, thread_id: &str) -> FedResult<ThreadDto> {
        self.require_thread_access(viewer, thread_id, false).await
    }

    pub async fn create_studio_thread(
        &self,
        actor: &Actor,
        req: CreateThreadReq,
    ) -> FedResult<ThreadDto> {
        let prompt = req.prompt.trim().to_owned();
        if prompt.is_empty() {
            return Err(FedError::BadRequest(
                "Initial thread prompt cannot be empty".into(),
            ));
        }
        let actor_addr = actor.address.as_canonical();
        if let Some(pid) = req.project_id.as_deref() {
            let proj = self.load_project_by_id(pid).await?;
            if !can_talk_project_dto(&proj, &actor_addr) {
                return Err(FedError::Forbidden(format!(
                    "No talk access in project '{pid}'"
                )));
            }
        }

        let title = if req.title.trim().is_empty() {
            derive_thread_title(&prompt)
        } else {
            req.title.trim().to_owned()
        };
        let created_at = now_iso();
        let labels_json = to_json(&req.labels)?;

        let mut tx = self.db.begin_write().await?;
        let next_iid: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(iid), 0) + 1 FROM studio_threads WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_one(&mut *tx)
        .await?;
        let candidate_id = format!("th-{next_iid}");
        let exists: bool = sqlx::query_scalar::<_, i64>(
            "SELECT EXISTS (SELECT 1 FROM studio_threads WHERE id = $1)",
        )
        .bind(&candidate_id)
        .fetch_one(&mut *tx)
        .await?
            != 0;
        let thread_id = if exists {
            format!("th-{next_iid}-{}", short_hex(4))
        } else {
            candidate_id
        };

        sqlx::query(
            "INSERT INTO studio_threads
                (id, site_id, iid, project_id, host_site, title, status, starter,
                 labels_json, summary_agent, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, 'open', $7, $8, $9, $10, $10)",
        )
        .bind(&thread_id)
        .bind(self.site_id())
        .bind(next_iid)
        .bind(&req.project_id)
        .bind(&actor.address.site)
        .bind(&title)
        .bind(&actor_addr)
        .bind(&labels_json)
        .bind(&req.summary_agent)
        .bind(&created_at)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_participants
                (thread_id, address, subscribed, trigger_policy)
             VALUES ($1, $2, 1, NULL)",
        )
        .bind(&thread_id)
        .bind(&actor_addr)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let mut post_body = prompt;
        if let Some(mut spawn_req) = req.spawn_agent {
            spawn_req.origin_thread_id = Some(thread_id.clone());
            match self.spawn_studio_agent(actor, spawn_req, None).await {
                Ok(spawned) => {
                    let already_mentioned = parse_studio_mentions(&post_body, std::slice::from_ref(&spawned))
                        .iter()
                        .any(|addr| addr == &spawned.address);
                    if !already_mentioned {
                        post_body = format!("@{} {}", spawned.address, post_body);
                    }
                }
                Err(err) => {
                    let _ = sqlx::query("DELETE FROM studio_threads WHERE site_id = $1 AND id = $2")
                        .bind(self.site_id())
                        .bind(&thread_id)
                        .execute(self.db.pool())
                        .await;
                    return Err(err);
                }
            }
        }

        if let Ok(all_ids) = self.list_studio_identities(None).await {
            for mentioned_addr in parse_studio_mentions(&post_body, &all_ids) {
                let _ = sqlx::query(
                    "UPDATE studio_agents
                     SET origin_thread_id = $1
                     WHERE site_id = $2 AND address = $3
                       AND origin_thread_id IS NULL AND creator_address = $4",
                )
                .bind(&thread_id)
                .bind(self.site_id())
                .bind(&mentioned_addr)
                .bind(&actor_addr)
                .execute(self.db.pool())
                .await;
            }
        }

        let dto = self
            .submit_studio_post(
                actor,
                &thread_id,
                SubmitPostReq {
                    body: post_body,
                    in_reply_to: None,
                    attachments: Vec::new(),
                    skipped_agents: Vec::new(),
                    skipped_humans: Vec::new(),
                    skipped_targets: Vec::new(),
                },
            )
            .await?;

        self.publish_studio_event(
            "thread_created",
            Some(&thread_id),
            req.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn update_studio_thread(
        &self,
        actor: &Actor,
        thread_id: &str,
        req: UpdateThreadReq,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to update this thread".into(),
            ));
        }

        let mut next_title = thread.title.clone();
        if let Some(t) = req.title {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                return Err(FedError::BadRequest("Thread title cannot be empty".into()));
            }
            next_title = trimmed.to_owned();
        }

        let mut next_status = thread.status.clone();
        let mut status_event = None;
        if let Some(s) = req.status {
            let trimmed = s.trim();
            if !matches!(trimmed, "open" | "closed") {
                return Err(FedError::BadRequest(format!(
                    "Invalid thread status '{trimmed}' (expected open|closed)"
                )));
            }
            if trimmed != next_status {
                status_event = Some(if trimmed == "closed" {
                    format!("Closed thread #{}", thread.iid)
                } else {
                    format!("Reopened thread #{}", thread.iid)
                });
                next_status = trimmed.to_owned();
            }
        }

        let mut next_project_id = thread.project_id.clone();
        let mut move_event = None;
        let mut clear_pin = false;
        if let Some(target_proj_opt) = req.project_id {
            if let Some(ref pid) = target_proj_opt {
                let target_proj = self.load_project_by_id(pid).await?;
                if !can_talk_project_dto(&target_proj, &actor_addr) {
                    return Err(FedError::Forbidden(format!(
                        "No talk permission in target project '{pid}'"
                    )));
                }
                if next_project_id.as_deref() != Some(pid.as_str()) {
                    move_event = Some(format!("Moved thread into project '{}'", target_proj.name));
                    clear_pin = true;
                }
            } else if next_project_id.is_some() {
                move_event = Some("Moved thread out of project to direct participants".into());
                clear_pin = true;
            }
            next_project_id = target_proj_opt;
        }

        let next_labels = req.labels.unwrap_or(thread.labels);
        let labels_json = to_json(&next_labels)?;
        let now = now_iso();

        let mut tx = self.db.begin_write().await?;
        if clear_pin {
            sqlx::query(
                "UPDATE studio_threads
                 SET title = $3, status = $4, project_id = $5, labels_json = $6,
                     pinned = 0, pinned_at = NULL, pinned_by = NULL, updated_at = $7
                 WHERE site_id = $1 AND id = $2",
            )
            .bind(self.site_id())
            .bind(thread_id)
            .bind(&next_title)
            .bind(&next_status)
            .bind(&next_project_id)
            .bind(&labels_json)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE studio_threads
                 SET title = $3, status = $4, project_id = $5, labels_json = $6, updated_at = $7
                 WHERE site_id = $1 AND id = $2",
            )
            .bind(self.site_id())
            .bind(thread_id)
            .bind(&next_title)
            .bind(&next_status)
            .bind(&next_project_id)
            .bind(&labels_json)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        for ev_action in status_event.into_iter().chain(move_event.into_iter()) {
            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, NULL, $5)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(thread_id)
            .bind(&actor_addr)
            .bind(ev_action)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "thread_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn set_studio_thread_pinned(
        &self,
        actor: &Actor,
        thread_id: &str,
        pinned: bool,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let pid = thread.project_id.as_deref().ok_or_else(|| {
            FedError::BadRequest("Only project threads can be project-pinned".into())
        })?;
        let project = self.load_project_by_id(pid).await?;
        if !can_manage_project_dto(&project, &actor_addr) {
            return Err(FedError::Forbidden(
                "Only project creator or admin may pin threads".into(),
            ));
        }

        let now = now_iso();
        let (pinned_at, pinned_by) = if pinned {
            (Some(now.clone()), Some(actor_addr.clone()))
        } else {
            (None, None)
        };

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE studio_threads
             SET pinned = $3, pinned_at = $4, pinned_by = $5
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(pinned)
        .bind(&pinned_at)
        .bind(&pinned_by)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, NULL, $5)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(if pinned {
            format!("Pinned thread #{}", thread.iid)
        } else {
            format!("Unpinned thread #{}", thread.iid)
        })
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "thread_pinned",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    // ========================================================================
    // Post Submission, @mention Routing, Gate Checks & Turn Watcher Bridge
    // ========================================================================

    async fn resolve_agent_target_address(
        &self,
        thread_id: &str,
        agent_identity: &StudioIdentityDto,
    ) -> FedResult<Address> {
        let agent_addr = Address::from_str(&agent_identity.address)?;
        if agent_addr.site != self.site_id() {
            return Ok(agent_addr);
        }

        // If already registered in `fed_correspondents` (e.g. published service/conversation),
        // target it directly; otherwise create a thread-scoped local conversation slug.
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT kind FROM fed_correspondents WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(agent_addr.as_canonical())
        .fetch_optional(self.db.pool())
        .await?;

        if existing.is_some() {
            return Ok(agent_addr);
        }

        let conv_local = format!(
            "{}-{}",
            sanitize_local_part(&agent_identity.name, "agent"),
            sanitize_local_part(thread_id, "thread")
        );
        let conv_addr = Address::new(conv_local, self.site_id())
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let mut caps = serde_json::Map::new();
        if let Some(h) = &agent_identity.harness {
            caps.insert("harness".into(), json!(h));
        }
        if let Some(m) = &agent_identity.model {
            caps.insert("model".into(), json!(m));
        }
        let caps_str = to_json(&Value::Object(caps))?;
        sqlx::query(
            "INSERT INTO fed_correspondents
                (id, site_id, address, kind, description, capabilities, published, last_harness)
             VALUES ($1, $2, $3, 'conversation', $4, $5, 0, $6)
             ON CONFLICT (site_id, address) DO NOTHING",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(self.site_id())
        .bind(conv_addr.as_canonical())
        .bind(&agent_identity.role)
        .bind(&caps_str)
        .bind(&agent_identity.harness)
        .execute(self.db.pool())
        .await?;

        Ok(conv_addr)
    }

    pub async fn submit_studio_post(
        &self,
        actor: &Actor,
        thread_id: &str,
        req: SubmitPostReq,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, project_opt) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission in this thread".into(),
            ));
        }

        let body = req.body.trim().to_owned();
        if body.is_empty() && req.attachments.is_empty() {
            return Err(FedError::BadRequest(
                "Post body and attachments cannot both be empty".into(),
            ));
        }

        let identities = self.list_studio_identities(None).await?;
        let active_identities: Vec<StudioIdentityDto> = identities
            .iter()
            .filter(|i| !i.archived)
            .cloned()
            .collect();
        let id_by_addr: HashMap<String, StudioIdentityDto> = active_identities
            .iter()
            .map(|id| (id.address.clone(), id.clone()))
            .collect();
        let mentions = parse_studio_mentions(&body, &active_identities);

        let mut skipped_agents: HashSet<String> = req.skipped_agents.into_iter().collect();
        let mut skipped_humans: HashSet<String> = req.skipped_humans.into_iter().collect();
        for skipped in req.skipped_targets {
            skipped_agents.insert(skipped.clone());
            skipped_humans.insert(skipped);
        }

        // Compute wake targets: (address, is_mention)
        let mut wake_agents: Vec<(String, bool)> = Vec::new();
        let mut seen_agents = HashSet::new();
        let mut wake_humans: Vec<(String, bool)> = Vec::new();
        let mut seen_humans = HashSet::new();

        for m_addr in &mentions {
            if m_addr == &actor_addr {
                continue;
            }
            let Some(id) = id_by_addr.get(m_addr) else {
                continue;
            };
            if id.kind == "agent" {
                if !id.archived && seen_agents.insert(m_addr.clone()) {
                    wake_agents.push((m_addr.clone(), true));
                }
            } else if seen_humans.insert(m_addr.clone()) {
                wake_humans.push((m_addr.clone(), true));
            }
        }

        for p in &thread.participants {
            if !p.subscribed || p.address == actor_addr {
                continue;
            }
            let Some(id) = id_by_addr.get(&p.address) else {
                continue;
            };
            if id.kind == "agent" {
                if !id.archived
                    && matches!(p.trigger_policy.as_deref(), Some("free") | Some("auto"))
                    && seen_agents.insert(p.address.clone())
                {
                    wake_agents.push((p.address.clone(), false));
                }
            } else if seen_humans.insert(p.address.clone()) {
                wake_humans.push((p.address.clone(), false));
            }
        }

        let active_agents: Vec<(String, bool)> = wake_agents
            .iter()
            .filter(|(addr, _)| !skipped_agents.contains(addr))
            .cloned()
            .collect();
        let active_humans: Vec<(String, bool)> = wake_humans
            .iter()
            .filter(|(addr, _)| !skipped_humans.contains(addr))
            .cloned()
            .collect();

        let now = now_iso();
        let mut extra_events: Vec<(String, String, Option<String>)> = Vec::new();

        let mut tx = self.db.begin_write().await?;

        // Mark existing unread / unhandled mentions as handled for the author posting now.
        sqlx::query(
            "UPDATE studio_thread_post_receipts
             SET unread = 0, unhandled_mention = 0
             WHERE thread_id = $1 AND viewer_address = $2",
        )
        .bind(thread_id)
        .bind(&actor_addr)
        .execute(&mut *tx)
        .await?;

        let next_seq: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) + 1
             FROM studio_thread_posts
             WHERE thread_id = $1",
        )
        .bind(thread_id)
        .fetch_one(&mut *tx)
        .await?;

        // Ensure author is subscribed.
        let author_was_sub: Option<i64> = sqlx::query_scalar(
            "SELECT subscribed FROM studio_thread_participants
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(thread_id)
        .bind(&actor_addr)
        .fetch_optional(&mut *tx)
        .await?;
        if author_was_sub != Some(1) {
            sqlx::query(
                "INSERT INTO studio_thread_participants (thread_id, address, subscribed, trigger_policy)
                 VALUES ($1, $2, 1, NULL)
                 ON CONFLICT (thread_id, address) DO UPDATE SET subscribed = 1",
            )
            .bind(thread_id)
            .bind(&actor_addr)
            .execute(&mut *tx)
            .await?;
            extra_events.push((actor_addr.clone(), "Joined and subscribed to thread".into(), None));
        }

        // Update human participants & create receipts.
        let mut human_receipts: Vec<(String, bool)> = Vec::new();
        for (h_addr, is_mention) in &active_humans {
            if let Some(ref proj) = project_opt
                && !can_view_project_dto(proj, h_addr)
            {
                if *is_mention {
                    extra_events.push((
                        "system".into(),
                        format!(
                            "Cannot notify @{} (not a project member)",
                            visible_identity_addr(h_addr)
                        ),
                        None,
                    ));
                }
                continue;
            }
            human_receipts.push((h_addr.clone(), *is_mention));
            if *is_mention {
                let was_sub: Option<i64> = sqlx::query_scalar(
                    "SELECT subscribed FROM studio_thread_participants
                     WHERE thread_id = $1 AND address = $2",
                )
                .bind(thread_id)
                .bind(h_addr)
                .fetch_optional(&mut *tx)
                .await?;
                if was_sub != Some(1) {
                    sqlx::query(
                        "INSERT INTO studio_thread_participants (thread_id, address, subscribed, trigger_policy)
                         VALUES ($1, $2, 1, NULL)
                         ON CONFLICT (thread_id, address) DO UPDATE SET subscribed = 1",
                    )
                    .bind(thread_id)
                    .bind(h_addr)
                    .execute(&mut *tx)
                    .await?;
                    extra_events.push((
                        actor_addr.clone(),
                        format!("Mentioned and subscribed @{}", visible_identity_addr(h_addr)),
                        None,
                    ));
                }
            }
        }

        // Update mentioned agent participants.
        for (a_addr, is_mention) in &active_agents {
            if *is_mention {
                let row = sqlx::query(
                    "SELECT subscribed, trigger_policy
                     FROM studio_thread_participants
                     WHERE thread_id = $1 AND address = $2",
                )
                .bind(thread_id)
                .bind(a_addr)
                .fetch_optional(&mut *tx)
                .await?;
                match row {
                    None => {
                        sqlx::query(
                            "INSERT INTO studio_thread_participants
                                (thread_id, address, subscribed, trigger_policy)
                             VALUES ($1, $2, 1, 'mention')",
                        )
                        .bind(thread_id)
                        .bind(a_addr)
                        .execute(&mut *tx)
                        .await?;
                        extra_events.push((
                            actor_addr.clone(),
                            format!("Subscribed @{} (policy: mention)", visible_identity_addr(a_addr)),
                            None,
                        ));
                    }
                    Some(r) if r.get::<i64, _>(0) == 0 => {
                        let policy = normalize_trigger_policy(r.get::<Option<String>, _>(1))
                            .unwrap_or_else(|| "mention".into());
                        sqlx::query(
                            "UPDATE studio_thread_participants
                             SET subscribed = 1, trigger_policy = $3
                             WHERE thread_id = $1 AND address = $2",
                        )
                        .bind(thread_id)
                        .bind(a_addr)
                        .bind(policy)
                        .execute(&mut *tx)
                        .await?;
                    }
                    _ => {}
                }
            }
        }

        let skipped_list: Vec<String> = skipped_agents
            .iter()
            .chain(skipped_humans.iter())
            .cloned()
            .collect();
        if !skipped_list.is_empty() {
            extra_events.push((
                actor_addr.clone(),
                format!(
                    "Skipped wake in #{next_seq}: {}",
                    skipped_list
                        .iter()
                        .map(|a| format!("@{}", visible_identity_addr(a)))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                None,
            ));
        }

        let post_id = format!("msg-{}", short_hex(8));
        let mentions_json = to_json(&mentions)?;
        let attachments_json = to_json(&req.attachments)?;

        sqlx::query(
            "INSERT INTO studio_thread_posts
                (id, thread_id, seq, author, in_reply_to, body,
                 mentions_json, attachments_json, triggered_runs_json, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, '[]', $9)",
        )
        .bind(&post_id)
        .bind(thread_id)
        .bind(next_seq)
        .bind(&actor_addr)
        .bind(req.in_reply_to)
        .bind(&body)
        .bind(&mentions_json)
        .bind(&attachments_json)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for (h_addr, is_mention) in &human_receipts {
            sqlx::query(
                "INSERT INTO studio_thread_post_receipts
                    (thread_id, post_seq, viewer_address, unread, unhandled_mention)
                 VALUES ($1, $2, $3, 1, $4)
                 ON CONFLICT (thread_id, post_seq, viewer_address) DO UPDATE SET
                    unread = 1,
                    unhandled_mention = MAX(studio_thread_post_receipts.unhandled_mention, excluded.unhandled_mention)",
            )
            .bind(thread_id)
            .bind(next_seq)
            .bind(h_addr)
            .bind(*is_mention)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "UPDATE studio_threads SET updated_at = $3 WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        for (ev_actor, ev_action, ev_detail) in extra_events {
            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(thread_id)
            .bind(&ev_actor)
            .bind(&ev_action)
            .bind(&ev_detail)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;

        // Dispatch active agents (outside the write tx so `submit_message` can acquire its own tx).
        if !active_agents.is_empty() {
            let gate_policy = self.get_studio_gate_policy().await?;
            let attachment_paths: Vec<String> =
                req.attachments.iter().map(|a| a.path.clone()).collect();
            let attachment_refs = self.resolve_attachment_refs(&req.attachments).await;

            for (agent_addr_str, is_mention) in active_agents {
                let Some(agent_identity) = id_by_addr.get(&agent_addr_str).cloned() else {
                    continue;
                };
                if agent_identity.archived {
                    continue;
                }
                let _ = self
                    .dispatch_agent_for_post(
                        actor,
                        None,
                        &thread,
                        next_seq,
                        &body,
                        is_mention,
                        false,
                        &attachment_paths,
                        &attachment_refs,
                        &agent_identity,
                        &gate_policy,
                    )
                    .await?;
            }
        }

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "post_created",
            Some(thread_id),
            dto.project_id.as_deref(),
            &json!({ "threadId": thread_id, "seq": next_seq }),
        );
        Ok(dto)
    }

    async fn resolve_attachment_refs(&self, attachments: &[AttachmentDto]) -> Vec<AttachmentManifest> {
        let mut out = Vec::new();
        for att in attachments {
            if let Some(rest) = att.uri.strip_prefix("misaka-blob://sha256/")
                && let Some((sha, _)) = rest.split_once('/')
                && let Ok(Some((mt, size_bytes))) = self.stat_blob(sha).await
            {
                out.push(AttachmentManifest {
                    name: att.name.clone(),
                    media_type: mt,
                    size_bytes,
                    sha256: sha.to_ascii_lowercase(),
                });
            }
        }
        out
    }

    async fn build_agent_turn_prompt(
        &self,
        thread: &ThreadDto,
        agent_addr: &str,
        post_seq: i64,
        latest_body: &str,
        trigger_is_mention: bool,
        triggered_by_agent: bool,
    ) -> FedResult<String> {
        let last_seen: i64 = sqlx::query_scalar::<_, Option<i64>>(
            "SELECT last_seen_post_seq
             FROM studio_thread_participants
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(&thread.id)
        .bind(agent_addr)
        .fetch_optional(self.db.pool())
        .await?
        .flatten()
        .unwrap_or(0);

        let unseen_rows = sqlx::query(
            "SELECT seq, author, body
             FROM studio_thread_posts
             WHERE thread_id = $1 AND seq > $2 AND seq <= $3
             ORDER BY seq ASC",
        )
        .bind(&thread.id)
        .bind(last_seen)
        .bind(post_seq)
        .fetch_all(self.db.pool())
        .await?;

        let mut parts: Vec<String> = Vec::new();
        let prior_posts: Vec<(i64, String, String)> = unseen_rows
            .into_iter()
            .filter_map(|r| {
                let s: i64 = r.get(0);
                if s < post_seq {
                    Some((s, r.get(1), r.get(2)))
                } else {
                    None
                }
            })
            .collect();

        if !prior_posts.is_empty() {
            parts.push(format!(
                "Thread #{} ({}) — unseen thread context since your last turn:",
                thread.iid, thread.title
            ));
            for (seq, author, text) in prior_posts {
                parts.push(format!(
                    "[#{} @{}]: {}",
                    seq,
                    visible_identity_addr(&author),
                    text.trim()
                ));
            }
            parts.push("---".to_owned());
        }

        parts.push(latest_body.to_owned());

        if !trigger_is_mention || triggered_by_agent {
            parts.push(
                "[Studio Collaboration Note: You share this thread workspace and context with other participants. If you have nothing substantive or new to add to this turn, respond with exact `[NO_REPLY]` and nothing else.]"
                    .to_owned(),
            );
        }

        Ok(parts.join("\n"))
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_agent_for_post<'a>(
        &'a self,
        actor: &'a Actor,
        requester_override: Option<&'a Address>,
        thread: &'a ThreadDto,
        post_seq: i64,
        body: &'a str,
        trigger_is_mention: bool,
        triggered_by_agent: bool,
        attachment_paths: &'a [String],
        attachment_refs: &'a [AttachmentManifest],
        agent_identity: &'a StudioIdentityDto,
        gate_policy: &'a MailGatePolicyDto,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = FedResult<Option<String>>> + Send + 'a>> {
        Box::pin(async move {
        if agent_identity.archived {
            return Ok(None);
        }
        let target_conv = self
            .resolve_agent_target_address(&thread.id, agent_identity)
            .await?;
        let agent_addr = Address::from_str(&agent_identity.address)
            .unwrap_or_else(|_| target_conv.clone());
        let resource_addr = agent_identity
            .worker_address
            .as_deref()
            .and_then(|s| Address::from_str(s).ok())
            .unwrap_or_else(|| agent_addr.clone());

        let actor_addr = actor.address.as_canonical();
        let effective_requester = requester_override
            .cloned()
            .unwrap_or_else(|| actor.address.clone());
        let requester_addr_str = effective_requester.as_canonical();

        let sender_harness = if actor.is_human {
            "studio-web".to_owned()
        } else {
            "misaka".to_owned()
        };
        let sender_site = effective_requester.site.clone();
        let recipient_harness = agent_identity
            .harness
            .clone()
            .unwrap_or_else(|| "misaka".into());
        let recipient_site = resource_addr.site.clone();

        // Evaluate resource ownership & share policy for the requesting human.
        let mut conn = self.db.pool().acquire().await?;
        let outbound_decision = self
            .evaluate_outbound_resource_access_tx(&mut conn, &effective_requester, &resource_addr)
            .await?;
        let mut resolved_sponsor = match &outbound_decision {
            OutboundResourceDecision::Allowed { sponsor } => sponsor.clone(),
            OutboundResourceDecision::NeedsApproval { .. } => None,
        };

        let mut hold_reasons: Vec<String> = Vec::new();
        let mut hold_approvers: Vec<String> = Vec::new();
        if let OutboundResourceDecision::NeedsApproval { owners, reason } = outbound_decision {
            for owner in &owners {
                let _ = self
                    .record_resource_request_tx(
                        &mut conn,
                        &resource_addr,
                        owner,
                        &effective_requester,
                    )
                    .await;
                let owner_str = owner.as_canonical();
                if !hold_approvers.contains(&owner_str) {
                    hold_approvers.push(owner_str);
                }
            }
            hold_reasons.push(reason);
        } else if resolved_sponsor.is_none() {
            resolved_sponsor = self
                .resolve_outbound_sponsor_tx(&mut conn, &effective_requester, &agent_addr)
                .await?;
        }
        drop(conn);

        if resource_addr.site == self.site_id() || agent_addr.site == self.site_id() {
            let access_decision = self
                .evaluate_agent_access(
                    &resource_addr,
                    &actor.address,
                    Some(&effective_requester),
                    resolved_sponsor.as_ref(),
                )
                .await?;
            if let Some(deny_reason) = access_decision.denied_reason()
                && hold_reasons.is_empty()
            {
                let now = now_iso();
                sqlx::query(
                    "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                     VALUES ($1, $2, 'access-guard', $3, $4, $5)",
                )
                .bind(format!("ev-{}", short_hex(8)))
                .bind(&thread.id)
                .bind(format!(
                    "Blocked dispatch to @{}",
                    visible_identity_addr(&agent_identity.address)
                ))
                .bind(&deny_reason)
                .bind(&now)
                .execute(self.db.pool())
                .await?;
                return Ok(None);
            }
            if let Some(access_hold) = access_decision.hold_reason()
                && hold_reasons.is_empty()
            {
                hold_reasons.push(access_hold);
                if let Some(app_list) = match access_decision {
                    crate::federation::peering::AgentAccessDecision::Hold { approvers, .. } => {
                        Some(approvers)
                    }
                    _ => None,
                } {
                    for a in app_list {
                        if !hold_approvers.contains(&a) {
                            hold_approvers.push(a);
                        }
                    }
                }
            }
        }

        if let Some(ps) = gate_policy.paused_senders.get(&actor_addr)
            && ps.paused
        {
            hold_reasons.push(if ps.reason.is_empty() {
                "Sender paused by human stop control".into()
            } else {
                ps.reason.clone()
            });
        }
        let inbound_held = gate_policy
            .inbound_hold_targets
            .get(&agent_identity.address)
            .copied()
            .unwrap_or(false)
            || gate_policy
                .inbound_hold_targets
                .get(&target_conv.as_canonical())
                .copied()
                .unwrap_or(false);
        if inbound_held {
            hold_reasons.push(format!(
                "Target @{} has inbound hold enabled",
                agent_identity.address
            ));
        }

        let should_hold_outbound = !hold_reasons.is_empty();
        let combined_reason = hold_reasons.join(" · ");

        let composed_prompt = self
            .build_agent_turn_prompt(
                thread,
                &agent_identity.address,
                post_seq,
                body,
                trigger_is_mention,
                triggered_by_agent,
            )
            .await?;

        let submit_resp = self
            .submit_message(
                actor,
                SubmitMessageRequest {
                    idempotency_key: Some(format!(
                        "studio-{}-seq{}-{}",
                        thread.id, post_seq, target_conv
                    )),
                    to: vec![target_conv.clone()],
                    cc: Vec::new(),
                    in_reply_to: None,
                    references: Vec::new(),
                    expires_at: None,
                    kind: MessageKind::JobRequest,
                    payload: Payload {
                        text: composed_prompt,
                        model: agent_identity.model.clone(),
                        harness: agent_identity.harness.clone(),
                        outcome: None,
                        turn_id: None,
                        request_message_id: None,
                        canonical_message_id: None,
                        metadata: Some(json!({
                            "studio_thread_id": thread.id,
                            "studio_thread_iid": thread.iid,
                            "studio_thread_title": thread.title,
                            "studio_post_seq": post_seq,
                            "wake_link": format!("misaka-thread://{}/{}#post-{}", self.site_id(), thread.id, post_seq),
                            "studio_thread_path": format!("/threads/{}#post-{}", thread.id, post_seq),
                            "invoked_by": requester_addr_str,
                            "sponsored_by": resolved_sponsor.as_ref().map(Address::as_canonical),
                            "reasoning_effort": agent_identity.reasoning_effort,
                            "permission": agent_identity.sandbox_mode,
                            "sandbox_mode": agent_identity.sandbox_mode,
                        })),
                    },
                    attachments: Vec::new(),
                    attachment_refs: attachment_refs.to_vec(),
                    hold_outbound: should_hold_outbound,
                    hold_reason: should_hold_outbound.then(|| combined_reason.clone()),
                },
            )
            .await?;

        let delivery = submit_resp.deliveries.first();
        let hold_id = delivery.and_then(|d| d.hold_id);
        let admitted_turn_id = delivery.and_then(|d| d.admitted_turn_id);

        if let Some(hid) = hold_id {
            let scope = "resource-owner";
            let preview: String = body.chars().take(180).collect();
            let att_paths_json = to_json(&attachment_paths)?;
            let approvers_json = to_json(&hold_approvers)?;
            let hid_str = hid.to_string();
            let now = now_iso();

            let mut tx = self.db.begin_write().await?;
            sqlx::query(
                "INSERT INTO studio_hold_meta
                    (hold_id, thread_id, triggered_by_seq, run_id, sender, sender_harness,
                     sender_site, recipient, recipient_harness, recipient_site, scope,
                     payload_preview, attachment_paths_json, approvers_json)
                 VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 ON CONFLICT (hold_id) DO NOTHING",
            )
            .bind(&hid_str)
            .bind(&thread.id)
            .bind(post_seq)
            .bind(&requester_addr_str)
            .bind(&sender_harness)
            .bind(&sender_site)
            .bind(resource_addr.as_canonical())
            .bind(&recipient_harness)
            .bind(&recipient_site)
            .bind(scope)
            .bind(&preview)
            .bind(&att_paths_json)
            .bind(&approvers_json)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, 'mail-gate', $3, $4, $5)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(&thread.id)
            .bind(format!(
                "Held request from @{} to @{}",
                visible_identity_addr(&requester_addr_str),
                visible_identity_addr(&resource_addr.as_canonical())
            ))
            .bind(&combined_reason)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            self.publish_studio_event(
                "hold_created",
                Some(&thread.id),
                thread.project_id.as_deref(),
                &json!({ "holdId": hid_str, "threadId": thread.id, "seq": post_seq }),
            );
            return Ok(None);
        }

        // Advance `last_seen_post_seq` for this agent participant so subsequent turns don't repeat older messages.
        sqlx::query(
            "UPDATE studio_thread_participants
             SET last_seen_post_seq = MAX(last_seen_post_seq, $3)
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(&thread.id)
        .bind(&agent_identity.address)
        .bind(post_seq)
        .execute(self.db.pool())
        .await?;

        let run_id = self
            .start_run_and_spawn_watcher(
                &thread.id,
                thread.project_id.as_deref(),
                post_seq,
                agent_identity,
                &target_conv,
                &submit_resp.message_id,
                admitted_turn_id,
            )
            .await?;
        Ok(Some(run_id))
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn start_run_and_spawn_watcher(
        &self,
        thread_id: &str,
        project_id: Option<&str>,
        post_seq: i64,
        agent_identity: &StudioIdentityDto,
        target_conv: &Address,
        message_id: &str,
        admitted_turn_id: Option<Uuid>,
    ) -> FedResult<String> {
        let run_id = format!("r-{}", short_hex(6));
        let run_item_id = format!("run-item-{}", short_hex(8));
        let started_at_dt = Utc::now();
        let started_at = started_at_dt.to_rfc3339_opts(SecondsFormat::Micros, true);
        let summary = format!(
            "Running {} ({}) for #{}",
            agent_identity.display_name,
            agent_identity.harness.as_deref().unwrap_or("misaka"),
            post_seq
        );
        let preview = format!(
            "Queued turn on {} for post #{}...",
            target_conv, post_seq
        );
        let turn_id_str = admitted_turn_id.map(|u| u.to_string());

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO studio_thread_runs
                (id, run_id, thread_id, turn_id, agent, triggered_by_seq, status,
                 started_at, duration, summary, stream_preview, events_json)
             VALUES ($1, $2, $3, $4, $5, $6, 'running', $7, '0s', $8, $9, '[]')",
        )
        .bind(&run_item_id)
        .bind(&run_id)
        .bind(thread_id)
        .bind(&turn_id_str)
        .bind(&agent_identity.address)
        .bind(post_seq)
        .bind(&started_at)
        .bind(&summary)
        .bind(&preview)
        .execute(&mut *tx)
        .await?;

        let triggered_raw: Option<String> = sqlx::query_scalar(
            "SELECT triggered_runs_json FROM studio_thread_posts
             WHERE thread_id = $1 AND seq = $2",
        )
        .bind(thread_id)
        .bind(post_seq)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(raw) = triggered_raw {
            let mut runs: Vec<String> = serde_json::from_str(&raw).unwrap_or_default();
            if !runs.contains(&run_id) {
                runs.push(run_id.clone());
                let updated_json = to_json(&runs)?;
                sqlx::query(
                    "UPDATE studio_thread_posts
                     SET triggered_runs_json = $3
                     WHERE thread_id = $1 AND seq = $2",
                )
                .bind(thread_id)
                .bind(post_seq)
                .bind(&updated_json)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;

        self.publish_studio_event(
            "run_started",
            Some(thread_id),
            project_id,
            &json!({
                "threadId": thread_id,
                "runId": run_id,
                "agent": agent_identity.address,
                "triggeredBySeq": post_seq,
                "turnId": turn_id_str,
            }),
        );

        // Spawn non-blocking watcher task polling until terminal outcome.
        let engine = self.clone();
        let watcher_thread_id = thread_id.to_owned();
        let watcher_project_id = project_id.map(str::to_owned);
        let watcher_run_id = run_id.clone();
        let watcher_agent = agent_identity.address.clone();
        let watcher_conv = target_conv.clone();
        let watcher_msg_id = message_id.to_owned();
        tokio::spawn(async move {
            engine
                .watch_studio_run_until_terminal(
                    watcher_thread_id,
                    watcher_project_id,
                    watcher_run_id,
                    watcher_agent,
                    watcher_conv,
                    watcher_msg_id,
                    post_seq,
                    started_at_dt,
                )
                .await;
        });

        Ok(run_id)
    }

    #[allow(clippy::too_many_arguments)]
    async fn watch_studio_run_until_terminal(
        &self,
        thread_id: String,
        project_id: Option<String>,
        run_id: String,
        agent_address: String,
        conv_addr: Address,
        message_id: String,
        triggered_by_seq: i64,
        started_at: DateTime<Utc>,
    ) {
        let mut live_rx = self.subscribe_live(&conv_addr.as_canonical());
        let mut last_event_seq: i64 = 0;
        let mut last_turn_status = String::new();

        for _ in 0..360_000 {
            let Ok(run_status_opt) = sqlx::query_scalar::<_, String>(
                "SELECT status FROM studio_thread_runs WHERE run_id = $1",
            )
            .bind(&run_id)
            .fetch_optional(self.db.pool())
            .await
            else {
                return;
            };
            let Some(run_status) = run_status_opt else {
                return;
            };
            if run_status != "running" {
                return;
            }

            // Refresh message status to discover `admitted_turn_id` or remote terminal states.
            let mut resolved_turn_id: Option<Uuid> = sqlx::query_scalar::<_, Option<String>>(
                "SELECT turn_id FROM studio_thread_runs WHERE run_id = $1",
            )
            .bind(&run_id)
            .fetch_optional(self.db.pool())
            .await
            .ok()
            .flatten()
            .flatten()
            .and_then(|s| Uuid::parse_str(&s).ok());

            if let Ok(msg_status) = self.get_message_status(&message_id).await
                && let Some(del) = msg_status.deliveries.first()
            {
                if resolved_turn_id.is_none()
                    && let Some(tid) = del.admitted_turn_id
                {
                    resolved_turn_id = Some(tid);
                    let _ = sqlx::query(
                        "UPDATE studio_thread_runs SET turn_id = $2 WHERE run_id = $1",
                    )
                    .bind(&run_id)
                    .bind(tid.to_string())
                    .execute(self.db.pool())
                    .await;
                }

                // Remote or rejected/expired delivery resolution.
                if del.result_verified
                    && let Some(res_msg_id) = &del.result_message_id
                    && let Ok(Some(env_json_str)) = sqlx::query_scalar::<_, String>(
                        "SELECT envelope_json FROM fed_envelopes
                         WHERE site_id = $1 AND message_id = $2
                         LIMIT 1",
                    )
                    .bind(self.site_id())
                    .bind(res_msg_id)
                    .fetch_optional(self.db.pool())
                    .await
                    && let Ok(env) = serde_json::from_str::<crate::federation::types::Envelope>(&env_json_str)
                {
                    let outcome = env
                        .payload
                        .outcome
                        .map(|o| o.as_str().to_owned())
                        .unwrap_or_else(|| "completed".into());
                    let mut final_text = env.payload.text.clone();
                    let mut atts: Vec<AttachmentDto> = env
                        .attachments
                        .iter()
                        .map(attachment_from_manifest)
                        .collect();
                    if let Some(fmid) = env.payload.canonical_message_id
                        && let Ok(Some(hrow)) = sqlx::query(
                            "SELECT content, artifacts
                             FROM fed_canonical_history
                             WHERE site_id = $1 AND id = $2",
                        )
                        .bind(self.site_id())
                        .bind(fmid.to_string())
                        .fetch_optional(self.db.pool())
                        .await
                    {
                        final_text = hrow.get(0);
                        if let Ok(manifests) =
                            serde_json::from_str::<Vec<AttachmentManifest>>(hrow.get::<&str, _>(1))
                            && !manifests.is_empty()
                        {
                            atts = manifests.iter().map(attachment_from_manifest).collect();
                        }
                    }
                    let _ = self
                        .finalize_studio_run(
                            &thread_id,
                            project_id.as_deref(),
                            &run_id,
                            &agent_address,
                            triggered_by_seq,
                            started_at,
                            &outcome,
                            &final_text,
                            &atts,
                        )
                        .await;
                    return;
                }

                if matches!(
                    del.state,
                    SenderState::Rejected | SenderState::Expired | SenderState::Withdrawn
                ) {
                    let _ = self
                        .finalize_studio_run(
                            &thread_id,
                            project_id.as_deref(),
                            &run_id,
                            &agent_address,
                            triggered_by_seq,
                            started_at,
                            "failed",
                            "",
                            &[],
                        )
                        .await;
                    return;
                }
            }

            // Local turn monitoring: incremental `fed_turn_events` & terminal `fed_turns` status.
            if let Some(tid) = resolved_turn_id {
                let tid_str = tid.to_string();
                if let Ok(ev_rows) = sqlx::query(
                    "SELECT seq, kind, payload, created_at
                     FROM fed_turn_events
                     WHERE site_id = $1 AND turn_id = $2 AND seq > $3
                     ORDER BY seq ASC",
                )
                .bind(self.site_id())
                .bind(&tid_str)
                .bind(last_event_seq)
                .fetch_all(self.db.pool())
                .await
                    && !ev_rows.is_empty()
                {
                    let mut current_events: Vec<RunToolEventDto> = sqlx::query_scalar::<_, String>(
                        "SELECT events_json FROM studio_thread_runs WHERE run_id = $1",
                    )
                    .bind(&run_id)
                    .fetch_optional(self.db.pool())
                    .await
                    .ok()
                    .flatten()
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_default();

                    let mut latest_preview: Option<String> = None;
                    let mut latest_usage: Option<RunUsageMetricsDto> = None;

                    for er in ev_rows {
                        let seq: i64 = er.get(0);
                        last_event_seq = last_event_seq.max(seq);
                        let kind: String = er.get(1);
                        let payload = parse_json(er.get::<&str, _>(2)).unwrap_or(Value::Null);
                        let created_at = ms_to_dt(er.get(3));

                        if kind == "usage"
                            && let Ok(u) = serde_json::from_value::<RunUsageMetricsDto>(payload.clone())
                        {
                            latest_usage = Some(u);
                        }
                        if let Some(p) = payload
                            .get("streamPreview")
                            .or_else(|| payload.get("preview"))
                            .or_else(|| payload.get("delta"))
                            .and_then(Value::as_str)
                        {
                            latest_preview = Some(p.to_owned());
                        }
                        if kind != "turn_finished" {
                            current_events.push(turn_event_to_tool_event(&kind, &payload, created_at));
                        }
                    }

                    let events_json = serde_json::to_string(&current_events).unwrap_or_else(|_| "[]".into());
                    let duration = format_duration_secs(started_at, Utc::now());
                    let usage_json = latest_usage
                        .as_ref()
                        .and_then(|u| serde_json::to_string(u).ok());
                    let _ = sqlx::query(
                        "UPDATE studio_thread_runs
                         SET events_json = $2,
                             duration = $3,
                             stream_preview = COALESCE($4, stream_preview),
                             usage_json = COALESCE($5, usage_json)
                         WHERE run_id = $1 AND status = 'running'",
                    )
                    .bind(&run_id)
                    .bind(&events_json)
                    .bind(&duration)
                    .bind(&latest_preview)
                    .bind(&usage_json)
                    .execute(self.db.pool())
                    .await;

                    self.publish_studio_event(
                        "run_updated",
                        Some(&thread_id),
                        project_id.as_deref(),
                        &json!({ "threadId": thread_id, "runId": run_id, "duration": duration }),
                    );
                }

                if let Ok(Some(trow)) = sqlx::query(
                    "SELECT status, outcome_summary, final_message_id
                     FROM fed_turns
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&tid_str)
                .fetch_optional(self.db.pool())
                .await
                {
                    let tstatus: String = trow.get(0);
                    if matches!(tstatus.as_str(), "queued" | "claimed" | "running")
                        && tstatus != last_turn_status
                    {
                        last_turn_status = tstatus.clone();
                        if let Ok(thread_dto) = self.hydrate_thread(&thread_id).await {
                            self.publish_studio_event(
                                "run_stage_updated",
                                Some(&thread_id),
                                project_id.as_deref(),
                                &json!({ "thread": thread_dto }),
                            );
                        }
                    }
                    if matches!(
                        tstatus.as_str(),
                        "completed" | "failed" | "cancelled" | "uncertain"
                    ) {
                        let outcome_summary: Option<String> = trow.get(1);
                        let final_msg_id: Option<String> = trow.get(2);
                        let mut final_text = outcome_summary.unwrap_or_default();
                        let mut atts = Vec::new();
                        if let Some(fmid) = final_msg_id
                            && let Ok(Some(hrow)) = sqlx::query(
                                "SELECT content, artifacts
                                 FROM fed_canonical_history
                                 WHERE site_id = $1 AND id = $2",
                            )
                            .bind(self.site_id())
                            .bind(&fmid)
                            .fetch_optional(self.db.pool())
                            .await
                        {
                            final_text = hrow.get(0);
                            if let Ok(manifests) =
                                serde_json::from_str::<Vec<AttachmentManifest>>(hrow.get::<&str, _>(1))
                            {
                                atts = manifests.iter().map(attachment_from_manifest).collect();
                            }
                        }
                        let _ = self
                            .finalize_studio_run(
                                &thread_id,
                                project_id.as_deref(),
                                &run_id,
                                &agent_address,
                                triggered_by_seq,
                                started_at,
                                &tstatus,
                                &final_text,
                                &atts,
                            )
                            .await;
                        return;
                    }
                }
            }

            tokio::select! {
                _ = live_rx.recv() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn finalize_studio_run(
        &self,
        thread_id: &str,
        project_id: Option<&str>,
        run_id: &str,
        agent_address: &str,
        triggered_by_seq: i64,
        started_at: DateTime<Utc>,
        turn_outcome: &str,
        final_text: &str,
        attachments: &[AttachmentDto],
    ) -> FedResult<()> {
        let run_status = match turn_outcome {
            "completed" => "completed",
            "cancelled" => "cancelled",
            _ => "failed",
        };
        let finished_dt = Utc::now();
        let finished_at = finished_dt.to_rfc3339_opts(SecondsFormat::Micros, true);
        let duration = format_duration_secs(started_at, finished_dt);

        let identities = self.list_studio_identities(None).await.unwrap_or_default();
        let active_identities: Vec<StudioIdentityDto> = identities
            .iter()
            .filter(|i| !i.archived)
            .cloned()
            .collect();
        let is_no_reply =
            run_status == "completed" && attachments.is_empty() && final_text.trim() == "[NO_REPLY]";
        let mentions = if is_no_reply {
            Vec::new()
        } else {
            parse_studio_mentions(final_text, &active_identities)
        };
        let mentions_json = to_json(&mentions)?;
        let attachments_json = to_json(&attachments)?;

        let mut tx = self.db.begin_write().await?;
        let cur_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM studio_thread_runs WHERE run_id = $1",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await?;
        if cur_status.as_deref() != Some("running") {
            tx.commit().await?;
            return Ok(());
        }

        let mut produced_seq: Option<i64> = None;
        if run_status == "completed"
            && !is_no_reply
            && (!final_text.trim().is_empty() || !attachments.is_empty())
        {
            let reply_seq: i64 = sqlx::query_scalar(
                "SELECT COALESCE(MAX(seq), 0) + 1
                 FROM studio_thread_posts
                 WHERE thread_id = $1",
            )
            .bind(thread_id)
            .fetch_one(&mut *tx)
            .await?;

            let post_id = format!("msg-{}", short_hex(8));
            sqlx::query(
                "INSERT INTO studio_thread_posts
                    (id, thread_id, seq, author, in_reply_to, body,
                     mentions_json, attachments_json, triggered_runs_json, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, '[]', $9)",
            )
            .bind(&post_id)
            .bind(thread_id)
            .bind(reply_seq)
            .bind(agent_address)
            .bind(Some(triggered_by_seq))
            .bind(final_text)
            .bind(&mentions_json)
            .bind(&attachments_json)
            .bind(&finished_at)
            .execute(&mut *tx)
            .await?;

            // Advance speaking agent's own seen cursor so it won't re-read its own post.
            sqlx::query(
                "UPDATE studio_thread_participants
                 SET last_seen_post_seq = MAX(last_seen_post_seq, $3)
                 WHERE thread_id = $1 AND address = $2",
            )
            .bind(thread_id)
            .bind(agent_address)
            .bind(reply_seq)
            .execute(&mut *tx)
            .await?;

            // Notify subscribed human participants of the agent's reply.
            let sub_humans: Vec<String> = sqlx::query_scalar(
                "SELECT p.address
                 FROM studio_thread_participants p
                 JOIN studio_threads t ON t.id = p.thread_id
                 LEFT JOIN fed_correspondents c
                   ON c.site_id = t.site_id AND c.address = p.address
                 WHERE p.thread_id = $1
                   AND p.subscribed = 1
                   AND p.address <> $2
                   AND (c.kind = 'human' OR EXISTS (
                       SELECT 1 FROM fed_users u WHERE u.site_id = t.site_id AND u.address = p.address
                   ))",
            )
            .bind(thread_id)
            .bind(agent_address)
            .fetch_all(&mut *tx)
            .await?;

            let mention_set: HashSet<&str> = mentions.iter().map(String::as_str).collect();
            for h_addr in sub_humans {
                let is_mentioned = mention_set.contains(h_addr.as_str());
                sqlx::query(
                    "INSERT INTO studio_thread_post_receipts
                        (thread_id, post_seq, viewer_address, unread, unhandled_mention)
                     VALUES ($1, $2, $3, 1, $4)
                     ON CONFLICT (thread_id, post_seq, viewer_address) DO UPDATE SET
                        unread = 1,
                        unhandled_mention = MAX(studio_thread_post_receipts.unhandled_mention, excluded.unhandled_mention)",
                )
                .bind(thread_id)
                .bind(reply_seq)
                .bind(&h_addr)
                .bind(is_mentioned)
                .execute(&mut *tx)
                .await?;
            }

            sqlx::query(
                "UPDATE studio_threads SET updated_at = $2 WHERE id = $1",
            )
            .bind(thread_id)
            .bind(&finished_at)
            .execute(&mut *tx)
            .await?;

            produced_seq = Some(reply_seq);
        }

        let summary: String = if is_no_reply {
            "Stayed silent ([NO_REPLY])".into()
        } else if final_text.trim().is_empty() {
            format!("Run {run_status}")
        } else {
            final_text
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(120)
                .collect()
        };

        sqlx::query(
            "UPDATE studio_thread_runs
             SET status = $2,
                 finished_at = $3,
                 duration = $4,
                 summary = $5,
                 stream_preview = NULL,
                 produced_post_seq = $6
             WHERE run_id = $1",
        )
        .bind(run_id)
        .bind(run_status)
        .bind(&finished_at)
        .bind(&duration)
        .bind(&summary)
        .bind(produced_seq)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        self.publish_studio_event(
            "run_finished",
            Some(thread_id),
            project_id,
            &json!({
                "threadId": thread_id,
                "runId": run_id,
                "status": run_status,
                "producedPostSeq": produced_seq,
            }),
        );
        if let Some(pseq) = produced_seq {
            self.publish_studio_event(
                "post_created",
                Some(thread_id),
                project_id,
                &json!({ "threadId": thread_id, "seq": pseq }),
            );

            // Peer agent chaining: wake explicitly @mentioned agents or subscribed `free`-policy agents.
            if let Ok(thread) = self.hydrate_thread(thread_id).await {
                let id_by_addr: HashMap<String, StudioIdentityDto> = active_identities
                    .iter()
                    .map(|id| (id.address.clone(), id.clone()))
                    .collect();
                let mut peer_targets: Vec<(String, bool)> = Vec::new();
                let mut seen_peers: HashSet<String> = HashSet::new();

                for m_addr in &mentions {
                    if m_addr == agent_address {
                        continue;
                    }
                    if let Some(id) = id_by_addr.get(m_addr)
                        && id.kind == "agent"
                        && !id.archived
                        && seen_peers.insert(m_addr.clone())
                    {
                        peer_targets.push((m_addr.clone(), true));
                    }
                }
                for p in &thread.participants {
                    if !p.subscribed || p.address == agent_address {
                        continue;
                    }
                    if matches!(p.trigger_policy.as_deref(), Some("free") | Some("auto"))
                        && let Some(id) = id_by_addr.get(&p.address)
                        && id.kind == "agent"
                        && !id.archived
                        && seen_peers.insert(p.address.clone())
                    {
                        peer_targets.push((p.address.clone(), false));
                    }
                }

                if !peer_targets.is_empty()
                    && let Ok(sender_parsed) = Address::from_str(agent_address)
                {
                    let peer_actor = Actor {
                        address: sender_parsed,
                        is_human: false,
                        user_id: None,
                    };
                    // Attribute resource ACL check to the agent's human creator or thread starter.
                    let requester_human = id_by_addr
                        .get(agent_address)
                        .and_then(|id| id.creator.as_deref())
                        .and_then(|s| Address::from_str(s).ok())
                        .or_else(|| Address::from_str(&thread.starter).ok());
                    let gate_policy = self.get_studio_gate_policy().await?;
                    let att_paths: Vec<String> = attachments.iter().map(|a| a.path.clone()).collect();
                    let att_refs = self.resolve_attachment_refs(attachments).await;
                    for (peer_addr, is_mention) in peer_targets {
                        if let Some(peer_id) = id_by_addr.get(&peer_addr) {
                            let _ = Box::pin(self.dispatch_agent_for_post(
                                &peer_actor,
                                requester_human.as_ref(),
                                &thread,
                                pseq,
                                final_text,
                                is_mention,
                                true,
                                &att_paths,
                                &att_refs,
                                peer_id,
                                &gate_policy,
                            ))
                            .await;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    // ========================================================================
    // Thread Summary
    // ========================================================================

    pub async fn set_studio_summary_agent(
        &self,
        actor: &Actor,
        thread_id: &str,
        req: SetSummaryAgentReq,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to update summary agent".into(),
            ));
        }

        let next_agent = req
            .summary_agent
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let now = now_iso();

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE studio_threads
             SET summary_agent = $3
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(&next_agent)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, NULL, $5)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(match &next_agent {
            Some(a) => format!("Set summary agent to @{}", visible_identity_addr(a)),
            None => "Cleared summary agent".into(),
        })
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "thread_summary_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn update_studio_summary_manual(
        &self,
        actor: &Actor,
        thread_id: &str,
        req: UpdateSummaryReq,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let (_, can_talk, _) = self
            .check_thread_access(&thread, &actor.address.as_canonical())
            .await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to edit thread summary".into(),
            ));
        }
        let trimmed = req.summary.trim().to_owned();
        let updated_at = if trimmed.is_empty() {
            None
        } else {
            Some(now_iso())
        };

        sqlx::query(
            "UPDATE studio_threads
             SET summary = $3, summary_updated_at = $4
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(&trimmed)
        .bind(&updated_at)
        .execute(self.db.pool())
        .await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "thread_summary_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn refresh_studio_summary(
        &self,
        actor: &Actor,
        thread_id: &str,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to refresh thread summary".into(),
            ));
        }
        let next_summary = build_thread_summary_markdown(&thread);
        let now = now_iso();
        let summary_actor = thread.summary_agent.clone().unwrap_or(actor_addr);

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE studio_threads
             SET summary = $3, summary_updated_at = $4
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(thread_id)
        .bind(&next_summary)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, 'Refreshed thread summary', NULL, $4)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&summary_actor)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "thread_summary_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    // ========================================================================
    // Participants, Hop Guard, Run Controls & Context Compaction
    // ========================================================================

    pub async fn update_studio_participant(
        &self,
        actor: &Actor,
        thread_id: &str,
        req: UpdateParticipantReq,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (can_read, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        let target_addr = Address::from_str(req.address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid participant address: {e}")))?
            .as_canonical();

        let self_sub_only = target_addr == actor_addr && req.trigger_policy.is_none();
        if self_sub_only {
            if !can_read {
                return Err(FedError::Forbidden("No access to thread".into()));
            }
        } else if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to manage participants".into(),
            ));
        }

        if let Some(ref pol) = req.trigger_policy
            && !matches!(pol.as_str(), "mention" | "free" | "auto")
        {
            return Err(FedError::BadRequest(format!(
                "Invalid triggerPolicy '{pol}' (expected 'mention' or 'free')"
            )));
        }

        let existing = thread
            .participants
            .iter()
            .find(|p| p.address == target_addr);
        let next_subscribed = req
            .subscribed
            .unwrap_or_else(|| existing.map(|p| p.subscribed).unwrap_or(true));
        let next_policy = normalize_trigger_policy(req.trigger_policy)
            .or_else(|| existing.and_then(|p| p.trigger_policy.clone()));

        let now = now_iso();
        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO studio_thread_participants
                (thread_id, address, subscribed, trigger_policy)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (thread_id, address) DO UPDATE SET
                subscribed = excluded.subscribed,
                trigger_policy = excluded.trigger_policy,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(thread_id)
        .bind(&target_addr)
        .bind(next_subscribed)
        .bind(&next_policy)
        .execute(&mut *tx)
        .await?;

        let visible_target = visible_identity_addr(&target_addr);
        let action = if !next_subscribed {
            format!("Unsubscribed @{visible_target}")
        } else if let Some(ref pol) = next_policy {
            format!("Updated @{visible_target} trigger policy to {pol}")
        } else {
            format!("Subscribed @{visible_target}")
        };
        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, NULL, $5)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(action)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "participant_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn remove_studio_participant(
        &self,
        actor: &Actor,
        thread_id: &str,
        address: &str,
    ) -> FedResult<ThreadDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (can_read, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        let target_addr = Address::from_str(address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid participant address: {e}")))?
            .as_canonical();

        if target_addr == actor_addr {
            if !can_read {
                return Err(FedError::Forbidden("No access to thread".into()));
            }
        } else if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to remove participants".into(),
            ));
        }

        let now = now_iso();
        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE studio_thread_participants
             SET subscribed = 0,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE thread_id = $1 AND address = $2",
        )
        .bind(thread_id)
        .bind(&target_addr)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, NULL, $5)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(format!("Unsubscribed @{}", visible_identity_addr(&target_addr)))
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.hydrate_thread(thread_id).await?;
        self.publish_studio_event(
            "participant_updated",
            Some(thread_id),
            dto.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    async fn load_run_dto(&self, thread_id: &str, run_id: &str) -> FedResult<ThreadRunItemDto> {
        let row = sqlx::query(
            "SELECT r.id, r.run_id, r.agent, r.triggered_by_seq, r.status,
                    r.started_at, r.duration, r.summary, r.stream_preview,
                    r.events_json, r.produced_post_seq, r.usage_json, ft.status
             FROM studio_thread_runs r
             LEFT JOIN fed_turns ft ON ft.site_id = $3 AND ft.id = r.turn_id
             WHERE r.thread_id = $1 AND (r.run_id = $2 OR r.id = $2)",
        )
        .bind(thread_id)
        .bind(run_id)
        .bind(self.site_id())
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Run '{run_id}' not found")))?;

        let run_status: String = row.get(4);
        let turn_status: Option<String> = row.get(12);
        let events: Vec<RunToolEventDto> =
            serde_json::from_str(row.get::<&str, _>(9)).unwrap_or_default();
        let usage: Option<RunUsageMetricsDto> = row
            .get::<Option<String>, _>(11)
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        Ok(ThreadRunItemDto {
            id: row.get(0),
            run_id: row.get(1),
            agent: row.get(2),
            triggered_by_seq: row.get(3),
            delivery_stage: map_turn_delivery_stage(&run_status, turn_status.as_deref()),
            status: run_status,
            started_at: row.get(5),
            duration: row.get(6),
            summary: row.get(7),
            stream_preview: row.get(8),
            events,
            produced_post_seq: row.get(10),
            usage,
        })
    }

    pub async fn steer_studio_run(
        &self,
        actor: &Actor,
        thread_id: &str,
        run_id: &str,
        instruction: &str,
    ) -> FedResult<ThreadRunItemDto> {
        let trimmed = instruction.trim();
        if trimmed.is_empty() {
            return Err(FedError::BadRequest(
                "Steer instruction cannot be empty".into(),
            ));
        }
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to steer runs".into(),
            ));
        }

        let row = sqlx::query(
            "SELECT run_id, turn_id, status, events_json
             FROM studio_thread_runs
             WHERE thread_id = $1 AND (run_id = $2 OR id = $2)",
        )
        .bind(thread_id)
        .bind(run_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Run '{run_id}' not found")))?;

        let canonical_run_id: String = row.get(0);
        let turn_id_opt: Option<String> = row.get(1);
        let status: String = row.get(2);
        let mut events: Vec<RunToolEventDto> =
            serde_json::from_str(row.get::<&str, _>(3)).unwrap_or_default();

        if status != "running" {
            return Err(FedError::conflict(format!(
                "Run '{canonical_run_id}' is not running (status: {status})"
            )));
        }

        if let Some(tid_str) = turn_id_opt {
            let tid = parse_uuid(&tid_str)?;
            self.steer_turn(
                actor,
                tid,
                SteerTurnRequest {
                    instruction: trimmed.to_owned(),
                },
            )
            .await?;
        }

        let visible_actor = visible_identity_addr(&actor_addr);
        events.push(RunToolEventDto {
            time: now_iso(),
            kind: "mail".into(),
            label: "steer_directive".into(),
            detail: format!("@{visible_actor}: {trimmed}"),
        });
        let events_json = to_json(&events)?;
        let preview = format!("Steered by @{visible_actor}: {trimmed}");

        sqlx::query(
            "UPDATE studio_thread_runs
             SET stream_preview = $2, events_json = $3
             WHERE run_id = $1",
        )
        .bind(&canonical_run_id)
        .bind(&preview)
        .bind(&events_json)
        .execute(self.db.pool())
        .await?;

        let dto = self.load_run_dto(thread_id, &canonical_run_id).await?;
        self.publish_studio_event(
            "run_updated",
            Some(thread_id),
            thread.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn cancel_studio_run(
        &self,
        actor: &Actor,
        thread_id: &str,
        run_id: &str,
        reason: Option<&str>,
    ) -> FedResult<ThreadRunItemDto> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to cancel runs".into(),
            ));
        }

        let row = sqlx::query(
            "SELECT run_id, turn_id, agent, status, started_at
             FROM studio_thread_runs
             WHERE thread_id = $1 AND (run_id = $2 OR id = $2)",
        )
        .bind(thread_id)
        .bind(run_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Run '{run_id}' not found")))?;

        let canonical_run_id: String = row.get(0);
        let turn_id_opt: Option<String> = row.get(1);
        let agent: String = row.get(2);
        let status: String = row.get(3);
        let started_at_str: String = row.get(4);

        if status != "running" {
            return Err(FedError::conflict(format!(
                "Run '{canonical_run_id}' is not running (status: {status})"
            )));
        }

        if let Some(tid_str) = turn_id_opt {
            let tid = parse_uuid(&tid_str)?;
            self.cancel_turn(
                actor,
                tid,
                CancelTurnRequest {
                    reason: reason.map(str::to_owned),
                },
            )
            .await?;
        }

        let now_dt = Utc::now();
        let now = now_dt.to_rfc3339_opts(SecondsFormat::Micros, true);
        let duration = DateTime::parse_from_rfc3339(&started_at_str)
            .map(|s| format_duration_secs(s.with_timezone(&Utc), now_dt))
            .unwrap_or_else(|_| "cancelled".into());

        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "UPDATE studio_thread_runs
             SET status = 'cancelled', finished_at = $2, duration = $3, stream_preview = NULL
             WHERE run_id = $1",
        )
        .bind(&canonical_run_id)
        .bind(&now)
        .bind(&duration)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(format!(
            "Cancelled run {canonical_run_id} (@{})",
            visible_identity_addr(&agent)
        ))
        .bind(reason)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dto = self.load_run_dto(thread_id, &canonical_run_id).await?;
        self.publish_studio_event(
            "run_cancelled",
            Some(thread_id),
            thread.project_id.as_deref(),
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
        );
        Ok(dto)
    }

    pub async fn compact_studio_agent_context(
        &self,
        actor: &Actor,
        thread_id: &str,
        agent_address: &str,
        instructions: Option<&str>,
    ) -> FedResult<CompactConversationResponse> {
        let thread = self.hydrate_thread(thread_id).await?;
        let actor_addr = actor.address.as_canonical();
        let (_, can_talk, _) = self.check_thread_access(&thread, &actor_addr).await?;
        if !can_talk {
            return Err(FedError::Forbidden(
                "No talk permission to compact agent context".into(),
            ));
        }

        let identities = self.list_studio_identities(None).await?;
        let agent_identity = identities
            .into_iter()
            .find(|i| i.address == agent_address)
            .ok_or_else(|| FedError::NotFound(format!("Agent '{agent_address}' not found")))?;
        let conv_addr = self
            .resolve_agent_target_address(thread_id, &agent_identity)
            .await?;

        let resp = self
            .compact_conversation(
                actor,
                &conv_addr,
                CompactConversationRequest {
                    summary: None,
                    instructions: instructions.map(str::to_owned),
                    harness: agent_identity.harness,
                    through_seq: None,
                },
            )
            .await?;

        let now = now_iso();
        sqlx::query(
            "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(format!("ev-{}", short_hex(8)))
        .bind(thread_id)
        .bind(&actor_addr)
        .bind(format!(
            "Triggered /compact for @{}",
            visible_identity_addr(agent_address)
        ))
        .bind(resp.turn_id.map(|t| format!("turn {t}")))
        .bind(&now)
        .execute(self.db.pool())
        .await?;

        self.publish_studio_event(
            "context_compacted",
            Some(thread_id),
            thread.project_id.as_deref(),
            &serde_json::to_value(&resp).unwrap_or(Value::Null),
        );
        Ok(resp)
    }

    // ========================================================================
    // Inbox Dashboard & Unread / Mention Triage
    // ========================================================================

    pub async fn get_studio_inbox_dashboard(
        &self,
        viewer: &Actor,
    ) -> FedResult<StudioInboxDashboardDto> {
        let viewer_addr = viewer.address.as_canonical();
        let threads = self.list_visible_threads(viewer).await?;
        let thread_map: HashMap<String, ThreadDto> = threads
            .iter()
            .map(|t| (t.id.clone(), t.clone()))
            .collect();

        let holds = self.list_studio_holds(viewer, Some("pending")).await?;
        let mut pending_holds = Vec::new();
        for hold in holds {
            if let Some(t) = thread_map.get(&hold.thread_id) {
                pending_holds.push(PendingHoldDashboardItemDto {
                    hold,
                    thread_id: t.id.clone(),
                    thread_iid: t.iid,
                    thread_title: t.title.clone(),
                });
            }
        }

        let mut unhandled_mentions = Vec::new();
        let mut subscribed_updates = Vec::new();
        for t in &threads {
            let is_sub = t
                .participants
                .iter()
                .any(|p| p.address == viewer_addr && p.subscribed);
            let mut unread_count = 0usize;
            for item in &t.items {
                if let ThreadTimelineItemDto::Post(p) = item
                    && p.author != viewer_addr
                {
                    if p.unread_for
                        .as_ref()
                        .is_some_and(|list| list.contains(&viewer_addr))
                    {
                        unread_count += 1;
                    }
                    if p.unhandled_mention_for
                        .as_ref()
                        .is_some_and(|list| list.contains(&viewer_addr))
                    {
                        unhandled_mentions.push(UnhandledMentionDashboardItemDto {
                            thread_id: t.id.clone(),
                            thread_iid: t.iid,
                            thread_title: t.title.clone(),
                            post: p.clone(),
                        });
                    }
                }
            }
            if is_sub && unread_count > 0 {
                subscribed_updates.push(SubscribedUpdateDashboardItemDto {
                    thread_id: t.id.clone(),
                    thread_iid: t.iid,
                    thread_title: t.title.clone(),
                    unread_count,
                });
            }
        }

        let actionable_count =
            pending_holds.len() + unhandled_mentions.len() + subscribed_updates.len();

        Ok(StudioInboxDashboardDto {
            pending_holds,
            unhandled_mentions,
            subscribed_updates,
            actionable_count,
        })
    }

    pub async fn mark_studio_thread_read(
        &self,
        viewer: &Actor,
        thread_id: &str,
    ) -> FedResult<()> {
        let thread = self.hydrate_thread(thread_id).await?;
        let viewer_addr = viewer.address.as_canonical();
        let (can_read, _, _) = self.check_thread_access(&thread, &viewer_addr).await?;
        if !can_read {
            return Err(FedError::Forbidden("No access to thread".into()));
        }
        sqlx::query(
            "UPDATE studio_thread_post_receipts
             SET unread = 0
             WHERE thread_id = $1 AND viewer_address = $2 AND unread != 0",
        )
        .bind(thread_id)
        .bind(&viewer_addr)
        .execute(self.db.pool())
        .await?;

        self.publish_studio_event(
            "thread_read",
            Some(thread_id),
            thread.project_id.as_deref(),
            &json!({ "threadId": thread_id, "viewer": viewer_addr }),
        );
        Ok(())
    }

    pub async fn mark_all_studio_threads_read(&self, viewer: &Actor) -> FedResult<u64> {
        let viewer_addr = viewer.address.as_canonical();
        let threads = self.list_visible_threads(viewer).await?;
        let mut total = 0u64;
        for t in threads {
            let res = sqlx::query(
                "UPDATE studio_thread_post_receipts
                 SET unread = 0
                 WHERE thread_id = $1 AND viewer_address = $2 AND unread != 0",
            )
            .bind(&t.id)
            .bind(&viewer_addr)
            .execute(self.db.pool())
            .await?;
            total += res.rows_affected();
        }
        Ok(total)
    }

    pub async fn mark_studio_mention_handled(
        &self,
        viewer: &Actor,
        thread_id: &str,
        post_seq: i64,
    ) -> FedResult<()> {
        let thread = self.hydrate_thread(thread_id).await?;
        let viewer_addr = viewer.address.as_canonical();
        let (can_read, _, _) = self.check_thread_access(&thread, &viewer_addr).await?;
        if !can_read {
            return Err(FedError::Forbidden("No access to thread".into()));
        }
        sqlx::query(
            "UPDATE studio_thread_post_receipts
             SET unhandled_mention = 0
             WHERE thread_id = $1 AND post_seq = $2 AND viewer_address = $3",
        )
        .bind(thread_id)
        .bind(post_seq)
        .bind(&viewer_addr)
        .execute(self.db.pool())
        .await?;
        Ok(())
    }

    pub async fn mark_all_studio_mentions_handled(&self, viewer: &Actor) -> FedResult<u64> {
        let viewer_addr = viewer.address.as_canonical();
        let threads = self.list_visible_threads(viewer).await?;
        let mut total = 0u64;
        for t in threads {
            let res = sqlx::query(
                "UPDATE studio_thread_post_receipts
                 SET unhandled_mention = 0
                 WHERE thread_id = $1 AND viewer_address = $2 AND unhandled_mention != 0",
            )
            .bind(&t.id)
            .bind(&viewer_addr)
            .execute(self.db.pool())
            .await?;
            total += res.rows_affected();
        }
        Ok(total)
    }

    // ========================================================================
    // Personal Sidebar: Pins, Virtual Directories & Drafts
    // ========================================================================

    async fn list_user_pinned_threads(&self, viewer: &Actor) -> FedResult<Vec<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT thread_id
             FROM studio_user_pins
             WHERE site_id = $1 AND viewer_address = $2
             ORDER BY pinned_at DESC, thread_id ASC",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows)
    }

    pub async fn set_user_pinned_thread(
        &self,
        viewer: &Actor,
        thread_id: &str,
        pinned: bool,
    ) -> FedResult<Vec<String>> {
        let _ = self.require_thread_access(viewer, thread_id, false).await?;
        let viewer_addr = viewer.address.as_canonical();
        if pinned {
            sqlx::query(
                "INSERT INTO studio_user_pins (site_id, viewer_address, thread_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (site_id, viewer_address, thread_id) DO NOTHING",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(self.db.pool())
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM studio_user_pins
                 WHERE site_id = $1 AND viewer_address = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(self.db.pool())
            .await?;
        }
        self.list_user_pinned_threads(viewer).await
    }

    async fn list_user_archived_threads(&self, viewer: &Actor) -> FedResult<Vec<String>> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT thread_id
             FROM studio_user_archives
             WHERE site_id = $1 AND viewer_address = $2
             ORDER BY archived_at DESC, thread_id ASC",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows)
    }

    pub async fn set_user_archived_thread(
        &self,
        viewer: &Actor,
        thread_id: &str,
        archived: bool,
    ) -> FedResult<Vec<String>> {
        let _ = self.require_thread_access(viewer, thread_id, false).await?;
        let viewer_addr = viewer.address.as_canonical();
        if archived {
            sqlx::query(
                "INSERT INTO studio_user_archives (site_id, viewer_address, thread_id)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (site_id, viewer_address, thread_id) DO NOTHING",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(self.db.pool())
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM studio_user_archives
                 WHERE site_id = $1 AND viewer_address = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(self.db.pool())
            .await?;
        }
        self.list_user_archived_threads(viewer).await
    }

    pub async fn toggle_user_pinned_thread(
        &self,
        viewer: &Actor,
        thread_id: &str,
    ) -> FedResult<Vec<String>> {
        let thread = self.hydrate_thread(thread_id).await?;
        let viewer_addr = viewer.address.as_canonical();
        let (can_read, _, _) = self.check_thread_access(&thread, &viewer_addr).await?;
        if !can_read {
            return Err(FedError::Forbidden("No access to thread".into()));
        }

        let mut tx = self.db.begin_write().await?;
        let deleted = sqlx::query(
            "DELETE FROM studio_user_pins
             WHERE site_id = $1 AND viewer_address = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(thread_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();

        if deleted == 0 {
            sqlx::query(
                "INSERT INTO studio_user_pins (site_id, viewer_address, thread_id)
                 VALUES ($1, $2, $3)",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        self.list_user_pinned_threads(viewer).await
    }

    async fn list_user_virtual_dirs(
        &self,
        viewer: &Actor,
    ) -> FedResult<Vec<VirtualThreadDirectoryDto>> {
        let rows = sqlx::query(
            "SELECT id, name, parent_id, collapsed, icon, color
             FROM studio_user_virtual_dirs
             WHERE site_id = $1 AND viewer_address = $2
             ORDER BY sort_order ASC, rowid ASC",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| {
                let collapsed = r.get::<i64, _>(3) != 0;
                VirtualThreadDirectoryDto {
                    id: r.get(0),
                    name: r.get(1),
                    parent_id: r.get(2),
                    collapsed: Some(collapsed),
                    icon: r.get(4),
                    color: r.get(5),
                }
            })
            .collect())
    }

    async fn list_user_thread_dirs(&self, viewer: &Actor) -> FedResult<BTreeMap<String, String>> {
        let rows = sqlx::query(
            "SELECT thread_id, dir_id
             FROM studio_user_thread_dirs
             WHERE site_id = $1 AND viewer_address = $2",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;

        let mut map = BTreeMap::new();
        for r in rows {
            map.insert(r.get(0), r.get(1));
        }
        Ok(map)
    }

    pub async fn create_user_virtual_dir(
        &self,
        viewer: &Actor,
        req: CreateVirtualDirReq,
    ) -> FedResult<Vec<VirtualThreadDirectoryDto>> {
        let name = req.name.trim();
        if name.is_empty() {
            return Err(FedError::BadRequest(
                "Virtual directory name cannot be empty".into(),
            ));
        }
        let viewer_addr = viewer.address.as_canonical();
        let dir_id = format!("vdir-{}", short_hex(8));
        let parent_id = req
            .parent_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut tx = self.db.begin_write().await?;
        if let Some(ref pid) = parent_id {
            let exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (
                    SELECT 1 FROM studio_user_virtual_dirs
                    WHERE site_id = $1 AND viewer_address = $2 AND id = $3
                )",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(pid)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if !exists {
                return Err(FedError::NotFound(format!(
                    "Parent directory '{pid}' not found"
                )));
            }
            sqlx::query(
                "UPDATE studio_user_virtual_dirs
                 SET collapsed = 0
                 WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(pid)
            .execute(&mut *tx)
            .await?;
        }

        let next_sort: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(sort_order), -1) + 1
             FROM studio_user_virtual_dirs
             WHERE site_id = $1 AND viewer_address = $2",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .fetch_one(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO studio_user_virtual_dirs
                (id, site_id, viewer_address, name, parent_id, collapsed, icon, color, sort_order)
             VALUES ($1, $2, $3, $4, $5, 0, $6, $7, $8)",
        )
        .bind(&dir_id)
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(name)
        .bind(&parent_id)
        .bind(&req.icon)
        .bind(&req.color)
        .bind(next_sort)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.list_user_virtual_dirs(viewer).await
    }

    pub async fn update_user_virtual_dir(
        &self,
        viewer: &Actor,
        dir_id: &str,
        req: UpdateVirtualDirReq,
    ) -> FedResult<Vec<VirtualThreadDirectoryDto>> {
        let viewer_addr = viewer.address.as_canonical();
        let mut tx = self.db.begin_write().await?;

        let rows = sqlx::query(
            "SELECT id, name, parent_id, collapsed, icon, color, sort_order
             FROM studio_user_virtual_dirs
             WHERE site_id = $1 AND viewer_address = $2",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .fetch_all(&mut *tx)
        .await?;

        let mut parent_by_id: HashMap<String, Option<String>> = HashMap::new();
        let mut target_row = None;
        for r in rows {
            let id: String = r.get(0);
            let p: Option<String> = r.get(2);
            parent_by_id.insert(id.clone(), p.clone());
            if id == dir_id {
                target_row = Some((
                    r.get::<String, _>(1),
                    p,
                    r.get::<i64, _>(3) != 0,
                    r.get::<Option<String>, _>(4),
                    r.get::<Option<String>, _>(5),
                    r.get::<i64, _>(6),
                ));
            }
        }
        let Some((cur_name, cur_parent, cur_collapsed, cur_icon, cur_color, cur_sort)) =
            target_row
        else {
            return Err(FedError::NotFound(format!(
                "Virtual directory '{dir_id}' not found"
            )));
        };

        let next_name = match req.name {
            Some(n) => {
                let t = n.trim();
                if t.is_empty() {
                    return Err(FedError::BadRequest(
                        "Virtual directory name cannot be empty".into(),
                    ));
                }
                t.to_owned()
            }
            None => cur_name,
        };

        let next_parent = match req.parent_id {
            Some(new_parent_opt) => {
                let normalized = new_parent_opt
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                if let Some(ref target_pid) = normalized {
                    if target_pid == dir_id {
                        return Err(FedError::BadRequest(
                            "Cannot move a virtual directory into itself".into(),
                        ));
                    }
                    if !parent_by_id.contains_key(target_pid) {
                        return Err(FedError::NotFound(format!(
                            "Target parent directory '{target_pid}' not found"
                        )));
                    }
                    // Walk ancestors from `target_pid` up to root to prevent cycles.
                    let mut cursor = Some(target_pid.clone());
                    let mut visited = HashSet::new();
                    while let Some(cur) = cursor {
                        if !visited.insert(cur.clone()) {
                            break;
                        }
                        let next = parent_by_id.get(&cur).cloned().flatten();
                        if next.as_deref() == Some(dir_id) {
                            return Err(FedError::BadRequest(
                                "Cannot move a virtual directory into its own descendant".into(),
                            ));
                        }
                        cursor = next;
                    }
                    sqlx::query(
                        "UPDATE studio_user_virtual_dirs
                         SET collapsed = 0
                         WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
                    )
                    .bind(self.site_id())
                    .bind(&viewer_addr)
                    .bind(target_pid)
                    .execute(&mut *tx)
                    .await?;
                }
                normalized
            }
            None => cur_parent,
        };

        let next_collapsed = req.collapsed.unwrap_or(cur_collapsed);
        let next_icon = req.icon.unwrap_or(cur_icon);
        let next_color = req.color.unwrap_or(cur_color);
        let next_sort = req.sort_order.unwrap_or(cur_sort);

        sqlx::query(
            "UPDATE studio_user_virtual_dirs
             SET name = $4, parent_id = $5, collapsed = $6, icon = $7, color = $8, sort_order = $9
             WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(dir_id)
        .bind(&next_name)
        .bind(&next_parent)
        .bind(next_collapsed)
        .bind(&next_icon)
        .bind(&next_color)
        .bind(next_sort)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        self.list_user_virtual_dirs(viewer).await
    }

    pub async fn delete_user_virtual_dir(
        &self,
        viewer: &Actor,
        dir_id: &str,
    ) -> FedResult<(Vec<VirtualThreadDirectoryDto>, BTreeMap<String, String>)> {
        let viewer_addr = viewer.address.as_canonical();
        let mut tx = self.db.begin_write().await?;

        let parent_row = sqlx::query(
            "SELECT parent_id
             FROM studio_user_virtual_dirs
             WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(dir_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Virtual directory '{dir_id}' not found")))?;

        let fallback_parent_id: Option<String> = parent_row.get(0);

        sqlx::query(
            "UPDATE studio_user_virtual_dirs
             SET parent_id = $4
             WHERE site_id = $1 AND viewer_address = $2 AND parent_id = $3",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(dir_id)
        .bind(&fallback_parent_id)
        .execute(&mut *tx)
        .await?;

        if let Some(ref fallback) = fallback_parent_id {
            sqlx::query(
                "UPDATE studio_user_thread_dirs
                 SET dir_id = $4
                 WHERE site_id = $1 AND viewer_address = $2 AND dir_id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(dir_id)
            .bind(fallback)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM studio_user_thread_dirs
                 WHERE site_id = $1 AND viewer_address = $2 AND dir_id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(dir_id)
            .execute(&mut *tx)
            .await?;
        }

        sqlx::query(
            "DELETE FROM studio_user_virtual_dirs
             WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(dir_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        let dirs = self.list_user_virtual_dirs(viewer).await?;
        let thread_dirs = self.list_user_thread_dirs(viewer).await?;
        Ok((dirs, thread_dirs))
    }

    pub async fn assign_thread_virtual_dir(
        &self,
        viewer: &Actor,
        thread_id: &str,
        dir_id: Option<&str>,
    ) -> FedResult<BTreeMap<String, String>> {
        let thread = self.hydrate_thread(thread_id).await?;
        let viewer_addr = viewer.address.as_canonical();
        let (can_read, _, _) = self.check_thread_access(&thread, &viewer_addr).await?;
        if !can_read {
            return Err(FedError::Forbidden("No access to thread".into()));
        }

        let target_dir = dir_id.map(str::trim).filter(|s| !s.is_empty());
        let mut tx = self.db.begin_write().await?;
        if let Some(did) = target_dir {
            let exists: bool = sqlx::query_scalar::<_, i64>(
                "SELECT EXISTS (
                    SELECT 1 FROM studio_user_virtual_dirs
                    WHERE site_id = $1 AND viewer_address = $2 AND id = $3
                )",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(did)
            .fetch_one(&mut *tx)
            .await?
                != 0;
            if !exists {
                return Err(FedError::NotFound(format!(
                    "Virtual directory '{did}' not found"
                )));
            }
            sqlx::query(
                "UPDATE studio_user_virtual_dirs
                 SET collapsed = 0
                 WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(did)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "INSERT INTO studio_user_thread_dirs (site_id, viewer_address, thread_id, dir_id)
                 VALUES ($1, $2, $3, $4)
                 ON CONFLICT (site_id, viewer_address, thread_id) DO UPDATE SET
                    dir_id = excluded.dir_id",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .bind(did)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM studio_user_thread_dirs
                 WHERE site_id = $1 AND viewer_address = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&viewer_addr)
            .bind(thread_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;

        self.list_user_thread_dirs(viewer).await
    }

    async fn list_user_thread_drafts(&self, viewer: &Actor) -> FedResult<Vec<NewThreadDraftDto>> {
        let rows = sqlx::query(
            "SELECT id, title, prompt, project_id, summary_agent, updated_at
             FROM studio_user_thread_drafts
             WHERE site_id = $1 AND viewer_address = $2
             ORDER BY updated_at DESC",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| NewThreadDraftDto {
                id: r.get(0),
                title: r.get(1),
                prompt: r.get(2),
                project_id: r.get(3),
                summary_agent: r.get(4),
                updated_at: r.get(5),
            })
            .collect())
    }

    pub async fn upsert_user_thread_draft(
        &self,
        viewer: &Actor,
        req: UpsertDraftReq,
    ) -> FedResult<NewThreadDraftDto> {
        let draft_id = req
            .id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("draft-{}", short_hex(8)));
        let updated_at = now_iso();
        let viewer_addr = viewer.address.as_canonical();

        sqlx::query(
            "INSERT INTO studio_user_thread_drafts
                (id, site_id, viewer_address, title, prompt, project_id, summary_agent, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (id) DO UPDATE SET
                title = excluded.title,
                prompt = excluded.prompt,
                project_id = excluded.project_id,
                summary_agent = excluded.summary_agent,
                updated_at = excluded.updated_at",
        )
        .bind(&draft_id)
        .bind(self.site_id())
        .bind(&viewer_addr)
        .bind(&req.title)
        .bind(&req.prompt)
        .bind(&req.project_id)
        .bind(&req.summary_agent)
        .bind(&updated_at)
        .execute(self.db.pool())
        .await?;

        Ok(NewThreadDraftDto {
            id: draft_id,
            title: req.title,
            prompt: req.prompt,
            project_id: req.project_id,
            summary_agent: req.summary_agent,
            updated_at,
        })
    }

    pub async fn delete_user_thread_draft(&self, viewer: &Actor, draft_id: &str) -> FedResult<()> {
        let deleted = sqlx::query(
            "DELETE FROM studio_user_thread_drafts
             WHERE site_id = $1 AND viewer_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(viewer.address.as_canonical())
        .bind(draft_id)
        .execute(self.db.pool())
        .await?
        .rows_affected();
        if deleted == 0 {
            return Err(FedError::NotFound(format!(
                "Draft '{draft_id}' not found"
            )));
        }
        Ok(())
    }

    // ========================================================================
    // Mail Gate Policy & Holds
    // ========================================================================

    pub async fn get_studio_gate_policy(&self) -> FedResult<MailGatePolicyDto> {
        let policy_row = sqlx::query(
            "SELECT gate_cross_harness, gate_cross_site
             FROM studio_gate_policy
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_optional(self.db.pool())
        .await?;

        let (gate_cross_harness, gate_cross_site) = match policy_row {
            Some(r) => (r.get::<i64, _>(0) != 0, r.get::<i64, _>(1) != 0),
            None => (true, true),
        };

        let pause_rows = sqlx::query(
            "SELECT sender_address, paused, reason
             FROM fed_sender_pauses
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut paused_senders = BTreeMap::new();
        for r in pause_rows {
            paused_senders.insert(
                r.get(0),
                PausedSenderPolicyDto {
                    paused: r.get::<i64, _>(1) != 0,
                    reason: r.get(2),
                },
            );
        }

        let inbound_rows = sqlx::query(
            "SELECT address, hold_inbound
             FROM fed_correspondents
             WHERE site_id = $1 AND hold_inbound != 0",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut inbound_hold_targets = BTreeMap::new();
        for r in inbound_rows {
            inbound_hold_targets.insert(r.get(0), r.get::<i64, _>(1) != 0);
        }

        Ok(MailGatePolicyDto {
            gate_cross_harness,
            gate_cross_site,
            paused_senders,
            inbound_hold_targets,
        })
    }

    pub async fn update_studio_gate_policy(
        &self,
        actor: &Actor,
        req: UpdateGatePolicyReq,
    ) -> FedResult<MailGatePolicyDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may update mail gate policy".into(),
            ));
        }

        let current = self.get_studio_gate_policy().await?;
        let next_cross_harness = req.gate_cross_harness.unwrap_or(current.gate_cross_harness);
        let next_cross_site = req.gate_cross_site.unwrap_or(current.gate_cross_site);

        sqlx::query(
            "INSERT INTO studio_gate_policy (site_id, gate_cross_harness, gate_cross_site)
             VALUES ($1, $2, $3)
             ON CONFLICT (site_id) DO UPDATE SET
                gate_cross_harness = excluded.gate_cross_harness,
                gate_cross_site = excluded.gate_cross_site,
                updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)",
        )
        .bind(self.site_id())
        .bind(next_cross_harness)
        .bind(next_cross_site)
        .execute(self.db.pool())
        .await?;

        if let Some(paused_map) = req.paused_senders {
            for (addr_str, ps) in paused_map {
                let addr = Address::from_str(addr_str.trim())
                    .map_err(|e| FedError::BadRequest(format!("Invalid sender address: {e}")))?;
                self.set_sender_paused(actor, &addr, ps.paused, &ps.reason)
                    .await?;
            }
        }

        if let Some(inbound_map) = req.inbound_hold_targets {
            for (addr_str, hold) in inbound_map {
                let addr = Address::from_str(addr_str.trim())
                    .map_err(|e| FedError::BadRequest(format!("Invalid target address: {e}")))?;
                self.set_inbound_hold_policy(actor, &addr, hold).await?;
            }
        }

        let updated = self.get_studio_gate_policy().await?;
        self.publish_studio_event(
            "gate_policy_updated",
            None,
            None,
            &serde_json::to_value(&updated).unwrap_or(Value::Null),
        );
        Ok(updated)
    }

    pub async fn list_studio_holds(
        &self,
        viewer: &Actor,
        status_filter: Option<&str>,
    ) -> FedResult<Vec<MailGateHoldDto>> {
        let rows = if let Some(status) = status_filter {
            sqlx::query(
                "SELECT h.id, h.direction, h.message_id, h.target_address, h.revision,
                        h.content_hash, h.recipients_hash, h.attachments_hash, h.reason,
                        h.status, h.decided_by, h.decided_at, h.created_at,
                        m.thread_id, m.triggered_by_seq, m.run_id, m.sender, m.sender_harness,
                        m.sender_site, m.recipient, m.recipient_harness, m.recipient_site,
                        m.scope, m.payload_preview, m.attachment_paths_json, m.approvers_json
                 FROM fed_holds h
                 LEFT JOIN studio_hold_meta m ON m.hold_id = h.id
                 WHERE h.site_id = $1 AND h.status = $2
                 ORDER BY h.created_at ASC",
            )
            .bind(self.site_id())
            .bind(status)
            .fetch_all(self.db.pool())
            .await?
        } else {
            sqlx::query(
                "SELECT h.id, h.direction, h.message_id, h.target_address, h.revision,
                        h.content_hash, h.recipients_hash, h.attachments_hash, h.reason,
                        h.status, h.decided_by, h.decided_at, h.created_at,
                        m.thread_id, m.triggered_by_seq, m.run_id, m.sender, m.sender_harness,
                        m.sender_site, m.recipient, m.recipient_harness, m.recipient_site,
                        m.scope, m.payload_preview, m.attachment_paths_json, m.approvers_json
                 FROM fed_holds h
                 LEFT JOIN studio_hold_meta m ON m.hold_id = h.id
                 WHERE h.site_id = $1
                 ORDER BY h.created_at ASC",
            )
            .bind(self.site_id())
            .fetch_all(self.db.pool())
            .await?
        };

        let viewer_addr = viewer.address.as_canonical();
        let is_admin = self.is_site_admin(viewer);
        let mut out = Vec::new();
        for r in rows {
            let thread_id_opt: Option<String> = r.get(13);
            let approvers: Vec<String> = r
                .get::<Option<String>, _>(25)
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();
            let is_approver = approvers.iter().any(|app| {
                app == &viewer_addr
                    || Address::from_str(app)
                        .is_ok_and(|a| {
                            a.site == viewer.address.site
                                && a.short_name() == viewer.address.short_name()
                        })
            });
            if let Some(ref tid) = thread_id_opt {
                if let Ok(thread) = self.hydrate_thread(tid).await {
                    let (can_read, _, _) = self.check_thread_access(&thread, &viewer_addr).await?;
                    if !can_read && !is_approver && !is_admin {
                        continue;
                    }
                } else if !is_approver && !is_admin {
                    continue;
                }
            } else if !is_approver && !is_admin {
                continue;
            }

            let target_addr: String = r.get(3);
            let target_site = Address::from_str(&target_addr)
                .map(|a| a.site)
                .unwrap_or_else(|_| self.site_id().to_owned());
            let attachment_paths: Vec<String> = r
                .get::<Option<String>, _>(24)
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_default();

            out.push(MailGateHoldDto {
                id: r.get(0),
                thread_id: thread_id_opt.unwrap_or_default(),
                triggered_by_seq: r.get::<Option<i64>, _>(14).unwrap_or(0),
                run_id: r.get(15),
                direction: r.get(1),
                message_id: r.get(2),
                sender: r.get::<Option<String>, _>(16).unwrap_or_default(),
                sender_harness: r.get::<Option<String>, _>(17).unwrap_or_default(),
                sender_site: r
                    .get::<Option<String>, _>(18)
                    .unwrap_or_else(|| self.site_id().to_owned()),
                recipient: r.get::<Option<String>, _>(19).unwrap_or(target_addr),
                recipient_harness: r.get::<Option<String>, _>(20).unwrap_or_default(),
                recipient_site: r.get::<Option<String>, _>(21).unwrap_or(target_site),
                scope: r
                    .get::<Option<String>, _>(22)
                    .unwrap_or_else(|| "resource-owner".into()),
                payload_preview: r.get::<Option<String>, _>(23).unwrap_or_default(),
                attachment_paths,
                revision: r.get(4),
                content_hash: r.get(5),
                recipients_hash: r.get(6),
                attachments_hash: r.get(7),
                reason: r.get(8),
                status: r.get(9),
                created_at: ms_to_dt(r.get(12)).to_rfc3339_opts(SecondsFormat::Micros, true),
                decided_by: r.get(10),
                decided_at: r
                    .get::<Option<i64>, _>(11)
                    .map(|ms| ms_to_dt(ms).to_rfc3339_opts(SecondsFormat::Micros, true)),
                approvers,
            });
        }
        Ok(out)
    }

    pub async fn decide_studio_hold(
        &self,
        actor: &Actor,
        hold_id: &str,
        req: DecideHoldReq,
    ) -> FedResult<MailGateHoldDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only an authenticated human may decide a mail gate hold".into(),
            ));
        }
        let action = match req.action.trim().to_ascii_lowercase().as_str() {
            "release" => HoldDecisionAction::Release,
            "reject" => HoldDecisionAction::Reject,
            other => {
                return Err(FedError::BadRequest(format!(
                    "Invalid hold decision action '{other}' (expected 'release' or 'reject')"
                )));
            }
        };

        if let Some(ref pol) = req.grant_policy
            && !is_valid_share_policy(pol.trim())
        {
            return Err(FedError::BadRequest(format!(
                "Invalid grantPolicy '{pol}'"
            )));
        }

        let hold_uuid = parse_uuid(hold_id)?;
        let row = sqlx::query(
            "SELECT h.revision, h.content_hash, h.recipients_hash, h.attachments_hash,
                    h.message_id, h.target_address, h.reason,
                    m.thread_id, m.triggered_by_seq, m.recipient, m.sender, m.approvers_json
             FROM fed_holds h
             LEFT JOIN studio_hold_meta m ON m.hold_id = h.id
             WHERE h.site_id = $1 AND h.id = $2",
        )
        .bind(self.site_id())
        .bind(hold_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Hold '{hold_id}' not found")))?;

        let actor_addr = actor.address.as_canonical();
        let is_admin = self.is_site_admin(actor);
        let thread_id_opt: Option<String> = row.get(7);
        let sender_addr_str: String = row.get::<Option<String>, _>(10).unwrap_or_default();
        let approvers: Vec<String> = row
            .get::<Option<String>, _>(11)
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok())
            .unwrap_or_default();

        let is_designated_approver = approvers.iter().any(|app| {
            app == &actor_addr
                || Address::from_str(app).is_ok_and(|a| {
                    a.site == actor.address.site && a.short_name() == actor.address.short_name()
                })
        });
        if !approvers.is_empty() {
            if !is_designated_approver {
                return Err(FedError::Forbidden(format!(
                    "Actor {} is not an authorized owner/approver for this resource request",
                    actor_addr
                )));
            }
        } else if let Some(ref tid) = thread_id_opt {
            let t = self.hydrate_thread(tid).await?;
            let (_, can_talk, _) = self.check_thread_access(&t, &actor_addr).await?;
            if (!sender_addr_str.is_empty() && sender_addr_str == actor_addr)
                || (!can_talk && !is_admin)
            {
                return Err(FedError::Forbidden(
                    "Not authorized to decide this hold".into(),
                ));
            }
        } else if !is_admin {
            return Err(FedError::Forbidden(
                "Site admin permission required to decide non-thread holds".into(),
            ));
        }

        let thread_opt = match thread_id_opt {
            Some(ref tid) => self.hydrate_thread(tid).await.ok(),
            None => None,
        };

        let decision = HoldDecisionRequest {
            action,
            revision: req.revision.unwrap_or_else(|| row.get(0)),
            content_hash: req.content_hash.unwrap_or_else(|| row.get(1)),
            recipients_hash: req.recipients_hash.unwrap_or_else(|| row.get(2)),
            attachments_hash: req.attachments_hash.unwrap_or_else(|| row.get(3)),
        };

        let resp = self.decide_hold(actor, hold_uuid, decision).await?;
        let message_id: String = row.get(4);
        let target_address_str: String = row.get(5);
        let hold_reason: String = row.get(6);
        let triggered_by_seq: i64 = row.get::<Option<i64>, _>(8).unwrap_or(0);
        let recipient_addr: String = row
            .get::<Option<String>, _>(9)
            .unwrap_or_else(|| target_address_str.clone());

        let policy_applied = req
            .grant_policy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        if action == HoldDecisionAction::Release
            && let Some(ref pol) = policy_applied
            && pol != "always_ask"
            && let (Ok(res_addr), Ok(grantee_addr)) = (
                Address::from_str(&recipient_addr),
                Address::from_str(&sender_addr_str),
            )
        {
            let _ = self
                .set_resource_share_policy(actor, &res_addr, &grantee_addr, pol)
                .await?;
        }

        // Append immutable record to `studio_approval_history`.
        let now = now_iso();
        let history_id = format!("aph-{}", short_hex(8));
        sqlx::query(
            "INSERT INTO studio_approval_history
                (id, site_id, hold_id, thread_id, resource_address, requester_address,
                 approver_address, decision, policy_applied, reason, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
        )
        .bind(&history_id)
        .bind(self.site_id())
        .bind(hold_id)
        .bind(&thread_id_opt)
        .bind(&recipient_addr)
        .bind(if sender_addr_str.is_empty() {
            &actor_addr
        } else {
            &sender_addr_str
        })
        .bind(&actor_addr)
        .bind(if action == HoldDecisionAction::Release {
            "approved"
        } else {
            "rejected"
        })
        .bind(&policy_applied)
        .bind(&hold_reason)
        .bind(&now)
        .execute(self.db.pool())
        .await?;

        if let Some(ref thread) = thread_opt {
            let mut tx = self.db.begin_write().await?;
            if action == HoldDecisionAction::Release {
                let participant_addr = if target_address_str != recipient_addr
                    && self
                        .list_studio_identities(None)
                        .await
                        .unwrap_or_default()
                        .iter()
                        .any(|i| i.address == target_address_str)
                {
                    &target_address_str
                } else {
                    &recipient_addr
                };
                sqlx::query(
                    "INSERT INTO studio_thread_participants
                        (thread_id, address, subscribed, trigger_policy)
                     VALUES ($1, $2, 1, 'mention')
                     ON CONFLICT (thread_id, address) DO UPDATE SET subscribed = 1",
                )
                .bind(&thread.id)
                .bind(participant_addr)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query(
                "INSERT INTO studio_thread_events (id, thread_id, actor, action, detail, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(format!("ev-{}", short_hex(8)))
            .bind(&thread.id)
            .bind(&actor_addr)
            .bind(if action == HoldDecisionAction::Release {
                format!(
                    "Approved resource access for @{}",
                    visible_identity_addr(&recipient_addr)
                )
            } else {
                format!(
                    "Rejected resource access for @{}",
                    visible_identity_addr(&recipient_addr)
                )
            })
            .bind(format!(
                "{} · rev {} · {}",
                resp.hold.message_id, resp.hold.revision, resp.hold.content_hash
            ))
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            if action == HoldDecisionAction::Release {
                let identities = self.list_studio_identities(None).await?;
                let agent_identity = identities
                    .into_iter()
                    .find(|i| i.address == target_address_str || i.address == recipient_addr)
                    .unwrap_or_else(|| {
                        let parsed = Address::from_str(&target_address_str).ok();
                        StudioIdentityDto {
                            address: target_address_str.clone(),
                            name: parsed
                                .as_ref()
                                .map(|a| a.short_name().to_owned())
                                .unwrap_or_else(|| target_address_str.clone()),
                            site: parsed
                                .as_ref()
                                .map(|a| a.site.clone())
                                .unwrap_or_else(|| self.site_id().to_owned()),
                            kind: "agent".into(),
                            display_name: target_address_str.clone(),
                            role: "Agent".into(),
                            harness: None,
                            model: None,
                            context_window: None,
                            sandbox_mode: None,
                            reasoning_effort: None,
                            status: "online".into(),
                            worker_address: None,
                            creator: None,
                            archived: false,
                            archived_at: None,
                            origin_thread_id: None,
                            origin_thread_iid: None,
                            origin_thread_title: None,
                            working_threads: Vec::new(),
                        }
                    });
                let conv_addr = Address::from_str(&target_address_str)
                    .unwrap_or_else(|_| resp.hold.target_address.clone());
                let run_id = self
                    .start_run_and_spawn_watcher(
                        &thread.id,
                        thread.project_id.as_deref(),
                        triggered_by_seq,
                        &agent_identity,
                        &conv_addr,
                        &message_id,
                        resp.admitted_turn_id,
                    )
                    .await?;
                sqlx::query("UPDATE studio_hold_meta SET run_id = $2 WHERE hold_id = $1")
                    .bind(hold_id)
                    .bind(&run_id)
                    .execute(self.db.pool())
                    .await?;
            }
        }

        let updated = self
            .list_studio_holds(actor, None)
            .await?
            .into_iter()
            .find(|h| h.id == hold_id)
            .ok_or_else(|| FedError::NotFound(format!("Hold '{hold_id}' not found")))?;

        self.publish_studio_event(
            "hold_decided",
            thread_id_opt.as_deref(),
            thread_opt.as_ref().and_then(|t| t.project_id.as_deref()),
            &serde_json::to_value(&updated).unwrap_or(Value::Null),
        );
        Ok(updated)
    }
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::SiteConfig;

    async fn test_engine(site_id: &str) -> FederationEngine {
        let cfg = SiteConfig::builder()
            .site_id(site_id)
            .endpoint("http://127.0.0.1:0")
            .database_url(":memory:")
            .build();
        FederationEngine::open(cfg).await.unwrap()
    }

    fn mk_identity(address: &str, kind: &str) -> StudioIdentityDto {
        let parsed = Address::from_str(address).unwrap();
        StudioIdentityDto {
            address: address.into(),
            name: parsed.short_name().into(),
            site: parsed.site.clone(),
            kind: kind.into(),
            display_name: parsed.short_name().into(),
            role: "test".into(),
            harness: (kind == "agent").then(|| "codex".into()),
            model: None,
            context_window: None,
            sandbox_mode: None,
            reasoning_effort: None,
            status: "online".into(),
            worker_address: None,
            creator: None,
            archived: false,
            archived_at: None,
            origin_thread_id: None,
            origin_thread_iid: None,
            origin_thread_title: None,
            working_threads: Vec::new(),
        }
    }

    #[test]
    fn parse_studio_mentions_supports_tilde_uuid_site_and_unique_shorthand() {
        let alice_addr = "alice~550e8400-e29b-41d4-a716-446655440000@laptop";
        let bob_addr = "bob~11111111-2222-3333-4444-555555555555@idc";
        let codex_addr = "codex~99999999-aaaa-bbbb-cccc-dddddddddddd@laptop";
        let dup_a = "worker~aaaaaaaa-0000-0000-0000-000000000001@site-a";
        let dup_b = "worker~bbbbbbbb-0000-0000-0000-000000000002@site-b";

        let ids = vec![
            mk_identity(alice_addr, "human"),
            mk_identity(bob_addr, "human"),
            mk_identity(codex_addr, "agent"),
            mk_identity(dup_a, "agent"),
            mk_identity(dup_b, "agent"),
        ];

        let text = concat!(
            "Hi @alice~550e8400-e29b-41d4-a716-446655440000@laptop, ",
            "cc @bob@idc and @codex please check.\n",
            "Ambiguous @worker should not match, but @worker@site-b should.\n",
            "Ignore `@alice` and ```\n@codex\n``` and email test@bob.com."
        );
        let mentions = parse_studio_mentions(text, &ids);
        assert_eq!(
            mentions,
            vec![
                alice_addr.to_string(),
                bob_addr.to_string(),
                codex_addr.to_string(),
                dup_b.to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn resolve_or_seed_local_owner_is_idempotent_and_seeds_once() {
        let engine = test_engine("laptop").await;
        let owner1 = engine.resolve_or_seed_local_owner().await.unwrap();
        let owner2 = engine.resolve_or_seed_local_owner().await.unwrap();
        assert_eq!(owner1.address, owner2.address);
        assert!(owner1.address.discriminator_id().is_some());
        assert_eq!(owner1.address.site, "laptop");

        let projects = engine.list_visible_projects(&owner1).await.unwrap();
        assert_eq!(projects.len(), 1);
        let threads = engine.list_visible_threads(&owner1).await.unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].iid, 1);

        // Calling again does not duplicate starter rows.
        let _ = engine.resolve_or_seed_local_owner().await.unwrap();
        assert_eq!(engine.list_visible_projects(&owner1).await.unwrap().len(), 1);
        assert_eq!(engine.list_visible_threads(&owner1).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn project_acl_enforces_creator_admin_talk_read_and_last_wiki_guard() {
        let engine = test_engine("laptop").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();
        let bob = engine
            .ensure_human_user("oidc", "bob", "bob", "Bob")
            .await
            .unwrap();
        let carol = engine
            .ensure_human_user("oidc", "carol", "carol", "Carol")
            .await
            .unwrap();
        let dave = engine
            .ensure_human_user("oidc", "dave", "dave", "Dave")
            .await
            .unwrap();

        let proj = engine
            .create_studio_project(
                &alice,
                CreateProjectReq {
                    name: "AXI Core".into(),
                    description: "RTL checks".into(),
                    initial_members: vec![
                        UpsertMemberReq {
                            address: bob.address.as_canonical(),
                            permission: "talk".into(),
                        },
                        UpsertMemberReq {
                            address: carol.address.as_canonical(),
                            permission: "read".into(),
                        },
                    ],
                },
            )
            .await
            .unwrap();

        // Dave is not a member -> cannot see project.
        assert!(engine.list_visible_projects(&dave).await.unwrap().is_empty());
        assert!(matches!(
            engine.list_project_wiki(&dave, &proj.id).await,
            Err(FedError::Forbidden(_))
        ));

        // Carol (read) can read wiki, cannot edit wiki or manage members.
        assert_eq!(engine.list_project_wiki(&carol, &proj.id).await.unwrap().len(), 1);
        assert!(matches!(
            engine
                .upsert_project_wiki_page(
                    &carol,
                    &proj.id,
                    UpsertWikiPageReq {
                        slug: None,
                        group: None,
                        title: "Notes".into(),
                        body: "hi".into(),
                    }
                )
                .await,
            Err(FedError::Forbidden(_))
        ));

        // Bob (talk) can edit wiki, cannot add members or delete wiki pages.
        let page2 = engine
            .upsert_project_wiki_page(
                &bob,
                &proj.id,
                UpsertWikiPageReq {
                    slug: None,
                    group: Some("Specs".into()),
                    title: "AXI4 Spec".into(),
                    body: "# Spec".into(),
                },
            )
            .await
            .unwrap();
        assert!(matches!(
            engine
                .add_studio_project_member(
                    &bob,
                    &proj.id,
                    UpsertMemberReq {
                        address: dave.address.as_canonical(),
                        permission: "read".into(),
                    }
                )
                .await,
            Err(FedError::Forbidden(_))
        ));
        assert!(matches!(
            engine.delete_project_wiki_page(&bob, &proj.id, &page2.slug).await,
            Err(FedError::Forbidden(_))
        ));

        // Alice (creator) can delete page2, but cannot delete the last remaining page ('home').
        engine
            .delete_project_wiki_page(&alice, &proj.id, &page2.slug)
            .await
            .unwrap();
        assert!(matches!(
            engine.delete_project_wiki_page(&alice, &proj.id, "home").await,
            Err(FedError::BadRequest(_))
        ));

        // Promote Bob to admin -> Bob can add/remove Dave, cannot remove Alice.
        let proj = engine
            .update_studio_project_member(
                &alice,
                &proj.id,
                &bob.address.as_canonical(),
                "admin",
            )
            .await
            .unwrap();
        assert_eq!(proj.members.len(), 2);

        let proj = engine
            .add_studio_project_member(
                &bob,
                &proj.id,
                UpsertMemberReq {
                    address: dave.address.as_canonical(),
                    permission: "read".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(proj.members.len(), 3);
        assert!(matches!(
            engine
                .remove_studio_project_member(&bob, &proj.id, &alice.address.as_canonical())
                .await,
            Err(FedError::BadRequest(_))
        ));
    }

    #[tokio::test]
    async fn thread_creation_and_unread_mention_triage() {
        let engine = test_engine("laptop").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();
        let bob_uuid = engine.identity.actor_uuid("human", "bob-uid");
        let bob_addr = Address::with_id("bob", &bob_uuid, "laptop").unwrap();
        let bob = engine
            .ensure_human_user("oidc", "bob", &bob_addr.local, "Bob")
            .await
            .unwrap();
        let carol = engine
            .ensure_human_user("oidc", "carol", "carol", "Carol")
            .await
            .unwrap();
        let dave = engine
            .ensure_human_user("oidc", "dave", "dave", "Dave")
            .await
            .unwrap();

        let proj = engine
            .create_studio_project(
                &alice,
                CreateProjectReq {
                    name: "Triage".into(),
                    description: "Test".into(),
                    initial_members: vec![
                        UpsertMemberReq {
                            address: bob.address.as_canonical(),
                            permission: "talk".into(),
                        },
                        UpsertMemberReq {
                            address: carol.address.as_canonical(),
                            permission: "read".into(),
                        },
                    ],
                },
            )
            .await
            .unwrap();

        let thread = engine
            .create_studio_thread(
                &alice,
                CreateThreadReq {
                    title: String::new(),
                    prompt: format!("@{} please review #1", bob.address),
                    project_id: Some(proj.id.clone()),
                    summary_agent: None,
                    labels: vec!["review".into()],
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(thread.title, "Please review #1");

        // Dave has no access; Carol has read-only access.
        assert!(matches!(
            engine.get_studio_thread(&dave, &thread.id).await,
            Err(FedError::Forbidden(_))
        ));
        assert!(matches!(
            engine
                .submit_studio_post(
                    &carol,
                    &thread.id,
                    SubmitPostReq {
                        body: "attempt".into(),
                        ..Default::default()
                    }
                )
                .await,
            Err(FedError::Forbidden(_))
        ));

        // Bob has 1 unread subscribed thread and 1 unhandled mention.
        let dash = engine.get_studio_inbox_dashboard(&bob).await.unwrap();
        assert_eq!(dash.unhandled_mentions.len(), 1);
        assert_eq!(dash.subscribed_updates.len(), 1);
        assert_eq!(dash.actionable_count, 2);

        engine
            .mark_studio_mention_handled(&bob, &thread.id, 1)
            .await
            .unwrap();
        let dash2 = engine.get_studio_inbox_dashboard(&bob).await.unwrap();
        assert_eq!(dash2.unhandled_mentions.len(), 0);
        assert_eq!(dash2.subscribed_updates.len(), 1);

        engine.mark_studio_thread_read(&bob, &thread.id).await.unwrap();
        let dash3 = engine.get_studio_inbox_dashboard(&bob).await.unwrap();
        assert_eq!(dash3.actionable_count, 0);
    }

    #[tokio::test]
    async fn virtual_dir_cycle_and_reparent_checks() {
        let engine = test_engine("laptop").await;
        let owner = engine.resolve_or_seed_local_owner().await.unwrap();
        let thread = engine.list_visible_threads(&owner).await.unwrap().remove(0);

        let dirs = engine
            .create_user_virtual_dir(
                &owner,
                CreateVirtualDirReq {
                    name: "Root".into(),
                    parent_id: None,
                    icon: Some("folder".into()),
                    color: None,
                },
            )
            .await
            .unwrap();
        let root_id = dirs[0].id.clone();

        let dirs = engine
            .create_user_virtual_dir(
                &owner,
                CreateVirtualDirReq {
                    name: "Child".into(),
                    parent_id: Some(root_id.clone()),
                    icon: None,
                    color: None,
                },
            )
            .await
            .unwrap();
        let child_id = dirs[1].id.clone();

        let dirs = engine
            .create_user_virtual_dir(
                &owner,
                CreateVirtualDirReq {
                    name: "Grandchild".into(),
                    parent_id: Some(child_id.clone()),
                    icon: None,
                    color: None,
                },
            )
            .await
            .unwrap();
        let grandchild_id = dirs[2].id.clone();

        // Moving Root under itself or under Grandchild must fail with BadRequest.
        assert!(matches!(
            engine
                .update_user_virtual_dir(
                    &owner,
                    &root_id,
                    UpdateVirtualDirReq {
                        parent_id: Some(Some(root_id.clone())),
                        ..Default::default()
                    }
                )
                .await,
            Err(FedError::BadRequest(_))
        ));
        assert!(matches!(
            engine
                .update_user_virtual_dir(
                    &owner,
                    &root_id,
                    UpdateVirtualDirReq {
                        parent_id: Some(Some(grandchild_id.clone())),
                        ..Default::default()
                    }
                )
                .await,
            Err(FedError::BadRequest(_))
        ));

        // Assign thread to Child, then delete Child -> Grandchild and thread reparent to Root.
        let map = engine
            .assign_thread_virtual_dir(&owner, &thread.id, Some(&child_id))
            .await
            .unwrap();
        assert_eq!(map.get(&thread.id).map(String::as_str), Some(child_id.as_str()));

        let (remaining_dirs, next_map) = engine
            .delete_user_virtual_dir(&owner, &child_id)
            .await
            .unwrap();
        let gc = remaining_dirs
            .iter()
            .find(|d| d.id == grandchild_id)
            .unwrap();
        assert_eq!(gc.parent_id.as_deref(), Some(root_id.as_str()));
        assert_eq!(
            next_map.get(&thread.id).map(String::as_str),
            Some(root_id.as_str())
        );
    }

    #[tokio::test]
    async fn per_site_unique_name_enforced_across_humans_active_and_archived_agents() {
        let site_la = test_engine("site-la").await;
        let site_nyc = test_engine("site-nyc").await;

        let alice = site_la
            .ensure_human_user("oidc", "sub-alice-1", "alice", "Alice")
            .await
            .unwrap();
        // Same short name with different UUID or subject on the SAME site must be rejected.
        let dup_uuid = Uuid::new_v4();
        let dup_local = format!("ALICE~{dup_uuid}");
        assert!(matches!(
            site_la
                .ensure_human_user("oidc", "sub-alice-2", &dup_local, "Alice Clone")
                .await,
            Err(FedError::Conflict { .. })
        ));

        // Cross-site same short name stays allowed.
        let remote_alice = site_nyc
            .ensure_human_user("oidc", "sub-alice-nyc", "alice", "Alice NYC")
            .await
            .unwrap();
        assert_eq!(remote_alice.address.site, "site-nyc");

        // Register a worker resource & spawn an agent, then archive it: `<name>` stays reserved.
        site_la
            .register_correspondent(
                &"codex-pool@site-la".parse().unwrap(),
                CorrespondentKind::Service,
                "Codex Runner",
                json!({ "harness": "codex" }),
                false,
                false,
            )
            .await
            .unwrap();

        let spawned = site_la
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    name: Some("reviewer".into()),
                    display_name: None,
                    worker_address: "codex-pool@site-la".into(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(spawned.name, "reviewer");

        // Trying to spawn another agent with the same short name (case-insensitive) fails.
        assert!(matches!(
            site_la
                .spawn_studio_agent(
                    &alice,
                    SpawnAgentReq {
                        name: Some("REVIEWER".into()),
                        display_name: None,
                        worker_address: "codex-pool@site-la".into(),
                        model: None,
                        reasoning_effort: None,
                        sandbox_mode: None,
                        origin_thread_id: None,
                    },
                    None,
                )
                .await,
            Err(FedError::Conflict { .. })
        ));

        // Archiving keeps the `<name>` reserved on this site.
        let archived = site_la
            .archive_studio_agent(&alice, &spawned.address)
            .await
            .unwrap();
        assert!(archived.archived);
        assert!(matches!(
            site_la
                .spawn_studio_agent(
                    &alice,
                    SpawnAgentReq {
                        name: Some("reviewer".into()),
                        display_name: None,
                        worker_address: "codex-pool@site-la".into(),
                        model: None,
                        reasoning_effort: None,
                        sandbox_mode: None,
                        origin_thread_id: None,
                    },
                    None,
                )
                .await,
            Err(FedError::Conflict { .. })
        ));
    }

    #[tokio::test]
    async fn zero_initial_agents_spawn_reuse_across_threads_and_archive() {
        let engine = test_engine("laptop").await;
        let owner = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();

        let workers = WorkerSupervisorSnapshot {
            managed: true,
            workspaces_dir: "/tmp/misakas-test-ws".into(),
            workers: vec![
                crate::supervisor::WorkerStatus {
                    name: "codex-runner".into(),
                    harness: "codex".into(),
                    wrapper_path: "/usr/bin/codex".into(),
                    state: "running".into(),
                    pid: Some(1234),
                    restarts: 0,
                    last_error: None,
                },
                crate::supervisor::WorkerStatus {
                    name: "meka-runner".into(),
                    harness: "meka".into(),
                    wrapper_path: "/usr/bin/meka".into(),
                    state: "running".into(),
                    pid: Some(1235),
                    restarts: 0,
                    last_error: None,
                },
            ],
        };

        // Fresh site has ZERO agent identities even when workers are running.
        let ids_before = engine.list_studio_identities(Some(&workers)).await.unwrap();
        assert_eq!(ids_before.iter().filter(|i| i.kind == "agent").count(), 0);
        let res = engine
            .list_studio_worker_resources(Some(&workers))
            .await
            .unwrap();
        assert_eq!(res.len(), 2);

        // Create thread #1 with inline agent spawn.
        let th1 = engine
            .create_studio_thread(
                &owner,
                CreateThreadReq {
                    title: "Thread One".into(),
                    prompt: "Initial audit".into(),
                    project_id: None,
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: Some(SpawnAgentReq {
                        name: Some("helper-1".into()),
                        display_name: Some("Helper 1".into()),
                        worker_address: "codex-runner@laptop".into(),
                        model: Some("gpt-5.4".into()),
                        reasoning_effort: Some("high".into()),
                        sandbox_mode: None,
                        origin_thread_id: None,
                    }),
                },
            )
            .await
            .unwrap();

        let ids_after = engine.list_studio_identities(Some(&workers)).await.unwrap();
        let helper = ids_after
            .iter()
            .find(|i| i.kind == "agent" && i.name == "helper-1")
            .expect("spawned agent present");
        assert_eq!(helper.origin_thread_id.as_deref(), Some(th1.id.as_str()));
        assert_eq!(helper.origin_thread_iid, Some(th1.iid));
        assert!(helper.working_threads.iter().any(|t| t.id == th1.id));

        // Mention the same agent in Thread #2 -> reuses the same conversation address!
        let th2 = engine
            .create_studio_thread(
                &owner,
                CreateThreadReq {
                    title: "Thread Two".into(),
                    prompt: format!("@{} check second thread", helper.name),
                    project_id: None,
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();
        assert!(th2.items.iter().any(|item| matches!(
            item,
            ThreadTimelineItemDto::Run(r) if r.agent == helper.address
        )));

        let ids_both = engine.list_studio_identities(Some(&workers)).await.unwrap();
        let helper2 = ids_both
            .iter()
            .find(|i| i.address == helper.address)
            .unwrap();
        assert_eq!(helper2.working_threads.len(), 2);

        // Verify both runs targeted the exact same `conversation_address`.
        let convs: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT conversation_address FROM fed_turns WHERE site_id = 'laptop'",
        )
        .fetch_all(engine.db.pool())
        .await
        .unwrap();
        assert_eq!(convs, vec![helper.address.clone()]);

        // Archive agent -> mention in another post must NOT wake it.
        engine
            .archive_studio_agent(&owner, &helper.address)
            .await
            .unwrap();
        let th2_after = engine
            .submit_studio_post(
                &owner,
                &th2.id,
                SubmitPostReq {
                    body: format!("@{} are you still awake?", helper.name),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let runs_count = th2_after
            .items
            .iter()
            .filter(|i| matches!(i, ThreadTimelineItemDto::Run(_)))
            .count();
        assert_eq!(runs_count, 1);
    }

    #[tokio::test]
    async fn shared_context_mention_default_free_chain_and_no_reply() {
        let engine = test_engine("laptop").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();
        engine
            .register_correspondent(
                &"codex-pool@laptop".parse().unwrap(),
                CorrespondentKind::Service,
                "Codex",
                json!({ "harness": "codex" }),
                false,
                false,
            )
            .await
            .unwrap();

        let alpha = engine
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    name: Some("alpha".into()),
                    display_name: None,
                    worker_address: "codex-pool@laptop".into(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();
        let beta = engine
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    name: Some("beta".into()),
                    display_name: None,
                    worker_address: "codex-pool@laptop".into(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();

        // Mention @alpha in post #1 -> subscribes with default policy = 'mention'.
        let th = engine
            .create_studio_thread(
                &alice,
                CreateThreadReq {
                    title: "Swarm chat".into(),
                    prompt: "Hi @alpha start".into(),
                    project_id: None,
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();
        let alpha_part = th
            .participants
            .iter()
            .find(|p| p.address == alpha.address)
            .unwrap();
        assert_eq!(alpha_part.trigger_policy.as_deref(), Some("mention"));

        // Post #2 without mention does NOT wake alpha.
        let th2 = engine
            .submit_studio_post(
                &alice,
                &th.id,
                SubmitPostReq {
                    body: "Just a note for humans".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let alpha_run_id = th2
            .items
            .iter()
            .find_map(|item| match item {
                ThreadTimelineItemDto::Run(r) if r.agent == alpha.address => Some(r.run_id.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            th2.items
                .iter()
                .filter(|item| matches!(item, ThreadTimelineItemDto::Run(_)))
                .count(),
            1
        );

        // Subscribe beta with 'free' policy, then post #3 -> wakes beta with unseen posts context.
        engine
            .update_studio_participant(
                &alice,
                &th.id,
                UpdateParticipantReq {
                    address: beta.address.clone(),
                    subscribed: Some(true),
                    trigger_policy: Some("free".into()),
                },
            )
            .await
            .unwrap();
        let th3 = engine
            .submit_studio_post(
                &alice,
                &th.id,
                SubmitPostReq {
                    body: "Anyone got thoughts on post 2?".into(),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let beta_run_id = th3
            .items
            .iter()
            .find_map(|item| match item {
                ThreadTimelineItemDto::Run(r) if r.agent == beta.address => Some(r.run_id.clone()),
                _ => None,
            })
            .expect("free-policy beta woke up");

        // Verify beta's queued turn payload included unseen context and `[NO_REPLY]` instruction.
        let beta_snapshot_raw: String = sqlx::query_scalar(
            "SELECT input_snapshot FROM fed_turns WHERE conversation_address = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&beta.address)
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
        assert!(beta_snapshot_raw.contains("Just a note for humans"));
        assert!(beta_snapshot_raw.contains("[NO_REPLY]"));

        // Beta replies `[NO_REPLY]` -> silent completion, no new post created.
        engine
            .finalize_studio_run(
                &th.id,
                th.project_id.as_deref(),
                &beta_run_id,
                &beta.address,
                3,
                Utc::now(),
                "completed",
                "[NO_REPLY]",
                &[],
            )
            .await
            .unwrap();
        let th_after_silent = engine.get_studio_thread(&alice, &th.id).await.unwrap();
        let post_count = th_after_silent
            .items
            .iter()
            .filter(|i| matches!(i, ThreadTimelineItemDto::Post(_)))
            .count();
        assert_eq!(post_count, 3);

        // Alpha finishes mentioning @beta -> chain wakes beta even though alpha ran earlier!
        engine
            .finalize_studio_run(
                &th.id,
                th.project_id.as_deref(),
                &alpha_run_id,
                &alpha.address,
                1,
                Utc::now(),
                "completed",
                "@beta please verify",
                &[],
            )
            .await
            .unwrap();
        let th_after_chain = engine.get_studio_thread(&alice, &th.id).await.unwrap();
        let beta_runs: Vec<_> = th_after_chain
            .items
            .iter()
            .filter_map(|i| match i {
                ThreadTimelineItemDto::Run(r) if r.agent == beta.address => Some(r),
                _ => None,
            })
            .collect();
        assert_eq!(beta_runs.len(), 2);
    }

    #[tokio::test]
    async fn resource_owner_gate_share_expiry_and_approval_history() {
        let site_la = test_engine("site-la").await;
        let jensen = site_la
            .ensure_human_user("oidc", "jensen", "jensen", "Jensen")
            .await
            .unwrap();
        let john = site_la
            .ensure_human_user("oidc", "john", "john", "John")
            .await
            .unwrap();

        // Sync remote resource `claude-code-planner@site-nyc` assigned to `jensen@site-la`.
        let planner_addr: Address = "claude-code-planner@site-nyc".parse().unwrap();
        site_la
            .upsert_directory_resource(&crate::federation::directory::UpsertDirectoryResource {
                address: planner_addr.clone(),
                site_id: "site-nyc".into(),
                kind: CorrespondentKind::Service,
                description: "Claude Code Planner".into(),
                capabilities: json!({
                    "harness": "claude",
                    "acl": {
                        "accessMode": "mesh",
                        "allow": ["jensen@site-la"],
                        "hold": [],
                        "approvers": [],
                        "sharable": true,
                        "unmatchedAction": "reject"
                    }
                }),
                site_endpoint: "http://127.0.0.1:19999".into(),
                site_public_key: "pk-nyc".into(),
                refreshed_at: None,
            })
            .await
            .unwrap();

        // Shared project so both Jensen and John can inspect the thread.
        let proj = site_la
            .create_studio_project(
                &jensen,
                CreateProjectReq {
                    name: "Cross-Site Work".into(),
                    description: "Shared".into(),
                    initial_members: vec![UpsertMemberReq {
                        address: john.address.as_canonical(),
                        permission: "talk".into(),
                    }],
                },
            )
            .await
            .unwrap();

        // Before John ever requests the resource, he is NOT in Jensen's Resource Control list!
        assert!(site_la.list_resource_shares(&jensen).await.unwrap().is_empty());

        // John spawns a local agent backed by `claude-code-planner@site-nyc` and mentions it ->
        // held and routed to local owner Jensen.
        let john_planner = site_la
            .spawn_studio_agent(
                &john,
                SpawnAgentReq {
                    name: Some("john-planner".into()),
                    display_name: None,
                    worker_address: "claude-code-planner@site-nyc".into(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();

        let th = site_la
            .create_studio_thread(
                &john,
                CreateThreadReq {
                    title: "Needs Planner".into(),
                    prompt: format!("Hi @{} please plan this", john_planner.name),
                    project_id: Some(proj.id.clone()),
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();

        let holds = site_la
            .list_studio_holds(&jensen, Some("pending"))
            .await
            .unwrap();
        assert_eq!(holds.len(), 1);
        assert!(holds[0].approvers.contains(&jensen.address.as_canonical()));

        // John now appears on Jensen's Resource Control list with default `always_ask`.
        let shares = site_la.list_resource_shares(&jensen).await.unwrap();
        assert_eq!(shares.len(), 1);
        assert_eq!(shares[0].grantor_address, jensen.address);
        assert_eq!(shares[0].grantee_address, john.address);
        assert_eq!(shares[0].policy, "always_ask");
        assert_eq!(shares[0].request_count, 1);
        assert!(!shares[0].active);

        // John CANNOT self-approve!
        assert!(matches!(
            site_la
                .decide_studio_hold(
                    &john,
                    &holds[0].id,
                    DecideHoldReq {
                        action: "release".into(),
                        revision: None,
                        content_hash: None,
                        recipients_hash: None,
                        attachments_hash: None,
                        grant_policy: None,
                    },
                )
                .await,
            Err(FedError::Forbidden(_))
        ));

        // Note: approving remote hold enqueues into `fed_outbox` even if endpoint is unreachable,
        // or marks delivery. Decide hold with `grant_policy: Some("1d")` records approval history + share.
        let decided = site_la
            .decide_studio_hold(
                &jensen,
                &holds[0].id,
                DecideHoldReq {
                    action: "release".into(),
                    revision: None,
                    content_hash: None,
                    recipients_hash: None,
                    attachments_hash: None,
                    grant_policy: Some("1d".into()),
                },
            )
            .await
            .unwrap();
        assert_eq!(decided.status, "released");

        let history = site_la.list_approval_history(&jensen).await.unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].decision, "approved");
        assert_eq!(history[0].policy_applied.as_deref(), Some("1d"));
        assert_eq!(history[0].requester_address, john.address.as_canonical());

        // With active 1d share, John's next request dispatches immediately WITHOUT a hold!
        let _ = site_la
            .submit_studio_post(
                &john,
                &th.id,
                SubmitPostReq {
                    body: format!("Follow-up for @{}", john_planner.name),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(
            site_la
                .list_studio_holds(&jensen, Some("pending"))
                .await
                .unwrap()
                .is_empty()
        );

        // Reverting policy to `always_ask` causes the next request to hold again.
        site_la
            .set_resource_share_policy(&jensen, &planner_addr, &john.address, "always_ask")
            .await
            .unwrap();
        let _ = site_la
            .submit_studio_post(
                &john,
                &th.id,
                SubmitPostReq {
                    body: format!("Third ping for @{}", john_planner.name),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert_eq!(
            site_la
                .list_studio_holds(&jensen, Some("pending"))
                .await
                .unwrap()
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn user_archive_threads_and_run_delivery_stage_lifecycle() {
        let engine = test_engine("site-a").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();

        let worker_addr: Address = "codex-w@site-a".parse().unwrap();
        engine
            .register_correspondent(
                &worker_addr,
                CorrespondentKind::Service,
                "Worker",
                json!({ "harness": "codex", "default_model": "gpt-5.4" }),
                false,
                false,
            )
            .await
            .unwrap();

        let spawned = engine
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    name: Some("dev".into()),
                    display_name: None,
                    worker_address: worker_addr.as_canonical(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();
        let dev_short = Address::from_str(&spawned.address)
            .unwrap()
            .short_name()
            .to_owned();

        let th = engine
            .create_studio_thread(
                &alice,
                CreateThreadReq {
                    title: "Delivery tracking".into(),
                    prompt: format!("@{dev_short} check staging"),
                    project_id: None,
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();
        let th_id = th.id.clone();

        // Initially queued run exposes delivery_stage = Some("queued").
        let run_stage_0 = th
            .items
            .iter()
            .find_map(|i| match i {
                ThreadTimelineItemDto::Run(r) => r.delivery_stage.clone(),
                _ => None,
            })
            .unwrap();
        assert_eq!(run_stage_0, "queued");

        // Archive and unarchive per viewer.
        let archived = engine
            .set_user_archived_thread(&alice, &th_id, true)
            .await
            .unwrap();
        assert_eq!(archived, vec![th_id.clone()]);
        let boot = engine.studio_bootstrap(&alice, None).await.unwrap();
        assert_eq!(boot.user_archived_ids, vec![th_id.clone()]);

        let unarchived = engine
            .set_user_archived_thread(&alice, &th_id, false)
            .await
            .unwrap();
        assert!(unarchived.is_empty());

        // Worker claim -> delivery_stage becomes "claimed".
        let claimed = engine
            .claim_turn(crate::federation::worker_api::ClaimTurnRequest {
                worker_id: "w-dev-1".into(),
                harness: "codex".into(),
                supports_steer: false,
                lease_seconds: 30,
                conversation_address: None,
                wait_ms: None,
            })
            .await
            .unwrap()
            .unwrap();
        let loaded_claimed = engine.get_studio_thread(&alice, &th_id).await.unwrap();
        let stage_claimed = loaded_claimed
            .items
            .iter()
            .find_map(|i| match i {
                ThreadTimelineItemDto::Run(r) => r.delivery_stage.clone(),
                _ => None,
            })
            .unwrap();
        assert_eq!(stage_claimed, "claimed");

        // Worker dispatch -> delivery_stage becomes "dispatched".
        engine.mark_dispatched(claimed.attempt_id).await.unwrap();
        let loaded_dispatched = engine.get_studio_thread(&alice, &th_id).await.unwrap();
        let stage_dispatched = loaded_dispatched
            .items
            .iter()
            .find_map(|i| match i {
                ThreadTimelineItemDto::Run(r) => r.delivery_stage.clone(),
                _ => None,
            })
            .unwrap();
        assert_eq!(stage_dispatched, "dispatched");
    }

    #[tokio::test]
    async fn update_studio_agent_renames_preserves_uuid_and_updates_config() {
        let engine = test_engine("site-la").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();
        let worker_addr: Address = "codex-pool@site-la".parse().unwrap();
        engine
            .register_correspondent(
                &worker_addr,
                CorrespondentKind::Service,
                "Worker",
                json!({ "harness": "codex", "default_model": "gpt-5" }),
                false,
                false,
            )
            .await
            .unwrap();

        let spawned = engine
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    worker_address: "codex-pool@site-la".into(),
                    name: None,
                    display_name: None,
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();
        let old_disc = Address::from_str(&spawned.address)
            .unwrap()
            .discriminator_id()
            .unwrap()
            .to_owned();

        let updated = engine
            .update_studio_agent(
                &alice,
                &spawned.address,
                UpdateAgentReq {
                    name: Some("planner".into()),
                    display_name: None,
                    worker_address: Some("codex-pool@site-la".into()),
                    model: Some("o3".into()),
                    reasoning_effort: Some("high".into()),
                    sandbox_mode: None,
                },
                None,
            )
            .await
            .unwrap();

        assert_eq!(updated.name, "planner");
        assert_eq!(updated.model.as_deref(), Some("o3"));
        assert_eq!(updated.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(
            Address::from_str(&updated.address)
                .unwrap()
                .discriminator_id()
                .unwrap(),
            old_disc
        );

        let dup_err = engine
            .update_studio_agent(
                &alice,
                &updated.address,
                UpdateAgentReq {
                    name: Some("alice".into()),
                    ..Default::default()
                },
                None,
            )
            .await;
        assert!(dup_err.is_err(), "Renaming to existing site human must fail");
    }

    #[tokio::test]
    async fn parse_thread_wake_link_and_agent_thread_context() {
        assert_eq!(
            parse_thread_wake_link("misaka-thread://laptop/th-42#post-6"),
            (Some("th-42".into()), Some(6))
        );
        assert_eq!(
            parse_thread_wake_link("http://127.0.0.1:8787/threads/th-42#post-12"),
            (Some("th-42".into()), Some(12))
        );
        assert_eq!(
            parse_thread_wake_link("https://hub.example/fed/v1/threads/th%2D9#post-2"),
            (Some("th-9".into()), Some(2))
        );
        assert_eq!(
            parse_thread_wake_link("th-77"),
            (Some("th-77".into()), None)
        );

        let engine = test_engine("laptop").await;
        let alice = engine
            .ensure_human_user("oidc", "alice", "alice", "Alice")
            .await
            .unwrap();
        let bob = engine
            .ensure_human_user("oidc", "bob", "bob", "Bob")
            .await
            .unwrap();
        let proj = engine
            .create_studio_project(
                &alice,
                CreateProjectReq {
                    name: "Core".into(),
                    description: "".into(),
                    initial_members: Vec::new(),
                },
            )
            .await
            .unwrap();

        let worker_addr: Address = "codex-w@laptop".parse().unwrap();
        engine
            .register_correspondent(
                &worker_addr,
                CorrespondentKind::Service,
                "Worker",
                json!({ "harness": "codex", "default_model": "gpt-5" }),
                false,
                false,
            )
            .await
            .unwrap();
        let agent = engine
            .spawn_studio_agent(
                &alice,
                SpawnAgentReq {
                    name: Some("reviewer".into()),
                    display_name: None,
                    worker_address: worker_addr.as_canonical(),
                    model: None,
                    reasoning_effort: None,
                    sandbox_mode: None,
                    origin_thread_id: None,
                },
                None,
            )
            .await
            .unwrap();

        let th = engine
            .create_studio_thread(
                &alice,
                CreateThreadReq {
                    title: "Carry bug".into(),
                    prompt: "Initial context before agent was invited".into(),
                    project_id: Some(proj.id.clone()),
                    summary_agent: None,
                    labels: Vec::new(),
                    spawn_agent: None,
                },
            )
            .await
            .unwrap();

        let th2 = engine
            .submit_studio_post(
                &alice,
                &th.id,
                SubmitPostReq {
                    body: format!("@{} please review #1", agent.name),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(th2.items.iter().any(|i| matches!(i, ThreadTimelineItemDto::Post(p) if p.seq == 2)));

        let row: String = sqlx::query_scalar(
            "SELECT input_snapshot FROM fed_turns WHERE conversation_address = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&agent.address)
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
        let snap: Value = serde_json::from_str(&row).unwrap();
        let expected_link = format!("misaka-thread://laptop/{}#post-2", th.id);
        assert_eq!(
            snap["payload"]["metadata"]["wake_link"].as_str(),
            Some(expected_link.as_str())
        );

        let agent_actor = engine
            .resolve_local_actor(&Address::from_str(&agent.address).unwrap())
            .await
            .unwrap();
        let ctx = engine
            .get_agent_thread_context(&agent_actor, &row, Some(&expected_link), None, 50)
            .await
            .unwrap();
        assert_eq!(ctx["thread_id"], th.id);
        assert_eq!(ctx["wake_post_seq"], 2);
        assert_eq!(ctx["total_posts"], 2);
        assert_eq!(ctx["posts"].as_array().unwrap().len(), 2);

        // Non-member human (bob) must still be forbidden from project thread context
        let bob_err = engine
            .get_agent_thread_context(&bob, "{}", Some(&expected_link), None, 50)
            .await;
        assert!(bob_err.is_err());
    }
}
