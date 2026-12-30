//! Encrypted saved secrets and time-/use-bounded thread grants.
//! Draft lease IDs carry no authorization. A committed post establishes the
//! grant, and each retrieval checks the current thread and execution.

use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, ms_to_dt};
use crate::federation::types::{Actor, Address, FedError, FedResult, ThreadRef, new_uuid_v4_string};
use crate::federation::worker_api::AttemptTokenContext;
use aes_gcm::{
    Aes256Gcm, Key, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, bail};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use chrono::{DateTime, SecondsFormat, Utc};
use jiff::{Span, Timestamp, fmt::friendly::SpanParser, tz::TimeZone};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{ErrorKind, Write};
use std::path::Path;
use zeroize::Zeroizing;

pub const MAX_SECRET_NAME_LEN: usize = 64;
pub const MAX_SECRET_DESCRIPTION_CHARS: usize = 512;
pub const MAX_SECRET_VALUE_BYTES: usize = 65_536;
pub const MAX_SECRET_LEASE_BATCH: usize = 32;
pub const MAX_SECRET_LEASE_USES: i64 = 10_000;
/// Upper bound on lease TTL (10 years) so timestamps remain well within RFC 3339 / SQLite bounds.
const MAX_LEASE_TTL_MS: i64 = 10 * 366 * 24 * 60 * 60 * 1000;

/// Site-local 256-bit AES-GCM key protecting user secrets at rest in SQLite.
pub struct SiteSecretsKey {
    raw: Zeroizing<[u8; 32]>,
}

impl SiteSecretsKey {
    /// Generate an ephemeral 256-bit key in memory (for `:memory:` tests without a key path).
    pub fn generate() -> Self {
        let mut key = Zeroizing::new([0u8; 32]);
        rand::fill(&mut key[..]);
        Self { raw: key }
    }

    /// Parse a 256-bit key from standard/URL-safe base64 (32 decoded bytes) or 64-char hex.
    pub fn from_encoded(encoded: &str) -> Result<Self> {
        let trimmed = encoded.trim();
        anyhow::ensure!(!trimmed.is_empty(), "Site secrets key must not be empty");
        let decoded = Zeroizing::new(if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
            hex::decode(trimmed).context("Invalid hex site secrets key")?
        } else {
            STANDARD
                .decode(trimmed)
                .or_else(|_| URL_SAFE_NO_PAD.decode(trimmed.trim_end_matches('=')))
                .context("Invalid base64 site secrets key")?
        });
        if decoded.len() != 32 {
            bail!(
                "Site secrets key must decode to 32 bytes (got {} bytes)",
                decoded.len()
            );
        }
        let mut raw = Zeroizing::new([0u8; 32]);
        raw.copy_from_slice(&decoded);
        Ok(Self { raw })
    }

    /// Load an existing 32-byte key (`0600`), or atomically create and persist one on first startup.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let read_key = || std::fs::read_to_string(path).map(Zeroizing::new);
        match read_key() {
            Ok(encoded) => return Self::from_encoded(&encoded),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err)
                    .with_context(|| format!("Reading site secrets key {}", path.display()));
            }
        }

        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .with_context(|| format!("Creating credentials directory {}", parent.display()))?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating credentials directory {}", parent.display()))?;

        let generated = Self::generate();
        let encoded = Zeroizing::new(STANDARD.encode(&*generated.raw));
        let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tmp.as_file()
                .set_permissions(std::fs::Permissions::from_mode(0o600))?;
        }
        tmp.write_all(encoded.as_bytes())?;
        tmp.as_file().sync_all()?;
        match tmp.persist_noclobber(path) {
            Ok(_) => Ok(generated),
            Err(err) if err.error.kind() == ErrorKind::AlreadyExists => {
                Self::from_encoded(&read_key()?)
            }
            Err(err) => Err(err.error.into()),
        }
    }

    fn cipher(&self) -> Aes256Gcm {
        let key = Key::<Aes256Gcm>::try_from(&self.raw[..]).expect("32-byte AES-256 key");
        Aes256Gcm::new(&key)
    }

    pub fn encrypt(&self, plaintext: &[u8], aad: &[u8]) -> Result<(String, String)> {
        let mut nonce_bytes = [0u8; 12];
        rand::fill(&mut nonce_bytes);
        let nonce = Nonce::try_from(&nonce_bytes[..]).expect("12-byte AES-GCM nonce");
        let ciphertext = self
            .cipher()
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("AES-256-GCM encryption failed"))?;
        Ok((STANDARD.encode(ciphertext), STANDARD.encode(nonce_bytes)))
    }

    pub fn decrypt(
        &self,
        ciphertext_b64: &str,
        nonce_b64: &str,
        aad: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>> {
        let ciphertext = STANDARD
            .decode(ciphertext_b64.trim())
            .context("Invalid secret ciphertext encoding")?;
        let nonce_raw = STANDARD
            .decode(nonce_b64.trim())
            .context("Invalid secret nonce encoding")?;
        if nonce_raw.len() != 12 {
            bail!("Invalid AES-GCM nonce length {}", nonce_raw.len());
        }
        let nonce = Nonce::try_from(nonce_raw.as_slice()).expect("12-byte AES-GCM nonce");
        let plaintext = self
            .cipher()
            .decrypt(
                &nonce,
                Payload {
                    msg: &ciphertext,
                    aad,
                },
            )
            .map_err(|_| anyhow::anyhow!("Secret decryption failed (key mismatch or tampered row)"))?;
        Ok(Zeroizing::new(plaintext))
    }
}

pub(super) fn secret_aad(site_id: &str, secret_id: &str, owner_address: &str) -> Vec<u8> {
    format!("chobits/secret/v1\0{site_id}\0{secret_id}\0{owner_address}").into_bytes()
}

/// Validate a secret identifier (`[A-Za-z_][A-Za-z0-9_]*`, 1..=64 ASCII chars).
pub fn validate_secret_name(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_SECRET_NAME_LEN {
        return Err(FedError::BadRequest(format!(
            "Secret name must be 1..={MAX_SECRET_NAME_LEN} characters"
        )));
    }
    let mut bytes = trimmed.bytes();
    let first = bytes.next().unwrap();
    if !(first.is_ascii_alphabetic() || first == b'_')
        || !bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(FedError::BadRequest(
            "Invalid secret name. Use [A-Za-z_][A-Za-z0-9_]* (e.g. GITEA_TOKEN)".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

fn validate_secret_description(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_SECRET_DESCRIPTION_CHARS {
        return Err(FedError::BadRequest(format!(
            "Secret description exceeds {MAX_SECRET_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(trimmed.to_owned())
}

fn validate_secret_value(raw: &str) -> FedResult<()> {
    if raw.trim().is_empty() {
        return Err(FedError::BadRequest(
            "Secret value must not be empty".into(),
        ));
    }
    if raw.len() > MAX_SECRET_VALUE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "Secret value exceeds {MAX_SECRET_VALUE_BYTES} bytes"
        )));
    }
    Ok(())
}

/// Parse a friendly lease TTL string (where `m` = minutes and `mo` = months, e.g. `15m`, `1h`,
/// `1d`, `1w`, `1mo1w1d1h30m`) using `jiff::fmt::friendly::SpanParser` and compute `expires_at_ms`.
pub fn parse_lease_ttl_expires_ms(raw_ttl: &str, now_ms: i64) -> FedResult<(String, i64)> {
    let trimmed = raw_ttl.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Lease duration (ttl) must not be empty (e.g. '15m', '1h', '1d', '1w', '1mo')".into(),
        ));
    }
    if trimmed.len() > 64 {
        return Err(FedError::BadRequest(
            "Lease duration string exceeds 64 characters".into(),
        ));
    }
    static PARSER: SpanParser = SpanParser::new();
    let span: Span = PARSER.parse_span(trimmed).map_err(|e| {
        FedError::BadRequest(format!(
            "Invalid lease duration '{trimmed}' (use units like 1mo, 1w, 1d, 1h, 15m, 30s; note 'm' is minutes and 'mo' is months): {e}"
        ))
    })?;
    if !span.is_positive() {
        return Err(FedError::BadRequest(
            "Lease duration must be strictly positive".into(),
        ));
    }
    let base = Timestamp::from_millisecond(now_ms)
        .map_err(|e| FedError::Internal(anyhow::anyhow!("Invalid current timestamp: {e}")))?
        .to_zoned_datetime(TimeZone::UTC);
    let expires = base.checked_add(span).map_err(|e| {
        FedError::BadRequest(format!("Lease duration '{trimmed}' is out of range: {e}"))
    })?;
    let expires_ms = expires.timestamp().as_millisecond();
    if expires_ms <= now_ms {
        return Err(FedError::BadRequest(
            "Lease duration must be at least 1 millisecond".into(),
        ));
    }
    if expires_ms.saturating_sub(now_ms) > MAX_LEASE_TTL_MS {
        return Err(FedError::BadRequest(
            "Lease duration cannot exceed 10 years".into(),
        ));
    }
    Ok((trimmed.to_owned(), expires_ms))
}

fn fmt_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSecretDto {
    pub version: i64,
    pub id: String,
    pub owner_address: String,
    pub name: String,
    pub description: String,
    pub needs_update: bool,
    pub active_lease_count: i64,
    pub total_lease_count: i64,
    pub total_access_count: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_accessed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ThreadSecretGrantDto {
    pub secret_version: i64,
    // The owner-only handle is explicitly added at the Studio boundary.
    #[serde(skip)]
    pub id: String,
    pub secret_name: String,
    pub owner_address: String,
    pub site_id: String,
    pub home_site: String,
    pub thread_id: String,
    pub post_seq: i64,
    pub granted_at: String,
    pub expires_at: String,
    pub used_count: i64,
    pub max_uses: i64,
    pub allowed_sites: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretLeaseDto {
    pub secret_version: i64,
    pub allowed_sites: Vec<String>,
    pub home_site: Option<String>,
    pub thread_id: Option<String>,
    pub post_seq: Option<i64>,
    pub granted_at: Option<String>,
    pub id: String,
    pub secret_id: String,
    pub secret_name: String,
    pub ttl_spec: String,
    pub max_uses: i64,
    pub used_count: i64,
    pub expires_at: String,
    pub revoked: bool,
    pub status: String,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAccessLogDto {
    pub home_site: Option<String>,
    pub thread_id: Option<String>,
    pub post_seq: Option<i64>,
    pub site_id: String,
    pub requester_address: Option<String>,
    pub id: String,
    pub secret_id: String,
    pub lease_id: String,
    pub accessed_at: String,
    pub source_ip: String,
    pub worker_id: String,
    pub harness: String,
    pub agent_address: String,
    pub turn_id: String,
    pub attempt_id: String,
    pub user_agent: String,
    pub lease_used_count: i64,
    pub lease_max_uses: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAuditEventDto {
    pub id: String,
    pub kind: String,
    pub at: String,
    pub outcome: String,
    pub secret_id: String,
    pub secret_name: String,
    pub secret_version: Option<i64>,
    pub lease_id: Option<String>,
    pub owner_address: String,
    pub actor_address: Option<String>,
    pub site_id: String,
    pub home_site: Option<String>,
    pub thread_id: Option<String>,
    pub post_seq: Option<i64>,
    pub allowed_sites: Vec<String>,
    pub previous_allowed_sites: Vec<String>,
    pub executing_site: Option<String>,
    pub turn_id: Option<String>,
    pub attempt_id: Option<String>,
    pub turn_initiator: Option<String>,
    pub steering_participants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SecretAccessDetailDto {
    pub events: Vec<SecretAuditEventDto>,
    pub secret_id: String,
    pub leases: Vec<SecretLeaseDto>,
    pub accesses: Vec<SecretAccessLogDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateUserSecretReq {
    pub name: String,
    #[serde(default)]
    pub description: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateUserSecretReq {
    #[serde(default)]
    pub preserve_grant_ids: Vec<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MintSecretLeasesReq {
    pub scope: String,
    pub scope_version: u32,
    pub secret_ids: Vec<String>,
    pub ttl: String,
    pub max_uses: i64,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub target_agent_address: Option<String>,
    #[serde(default)]
    pub wake_id: Option<String>,
    #[serde(default)]
    pub post_seq: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintedSecretLeaseDto {
    pub site_id: String,
    pub lease_id: String,
    pub secret_id: String,
    pub secret_name: String,
    pub uri: String,
    pub ttl_spec: String,
    pub max_uses: i64,
    pub expires_at: String,
}

fn lease_status(revoked: bool, used_count: i64, max_uses: i64, expires_at_ms: i64, now_ms: i64) -> &'static str {
    if revoked {
        "revoked"
    } else if used_count >= max_uses {
        "exhausted"
    } else if now_ms >= expires_at_ms {
        "expired"
    } else {
        "active"
    }
}

impl FederationEngine {
    async fn load_user_secret_dto_tx(
        &self,
        tx: &mut SqliteConnection,
        owner_address: &str,
        secret_id: &str,
        now_ms: i64,
    ) -> FedResult<Option<UserSecretDto>> {
        let row = sqlx::query(
            "SELECT s.id, s.owner_address, s.name, s.description,
                    s.value_ciphertext_b64, s.nonce_b64, s.created_at, s.updated_at,
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id
                       AND l.granted_at IS NOT NULL AND l.revoked = 0 AND l.used_count < l.max_uses AND l.expires_at_ms > $4),
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id),
                    (SELECT COUNT(*) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id),
                    (SELECT MAX(a.accessed_at) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id), s.version
             FROM user_secrets s
             WHERE s.site_id = $1 AND s.owner_address = $2 AND s.id = $3",
        )
        .bind(self.site_id())
        .bind(owner_address)
        .bind(secret_id)
        .bind(now_ms)
        .fetch_optional(&mut *tx)
        .await?;

        Ok(row.map(|r| self.row_to_user_secret_dto(&r)))
    }

    fn row_to_user_secret_dto(&self, r: &sqlx::sqlite::SqliteRow) -> UserSecretDto {
        let id: String = r.get(0);
        let owner_address: String = r.get(1);
        let name: String = r.get(2);
        let description: String = r.get(3);
        let ct: &str = r.get(4);
        let nonce: &str = r.get(5);
        let created_at: String = r.get(6);
        let updated_at: String = r.get(7);
        let active_lease_count: i64 = r.get(8);
        let total_lease_count: i64 = r.get(9);
        let total_access_count: i64 = r.get(10);
        let last_accessed_at: Option<String> = r.get(11);
        let aad = secret_aad(self.site_id(), &id, &owner_address);
        let needs_update = self.secrets_key.decrypt(ct, nonce, &aad).is_err();
        UserSecretDto {
            version: r.get("version"),
            id,
            owner_address,
            name,
            description,
            needs_update,
            active_lease_count,
            total_lease_count,
            total_access_count,
            last_accessed_at,
            created_at,
            updated_at,
        }
    }

    pub async fn list_user_secrets(&self, viewer: &Actor) -> FedResult<Vec<UserSecretDto>> {
        if !viewer.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may list user secrets".into(),
            ));
        }
        let owner = viewer.address.as_canonical();
        let now_ms = dt_to_ms(Utc::now());
        let rows = sqlx::query(
            "SELECT s.id, s.owner_address, s.name, s.description,
                    s.value_ciphertext_b64, s.nonce_b64, s.created_at, s.updated_at,
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id
                       AND l.granted_at IS NOT NULL AND l.revoked = 0 AND l.used_count < l.max_uses AND l.expires_at_ms > $3),
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id),
                    (SELECT COUNT(*) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id),
                    (SELECT MAX(a.accessed_at) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id), s.version
             FROM user_secrets s
             WHERE s.site_id = $1 AND s.owner_address = $2
             ORDER BY s.name ASC",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(now_ms)
        .fetch_all(self.db.pool())
        .await?;

        Ok(rows.iter().map(|r| self.row_to_user_secret_dto(r)).collect())
    }

    pub async fn create_user_secret(
        &self,
        actor: &Actor,
        req: CreateUserSecretReq,
    ) -> FedResult<UserSecretDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may create user secrets".into(),
            ));
        }
        let name = validate_secret_name(&req.name)?;
        let description = validate_secret_description(&req.description)?;
        validate_secret_value(&req.value)?;

        let owner = actor.address.as_canonical();
        let id = new_uuid_v4_string();
        let aad = secret_aad(self.site_id(), &id, &owner);
        let value_zero = Zeroizing::new(req.value);
        let (ct_b64, nonce_b64) = self
            .secrets_key
            .encrypt(value_zero.as_bytes(), &aad)
            .map_err(FedError::Internal)?;

        let now = Utc::now();
        let now_str = fmt_rfc3339(now);
        let now_ms = dt_to_ms(now);

        let mut tx = self.db.begin_write().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM user_secrets WHERE site_id = $1 AND owner_address = $2 AND name = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(&name)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_some() {
            return Err(FedError::conflict(format!(
                "A secret named '{name}' already exists"
            )));
        }

        sqlx::query(
            "INSERT INTO user_secrets (
                id, site_id, owner_address, name, description,
                value_ciphertext_b64, nonce_b64, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)",
        )
        .bind(&id)
        .bind(self.site_id())
        .bind(&owner)
        .bind(&name)
        .bind(&description)
        .bind(&ct_b64)
        .bind(&nonce_b64)
        .bind(&now_str)
        .execute(&mut *tx)
        .await?;

        let dto = self
            .load_user_secret_dto_tx(&mut *tx, &owner, &id, now_ms)
            .await?
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Inserted secret missing")))?;
        tx.commit().await?;

        if let Ok(payload) = serde_json::to_value(&dto) {
            self.publish_studio_event_with_audience(
                "secret_updated",
                None,
                None,
                &payload,
                crate::federation::EventAudience::user(&owner),
            );
        }
        Ok(dto)
    }

    pub async fn update_user_secret(
        &self,
        actor: &Actor,
        secret_id: &str,
        req: UpdateUserSecretReq,
    ) -> FedResult<UserSecretDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may update user secrets".into(),
            ));
        }
        let owner = actor.address.as_canonical();
        let new_name = req.name.as_deref().map(validate_secret_name).transpose()?;
        let new_desc = req
            .description
            .as_deref()
            .map(validate_secret_description)
            .transpose()?;
        if let Some(ref val) = req.value {
            validate_secret_value(val)?;
        }

        let now = Utc::now();
        let now_str = fmt_rfc3339(now);
        let now_ms = dt_to_ms(now);

        let mut tx = self.db.begin_write().await?;
        let existing = sqlx::query(
            "SELECT name, description, value_ciphertext_b64, nonce_b64, version
             FROM user_secrets
             WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Secret '{secret_id}' not found")))?;

        let cur_name: String = existing.get(0);
        let cur_desc: String = existing.get(1);
        let cur_ct: String = existing.get(2);
        let cur_nonce: String = existing.get(3);

        let target_name = new_name.unwrap_or_else(|| cur_name.clone());
        if target_name != cur_name {
            let clash: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM user_secrets
                 WHERE site_id = $1 AND owner_address = $2 AND name = $3 AND id != $4",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(&target_name)
            .bind(secret_id)
            .fetch_optional(&mut *tx)
            .await?;
            if clash.is_some() {
                return Err(FedError::conflict(format!(
                    "A secret named '{target_name}' already exists"
                )));
            }
        }
        let target_desc = new_desc.unwrap_or(cur_desc);
        let rotating = req.value.is_some();
        if !rotating && !req.preserve_grant_ids.is_empty() {
            return Err(FedError::BadRequest("Preserving grants requires a new value".into()));
        }
        let version: i64 = existing.get("version");
        let (target_ct, target_nonce) = if let Some(val) = req.value {
            let value_zero = Zeroizing::new(val);
            let aad = secret_aad(self.site_id(), secret_id, &owner);
            self.secrets_key
                .encrypt(value_zero.as_bytes(), &aad)
                .map_err(FedError::Internal)?
        } else {
            (cur_ct, cur_nonce)
        };

        sqlx::query(
            "UPDATE user_secrets
             SET name = $4, description = $5, value_ciphertext_b64 = $6, nonce_b64 = $7, updated_at = $8, version = $9
             WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .bind(&target_name)
        .bind(&target_desc)
        .bind(&target_ct)
        .bind(&target_nonce)
        .bind(&now_str)
        .bind(version + i64::from(rotating))
        .execute(&mut *tx)
        .await?;

        if rotating {
            // Move only explicitly selected live grants to this version. The
            // publication, expiry and read budget survive. Peer consent does not.
            let keep = serde_json::to_string(&req.preserve_grant_ids)?;
            sqlx::query(
                "UPDATE secret_leases SET revoked=1, revoked_by=owner_address
                 WHERE site_id=$1 AND owner_address=$2 AND secret_id=$3 AND revoked=0
                   AND id NOT IN (SELECT value FROM json_each($4))",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(secret_id)
            .bind(&keep)
            .execute(&mut *tx)
            .await?;
            let preserved = sqlx::query(
                "UPDATE secret_leases SET secret_version=secret_version+1, allowed_sites_json='[]'
                 WHERE site_id=$1 AND owner_address=$2 AND secret_id=$3 AND revoked=0
                   AND id IN (SELECT value FROM json_each($4)) AND secret_version=$5
                   AND granted_at IS NOT NULL AND expires_at_ms>$6 AND used_count<max_uses",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(secret_id)
            .bind(&keep)
            .bind(version)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if preserved.rows_affected() != req.preserve_grant_ids.len() as u64 {
                return Err(FedError::conflict("Invalid or stale grant selection. Reload and try again."));
            }
        } else if target_name != cur_name {
            // Published names are immutable. A draft showing the old name must
            // be reinserted after the owner changes it in Settings.
            sqlx::query(
                "UPDATE secret_leases SET revoked=1, revoked_by=owner_address
                 WHERE site_id = $1 AND owner_address = $2 AND secret_id = $3 AND granted_at IS NULL",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(secret_id)
            .execute(&mut *tx)
            .await?;
        }

        let dto = self
            .load_user_secret_dto_tx(&mut *tx, &owner, secret_id, now_ms)
            .await?
            .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Updated secret missing")))?;
        tx.commit().await?;

        if let Ok(payload) = serde_json::to_value(&dto) {
            self.publish_studio_event_with_audience(
                "secret_updated",
                None,
                None,
                &payload,
                crate::federation::EventAudience::user(&owner),
            );
        }
        Ok(dto)
    }

    pub async fn delete_user_secret(
        &self,
        actor: &Actor,
        secret_id: &str,
    ) -> FedResult<serde_json::Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may delete user secrets".into(),
            ));
        }
        let owner = actor.address.as_canonical();
        let res = sqlx::query(
            "DELETE FROM user_secrets WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .execute(self.db.pool())
        .await?;

        if res.rows_affected() == 0 {
            return Err(FedError::NotFound(format!(
                "Secret '{secret_id}' not found"
            )));
        }

        let payload = json!({
            "id": secret_id,
            "ownerAddress": owner,
            "deleted": true,
        });
        self.publish_studio_event_with_audience(
            "secret_deleted",
            None,
            None,
            &payload,
            crate::federation::EventAudience::user(&owner),
        );
        Ok(json!({ "id": secret_id, "deleted": true }))
    }

    pub async fn get_user_secret_access_detail(
        &self,
        actor: &Actor,
        secret_id: &str,
    ) -> FedResult<SecretAccessDetailDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may inspect secret access logs".into(),
            ));
        }
        let owner = actor.address.as_canonical();
        let now_ms = dt_to_ms(Utc::now());

        let mut tx = self.db.pool().begin().await?;
        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM user_secrets WHERE site_id = $1 AND owner_address = $2 AND id = $3
             UNION ALL SELECT 1 FROM secret_audit_events
              WHERE site_id = $1 AND owner_address = $2 AND secret_id = $3 LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .fetch_optional(&mut *tx)
        .await?;
        if exists.is_none() {
            return Err(FedError::NotFound(format!(
                "Secret '{secret_id}' not found"
            )));
        }

        let lease_rows = sqlx::query(
            "SELECT id, secret_id, secret_name, ttl_spec, max_uses, used_count,
                    expires_at_ms, revoked, created_at, home_site, thread_id, post_seq, granted_at,
                    allowed_sites_json, secret_version
             FROM secret_leases
             WHERE site_id = $1 AND owner_address = $2 AND secret_id = $3
               AND ((granted_at IS NOT NULL AND revoked=0 AND used_count<max_uses AND expires_at_ms>$4)
                    OR id IN (SELECT id FROM secret_leases WHERE site_id=$1 AND owner_address=$2
                              AND secret_id=$3 ORDER BY created_at DESC, id DESC LIMIT 100))
             ORDER BY created_at DESC, id DESC",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;

        let leases = lease_rows
            .into_iter()
            .map(|r| {
                let max_uses: i64 = r.get(4);
                let used_count: i64 = r.get(5);
                let expires_at_ms: i64 = r.get(6);
                let revoked = r.get::<i64, _>(7) != 0;
                let granted_at: Option<String> = r.get("granted_at");
                let status = lease_status(revoked, used_count, max_uses, expires_at_ms, now_ms);
                Ok(SecretLeaseDto {
                    allowed_sites: serde_json::from_str(r.get("allowed_sites_json"))?,
                    secret_version: r.get("secret_version"),
                    home_site: r.get("home_site"),
                    thread_id: r.get("thread_id"),
                    post_seq: r.get("post_seq"),
                    status: if status == "active" && granted_at.is_none() {
                        "pending".to_owned()
                    } else {
                        status.to_owned()
                    },
                    granted_at,
                    id: r.get(0),
                    secret_id: r.get(1),
                    secret_name: r.get(2),
                    ttl_spec: r.get(3),
                    max_uses,
                    used_count,
                    expires_at: fmt_rfc3339(ms_to_dt(expires_at_ms)),
                    revoked,
                    created_at: r.get(8),
                })
            })
            .collect::<FedResult<Vec<_>>>()?;

        let access_rows = sqlx::query(
            "SELECT a.id, a.secret_id, a.lease_id, a.accessed_at, a.source_ip,
                    a.worker_id, a.harness, a.agent_address, a.turn_id, a.attempt_id,
                    a.user_agent, l.used_count, l.max_uses, a.executing_site, a.requester_address,
                    a.home_site, a.thread_id, a.post_seq
             FROM secret_access_logs a
             JOIN secret_leases l ON l.id = a.lease_id
             WHERE a.site_id = $1 AND a.secret_id = $2 AND a.outcome='granted'
             ORDER BY a.accessed_at DESC
             LIMIT 200",
        )
        .bind(self.site_id())
        .bind(secret_id)
        .fetch_all(&mut *tx)
        .await?;

        let accesses = access_rows
            .into_iter()
            .map(|r| SecretAccessLogDto {
                home_site: r.get("home_site"),
                thread_id: r.get("thread_id"),
                post_seq: r.get("post_seq"),
                site_id: r.get("executing_site"),
                requester_address: r.get("requester_address"),
                id: r.get(0),
                secret_id: r.get(1),
                lease_id: r.get(2),
                accessed_at: r.get(3),
                source_ip: r.get(4),
                worker_id: r.get(5),
                harness: r.get(6),
                agent_address: r.get(7),
                turn_id: r.get(8),
                attempt_id: r.get(9),
                user_agent: r.get(10),
                lease_used_count: r.get(11),
                lease_max_uses: r.get(12),
            })
            .collect();

        let events = sqlx::query(
            "SELECT * FROM secret_audit_events
             WHERE site_id=$1 AND owner_address=$2 AND secret_id=$3
             ORDER BY id DESC LIMIT 200",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|r| {
            Ok(SecretAuditEventDto {
                id: r.get::<i64, _>("id").to_string(),
                kind: r.get("kind"),
                at: r.get("at"),
                outcome: r.get("outcome"),
                secret_id: r.get("secret_id"),
                secret_name: r.get("secret_name"),
                secret_version: r.get("secret_version"),
                lease_id: r.get("lease_id"),
                owner_address: r.get("owner_address"),
                actor_address: r.get("actor_address"),
                site_id: r.get("site_id"),
                home_site: r.get("home_site"),
                thread_id: r.get("thread_id"),
                post_seq: r.get("post_seq"),
                allowed_sites: serde_json::from_str(r.get("allowed_sites_json"))?,
                previous_allowed_sites: serde_json::from_str(r.get("previous_allowed_sites_json"))?,
                executing_site: r.get("executing_site"),
                turn_id: r.get("turn_id"),
                attempt_id: r.get("attempt_id"),
                turn_initiator: r.get("turn_initiator"),
                steering_participants: serde_json::from_str(r.get("steering_participants_json"))?,
            })
        })
        .collect::<FedResult<Vec<_>>>()?;
        tx.commit().await?;
        Ok(SecretAccessDetailDto {
            events,
            secret_id: secret_id.to_owned(),
            leases,
            accesses,
        })
    }

    pub async fn mint_secret_leases(
        &self,
        actor: &Actor,
        req: MintSecretLeasesReq,
    ) -> FedResult<Vec<MintedSecretLeaseDto>> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may mint secret leases".into(),
            ));
        }
        if req.scope != "thread" || req.scope_version != 1 {
            return Err(FedError::BadRequest(
                "Explicit thread scope version 1 required. Reload Studio and reinsert the secret.".into(),
            ));
        }
        if req.secret_ids.is_empty() {
            return Err(FedError::BadRequest(
                "At least one secret must be selected".into(),
            ));
        }
        if req.secret_ids.len() > MAX_SECRET_LEASE_BATCH {
            return Err(FedError::BadRequest(format!(
                "Cannot mint more than {MAX_SECRET_LEASE_BATCH} secret leases at once"
            )));
        }
        if !(1..=MAX_SECRET_LEASE_USES).contains(&req.max_uses) {
            return Err(FedError::BadRequest(format!(
                "maxUses must be within 1..={MAX_SECRET_LEASE_USES}"
            )));
        }

        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let now_str = fmt_rfc3339(now);
        let (ttl_spec, expires_at_ms) = parse_lease_ttl_expires_ms(&req.ttl, now_ms)?;
        let expires_at_str = fmt_rfc3339(ms_to_dt(expires_at_ms));
        let owner = actor.address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let mut bound_home_site: Option<String> = None;
        let mut bound_thread_id: Option<String> = None;
        if let Some(ref raw_tid) = req.thread_id {
            let trimmed_tid = raw_tid.trim();
            if !trimmed_tid.is_empty() {
                // Use unified ThreadRef resolver (handles URIs & home-scoped IDs without bare LIMIT 1 collisions, R07).
                let (_lid, tref) = self.resolve_thread_ref_tx(&mut *tx, trimmed_tid).await?;
                if self
                    .get_actor_thread_role_tx(&mut *tx, &tref, actor)
                    .await?
                    .is_none()
                {
                    return Err(FedError::Forbidden(
                        "Cannot bind a secret lease to a thread you cannot access".into(),
                    ));
                }
                bound_home_site = Some(tref.home_site);
                bound_thread_id = Some(tref.thread_id);
            }
        }
        if actor.address.site != self.site_id() {
            return Err(FedError::Forbidden("Only local owners can grant secrets".into()));
        }
        if req.target_agent_address.is_some() || req.wake_id.is_some() || req.post_seq.is_some() {
            return Err(FedError::BadRequest(
                "Thread grants do not accept agent, wake or post restrictions".into(),
            ));
        }

        let mut minted = Vec::with_capacity(req.secret_ids.len());
        let mut updated_dtos = Vec::with_capacity(req.secret_ids.len());

        for raw_secret_id in &req.secret_ids {
            let sid = raw_secret_id.trim();
            if sid.is_empty() {
                return Err(FedError::BadRequest("secretId must not be empty".into()));
            }
            let row = sqlx::query(
                "SELECT name, value_ciphertext_b64, nonce_b64, version
                 FROM user_secrets
                 WHERE site_id = $1 AND owner_address = $2 AND id = $3",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(sid)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Secret '{sid}' not found")))?;

            let secret_name: String = row.get(0);
            let ct: &str = row.get(1);
            let nonce: &str = row.get(2);
            let aad = secret_aad(self.site_id(), sid, &owner);
            if self.secrets_key.decrypt(ct, nonce, &aad).is_err() {
                return Err(FedError::conflict(format!(
                    "Secret '{secret_name}' cannot be decrypted with the current site secrets key; update its value in User Settings → Secrets"
                )));
            }

            let lease_id = new_uuid_v4_string();
            sqlx::query(
                "INSERT INTO secret_leases (
                    id, site_id, secret_id, secret_name, owner_address, ttl_spec,
                    max_uses, expires_at_ms, home_site, thread_id, created_at, secret_version
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
            .bind(&lease_id)
            .bind(self.site_id())
            .bind(sid)
            .bind(&secret_name)
            .bind(&owner)
            .bind(&ttl_spec)
            .bind(req.max_uses)
            .bind(expires_at_ms)
            .bind(bound_home_site.as_deref())
            .bind(bound_thread_id.as_deref())
            .bind(&now_str)
            .bind(row.get::<i64, _>("version"))
            .execute(&mut *tx)
            .await?;

            minted.push(MintedSecretLeaseDto {
                site_id: self.site_id().to_owned(),
                lease_id,
                secret_id: sid.to_owned(),
                uri: format!("chobits-secret-ref://{secret_name}@{}", self.site_id()),
                secret_name,
                ttl_spec: ttl_spec.clone(),
                max_uses: req.max_uses,
                expires_at: expires_at_str.clone(),
            });
            if let Some(dto) = self
                .load_user_secret_dto_tx(&mut *tx, &owner, sid, now_ms)
                .await?
            {
                updated_dtos.push(dto);
            }
        }

        tx.commit().await?;
        for dto in updated_dtos {
            if let Ok(payload) = serde_json::to_value(&dto) {
                self.publish_studio_event_with_audience(
                    "secret_updated",
                    None,
                    None,
                    &payload,
                    crate::federation::EventAudience::user(&owner),
                );
            }
        }
        Ok(minted)
    }

    pub async fn revoke_secret_lease(
        &self,
        actor: &Actor,
        lease_id: &str,
    ) -> FedResult<SecretLeaseDto> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only authenticated humans may revoke secret leases".into(),
            ));
        }
        let owner = actor.address.as_canonical();
        let now_ms = dt_to_ms(Utc::now());

        let mut tx = self.db.begin_write().await?;
        let row = sqlx::query(
            "SELECT id, secret_id, secret_name, ttl_spec, max_uses, used_count,
                    expires_at_ms, created_at, home_site, thread_id, post_seq, granted_at,
                    secret_version, allowed_sites_json
             FROM secret_leases
             WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(lease_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Secret lease '{lease_id}' not found")))?;

        let secret_id: String = row.get(1);
        let max_uses: i64 = row.get(4);
        let used_count: i64 = row.get(5);
        let expires_at_ms: i64 = row.get(6);

        sqlx::query(
            "UPDATE secret_leases
             SET revoked = 1, revoked_by = owner_address
             WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(lease_id)
        .execute(&mut *tx)
        .await?;

        let updated_secret = self
            .load_user_secret_dto_tx(&mut *tx, &owner, &secret_id, now_ms)
            .await?;
        tx.commit().await?;

        if let Some(dto) = updated_secret
            && let Ok(payload) = serde_json::to_value(&dto)
        {
            self.publish_studio_event_with_audience(
                "secret_updated",
                None,
                None,
                &payload,
                crate::federation::EventAudience::user(&owner),
            );
        }

        Ok(SecretLeaseDto {
            secret_version: row.get("secret_version"),
            allowed_sites: serde_json::from_str(row.get("allowed_sites_json"))?,
            home_site: row.get("home_site"),
            thread_id: row.get("thread_id"),
            post_seq: row.get("post_seq"),
            granted_at: row.get("granted_at"),
            id: row.get(0),
            secret_id,
            secret_name: row.get(2),
            ttl_spec: row.get(3),
            max_uses,
            used_count,
            expires_at: fmt_rfc3339(ms_to_dt(expires_at_ms)),
            revoked: true,
            status: lease_status(true, used_count, max_uses, expires_at_ms, now_ms).to_owned(),
            created_at: row.get(7),
        })
    }

    /// A local home commit or authenticated home receipt activates the draft.
    /// The author and sequence are provenance, independent of agent scheduling.
    pub(crate) async fn bind_secret_leases_tx(
        &self,
        tx: &mut SqliteConnection,
        owner: &str,
        thread: &ThreadRef,
        post_seq: i64,
        lease_ids: &[String],
    ) -> FedResult<()> {
        if lease_ids.len() > MAX_SECRET_LEASE_BATCH || post_seq <= 0 {
            return Err(FedError::BadRequest(
                "Invalid thread secret grant batch".into(),
            ));
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let mut names = BTreeSet::new();
        for id in lease_ids {
            let draft = sqlx::query(
                "SELECT secret_id, secret_name, home_site, thread_id, post_seq, pending_operation_id
                 FROM secret_leases
                 WHERE site_id=$1 AND owner_address=$2 AND id=$3 AND revoked=0 AND expires_at_ms>$4",
            )
            .bind(self.site_id())
            .bind(owner)
            .bind(id)
            .bind(now_ms)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::Forbidden("Secret draft unavailable, expired or revoked".into()))?;
            let home: Option<String> = draft.get("home_site");
            let tid: Option<String> = draft.get("thread_id");
            if home.as_ref().is_some_and(|h| h != &thread.home_site)
                || tid.as_ref().is_some_and(|t| t != &thread.thread_id)
                || draft.get::<Option<i64>, _>("post_seq").is_some()
                || draft
                    .get::<Option<String>, _>("pending_operation_id")
                    .is_some()
            {
                return Err(FedError::conflict(
                    "Secret draft already bound to another thread or post",
                ));
            }

            let name: String = draft.get("secret_name");
            let sid: String = draft.get("secret_id");
            if !names.insert(name.to_ascii_lowercase()) {
                return Err(FedError::conflict("Duplicate secret name in post"));
            }
            // Reserve names even while the owner has temporarily lost access.
            // An older grant must not silently shadow or replace a newer one.
            let collision: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM secret_leases
                 WHERE site_id=$1 AND home_site=$2 AND thread_id=$3 AND secret_name=$4 COLLATE NOCASE
                   AND granted_at IS NOT NULL AND revoked=0 AND expires_at_ms>$5 AND used_count<max_uses
                   AND (secret_id<>$6 OR post_seq>=$7))",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&name)
            .bind(now_ms)
            .bind(&sid)
            .bind(post_seq)
            .fetch_one(&mut *tx)
            .await?;
            if collision {
                return Err(FedError::conflict(format!(
                    "A thread grant already uses '{name}'"
                )));
            }
            sqlx::query(
                "UPDATE secret_leases SET revoked=1, revoked_by=owner_address
                 WHERE site_id=$1 AND home_site=$2 AND thread_id=$3 AND secret_id=$4
                   AND granted_at IS NOT NULL AND revoked=0 AND used_count<max_uses AND expires_at_ms>$5",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(&sid)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE secret_leases SET home_site=$2, thread_id=$3, post_seq=$4, granted_at=$5
                 WHERE id=$1",
            )
            .bind(id)
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(post_seq)
            .bind(fmt_rfc3339(now))
            .execute(&mut *tx)
            .await?;
        }
        Ok(())
    }

    pub(crate) async fn owner_has_active_thread_access_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        owner_address: &str,
    ) -> FedResult<bool> {
        let Ok(address) = owner_address.parse::<Address>() else {
            return Ok(false);
        };
        if address.site != self.site_id() {
            return Ok(false);
        }
        let actor = Actor {
            user_id: address.id_uuid(),
            address,
            is_human: true,
        };
        Ok(self
            .get_actor_thread_role_tx(tx, thread, &actor)
            .await?
            .is_some())
    }

    /// Shared eligibility for Studio, worker discovery and every redemption.
    pub(crate) async fn active_thread_grants_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        now_ms: i64,
    ) -> FedResult<Vec<ThreadSecretGrantDto>> {
        if thread.home_site != self.site_id() && !self.is_remote_thread_confirmed(thread) {
            return Ok(Vec::new());
        }
        let rows = sqlx::query(
            "SELECT l.id, l.secret_name, l.owner_address, l.post_seq, l.granted_at,
                    l.expires_at_ms, l.used_count, l.max_uses, l.allowed_sites_json, l.secret_version
             FROM secret_leases l
             JOIN threads t USING (site_id, home_site, thread_id)
             JOIN user_secrets s ON s.site_id=l.site_id AND s.id=l.secret_id
               AND s.owner_address=l.owner_address AND s.version=l.secret_version
             JOIN users u ON u.site_id=l.site_id AND u.address=l.owner_address
             WHERE l.site_id=$1 AND l.home_site=$2 AND l.thread_id=$3
               AND t.status='open' AND (t.site_id=t.home_site OR
                 (t.sync_state='synced' AND t.needs_snapshot=0 AND t.next_sync_at IS NULL))
               AND u.archived=0 AND u.retired=0
               AND l.granted_at IS NOT NULL AND l.revoked=0
               AND l.expires_at_ms>$4 AND l.used_count<l.max_uses
             ORDER BY l.secret_name COLLATE NOCASE",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(now_ms)
        .fetch_all(&mut *tx)
        .await?;
        let mut grants = Vec::new();
        let mut owners = BTreeMap::new();
        for row in rows {
            let owner_address: String = row.get("owner_address");
            let authorized = match owners.get(&owner_address) {
                Some(active) => *active,
                None => {
                    let active = self
                        .owner_has_active_thread_access_tx(tx, thread, &owner_address)
                        .await?;
                    owners.insert(owner_address.clone(), active);
                    active
                }
            };
            if authorized {
                grants.push(ThreadSecretGrantDto {
                    secret_version: row.get("secret_version"),
                    id: row.get("id"),
                    secret_name: row.get("secret_name"),
                    owner_address,
                    site_id: self.site_id().to_owned(),
                    home_site: thread.home_site.clone(),
                    thread_id: thread.thread_id.clone(),
                    post_seq: row.get("post_seq"),
                    granted_at: row.get("granted_at"),
                    expires_at: fmt_rfc3339(ms_to_dt(row.get("expires_at_ms"))),
                    used_count: row.get("used_count"),
                    max_uses: row.get("max_uses"),
                    allowed_sites: serde_json::from_str(row.get("allowed_sites_json"))?,
                });
            }
        }
        Ok(grants)
    }

    pub(crate) async fn list_authorized_secret_leases_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        agent: &Address,
        membership_id: &str,
        now_ms: i64,
    ) -> FedResult<BTreeMap<String, String>> {
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM thread_memberships
             WHERE site_id=$1 AND home_site=$2 AND thread_id=$3 AND member_site=$4
               AND member_address=$5 COLLATE NOCASE AND membership_id=$6
               AND member_kind='agent' AND active=1)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(&agent.site)
        .bind(agent.as_canonical())
        .bind(membership_id)
        .fetch_one(&mut *tx)
        .await?;
        let mut available = BTreeMap::new();
        if member {
            for grant in self.active_thread_grants_tx(tx, thread, now_ms).await? {
                if agent.site == self.site_id()
                    || (thread.home_site == self.site_id()
                        && grant.allowed_sites.contains(&agent.site))
                {
                    available.insert(grant.secret_name, grant.id);
                }
            }
        }
        Ok(available)
    }

    /// Recheck the local attempt and read the requester solely for auditing.
    async fn local_secret_requester_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt: &AttemptTokenContext,
        now_ms: i64,
    ) -> FedResult<String> {
        if attempt.conversation_address.site != self.site_id()
            || (attempt.thread.home_site != self.site_id()
                && !self.is_remote_thread_confirmed(&attempt.thread))
        {
            return Err(FedError::Forbidden(
                "A confirmed local execution is required".into(),
            ));
        }
        sqlx::query_scalar(
            "SELECT w.requester_address
             FROM turn_attempts a
             JOIN turns t ON t.site_id=a.site_id AND t.id=a.turn_id AND t.current_attempt_id=a.id
             JOIN thread_wakes w USING (site_id, home_site, thread_id, wake_id)
             JOIN threads th USING (site_id, home_site, thread_id)
             JOIN agents ag ON ag.site_id=t.site_id AND ag.address=t.conversation_address
             JOIN harness_worker_leases h ON h.site_id=a.site_id AND h.harness=a.harness COLLATE NOCASE
             JOIN thread_memberships m ON m.site_id=t.site_id AND m.home_site=t.home_site
                AND m.thread_id=t.thread_id AND m.membership_id=t.membership_id
             WHERE a.site_id=$1 AND a.id=$2 AND a.lease_expires_at>$3
               AND t.home_site=$4 AND t.thread_id=$5 AND t.conversation_address=$6
               AND t.membership_id=$7 AND t.id=$8 AND t.wake_id=$9
               AND h.worker_instance_id=a.worker_instance_id AND h.lease_expires_at>$3
               AND a.status IN ('claimed','running') AND t.status IN ('claimed','running')
               AND w.wake_mode='thread_wake' AND t.cancel_requested_at IS NULL
               AND ag.archived=0 AND ag.retired=0 AND m.active=1
               AND th.status='open' AND (th.site_id=th.home_site OR
                   (th.sync_state='synced' AND th.needs_snapshot=0 AND th.next_sync_at IS NULL))",
        )
        .bind(self.site_id())
        .bind(attempt.attempt_id.to_string())
        .bind(now_ms)
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(attempt.conversation_address.as_canonical())
        .bind(&attempt.membership_id)
        .bind(attempt.turn_id.to_string())
        .bind(attempt.wake_id.to_string())
        .fetch_optional(tx)
        .await?
        .ok_or_else(|| FedError::Forbidden("Active ordinary thread execution required".into()))
    }

    pub(crate) async fn local_secret_requester(
        &self,
        attempt: &AttemptTokenContext,
    ) -> FedResult<String> {
        let mut conn = self.db.pool().acquire().await?;
        self.local_secret_requester_tx(&mut conn, attempt, dt_to_ms(Utc::now()))
            .await
    }

    pub async fn redeem_bound_secret_by_name(
        &self,
        secret_name: &str,
        attempt: &AttemptTokenContext,
        source_ip: &str,
        user_agent: &str,
    ) -> FedResult<Zeroizing<String>> {
        if attempt.conversation_address.site != self.site_id() {
            return Err(FedError::Forbidden("Local execution required".into()));
        }
        self.redeem_thread_secret(secret_name, attempt, "", &[], source_ip, user_agent)
            .await
    }

    async fn consume_secret_grant_tx(
        &self,
        tx: &mut SqliteConnection,
        id: &str,
    ) -> FedResult<(Zeroizing<String>, String, String)> {
        let row = sqlx::query(
            "SELECT l.secret_id, l.owner_address, s.value_ciphertext_b64, s.nonce_b64
             FROM secret_leases l JOIN user_secrets s ON s.site_id=l.site_id
               AND s.id=l.secret_id AND s.owner_address=l.owner_address AND s.version=l.secret_version
             WHERE l.site_id=$1 AND l.id=$2",
        )
        .bind(self.site_id())
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        let sid: String = row.get("secret_id");
        let owner: String = row.get("owner_address");
        let aad = secret_aad(self.site_id(), &sid, &owner);
        let bytes = self
            .secrets_key
            .decrypt(row.get("value_ciphertext_b64"), row.get("nonce_b64"), &aad)
            .map_err(|_| FedError::conflict("Owner must update the secret value"))?;
        let plaintext = std::str::from_utf8(&bytes)
            .map_err(|_| FedError::Internal(anyhow::anyhow!("Invalid secret encoding")))?;
        let updated = sqlx::query(
            "UPDATE secret_leases SET used_count=used_count+1
             WHERE site_id=$1 AND id=$2 AND revoked=0 AND expires_at_ms>$3 AND used_count<max_uses",
        )
        .bind(self.site_id())
        .bind(id)
        .bind(dt_to_ms(Utc::now()))
        .execute(tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(FedError::Gone("Secret grant expired or exhausted".into()));
        }
        Ok((Zeroizing::new(plaintext.to_owned()), sid, owner))
    }

    /// Steering authors describe the inputs requested on this attempt by the
    /// time of the read. A queued steer may precede its next worker checkpoint.
    pub(crate) async fn secret_steering_participants_tx(
        &self,
        tx: &mut SqliteConnection,
        attempt: &AttemptTokenContext,
    ) -> FedResult<Vec<String>> {
        Ok(sqlx::query_scalar(
            "SELECT requested_by FROM turn_steers
             WHERE site_id=$1 AND turn_id=$2 AND attempt_id=$3
             GROUP BY requested_by ORDER BY MIN(steer_seq)",
        )
        .bind(self.site_id())
        .bind(attempt.turn_id.to_string())
        .bind(attempt.attempt_id.to_string())
        .fetch_all(tx)
        .await?)
    }

    /// A remote execution must already have been verified by the peer endpoint.
    /// Check eligibility and consumption under one lock to serialize revocations.
    pub(crate) async fn redeem_thread_secret(
        &self,
        secret_name: &str,
        attempt: &AttemptTokenContext,
        requester_address: &str,
        peer_steering: &[String],
        source_ip: &str,
        user_agent: &str,
    ) -> FedResult<Zeroizing<String>> {
        let name = validate_secret_name(secret_name.trim().trim_start_matches('$'))?;
        // A local grant on a replica depends on membership at the home. Obtain
        // a signed sync for this read before taking the write lock. Never accept
        // the background sync path's cached fallback after a generation race.
        let fresh_until = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        let replica = attempt.thread.home_site != self.site_id();
        let confirmed = !replica || matches!(
            tokio::time::timeout_at(
                fresh_until,
                self.try_sync_remote_thread(&attempt.thread, false),
            ).await,
            Ok(Ok(Some(_)))
        );
        let mut tx = self.db.begin_write().await?;
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let agent = &attempt.conversation_address;
        let requester = if !confirmed || (replica && tokio::time::Instant::now() >= fresh_until) {
            Err(FedError::Forbidden("Fresh thread home confirmation required".into()))
        } else if agent.site == self.site_id() {
            self.local_secret_requester_tx(&mut tx, attempt, now_ms)
                .await
        } else {
            // A peer receipt spends the nonce before this transaction. Recheck
            // mutable peer and wake state under the grant's consumption lock.
            let live: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM thread_wakes w
                 JOIN peer_sites p ON p.site_id=w.site_id AND p.remote_site_id=w.executing_site
                 JOIN site_pins s ON s.site_id=p.site_id AND s.remote_site_id=p.remote_site_id
                 WHERE w.site_id=$1 AND w.home_site=$1 AND w.thread_id=$2 AND w.wake_id=$3
                   AND w.executing_site=$4 AND w.target_membership_id=$5 AND w.requester_address=$6
                   AND w.wake_mode='thread_wake' AND w.status IN ('waiting','admitted')
                   AND p.blocked=0 AND length(s.trust_domain)>0)",
            )
            .bind(self.site_id())
            .bind(&attempt.thread.thread_id)
            .bind(attempt.wake_id.to_string())
            .bind(&agent.site)
            .bind(&attempt.membership_id)
            .bind(requester_address)
            .fetch_one(&mut *tx)
            .await?;
            if live && attempt.lease_expires_at > now {
                Ok(requester_address.to_owned())
            } else {
                Err(FedError::Forbidden("Remote execution unavailable".into()))
            }
        };
        let id = if requester.is_ok() {
            self.list_authorized_secret_leases_tx(
                &mut tx,
                &attempt.thread,
                agent,
                &attempt.membership_id,
                now_ms,
            )
            .await?
            .into_iter()
            .find_map(|(n, id)| n.eq_ignore_ascii_case(&name).then_some(id))
        } else {
            None
        };
        let result = if let Some(id) = id.as_ref() {
            self.consume_secret_grant_tx(&mut tx, id).await
        } else {
            Err(FedError::Forbidden(
                "No active thread grant for this execution".into(),
            ))
        };
        // Only log a known grant name, never an arbitrary caller-supplied lookup.
        let audit = sqlx::query(
            "SELECT id, secret_name, owner_address, post_seq FROM secret_leases
             WHERE site_id=$1 AND home_site=$2 AND thread_id=$3
               AND granted_at IS NOT NULL AND secret_name=$4 COLLATE NOCASE
               AND ($5 IS NULL OR id=$5)
             ORDER BY post_seq DESC LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(&name)
        .bind(&id)
        .fetch_optional(&mut *tx)
        .await?;
        // A failed freshness or execution check can still have a known
        // initiating wake. Attribution is never used to authorize a read.
        let initiator = match requester {
            Ok(address) => Some(address),
            Err(_) => sqlx::query_scalar(
                "SELECT requester_address FROM thread_wakes
                 WHERE site_id=$1 AND home_site=$2 AND thread_id=$3
                   AND wake_id=$4 AND target_membership_id=$5",
            )
            .bind(self.site_id())
            .bind(&attempt.thread.home_site)
            .bind(&attempt.thread.thread_id)
            .bind(attempt.wake_id.to_string())
            .bind(&attempt.membership_id)
            .fetch_optional(&mut *tx)
            .await?,
        };
        let steering = if agent.site == self.site_id() {
            self.secret_steering_participants_tx(&mut tx, attempt).await?
        } else {
            // Restrict peer-supplied names to actual members of this thread.
            sqlx::query_scalar(
                "SELECT DISTINCT m.member_address FROM json_each($4) j
                 JOIN thread_memberships m ON m.member_address=j.value
                 WHERE m.site_id=$1 AND m.home_site=$2 AND m.thread_id=$3
                 ORDER BY j.key",
            )
            .bind(self.site_id())
            .bind(&attempt.thread.home_site)
            .bind(&attempt.thread.thread_id)
            .bind(serde_json::to_string(peer_steering)?)
            .fetch_all(&mut *tx)
            .await?
        };
        let ua_clean: String = match &result {
            Ok((value, _, _)) if !user_agent.contains(value.as_str()) => user_agent
                .chars()
                .filter(|c| !c.is_control())
                .take(256)
                .collect(),
            _ => String::new(),
        };
        sqlx::query(
            "INSERT INTO secret_access_logs (
                id, site_id, secret_id, lease_id, accessed_at, source_ip, worker_id,
                harness, agent_address, turn_id, attempt_id, user_agent, executing_site,
                home_site, thread_id, requester_address, owner_address, post_seq, secret_name, outcome,
                steering_participants_json
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16,$17,$18,$19,$20,$21)",
        )
        .bind(new_uuid_v4_string())
        .bind(self.site_id())
        .bind(result.as_ref().ok().map(|(_, sid, _)| sid))
        .bind(audit.as_ref().map(|r| r.get::<&str, _>("id")))
        .bind(fmt_rfc3339(now))
        .bind(source_ip)
        .bind(&attempt.worker_id)
        .bind(&attempt.harness)
        .bind(agent.as_canonical())
        .bind(attempt.turn_id.to_string())
        .bind(attempt.attempt_id.to_string())
        .bind(ua_clean)
        .bind(&agent.site)
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(initiator)
        .bind(audit.as_ref().map(|r| r.get::<&str, _>("owner_address")))
        .bind(audit.as_ref().map(|r| r.get::<i64, _>("post_seq")))
        .bind(audit.as_ref().map_or("[unknown]", |r| r.get("secret_name")))
        .bind(if result.is_ok() { "granted" } else { "denied" })
        .bind(serde_json::to_string(&steering)?)
        .execute(&mut *tx)
        .await?;
        let updated = if let Ok((_, sid, owner)) = &result {
            self.load_user_secret_dto_tx(&mut tx, owner, sid, now_ms)
                .await?
        } else {
            None
        };
        tx.commit().await?;
        if let Some(dto) = updated
            && let Ok(payload) = serde_json::to_value(&dto)
        {
            self.publish_studio_event_with_audience(
                "secret_updated",
                None,
                None,
                &payload,
                crate::federation::EventAudience::user(&dto.owner_address),
            );
        }
        result.map(|(value, _, _)| value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_256_gcm_roundtrip_and_aad_binding() {
        let key = SiteSecretsKey::generate();
        let aad = secret_aad("my.lab", "sec-1", "alice@my.lab~11111111-2222-4333-8444-555555555555");
        let (ct, nonce) = key.encrypt(b"ghp_super_secret_123", &aad).unwrap();
        assert_ne!(ct, "ghp_super_secret_123");

        let pt = key.decrypt(&ct, &nonce, &aad).unwrap();
        assert_eq!(&pt[..], b"ghp_super_secret_123");

        // Swapping owner_address or secret_id in AAD must fail decryption
        let wrong_aad = secret_aad("my.lab", "sec-2", "alice@my.lab~11111111-2222-4333-8444-555555555555");
        assert!(key.decrypt(&ct, &nonce, &wrong_aad).is_err());

        // Different site secrets key must fail decryption cleanly (supporting needsUpdate: true)
        let other_key = SiteSecretsKey::generate();
        assert!(other_key.decrypt(&ct, &nonce, &aad).is_err());
    }

    #[test]
    fn secret_name_validation_enforces_identifier_syntax() {
        assert_eq!(validate_secret_name("GITEA_TOKEN").unwrap(), "GITEA_TOKEN");
        assert_eq!(validate_secret_name(" _gh_pat_2 ").unwrap(), "_gh_pat_2");
        assert!(validate_secret_name("").is_err());
        assert!(validate_secret_name("1INVALID").is_err());
        assert!(validate_secret_name("BAD-NAME").is_err());
        assert!(validate_secret_name("BAD/NAME").is_err());
        assert!(validate_secret_name(&"A".repeat(65)).is_err());
    }

    #[test]
    fn jiff_friendly_ttl_parses_minutes_vs_months_and_compound_spans() {
        // Fixed UTC anchor: 2026-03-01T00:00:00Z
        let anchor_ms: i64 = 1_772_323_200_000;

        // 'm' alone is minutes (15m = 900_000 ms)
        let (_, exp_15m) = parse_lease_ttl_expires_ms("15m", anchor_ms).unwrap();
        assert_eq!(exp_15m - anchor_ms, 15 * 60 * 1000);

        // 'mo' is calendar months (March has 31 days -> 31 * 86_400_000 ms)
        let (_, exp_1mo) = parse_lease_ttl_expires_ms("1mo", anchor_ms).unwrap();
        assert_eq!(exp_1mo - anchor_ms, 31 * 24 * 60 * 60 * 1000);

        // Compound span: 1mo1w1d1h30m = (31 + 7 + 1) days + 1.5 hours
        let (_, exp_compound) = parse_lease_ttl_expires_ms("1mo1w1d1h30m", anchor_ms).unwrap();
        let expected_delta = (39 * 24 * 60 + 90) * 60 * 1000;
        assert_eq!(exp_compound - anchor_ms, expected_delta);

        // Reject zero, negative, empty, or ambiguous ISO-8601 'P1M'
        assert!(parse_lease_ttl_expires_ms("", anchor_ms).is_err());
        assert!(parse_lease_ttl_expires_ms("0s", anchor_ms).is_err());
        assert!(parse_lease_ttl_expires_ms("-5m", anchor_ms).is_err());
        assert!(parse_lease_ttl_expires_ms("P1M", anchor_ms).is_err());
    }
}
