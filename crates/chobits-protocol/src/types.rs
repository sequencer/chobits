//! Core domain types for Chobits v3 (`docs/architecture.md`, `docs/server-spec.md`, `docs/worker-spec.md`).

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;
use uuid::Uuid;

/// For PATCH fields, distinguish an absent key from an explicit JSON null.
pub fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Current version of the Chobits v3 federation thread protocol.
pub const PROTOCOL_VERSION: u32 = 3;

pub const PERM_READ_ONLY: &str = "read-only";
pub const PERM_WORKSPACE_WRITE: &str = "workspace-write";
pub const PERM_FULL_ACCESS: &str = "full-access";

/// Canonical RFC 9562 lowercase hyphenated UUID validator.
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
/// Restricted strictly to site singleton (`chobits/site/v1`) and deleted sentinel (`chobits/id/v1`).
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

/// Derive the permanent `site_uuid` singleton for a site (`chobits/site/v1`).
pub fn derive_site_uuid(site_pubkey_b64: &str) -> Uuid {
    derive_uuid_v8("chobits/site/v1", site_pubkey_b64, &[])
}

/// Derive the permanent `deleted@<site>~<deleted_uuid>` sentinel UUIDv8 (`chobits/id/v1`).
pub fn derive_deleted_uuid(site_pubkey_b64: &str) -> Uuid {
    derive_uuid_v8("chobits/id/v1", site_pubkey_b64, &["system", "deleted"])
}

/// Construct the canonical `deleted@<site>~<deleted_uuid>` sentinel address.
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
pub fn normalize_permission_or_default(
    raw: Option<&str>,
    default: &'static str,
) -> FedResult<&'static str> {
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

/// Canonical Chobits identity address (§1.2):
/// - Account form (humans, agents, deleted sentinel): `<name>@<site>~<id>`
/// - Non-account Worker Resource form: `<harness>@<site>` (`id == None`).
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
    pub fn new(name: impl Into<String>, site: impl Into<String>) -> anyhow::Result<Self> {
        Self::from_parts(name, site, None)
    }

    pub fn with_id(name: &str, id: &Uuid, site: &str) -> anyhow::Result<Self> {
        Self::from_parts(name, site, Some(id.hyphenated().to_string()))
    }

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

    pub fn validate_name(name: &str) -> anyhow::Result<()> {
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

    pub fn validate_site(site: &str) -> anyhow::Result<()> {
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

    pub fn short_name(&self) -> &str {
        &self.name
    }

    pub fn discriminator_id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    pub fn id_uuid(&self) -> Option<Uuid> {
        self.id.as_deref().and_then(|s| Uuid::parse_str(s).ok())
    }

    pub fn is_account(&self) -> bool {
        self.id.is_some()
    }

    pub fn is_worker_resource(&self) -> bool {
        self.id.is_none()
    }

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

    /// Match this address against a v3 ACL pattern (`server-spec.md` §1.2).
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

        *self_id == pat_id.to_ascii_lowercase()
    }

    pub fn matches_pattern(&self, pattern: &str) -> bool {
        self.matches_acl_pattern(pattern)
    }

    pub fn as_canonical(&self) -> String {
        match &self.id {
            Some(id) => format!("{}@{}~{}", self.name, self.site, id),
            None => format!("{}@{}", self.name, self.site),
        }
    }
}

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

/// Canonical globally unique thread identifier: `(home_site, thread_id)` (`server-spec.md` §1.1).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct ThreadRef {
    pub home_site: String,
    pub thread_id: String,
}

impl ThreadRef {
    pub fn new(home_site: impl Into<String>, thread_id: impl Into<String>) -> anyhow::Result<Self> {
        let home_site = home_site.into();
        let thread_id = thread_id.into();
        Address::validate_site(&home_site)?;
        anyhow::ensure!(
            !thread_id.trim().is_empty() && !thread_id.contains('/'),
            "Invalid thread_id: {thread_id:?}"
        );
        Ok(Self {
            home_site,
            thread_id,
        })
    }

    pub fn uri(&self, post_seq: Option<u64>) -> String {
        let mut enc = String::with_capacity(self.thread_id.len());
        for b in self.thread_id.bytes() {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
                enc.push(b as char);
            } else {
                enc.push_str(&format!("%{b:02X}"));
            }
        }
        match post_seq {
            Some(seq) => format!("chobits-thread://{}/{}#post-{seq}", self.home_site, enc),
            None => format!("chobits-thread://{}/{}", self.home_site, enc),
        }
    }

    pub fn parse_uri(raw: &str) -> Option<(Self, Option<u64>)> {
        let rest = raw.trim().strip_prefix("chobits-thread://")?;
        let (path, frag) = match rest.split_once('#') {
            Some((p, f)) => (p, Some(f)),
            None => (rest, None),
        };
        let (home_site, encoded_tid) = path.split_once('/')?;
        if encoded_tid.is_empty() || encoded_tid.contains('/') {
            return None;
        }
        let thread_id = percent_decode(encoded_tid);
        let tref = Self::new(home_site, thread_id).ok()?;
        let post_seq = frag.and_then(|f| f.strip_prefix("post-")?.parse::<u64>().ok());
        Some((tref, post_seq))
    }
}

fn percent_decode(raw: &str) -> String {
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

impl fmt::Display for ThreadRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.home_site, self.thread_id)
    }
}

/// Cumulative thread membership roles (`server-spec.md` §3.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadRole {
    Read,
    Talk,
    Admin,
    Creator,
}

impl ThreadRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Talk => "talk",
            Self::Admin => "admin",
            Self::Creator => "creator",
        }
    }

    pub fn can_read(&self) -> bool {
        true
    }

    pub fn can_talk(&self) -> bool {
        matches!(self, Self::Talk | Self::Admin | Self::Creator)
    }

    pub fn can_admin(&self) -> bool {
        matches!(self, Self::Admin | Self::Creator)
    }
}

impl FromStr for ThreadRole {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "read" => Ok(Self::Read),
            "talk" => Ok(Self::Talk),
            "admin" => Ok(Self::Admin),
            "creator" => Ok(Self::Creator),
            other => anyhow::bail!("Unknown thread role '{other}'"),
        }
    }
}

/// Kind of participant or published resource in directory metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResourceKind {
    Human,
    Agent,
    Service,
}

impl ResourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Service => "service",
        }
    }
}

impl FromStr for ResourceKind {
    type Err = anyhow::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "human" => Ok(Self::Human),
            "agent" => Ok(Self::Agent),
            "service" => Ok(Self::Service),
            other => anyhow::bail!("Unknown resource kind: {other}"),
        }
    }
}

/// Artifact manifest attached to a post (`server-spec.md` §7.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentManifest {
    pub name: String,
    pub media_type: String,
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_count: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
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

/// Turn trigger payload carried in `InputSnapshot` (`worker-spec.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    pub text: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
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
            metadata: default_empty_object(),
        }
    }
}

/// Signed v3 peer thread operation payload (`server-spec.md` §4.2, signed with `chobits/thread/v3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadOpPayload {
    pub version: u32,
    pub operation_id: Uuid,
    pub origin_site: String,
    pub destination_site: String,
    pub thread: ThreadRef,
    pub actor: Option<Address>,
    pub membership_id: Option<Uuid>,
    pub kind: String,
    pub issued_at: DateTime<Utc>,
    pub body: Value,
}

impl ThreadOpPayload {
    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.version == PROTOCOL_VERSION,
            "Unsupported thread protocol version: {} (expected {PROTOCOL_VERSION})",
            self.version
        );
        Address::validate_site(&self.origin_site)?;
        Address::validate_site(&self.destination_site)?;
        Address::validate_site(&self.thread.home_site)?;
        anyhow::ensure!(
            !self.thread.thread_id.trim().is_empty(),
            "Empty thread.thread_id"
        );
        anyhow::ensure!(!self.kind.trim().is_empty(), "Empty operation kind");
        if let Some(ref actor) = self.actor {
            anyhow::ensure!(
                actor.is_account(),
                "Operation actor must be an account (<name>@<site>~<id>): {actor}"
            );
            anyhow::ensure!(
                actor.site == self.origin_site,
                "Actor site '{}' does not match origin_site '{}'",
                actor.site,
                self.origin_site
            );
        }
        Ok(())
    }
}

/// Signed wrapper for peer thread operations: `{payload, signature_b64}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedThreadOp {
    pub payload: ThreadOpPayload,
    pub signature_b64: String,
}

/// Signed v3 peer thread receipt payload (`server-spec.md` §4.2, signed with `chobits/thread-receipt/v3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadReceiptPayload {
    pub version: u32,
    pub operation_id: Uuid,
    pub origin_site: String,
    pub destination_site: String,
    pub request_hash: String,
    pub status: String,
    pub revision: Option<u64>,
    pub result: Value,
}

/// Signed wrapper for peer thread receipts: `{payload, signature_b64}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedThreadReceipt {
    pub payload: ThreadReceiptPayload,
    pub signature_b64: String,
}

/// Atomic state effect within a committed thread revision (`server-spec.md` §4.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionEffect {
    pub collection: String,
    pub key: String,
    pub value: Value,
}

/// Committed thread revision with contiguous `revision` number and ordered effects.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionChange {
    pub revision: u64,
    pub committed_at: DateTime<Utc>,
    pub effects: Vec<RevisionEffect>,
}

/// Concrete 4-field agent-to-harness binding (`worker-spec.md` §4.2).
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

/// Persisted per local `worker_address` policy version tracking (`server-spec.md` §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerPolicyState {
    pub worker_address: Address,
    pub config_fingerprint: String,
    pub permission_policy_version: u64,
    pub permission_updated_at: DateTime<Utc>,
}

/// Authorization provenance captured on wakes and turns (`worker-spec.md` §3.1).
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

/// Access control rule attached to a local Agent or Worker Resource (`server-spec.md` §6.1).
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

/// Decision produced by `evaluate_policy_rule`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub enum AgentAccessDecision {
    Allow {
        sponsor: Option<Address>,
    },
    Hold {
        reason: String,
        approvers: Vec<String>,
    },
    Reject {
        reason: String,
    },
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

/// Bounded unseen thread post delivered inside `InputSnapshot.thread_context` (`worker-spec.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadContextPost {
    pub seq: u64,
    pub author: Address,
    pub in_reply_to: Option<u64>,
    pub body: String,
    #[serde(default)]
    pub fused_source_seqs: Vec<u64>,
    pub attachments: Vec<AttachmentManifest>,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub edit_seq: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<DateTime<Utc>>,
}

fn is_zero_u64(v: &u64) -> bool {
    *v == 0
}

/// Append-only post edit delta for an already-consumed post delivered inside `InputSnapshot.post_edits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadContextPostEdit {
    pub post_seq: u64,
    pub edit_seq: u64,
    pub editor: Address,
    pub body: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentManifest>,
    pub created_at: DateTime<Utc>,
}

/// Authoritative v3 input snapshot frozen on an admitted Turn (`worker-spec.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputSnapshot {
    pub revision: u64,
    pub from: Address,
    pub participants: Vec<Address>,
    pub payload: Payload,
    pub attachments: Vec<AttachmentManifest>,
    pub thread_context: Vec<ThreadContextPost>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_edits: Vec<ThreadContextPostEdit>,
    pub omitted_thread_context_count: u64,
    pub unseen_agreement_seqs: Vec<u64>,
    pub permission_auth: PermissionAuthorization,
    pub session_recovery_count: u32,
}

/// Worker turn claim request (`POST /worker/v1/claim`, all 6 fields required).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimTurnRequest {
    pub worker_id: String,
    pub worker_instance_id: Uuid,
    pub harness: String,
    pub supports_steer: bool,
    pub lease_seconds: i64,
    pub wait_ms: u64,
}

/// Worker claimed turn response (`200 ClaimedTurn`, exact v3 contract in `worker-spec.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClaimedTurn {
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub conversation_address: Address,
    pub workspace_id: Uuid,
    pub thread: ThreadRef,
    pub wake_id: Uuid,
    pub input_snapshot: InputSnapshot,
    pub harness_binding: HarnessBinding,
    pub agent_token: String,
    pub lease_expires_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_slot_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub secret_leases: std::collections::BTreeMap<String, String>,
}

/// Working-status event emitted by workers and rendered by Studio UI.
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
    #[serde(
        default,
        alias = "duration_ms",
        skip_serializing_if = "Option::is_none"
    )]
    pub duration_ms: Option<u64>,
}

/// Per-tool call/byte telemetry accumulated by a worker adapter during a turn.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerToolUsage {
    pub name: String,
    pub calls: u64,
    #[serde(default)]
    pub call_bytes: u64,
    #[serde(default)]
    pub result_bytes: u64,
}

/// Usage/cost telemetry reported by a harness worker on checkpoints.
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_micros_usd: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_usage: Option<Vec<WorkerToolUsage>>,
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
            && self.tool_usage.as_ref().is_none_or(Vec::is_empty)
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
        if let Some(ref tools) = next.tool_usage
            && !tools.is_empty()
        {
            self.tool_usage = Some(tools.clone());
        }
    }
}

/// Tagged-union worker checkpoint request (`worker-spec.md` §3.2).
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

/// Live steering directive referencing a committed post in the thread (`worker-spec.md` §3.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnSteerDirective {
    pub steer_seq: u64,
    pub id: Uuid,
    pub post_seq: u64,
    pub instruction: String,
    pub requested_by: String,
    pub created_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_snapshot: Option<InputSnapshot>,
}

/// Worker checkpoint response (`worker-spec.md` §3.2).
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

/// Static host/site capability summary advertised during pairing and discovery.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteFeatures {
    pub os: Option<String>,
    pub arch: Option<String>,
    pub hostname: Option<String>,
    pub cpu_cores: Option<usize>,
    pub memory_gb: Option<u64>,
    pub harnesses: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub babylon_origin: Option<String>,
}

impl SiteFeatures {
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
            protocol_version: overrides.protocol_version.or(self.protocol_version),
            babylon_origin: self.babylon_origin.clone(),
        }
    }
}

/// Site profile metadata exchanged during pairing and stored in `peer_sites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteProfile {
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

/// Unsigned peer pair request payload signed under `"chobits/pair/v2"` (`server-spec.md` §2.2-2.3).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPairRequestPayload {
    pub issued_at: DateTime<Utc>,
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPeerPair {
    pub payload: PeerPairRequestPayload,
    pub signature_b64: String,
}

/// Unsigned peer pair acknowledgement payload signed under `"chobits/pair/v2"`.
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
    pub responder_entry: Option<SiteProfile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedPeerPairAck {
    pub payload: PeerPairAckPayload,
    pub signature_b64: String,
}

/// Normalized model entry discovered from a live worker harness (`server-spec.md` §5.2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessModelSpec {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default)]
    pub is_default: bool,
    // The catalog distinguishes no selectable effort ([]) and no default (null).
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    #[serde(default)]
    pub default_reasoning_effort: Option<String>,
}

/// Latest Linux host and workspace filesystem usage reported by a worker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerResources {
    pub cpu_usage_pct: u8,
    pub memory_usage_pct: u8,
    pub memory_available_bytes: u64,
    pub disk_usage_pct: u8,
    pub disk_available_bytes: u64,
    pub sampled_at: DateTime<Utc>,
}

impl WorkerResources {
    pub fn valid_percentages(&self) -> bool {
        self.cpu_usage_pct <= 100 && self.memory_usage_pct <= 100 && self.disk_usage_pct <= 100
    }
}

// Consume the entire optional field before decoding it. Bad telemetry must
// never discard a peer's catalog. Direct worker reports still decode strictly.
fn catalog_resources<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<WorkerResources>, D::Error> {
    let value = Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value)
        .ok()
        .filter(WorkerResources::valid_percentages))
}

/// Worker catalog entry returned by `GET /agent/v1/workers` (`server-spec.md` §5.2, `worker-spec.md` §4.5).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerCatalogEntry {
    #[serde(default, deserialize_with = "catalog_resources", skip_serializing_if = "Option::is_none")]
    pub resources: Option<WorkerResources>,
    pub address: String,
    pub site: String,
    pub harness: String,
    pub status: String,
    pub models_loading: bool,
    pub permission: String,
    pub allowed_permissions: Vec<String>,
    pub default_model: Option<String>,
    pub models: Vec<HarnessModelSpec>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaGroup {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub model_prefixes: Vec<String>,
    pub name: String,
    pub window: String,
    pub remaining_pct: f64,
    #[serde(default)]
    pub reset_at: Option<String>,
}

/// Unsigned peer worker account slot sync payload signed under `"chobits/slot-sync/v3"`.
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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quota_groups: Vec<QuotaGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<HarnessModelSpec>,
    pub issued_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SignedPeerSlotSync {
    pub payload: PeerSlotSyncPayload,
    pub signature_b64: String,
}

/// Hold hash binding used on batch release confirmations (`server-spec.md` §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HoldHashBinding {
    pub hold_id: Uuid,
    pub wake_id: Uuid,
    pub authorized_input_hash: String,
    pub permission_ceiling: String,
}

/// Related pending execution hold summary surfaced in `409 Conflict` warnings (`server-spec.md` §6.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatedHoldSummary {
    pub hold_id: Uuid,
    pub wake_id: Uuid,
    pub thread: ThreadRef,
    pub trigger_post_seq: Option<u64>,
    pub requester: Address,
    pub target_address: Address,
    pub authorized_input_hash: String,
    pub permission_ceiling: String,
    pub reason: String,
    pub payload_preview: String,
}

/// Conflict details payload for related execution hold confirmations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelatedHoldWarningDetails {
    pub code: String,
    pub requires_confirmation: bool,
    pub target_hold_id: Uuid,
    pub target_address: Address,
    pub related_holds: Vec<RelatedHoldSummary>,
}

/// Reachability probe result for a destination Chobits site server.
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

/// Local or peer-delegated resource record returned by `discover(query)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteResource {
    pub address: Address,
    pub site_id: String,
    pub kind: ResourceKind,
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

/// Standard HTTP error response envelope (`{ "error", "status", "details"? }`, `server-spec.md` §2.1).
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
    BadRequestWithDetails {
        message: String,
        details: Value,
    },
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
    UnavailableWithDetails {
        message: String,
        details: Value,
    },
    Internal(anyhow::Error),
}

impl FedError {
    pub fn bad_request_with_details(message: impl Into<String>, details: Value) -> Self {
        Self::BadRequestWithDetails {
            message: message.into(),
            details,
        }
    }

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

    pub fn unavailable_with_details(message: impl Into<String>, details: Value) -> Self {
        Self::UnavailableWithDetails {
            message: message.into(),
            details,
        }
    }

    pub fn babylon_unavailable(message: impl Into<String>) -> Self {
        Self::with_code(503, "babylon_unavailable", message, None)
    }

    pub fn aigis_unavailable(message: impl Into<String>) -> Self {
        Self::with_code(503, "aigis_unavailable", message, None)
    }

    pub fn error_code(&self) -> Option<&str> {
        let details = match self {
            Self::BadRequestWithDetails { details, .. }
            | Self::UnauthorizedWithDetails { details, .. }
            | Self::ForbiddenWithDetails { details, .. }
            | Self::UnavailableWithDetails { details, .. } => Some(details),
            Self::Conflict { details, .. } => details.as_ref(),
            _ => None,
        };
        details.and_then(|d| d.get("code")).and_then(Value::as_str)
    }

    pub fn is_babylon_unavailable(&self) -> bool {
        self.error_code() == Some("babylon_unavailable")
    }

    pub fn is_aigis_unavailable(&self) -> bool {
        self.error_code() == Some("aigis_unavailable")
    }

    pub fn with_code(
        status: u16,
        code: &str,
        message: impl Into<String>,
        extra: Option<Map<String, Value>>,
    ) -> Self {
        let mut details = extra.unwrap_or_default();
        details.insert("code".into(), Value::String(code.to_owned()));
        let details = Value::Object(details);
        match status {
            400 => Self::bad_request_with_details(message, details),
            401 => Self::unauthorized_with_details(message, details),
            403 => Self::forbidden_with_details(message, details),
            409 => Self::conflict_with_details(message, details),
            503 => Self::unavailable_with_details(message, details),
            _ => Self::BadRequestWithDetails {
                message: message.into(),
                details,
            },
        }
    }

    pub fn status_code(&self) -> u16 {
        match self {
            Self::BadRequest(_) | Self::BadRequestWithDetails { .. } => 400,
            Self::Unauthorized(_) | Self::UnauthorizedWithDetails { .. } => 401,
            Self::Forbidden(_) | Self::ForbiddenWithDetails { .. } => 403,
            Self::NotFound(_) => 404,
            Self::Gone(_) => 410,
            Self::Conflict { .. } => 409,
            Self::PayloadTooLarge(_) => 413,
            Self::Unavailable(_) | Self::UnavailableWithDetails { .. } => 503,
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
            Self::BadRequestWithDetails { message, details }
            | Self::UnauthorizedWithDetails { message, details }
            | Self::ForbiddenWithDetails { message, details }
            | Self::UnavailableWithDetails { message, details } => {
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
            Self::BadRequest(m) | Self::BadRequestWithDetails { message: m, .. } => {
                write!(f, "bad request: {m}")
            }
            Self::Unauthorized(m) | Self::UnauthorizedWithDetails { message: m, .. } => {
                write!(f, "unauthorized: {m}")
            }
            Self::Forbidden(m) | Self::ForbiddenWithDetails { message: m, .. } => {
                write!(f, "forbidden: {m}")
            }
            Self::NotFound(m) => write!(f, "not found: {m}"),
            Self::Gone(m) => write!(f, "gone: {m}"),
            Self::Conflict { message, .. } => write!(f, "conflict: {message}"),
            Self::PayloadTooLarge(m) => write!(f, "payload too large: {m}"),
            Self::Unavailable(m) | Self::UnavailableWithDetails { message: m, .. } => {
                write!(f, "unavailable: {m}")
            }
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

#[cfg(feature = "sqlx-errors")]
impl From<sqlx_core::error::Error> for FedError {
    fn from(value: sqlx_core::error::Error) -> Self {
        Self::Internal(value.into())
    }
}

impl From<serde_json::Error> for FedError {
    fn from(value: serde_json::Error) -> Self {
        Self::BadRequest(format!("JSON error: {value}"))
    }
}

pub type FedResult<T> = Result<T, FedError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_tolerates_only_invalid_telemetry() {
        let worker = serde_json::json!({
            "address": "codex@peer", "site": "peer", "harness": "codex", "status": "online",
            "modelsLoading": false, "permission": "read-only", "allowedPermissions": ["read-only"],
            "models": [], "resources": {
                "cpuUsagePct": 42, "memoryUsagePct": 50, "diskUsagePct": 82,
                "memoryAvailableBytes": 1024, "diskAvailableBytes": 2048, "sampledAt": Utc::now()
            }
        });
        let mut rows = vec![worker.clone(), worker.clone(), worker];
        rows[1]["resources"].as_object_mut().unwrap().remove("sampledAt");
        rows[2]["resources"]["cpuUsagePct"] = Value::from(150);
        let decode = |rows: &[Value]| {
            serde_json::from_value::<Vec<WorkerCatalogEntry>>(Value::Array(rows.to_vec()))
        };
        let catalog = decode(&rows).unwrap();
        assert_eq!(catalog.len(), 3);
        assert_eq!(catalog[0].resources.as_ref().unwrap().cpu_usage_pct, 42);
        assert!(catalog[1].resources.is_none() && catalog[2].resources.is_none());
        rows[1]["address"] = Value::Null;
        assert!(decode(&rows).is_err());
    }

    #[test]
    fn v3_address_grammar_and_case_rules() {
        let u1 = Uuid::parse_str("7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap();
        let addr_upper = Address::with_id("Alice.Dev", &u1, "site-a").unwrap();
        let addr_lower: Address = "alice.dev@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
            .parse()
            .unwrap();
        assert_eq!(
            addr_upper.as_canonical(),
            "Alice.Dev@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
        );
        assert_eq!(addr_upper, addr_lower);
        let worker: Address = "codex@site-a".parse().unwrap();
        assert!(worker.is_worker_resource());
        assert!(!worker.is_account());
        assert!("bob@Site-A".parse::<Address>().is_err());
        assert!(
            "bob@site-a~7C9E6679-7425-40DE-944B-E07FC1F90AE7"
                .parse::<Address>()
                .is_err()
        );
    }

    #[test]
    fn thread_ref_uri_roundtrip() {
        let tref = ThreadRef::new("workstation", "th/bad");
        assert!(tref.is_err());
        let tref = ThreadRef::new("workstation", "th 42").unwrap();
        let uri = tref.uri(Some(17));
        assert_eq!(uri, "chobits-thread://workstation/th%2042#post-17");
        let (parsed, seq) = ThreadRef::parse_uri(&uri).unwrap();
        assert_eq!(parsed, tref);
        assert_eq!(seq, Some(17));
    }

    #[test]
    fn acl_pattern_matching_prevents_name_reuse_spoofing() {
        let uid = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let alice = Address::with_id("Alice", &uid, "us-site-03").unwrap();
        let renamed = Address::with_id("AliceRenamed", &uid, "us-site-03").unwrap();
        let worker = Address::new("codex", "us-site-03").unwrap();
        assert!(worker.matches_acl_pattern("codex@us-site-03"));
        assert!(!alice.matches_acl_pattern("alice@us-site-03"));
        assert!(alice.matches_acl_pattern("alice@us-site-03~*"));
        assert!(
            renamed.matches_acl_pattern("alice@us-site-03~11111111-2222-4333-8444-555555555555")
        );
    }

    #[test]
    fn derive_uuid_v8_singletons_are_rfc9562_v8() {
        let pk = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
        let site_u = derive_site_uuid(pk);
        let del_u = derive_deleted_uuid(pk);
        assert_eq!(site_u.get_version_num(), 8);
        assert_eq!(del_u.get_version_num(), 8);
        assert_ne!(site_u, del_u);
    }

    #[test]
    fn thread_op_v3_validates() {
        let u1 = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: "laptop".into(),
            destination_site: "workstation".into(),
            thread: ThreadRef::new("workstation", "th-42").unwrap(),
            actor: Some(Address::with_id("bo", &u1, "laptop").unwrap()),
            membership_id: Some(new_uuid_v4()),
            kind: "post".into(),
            issued_at: Utc::now(),
            body: serde_json::json!({"in_reply_to": 17, "text": "The test passed.", "attachments": []}),
        };
        op.validate().unwrap();
    }
}

use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
impl IntoResponse for FedError {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.status_code()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.into_error_envelope())).into_response()
    }
}
