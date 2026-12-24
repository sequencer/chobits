//! Core domain types for the Chobits v2 Site Server specification (`docs/server-spec.md`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;
use uuid::Uuid;

/// Current version of the federation JSON envelope and peer control wire formats.
pub const ENVELOPE_VERSION: u32 = 2;

pub const PERM_READ_ONLY: &str = "read-only";
pub const PERM_WORKSPACE_WRITE: &str = "workspace-write";
pub const PERM_FULL_ACCESS: &str = "full-access";

/// Return `true` iff `s` is a strictly 36-character lowercase hyphenated RFC 9562 UUID
/// (`[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}`).
pub fn is_valid_lowercase_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    for (idx, &b) in bytes.iter().enumerate() {
        if matches!(idx, 8 | 13 | 18 | 23) {
            if b != b'-' {
                return false;
            }
        } else if !matches!(b, b'0'..=b'9' | b'a'..=b'f') {
            return false;
        }
    }
    true
}

/// Generate a cryptographically random RFC 9562 UUIDv4.
pub fn new_uuid_v4() -> Uuid {
    Uuid::new_v4()
}

/// Generate a cryptographically random RFC 9562 UUIDv4 formatted as lowercase hyphenated string.
pub fn new_uuid_v4_string() -> String {
    Uuid::new_v4().hyphenated().to_string()
}

/// Derive a deterministic RFC 9562 UUIDv8 from domain, site ML-DSA-44 public key, and parts (§1.3).
pub fn derive_uuid_v8(domain: &str, site_pubkey_b64: &str, parts: &[&str]) -> Uuid {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(b"\0");
    hasher.update(site_pubkey_b64.trim().as_bytes());
    for part in parts {
        hasher.update(b"\0");
        hasher.update(&(part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    let digest = hasher.finalize();
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80; // RFC 9562 Version 8
    bytes[8] = (bytes[8] & 0x3f) | 0x80; // RFC 9562 Variant 10xx
    Uuid::from_bytes(bytes)
}

/// Derive the permanent `site_uuid` singleton for a site (§1.3).
pub fn derive_site_uuid(site_pubkey_b64: &str) -> Uuid {
    derive_uuid_v8("chobits/site/v1", site_pubkey_b64, &[])
}

/// Derive the permanent `deleted@<site>~<deleted_uuid>` sentinel UUIDv8 (§1.3).
pub fn derive_deleted_uuid(site_pubkey_b64: &str) -> Uuid {
    derive_uuid_v8("chobits/id/v1", site_pubkey_b64, &["system", "deleted"])
}

/// Construct the canonical `deleted@<site>~<deleted_uuid>` sentinel address (§1.3, §1.5.1).
pub fn deleted_sentinel_address(site_id: &str, site_pubkey_b64: &str) -> anyhow::Result<Address> {
    Address::with_id("deleted", &derive_deleted_uuid(site_pubkey_b64), site_id)
}

/// Numeric ordering rank for execution permission tiers.
pub fn perm_rank(perm: &str) -> Option<u8> {
    match perm {
        PERM_READ_ONLY => Some(0),
        PERM_WORKSPACE_WRITE => Some(1),
        PERM_FULL_ACCESS => Some(2),
        _ => None,
    }
}

/// Normalize a permission string (`"" | "default" | "inherit"` -> `Ok(None)`, valid aliases -> canonical tier).
pub fn normalize_permission(raw: &str) -> FedResult<Option<&'static str>> {
    let norm = raw.trim().to_ascii_lowercase().replace('_', "-");
    match norm.as_str() {
        "" | "default" | "inherit" => Ok(None),
        "read-only" | "readonly" | "read" | "ro" => Ok(Some(PERM_READ_ONLY)),
        "workspace-write" | "write" | "rw" => Ok(Some(PERM_WORKSPACE_WRITE)),
        "full-access" | "danger-full-access" | "full" | "admin" => Ok(Some(PERM_FULL_ACCESS)),
        _ => Err(FedError::BadRequest(format!(
            "Invalid permission tier '{raw}' (expected 'read-only', 'workspace-write', or 'full-access')"
        ))),
    }
}

/// Normalize a non-empty permission string strictly, rejecting empty/`default`/`inherit`.
pub fn normalize_permission_strict(raw: &str) -> FedResult<&'static str> {
    normalize_permission(raw)?.ok_or_else(|| {
        FedError::BadRequest(format!(
            "Permission tier '{raw}' must specify 'read-only', 'workspace-write', or 'full-access'"
        ))
    })
}

/// Normalize a permission string or return `default` when empty/`default`/`inherit`.
pub fn normalize_permission_or_default(raw: Option<&str>, default: &'static str) -> FedResult<&'static str> {
    match raw {
        Some(s) => Ok(normalize_permission(s)?.unwrap_or(default)),
        None => Ok(default),
    }
}

/// Return the lesser (more restrictive) of two canonical permission tiers.
pub fn min_perm(a: &'static str, b: &'static str) -> &'static str {
    let ra = perm_rank(a).unwrap_or(0);
    let rb = perm_rank(b).unwrap_or(0);
    if ra <= rb { a } else { b }
}

/// An addressable v2 Chobits identity (§1.2):
/// - Account form (humans, agent conversations, deleted sentinel): `<name>@<site>~<id>`
///   where `<id>` is a 36-char lowercase hyphenated RFC 9562 UUID.
/// - Non-account Worker Resource form: bare `<worker>@<site>` (`id == None`).
///
/// Display casing of `<name>` is preserved on the wire, while equality, ordering,
/// hashing, and ACL comparisons match `<name>` ASCII case-insensitively.
#[derive(Debug, Clone)]
pub struct Address {
    pub name: String,
    pub site: String,
    pub id: Option<String>,
}

impl PartialEq for Address {
    fn eq(&self, other: &Self) -> bool {
        self.name.eq_ignore_ascii_case(&other.name)
            && self.site == other.site
            && self.id == other.id
    }
}

impl Eq for Address {}

impl PartialOrd for Address {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Address {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let name_ord = self
            .name
            .bytes()
            .map(|b| b.to_ascii_lowercase())
            .cmp(other.name.bytes().map(|b| b.to_ascii_lowercase()));
        name_ord
            .then_with(|| self.site.cmp(&other.site))
            .then_with(|| self.id.cmp(&other.id))
    }
}

impl Hash for Address {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.name.len().hash(state);
        for b in self.name.bytes() {
            b.to_ascii_lowercase().hash(state);
        }
        self.site.hash(state);
        self.id.hash(state);
    }
}

impl Address {
    /// Construct a non-account Worker Resource address (`<worker>@<site>`, `id = None`).
    pub fn new(name: impl Into<String>, site: impl Into<String>) -> anyhow::Result<Self> {
        Self::from_parts(name, site, None)
    }

    /// Construct an account address (`<name>@<site>~<id>`).
    pub fn with_id(name: &str, id: &Uuid, site: &str) -> anyhow::Result<Self> {
        Self::from_parts(name, site, Some(id.hyphenated().to_string()))
    }

    /// Construct an `Address` from validated components.
    pub fn from_parts(
        name: impl Into<String>,
        site: impl Into<String>,
        id: Option<String>,
    ) -> anyhow::Result<Self> {
        let name = name.into();
        let site = site.into();
        Self::validate_name(&name)?;
        Self::validate_site(&site)?;
        if let Some(ref uuid_str) = id {
            anyhow::ensure!(
                is_valid_lowercase_uuid(uuid_str),
                "Invalid account UUID id in address: {uuid_str:?}"
            );
        }
        Ok(Self { name, site, id })
    }

    fn validate_name(name: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !name.is_empty() && name.len() <= 128,
            "Invalid address name length"
        );
        anyhow::ensure!(
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')),
            "Invalid characters in address name: {name:?}"
        );
        Ok(())
    }

    fn validate_site(site: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !site.is_empty() && site.len() <= 128,
            "Invalid address site length"
        );
        anyhow::ensure!(
            site.bytes()
                .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-')),
            "Invalid characters in address site (must be lowercase [a-z0-9._-]): {site:?}"
        );
        Ok(())
    }

    /// Handle `<name>` part before `@` (preserving original display casing).
    pub fn short_name(&self) -> &str {
        &self.name
    }

    /// Optional 36-char lowercase UUID `<id>` part after `~`.
    pub fn discriminator_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Parsed UUID `<id>` if present.
    pub fn id_uuid(&self) -> Option<Uuid> {
        self.id.as_deref().and_then(|s| Uuid::parse_str(s).ok())
    }

    /// True if this address represents an account (`<name>@<site>~<id>`).
    pub fn is_account(&self) -> bool {
        self.id.is_some()
    }

    /// True if this address represents a bare Worker Resource (`<worker>@<site>`).
    pub fn is_worker_resource(&self) -> bool {
        self.id.is_none()
    }

    /// True if `self` and `other` share permanent identity (`(site, id)` for accounts,
    /// or `(site, lowercase name)` when both are non-account Worker Resources).
    pub fn same_account_id(&self, other: &Address) -> bool {
        if self.site != other.site {
            return false;
        }
        match (&self.id, &other.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.name.eq_ignore_ascii_case(&other.name),
            _ => false,
        }
    }

    /// Match this address against a v2 ACL pattern (§1.2):
    /// - `"*"` matches everything.
    /// - `"<pat_name>@<pat_site>"` (without `~`) matches strictly non-account Worker Resources (`id == None`).
    /// - `"<pat_name>@<pat_site>~*"` matches accounts whose name matches `<pat_name>` (ASCII case-insensitively).
    /// - `"<pat_name>@<pat_site>~<uuid>"` pins permanently to `(site, id)`, surviving `<name>` renames.
    /// - `<pat_site>` may end with `*` for prefix matching.
    pub fn matches_acl_pattern(&self, pattern: &str) -> bool {
        let p = pattern.trim();
        if p == "*" {
            return true;
        }
        let Some((pat_name, pat_rest)) = p.split_once('@') else {
            return false;
        };
        if pat_rest.contains('@') || pat_name.is_empty() || pat_rest.is_empty() {
            return false;
        }
        let (pat_site, pat_id_opt) = match pat_rest.split_once('~') {
            Some((s, id)) => {
                if id.contains('~') || id.is_empty() {
                    return false;
                }
                (s, Some(id))
            }
            None => (pat_rest, None),
        };
        if pat_site.is_empty() {
            return false;
        }
        let site_ok = if let Some(prefix) = pat_site.strip_suffix('*') {
            self.site.starts_with(&prefix.to_ascii_lowercase())
        } else {
            self.site == pat_site.to_ascii_lowercase()
        };
        if !site_ok {
            return false;
        }

        // Bare <name>@<site> (omitting ~<uuid> / ~*) matches strictly non-account Worker Resources.
        let Some(pat_id) = pat_id_opt else {
            if self.id.is_some() {
                return false;
            }
            return pat_name == "*" || self.name.eq_ignore_ascii_case(pat_name);
        };

        let Some(ref self_id) = self.id else {
            return false;
        };

        if pat_id == "*" {
            return pat_name == "*" || self.name.eq_ignore_ascii_case(pat_name);
        }

        // Concrete UUID pattern pins permanently to (site, id), surviving <name> renames.
        *self_id == pat_id.to_ascii_lowercase()
    }

    /// Alias for [`Address::matches_acl_pattern`].
    pub fn matches_pattern(&self, pattern: &str) -> bool {
        self.matches_acl_pattern(pattern)
    }

    /// Canonical wire string representation (`<name>@<site>~<id>` or `<name>@<site>`).
    pub fn as_canonical(&self) -> String {
        match &self.id {
            Some(id) => format!("{}@{}~{}", self.name, self.site, id),
            None => format!("{}@{}", self.name, self.site),
        }
    }
}

/// Compare two addresses by permanent account identity (`same_account_id`).
pub fn same_account_id(a: &Address, b: &Address) -> bool {
    a.same_account_id(b)
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_canonical())
    }
}

impl FromStr for Address {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (name, rest) = s
            .split_once('@')
            .ok_or_else(|| anyhow::anyhow!("Address must contain '@': {s:?}"))?;
        anyhow::ensure!(
            !rest.contains('@'),
            "Address must contain a single '@': {s:?}"
        );
        if let Some((site, id)) = rest.split_once('~') {
            anyhow::ensure!(
                !id.contains('~'),
                "Address site/id part must contain at most one '~': {s:?}"
            );
            Self::from_parts(name, site, Some(id.to_owned()))
        } else {
            Self::from_parts(name, rest, None)
        }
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

/// V2 envelope message kinds.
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

/// Attachment metadata listed in signed envelope and snapshot manifests (all 4 fields explicit).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentManifest {
    pub name: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Attachment payload transported alongside a signed envelope or peer control (base64-encoded bytes).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentUpload {
    pub name: String,
    pub media_type: String,
    pub sha256: String,
    pub content_b64: String,
}

/// Terminal outcome of an admitted turn recorded on `result` envelopes.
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

fn default_empty_object() -> Value {
    Value::Object(Map::new())
}

fn deserialize_metadata_object<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Value, D::Error> {
    let v = Option::<Value>::deserialize(deserializer)?;
    match v {
        None | Some(Value::Null) => Ok(Value::Object(Map::new())),
        Some(obj @ Value::Object(_)) => Ok(obj),
        Some(other) => Err(serde::de::Error::custom(format!(
            "payload.metadata must be a JSON object, got {other}"
        ))),
    }
}

fn serialize_metadata_object<S: serde::Serializer>(
    val: &Value,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match val {
        Value::Null => Value::Object(Map::new()).serialize(serializer),
        Value::Object(_) => val.serialize(serializer),
        other => Err(serde::ser::Error::custom(format!(
            "payload.metadata must be a JSON object, got {other}"
        ))),
    }
}

/// Typed payload carried inside a v2 `Envelope` (all 7 keys always serialized explicitly).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub text: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub outcome: Option<TurnOutcome>,
    #[serde(default)]
    pub turn_id: Option<Uuid>,
    #[serde(default)]
    pub request_message_id: Option<String>,
    #[serde(
        default = "default_empty_object",
        deserialize_with = "deserialize_metadata_object",
        serialize_with = "serialize_metadata_object"
    )]
    pub metadata: Value,
}

impl Default for Payload {
    fn default() -> Self {
        Self {
            text: String::new(),
            model: None,
            harness: None,
            outcome: None,
            turn_id: None,
            request_message_id: None,
            metadata: default_empty_object(),
        }
    }
}

/// V2 versioned JSON envelope (all 15 keys always serialized explicitly for RFC 8785 invariance).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Envelope {
    pub version: u32,
    pub origin_site: String,
    pub message_id: String,
    pub from: Address,
    pub to: Vec<Address>,
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    pub issued_at: DateTime<Utc>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    pub kind: MessageKind,
    pub payload: Payload,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    pub sponsored_by: Option<Address>,
    #[serde(default)]
    pub invoked_by: Option<Address>,
}

impl Envelope {
    /// Validate v2 envelope invariants (§4.1).
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.version == ENVELOPE_VERSION,
            "Unsupported envelope version: {}",
            self.version
        );
        anyhow::ensure!(!self.message_id.trim().is_empty(), "Empty message_id");
        anyhow::ensure!(
            self.from.is_account(),
            "Envelope from address must be a Human or Agent Account (<name>@<site>~<uuid>): {}",
            self.from
        );
        anyhow::ensure!(
            !self.from.name.eq_ignore_ascii_case("deleted"),
            "Envelope from address cannot be the deleted sentinel: {}",
            self.from
        );
        anyhow::ensure!(
            self.from.site == self.origin_site,
            "Origin site {} cannot speak for From {}",
            self.origin_site,
            self.from
        );
        if let Some(invoked) = &self.invoked_by {
            anyhow::ensure!(
                invoked.is_account(),
                "invoked_by must be a Human or Agent Account: {invoked}"
            );
            anyhow::ensure!(
                invoked.site == self.origin_site && invoked.site == self.from.site,
                "Cross-site invoked_by forbidden: {invoked} must match origin {} and from {}",
                self.origin_site,
                self.from
            );
        }
        if let Some(sponsor) = &self.sponsored_by {
            anyhow::ensure!(
                sponsor.is_account(),
                "sponsored_by must be a Human or Agent Account: {sponsor}"
            );
            anyhow::ensure!(
                sponsor.site == self.origin_site && sponsor.site == self.from.site,
                "Cross-site sponsorship forbidden: sponsor {} must match origin {} and from {}",
                sponsor,
                self.origin_site,
                self.from
            );
        }
        anyhow::ensure!(!self.to.is_empty(), "Envelope must have at least one To recipient");

        let mut seen_identities: BTreeSet<(String, String)> = BTreeSet::new();
        for addr in self.to.iter().chain(self.cc.iter()) {
            let id = addr.id.as_ref().ok_or_else(|| {
                anyhow::anyhow!(
                    "Recipient address must be a Human or Agent Account (<name>@<site>~<uuid>): {addr}"
                )
            })?;
            anyhow::ensure!(
                !addr.name.eq_ignore_ascii_case("deleted"),
                "Recipient cannot be the deleted sentinel: {addr}"
            );
            anyhow::ensure!(
                seen_identities.insert((addr.site.clone(), id.clone())),
                "Duplicate recipient account ({}, {}) in envelope",
                addr.site,
                id
            );
        }

        if self.kind == MessageKind::JobRequest {
            anyhow::ensure!(
                self.to.len() == 1,
                "A job_request must have exactly one direct To agent target (got {})",
                self.to.len()
            );
        }
        anyhow::ensure!(
            self.payload.metadata.is_object(),
            "Envelope payload.metadata must be a JSON object"
        );
        Ok(())
    }

    /// Compute **Reply** recipients: targets `From`, empty `Cc`.
    pub fn reply_recipients(&self) -> (Vec<Address>, Vec<Address>) {
        (vec![self.from.clone()], Vec::new())
    }

    /// Compute **Reply All** recipients (§4.1):
    /// - `to = [original.from]`
    /// - `cc` preserves unique entries of `original.to ++ original.cc` in encounter order
    ///   after removing any address sharing `(site, id)` with `original.from`, `responder`,
    ///   or `target_address`.
    pub fn reply_all_recipients(
        &self,
        responder: &Address,
        target_address: Option<&Address>,
    ) -> (Vec<Address>, Vec<Address>) {
        let to = vec![self.from.clone()];
        let mut excluded: Vec<&Address> = vec![&self.from, responder];
        if let Some(target) = target_address {
            excluded.push(target);
        }
        let mut seen_ids: BTreeSet<(String, Option<String>)> = BTreeSet::new();
        let mut cc = Vec::new();
        for addr in self.to.iter().chain(self.cc.iter()) {
            if excluded.iter().any(|ex| ex.same_account_id(addr)) {
                continue;
            }
            let key = match &addr.id {
                Some(id) => (addr.site.clone(), Some(id.clone())),
                None => (addr.site.clone(), Some(addr.name.to_ascii_lowercase())),
            };
            if seen_ids.insert(key) {
                cc.push(addr.clone());
            }
        }
        (to, cc)
    }
}

/// Envelope paired with its origin ML-DSA-44 signature over RFC 8785 canonical JSON bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedEnvelope {
    pub envelope: Envelope,
    pub content_hash: String,
    pub signature_b64: String,
}

/// Concrete 4-field conversation-to-harness binding (§5.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessBinding {
    #[serde(default)]
    pub session_id: String,
    #[serde(default)]
    pub harness: String,
    #[serde(default)]
    pub worker_id: String,
    #[serde(default)]
    pub permission: String,
}

/// Persisted per local `worker_address` to track worker/site permission & owner config changes (§3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerPolicyState {
    pub worker_address: Address,
    pub config_fingerprint: String,
    pub permission_policy_version: u64,
    pub permission_updated_at: DateTime<Utc>,
}

/// Concrete 8-field authorization provenance captured on `PendingRequest` and `InputSnapshot` (§3.4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionAuthorization {
    pub requested_override: Option<String>,
    pub authorized_perm: String,
    pub gate_approved: bool,
    pub escalation_authorized: bool,
    pub requester: Address,
    pub authorized_at: DateTime<Utc>,
    pub agent_policy_version: u64,
    pub worker_policy_version: u64,
}

/// Access control rule attached to a local Agent Account or Worker Resource (§3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentPolicyRule {
    pub agent_address: String,
    pub access_mode: String,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub hold: Vec<String>,
    #[serde(default)]
    pub approvers: Vec<String>,
    #[serde(default = "default_true")]
    pub sharable: bool,
    #[serde(default = "default_unmatched_hold")]
    pub unmatched_action: String,
}

fn default_true() -> bool {
    true
}

fn default_unmatched_hold() -> String {
    "hold".to_owned()
}

/// Decision produced by `evaluate_policy_rule` / `evaluate_inbound_access` (§3.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum AgentAccessDecision {
    Allow { sponsor: Option<Address> },
    Hold { reason: String, approvers: Vec<String> },
    Reject { reason: String },
}

impl AgentAccessDecision {
    pub fn denied_reason(&self) -> Option<String> {
        match self {
            Self::Reject { reason } => Some(reason.clone()),
            _ => None,
        }
    }

    pub fn hold_reason(&self) -> Option<String> {
        match self {
            Self::Hold { reason, .. } => Some(reason.clone()),
            _ => None,
        }
    }
}

/// Eligible mailbox correspondence item delivered inside `InputSnapshot.correspondence` (§4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorrespondenceItem {
    pub seq: u64,
    pub origin_site: String,
    pub message_id: String,
    pub from: Address,
    pub delivery_role: String,
    pub kind: MessageKind,
    pub payload: Payload,
    pub attachments: Vec<AttachmentManifest>,
    pub issued_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
}

/// Bounded unseen Studio Thread post delivered inside `InputSnapshot.thread_context` (§4.3, §7.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadContextPost {
    pub seq: u64,
    pub author: Address,
    pub in_reply_to: Option<u64>,
    pub body: String,
    pub attachments: Vec<AttachmentManifest>,
    pub created_at: DateTime<Utc>,
}

/// Authoritative input snapshot frozen on an admitted Turn (§4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSnapshot {
    pub request_id: Option<Uuid>,
    pub origin_site: String,
    pub origin_message_id: String,
    pub from: Address,
    pub target_address: Address,
    pub conversation_address: Address,
    pub revision: u64,
    pub content_hash: String,
    pub payload: Payload,
    pub attachments: Vec<AttachmentManifest>,
    pub correspondence: Vec<CorrespondenceItem>,
    pub thread_context: Vec<ThreadContextPost>,
    pub omitted_thread_context_count: u64,
    pub studio_collaboration_note: bool,
    pub permission_auth: PermissionAuthorization,
    pub included_delivery_seqs: Vec<u64>,
    pub mailbox_cursor_after: u64,
    pub session_recovery_count: u32,
}

/// Worker turn claim request (`POST /fed/v1/worker/claim`, all 6 fields required, §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimTurnRequest {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub harness: String,
    pub supports_steer: bool,
    pub lease_seconds: i64,
    pub wait_ms: u64,
}

/// Worker claimed turn response (`200 ClaimedTurn`, all 10 top-level fields required, §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedTurn {
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub conversation_address: Address,
    pub workspace_id: Uuid,
    pub origin_site: String,
    pub origin_message_id: String,
    pub input_snapshot: InputSnapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_config: Option<Value>,
    pub harness_binding: HarnessBinding,
    pub agent_token: String,
    pub lease_expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_slot_id: Option<String>,
}

/// Common v1 Working-Status Event ABI emitted by workers and rendered by Studio UI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerStatusEvent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    pub label: String,
    #[serde(default)]
    pub detail: String,
    #[serde(default)]
    pub time: String,
    #[serde(default, alias = "duration_ms", skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// Real usage/cost telemetry reported by a harness worker on checkpoints.
/// Uses exact integer micro-USD so `CheckpointRequest` retains `Eq` and deterministic hashing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerRunUsage {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_used_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_limit_tokens: Option<u64>,
    /// Total cost in micro-USD (`1_000_000` == `$1.00`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros_usd: Option<u64>,
}

impl WorkerRunUsage {
    pub fn is_empty(&self) -> bool {
        self.input_tokens.is_none()
            && self.cached_input_tokens.is_none()
            && self.output_tokens.is_none()
            && self.reasoning_tokens.is_none()
            && self.context_used_tokens.is_none()
            && self.context_limit_tokens.is_none()
            && self.cost_micros_usd.is_none()
    }

    pub fn merge_from(&mut self, next: &WorkerRunUsage) {
        if let Some(v) = next.input_tokens {
            self.input_tokens = Some(v);
        }
        if let Some(v) = next.cached_input_tokens {
            self.cached_input_tokens = Some(v);
        }
        if let Some(v) = next.output_tokens {
            self.output_tokens = Some(v);
        }
        if let Some(v) = next.reasoning_tokens {
            self.reasoning_tokens = Some(v);
        }
        if let Some(v) = next.context_used_tokens {
            self.context_used_tokens = Some(v);
        }
        if let Some(v) = next.context_limit_tokens {
            self.context_limit_tokens = Some(v);
        }
        if let Some(v) = next.cost_micros_usd {
            self.cost_micros_usd = Some(v);
        }
    }
}

/// Tagged-union worker checkpoint request (`POST /fed/v1/worker/attempts/{attempt_id}/checkpoint`, §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CheckpointRequest {
    Running {
        checkpoint_seq: u64,
        lease_seconds: i64,
        acked_steer_seq: u64,
        session_id: String,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
    },
    Completed {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    Failed {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    Cancelled {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        harness_binding: HarnessBinding,
        raw_frames: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        status_events: Vec<WorkerStatusEvent>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<WorkerRunUsage>,
        final_text: String,
        summary: String,
    },
    SessionLost {
        checkpoint_seq: u64,
        acked_steer_seq: u64,
        lost_session_id: String,
        summary: String,
    },
}

impl CheckpointRequest {
    pub fn state_str(&self) -> &'static str {
        match self {
            Self::Running { .. } => "running",
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Cancelled { .. } => "cancelled",
            Self::SessionLost { .. } => "session_lost",
        }
    }

    pub fn checkpoint_seq(&self) -> u64 {
        match self {
            Self::Running { checkpoint_seq, .. }
            | Self::Completed { checkpoint_seq, .. }
            | Self::Failed { checkpoint_seq, .. }
            | Self::Cancelled { checkpoint_seq, .. }
            | Self::SessionLost { checkpoint_seq, .. } => *checkpoint_seq,
        }
    }

    pub fn acked_steer_seq(&self) -> u64 {
        match self {
            Self::Running {
                acked_steer_seq, ..
            }
            | Self::Completed {
                acked_steer_seq, ..
            }
            | Self::Failed {
                acked_steer_seq, ..
            }
            | Self::Cancelled {
                acked_steer_seq, ..
            }
            | Self::SessionLost {
                acked_steer_seq, ..
            } => *acked_steer_seq,
        }
    }
}

/// Live steering directive delivered cumulatively on `CheckpointResponse` (§5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSteerDirective {
    pub steer_seq: u64,
    pub id: Uuid,
    pub instruction: String,
    pub requested_by: String,
    pub created_at: DateTime<Utc>,
}

/// Worker checkpoint response (all 8 fields required, §5.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointResponse {
    pub attempt_id: Uuid,
    pub turn_id: Uuid,
    pub state: String,
    pub last_checkpoint_seq: u64,
    pub lease_expires_at: DateTime<Utc>,
    pub cancel_requested: bool,
    pub cancel_reason: Option<String>,
    pub steers: Vec<TurnSteerDirective>,
}

/// Sender-facing combined delivery/execution state (§4.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderState {
    HeldForDecision,
    PendingDelivery,
    DeliveredWaiting,
    AdmittedWaitingForWorker,
    Running,
    Finished,
    Withdrawn,
    Expired,
    Rejected,
}

/// Asynchronous delivery receipt (all 14 fields always serialized explicitly, §4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeliveryReceipt {
    pub receipt_id: Uuid,
    pub receipt_seq: u64,
    pub origin_site: String,
    pub message_id: String,
    pub local_recipient: Address,
    pub delivery_role: String,
    pub content_hash: String,
    pub status: String,
    #[serde(default)]
    pub pending_request_id: Option<Uuid>,
    #[serde(default)]
    pub bound_child_address: Option<Address>,
    #[serde(default)]
    pub replacement_address: Option<Address>,
    #[serde(default)]
    pub admitted_turn_id: Option<Uuid>,
    #[serde(default)]
    pub hold_id: Option<Uuid>,
    pub received_at: DateTime<Utc>,
}

/// Signed asynchronous receipt pushed to `POST /fed/v1/peer/receipt` (§4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedReceipt {
    pub signer_site: String,
    pub receipt: DeliveryReceipt,
    pub signature_b64: String,
}

/// Peer control action kind (`edit` or `withdraw`, §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerControlActionKind {
    Edit,
    Withdraw,
}

/// Unsigned peer control payload signed under `"chobits/control/v2"` (all 11 fields explicit, §4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerControlPayload {
    pub version: u32,
    pub action: PeerControlActionKind,
    pub action_id: Uuid,
    pub origin_site: String,
    pub message_id: String,
    pub target_address: Address,
    pub actor: Address,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub payload: Option<Payload>,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    pub issued_at: DateTime<Utc>,
}

/// Signed peer control sent to `POST /fed/v1/peer/control` (§4.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPeerControl {
    pub control: PeerControlPayload,
    pub signature_b64: String,
    #[serde(default)]
    pub inline_attachments: Vec<AttachmentUpload>,
}

/// Static host/site capability summary advertised to peers via directory discovery and pairing (§3.1).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteFeatures {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub hostname: Option<String>,
    pub cpu_cores: Option<usize>,
    pub memory_gb: Option<u64>,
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
    #[serde(default)]
    pub site_uuid: Option<Uuid>,
    #[serde(default)]
    pub trust_domain: Option<String>,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub features: SiteFeatures,
    pub refreshed_at: DateTime<Utc>,
}

/// Unsigned peer pair request payload signed under `"chobits/pair/v2"` (§3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPairRequestPayload {
    pub site_id: String,
    pub site_uuid: Uuid,
    pub endpoint: String,
    pub public_key_b64: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub features: SiteFeatures,
    #[serde(default)]
    pub spiffe_id: Option<String>,
    #[serde(default)]
    pub trust_domain: Option<String>,
    pub pair_nonce: Uuid,
}

/// ML-DSA-44 proof-of-possession pairing request (`POST /fed/v1/peer/pair`, §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPeerPair {
    pub payload: PeerPairRequestPayload,
    pub signature_b64: String,
}

/// Unsigned peer pair acknowledgement payload signed under `"chobits/pair/v2"` (§3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPairAckPayload {
    pub peer_site_id: String,
    pub site_id: String,
    pub site_uuid: Uuid,
    pub endpoint: String,
    pub public_key_b64: String,
    #[serde(default)]
    pub spiffe_id: Option<String>,
    #[serde(default)]
    pub trust_domain: Option<String>,
    pub pair_nonce: Uuid,
    pub approved: bool,
    #[serde(default)]
    pub responder_entry: Option<SiteDirectoryEntry>,
}

/// Signed peer pair acknowledgement (`POST /fed/v1/peer/pair/ack`, §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPeerPairAck {
    pub payload: PeerPairAckPayload,
    pub signature_b64: String,
}

/// Normalized model entry discovered from a live worker harness (`model/list`, `omp models --json`, `agy models`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessModelSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning_efforts: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_reasoning_effort: Option<String>,
}

/// Unsigned peer worker account slot sync payload signed under `"chobits/slot-sync/v2"`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerSlotSyncPayload {
    pub version: u32,
    pub action_id: Uuid,
    pub origin_site: String,
    pub target_site: String,
    pub slot_id: String,
    pub action: String,
    pub worker_address: String,
    pub harness: String,
    pub owner_address: String,
    pub custodian_address: String,
    pub label: String,
    pub health: String,
    pub remaining_pct: f64,
    #[serde(default)]
    pub reset_at: Option<String>,
    #[serde(default)]
    pub quota_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<HarnessModelSpec>,
    pub issued_at: DateTime<Utc>,
}

/// Signed peer worker account slot sync (`POST /fed/v1/peer/worker-accounts/sync`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedPeerSlotSync {
    pub payload: PeerSlotSyncPayload,
    pub signature_b64: String,
}

/// Peer inbox envelope delivery payload (`POST /fed/v1/inbox`, §4.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInboxPayload {
    pub signed_envelope: SignedEnvelope,
    pub target_recipient: Address,
    pub delivery_role: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentUpload>,
}

/// Causal hold hash binding used on batch release confirmations (§4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldHashBinding {
    pub hold_id: Uuid,
    pub revision: u64,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
}

/// Summary of a causal/context ancestor hold surfaced in `409 Conflict` warnings (§4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AncestorHoldSummary {
    pub hold_id: Uuid,
    pub direction: String,
    pub origin_site: String,
    pub message_id: String,
    pub thread_id: Option<String>,
    pub triggered_by_seq: Option<u64>,
    pub sender: Address,
    pub revision: u64,
    pub content_hash: String,
    pub recipients_hash: String,
    pub attachments_hash: String,
    pub reason: String,
    pub payload_preview: String,
}

/// Conflict details payload for `unapproved_ancestor_holds` / `rejected_ancestor_holds` (§4.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AncestorHoldWarningDetails {
    pub code: String,
    pub requires_confirmation: bool,
    pub target_hold_id: Uuid,
    pub conversation_address: Address,
    pub ancestor_holds: Vec<AncestorHoldSummary>,
}

/// Reachability probe result for a destination Chobits site server (`/fed/v1/health`).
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

/// Authenticated actor calling the Chobits API.
#[derive(Debug, Clone)]
pub struct Actor {
    pub address: Address,
    pub is_human: bool,
    pub user_id: Option<Uuid>,
}

/// Standard HTTP error response envelope (`{ "error", "status", "details"? }`, §2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpErrorEnvelope {
    pub error: String,
    pub status: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

/// Domain errors mapped cleanly to HTTP status codes.
#[derive(Debug)]
pub enum FedError {
    BadRequest(String),
    Unauthorized(String),
    UnauthorizedWithDetails {
        message: String,
        details: Value,
    },
    Forbidden(String),
    ForbiddenWithDetails {
        message: String,
        details: Value,
    },
    NotFound(String),
    Gone(String),
    Conflict {
        message: String,
        details: Option<Value>,
    },
    PayloadTooLarge(String),
    Unavailable(String),
    Internal(anyhow::Error),
}

impl FedError {
    pub fn unauthorized_with_details(message: impl Into<String>, details: Value) -> Self {
        Self::UnauthorizedWithDetails {
            message: message.into(),
            details,
        }
    }

    pub fn forbidden_with_details(message: impl Into<String>, details: Value) -> Self {
        Self::ForbiddenWithDetails {
            message: message.into(),
            details,
        }
    }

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

    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::Unauthorized(_) | Self::UnauthorizedWithDetails { .. } => 401,
            Self::Forbidden(_) | Self::ForbiddenWithDetails { .. } => 403,
            Self::NotFound(_) => 404,
            Self::Gone(_) => 410,
            Self::Conflict { .. } => 409,
            Self::PayloadTooLarge(_) => 413,
            Self::Unavailable(_) => 503,
            Self::Internal(_) => 500,
        }
    }

    pub fn into_error_envelope(&self) -> HttpErrorEnvelope {
        let (error, details) = match self {
            Self::BadRequest(m)
            | Self::Unauthorized(m)
            | Self::Forbidden(m)
            | Self::NotFound(m)
            | Self::Gone(m)
            | Self::PayloadTooLarge(m)
            | Self::Unavailable(m) => (m.clone(), None),
            Self::Conflict { message, details } => (message.clone(), details.clone()),
            Self::UnauthorizedWithDetails { message, details }
            | Self::ForbiddenWithDetails { message, details } => {
                (message.clone(), Some(details.clone()))
            }
            Self::Internal(e) => (format!("{e:#}"), None),
        };
        HttpErrorEnvelope {
            error,
            status: self.status_code(),
            details,
        }
    }
}

impl fmt::Display for FedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadRequest(m) => write!(f, "bad request: {m}"),
            Self::Unauthorized(m)
            | Self::UnauthorizedWithDetails { message: m, .. } => write!(f, "unauthorized: {m}"),
            Self::Forbidden(m) | Self::ForbiddenWithDetails { message: m, .. } => {
                write!(f, "forbidden: {m}")
            }
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Gone(m) => write!(f, "gone: {m}"),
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
    fn v2_address_grammar_and_case_rules() {
        let u1 = Uuid::parse_str("7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap();
        let addr_upper = Address::with_id("Alice.Dev", &u1, "site-a").unwrap();
        let addr_lower: Address = "alice.dev@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
            .parse()
            .unwrap();
        // Display casing preserved on wire
        assert_eq!(
            addr_upper.as_canonical(),
            "Alice.Dev@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
        );
        // Case-insensitive Eq, Ord, Hash on <name>
        assert_eq!(addr_upper, addr_lower);
        let mut set = BTreeSet::new();
        set.insert(addr_upper.clone());
        assert!(set.contains(&addr_lower));
        let mut hset = std::collections::HashSet::new();
        hset.insert(addr_upper.clone());
        assert!(hset.contains(&addr_lower));

        // Bare worker resource
        let worker: Address = "codex@site-a".parse().unwrap();
        assert!(worker.is_worker_resource());
        assert!(!worker.is_account());
        assert_eq!(worker.id, None);

        // Reject invalid addresses
        assert!("bob@Site-A".parse::<Address>().is_err()); // uppercase site
        assert!("bob@site-a~not-a-uuid".parse::<Address>().is_err());
        assert!(
            "bob@site-a~7C9E6679-7425-40DE-944B-E07FC1F90AE7"
                .parse::<Address>()
                .is_err()
        ); // uppercase UUID
        assert!("bob~123@site-a".parse::<Address>().is_err()); // '~' in name
        assert!("bob@site-a~".parse::<Address>().is_err());
        assert!("@site-a".parse::<Address>().is_err());
        assert!("bob@".parse::<Address>().is_err());
        assert!("bob@site@a".parse::<Address>().is_err());
    }

    #[test]
    fn v2_acl_pattern_matching_prevents_name_reuse_spoofing() {
        let uid = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let alice = Address::with_id("Alice", &uid, "us-site-03").unwrap();
        let renamed = Address::with_id("AliceRenamed", &uid, "us-site-03").unwrap();
        let worker = Address::new("codex", "us-site-03").unwrap();

        assert!(alice.matches_acl_pattern("*"));
        assert!(worker.matches_acl_pattern("*"));
        assert!(worker.matches_acl_pattern("codex@us-site-03"));
        assert!(worker.matches_acl_pattern("CODEX@us-site-*"));
        assert!(!worker.matches_acl_pattern("codex@us-site-03~*"));

        // Bare <name>@<site> MUST NOT match account addresses
        assert!(!alice.matches_acl_pattern("alice@us-site-03"));
        assert!(!alice.matches_acl_pattern("*@us-site-03"));

        // Explicit ~* matches accounts by case-insensitive <name>
        assert!(alice.matches_acl_pattern("alice@us-site-03~*"));
        assert!(alice.matches_acl_pattern("*@us-site-*~*"));
        assert!(!renamed.matches_acl_pattern("alice@us-site-03~*"));

        // Concrete UUID pins permanently to (site, id), surviving <name> renames
        assert!(alice.matches_acl_pattern("alice@us-site-03~11111111-2222-4333-8444-555555555555"));
        assert!(renamed.matches_acl_pattern("alice@us-site-03~11111111-2222-4333-8444-555555555555"));
        assert!(!alice.matches_acl_pattern("alice@us-site-03~99999999-2222-4333-8444-555555555555"));
    }

    #[test]
    fn derive_uuid_v8_singletons_are_rfc9562_v8() {
        let pk = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let site_u = derive_site_uuid(pk);
        let del_u = derive_deleted_uuid(pk);
        assert_eq!(site_u.get_version_num(), 8);
        assert_eq!(del_u.get_version_num(), 8);
        assert_ne!(site_u, del_u);
        assert_eq!(site_u, derive_site_uuid(pk));
        assert!(is_valid_lowercase_uuid(&site_u.hyphenated().to_string()));
    }

    #[test]
    fn envelope_v2_explicit_fields_and_validation() {
        let u1 = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let u2 = Uuid::parse_str("22222222-3333-4444-8555-666666666666").unwrap();
        let u3 = Uuid::parse_str("33333333-4444-4555-8666-777777777777").unwrap();
        let from = Address::with_id("planner", &u1, "site-a").unwrap();
        let to_agent = Address::with_id("review", &u2, "site-b").unwrap();
        let cc_human = Address::with_id("alice", &u3, "site-a").unwrap();

        let env = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: "site-a".into(),
            message_id: "m1".into(),
            from: from.clone(),
            to: vec![to_agent.clone()],
            cc: vec![cc_human.clone()],
            in_reply_to: None,
            references: vec![],
            issued_at: Utc::now(),
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload: Payload::default(),
            attachments: vec![],
            sponsored_by: None,
            invoked_by: None,
        };
        env.validate().unwrap();

        let json_val = serde_json::to_value(&env).unwrap();
        let obj = json_val.as_object().unwrap();
        assert_eq!(obj.len(), 15);
        assert!(obj.get("in_reply_to").is_some_and(Value::is_null));
        assert!(obj.get("expires_at").is_some_and(Value::is_null));
        assert!(obj.get("sponsored_by").is_some_and(Value::is_null));
        assert!(obj.get("invoked_by").is_some_and(Value::is_null));
        let p_obj = obj["payload"].as_object().unwrap();
        assert_eq!(p_obj.len(), 7);
        assert!(p_obj.get("model").is_some_and(Value::is_null));
        assert!(p_obj.get("metadata").is_some_and(|v| v == &Value::Object(Map::new())));

        // Reply-all removes responder and target_address by (site, id) even across renames
        let renamed_reviewer = Address::with_id("review-renamed", &u2, "site-b").unwrap();
        let (r_to, r_cc) = env.reply_all_recipients(&renamed_reviewer, Some(&to_agent));
        assert_eq!(r_to, vec![from]);
        assert_eq!(r_cc, vec![cc_human]);
    }

    #[test]
    fn checkpoint_request_tagged_union_roundtrips() {
        let req = CheckpointRequest::Running {
            checkpoint_seq: 0,
            lease_seconds: 30,
            acked_steer_seq: 0,
            session_id: "".into(),
            raw_frames: vec![],
            status_events: vec![],
            usage: None,
        };
        let v = serde_json::to_value(&req).unwrap();
        assert_eq!(v["state"], "running");
        assert!(v.get("usage").is_none());
        let parsed: CheckpointRequest = serde_json::from_value(v).unwrap();
        assert_eq!(parsed, req);

        let term = CheckpointRequest::Completed {
            checkpoint_seq: 2,
            acked_steer_seq: 1,
            harness_binding: HarnessBinding {
                session_id: "sid-1".into(),
                harness: "codex".into(),
                worker_id: "chobits-codex".into(),
                permission: "full-access".into(),
            },
            raw_frames: vec!["{}".into()],
            status_events: vec![],
            usage: Some(WorkerRunUsage {
                input_tokens: Some(1200),
                cached_input_tokens: Some(800),
                output_tokens: Some(150),
                reasoning_tokens: Some(40),
                context_used_tokens: Some(2000),
                context_limit_tokens: Some(200_000),
                cost_micros_usd: Some(12_345),
            }),
            final_text: "done".into(),
            summary: "done".into(),
        };
        let tv = serde_json::to_value(&term).unwrap();
        assert_eq!(tv["state"], "completed");
        assert_eq!(tv["usage"]["inputTokens"], 1200);
        assert_eq!(tv["usage"]["costMicrosUsd"], 12_345);
        let t_parsed: CheckpointRequest = serde_json::from_value(tv).unwrap();
        assert_eq!(t_parsed, term);
    }
}
