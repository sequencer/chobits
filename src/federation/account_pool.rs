//! Multi-account worker slot pool, ephemeral Web CLI-login relay, first-class Teams,
//! 4-tier local access policy, auto-balancing, and ML-DSA-44 signed federated delegation.

use crate::federation::FederationEngine;
use crate::federation::crypto::{
    canonical_hash, extract_raw_json_member, verify_signed_peer_slot_sync_verbatim,
};
use crate::federation::db::{dt_to_ms, parse_json, to_json};
use crate::federation::directory::UpsertDirectoryResource;
use crate::federation::peering::is_share_policy_currently_active;
use crate::federation::studio_replay::EventAudience;
use crate::federation::types::{
    Actor, Address, ResourceKind, PROTOCOL_VERSION, FedError, FedResult, HarnessModelSpec,
    PeerSlotSyncPayload, SignedPeerSlotSync, is_valid_lowercase_uuid, same_account_id,
};
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use uuid::Uuid;

pub const MAX_LOGIN_SESSIONS_PER_USER: usize = 1;
pub const MAX_LOGIN_SESSIONS_PER_HARNESS: usize = 4;
pub const LOGIN_SESSION_TTL_SECS: i64 = 5 * 60;
pub const MAX_WORKER_ACCOUNT_POLL_WAIT_MS: u64 = 25_000;

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

fn dt_to_iso(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Build the canonical resource address `slot-<slot_id>@<origin_site>` for `resource_shares` and `execution_holds`.
pub fn slot_resource_address(slot_id: &str, origin_site: &str) -> FedResult<Address> {
    Address::new(format!("slot-{slot_id}"), origin_site)
        .map_err(|e| FedError::BadRequest(format!("Invalid slot resource address: {e}")))
}

/// Parse `slot-<slot_id>@<origin_site>` into `(slot_id, origin_site)` if `addr` is a valid slot resource.
pub fn parse_slot_resource_address(addr: &Address) -> Option<(&str, &str)> {
    if !addr.is_worker_resource() {
        return None;
    }
    let slot_id = addr.short_name().strip_prefix("slot-")?;
    if !is_valid_lowercase_uuid(slot_id) {
        return None;
    }
    Some((slot_id, addr.site.as_str()))
}

pub fn is_valid_slot_health(s: &str) -> bool {
    matches!(
        s,
        "loading" | "ready" | "unavailable" | "exhausted" | "auth_expired" | "logged_out"
    )
}

pub fn is_valid_slot_local_policy(s: &str) -> bool {
    matches!(
        s,
        "owner_only" | "allow_borrow" | "allow_team" | "allow_global"
    )
}

pub fn is_valid_slot_external_policy(s: &str) -> bool {
    matches!(s, "local_only" | "share_control")
}

// ============================================================================
// Wire DTOs — Worker (`snake_case`, `/fed/v1/worker/accounts/*`)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAccountPollRequest {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub harness: String,
    #[serde(default)]
    pub wait_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerAccountPollResponse {
    pub commands: Vec<WorkerAccountCommand>,
}

fn default_login_auth_method() -> String {
    "oauth".to_owned()
}

fn is_local_oauth_callback_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_ascii_control())
    {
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

fn validate_oauth_submission_input(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Authorization code or callback URL must not be empty".into(),
        ));
    }
    if trimmed.len() > 2048 {
        return Err(FedError::BadRequest(
            "Authorization code or callback URL exceeds 2048 bytes".into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_ascii_control())
    {
        return Err(FedError::BadRequest(
            "Authorization code must be a single token without spaces or control characters".into(),
        ));
    }
    if trimmed.contains("://") {
        if is_local_oauth_callback_url(trimmed) {
            return Ok(trimmed.to_owned());
        }
        return Err(FedError::BadRequest(
            "Only localhost/127.0.0.1 OAuth callback URLs or authorization codes are accepted"
                .into(),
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
        return Err(FedError::BadRequest(
            "Authorization code contains invalid characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_api_key_input(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.len() < 4 || trimmed.len() > 4096 {
        return Err(FedError::BadRequest(
            "API key must be between 4 and 4096 characters".into(),
        ));
    }
    if trimmed
        .chars()
        .any(|c| c.is_whitespace() || c.is_ascii_control())
    {
        return Err(FedError::BadRequest(
            "API key must not contain whitespace or control characters".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn sanitize_worker_auth_url(raw: Option<String>) -> Option<String> {
    let s = raw?;
    let trimmed = s.trim();
    if trimmed.is_empty()
        || trimmed.len() > 2048
        || trimmed
            .chars()
            .any(|c| c.is_whitespace() || c.is_ascii_control())
    {
        return None;
    }
    let allowed = trimmed.starts_with("https://")
        || trimmed.starts_with("http://localhost:")
        || trimmed.starts_with("http://127.0.0.1:");
    allowed.then(|| trimmed.to_owned())
}

fn sanitize_worker_device_code(raw: Option<String>) -> Option<String> {
    let s = raw?;
    let trimmed = s.trim();
    if !(4..=24).contains(&trimmed.len()) {
        return None;
    }
    let valid = trimmed
        .bytes()
        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-');
    valid.then(|| trimmed.to_owned())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorkerAccountCommand {
    StartLogin {
        login_id: String,
        target_slot_id: String,
        is_relogin: bool,
        #[serde(default = "default_login_auth_method")]
        auth_method: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider: Option<String>,
    },
    SubmitLoginCode {
        login_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
        #[serde(default)]
        confirm: bool,
    },
    CancelLogin {
        login_id: String,
    },
    LogoutSlot {
        slot_id: String,
    },
    ProbeSlot {
        slot_id: String,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkerLoginSnapshotRequest {
    #[serde(default)]
    pub phase: String,
    #[serde(default)]
    pub auth_url: Option<String>,
    #[serde(default)]
    pub device_code: Option<String>,
    #[serde(default)]
    pub awaiting_code: bool,
    #[serde(default)]
    pub exited: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLoginSnapshotResponse {
    pub cancel_requested: bool,
}

fn default_measured_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SlotBalanceReport {
    pub slot_id: String,
    pub remaining_pct: f64,
    #[serde(default)]
    pub reset_at: Option<String>,
    pub health: String,
    #[serde(default)]
    pub quota_hint: Option<String>,
    #[serde(default = "default_measured_true")]
    pub measured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerModelsReportRequest {
    #[serde(default)]
    pub worker_id: String,
    pub harness: String,
    #[serde(default)]
    pub default_model: Option<String>,
    #[serde(default)]
    pub models: Vec<HarnessModelSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLoginCompleteRequest {
    pub outcome: String,
    pub target_slot_id: String,
    #[serde(default)]
    pub account_fingerprint: Option<String>,
    #[serde(default)]
    pub suggested_label: Option<String>,
    #[serde(default)]
    pub balance: Option<SlotBalanceReport>,
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLoginCompleteResponse {
    pub ok: bool,
    pub committed_slot_id: Option<String>,
    #[serde(default)]
    pub discard_slot_dir: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerLogoutAckRequest {
    pub harness: String,
    #[serde(default)]
    pub wiped: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkerBalanceBatchRequest {
    pub harness: String,
    #[serde(default)]
    pub reports: Vec<SlotBalanceReport>,
}

// ============================================================================
// Wire DTOs — Studio (`camelCase`, `/fed/v1/studio/*`)
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotPeerDelegationDto {
    pub peer_site_id: String,
    pub custodian_address: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerAccountSlotDto {
    pub id: String,
    pub resource_address: String,
    pub origin_site: String,
    pub worker_address: String,
    pub harness: String,
    pub owner_address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custodian_address: Option<String>,
    pub label: String,
    pub health: String,
    pub remaining_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_hint: Option<String>,
    pub local_policy: String,
    pub team_ids: Vec<String>,
    pub external_policy: String,
    pub delegations: Vec<SlotPeerDelegationDto>,
    pub active_turn_count: usize,
    pub bound_agent_count: usize,
    pub viewer_access: String,
    pub can_manage_policy: bool,
    pub can_logout: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioTeamMemberDto {
    pub address: String,
    pub role: String,
    pub added_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StudioTeamDto {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub description: String,
    pub creator_address: String,
    pub members: Vec<StudioTeamMemberDto>,
    pub can_manage: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerLoginChallengeDto {
    pub phase: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_code: Option<String>,
    pub awaiting_code: bool,
    pub code_submitted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited: Option<i32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerLoginSessionDto {
    pub id: String,
    pub worker_address: String,
    pub harness: String,
    pub auth_method: String,
    pub creator_address: String,
    pub target_slot_id: String,
    pub is_relogin: bool,
    pub label: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub challenge: Option<WorkerLoginChallengeDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub committed_slot: Option<WorkerAccountSlotDto>,
    pub created_at: String,
    pub expires_at: String,
}

// Studio Request DTOs
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWorkerAccountReq {
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub local_policy: Option<String>,
    #[serde(default)]
    pub team_ids: Option<Vec<String>>,
    #[serde(default)]
    pub external_policy: Option<String>,
    #[serde(default)]
    pub delegations: Option<Vec<SlotPeerDelegationDto>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BorrowWorkerAccountReq {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartLoginSessionReq {
    pub worker_address: String,
    #[serde(default)]
    pub auth_method: Option<String>,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub relogin_slot_id: Option<String>,
    #[serde(default)]
    pub local_policy: Option<String>,
    #[serde(default)]
    pub team_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SubmitLoginSessionReq {
    #[serde(default)]
    pub code: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateTeamReq {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub member_addresses: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTeamReq {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpsertTeamMemberReq {
    pub address: String,
    #[serde(default)]
    pub role: Option<String>,
}

// ============================================================================
// Internal Row & Policy Evaluation Types
// ============================================================================

#[derive(Debug, Clone)]
pub(crate) struct WorkerAccountRow {
    pub id: String,
    pub origin_site: String,
    pub worker_address: String,
    pub harness: String,
    pub owner_address: String,
    pub custodian_address: Option<String>,
    pub label: String,
    #[allow(dead_code)]
    pub account_fingerprint: String,
    pub health: String,
    pub remaining_pct: f64,
    pub reset_at: Option<String>,
    pub quota_hint: Option<String>,
    pub local_policy: String,
    pub team_ids: Vec<String>,
    pub external_policy: String,
    pub created_at: String,
    pub updated_at: String,
}

impl WorkerAccountRow {
    pub(crate) fn from_row(r: &sqlx::sqlite::SqliteRow) -> Self {
        let team_ids_raw: String = r.get(13);
        let team_ids: Vec<String> = serde_json::from_str(&team_ids_raw).unwrap_or_default();
        Self {
            id: r.get(0),
            origin_site: r.get(1),
            worker_address: r.get(2),
            harness: r.get(3),
            owner_address: r.get(4),
            custodian_address: r.get(5),
            label: r.get(6),
            account_fingerprint: r.get(7),
            health: r.get(8),
            remaining_pct: r.get(9),
            reset_at: r.get(10),
            quota_hint: r.get(11),
            local_policy: r.get(12),
            team_ids,
            external_policy: r.get(14),
            created_at: r.get(15),
            updated_at: r.get(16),
        }
    }

    /// Return effective `(health, remaining_pct)` accounting for expired `reset_at` windows.
    pub fn effective_health_and_pct(&self, now: DateTime<Utc>) -> (&str, f64) {
        if self.health == "exhausted"
            && let Some(ref reset_raw) = self.reset_at
            && let Ok(reset_dt) = DateTime::parse_from_rfc3339(reset_raw)
            && reset_dt.with_timezone(&Utc) <= now
        {
            return ("ready", 100.0);
        }
        (self.health.as_str(), self.remaining_pct.clamp(0.0, 100.0))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SlotAccessDecision {
    Allow,
    Hold { approver: Address, reason: String },
    Reject(String),
}

#[derive(Debug, Clone)]
pub(crate) struct SelectedSlot {
    pub slot_id: String,
    pub custodian_address: Option<Address>,
}

#[derive(Debug, Clone)]
pub(crate) enum OutboundSlotDecision {
    NoSlotContext,
    Allow { sponsor: Option<Address> },
    Hold { approver: Address, reason: String },
    Reject(String),
}

// ============================================================================
// In-Memory Ephemeral Login Sessions & Worker Command Queue
// ============================================================================

#[derive(Debug, Clone)]
struct LoginSessionState {
    id: String,
    worker_address: String,
    harness: String,
    auth_method: String,
    creator_address: Address,
    target_slot_id: String,
    is_relogin: bool,
    explicit_label: Option<String>,
    label: String,
    initial_local_policy: Option<String>,
    initial_team_ids: Option<Vec<String>>,
    status: String,
    challenge: Option<WorkerLoginChallengeDto>,
    code_submitted: bool,
    confirm_submitted: bool,
    error: Option<String>,
    committed_slot: Option<WorkerAccountSlotDto>,
    cancel_requested: bool,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

impl LoginSessionState {
    fn is_active(&self) -> bool {
        matches!(self.status.as_str(), "pending" | "running")
    }

    fn to_dto(&self) -> WorkerLoginSessionDto {
        WorkerLoginSessionDto {
            id: self.id.clone(),
            worker_address: self.worker_address.clone(),
            harness: self.harness.clone(),
            auth_method: self.auth_method.clone(),
            creator_address: self.creator_address.as_canonical(),
            target_slot_id: self.target_slot_id.clone(),
            is_relogin: self.is_relogin,
            label: self.label.clone(),
            status: self.status.clone(),
            challenge: self.challenge.clone(),
            error: self.error.clone(),
            committed_slot: self.committed_slot.clone(),
            created_at: dt_to_iso(self.created_at),
            expires_at: dt_to_iso(self.expires_at),
        }
    }
}

#[derive(Default)]
struct AccountPoolInner {
    sessions: HashMap<String, LoginSessionState>,
    commands_by_harness: HashMap<String, VecDeque<WorkerAccountCommand>>,
    notifiers_by_harness: HashMap<String, Arc<Notify>>,
    models_by_harness: HashMap<String, (Option<String>, Vec<HarnessModelSpec>)>,
}

#[derive(Default)]
pub struct AccountPoolRuntime {
    inner: Mutex<AccountPoolInner>,
}

impl AccountPoolRuntime {
    pub fn new() -> Self {
        Self::default()
    }

    fn harness_key(harness: &str) -> String {
        harness.trim().to_ascii_lowercase()
    }

    fn notify_for_harness(&self, harness: &str) -> Arc<Notify> {
        let key = Self::harness_key(harness);
        let mut inner = self.inner.lock().unwrap();
        inner
            .notifiers_by_harness
            .entry(key)
            .or_insert_with(|| Arc::new(Notify::new()))
            .clone()
    }

    pub(crate) fn set_harness_models(
        &self,
        harness: &str,
        default_model: Option<String>,
        models: Vec<HarnessModelSpec>,
    ) {
        let key = Self::harness_key(harness);
        if key.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap();
        inner.models_by_harness.insert(key, (default_model, models));
    }

    pub(crate) fn harness_models(
        &self,
        harness: &str,
    ) -> Option<(Option<String>, Vec<HarnessModelSpec>)> {
        let key = Self::harness_key(harness);
        let inner = self.inner.lock().unwrap();
        inner.models_by_harness.get(&key).cloned()
    }

    pub(crate) fn has_models_loaded(&self, harness: &str) -> bool {
        let key = Self::harness_key(harness);
        let inner = self.inner.lock().unwrap();
        inner.models_by_harness.contains_key(&key)
    }

    fn enqueue_command(&self, harness: &str, cmd: WorkerAccountCommand) {
        let key = Self::harness_key(harness);
        let notifier = {
            let mut inner = self.inner.lock().unwrap();
            inner
                .commands_by_harness
                .entry(key.clone())
                .or_default()
                .push_back(cmd);
            inner.notifiers_by_harness.get(&key).cloned()
        };
        if let Some(n) = notifier {
            n.notify_waiters();
        }
    }

    fn drain_commands(&self, harness: &str) -> Vec<WorkerAccountCommand> {
        let key = Self::harness_key(harness);
        let mut inner = self.inner.lock().unwrap();
        inner
            .commands_by_harness
            .get_mut(&key)
            .map(|q| q.drain(..).collect())
            .unwrap_or_default()
    }

    fn expire_stale_sessions_locked(inner: &mut AccountPoolInner, now: DateTime<Utc>) -> Vec<WorkerLoginSessionDto> {
        let mut expired_dtos = Vec::new();
        let mut cancel_cmds: Vec<(String, String)> = Vec::new();
        for sess in inner.sessions.values_mut() {
            if sess.is_active() && now >= sess.expires_at {
                sess.status = "failed".to_owned();
                sess.error = Some("Login session timed out after 5 minutes".to_owned());
                sess.cancel_requested = true;
                cancel_cmds.push((Self::harness_key(&sess.harness), sess.id.clone()));
                expired_dtos.push(sess.to_dto());
            }
        }
        for (h_key, login_id) in cancel_cmds {
            inner
                .commands_by_harness
                .entry(h_key.clone())
                .or_default()
                .push_back(WorkerAccountCommand::CancelLogin { login_id });
            if let Some(n) = inner.notifiers_by_harness.get(&h_key) {
                n.notify_waiters();
            }
        }
        expired_dtos
    }
}

// ============================================================================
// FederationEngine Methods — Teams, Slots, Login Relay, Policy & Peer Sync
// ============================================================================

impl FederationEngine {
    // ------------------------------------------------------------------------
    // Slot DB Helpers
    // ------------------------------------------------------------------------

    pub(crate) async fn load_worker_account_row_tx(
        &self,
        conn: &mut SqliteConnection,
        slot_id: &str,
    ) -> FedResult<Option<WorkerAccountRow>> {
        let row = sqlx::query(
            "SELECT id, origin_site, worker_address, harness, owner_address, custodian_address,
                    label, account_fingerprint, health, remaining_pct, reset_at, quota_hint,
                    local_policy, team_ids_json, external_policy, created_at, updated_at
             FROM worker_accounts
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(row.as_ref().map(WorkerAccountRow::from_row))
    }

    pub(crate) async fn is_slot_resource_active_tx(
        &self,
        conn: &mut SqliteConnection,
        slot_id: &str,
        origin_site: &str,
    ) -> FedResult<bool> {
        let health: Option<String> = sqlx::query_scalar(
            "SELECT health FROM worker_accounts
             WHERE site_id = $1 AND id = $2 AND origin_site = $3",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .bind(origin_site)
        .fetch_optional(&mut *conn)
        .await?;
        Ok(health.is_some_and(|h| h != "logged_out"))
    }

    /// Resolve the local managing authority for `slot-<slot_id>@<origin_site>`:
    /// `owner_address` on the home site, or `custodian_address` on a delegated peer site.
    pub(crate) async fn resolve_slot_local_authority_tx(
        &self,
        conn: &mut SqliteConnection,
        slot_id: &str,
        origin_site: &str,
    ) -> FedResult<Option<Address>> {
        let Some(slot) = self.load_worker_account_row_tx(conn, slot_id).await? else {
            return Ok(None);
        };
        if slot.origin_site != origin_site {
            return Ok(None);
        }
        if slot.origin_site == self.site_id() {
            Ok(Address::from_str(&slot.owner_address).ok())
        } else {
            Ok(slot
                .custodian_address
                .as_deref()
                .and_then(|s| Address::from_str(s).ok()))
        }
    }

    /// Check whether `grantee` holds an active standing share on `slot-<slot_id>@<origin_site>`.
    pub(crate) async fn has_active_slot_share_tx(
        &self,
        conn: &mut SqliteConnection,
        slot_resource: &Address,
        grantee: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        if grantee.site != self.site_id() {
            return Ok(false);
        }
        let rows = sqlx::query(
            "SELECT resource_address, grantor_address, grantee_address, policy, expires_at
             FROM resource_shares
             WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        for row in rows {
            let Ok(row_res) = Address::from_str(row.get::<&str, _>(0)) else {
                continue;
            };
            let Ok(row_grantor) = Address::from_str(row.get::<&str, _>(1)) else {
                continue;
            };
            let Ok(row_grantee) = Address::from_str(row.get::<&str, _>(2)) else {
                continue;
            };
            if !same_account_id(&row_res, slot_resource) || !same_account_id(&row_grantee, grantee)
            {
                continue;
            }
            let policy: String = row.get(3);
            let expires_at: Option<String> = row.get(4);
            if !is_share_policy_currently_active(&policy, expires_at.as_deref(), now) {
                continue;
            }
            if row_grantor.site == self.site_id()
                && self.is_account_active_tx(conn, &row_grantor).await?
                && self.is_account_active_tx(conn, &row_grantee).await?
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Check whether `caller` belongs to any team listed in `team_ids` on `self.site_id()`
    /// (matching member addresses via `same_account_id` so renames never break membership).
    pub(crate) async fn is_user_in_any_team_tx(
        &self,
        conn: &mut SqliteConnection,
        caller: &Address,
        team_ids: &[String],
    ) -> FedResult<bool> {
        if team_ids.is_empty() || caller.site != self.site_id() {
            return Ok(false);
        }
        for tid in team_ids {
            let member_addrs: Vec<String> = sqlx::query_scalar(
                "SELECT m.address
                 FROM team_members m
                 JOIN teams t ON t.id = m.team_id
                 WHERE t.site_id = $1 AND t.id = $2",
            )
            .bind(self.site_id())
            .bind(tid)
            .fetch_all(&mut *conn)
            .await?;
            for raw in member_addrs {
                if let Ok(parsed) = Address::from_str(&raw)
                    && same_account_id(&parsed, caller)
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    // ------------------------------------------------------------------------
    // 4-Tier Local & Federated Slot Policy Evaluator
    // ------------------------------------------------------------------------

    pub(crate) async fn evaluate_slot_access_tx(
        &self,
        conn: &mut SqliteConnection,
        slot: &WorkerAccountRow,
        effective_caller: &Address,
        sponsored_by: Option<&Address>,
        now: DateTime<Utc>,
    ) -> FedResult<SlotAccessDecision> {
        if slot.health == "logged_out" {
            return Ok(SlotAccessDecision::Reject(
                "Account slot has been logged out".into(),
            ));
        }

        // Case 1: Local caller (on origin_site OR on delegated peer_site)
        if effective_caller.site == self.site_id() {
            let authority_str = if slot.origin_site == self.site_id() {
                Some(slot.owner_address.as_str())
            } else {
                slot.custodian_address.as_deref()
            };
            let Some(authority) = authority_str.and_then(|s| Address::from_str(s).ok()) else {
                return Ok(SlotAccessDecision::Reject(
                    "Delegated account slot lacks a valid local custodian".into(),
                ));
            };
            if same_account_id(effective_caller, &authority) {
                return Ok(SlotAccessDecision::Allow);
            }

            let slot_res = slot_resource_address(&slot.id, &slot.origin_site)?;
            match slot.local_policy.as_str() {
                "owner_only" => Ok(SlotAccessDecision::Reject(format!(
                    "Account slot '{}' is restricted to its owner",
                    slot.label
                ))),
                "allow_global" => Ok(SlotAccessDecision::Allow),
                "allow_team" => {
                    if self
                        .is_user_in_any_team_tx(conn, effective_caller, &slot.team_ids)
                        .await?
                        || self
                            .has_active_slot_share_tx(conn, &slot_res, effective_caller, now)
                            .await?
                    {
                        Ok(SlotAccessDecision::Allow)
                    } else {
                        Ok(SlotAccessDecision::Hold {
                            approver: authority,
                            reason: format!(
                                "Account slot '{}' requires team membership or borrow approval",
                                slot.label
                            ),
                        })
                    }
                }
                _ => {
                    // "allow_borrow" (default)
                    if self
                        .has_active_slot_share_tx(conn, &slot_res, effective_caller, now)
                        .await?
                    {
                        Ok(SlotAccessDecision::Allow)
                    } else {
                        Ok(SlotAccessDecision::Hold {
                            approver: authority,
                            reason: format!(
                                "Account slot '{}' requires borrow approval from its owner",
                                slot.label
                            ),
                        })
                    }
                }
            }
        } else {
            // Case 2: Cross-site caller evaluated on origin_site
            if slot.origin_site != self.site_id() || slot.external_policy != "share_control" {
                return Ok(SlotAccessDecision::Reject(format!(
                    "Account slot '{}' does not allow cross-site access",
                    slot.label
                )));
            }
            let delegation: Option<String> = sqlx::query_scalar(
                "SELECT custodian_address
                 FROM worker_account_delegations
                 WHERE site_id = $1 AND slot_id = $2 AND peer_site_id = $3",
            )
            .bind(self.site_id())
            .bind(&slot.id)
            .bind(&effective_caller.site)
            .fetch_optional(&mut *conn)
            .await?;
            let Some(custodian_addr) = delegation.and_then(|s| Address::from_str(&s).ok()) else {
                return Ok(SlotAccessDecision::Reject(format!(
                    "Account slot '{}' is not delegated to site '{}'",
                    slot.label, effective_caller.site
                )));
            };
            let is_custodian_or_sponsored = same_account_id(effective_caller, &custodian_addr)
                || sponsored_by.is_some_and(|sp| same_account_id(sp, &custodian_addr));
            if is_custodian_or_sponsored {
                Ok(SlotAccessDecision::Allow)
            } else {
                Ok(SlotAccessDecision::Reject(
                    "Cross-site slot access requires custodian sponsorship".into(),
                ))
            }
        }
    }

    /// Select or validate an account slot for `SpawnAgent` (supports Auto-Balance and explicit `accountSlotId`).
    /// Returns `Ok(None)` when the worker has 0 configured slots and `explicit_slot_id` is empty (legacy mode).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn select_or_validate_slot_for_spawn_tx(
        &self,
        conn: &mut SqliteConnection,
        caller: &Address,
        sponsored_by: Option<&Address>,
        worker_addr: &Address,
        harness: &str,
        explicit_slot_id: Option<&str>,
        is_mirrored_remote: bool,
        now: DateTime<Utc>,
    ) -> FedResult<Option<SelectedSlot>> {
        let explicit = explicit_slot_id
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let expected_origin = if is_mirrored_remote {
            worker_addr.site.as_str()
        } else {
            self.site_id()
        };
        let worker_canon = worker_addr.as_canonical();

        let rows = sqlx::query(
            "SELECT id, origin_site, worker_address, harness, owner_address, custodian_address,
                    label, account_fingerprint, health, remaining_pct, reset_at, quota_hint,
                    local_policy, team_ids_json, external_policy, created_at, updated_at
             FROM worker_accounts
             WHERE site_id = $1
               AND origin_site = $2
               AND (worker_address = $3 OR LOWER(harness) = LOWER($4))
             ORDER BY created_at ASC, id ASC",
        )
        .bind(self.site_id())
        .bind(expected_origin)
        .bind(&worker_canon)
        .bind(harness)
        .fetch_all(&mut *conn)
        .await?;

        let candidates: Vec<WorkerAccountRow> = rows.iter().map(WorkerAccountRow::from_row).collect();

        if candidates.is_empty() && explicit.is_none() {
            return Ok(None);
        }

        if let Some(slot_id) = explicit {
            let slot = self
                .load_worker_account_row_tx(conn, slot_id)
                .await?
                .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;
            let matches_worker = slot.origin_site == expected_origin
                && (slot.worker_address.eq_ignore_ascii_case(&worker_canon)
                    || slot.harness.eq_ignore_ascii_case(harness));
            if !matches_worker {
                return Err(FedError::BadRequest(format!(
                    "Account slot '{slot_id}' does not belong to worker '{worker_canon}'"
                )));
            }
            match self
                .evaluate_slot_access_tx(conn, &slot, caller, sponsored_by, now)
                .await?
            {
                SlotAccessDecision::Reject(reason) => return Err(FedError::Forbidden(reason)),
                SlotAccessDecision::Hold { reason, .. } => {
                    return Err(FedError::forbidden_with_details(
                        reason,
                        json!({
                            "code": "slot_borrow_approval_required",
                            "slotId": slot.id,
                        }),
                    ));
                }
                SlotAccessDecision::Allow => {}
            }
            let (eff_health, eff_pct) = slot.effective_health_and_pct(now);
            if eff_health == "loading" {
                return Err(FedError::conflict(
                    "Selected account slot is still loading models and quota",
                ));
            }
            if eff_health == "unavailable" {
                let detail = slot
                    .quota_hint
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let msg = match detail {
                    Some(d) => format!("Selected account slot is unavailable: {d}"),
                    None => "Selected account slot is unavailable".to_owned(),
                };
                return Err(FedError::conflict(msg));
            }
            if eff_health != "ready" || eff_pct <= 0.0 {
                return Err(FedError::conflict(
                    "Selected account slot is exhausted or unavailable",
                ));
            }
            let custodian = slot
                .custodian_address
                .as_deref()
                .and_then(|s| Address::from_str(s).ok());
            return Ok(Some(SelectedSlot {
                slot_id: slot.id,
                custodian_address: custodian,
            }));
        }

        // Auto-balance across immediately allowed, healthy slots.
        let active_turns_map = self.count_active_turns_by_slot_tx(conn).await?;
        let bound_agents_map = self.count_bound_agents_by_slot_tx(conn).await?;

        let mut any_borrowable = false;
        let mut any_loading_allowed = false;
        let mut any_exhausted_allowed = false;
        let mut best: Option<(f64, usize, String, String, Option<Address>)> = None;

        for slot in candidates {
            match self
                .evaluate_slot_access_tx(conn, &slot, caller, sponsored_by, now)
                .await?
            {
                SlotAccessDecision::Reject(_) => continue,
                SlotAccessDecision::Hold { .. } => {
                    any_borrowable = true;
                    continue;
                }
                SlotAccessDecision::Allow => {}
            }
            let (eff_health, eff_pct) = slot.effective_health_and_pct(now);
            if eff_health == "loading" {
                any_loading_allowed = true;
                continue;
            }
            if eff_health != "ready" || eff_pct <= 0.0 {
                any_exhausted_allowed = true;
                continue;
            }
            let active_turns = *active_turns_map.get(&slot.id).unwrap_or(&0);
            let bound_agents = *bound_agents_map.get(&slot.id).unwrap_or(&0);
            let score = eff_pct / (1.0 + active_turns as f64);
            let custodian = slot
                .custodian_address
                .as_deref()
                .and_then(|s| Address::from_str(s).ok());

            let is_better = match &best {
                None => true,
                Some((best_score, best_bound, best_created, best_id, _)) => {
                    match score.total_cmp(best_score) {
                        std::cmp::Ordering::Greater => true,
                        std::cmp::Ordering::Less => false,
                        std::cmp::Ordering::Equal => (bound_agents, &slot.created_at, &slot.id)
                            < (*best_bound, best_created, best_id),
                    }
                }
            };
            if is_better {
                best = Some((score, bound_agents, slot.created_at, slot.id, custodian));
            }
        }

        if let Some((_, _, _, slot_id, custodian_address)) = best {
            return Ok(Some(SelectedSlot {
                slot_id,
                custodian_address,
            }));
        }
        if any_exhausted_allowed {
            return Err(FedError::conflict(
                "All accessible account slots are exhausted or unavailable",
            ));
        }
        if any_loading_allowed {
            return Err(FedError::conflict(
                "Account slots are still loading models and quota; please wait",
            ));
        }
        if any_borrowable {
            return Err(FedError::forbidden_with_details(
                "No immediately accessible account slot; request borrow approval first",
                json!({ "code": "slot_borrow_approval_required" }),
            ));
        }
        Err(FedError::Forbidden(
            "No authorized account slot available for this worker".into(),
        ))
    }

    /// Evaluate outbound delegated slot policy on `peer_site` (e.g. `siteB`) when sending a `JobRequest`
    /// to a remote agent bound to a delegated slot on `origin_site` (e.g. `siteA`).
    pub(crate) async fn evaluate_outbound_remote_slot_tx(
        &self,
        conn: &mut SqliteConnection,
        caller: &Address,
        remote_target: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<OutboundSlotDecision> {
        if remote_target.site == self.site_id() || caller.site != self.site_id() {
            return Ok(OutboundSlotDecision::NoSlotContext);
        }

        // Look up cached `accountSlotId` for `remote_target` in `directory_resources`.
        let slot_id_opt: Option<String> = sqlx::query_scalar::<_, String>(
            "SELECT capabilities FROM directory_resources
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(remote_target.as_canonical())
        .fetch_optional(&mut *conn)
        .await?
        .and_then(|caps_str| serde_json::from_str::<Value>(&caps_str).ok())
        .and_then(|caps| {
            caps.get("accountSlotId")
                .or_else(|| caps.get("account_slot_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        });

        let Some(slot_id) = slot_id_opt else {
            return Ok(OutboundSlotDecision::NoSlotContext);
        };

        let Some(slot) = self.load_worker_account_row_tx(conn, &slot_id).await? else {
            return Ok(OutboundSlotDecision::NoSlotContext);
        };
        if slot.origin_site != remote_target.site {
            return Ok(OutboundSlotDecision::NoSlotContext);
        }

        match self
            .evaluate_slot_access_tx(conn, &slot, caller, None, now)
            .await?
        {
            SlotAccessDecision::Reject(reason) => Ok(OutboundSlotDecision::Reject(reason)),
            SlotAccessDecision::Hold { approver, reason } => {
                Ok(OutboundSlotDecision::Hold { approver, reason })
            }
            SlotAccessDecision::Allow => {
                let sponsor = slot
                    .custodian_address
                    .as_deref()
                    .and_then(|s| Address::from_str(s).ok())
                    .filter(|cust| !same_account_id(cust, caller));
                Ok(OutboundSlotDecision::Allow { sponsor })
            }
        }
    }

    async fn count_active_turns_by_slot_tx(
        &self,
        conn: &mut SqliteConnection,
    ) -> FedResult<HashMap<String, usize>> {
        let rows = sqlx::query(
            "SELECT sa.account_slot_id, COUNT(*)
             FROM turns t
             JOIN agents sa
               ON sa.site_id = t.site_id AND sa.address = t.conversation_address
             WHERE t.site_id = $1
               AND sa.account_slot_id <> ''
               AND t.status IN ('queued', 'claimed', 'running', 'reconciling')
             GROUP BY sa.account_slot_id",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        let mut map = HashMap::new();
        for r in rows {
            map.insert(r.get::<String, _>(0), r.get::<i64, _>(1).max(0) as usize);
        }
        Ok(map)
    }

    async fn count_bound_agents_by_slot_tx(
        &self,
        conn: &mut SqliteConnection,
    ) -> FedResult<HashMap<String, usize>> {
        let rows = sqlx::query(
            "SELECT account_slot_id, COUNT(*)
             FROM agents
             WHERE site_id = $1 AND archived = 0 AND account_slot_id <> ''
             GROUP BY account_slot_id",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        let mut map = HashMap::new();
        for r in rows {
            map.insert(r.get::<String, _>(0), r.get::<i64, _>(1).max(0) as usize);
        }
        Ok(map)
    }

    async fn load_slot_delegations_tx(
        &self,
        conn: &mut SqliteConnection,
        slot_id: &str,
    ) -> FedResult<Vec<SlotPeerDelegationDto>> {
        let rows = sqlx::query(
            "SELECT peer_site_id, custodian_address
             FROM worker_account_delegations
             WHERE site_id = $1 AND slot_id = $2
             ORDER BY peer_site_id ASC",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .fetch_all(&mut *conn)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SlotPeerDelegationDto {
                peer_site_id: r.get(0),
                custodian_address: r.get(1),
            })
            .collect())
    }

    async fn hydrate_slot_dto_tx(
        &self,
        conn: &mut SqliteConnection,
        slot: &WorkerAccountRow,
        viewer: &Actor,
        is_admin: bool,
        active_turns_map: &HashMap<String, usize>,
        bound_agents_map: &HashMap<String, usize>,
        now: DateTime<Utc>,
    ) -> FedResult<WorkerAccountSlotDto> {
        let (eff_health, eff_pct) = slot.effective_health_and_pct(now);
        let reset_at = if eff_health == "ready" && slot.health == "exhausted" {
            None
        } else {
            slot.reset_at.clone()
        };
        let is_home = slot.origin_site == self.site_id();
        let owner_matches = Address::from_str(&slot.owner_address)
            .is_ok_and(|o| same_account_id(&o, &viewer.address));
        let custodian_matches = slot
            .custodian_address
            .as_deref()
            .and_then(|s| Address::from_str(s).ok())
            .is_some_and(|c| same_account_id(&c, &viewer.address));

        let can_manage_policy = is_admin || if is_home { owner_matches } else { custodian_matches };
        let can_logout = is_home && (is_admin || owner_matches);

        let viewer_access = match self
            .evaluate_slot_access_tx(conn, slot, &viewer.address, None, now)
            .await?
        {
            SlotAccessDecision::Allow => "allow",
            SlotAccessDecision::Hold { .. } => "borrowable",
            SlotAccessDecision::Reject(_) => "denied",
        };

        let delegations = if is_home {
            self.load_slot_delegations_tx(conn, &slot.id).await?
        } else {
            Vec::new()
        };

        let resource_address = format!("slot-{}@{}", slot.id, slot.origin_site);
        Ok(WorkerAccountSlotDto {
            id: slot.id.clone(),
            resource_address,
            origin_site: slot.origin_site.clone(),
            worker_address: slot.worker_address.clone(),
            harness: slot.harness.clone(),
            owner_address: slot.owner_address.clone(),
            custodian_address: slot.custodian_address.clone(),
            label: slot.label.clone(),
            health: eff_health.to_owned(),
            remaining_pct: eff_pct,
            reset_at,
            quota_hint: slot.quota_hint.clone(),
            local_policy: slot.local_policy.clone(),
            team_ids: slot.team_ids.clone(),
            external_policy: slot.external_policy.clone(),
            delegations,
            active_turn_count: *active_turns_map.get(&slot.id).unwrap_or(&0),
            bound_agent_count: *bound_agents_map.get(&slot.id).unwrap_or(&0),
            viewer_access: viewer_access.to_owned(),
            can_manage_policy,
            can_logout,
            created_at: slot.created_at.clone(),
            updated_at: slot.updated_at.clone(),
        })
    }

    // ------------------------------------------------------------------------
    // Studio Teams CRUD
    // ------------------------------------------------------------------------

    async fn resolve_local_human_address_tx(
        &self,
        conn: &mut SqliteConnection,
        raw_addr: &str,
    ) -> FedResult<Address> {
        let parsed = Address::from_str(raw_addr.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address '{raw_addr}': {e}")))?;
        if parsed.site != self.site_id() || !parsed.is_account() {
            return Err(FedError::BadRequest(format!(
                "Team member '{}' must be a local human account on site '{}'",
                raw_addr,
                self.site_id()
            )));
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM users WHERE site_id = $1 AND archived = 0",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        for r in rows {
            if let Ok(a) = Address::from_str(&r)
                && same_account_id(&a, &parsed)
            {
                return Ok(a);
            }
        }
        Err(FedError::NotFound(format!(
            "Local human user '{}' not found or archived",
            raw_addr
        )))
    }

    async fn load_team_dto_tx(
        &self,
        conn: &mut SqliteConnection,
        team_id: &str,
        viewer: &Actor,
        is_admin: bool,
    ) -> FedResult<Option<StudioTeamDto>> {
        let Some(row) = sqlx::query(
            "SELECT id, site_id, name, description, creator_address, created_at, updated_at
             FROM teams
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(team_id)
        .fetch_optional(&mut *conn)
        .await?
        else {
            return Ok(None);
        };

        let creator_address: String = row.get(4);
        let member_rows = sqlx::query(
            "SELECT address, role, added_at
             FROM team_members
             WHERE team_id = $1
             ORDER BY added_at ASC, address ASC",
        )
        .bind(team_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut members = Vec::with_capacity(member_rows.len());
        let mut is_team_admin = is_admin
            || Address::from_str(&creator_address)
                .is_ok_and(|c| same_account_id(&c, &viewer.address));
        for mr in member_rows {
            let addr_str: String = mr.get(0);
            let role: String = mr.get(1);
            let added_at: String = mr.get(2);
            if role == "admin"
                && Address::from_str(&addr_str)
                    .is_ok_and(|a| same_account_id(&a, &viewer.address))
            {
                is_team_admin = true;
            }
            members.push(StudioTeamMemberDto {
                address: addr_str,
                role,
                added_at,
            });
        }

        Ok(Some(StudioTeamDto {
            id: row.get(0),
            site_id: row.get(1),
            name: row.get(2),
            description: row.get(3),
            creator_address,
            members,
            can_manage: is_team_admin,
            created_at: row.get(5),
            updated_at: row.get(6),
        }))
    }

    pub async fn list_studio_teams(&self, viewer: &Actor) -> FedResult<Vec<StudioTeamDto>> {
        if !viewer.is_human || viewer.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may list teams".into(),
            ));
        }
        let mut conn = self.db.pool().acquire().await?;
        let is_admin = self.is_site_admin_tx(&mut conn, viewer).await?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM teams WHERE site_id = $1 ORDER BY name ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(dto) = self.load_team_dto_tx(&mut conn, &id, viewer, is_admin).await? {
                out.push(dto);
            }
        }
        Ok(out)
    }

    pub async fn create_studio_team(
        &self,
        actor: &Actor,
        req: CreateTeamReq,
    ) -> FedResult<StudioTeamDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may create teams".into(),
            ));
        }
        let name = req.name.trim();
        if name.is_empty() || name.len() > 80 {
            return Err(FedError::BadRequest(
                "Team name must be 1..=80 characters".into(),
            ));
        }
        let description = req.description.unwrap_or_default().trim().to_owned();
        let now = now_iso();
        let team_id = Uuid::new_v4().hyphenated().to_string();
        let creator_canon = actor.address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;

        let dup: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM teams WHERE site_id = $1 AND LOWER(name) = LOWER($2)",
        )
        .bind(self.site_id())
        .bind(name)
        .fetch_one(&mut *tx)
        .await?;
        if dup > 0 {
            return Err(FedError::conflict(format!(
                "Team '{name}' already exists on site '{}'",
                self.site_id()
            )));
        }

        sqlx::query(
            "INSERT INTO teams (id, site_id, name, description, creator_address, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $6)",
        )
        .bind(&team_id)
        .bind(self.site_id())
        .bind(name)
        .bind(&description)
        .bind(&creator_canon)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO team_members (team_id, address, role, added_at)
             VALUES ($1, $2, 'admin', $3)",
        )
        .bind(&team_id)
        .bind(&creator_canon)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let mut seen_members: Vec<Address> = vec![actor.address.clone()];
        for raw_member in &req.member_addresses {
            let trimmed = raw_member.trim();
            if trimmed.is_empty() {
                continue;
            }
            let resolved = self.resolve_local_human_address_tx(&mut tx, trimmed).await?;
            if seen_members.iter().any(|m| same_account_id(m, &resolved)) {
                continue;
            }
            seen_members.push(resolved.clone());
            sqlx::query(
                "INSERT INTO team_members (team_id, address, role, added_at)
                 VALUES ($1, $2, 'member', $3)",
            )
            .bind(&team_id)
            .bind(resolved.as_canonical())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }

        let team = self
            .load_team_dto_tx(&mut tx, &team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Created team missing")))?;
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "teams_updated",
            None,
            None,
            &json!({ "teamId": team.id }),
            EventAudience::Team(team.id.clone()),
        );
        Ok(team)
    }

    pub async fn update_studio_team(
        &self,
        actor: &Actor,
        team_id: &str,
        req: UpdateTeamReq,
    ) -> FedResult<StudioTeamDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may update teams".into(),
            ));
        }
        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let existing = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        if !existing.can_manage {
            return Err(FedError::Forbidden(
                "Only a team admin or site admin may update this team".into(),
            ));
        }

        let next_name = match req.name {
            Some(raw) => {
                let t = raw.trim();
                if t.is_empty() || t.len() > 80 {
                    return Err(FedError::BadRequest(
                        "Team name must be 1..=80 characters".into(),
                    ));
                }
                if !t.eq_ignore_ascii_case(&existing.name) {
                    let dup: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM teams
                         WHERE site_id = $1 AND LOWER(name) = LOWER($2) AND id <> $3",
                    )
                    .bind(self.site_id())
                    .bind(t)
                    .bind(team_id)
                    .fetch_one(&mut *tx)
                    .await?;
                    if dup > 0 {
                        return Err(FedError::conflict(format!("Team '{t}' already exists")));
                    }
                }
                t.to_owned()
            }
            None => existing.name.clone(),
        };
        let next_desc = req
            .description
            .map(|d| d.trim().to_owned())
            .unwrap_or(existing.description);
        let now = now_iso();

        sqlx::query(
            "UPDATE teams SET name = $3, description = $4, updated_at = $5
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(team_id)
        .bind(&next_name)
        .bind(&next_desc)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        let updated = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "teams_updated",
            None,
            None,
            &json!({ "teamId": updated.id }),
            EventAudience::Team(updated.id.clone()),
        );
        Ok(updated)
    }

    pub async fn delete_studio_team(&self, actor: &Actor, team_id: &str) -> FedResult<Value> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may delete teams".into(),
            ));
        }
        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let existing = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        if !existing.can_manage {
            return Err(FedError::Forbidden(
                "Only a team admin or site admin may delete this team".into(),
            ));
        }

        sqlx::query("DELETE FROM teams WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(team_id)
            .execute(&mut *tx)
            .await?;

        // Clean deleted team_id out of any local worker_accounts.team_ids_json.
        let slot_rows = sqlx::query(
            "SELECT id, team_ids_json FROM worker_accounts WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;
        let now = now_iso();
        for sr in slot_rows {
            let sid: String = sr.get(0);
            let mut tids: Vec<String> =
                serde_json::from_str(sr.get::<&str, _>(1)).unwrap_or_default();
            let before = tids.len();
            tids.retain(|t| t != team_id);
            if tids.len() != before {
                sqlx::query(
                    "UPDATE worker_accounts SET team_ids_json = $3, updated_at = $4
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&sid)
                .bind(to_json(&tids)?)
                .bind(&now)
                .execute(&mut *tx)
                .await?;
            }
        }
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "teams_updated",
            None,
            None,
            &json!({ "deletedTeamId": team_id }),
            EventAudience::SiteAdmins,
        );
        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({}),
            EventAudience::SiteAdmins,
        );
        Ok(json!({ "deleted": true }))
    }

    pub async fn upsert_studio_team_member(
        &self,
        actor: &Actor,
        team_id: &str,
        req: UpsertTeamMemberReq,
    ) -> FedResult<StudioTeamDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may manage team members".into(),
            ));
        }
        let role = req
            .role
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("member");
        if !matches!(role, "member" | "admin") {
            return Err(FedError::BadRequest(format!(
                "Invalid team member role '{role}' (expected 'member' or 'admin')"
            )));
        }

        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let existing = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        if !existing.can_manage {
            return Err(FedError::Forbidden(
                "Only a team admin or site admin may manage team members".into(),
            ));
        }

        let resolved = self
            .resolve_local_human_address_tx(&mut tx, &req.address)
            .await?;
        let now = now_iso();

        // Remove any prior row matching same_account_id (in case of rename) and upsert canonical address.
        let prev_addrs: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM team_members WHERE team_id = $1",
        )
        .bind(team_id)
        .fetch_all(&mut *tx)
        .await?;
        for prev in prev_addrs {
            if let Ok(p) = Address::from_str(&prev)
                && same_account_id(&p, &resolved)
                && prev != resolved.as_canonical()
            {
                sqlx::query(
                    "DELETE FROM team_members WHERE team_id = $1 AND address = $2",
                )
                .bind(team_id)
                .bind(&prev)
                .execute(&mut *tx)
                .await?;
            }
        }

        sqlx::query(
            "INSERT INTO team_members (team_id, address, role, added_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (team_id, address) DO UPDATE SET role = excluded.role",
        )
        .bind(team_id)
        .bind(resolved.as_canonical())
        .bind(role)
        .bind(&now)
        .execute(&mut *tx)
        .await?;

        sqlx::query("UPDATE teams SET updated_at = $3 WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(team_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

        let updated = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "teams_updated",
            None,
            None,
            &json!({ "teamId": updated.id }),
            EventAudience::Team(updated.id.clone()),
        );
        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({}),
            EventAudience::Team(updated.id.clone()),
        );
        Ok(updated)
    }

    pub async fn remove_studio_team_member(
        &self,
        actor: &Actor,
        team_id: &str,
        raw_member_addr: &str,
    ) -> FedResult<StudioTeamDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may manage team members".into(),
            ));
        }
        let target_addr = Address::from_str(raw_member_addr.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?;

        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let existing = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        if !existing.can_manage {
            return Err(FedError::Forbidden(
                "Only a team admin or site admin may manage team members".into(),
            ));
        }

        let member_addrs: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM team_members WHERE team_id = $1",
        )
        .bind(team_id)
        .fetch_all(&mut *tx)
        .await?;
        for stored in member_addrs {
            if let Ok(parsed) = Address::from_str(&stored)
                && same_account_id(&parsed, &target_addr)
            {
                sqlx::query(
                    "DELETE FROM team_members WHERE team_id = $1 AND address = $2",
                )
                .bind(team_id)
                .bind(&stored)
                .execute(&mut *tx)
                .await?;
            }
        }
        let now = now_iso();
        sqlx::query("UPDATE teams SET updated_at = $3 WHERE site_id = $1 AND id = $2")
            .bind(self.site_id())
            .bind(team_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;

        let updated = self
            .load_team_dto_tx(&mut tx, team_id, actor, is_admin)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Team '{team_id}' not found")))?;
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "teams_updated",
            None,
            None,
            &json!({ "teamId": updated.id }),
            EventAudience::Team(updated.id.clone()),
        );
        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({}),
            EventAudience::Team(updated.id.clone()),
        );
        Ok(updated)
    }

    // ------------------------------------------------------------------------
    // Studio Worker Account Slots CRUD, Borrow & Logout
    // ------------------------------------------------------------------------

    pub async fn list_worker_account_slots(
        &self,
        viewer: &Actor,
    ) -> FedResult<Vec<WorkerAccountSlotDto>> {
        if !viewer.is_human || viewer.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may list worker account slots".into(),
            ));
        }
        let now = Utc::now();
        let mut conn = self.db.pool().acquire().await?;
        let is_admin = self.is_site_admin_tx(&mut conn, viewer).await?;
        let active_turns_map = self.count_active_turns_by_slot_tx(&mut conn).await?;
        let bound_agents_map = self.count_bound_agents_by_slot_tx(&mut conn).await?;

        let rows = sqlx::query(
            "SELECT id, origin_site, worker_address, harness, owner_address, custodian_address,
                    label, account_fingerprint, health, remaining_pct, reset_at, quota_hint,
                    local_policy, team_ids_json, external_policy, created_at, updated_at
             FROM worker_accounts
             WHERE site_id = $1
             ORDER BY created_at ASC, id ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let slot = WorkerAccountRow::from_row(r);
            out.push(
                self.hydrate_slot_dto_tx(
                    &mut conn,
                    &slot,
                    viewer,
                    is_admin,
                    &active_turns_map,
                    &bound_agents_map,
                    now,
                )
                .await?,
            );
        }
        Ok(out)
    }

    pub async fn update_worker_account_slot(
        &self,
        actor: &Actor,
        slot_id: &str,
        req: UpdateWorkerAccountReq,
    ) -> FedResult<WorkerAccountSlotDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may manage worker account slots".into(),
            ));
        }

        let now = Utc::now();
        let now_str = dt_to_iso(now);
        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let slot = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;

        let is_home = slot.origin_site == self.site_id();
        let mut sync_tasks: Vec<(String, String, String)> = Vec::new(); // (peer_site_id, custodian, action)

        if is_home {
            let is_owner = Address::from_str(&slot.owner_address)
                .is_ok_and(|o| same_account_id(&o, &actor.address));
            if !is_owner && !is_admin {
                return Err(FedError::Forbidden(
                    "Only the slot owner or a site admin may update this account slot".into(),
                ));
            }
        } else {
            let is_custodian = slot
                .custodian_address
                .as_deref()
                .and_then(|s| Address::from_str(s).ok())
                .is_some_and(|c| same_account_id(&c, &actor.address));
            if !is_custodian && !is_admin {
                return Err(FedError::Forbidden(
                    "Only the delegated custodian or a site admin may update this peer slot".into(),
                ));
            }
            if req.external_policy.is_some() || req.delegations.is_some() || req.label.is_some() {
                return Err(FedError::Forbidden(
                    "Peer custodian may only update localPolicy and teamIds on a delegated slot"
                        .into(),
                ));
            }
        }

        let next_label = if let Some(raw) = req.label {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.len() > 120 {
                return Err(FedError::BadRequest(
                    "Slot label must be 1..=120 characters".into(),
                ));
            }
            trimmed.to_owned()
        } else {
            slot.label.clone()
        };

        let next_local_policy = if let Some(raw) = req.local_policy {
            let p = raw.trim();
            if !is_valid_slot_local_policy(p) {
                return Err(FedError::BadRequest(format!(
                    "Invalid localPolicy '{p}'"
                )));
            }
            p.to_owned()
        } else {
            slot.local_policy.clone()
        };

        let next_team_ids = if let Some(tids) = req.team_ids {
            let mut clean = Vec::new();
            let mut seen = HashSet::new();
            for tid in tids {
                let t = tid.trim().to_owned();
                if t.is_empty() || !seen.insert(t.clone()) {
                    continue;
                }
                let exists: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM teams WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&t)
                .fetch_one(&mut *tx)
                .await?;
                if exists == 0 {
                    return Err(FedError::BadRequest(format!("Unknown team '{t}'")));
                }
                clean.push(t);
            }
            clean
        } else {
            slot.team_ids.clone()
        };

        let next_external_policy = if let Some(raw) = req.external_policy {
            let p = raw.trim();
            if !is_valid_slot_external_policy(p) {
                return Err(FedError::BadRequest(format!(
                    "Invalid externalPolicy '{p}'"
                )));
            }
            p.to_owned()
        } else {
            slot.external_policy.clone()
        };

        if is_home {
            let prev_delegations = self.load_slot_delegations_tx(&mut tx, slot_id).await?;
            let prev_by_site: HashMap<String, String> = prev_delegations
                .into_iter()
                .map(|d| (d.peer_site_id, d.custodian_address))
                .collect();

            let next_by_site: HashMap<String, String> = if let Some(delegs) = req.delegations {
                let mut map = HashMap::new();
                for d in delegs {
                    let ps = d.peer_site_id.trim().to_owned();
                    let cust_raw = d.custodian_address.trim();
                    if ps.is_empty() || ps == self.site_id() {
                        return Err(FedError::BadRequest(format!(
                            "Invalid peerSiteId '{ps}' for delegation"
                        )));
                    }
                    if map.contains_key(&ps) {
                        return Err(FedError::BadRequest(format!(
                            "At most one custodian may be delegated per peer site ('{ps}')"
                        )));
                    }
                    let pinned = self.resolve_pinned_peer_tx(&mut tx, &ps).await?;
                    if pinned.is_none() {
                        return Err(FedError::BadRequest(format!(
                            "Peer site '{ps}' is not paired and pinned"
                        )));
                    }
                    let cust_addr = Address::from_str(cust_raw).map_err(|e| {
                        FedError::BadRequest(format!("Invalid custodianAddress '{cust_raw}': {e}"))
                    })?;
                    if !cust_addr.is_account() || cust_addr.site != ps {
                        return Err(FedError::BadRequest(format!(
                            "custodianAddress '{cust_raw}' must be a valid human account on peer site '{ps}'"
                        )));
                    }
                    map.insert(ps, cust_addr.as_canonical());
                }
                map
            } else {
                prev_by_site.clone()
            };

            // Persist delegations table.
            sqlx::query(
                "DELETE FROM worker_account_delegations WHERE site_id = $1 AND slot_id = $2",
            )
            .bind(self.site_id())
            .bind(slot_id)
            .execute(&mut *tx)
            .await?;

            if next_external_policy == "share_control" {
                for (ps, cust) in &next_by_site {
                    sqlx::query(
                        "INSERT INTO worker_account_delegations
                            (site_id, slot_id, peer_site_id, custodian_address, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $5)",
                    )
                    .bind(self.site_id())
                    .bind(slot_id)
                    .bind(ps)
                    .bind(cust)
                    .bind(&now_str)
                    .execute(&mut *tx)
                    .await?;
                }
                for (ps, prev_cust) in &prev_by_site {
                    if !next_by_site.contains_key(ps) {
                        sync_tasks.push((ps.clone(), prev_cust.clone(), "revoke".to_owned()));
                    }
                }
                for (ps, cust) in &next_by_site {
                    sync_tasks.push((ps.clone(), cust.clone(), "upsert".to_owned()));
                }
            } else {
                // Switched to local_only: revoke all previously delegated peer sites.
                for (ps, prev_cust) in &prev_by_site {
                    sync_tasks.push((ps.clone(), prev_cust.clone(), "revoke".to_owned()));
                }
            }
        }

        sqlx::query(
            "UPDATE worker_accounts
             SET label = $3,
                 local_policy = $4,
                 team_ids_json = $5,
                 external_policy = $6,
                 updated_at = $7
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .bind(&next_label)
        .bind(&next_local_policy)
        .bind(to_json(&next_team_ids)?)
        .bind(&next_external_policy)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;

        let updated_row = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;
        let active_turns_map = self.count_active_turns_by_slot_tx(&mut tx).await?;
        let bound_agents_map = self.count_bound_agents_by_slot_tx(&mut tx).await?;
        let dto = self
            .hydrate_slot_dto_tx(
                &mut tx,
                &updated_row,
                actor,
                is_admin,
                &active_turns_map,
                &bound_agents_map,
                now,
            )
            .await?;
        tx.commit().await?;

        for (peer_site, custodian, action) in sync_tasks {
            if let Err(err) = self
                .dispatch_peer_slot_sync(&updated_row, &peer_site, &custodian, &action)
                .await
            {
                tracing::warn!(
                    site = self.site_id(),
                    peer = %peer_site,
                    slot_id = %updated_row.id,
                    action = %action,
                    error = %err,
                    "Peer slot sync dispatch failed"
                );
            }
        }

        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({ "slotId": dto.id }),
            EventAudience::WorkerAccount {
                owner: dto.owner_address.clone(),
                custodian: dto.custodian_address.clone(),
                local_policy: dto.local_policy.clone(),
                team_ids: dto.team_ids.clone(),
            },
        );
        Ok(dto)
    }

    pub async fn logout_worker_account_slot(
        &self,
        actor: &Actor,
        slot_id: &str,
    ) -> FedResult<WorkerAccountSlotDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may log out worker account slots".into(),
            ));
        }

        let now = Utc::now();
        let now_str = dt_to_iso(now);
        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let slot = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;

        if slot.origin_site != self.site_id() {
            return Err(FedError::Forbidden(
                "Mirrored peer account slots cannot be logged out remotely; only the home owner may log out"
                    .into(),
            ));
        }
        let is_owner = Address::from_str(&slot.owner_address)
            .is_ok_and(|o| same_account_id(&o, &actor.address));
        if !is_owner && !is_admin {
            return Err(FedError::Forbidden(
                "Only the slot owner or a site admin may log out this account slot".into(),
            ));
        }

        sqlx::query(
            "UPDATE worker_accounts
             SET health = 'logged_out',
                 remaining_pct = 0.0,
                 reset_at = NULL,
                 external_policy = 'local_only',
                 updated_at = $3
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;

        let delegations = self.load_slot_delegations_tx(&mut tx, slot_id).await?;
        sqlx::query(
            "DELETE FROM worker_account_delegations WHERE site_id = $1 AND slot_id = $2",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .execute(&mut *tx)
        .await?;

        // Cancel queued turns and pending requests for agents bound to this slot.
        let bound_agents: Vec<String> = sqlx::query_scalar(
            "SELECT address FROM agents WHERE site_id = $1 AND account_slot_id = $2",
        )
        .bind(self.site_id())
        .bind(slot_id)
        .fetch_all(&mut *tx)
        .await?;
        let now_ms = dt_to_ms(now);
        for agent_addr in bound_agents {
            let queued_turns: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM turns
                 WHERE site_id = $1 AND conversation_address = $2 AND status = 'queued'",
            )
            .bind(self.site_id())
            .bind(&agent_addr)
            .fetch_all(&mut *tx)
            .await?;
            for tid in queued_turns {
                sqlx::query(
                    "UPDATE turns
                     SET status = 'cancelled',
                         cancel_reason = 'Bound account slot logged out',
                         outcome_summary = 'Bound account slot logged out',
                         finished_at = $2,
                         updated_at = $2
                     WHERE id = $1",
                )
                .bind(&tid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
        }

        // Invalidate pending borrow holds for this slot.
        let slot_res = slot_resource_address(slot_id, self.site_id())?;
        sqlx::query(
            "UPDATE execution_holds
             SET status = 'invalidated', decided_by = $3, decided_at = $4
             WHERE site_id = $1 AND target_address = $2 AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(slot_res.as_canonical())
        .bind(actor.address.as_canonical())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        let updated_row = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;
        let active_turns_map = self.count_active_turns_by_slot_tx(&mut tx).await?;
        let bound_agents_map = self.count_bound_agents_by_slot_tx(&mut tx).await?;
        let dto = self
            .hydrate_slot_dto_tx(
                &mut tx,
                &updated_row,
                actor,
                is_admin,
                &active_turns_map,
                &bound_agents_map,
                now,
            )
            .await?;
        tx.commit().await?;

        // Enqueue worker logout command so the worker wipes credentials on disk.
        self.account_pool.enqueue_command(
            &updated_row.harness,
            WorkerAccountCommand::LogoutSlot {
                slot_id: updated_row.id.clone(),
            },
        );

        // Revoke mirrored slots on all previously delegated peer sites.
        for d in delegations {
            if let Err(err) = self
                .dispatch_peer_slot_sync(&updated_row, &d.peer_site_id, &d.custodian_address, "revoke")
                .await
            {
                tracing::warn!(
                    site = self.site_id(),
                    peer = %d.peer_site_id,
                    slot_id = %updated_row.id,
                    error = %err,
                    "Peer slot revoke sync failed during logout"
                );
            }
        }

        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({ "slotId": dto.id }),
            EventAudience::WorkerAccount {
                owner: dto.owner_address.clone(),
                custodian: dto.custodian_address.clone(),
                local_policy: dto.local_policy.clone(),
                team_ids: dto.team_ids.clone(),
            },
        );
        Ok(dto)
    }

    pub async fn probe_worker_account_slot(
        &self,
        actor: &Actor,
        slot_id: &str,
    ) -> FedResult<Value> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may probe worker account slots".into(),
            ));
        }

        let mut tx = self.db.begin_write().await?;
        let is_admin = self.is_site_admin_tx(&mut tx, actor).await?;
        let slot = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;
        if slot.origin_site != self.site_id() {
            return Err(FedError::Forbidden(
                "Mirrored peer account slots cannot be probed from this site".into(),
            ));
        }
        let is_owner = Address::from_str(&slot.owner_address)
            .is_ok_and(|o| same_account_id(&o, &actor.address));
        let is_custodian = slot
            .custodian_address
            .as_deref()
            .and_then(|s| Address::from_str(s).ok())
            .is_some_and(|c| same_account_id(&c, &actor.address));
        if !is_owner && !is_custodian && !is_admin {
            return Err(FedError::Forbidden(
                "Only the slot owner, custodian, or a site admin may probe this account slot"
                    .into(),
            ));
        }
        if slot.health == "logged_out" {
            return Err(FedError::conflict("Logged-out account slots cannot be probed"));
        }
        let harness = slot.harness.clone();
        let slot_id_owned = slot.id.clone();
        tx.commit().await?;

        self.account_pool.enqueue_command(
            &harness,
            WorkerAccountCommand::ProbeSlot {
                slot_id: slot_id_owned.clone(),
            },
        );
        Ok(json!({ "ok": true, "slotId": slot_id_owned }))
    }

    pub async fn request_borrow_worker_account_slot(
        &self,
        actor: &Actor,
        slot_id: &str,
        req: BorrowWorkerAccountReq,
    ) -> FedResult<Value> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may request borrow access to a slot".into(),
            ));
        }

        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut tx = self.db.begin_write().await?;
        let slot = self
            .load_worker_account_row_tx(&mut tx, slot_id)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Account slot '{slot_id}' not found")))?;

        let (approver, default_reason) = match self
            .evaluate_slot_access_tx(&mut tx, &slot, &actor.address, None, now)
            .await?
        {
            SlotAccessDecision::Allow => {
                tx.commit().await?;
                return Ok(json!({ "status": "already_allowed" }));
            }
            SlotAccessDecision::Reject(reason) => {
                return Err(FedError::Forbidden(reason));
            }
            SlotAccessDecision::Hold { approver, reason } => (approver, reason),
        };

        let slot_res = slot_resource_address(&slot.id, &slot.origin_site)?;
        let slot_res_canon = slot_res.as_canonical();

        // Deduplicate existing pending borrow hold from this requester for this slot.
        let existing_holds = sqlx::query(
            "SELECT id, requester_address
             FROM execution_holds
             WHERE site_id = $1 AND target_address = $2 AND status = 'pending'",
        )
        .bind(self.site_id())
        .bind(&slot_res_canon)
        .fetch_all(&mut *tx)
        .await?;
        for eh in existing_holds {
            let sender_raw: String = eh.get(1);
            if let Ok(sender_addr) = Address::from_str(&sender_raw)
                && same_account_id(&sender_addr, &actor.address)
            {
                let existing_id: String = eh.get(0);
                tx.commit().await?;
                return Ok(json!({
                    "status": "hold_created",
                    "holdId": existing_id,
                }));
            }
        }

        let user_reason = req
            .reason
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let hold_reason = user_reason.unwrap_or(&default_reason).to_owned();
        let payload_preview = user_reason
            .map(|r| format!("Borrow request for '{}' ({}): {r}", slot.label, slot.harness))
            .unwrap_or_else(|| {
                format!(
                    "{} requested borrow access to account slot '{}' ({})",
                    actor.address.short_name(),
                    slot.label,
                    slot.harness
                )
            });

        let hold_id = Uuid::new_v4().hyphenated().to_string();
        let wake_id = Uuid::new_v4().hyphenated().to_string();
        let content_hash = canonical_hash(&json!({
            "kind": "account-borrow",
            "requester": actor.address.as_canonical(),
            "slot_id": slot.id,
            "reason": hold_reason,
        }))
        .map_err(FedError::Internal)?;
        let approvers_json = to_json(&vec![approver.as_canonical()])?;
        let dummy_membership = format!("slot-borrow-{}", slot.id);

        sqlx::query(
            "INSERT INTO thread_wakes (
                wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                executing_site, wake_mode, requester_address, hop_depth, request_payload_json,
                authorized_input_hash, permission_auth_json, status, created_at, updated_at
             ) VALUES ($1, $2, $2, '_slot_borrow', $3, $4, $2, 'thread_wake', $5, 0, '{}', $6, '{}', 'held', $7, $7)",
        )
        .bind(&wake_id)
        .bind(self.site_id())
        .bind(&dummy_membership)
        .bind(&slot_res_canon)
        .bind(actor.address.as_canonical())
        .bind(&content_hash)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "INSERT INTO execution_holds (
                id, site_id, wake_id, home_site, thread_id, trigger_post_seq,
                target_membership_id, target_address, requester_address,
                authorized_input_hash, permission_ceiling, approvers_json,
                reason, payload_preview, attachments_json, status, created_at
             ) VALUES ($1, $2, $3, $2, '_slot_borrow', NULL, $4, $5, $6, $7, 'read-only', $8, $9, $10, '[]', 'pending', $11)",
        )
        .bind(&hold_id)
        .bind(self.site_id())
        .bind(&wake_id)
        .bind(&dummy_membership)
        .bind(&slot_res_canon)
        .bind(actor.address.as_canonical())
        .bind(&content_hash)
        .bind(&approvers_json)
        .bind(&hold_reason)
        .bind(&payload_preview)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "hold_created",
            None,
            None,
            &json!({
                "holdId": hold_id,
                "scope": "account-borrow",
                "resourceAddress": slot_res_canon,
            }),
            EventAudience::users_or_admin(vec![
                actor.address.as_canonical(),
                approver.as_canonical(),
            ]),
        );

        Ok(json!({
            "status": "hold_created",
            "holdId": hold_id,
        }))
    }

    // ------------------------------------------------------------------------
    // Ephemeral Web CLI-Login Relay (Studio <-> Server <-> Worker)
    // ------------------------------------------------------------------------

    pub async fn start_worker_login_session(
        &self,
        actor: &Actor,
        req: StartLoginSessionReq,
    ) -> FedResult<WorkerLoginSessionDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may start worker login sessions".into(),
            ));
        }
        let worker_addr = Address::from_str(req.worker_address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid workerAddress: {e}")))?;
        if worker_addr.site != self.site_id() || !worker_addr.is_worker_resource() {
            return Err(FedError::BadRequest(format!(
                "workerAddress '{}' must be a local bare worker resource (<worker>@{})",
                req.worker_address,
                self.site_id()
            )));
        }

        // Resolve harness for the local worker (supports supervised workers or bare harness name).
        let workers = self.worker_supervisor_snapshot().await;
        let harness: String = workers
            .as_ref()
            .and_then(|snap| {
                let target = worker_addr.short_name();
                snap.workers
                    .iter()
                    .find(|w| {
                        w.name.eq_ignore_ascii_case(target)
                            || w.harness.eq_ignore_ascii_case(target)
                    })
                    .map(|w| w.harness.clone())
            })
            .unwrap_or_else(|| worker_addr.short_name().to_ascii_lowercase());

        let explicit_label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let (target_slot_id, is_relogin, initial_label, effective_worker_addr, effective_harness) =
            if let Some(relogin_id) = req
                .relogin_slot_id
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let mut conn = self.db.pool().acquire().await?;
                let is_admin = self.is_site_admin_tx(&mut conn, actor).await?;
                let slot = self
                    .load_worker_account_row_tx(&mut conn, relogin_id)
                    .await?
                    .ok_or_else(|| {
                        FedError::NotFound(format!("Account slot '{relogin_id}' not found"))
                    })?;
                if slot.origin_site != self.site_id() {
                    return Err(FedError::Forbidden(
                        "Cannot re-login a mirrored peer account slot".into(),
                    ));
                }
                let is_owner = Address::from_str(&slot.owner_address)
                    .is_ok_and(|o| same_account_id(&o, &actor.address));
                if !is_owner && !is_admin {
                    return Err(FedError::Forbidden(
                        "Only the slot owner or a site admin may re-login this account slot".into(),
                    ));
                }
                let lbl = explicit_label.clone().unwrap_or_else(|| slot.label.clone());
                (slot.id, true, lbl, slot.worker_address, slot.harness)
            } else {
                // Append-only open access: ANY active local human can log in a new slot!
                let slot_id = Uuid::new_v4().hyphenated().to_string();
                let lbl = explicit_label
                    .clone()
                    .unwrap_or_else(|| format!("{} ({})", actor.address.short_name(), harness));
                (slot_id, false, lbl, worker_addr.as_canonical(), harness)
            };

        let auth_method = match req
            .auth_method
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            None | Some("") | Some("oauth") => "oauth".to_owned(),
            Some("api_key") => "api_key".to_owned(),
            Some(other) => {
                return Err(FedError::BadRequest(format!(
                    "Unsupported authMethod '{other}' (expected 'oauth' or 'api_key')"
                )));
            }
        };

        let validated_api_key = if auth_method == "api_key" {
            let raw = req.api_key.as_deref().ok_or_else(|| {
                FedError::BadRequest("apiKey is required when authMethod is 'api_key'".into())
            })?;
            Some(validate_api_key_input(raw)?)
        } else {
            if req
                .api_key
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
            {
                return Err(FedError::BadRequest(
                    "apiKey must not be supplied when authMethod is 'oauth'".into(),
                ));
            }
            None
        };

        let normalized_provider = req
            .provider
            .as_deref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());

        let initial_local_policy = match req.local_policy.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(p) if is_valid_slot_local_policy(p) => Some(p.to_owned()),
            Some(other) => {
                return Err(FedError::BadRequest(format!(
                    "Invalid localPolicy '{other}'"
                )));
            }
        };
        let initial_team_ids = req.team_ids.map(|ids| {
            ids.into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
        });

        let now = Utc::now();
        let expires_at = now + ChronoDuration::seconds(LOGIN_SESSION_TTL_SECS);
        let login_id = Uuid::new_v4().hyphenated().to_string();

        let (dto, expired_events) = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            let expired = AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, now);

            let active_for_user = inner
                .sessions
                .values()
                .filter(|s| s.is_active() && same_account_id(&s.creator_address, &actor.address))
                .count();
            if active_for_user >= MAX_LOGIN_SESSIONS_PER_USER {
                return Err(FedError::conflict(
                    "You already have an active login session; cancel or complete it first",
                ));
            }

            let h_key = AccountPoolRuntime::harness_key(&effective_harness);
            let active_for_harness = inner
                .sessions
                .values()
                .filter(|s| s.is_active() && AccountPoolRuntime::harness_key(&s.harness) == h_key)
                .count();
            if active_for_harness >= MAX_LOGIN_SESSIONS_PER_HARNESS {
                return Err(FedError::conflict(format!(
                    "Harness '{}' already has {} active login sessions; try again shortly",
                    effective_harness, MAX_LOGIN_SESSIONS_PER_HARNESS
                )));
            }

            let state = LoginSessionState {
                id: login_id.clone(),
                worker_address: effective_worker_addr,
                harness: effective_harness.clone(),
                auth_method: auth_method.clone(),
                creator_address: actor.address.clone(),
                target_slot_id: target_slot_id.clone(),
                is_relogin,
                explicit_label,
                label: initial_label,
                initial_local_policy,
                initial_team_ids,
                status: "pending".to_owned(),
                challenge: None,
                code_submitted: auth_method == "api_key",
                confirm_submitted: auth_method == "api_key",
                error: None,
                committed_slot: None,
                cancel_requested: false,
                created_at: now,
                expires_at,
            };
            let dto = state.to_dto();
            inner.sessions.insert(login_id.clone(), state);
            (dto, expired)
        };

        for exp in expired_events {
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&exp).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![exp.creator_address.clone()]),
            );
        }

        self.account_pool.enqueue_command(
            &effective_harness,
            WorkerAccountCommand::StartLogin {
                login_id,
                target_slot_id,
                is_relogin,
                auth_method,
                api_key: validated_api_key,
                provider: normalized_provider,
            },
        );

        self.publish_studio_event_with_audience(
            "worker_login_updated",
            None,
            None,
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
            EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
        );
        Ok(dto)
    }

    pub async fn get_worker_login_session(
        &self,
        actor: &Actor,
        login_id: &str,
    ) -> FedResult<WorkerLoginSessionDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may view worker login sessions".into(),
            ));
        }
        let is_admin = self.is_site_admin_async(actor).await?;
        let now = Utc::now();
        let (dto, expired_events) = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            let expired = AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, now);
            let sess = inner
                .sessions
                .get(login_id)
                .ok_or_else(|| FedError::NotFound(format!("Login session '{login_id}' not found")))?;
            if !same_account_id(&sess.creator_address, &actor.address) && !is_admin {
                return Err(FedError::Forbidden(
                    "Only the login session creator or a site admin may access this session".into(),
                ));
            }
            (sess.to_dto(), expired)
        };
        for exp in expired_events {
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&exp).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![exp.creator_address.clone()]),
            );
        }
        Ok(dto)
    }

    pub async fn submit_worker_login_session(
        &self,
        actor: &Actor,
        login_id: &str,
        req: SubmitLoginSessionReq,
    ) -> FedResult<WorkerLoginSessionDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may submit login credentials".into(),
            ));
        }
        let validated_code = match req.code.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(raw) => Some(validate_oauth_submission_input(raw)?),
            None if req.confirm => None,
            None => {
                return Err(FedError::BadRequest(
                    "Either a valid authorization code / localhost callback URL or confirm=true is required".into(),
                ));
            }
        };

        let is_admin = self.is_site_admin_async(actor).await?;
        let now = Utc::now();
        let (harness, dto, expired_events) = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            let expired = AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, now);
            let sess = inner
                .sessions
                .get_mut(login_id)
                .ok_or_else(|| FedError::NotFound(format!("Login session '{login_id}' not found")))?;
            if !same_account_id(&sess.creator_address, &actor.address) && !is_admin {
                return Err(FedError::Forbidden(
                    "Only the login session creator or a site admin may submit login credentials"
                        .into(),
                ));
            }
            if !sess.is_active() {
                return Err(FedError::conflict(format!(
                    "Login session '{login_id}' is no longer active (status: {})",
                    sess.status
                )));
            }
            if sess.auth_method != "oauth" {
                return Err(FedError::BadRequest(
                    "Interactive OAuth submission is not valid for api_key login sessions".into(),
                ));
            }
            if validated_code.is_some() {
                if sess.code_submitted {
                    return Err(FedError::conflict(
                        "An authorization code has already been submitted for this login session",
                    ));
                }
                sess.code_submitted = true;
                if let Some(ch) = sess.challenge.as_mut() {
                    ch.code_submitted = true;
                    ch.awaiting_code = false;
                }
            } else {
                if sess.confirm_submitted {
                    return Err(FedError::conflict(
                        "Browser confirmation has already been submitted for this login session",
                    ));
                }
                sess.confirm_submitted = true;
            }
            (sess.harness.clone(), sess.to_dto(), expired)
        };
        for exp in expired_events {
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&exp).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![exp.creator_address.clone()]),
            );
        }

        self.account_pool.enqueue_command(
            &harness,
            WorkerAccountCommand::SubmitLoginCode {
                login_id: login_id.to_owned(),
                code: validated_code,
                confirm: req.confirm,
            },
        );
        self.publish_studio_event_with_audience(
            "worker_login_updated",
            None,
            None,
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
            EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
        );
        Ok(dto)
    }

    pub async fn cancel_worker_login_session(
        &self,
        actor: &Actor,
        login_id: &str,
    ) -> FedResult<WorkerLoginSessionDto> {
        if !actor.is_human || actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(
                "Only active local humans may cancel login sessions".into(),
            ));
        }
        let is_admin = self.is_site_admin_async(actor).await?;
        let now = Utc::now();
        let (harness, should_enqueue, dto, expired_events) = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            let expired = AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, now);
            let sess = inner
                .sessions
                .get_mut(login_id)
                .ok_or_else(|| FedError::NotFound(format!("Login session '{login_id}' not found")))?;
            if !same_account_id(&sess.creator_address, &actor.address) && !is_admin {
                return Err(FedError::Forbidden(
                    "Only the login session creator or a site admin may cancel this session".into(),
                ));
            }
            let was_active = sess.is_active();
            sess.cancel_requested = true;
            if was_active {
                sess.status = "cancelled".to_owned();
                sess.error = Some("Cancelled by user".to_owned());
            }
            (sess.harness.clone(), was_active, sess.to_dto(), expired)
        };
        for exp in expired_events {
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&exp).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![exp.creator_address.clone()]),
            );
        }
        if should_enqueue {
            self.account_pool.enqueue_command(
                &harness,
                WorkerAccountCommand::CancelLogin {
                    login_id: login_id.to_owned(),
                },
            );
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&dto).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
            );
        }
        Ok(dto)
    }

    // ------------------------------------------------------------------------
    // Worker Endpoints (`/fed/v1/worker/accounts/*`)
    // ------------------------------------------------------------------------

    pub async fn worker_poll_account_commands(
        &self,
        req: WorkerAccountPollRequest,
    ) -> FedResult<WorkerAccountPollResponse> {
        let harness = req.harness.trim();
        if harness.is_empty() {
            return Err(FedError::BadRequest("harness must not be empty".into()));
        }
        self.record_external_worker_seen(harness, 60);

        // Expire any timed-out sessions before polling so CancelLogin commands are delivered promptly.
        let expired_events = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, Utc::now())
        };
        for exp in expired_events {
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&exp).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![exp.creator_address.clone()]),
            );
        }

        let cmds = self.account_pool.drain_commands(harness);
        if !cmds.is_empty() {
            return Ok(WorkerAccountPollResponse { commands: cmds });
        }

        let wait_ms = req.wait_ms.min(MAX_WORKER_ACCOUNT_POLL_WAIT_MS);
        if wait_ms == 0 {
            return Ok(WorkerAccountPollResponse {
                commands: Vec::new(),
            });
        }

        let notify = self.account_pool.notify_for_harness(harness);
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        // Re-check queue after arming notifier to prevent missed wakeups.
        let cmds_after = self.account_pool.drain_commands(harness);
        if !cmds_after.is_empty() {
            return Ok(WorkerAccountPollResponse {
                commands: cmds_after,
            });
        }

        let _ = tokio::time::timeout(Duration::from_millis(wait_ms), notified).await;
        let cmds_final = self.account_pool.drain_commands(harness);
        Ok(WorkerAccountPollResponse {
            commands: cmds_final,
        })
    }

    pub async fn worker_post_login_snapshot(
        &self,
        login_id: &str,
        req: WorkerLoginSnapshotRequest,
    ) -> FedResult<WorkerLoginSnapshotResponse> {
        let now = Utc::now();
        let (cancel_requested, dto) = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            let _ = AccountPoolRuntime::expire_stale_sessions_locked(&mut inner, now);
            let sess = inner
                .sessions
                .get_mut(login_id)
                .ok_or_else(|| FedError::NotFound(format!("Login session '{login_id}' not found")))?;

            if sess.status == "pending" {
                sess.status = "running".to_owned();
            }
            let phase = match req.phase.trim() {
                "device_code" => "device_code",
                "oauth_code" => "oauth_code",
                "verifying" => "verifying",
                _ => "initializing",
            }
            .to_owned();
            let sanitized_url = sanitize_worker_auth_url(req.auth_url);
            let sanitized_code = sanitize_worker_device_code(req.device_code);
            let prev_url = sess
                .challenge
                .as_ref()
                .and_then(|c| c.auth_url.clone());
            let prev_code = sess
                .challenge
                .as_ref()
                .and_then(|c| c.device_code.clone());
            sess.challenge = Some(WorkerLoginChallengeDto {
                phase,
                auth_url: sanitized_url.or(prev_url),
                device_code: sanitized_code.or(prev_code),
                awaiting_code: req.awaiting_code && !sess.code_submitted,
                code_submitted: sess.code_submitted,
                exited: req.exited,
            });
            (sess.cancel_requested || !sess.is_active(), sess.to_dto())
        };

        self.publish_studio_event_with_audience(
            "worker_login_updated",
            None,
            None,
            &serde_json::to_value(&dto).unwrap_or(Value::Null),
            EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
        );
        Ok(WorkerLoginSnapshotResponse { cancel_requested })
    }

    pub async fn worker_complete_login_session(
        &self,
        login_id: &str,
        req: WorkerLoginCompleteRequest,
    ) -> FedResult<WorkerLoginCompleteResponse> {
        let snapshot = {
            let inner = self.account_pool.inner.lock().unwrap();
            inner
                .sessions
                .get(login_id)
                .cloned()
                .ok_or_else(|| FedError::NotFound(format!("Login session '{login_id}' not found")))?
        };

        let outcome = req.outcome.trim().to_ascii_lowercase();
        if outcome != "completed" {
            let next_status = if outcome == "cancelled" {
                "cancelled"
            } else {
                "failed"
            };
            let dto = {
                let mut inner = self.account_pool.inner.lock().unwrap();
                if let Some(sess) = inner.sessions.get_mut(login_id) {
                    sess.status = next_status.to_owned();
                    sess.error = req
                        .error
                        .clone()
                        .or_else(|| Some(format!("Login {next_status}")));
                    sess.to_dto()
                } else {
                    snapshot.to_dto()
                }
            };
            self.publish_studio_event_with_audience(
                "worker_login_updated",
                None,
                None,
                &serde_json::to_value(&dto).unwrap_or(Value::Null),
                EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
            );
            return Ok(WorkerLoginCompleteResponse {
                ok: true,
                committed_slot_id: None,
                discard_slot_dir: false,
            });
        }

        // Validate target_slot_id matches session.
        if req.target_slot_id.trim() != snapshot.target_slot_id {
            return Err(FedError::BadRequest(format!(
                "target_slot_id '{}' does not match login session target '{}'",
                req.target_slot_id, snapshot.target_slot_id
            )));
        }

        let fingerprint = req
            .account_fingerprint
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        let now = Utc::now();
        let now_str = dt_to_iso(now);

        let balance = req.balance.as_ref();
        let balance_measured = balance.is_some_and(|b| b.measured);
        let remaining_pct = balance
            .map(|b| b.remaining_pct.clamp(0.0, 100.0))
            .unwrap_or(100.0);
        let reset_at = balance.and_then(|b| b.reset_at.clone());
        let quota_hint = balance.and_then(|b| b.quota_hint.clone());
        let health = balance
            .map(|b| b.health.trim())
            .filter(|h| is_valid_slot_health(h) && *h != "logged_out")
            .unwrap_or("ready")
            .to_owned();

        let final_label = snapshot
            .explicit_label
            .clone()
            .or_else(|| {
                req.suggested_label
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToOwned::to_owned)
            })
            .unwrap_or_else(|| snapshot.label.clone());

        let mut tx = self.db.begin_write().await?;

        // Duplicate account fingerprint check: prevent the same owner from creating two active slots
        // for the exact same upstream account on the same harness.
        if !fingerprint.is_empty() {
            let existing_rows = sqlx::query(
                "SELECT id, owner_address, label
                 FROM worker_accounts
                 WHERE site_id = $1
                   AND origin_site = $1
                   AND LOWER(harness) = LOWER($2)
                   AND health <> 'logged_out'
                   AND account_fingerprint = $3",
            )
            .bind(self.site_id())
            .bind(&snapshot.harness)
            .bind(&fingerprint)
            .fetch_all(&mut *tx)
            .await?;

            for er in existing_rows {
                let existing_id: String = er.get(0);
                let existing_owner: String = er.get(1);
                let existing_label: String = er.get(2);
                if existing_id != snapshot.target_slot_id
                    && Address::from_str(&existing_owner)
                        .is_ok_and(|o| same_account_id(&o, &snapshot.creator_address))
                {
                    tx.rollback().await?;
                    let err_msg = format!(
                        "You already logged in this account on slot '{}'; use Re-login on that slot instead.",
                        existing_label
                    );
                    let dto = {
                        let mut inner = self.account_pool.inner.lock().unwrap();
                        if let Some(sess) = inner.sessions.get_mut(login_id) {
                            sess.status = "failed".to_owned();
                            sess.error = Some(err_msg.clone());
                            sess.to_dto()
                        } else {
                            snapshot.to_dto()
                        }
                    };
                    self.publish_studio_event_with_audience(
                        "worker_login_updated",
                        None,
                        None,
                        &serde_json::to_value(&dto).unwrap_or(Value::Null),
                        EventAudience::users_or_admin(vec![dto.creator_address.clone()]),
                    );
                    return Ok(WorkerLoginCompleteResponse {
                        ok: false,
                        committed_slot_id: None,
                        discard_slot_dir: !snapshot.is_relogin,
                    });
                }
            }
        }

        if snapshot.is_relogin {
            if !balance_measured && matches!(health.as_str(), "loading" | "unavailable") {
                sqlx::query(
                    "UPDATE worker_accounts
                     SET label = $3,
                         account_fingerprint = CASE WHEN $4 <> '' THEN $4 ELSE account_fingerprint END,
                         health = $5,
                         quota_hint = COALESCE($6, quota_hint),
                         updated_at = $7
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&snapshot.target_slot_id)
                .bind(&final_label)
                .bind(&fingerprint)
                .bind(&health)
                .bind(&quota_hint)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;
            } else if balance_measured || health != "ready" {
                sqlx::query(
                    "UPDATE worker_accounts
                     SET label = $3,
                         account_fingerprint = CASE WHEN $4 <> '' THEN $4 ELSE account_fingerprint END,
                         health = $5,
                         remaining_pct = $6,
                         reset_at = $7,
                         quota_hint = $8,
                         updated_at = $9
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&snapshot.target_slot_id)
                .bind(&final_label)
                .bind(&fingerprint)
                .bind(&health)
                .bind(remaining_pct)
                .bind(&reset_at)
                .bind(&quota_hint)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;
            } else {
                // Unmeasured relogin: recover from non-ready states without wiping an active measured balance.
                sqlx::query(
                    "UPDATE worker_accounts
                     SET label = $3,
                         account_fingerprint = CASE WHEN $4 <> '' THEN $4 ELSE account_fingerprint END,
                         health = CASE WHEN health IN ('auth_expired', 'logged_out', 'loading', 'unavailable') THEN 'ready' ELSE health END,
                         remaining_pct = CASE WHEN health IN ('auth_expired', 'logged_out', 'loading', 'unavailable') AND remaining_pct <= 0.0 THEN 100.0 ELSE remaining_pct END,
                         updated_at = $5
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(&snapshot.target_slot_id)
                .bind(&final_label)
                .bind(&fingerprint)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;
            }
        } else {
            let init_policy = snapshot
                .initial_local_policy
                .as_deref()
                .filter(|p| is_valid_slot_local_policy(p))
                .unwrap_or("allow_borrow");
            let init_teams_json = match snapshot.initial_team_ids.as_ref() {
                Some(ids) if init_policy == "allow_team" => to_json(ids)?,
                _ => "[]".to_owned(),
            };
            sqlx::query(
                "INSERT INTO worker_accounts
                    (id, site_id, origin_site, worker_address, harness, owner_address,
                     custodian_address, label, account_fingerprint, health, remaining_pct,
                     reset_at, quota_hint, local_policy, team_ids_json, external_policy,
                     created_at, updated_at)
                 VALUES ($1, $2, $2, $3, $4, $5, NULL, $6, $7, $8, $9, $10, $11, $12, $13, 'local_only', $14, $14)",
            )
            .bind(&snapshot.target_slot_id)
            .bind(self.site_id())
            .bind(&snapshot.worker_address)
            .bind(&snapshot.harness)
            .bind(snapshot.creator_address.as_canonical())
            .bind(&final_label)
            .bind(&fingerprint)
            .bind(&health)
            .bind(remaining_pct)
            .bind(&reset_at)
            .bind(&quota_hint)
            .bind(init_policy)
            .bind(&init_teams_json)
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;
        }

        let committed_row = self
            .load_worker_account_row_tx(&mut tx, &snapshot.target_slot_id)
            .await?
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Committed slot missing")))?;
        let creator_actor = Actor {
            address: snapshot.creator_address.clone(),
            is_human: true,
            user_id: snapshot.creator_address.id_uuid(),
        };
        let is_admin = self.is_site_admin_tx(&mut tx, &creator_actor).await?;
        let active_turns_map = self.count_active_turns_by_slot_tx(&mut tx).await?;
        let bound_agents_map = self.count_bound_agents_by_slot_tx(&mut tx).await?;
        let slot_dto = self
            .hydrate_slot_dto_tx(
                &mut tx,
                &committed_row,
                &creator_actor,
                is_admin,
                &active_turns_map,
                &bound_agents_map,
                now,
            )
            .await?;
        let delegations = if snapshot.is_relogin && committed_row.external_policy == "share_control"
        {
            self.load_slot_delegations_tx(&mut tx, &committed_row.id)
                .await?
        } else {
            Vec::new()
        };
        tx.commit().await?;

        let session_dto = {
            let mut inner = self.account_pool.inner.lock().unwrap();
            if let Some(sess) = inner.sessions.get_mut(login_id) {
                sess.status = "completed".to_owned();
                sess.label = final_label;
                sess.error = None;
                sess.committed_slot = Some(slot_dto.clone());
                sess.to_dto()
            } else {
                snapshot.to_dto()
            }
        };

        for d in delegations {
            if let Err(err) = self
                .dispatch_peer_slot_sync(&committed_row, &d.peer_site_id, &d.custodian_address, "upsert")
                .await
            {
                tracing::warn!(
                    site = self.site_id(),
                    peer = %d.peer_site_id,
                    slot_id = %committed_row.id,
                    error = %err,
                    "Peer slot sync after relogin failed"
                );
            }
        }

        self.publish_studio_event_with_audience(
            "worker_login_updated",
            None,
            None,
            &serde_json::to_value(&session_dto).unwrap_or(Value::Null),
            EventAudience::users_or_admin(vec![session_dto.creator_address.clone()]),
        );
        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({ "slotId": slot_dto.id }),
            EventAudience::WorkerAccount {
                owner: slot_dto.owner_address.clone(),
                custodian: slot_dto.custodian_address.clone(),
                local_policy: slot_dto.local_policy.clone(),
                team_ids: slot_dto.team_ids.clone(),
            },
        );

        Ok(WorkerLoginCompleteResponse {
            ok: true,
            committed_slot_id: Some(slot_dto.id),
            discard_slot_dir: false,
        })
    }

    pub async fn worker_ack_logout(
        &self,
        slot_id: &str,
        req: WorkerLogoutAckRequest,
    ) -> FedResult<Value> {
        tracing::info!(
            site = self.site_id(),
            slot_id = %slot_id,
            harness = %req.harness,
            wiped = req.wiped,
            "Worker acknowledged account slot logout"
        );
        Ok(json!({ "ok": true }))
    }

    pub async fn worker_report_balances(&self, req: WorkerBalanceBatchRequest) -> FedResult<Value> {
        let harness = req.harness.trim();
        if harness.is_empty() {
            return Err(FedError::BadRequest("harness must not be empty".into()));
        }
        self.record_external_worker_seen(harness, 60);

        let now_dt = Utc::now();
        let now_str = dt_to_iso(now_dt);
        let mut updated: usize = 0;
        let mut sync_targets: Vec<(WorkerAccountRow, Vec<SlotPeerDelegationDto>)> = Vec::new();

        let mut tx = self.db.begin_write().await?;
        for rep in &req.reports {
            let health = rep.health.trim();
            if !is_valid_slot_health(health) || health == "logged_out" {
                continue;
            }
            let slot_id = rep.slot_id.trim();
            if !rep.measured && matches!(health, "loading" | "unavailable") {
                // Unmeasured loading/unavailable report: preserve existing remaining_pct/reset_at
                // while updating health and diagnostic hint so admins can fix without losing quota history.
                let res = sqlx::query(
                    "UPDATE worker_accounts
                     SET health = $3,
                         quota_hint = COALESCE($4, quota_hint),
                         updated_at = $5
                     WHERE site_id = $1
                       AND origin_site = $1
                       AND id = $2
                       AND LOWER(harness) = LOWER($6)
                       AND health <> 'logged_out'",
                )
                .bind(self.site_id())
                .bind(slot_id)
                .bind(health)
                .bind(&rep.quota_hint)
                .bind(&now_str)
                .bind(harness)
                .execute(&mut *tx)
                .await?;
                if res.rows_affected() > 0 {
                    updated += 1;
                    if let Some(slot) = self.load_worker_account_row_tx(&mut tx, slot_id).await?
                        && slot.external_policy == "share_control"
                    {
                        let delegs = self.load_slot_delegations_tx(&mut tx, &slot.id).await?;
                        if !delegs.is_empty() {
                            sync_targets.push((slot, delegs));
                        }
                    }
                }
                continue;
            }
            if !rep.measured && health == "ready" {
                // Local credential-only probe (`measured = false`): never clobber a known
                // measured percentage or an active `exhausted` cooldown whose `reset_at` has not passed.
                let Some(existing) = self.load_worker_account_row_tx(&mut tx, slot_id).await? else {
                    continue;
                };
                if existing.origin_site != self.site_id()
                    || !existing.harness.eq_ignore_ascii_case(harness)
                    || existing.health == "logged_out"
                {
                    continue;
                }
                let cooldown_expired = existing.health == "exhausted"
                    && existing
                        .reset_at
                        .as_deref()
                        .and_then(|r| DateTime::parse_from_rfc3339(r).ok())
                        .is_some_and(|dt| dt.with_timezone(&Utc) <= now_dt);
                let recovering_from_non_ready = matches!(
                    existing.health.as_str(),
                    "loading" | "unavailable" | "auth_expired"
                );
                if !recovering_from_non_ready && !cooldown_expired {
                    continue;
                }
                let restored_pct = if cooldown_expired || existing.remaining_pct <= 0.0 {
                    100.0
                } else {
                    existing.remaining_pct.clamp(0.0, 100.0)
                };
                let restored_reset = if cooldown_expired {
                    None
                } else {
                    existing.reset_at.clone()
                };
                let res = sqlx::query(
                    "UPDATE worker_accounts
                     SET remaining_pct = $3,
                         reset_at = $4,
                         health = 'ready',
                         quota_hint = $6,
                         updated_at = $5
                     WHERE site_id = $1 AND origin_site = $1 AND id = $2 AND health <> 'logged_out'",
                )
                .bind(self.site_id())
                .bind(slot_id)
                .bind(restored_pct)
                .bind(&restored_reset)
                .bind(&now_str)
                .bind(&rep.quota_hint)
                .execute(&mut *tx)
                .await?;
                if res.rows_affected() > 0 {
                    updated += 1;
                    if let Some(slot) = self.load_worker_account_row_tx(&mut tx, slot_id).await?
                        && slot.external_policy == "share_control"
                    {
                        let delegs = self.load_slot_delegations_tx(&mut tx, &slot.id).await?;
                        if !delegs.is_empty() {
                            sync_targets.push((slot, delegs));
                        }
                    }
                }
                continue;
            }

            let pct = rep.remaining_pct.clamp(0.0, 100.0);
            let res = sqlx::query(
                "UPDATE worker_accounts
                 SET remaining_pct = $3,
                     reset_at = $4,
                     quota_hint = CASE
                         WHEN $5 = 'ready' AND health IN ('loading', 'unavailable', 'auth_expired') THEN $6
                         ELSE COALESCE($6, quota_hint)
                     END,
                     health = $5,
                     updated_at = $7
                 WHERE site_id = $1
                   AND origin_site = $1
                   AND id = $2
                   AND LOWER(harness) = LOWER($8)
                   AND health <> 'logged_out'",
            )
            .bind(self.site_id())
            .bind(slot_id)
            .bind(pct)
            .bind(&rep.reset_at)
            .bind(health)
            .bind(&rep.quota_hint)
            .bind(&now_str)
            .bind(harness)
            .execute(&mut *tx)
            .await?;

            if res.rows_affected() > 0 {
                updated += 1;
                if let Some(slot) = self
                    .load_worker_account_row_tx(&mut tx, rep.slot_id.trim())
                    .await?
                    && slot.external_policy == "share_control"
                {
                    let delegs = self.load_slot_delegations_tx(&mut tx, &slot.id).await?;
                    if !delegs.is_empty() {
                        sync_targets.push((slot, delegs));
                    }
                }
            }
        }
        tx.commit().await?;

        if updated > 0 {
            self.publish_studio_event_with_audience(
                "worker_accounts_updated",
                None,
                None,
                &json!({}),
                EventAudience::SiteAdmins,
            );
            for (slot, delegs) in sync_targets {
                for d in delegs {
                    if let Err(err) = self
                        .dispatch_peer_slot_sync(&slot, &d.peer_site_id, &d.custodian_address, "upsert")
                        .await
                    {
                        tracing::warn!(
                            site = self.site_id(),
                            peer = %d.peer_site_id,
                            slot_id = %slot.id,
                            error = %err,
                            "Peer balance sync failed"
                        );
                    }
                }
            }
        }

        Ok(json!({ "updated": updated }))
    }

    pub async fn worker_report_models(&self, req: WorkerModelsReportRequest) -> FedResult<Value> {
        let harness = req.harness.trim();
        if harness.is_empty() {
            return Err(FedError::BadRequest("harness must not be empty".into()));
        }
        self.record_external_worker_seen(harness, 60);

        let mut sanitized_models: Vec<HarnessModelSpec> = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();
        for m in req.models {
            let id = m.id.trim();
            if id.is_empty()
                || id.len() > 256
                || id.chars().any(|c| c.is_ascii_control() || c.is_whitespace())
            {
                continue;
            }
            if !seen_ids.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let display_name = m
                .display_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .map(ToOwned::to_owned);
            let mut efforts = Vec::new();
            let mut seen_eff = HashSet::new();
            for eff in m.reasoning_efforts {
                let clean = eff.trim().to_ascii_lowercase();
                if !clean.is_empty()
                    && clean.len() <= 64
                    && !clean.chars().any(|c| c.is_ascii_control() || c.is_whitespace())
                    && seen_eff.insert(clean.clone())
                {
                    efforts.push(clean);
                }
            }
            let default_reasoning_effort = m
                .default_reasoning_effort
                .as_deref()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty() && s.len() <= 64);
            sanitized_models.push(HarnessModelSpec {
                id: id.to_owned(),
                display_name,
                is_default: m.is_default,
                reasoning_efforts: efforts,
                default_reasoning_effort,
            });
            if sanitized_models.len() >= 128 {
                break;
            }
        }

        if sanitized_models.is_empty() {
            return Ok(json!({ "updated": 0 }));
        }
        if !sanitized_models.iter().any(|m| m.is_default) {
            sanitized_models[0].is_default = true;
        }
        let default_model = req
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256)
            .map(ToOwned::to_owned)
            .or_else(|| {
                sanitized_models
                    .iter()
                    .find(|m| m.is_default)
                    .or_else(|| sanitized_models.first())
                    .map(|m| m.id.clone())
            });

        self.account_pool.set_harness_models(
            harness,
            default_model.clone(),
            sanitized_models.clone(),
        );

        let models_json = serde_json::to_value(&sanitized_models).unwrap_or_else(|_| json!([]));
        let corr_rows = sqlx::query(
            "SELECT address, description, capabilities, 1 AS published, 0 AS hold_inbound, NULL AS last_harness
             FROM directory_resources
             WHERE site_id = $1 AND resource_site = $1
               AND kind = 'service' AND blocked = 0",
        )
        .bind(self.site_id())
        .fetch_all(self.db.pool())
        .await?;

        let mut updated: usize = 0;
        for row in corr_rows {
            let addr_str: String = row.get(0);
            let Ok(addr) = Address::from_str(&addr_str) else {
                continue;
            };
            let description: String = row.get(1);
            let mut caps = parse_json(row.get::<&str, _>(2)).unwrap_or_else(|_| json!({}));
            let published: bool = row.get::<i64, _>(3) != 0;
            let hold_inbound: bool = row.get::<i64, _>(4) != 0;
            let last_harness: Option<String> = row.get(5);
            let row_harness = caps
                .get("harness")
                .and_then(Value::as_str)
                .or(last_harness.as_deref())
                .unwrap_or_else(|| addr.short_name());
            if !row_harness.eq_ignore_ascii_case(harness) {
                continue;
            }
            if let Some(obj) = caps.as_object_mut() {
                obj.insert("models".to_owned(), models_json.clone());
                let has_explicit_model = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                    && !obj
                        .get("workerModelsDefault")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                if !has_explicit_model && let Some(ref dm) = default_model {
                    obj.insert("model".to_owned(), Value::String(dm.clone()));
                    obj.insert("workerModelsDefault".to_owned(), Value::Bool(true));
                }
            }
            self.publish_local_resource(
                &addr,
                ResourceKind::Service,
                &description,
                caps,
                published,
                hold_inbound,
            )
            .await?;
            updated += 1;
        }

        // Propagate model catalog to peer sites holding delegated slots for this harness.
        let mut sync_targets: Vec<(WorkerAccountRow, Vec<SlotPeerDelegationDto>)> = Vec::new();
        {
            let mut tx = self.db.begin_write().await?;
            let slot_ids: Vec<String> = sqlx::query_scalar(
                "SELECT id FROM worker_accounts
                 WHERE site_id = $1 AND origin_site = $1
                   AND LOWER(harness) = LOWER($2)
                   AND external_policy = 'share_control'
                   AND health <> 'logged_out'",
            )
            .bind(self.site_id())
            .bind(harness)
            .fetch_all(&mut *tx)
            .await?;
            for sid in slot_ids {
                if let Some(slot) = self.load_worker_account_row_tx(&mut tx, &sid).await? {
                    let delegs = self.load_slot_delegations_tx(&mut tx, &slot.id).await?;
                    if !delegs.is_empty() {
                        sync_targets.push((slot, delegs));
                    }
                }
            }
            tx.commit().await?;
        }
        for (slot, delegs) in sync_targets {
            for d in delegs {
                let _ = self
                    .dispatch_peer_slot_sync(&slot, &d.peer_site_id, &d.custodian_address, "upsert")
                    .await;
            }
        }

        self.publish_studio_event_with_audience(
            "worker_resources_updated",
            None,
            None,
            &json!({ "harness": harness }),
            EventAudience::PublicSite,
        );

        Ok(json!({ "updated": updated.max(1) }))
    }

    // ------------------------------------------------------------------------
    // Signed Peer Slot Sync (`POST /fed/v1/peer/worker-accounts/sync`)
    // ------------------------------------------------------------------------

    pub(crate) async fn dispatch_peer_slot_sync(
        &self,
        slot: &WorkerAccountRow,
        target_site: &str,
        custodian_address: &str,
        action: &str,
    ) -> FedResult<()> {
        let Some(pinned) = self.resolve_pinned_peer(target_site).await? else {
            return Err(FedError::Forbidden(format!(
                "Peer site '{target_site}' is not paired and pinned"
            )));
        };
        if pinned.blocked {
            return Err(FedError::Forbidden(format!(
                "Peer site '{target_site}' is blocked"
            )));
        }
        let (cached_default_model, cached_models) = self
            .account_pool
            .harness_models(&slot.harness)
            .unwrap_or((None, Vec::new()));
        let payload = PeerSlotSyncPayload {
            version: PROTOCOL_VERSION,
            action_id: Uuid::new_v4(),
            origin_site: self.site_id().to_owned(),
            target_site: target_site.to_owned(),
            slot_id: slot.id.clone(),
            action: action.to_owned(),
            worker_address: slot.worker_address.clone(),
            harness: slot.harness.clone(),
            owner_address: slot.owner_address.clone(),
            custodian_address: custodian_address.to_owned(),
            label: slot.label.clone(),
            health: slot.health.clone(),
            remaining_pct: slot.remaining_pct.clamp(0.0, 100.0),
            reset_at: slot.reset_at.clone(),
            quota_hint: slot.quota_hint.clone(),
            default_model: cached_default_model,
            models: cached_models,
            issued_at: Utc::now(),
        };
        let signed = self
            .identity
            .sign_peer_slot_sync(payload)
            .map_err(FedError::Internal)?;

        let client = self.http_client_for_pinned_peer(target_site).await?;
        let url = format!(
            "{}/fed/v1/peer/worker-accounts/sync",
            pinned.endpoint.trim_end_matches('/')
        );
        let resp = client
            .post(&url)
            .header("x-chobits-peer-site", self.site_id())
            .json(&signed)
            .send()
            .await
            .map_err(|e| {
                FedError::Unavailable(format!("Peer '{target_site}' unreachable for slot sync: {e}"))
            })?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(FedError::Unavailable(format!(
                "Peer '{target_site}' rejected slot sync ({status}): {text}"
            )));
        }
        Ok(())
    }

    pub async fn receive_peer_slot_sync_raw(
        &self,
        peer_site: Option<&str>,
        raw_body: &[u8],
    ) -> FedResult<Value> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("PeerSlotSync payload must be valid UTF-8".into()))?;
        let signed: SignedPeerSlotSync = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerSlotSync JSON: {e}")))?;
        let raw_payload = extract_raw_json_member(raw_str, "payload")
            .map_err(|e| FedError::BadRequest(format!("Invalid PeerSlotSync payload: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'payload' member in SignedPeerSlotSync".into()))?;

        if let Some(ps) = peer_site
            && ps != signed.payload.origin_site
        {
            return Err(FedError::Forbidden(format!(
                "Verified SPIFFE peer '{ps}' cannot send slot sync for '{}'",
                signed.payload.origin_site
            )));
        }
        if signed.payload.target_site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Slot sync target_site '{}' does not match local site '{}'",
                signed.payload.target_site,
                self.site_id()
            )));
        }
        if signed.payload.origin_site == self.site_id() {
            return Err(FedError::BadRequest(
                "Cannot accept peer slot sync claiming local origin_site".into(),
            ));
        }

        let pinned = self
            .resolve_pinned_peer(&signed.payload.origin_site)
            .await?
            .ok_or_else(|| {
                FedError::Forbidden(format!(
                    "Origin site '{}' is not paired and pinned",
                    signed.payload.origin_site
                ))
            })?;
        if pinned.blocked {
            return Err(FedError::Forbidden(format!(
                "Origin site '{}' is blocked",
                signed.payload.origin_site
            )));
        }

        let payload = verify_signed_peer_slot_sync_verbatim(
            &raw_payload,
            &signed.signature_b64,
            &pinned.public_key_b64,
        )
        .map_err(|e| FedError::Forbidden(format!("PeerSlotSync signature verification failed: {e}")))?;

        let now = Utc::now();
        let now_str = dt_to_iso(now);
        let now_ms = dt_to_ms(now);
        let slot_res = slot_resource_address(&payload.slot_id, &payload.origin_site)?;

        let mut tx = self.db.begin_write().await?;
        match payload.action.as_str() {
            "revoke" => {
                sqlx::query(
                    "DELETE FROM worker_accounts
                     WHERE site_id = $1 AND id = $2 AND origin_site = $3",
                )
                .bind(self.site_id())
                .bind(&payload.slot_id)
                .bind(&payload.origin_site)
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "DELETE FROM resource_shares
                     WHERE site_id = $1 AND resource_address = $2",
                )
                .bind(self.site_id())
                .bind(slot_res.as_canonical())
                .execute(&mut *tx)
                .await?;

                sqlx::query(
                    "UPDATE execution_holds
                     SET status = 'invalidated', decided_by = 'peer-revoke', decided_at = $3
                     WHERE site_id = $1 AND target_address = $2 AND status = 'pending'",
                )
                .bind(self.site_id())
                .bind(slot_res.as_canonical())
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
            "upsert" => {
                if !is_valid_slot_health(&payload.health) {
                    return Err(FedError::BadRequest(format!(
                        "Invalid slot health '{}'",
                        payload.health
                    )));
                }
                let cust_addr = Address::from_str(payload.custodian_address.trim()).map_err(|e| {
                    FedError::BadRequest(format!("Invalid custodian_address: {e}"))
                })?;
                if !cust_addr.is_account() || cust_addr.site != self.site_id() {
                    return Err(FedError::BadRequest(format!(
                        "custodian_address '{}' does not belong to site '{}'",
                        payload.custodian_address,
                        self.site_id()
                    )));
                }

                // Preserve existing local_policy & team_ids_json if custodian is unchanged.
                let existing = self
                    .load_worker_account_row_tx(&mut tx, &payload.slot_id)
                    .await?;
                let (local_policy, team_ids_json) = match existing {
                    Some(prev)
                        if prev.origin_site == payload.origin_site
                            && prev
                                .custodian_address
                                .as_deref()
                                .and_then(|s| Address::from_str(s).ok())
                                .is_some_and(|c| same_account_id(&c, &cust_addr)) =>
                    {
                        (prev.local_policy, to_json(&prev.team_ids)?)
                    }
                    _ => ("allow_borrow".to_owned(), "[]".to_owned()),
                };

                sqlx::query(
                    "INSERT INTO worker_accounts
                        (id, site_id, origin_site, worker_address, harness, owner_address,
                         custodian_address, label, account_fingerprint, health, remaining_pct,
                         reset_at, quota_hint, local_policy, team_ids_json, external_policy,
                         created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, '', $9, $10, $11, $12, $13, $14, 'local_only', $15, $15)
                     ON CONFLICT (site_id, id) DO UPDATE SET
                        origin_site = excluded.origin_site,
                        worker_address = excluded.worker_address,
                        harness = excluded.harness,
                        owner_address = excluded.owner_address,
                        custodian_address = excluded.custodian_address,
                        label = excluded.label,
                        health = excluded.health,
                        remaining_pct = excluded.remaining_pct,
                        reset_at = excluded.reset_at,
                        quota_hint = excluded.quota_hint,
                        local_policy = excluded.local_policy,
                        team_ids_json = excluded.team_ids_json,
                        external_policy = 'local_only',
                        updated_at = excluded.updated_at",
                )
                .bind(&payload.slot_id)
                .bind(self.site_id())
                .bind(&payload.origin_site)
                .bind(&payload.worker_address)
                .bind(&payload.harness)
                .bind(&payload.owner_address)
                .bind(cust_addr.as_canonical())
                .bind(&payload.label)
                .bind(&payload.health)
                .bind(payload.remaining_pct.clamp(0.0, 100.0))
                .bind(&payload.reset_at)
                .bind(&payload.quota_hint)
                .bind(&local_policy)
                .bind(&team_ids_json)
                .bind(&now_str)
                .execute(&mut *tx)
                .await?;

                // Mirror the delegated remote worker service and its model catalog into local directory cache.
                if let Ok(w_addr) = Address::from_str(payload.worker_address.trim())
                    && !w_addr.is_account()
                    && w_addr.site == payload.origin_site
                {
                    let existing_dir = sqlx::query(
                        "SELECT description, capabilities FROM directory_resources
                         WHERE site_id = $1 AND address = $2",
                    )
                    .bind(self.site_id())
                    .bind(w_addr.as_canonical())
                    .fetch_optional(&mut *tx)
                    .await?;
                    let (desc, mut caps) = match existing_dir {
                        Some(r) => (
                            r.get::<String, _>(0),
                            parse_json(r.get::<&str, _>(1)).unwrap_or_else(|_| json!({})),
                        ),
                        None => (
                            format!("Delegated {} worker @ {}", payload.harness, payload.origin_site),
                            json!({}),
                        ),
                    };
                    if let Some(obj) = caps.as_object_mut() {
                        obj.entry("harness".to_owned())
                            .or_insert_with(|| Value::String(payload.harness.clone()));
                        if !payload.models.is_empty()
                            && let Ok(m_val) = serde_json::to_value(&payload.models)
                        {
                            obj.insert("models".to_owned(), m_val);
                        }
                        if let Some(ref dm) = payload.default_model
                            && !dm.trim().is_empty()
                        {
                            obj.entry("model".to_owned())
                                .or_insert_with(|| Value::String(dm.clone()));
                        }
                    }
                    let _ = self
                        .upsert_directory_resource_tx(
                            &mut tx,
                            &UpsertDirectoryResource {
                                address: w_addr,
                                site_id: payload.origin_site.clone(),
                                kind: ResourceKind::Service,
                                description: desc,
                                capabilities: caps,
                                site_endpoint: pinned.endpoint.clone(),
                                site_public_key: pinned.public_key_b64.clone(),
                                refreshed_at: Some(now),
                            },
                        )
                        .await;
                }
            }
            other => {
                return Err(FedError::BadRequest(format!(
                    "Unsupported PeerSlotSync action '{other}'"
                )));
            }
        }
        let has_peer_models = !payload.models.is_empty() || payload.action == "upsert";
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "worker_accounts_updated",
            None,
            None,
            &json!({ "slotId": payload.slot_id, "action": payload.action }),
            EventAudience::SiteAdmins,
        );
        if has_peer_models {
            self.publish_studio_event_with_audience(
                "worker_resources_updated",
                None,
                None,
                &json!({ "site": payload.origin_site, "harness": payload.harness }),
                EventAudience::PublicSite,
            );
        }
        Ok(json!({ "ok": true, "slot_id": payload.slot_id, "action": payload.action }))
    }
}
