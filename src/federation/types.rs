//! Core domain types for the Misakas federation agent framework (`docs/harness-design.md`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::fmt;
use std::str::FromStr;
use uuid::Uuid;

/// Current version of the federation JSON envelope.
pub const ENVELOPE_VERSION: u32 = 2;

/// An addressable correspondent: `<local>@<site>` (e.g. `review@site-b`, `review-42@site-b`, `alice@site-a`).
/// A conversation address is NOT a worker process, OS account, or credential.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Address {
    pub local: String,
    pub site: String,
}

impl Address {
    pub fn new(local: impl Into<String>, site: impl Into<String>) -> anyhow::Result<Self> {
        let local = local.into();
        let site = site.into();
        Self::validate_local(&local)?;
        Self::validate_part(&site, "site")?;
        Ok(Self { local, site })
    }

    pub fn with_id(name: &str, id: &Uuid, site: &str) -> anyhow::Result<Self> {
        Self::validate_part(name, "name")?;
        Self::new(format!("{name}~{id}"), site)
    }

    fn validate_local(local: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !local.is_empty() && local.len() <= 192,
            "Invalid address local length"
        );
        if let Some((name, id)) = local.split_once('~') {
            anyhow::ensure!(
                !id.contains('~'),
                "Address local part must contain at most one '~': {local:?}"
            );
            Self::validate_part(name, "local name")?;
            Self::validate_part(id, "local id")?;
            Ok(())
        } else {
            Self::validate_part(local, "local")
        }
    }

    fn validate_part(part: &str, kind: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !part.is_empty() && part.len() <= 128,
            "Invalid address {kind} length"
        );
        anyhow::ensure!(
            part.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')),
            "Invalid characters in address {kind}: {part:?}"
        );
        Ok(())
    }

    /// Substring before `~` (e.g. `bob` for `bob~550e...@us-site-03`, or `bob` for `bob@us-site-03`).
    pub fn short_name(&self) -> &str {
        self.local
            .split_once('~')
            .map(|(name, _)| name)
            .unwrap_or(&self.local)
    }

    /// Optional discriminator ID after `~`.
    pub fn discriminator_id(&self) -> Option<&str> {
        self.local.split_once('~').map(|(_, id)| id)
    }

    /// Match an address against ACL patterns:
    /// - `"*"`
    /// - `"*@<site>"` or `"*@<prefix>*"`
    /// - `"<local>@<site>"` (if `<local>` contains `~`, requires exact `self.local` match; otherwise compares `self.short_name()`)
    pub fn matches_pattern(&self, pattern: &str) -> bool {
        let pat = pattern.trim();
        if pat == "*" {
            return true;
        }
        let Some((pat_local, pat_site)) = pat.split_once('@') else {
            return false;
        };
        let site_matches = if let Some(prefix) = pat_site.strip_suffix('*') {
            self.site.starts_with(prefix)
        } else {
            self.site == pat_site
        };
        if !site_matches {
            return false;
        }
        if pat_local == "*" {
            return true;
        }
        if let Some((pat_name, pat_id)) = pat_local.split_once('~') {
            let name_ok = pat_name == "*" || self.short_name() == pat_name;
            let id_ok = pat_id == "*" || self.discriminator_id().as_deref() == Some(pat_id);
            name_ok && id_ok
        } else {
            self.short_name() == pat_local || self.local == pat_local
        }
    }

    pub fn as_canonical(&self) -> String {
        format!("{}@{}", self.local, self.site)
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}", self.local, self.site)
    }
}

impl FromStr for Address {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (local, site) = s
            .split_once('@')
            .ok_or_else(|| anyhow::anyhow!("Address must be in local@site form: {s:?}"))?;
        anyhow::ensure!(
            !site.contains('@'),
            "Address must contain a single '@': {s:?}"
        );
        Self::new(local, site)
    }
}

impl Serialize for Address {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.as_canonical())
    }
}

impl<'de> Deserialize<'de> for Address {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Address::from_str(&s).map_err(serde::de::Error::custom)
    }
}

/// Kind of local correspondent registered at a site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CorrespondentKind {
    Human,
    Conversation,
    Service,
}

impl CorrespondentKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Conversation => "conversation",
            Self::Service => "service",
        }
    }
}

impl FromStr for CorrespondentKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "human" => Ok(Self::Human),
            "conversation" => Ok(Self::Conversation),
            "service" => Ok(Self::Service),
            other => anyhow::bail!("Unknown correspondent kind: {other}"),
        }
    }
}

/// V1 message kinds.
/// - `job_request`: has exactly one direct (`To`) agent target.
/// - `message`: ordinary correspondence (questions, progress updates, notes).
/// - `result`: reports a terminal job outcome (one per completed/failed/cancelled/uncertain job turn).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageKind {
    JobRequest,
    Message,
    Result,
}

impl MessageKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::JobRequest => "job_request",
            Self::Message => "message",
            Self::Result => "result",
        }
    }
}

impl FromStr for MessageKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "job_request" => Ok(Self::JobRequest),
            "message" => Ok(Self::Message),
            "result" => Ok(Self::Result),
            other => anyhow::bail!("Unknown message kind: {other}"),
        }
    }
}

/// Attachment metadata listed in the signed envelope manifest.
/// Destination verifies attachment bytes against `sha256` before accepting or using them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentManifest {
    pub name: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Attachment payload transported alongside a signed envelope (base64-encoded bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentUpload {
    pub name: String,
    pub media_type: String,
    pub sha256: String,
    pub content_b64: String,
}

/// Terminal outcome of an admitted turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Completed,
    Failed,
    Cancelled,
    Uncertain,
}

impl TurnOutcome {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Uncertain => "uncertain",
        }
    }
}

impl FromStr for TurnOutcome {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "completed" => Ok(Self::Completed),
            "failed" => Ok(Self::Failed),
            "cancelled" => Ok(Self::Cancelled),
            "uncertain" => Ok(Self::Uncertain),
            other => anyhow::bail!("Unknown turn outcome: {other}"),
        }
    }
}

/// Typed payload carried inside a V2 envelope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<TurnOutcome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_message_id: Option<String>,
    /// On the local Studio path, references the canonical final message already displayed
    /// rather than adding a duplicate answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_message_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Value>,
}

/// V2 versioned JSON envelope (unsigned core signed by the origin site's ML-DSA-44 key).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub version: u32,
    pub origin_site: String,
    pub message_id: String,
    pub from: Address,
    pub to: Vec<Address>,
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    pub issued_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<DateTime<Utc>>,
    pub kind: MessageKind,
    pub payload: Payload,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    /// Optional 1-hop same-site sponsor granting resource access (`sponsor.site == from.site == origin_site`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sponsored_by: Option<Address>,
    /// Optional identity that invoked a shared thread trigger (prevents laundering guest triggers under starter's quota).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invoked_by: Option<Address>,
}

impl Envelope {
    /// Validate V2 envelope invariants.
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.version == ENVELOPE_VERSION,
            "Unsupported envelope version: {}",
            self.version
        );
        anyhow::ensure!(!self.message_id.trim().is_empty(), "Empty message_id");
        anyhow::ensure!(
            self.from.site == self.origin_site,
            "Origin site {} cannot speak for From {}",
            self.origin_site,
            self.from
        );
        if let Some(sponsor) = &self.sponsored_by {
            anyhow::ensure!(
                sponsor.site == self.origin_site && sponsor.site == self.from.site,
                "Cross-site sponsorship forbidden: sponsor {} must match origin {} and from {}",
                sponsor,
                self.origin_site,
                self.from
            );
        }
        anyhow::ensure!(!self.to.is_empty(), "Envelope must have at least one To recipient");
        if self.kind == MessageKind::JobRequest {
            anyhow::ensure!(
                self.to.len() == 1,
                "A job_request must have exactly one direct To agent target (got {})",
                self.to.len()
            );
        }
        Ok(())
    }

    /// Compute **Reply** recipients: targets the actual sender (`From`), empty `Cc`.
    pub fn reply_recipients(&self) -> (Vec<Address>, Vec<Address>) {
        (vec![self.from.clone()], Vec::new())
    }

    /// Compute **Reply All** recipients (default for job `Result`):
    /// - `To`: the actual sender (`original.from`)
    /// - `Cc`: retains other original recipients (`to` and `cc`), removing:
    ///   - the `responder` itself
    ///   - `original.from` (already in `To`)
    ///   - duplicates (preserving stable order)
    ///   - `parent_service` when a child conversation replies for a service address (e.g.
    ///     `review-42@B` replying for `review@B` does NOT copy `review@B` back into the thread).
    pub fn reply_all_recipients(
        &self,
        responder: &Address,
        parent_service: Option<&Address>,
    ) -> (Vec<Address>, Vec<Address>) {
        let to = vec![self.from.clone()];
        let mut seen = BTreeSet::new();
        seen.insert(self.from.clone());
        seen.insert(responder.clone());
        if let Some(service) = parent_service {
            seen.insert(service.clone());
        }
        let mut cc = Vec::new();
        for addr in self.to.iter().chain(self.cc.iter()) {
            if seen.insert(addr.clone()) {
                cc.push(addr.clone());
            }
        }
        (to, cc)
    }
}

/// Envelope paired with its origin ML-DSA-44 signature over the canonical JSON representation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedEnvelope {
    pub envelope: Envelope,
    pub content_hash: String,
    pub signature_b64: String,
}

/// Sender-facing state table from Section 3 of `docs/harness-design.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderState {
    /// A human hold prevents dispatch or admission. A release is required.
    HeldForDecision,
    /// Outbound queued for remote delivery (acknowledgement not yet received; NOT a failure report).
    PendingDelivery,
    /// The destination has the request but has not admitted it. Its sender can edit or withdraw it.
    DeliveredWaiting,
    /// A turn exists and its input is fixed, even if no worker is free yet.
    AdmittedWaitingForWorker,
    /// Worker is executing the turn.
    Running,
    /// Turn reached a committed terminal outcome (`completed`, `failed`, `cancelled`, `uncertain`).
    Finished,
    /// Request was withdrawn before admission.
    Withdrawn,
    /// Request expired before admission.
    Expired,
    /// Request or hold was rejected.
    Rejected,
}

/// Receipt returned by a destination site upon recording delivery (and any immediate admission).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub receipt_id: Uuid,
    pub origin_site: String,
    pub message_id: String,
    pub local_recipient: Address,
    pub delivery_role: String,
    pub content_hash: String,
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_request_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_child_address: Option<Address>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_turn_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<Uuid>,
    pub received_at: DateTime<Utc>,
}

/// Static host/site capability summary advertised to peers via directory discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SiteFeatures {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_cores: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_gb: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub harnesses: Vec<String>,
}

impl SiteFeatures {
    /// Merge explicit override fields on top of auto-detected host features.
    pub fn merge_overrides(&self, overrides: &Self) -> Self {
        Self {
            os: overrides.os.clone().or_else(|| self.os.clone()),
            arch: overrides.arch.clone().or_else(|| self.arch.clone()),
            hostname: overrides.hostname.clone().or_else(|| self.hostname.clone()),
            cpu_cores: overrides.cpu_cores.or(self.cpu_cores),
            memory_gb: overrides.memory_gb.or(self.memory_gb),
            harnesses: if overrides.harnesses.is_empty() {
                self.harnesses.clone()
            } else {
                overrides.harnesses.clone()
            },
        }
    }
}

/// Site-level directory manifest entry advertising static site features and human description.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteDirectoryEntry {
    pub site_id: String,
    pub endpoint: String,
    pub public_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_uuid: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust_domain: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub features: SiteFeatures,
    pub refreshed_at: DateTime<Utc>,
}

/// Reachability probe result for a destination Misakas site server (`/fed/v1/health`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteConnectivity {
    pub site_id: String,
    pub endpoint: String,
    pub reachable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Published directory entry returned by `discover(query)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DirectoryResource {
    pub address: Address,
    pub site_id: String,
    pub kind: CorrespondentKind,
    pub description: String,
    #[serde(default)]
    pub capabilities: Value,
    pub site_endpoint: String,
    pub site_public_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub site_description: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site_features: Option<SiteFeatures>,
    pub refreshed_at: DateTime<Utc>,
}

/// Authenticated actor calling the Misakas API.
#[derive(Debug, Clone)]
pub struct Actor {
    pub address: Address,
    pub is_human: bool,
    pub user_id: Option<Uuid>,
}

/// Domain errors mapped cleanly to HTTP status codes.
#[derive(Debug)]
pub enum FedError {
    BadRequest(String),
    Unauthorized(String),
    Forbidden(String),
    NotFound(String),
    Conflict {
        message: String,
        details: Option<Value>,
    },
    PayloadTooLarge(String),
    Unavailable(String),
    Internal(anyhow::Error),
}

impl FedError {
    pub fn conflict(message: impl Into<String>) -> Self {
        Self::Conflict {
            message: message.into(),
            details: None,
        }
    }

    pub fn conflict_with_details(message: impl Into<String>, details: Value) -> Self {
        Self::Conflict {
            message: message.into(),
            details: Some(details),
        }
    }
}

impl fmt::Display for FedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m) => write!(f, "bad request: {m}"),
            Self::Unauthorized(m) => write!(f, "unauthorized: {m}"),
            Self::Forbidden(m) => write!(f, "forbidden: {m}"),
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Conflict { message, .. } => write!(f, "conflict: {message}"),
            Self::PayloadTooLarge(m) => write!(f, "payload too large: {m}"),
            Self::Unavailable(m) => write!(f, "unavailable: {m}"),
            Self::Internal(e) => write!(f, "internal error: {e:#}"),
        }
    }
}

impl std::error::Error for FedError {}

impl From<anyhow::Error> for FedError {
    fn from(value: anyhow::Error) -> Self {
        Self::Internal(value)
    }
}

impl From<sqlx::Error> for FedError {
    fn from(value: sqlx::Error) -> Self {
        Self::Internal(value.into())
    }
}

pub type FedResult<T> = Result<T, FedError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_all_removes_responder_duplicates_and_parent_service() {
        let env = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: "site-a".into(),
            message_id: "m1".into(),
            from: "planner@site-a".parse().unwrap(),
            to: vec!["review@site-b".parse().unwrap()],
            cc: vec![
                "alice@site-a".parse().unwrap(),
                "alice@site-a".parse().unwrap(),
                "planner@site-a".parse().unwrap(),
            ],
            in_reply_to: None,
            references: vec![],
            issued_at: Utc::now(),
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload: Payload {
                text: "Review this PR".into(),
                model: None,
                harness: None,
                outcome: None,
                turn_id: None,
                request_message_id: None,
                canonical_message_id: None,
                metadata: None,
            },
            attachments: vec![],
            sponsored_by: None,
            invoked_by: None,
        };
        let child: Address = "review-42@site-b".parse().unwrap();
        let service: Address = "review@site-b".parse().unwrap();
        let (to, cc) = env.reply_all_recipients(&child, Some(&service));
        assert_eq!(to, vec!["planner@site-a".parse::<Address>().unwrap()]);
        assert_eq!(cc, vec!["alice@site-a".parse::<Address>().unwrap()]);

        let (reply_to, reply_cc) = env.reply_recipients();
        assert_eq!(reply_to, vec!["planner@site-a".parse::<Address>().unwrap()]);
        assert!(reply_cc.is_empty());
    }

    #[test]
    fn job_request_requires_exactly_one_direct_target() {
        let mut env = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: "site-a".into(),
            message_id: "m1".into(),
            from: "planner@site-a".parse().unwrap(),
            to: vec![
                "review@site-b".parse().unwrap(),
                "other@site-b".parse().unwrap(),
            ],
            cc: vec![],
            in_reply_to: None,
            references: vec![],
            issued_at: Utc::now(),
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload: Payload {
                text: "hello".into(),
                model: None,
                harness: None,
                outcome: None,
                turn_id: None,
                request_message_id: None,
                canonical_message_id: None,
                metadata: None,
            },
            attachments: vec![],
            sponsored_by: None,
            invoked_by: None,
        };
        assert!(env.validate().is_err());
        env.to.truncate(1);
        assert!(env.validate().is_ok());
        env.sponsored_by = Some("bob~abc@site-c".parse().unwrap());
        assert!(env.validate().is_err());
        env.sponsored_by = Some("bob~abc@site-a".parse().unwrap());
        assert!(env.validate().is_ok());
        env.from = "spoof@site-c".parse().unwrap();
        assert!(env.validate().is_err());
    }

    #[test]
    fn address_with_tilde_id_parses_and_matches_patterns() {
        let uid = Uuid::nil();
        let addr = Address::with_id("bob", &uid, "us-site-03").unwrap();
        assert_eq!(addr.short_name(), "bob");
        assert_eq!(addr.discriminator_id(), Some(uid.to_string().as_str()));
        assert_eq!(addr.site, "us-site-03");
        assert!(addr.matches_pattern("*@us-site-03"));
        assert!(addr.matches_pattern("bob@us-site-03"));
        assert!(addr.matches_pattern(&addr.as_canonical()));
        assert!(!addr.matches_pattern("*@us-site-02"));
        assert!(!addr.matches_pattern("alice@us-site-03"));
    }
}
