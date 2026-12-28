//! Native encrypted-at-rest user secrets and time-/count-bounded capability lease URLs.
//!
//! Secrets are encrypted at rest with AES-256-GCM under the site secrets key (`site-secrets.key`
//! or `CHOBITS_SECRETS_KEY_FILE` / `$CREDENTIALS_DIRECTORY/secrets-key`), bound via AEAD AAD to
//! `(site_id, secret_id, owner_address)`. Lease tokens are 256-bit CSPRNG URL-safe base64 tokens
//! stored strictly as SHA-256 digests (`token_hash`) and redeemed exclusively on the worker/agent
//! listener with an active `Authorization: Bearer <agent_token>`, recording verified
//! `(worker_id, harness, agent_address, turn_id, attempt_id, source_ip, user_agent)` audit logs.

use crate::federation::FederationEngine;
use crate::federation::crypto::sha256_hex;
use crate::federation::db::{dt_to_ms, ms_to_dt};
use crate::federation::types::{Actor, FedError, FedResult, new_uuid_v4_string};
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
        return Err(FedError::BadRequest(format!(
            "Invalid secret name '{trimmed}': must match [A-Za-z_][A-Za-z0-9_]* (e.g. GITEA_TOKEN)"
        )));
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

fn generate_lease_token() -> String {
    let mut raw = Zeroizing::new([0u8; 32]);
    rand::fill(&mut raw[..]);
    URL_SAFE_NO_PAD.encode(&*raw)
}

fn fmt_rfc3339(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Millis, true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UserSecretDto {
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
pub struct SecretLeaseDto {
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
pub struct SecretAccessDetailDto {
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
    pub name: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MintSecretLeasesReq {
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
                       AND l.revoked = 0 AND l.used_count < l.max_uses AND l.expires_at_ms > $4),
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id),
                    (SELECT COUNT(*) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id),
                    (SELECT MAX(a.accessed_at) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id)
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
                       AND l.revoked = 0 AND l.used_count < l.max_uses AND l.expires_at_ms > $3),
                    (SELECT COUNT(*) FROM secret_leases l
                     WHERE l.site_id = s.site_id AND l.secret_id = s.id),
                    (SELECT COUNT(*) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id),
                    (SELECT MAX(a.accessed_at) FROM secret_access_logs a
                     WHERE a.site_id = s.site_id AND a.secret_id = s.id)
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
            "SELECT name, description, value_ciphertext_b64, nonce_b64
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
             SET name = $4, description = $5, value_ciphertext_b64 = $6, nonce_b64 = $7, updated_at = $8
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
        .execute(&mut *tx)
        .await?;

        if target_name != cur_name {
            sqlx::query(
                "UPDATE secret_leases SET secret_name = $4
                 WHERE site_id = $1 AND owner_address = $2 AND secret_id = $3",
            )
            .bind(self.site_id())
            .bind(&owner)
            .bind(secret_id)
            .bind(&target_name)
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

        let exists: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM user_secrets WHERE site_id = $1 AND owner_address = $2 AND id = $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .fetch_optional(self.db.pool())
        .await?;
        if exists.is_none() {
            return Err(FedError::NotFound(format!(
                "Secret '{secret_id}' not found"
            )));
        }

        let lease_rows = sqlx::query(
            "SELECT id, secret_id, secret_name, ttl_spec, max_uses, used_count,
                    expires_at_ms, revoked, created_at
             FROM secret_leases
             WHERE site_id = $1 AND owner_address = $2 AND secret_id = $3
             ORDER BY created_at DESC
             LIMIT 100",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(secret_id)
        .fetch_all(self.db.pool())
        .await?;

        let leases = lease_rows
            .into_iter()
            .map(|r| {
                let max_uses: i64 = r.get(4);
                let used_count: i64 = r.get(5);
                let expires_at_ms: i64 = r.get(6);
                let revoked = r.get::<i64, _>(7) != 0;
                SecretLeaseDto {
                    id: r.get(0),
                    secret_id: r.get(1),
                    secret_name: r.get(2),
                    ttl_spec: r.get(3),
                    max_uses,
                    used_count,
                    expires_at: fmt_rfc3339(ms_to_dt(expires_at_ms)),
                    revoked,
                    status: lease_status(revoked, used_count, max_uses, expires_at_ms, now_ms)
                        .to_owned(),
                    created_at: r.get(8),
                }
            })
            .collect();

        let access_rows = sqlx::query(
            "SELECT a.id, a.secret_id, a.lease_id, a.accessed_at, a.source_ip,
                    a.worker_id, a.harness, a.agent_address, a.turn_id, a.attempt_id,
                    a.user_agent, l.used_count, l.max_uses
             FROM secret_access_logs a
             JOIN secret_leases l ON l.id = a.lease_id
             WHERE a.site_id = $1 AND a.secret_id = $2
             ORDER BY a.accessed_at DESC
             LIMIT 200",
        )
        .bind(self.site_id())
        .bind(secret_id)
        .fetch_all(self.db.pool())
        .await?;

        let accesses = access_rows
            .into_iter()
            .map(|r| SecretAccessLogDto {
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

        Ok(SecretAccessDetailDto {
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
        let target_agent = req
            .target_agent_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let bound_wake = req
            .wake_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let mut minted = Vec::with_capacity(req.secret_ids.len());
        let mut updated_dtos = Vec::with_capacity(req.secret_ids.len());

        for raw_secret_id in &req.secret_ids {
            let sid = raw_secret_id.trim();
            if sid.is_empty() {
                return Err(FedError::BadRequest("secretId must not be empty".into()));
            }
            let row = sqlx::query(
                "SELECT name, value_ciphertext_b64, nonce_b64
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
            let raw_token = generate_lease_token();
            let token_hash = sha256_hex(raw_token.as_bytes());

            sqlx::query(
                "INSERT INTO secret_leases (
                    id, site_id, secret_id, secret_name, owner_address, token_hash,
                    ttl_spec, max_uses, used_count, expires_at_ms, revoked,
                    home_site, thread_id, target_agent_address, wake_id, post_seq, created_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0, $9, 0, $10, $11, $12, $13, $14, $15)",
            )
            .bind(&lease_id)
            .bind(self.site_id())
            .bind(sid)
            .bind(&secret_name)
            .bind(&owner)
            .bind(&token_hash)
            .bind(&ttl_spec)
            .bind(req.max_uses)
            .bind(expires_at_ms)
            .bind(bound_home_site.as_deref())
            .bind(bound_thread_id.as_deref())
            .bind(target_agent.as_deref())
            .bind(bound_wake.as_deref())
            .bind(req.post_seq)
            .bind(&now_str)
            .execute(&mut *tx)
            .await?;

            minted.push(MintedSecretLeaseDto {
                lease_id,
                secret_id: sid.to_owned(),
                // Return safe reference only; raw capability tokens stay local to bound executions (Finding 5).
                uri: format!("chobits-secret-ref://{secret_name}"),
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
                    expires_at_ms, created_at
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
             SET revoked = 1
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

    /// Redeem a leased secret capability token on the worker/agent listener, requiring a live
    /// attempt-scoped `AttemptTokenContext` (`Authorization: Bearer <agent_token>`).
    pub async fn redeem_secret_lease(
        &self,
        lease_token: &str,
        attempt: &AttemptTokenContext,
        source_ip: &str,
        user_agent: &str,
    ) -> FedResult<Zeroizing<String>> {
        let trimmed = lease_token.trim();
        if trimmed.len() < 16 || trimmed.len() > 128 {
            return Err(FedError::NotFound("Secret lease not found".into()));
        }
        let token_hash = sha256_hex(trimmed.as_bytes());
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let now_str = fmt_rfc3339(now);

        let mut tx = self.db.begin_write().await?;
        let lease_row = sqlx::query(
            "SELECT l.id, l.secret_id, l.owner_address, l.max_uses, l.used_count,
                    l.expires_at_ms, l.revoked, l.home_site, l.thread_id,
                    l.target_agent_address, l.wake_id, l.post_seq,
                    s.value_ciphertext_b64, s.nonce_b64
             FROM secret_leases l
             JOIN user_secrets s ON s.id = l.secret_id AND s.site_id = l.site_id
             WHERE l.site_id = $1 AND l.token_hash = $2",
        )
        .bind(self.site_id())
        .bind(&token_hash)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Secret lease not found".into()))?;

        let lease_id: String = lease_row.get(0);
        let secret_id: String = lease_row.get(1);
        let owner_address: String = lease_row.get(2);
        let max_uses: i64 = lease_row.get(3);
        let used_count: i64 = lease_row.get(4);
        let expires_at_ms: i64 = lease_row.get(5);
        let revoked = lease_row.get::<i64, _>(6) != 0;
        let bound_home: Option<String> = lease_row.get(7);
        let bound_tid: Option<String> = lease_row.get(8);
        let bound_agent: Option<String> = lease_row.get(9);
        let bound_wake: Option<String> = lease_row.get(10);
        let bound_post_seq: Option<i64> = lease_row.get(11);
        let ct: &str = lease_row.get(12);
        let nonce: &str = lease_row.get(13);

        if revoked {
            return Err(FedError::Gone("Secret lease has been revoked".into()));
        }
        if now_ms >= expires_at_ms {
            return Err(FedError::Gone("Secret lease has expired".into()));
        }
        if used_count >= max_uses {
            return Err(FedError::Gone(
                "Secret lease access count limit has been reached".into(),
            ));
        }
        // Unified strict recipient, owner, ThreadRef, and trigger binding (R07, S §§1.1, 2.1).
        match (bound_home.as_deref(), bound_tid.as_deref()) {
            (Some(hs), Some(tid))
                if hs == attempt.thread.home_site && tid == attempt.thread.thread_id => {}
            _ => {
                return Err(FedError::Forbidden(
                    "Secret lease is not bound to this executing thread".into(),
                ));
            }
        }
        let Some(ref req_agent) = bound_agent else {
            return Err(FedError::Forbidden(
                "Secret lease must specify an explicit target agent recipient".into(),
            ));
        };
        if !req_agent.eq_ignore_ascii_case(&attempt.conversation_address.as_canonical()) {
            return Err(FedError::Forbidden(
                "Secret lease is not authorized for this executing agent".into(),
            ));
        }
        let wake_str = attempt.wake_id.hyphenated().to_string();
        if bound_wake.is_none() && bound_post_seq.is_none() {
            return Err(FedError::Forbidden(
                "Secret lease is not bound to a concrete triggering wake or post".into(),
            ));
        }
        if let Some(ref req_wake) = bound_wake
            && req_wake != &wake_str
        {
            return Err(FedError::Forbidden(
                "Secret lease is not bound to this wake".into(),
            ));
        }
        if let Some(req_seq) = bound_post_seq
            && attempt.post_seq != Some(req_seq)
        {
            return Err(FedError::Forbidden(
                "Secret lease is not bound to this triggering post".into(),
            ));
        }
        let requester_addr: String = sqlx::query_scalar(
            "SELECT requester_address FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
        )
        .bind(self.site_id())
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(&wake_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::Forbidden("Originating wake not found".into()))?;
        if !owner_address.eq_ignore_ascii_case(&requester_addr) {
            return Err(FedError::Forbidden(
                "Secret lease owner does not match the triggering post author".into(),
            ));
        }
        let active_member: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(member_address) = lower($4) AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(attempt.conversation_address.as_canonical())
        .fetch_optional(&mut *tx)
        .await?;
        if active_member.is_none()
            || !self
                .owner_has_active_thread_access_tx(&mut *tx, &attempt.thread, &owner_address)
                .await?
        {
            return Err(FedError::Forbidden(
                "Secret lease owner or agent no longer has active thread access".into(),
            ));
        }

        let aad = secret_aad(self.site_id(), &secret_id, &owner_address);
        let raw_bytes = self.secrets_key.decrypt(ct, nonce, &aad).map_err(|_| {
            FedError::conflict(
                "Secret cannot be decrypted with the current site secrets key; owner must rotate its value",
            )
        })?;
        let raw_secret = Zeroizing::new(
            std::str::from_utf8(&raw_bytes)
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Invalid UTF-8 secret: {e}")))?
                .to_owned(),
        );

        let upd = sqlx::query(
            "UPDATE secret_leases
             SET used_count = used_count + 1
             WHERE site_id = $1 AND id = $2
               AND revoked = 0 AND expires_at_ms > $3 AND used_count < max_uses",
        )
        .bind(self.site_id())
        .bind(&lease_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        if upd.rows_affected() == 0 {
            return Err(FedError::Gone(
                "Secret lease expired or exhausted".into(),
            ));
        }

        let log_id = new_uuid_v4_string();
        let ua_clean: String = user_agent
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect();
        sqlx::query(
            "INSERT INTO secret_access_logs (
                id, site_id, secret_id, lease_id, accessed_at, source_ip,
                worker_id, harness, agent_address, turn_id, attempt_id, user_agent
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&log_id)
        .bind(self.site_id())
        .bind(&secret_id)
        .bind(&lease_id)
        .bind(&now_str)
        .bind(source_ip)
        .bind(&attempt.worker_id)
        .bind(&attempt.harness)
        .bind(attempt.conversation_address.as_canonical())
        .bind(attempt.turn_id.hyphenated().to_string())
        .bind(attempt.attempt_id.hyphenated().to_string())
        .bind(&ua_clean)
        .execute(&mut *tx)
        .await?;

        let updated_secret = self
            .load_user_secret_dto_tx(&mut *tx, &owner_address, &secret_id, now_ms)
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
                crate::federation::EventAudience::user(&owner_address),
            );
        }

        Ok(raw_secret)
    }

    /// Check whether `owner_address` currently holds active thread access (creator, active member,
    /// or home project role) without relying on cached grants (R07).
    pub(crate) async fn owner_has_active_thread_access_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        thread: &crate::federation::types::ThreadRef,
        owner_address: &str,
    ) -> FedResult<bool> {
        let active_mem: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(member_address) = lower($4) AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(owner_address)
        .fetch_optional(&mut *tx)
        .await?;
        if active_mem.is_some() {
            return Ok(true);
        }
        if thread.home_site == self.site_id() {
            let trow = sqlx::query(
                "SELECT creator, project_id FROM threads
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(tr) = trow {
                let creator: String = tr.try_get("creator")?;
                if creator.eq_ignore_ascii_case(owner_address) {
                    return Ok(true);
                }
                let pid: Option<String> = tr.try_get("project_id")?;
                if let Some(pid) = pid.filter(|s| !s.trim().is_empty()) {
                    let pm: Option<i64> = sqlx::query_scalar(
                        "SELECT 1 FROM project_members
                         WHERE project_id = $1 AND lower(address) = lower($2)
                         LIMIT 1",
                    )
                    .bind(&pid)
                    .bind(owner_address)
                    .fetch_optional(&mut *tx)
                    .await?;
                    if pm.is_some() {
                        return Ok(true);
                    }
                }
            }
        }
        Ok(false)
    }

    /// Single shared authorization predicate for BOTH listing secret leases on `/worker/claim`
    /// AND redeeming secret leases via `/agent/secrets/*` (R07, S §§1.1, 2.1).
    /// Requires explicit recipient (`target_agent_address` non-null, NO wildcard), matching owner
    /// (triggering requester), active owner & agent membership, and concrete trigger binding
    /// (`wake_id` or `post_seq`).
    pub(crate) async fn list_authorized_secret_leases_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        thread: &crate::federation::types::ThreadRef,
        agent_address: &str,
        wake_id: &str,
        post_seq: Option<i64>,
        requester_address: &str,
        name_filter: Option<&str>,
        now_ms: i64,
    ) -> FedResult<Vec<(String, String, String, String, String, String)>> {
        let active_member: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(member_address) = lower($4) AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(agent_address)
        .fetch_optional(&mut *tx)
        .await?;
        if active_member.is_none() {
            return Ok(Vec::new());
        }
        if !self
            .owner_has_active_thread_access_tx(tx, thread, requester_address)
            .await?
        {
            return Ok(Vec::new());
        }

        let rows = if let Some(name) = name_filter {
            sqlx::query(
                "SELECT l.id, l.secret_id, l.secret_name, l.owner_address, s.value_ciphertext_b64, s.nonce_b64
                 FROM secret_leases l
                 JOIN user_secrets s ON s.id = l.secret_id AND s.site_id = l.site_id
                 WHERE l.site_id = $1
                   AND l.home_site = $2 AND l.thread_id = $3
                   AND lower(l.secret_name) = lower($4)
                   AND l.revoked = 0 AND l.expires_at_ms > $5 AND l.used_count < l.max_uses
                   AND l.target_agent_address IS NOT NULL
                   AND lower(l.target_agent_address) = lower($6)
                   AND lower(l.owner_address) = lower($7)
                   AND (l.wake_id IS NOT NULL OR l.post_seq IS NOT NULL)
                   AND (l.wake_id IS NULL OR l.wake_id = $8)
                   AND (l.post_seq IS NULL OR ($9 IS NOT NULL AND l.post_seq = $9))
                 ORDER BY l.created_at DESC",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(name)
            .bind(now_ms)
            .bind(agent_address)
            .bind(requester_address)
            .bind(wake_id)
            .bind(post_seq)
            .fetch_all(&mut *tx)
            .await?
        } else {
            sqlx::query(
                "SELECT l.id, l.secret_id, l.secret_name, l.owner_address, s.value_ciphertext_b64, s.nonce_b64
                 FROM secret_leases l
                 JOIN user_secrets s ON s.id = l.secret_id AND s.site_id = l.site_id
                 WHERE l.site_id = $1
                   AND l.home_site = $2 AND l.thread_id = $3
                   AND l.revoked = 0 AND l.expires_at_ms > $4 AND l.used_count < l.max_uses
                   AND l.target_agent_address IS NOT NULL
                   AND lower(l.target_agent_address) = lower($5)
                   AND lower(l.owner_address) = lower($6)
                   AND (l.wake_id IS NOT NULL OR l.post_seq IS NOT NULL)
                   AND (l.wake_id IS NULL OR l.wake_id = $7)
                   AND (l.post_seq IS NULL OR ($8 IS NOT NULL AND l.post_seq = $8))
                 ORDER BY l.created_at DESC",
            )
            .bind(self.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(now_ms)
            .bind(agent_address)
            .bind(requester_address)
            .bind(wake_id)
            .bind(post_seq)
            .fetch_all(&mut *tx)
            .await?
        };

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push((
                r.try_get("id")?,
                r.try_get("secret_id")?,
                r.try_get("secret_name")?,
                r.try_get("owner_address")?,
                r.try_get("value_ciphertext_b64")?,
                r.try_get("nonce_b64")?,
            ));
        }
        Ok(out)
    }

    /// Redeem an active secret lease strictly bound to `(ThreadRef, agent, owner/requester, trigger)`
    /// by secret name, using the exact same authorization predicate as `/worker/claim` (R07).
    pub async fn redeem_bound_secret_by_name(
        &self,
        secret_name: &str,
        attempt: &AttemptTokenContext,
        source_ip: &str,
        user_agent: &str,
    ) -> FedResult<Zeroizing<String>> {
        let name = secret_name.trim().trim_start_matches('$');
        if name.is_empty() || name.len() > 128 {
            return Err(FedError::BadRequest("Invalid secret name".into()));
        }
        let now = Utc::now();
        let now_ms = dt_to_ms(now);
        let now_str = fmt_rfc3339(now);
        let wake_str = attempt.wake_id.hyphenated().to_string();
        let agent_canon = attempt.conversation_address.as_canonical();

        let mut tx = self.db.begin_write().await?;
        let requester_addr: String = sqlx::query_scalar(
            "SELECT requester_address FROM thread_wakes
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4",
        )
        .bind(self.site_id())
        .bind(&attempt.thread.home_site)
        .bind(&attempt.thread.thread_id)
        .bind(&wake_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::Forbidden("Originating wake not found".into()))?;

        let matches = self
            .list_authorized_secret_leases_tx(
                &mut *tx,
                &attempt.thread,
                &agent_canon,
                &wake_str,
                attempt.post_seq,
                &requester_addr,
                Some(name),
                now_ms,
            )
            .await?;

        if matches.is_empty() {
            return Err(FedError::Forbidden(format!(
                "No active secret lease for '{name}' is bound to this execution"
            )));
        }
        if matches.len() > 1 {
            return Err(FedError::with_code(
                409,
                "ambiguous_secret_name",
                format!("Multiple active secret leases match '{name}' for this execution"),
                None,
            ));
        }

        let (lease_id, secret_id, _sname, owner_address, ct, nonce) = matches.into_iter().next().unwrap();

        let aad = secret_aad(self.site_id(), &secret_id, &owner_address);
        let raw_bytes = self.secrets_key.decrypt(&ct, &nonce, &aad).map_err(|_| {
            FedError::conflict(
                "Secret cannot be decrypted with the current site secrets key; owner must rotate its value",
            )
        })?;
        let raw_secret = Zeroizing::new(
            std::str::from_utf8(&raw_bytes)
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Invalid UTF-8 secret: {e}")))?
                .to_owned(),
        );

        let upd = sqlx::query(
            "UPDATE secret_leases
             SET used_count = used_count + 1
             WHERE site_id = $1 AND id = $2
               AND revoked = 0 AND expires_at_ms > $3 AND used_count < max_uses",
        )
        .bind(self.site_id())
        .bind(&lease_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        if upd.rows_affected() == 0 {
            return Err(FedError::Gone("Secret lease expired or exhausted".into()));
        }

        let log_id = new_uuid_v4_string();
        let ua_clean: String = user_agent
            .chars()
            .filter(|c| !c.is_control())
            .take(256)
            .collect();
        sqlx::query(
            "INSERT INTO secret_access_logs (
                id, site_id, secret_id, lease_id, accessed_at, source_ip,
                worker_id, harness, agent_address, turn_id, attempt_id, user_agent
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&log_id)
        .bind(self.site_id())
        .bind(&secret_id)
        .bind(&lease_id)
        .bind(&now_str)
        .bind(source_ip)
        .bind(&attempt.worker_id)
        .bind(&attempt.harness)
        .bind(&agent_canon)
        .bind(attempt.turn_id.hyphenated().to_string())
        .bind(attempt.attempt_id.hyphenated().to_string())
        .bind(&ua_clean)
        .execute(&mut *tx)
        .await?;

        let updated_secret = self
            .load_user_secret_dto_tx(&mut *tx, &owner_address, &secret_id, now_ms)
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
                crate::federation::EventAudience::user(&owner_address),
            );
        }

        Ok(raw_secret)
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
