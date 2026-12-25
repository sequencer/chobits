//! Unified message submission, destination delivery, deduplication, verbatim ML-DSA-44
//! verification, edit/withdraw controls, and result correlation (`docs/server-spec.md` §2.2, §4.1–4.2).

use crate::federation::FederationEngine;
use crate::federation::blobs::{
    BlobStore, INLINE_ATTACHMENT_THRESHOLD_BYTES, extract_chobits_file_refs, guess_media_type,
    sanitize_attachment_name,
};
use crate::federation::crypto::{
    attachments_hash, authorized_content_hash, extract_raw_json_member, intent_hash_for_message,
    recipients_hash, sha256_hex, verify_signed_envelope, verify_signed_envelope_verbatim,
    verify_signed_peer_control, verify_signed_peer_control_verbatim, verify_signed_receipt,
    verify_signed_receipt_verbatim, wire_content_hash_edited,
};
use crate::federation::db::{dt_to_ms, ms_to_dt, parse_json, parse_uuid, to_json};
use crate::federation::gate::{AuthMetadataSource, StudioWakeContext};
use crate::federation::peering::AgentAccessDecision;
use crate::federation::types::{
    Actor, Address, AttachmentManifest, AttachmentUpload, CorrespondentKind, DeliveryReceipt,
    ENVELOPE_VERSION, Envelope, FedError, FedResult, MessageKind, Payload, PeerControlActionKind,
    PeerControlPayload, SenderState, SignedEnvelope, TurnOutcome, same_account_id,
};
pub use crate::federation::types::{PeerInboxPayload, SignedPeerControl, SignedReceipt};
use crate::federation::worker_api::ExpiryScope;
use axum::body::{Body, Bytes};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::str::FromStr;
use tokio::io::AsyncWriteExt;
use tokio_stream::{StreamExt, wrappers::ReceiverStream};
use uuid::Uuid;

/// 24-hour TTL for HTTP `Idempotency-Key` entries (§2.2).
pub const IDEMPOTENCY_TTL_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitMessageRequest {
    #[serde(default)]
    pub idempotency_key: Option<String>,
    pub to: Vec<Address>,
    #[serde(default)]
    pub cc: Vec<Address>,
    #[serde(default)]
    pub in_reply_to: Option<String>,
    #[serde(default)]
    pub references: Vec<String>,
    #[serde(default)]
    pub expires_at: Option<DateTime<Utc>>,
    pub kind: MessageKind,
    pub payload: Payload,
    #[serde(default)]
    pub attachments: Vec<AttachmentUpload>,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentManifest>,
    #[serde(default)]
    pub hold_outbound: bool,
    #[serde(default)]
    pub hold_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OriginDeliveryStatus {
    pub delivery_id: Uuid,
    pub recipient: Address,
    pub role: String,
    pub state: SenderState,
    pub raw_status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_receipt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bound_child_address: Option<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replacement_address: Option<Address>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending_request_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub admitted_turn_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result_message_id: Option<String>,
    pub result_verified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hold_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmitMessageResponse {
    pub message_id: String,
    pub origin_site: String,
    pub from: Address,
    pub content_hash: String,
    pub deliveries: Vec<OriginDeliveryStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditPendingRequestBody {
    pub payload: Payload,
    #[serde(default)]
    pub attachments: Vec<AttachmentUpload>,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentManifest>,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub action_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditPendingResponse {
    pub confirmed: bool,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invalidated_holds: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WithdrawPendingResponse {
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteControlBody {
    pub action: PeerControlActionKind,
    pub target_recipient: Address,
    pub message_id: String,
    #[serde(default)]
    pub expected_revision: Option<u64>,
    #[serde(default)]
    pub payload: Option<Payload>,
    #[serde(default)]
    pub attachments: Vec<AttachmentUpload>,
    #[serde(default)]
    pub attachment_refs: Vec<AttachmentManifest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudioWakeSubmitResult {
    pub message_id: String,
    pub delivery_seq: i64,
    pub pending_request_id: Uuid,
    pub hold_id: Option<Uuid>,
    pub admitted_turn_id: Option<Uuid>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailboxEntry {
    pub seq: i64,
    pub receipt_id: Uuid,
    pub origin_site: String,
    pub message_id: String,
    pub from: Address,
    pub delivery_role: String,
    pub kind: MessageKind,
    pub in_reply_to: Option<String>,
    pub bound_child_address: Option<Address>,
    pub payload: Payload,
    pub attachments: Vec<AttachmentManifest>,
    pub issued_at: DateTime<Utc>,
    pub received_at: DateTime<Utc>,
}

pub(crate) struct VerifiedAttachment {
    pub manifest: AttachmentManifest,
    pub bytes: Vec<u8>,
}

pub(crate) fn validate_idempotency_key(raw: &str) -> FedResult<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed.bytes().all(|b| (0x20..=0x7E).contains(&b))
    {
        return Err(FedError::BadRequest(
            "Idempotency-Key must be 1..=128 printable ASCII characters".into(),
        ));
    }
    Ok(trimmed)
}

pub(crate) fn verify_attachments(
    uploads: &[AttachmentUpload],
    expected_manifests: Option<&[AttachmentManifest]>,
) -> FedResult<Vec<VerifiedAttachment>> {
    let mut verified = Vec::with_capacity(uploads.len());
    let mut by_sha = BTreeMap::new();
    for upload in uploads {
        let bytes = STANDARD
            .decode(upload.content_b64.trim())
            .map_err(|_| {
                FedError::BadRequest(format!("Invalid base64 in attachment {}", upload.name))
            })?;
        let computed = sha256_hex(&bytes);
        if computed != upload.sha256 {
            return Err(FedError::BadRequest(format!(
                "Attachment {} SHA-256 mismatch: expected {}, got {}",
                upload.name, upload.sha256, computed
            )));
        }
        let manifest = AttachmentManifest {
            name: upload.name.clone(),
            media_type: upload.media_type.clone(),
            size_bytes: bytes.len() as u64,
            sha256: computed.clone(),
        };
        by_sha.insert(computed, (manifest.clone(), bytes.clone()));
        verified.push(VerifiedAttachment { manifest, bytes });
    }
    if let Some(expected) = expected_manifests {
        for exp in expected {
            match by_sha.get(&exp.sha256) {
                None => {
                    return Err(FedError::BadRequest(format!(
                        "Missing attachment bytes for manifest entry {} ({})",
                        exp.name, exp.sha256
                    )));
                }
                Some((actual, _)) => {
                    if actual.size_bytes != exp.size_bytes {
                        return Err(FedError::BadRequest(format!(
                            "Attachment {} size mismatch: expected {}, got {}",
                            exp.name, exp.size_bytes, actual.size_bytes
                        )));
                    }
                }
            }
        }
    }
    Ok(verified)
}

pub(crate) async fn store_attachments_tx(
    tx: &mut SqliteConnection,
    site_id: &str,
    manifests: &[AttachmentManifest],
) -> FedResult<()> {
    for att in manifests {
        let size = i64::try_from(att.size_bytes)
            .map_err(|_| FedError::BadRequest("Attachment size overflow".into()))?;
        sqlx::query(
            "INSERT INTO fed_attachments (site_id, sha256, media_type, size_bytes)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (site_id, sha256) DO NOTHING",
        )
        .bind(site_id)
        .bind(&att.sha256)
        .bind(&att.media_type)
        .bind(size)
        .execute(&mut *tx)
        .await?;
    }
    Ok(())
}

pub(crate) fn inline_uploads_within_threshold(
    uploads: &[AttachmentUpload],
    manifests: &[AttachmentManifest],
) -> Vec<AttachmentUpload> {
    uploads
        .iter()
        .filter(|u| {
            manifests
                .iter()
                .find(|m| m.sha256 == u.sha256)
                .is_some_and(|m| m.size_bytes <= INLINE_ATTACHMENT_THRESHOLD_BYTES)
        })
        .cloned()
        .collect()
}

fn rejected_receipt(
    origin_site: String,
    message_id: String,
    local_recipient: Address,
    delivery_role: String,
    content_hash: String,
) -> DeliveryReceipt {
    DeliveryReceipt {
        receipt_id: Uuid::new_v4(),
        receipt_seq: 1,
        origin_site,
        message_id,
        local_recipient,
        delivery_role,
        content_hash,
        status: "rejected".into(),
        pending_request_id: None,
        bound_child_address: None,
        replacement_address: None,
        admitted_turn_id: None,
        hold_id: None,
        received_at: Utc::now(),
    }
}

pub(crate) fn attachment_names_json(attachments: &[AttachmentManifest]) -> String {
    let names: Vec<&str> = attachments.iter().map(|a| a.name.as_str()).collect();
    serde_json::to_string(&names).unwrap_or_else(|_| "[]".into())
}

impl FederationEngine {
    pub(crate) async fn is_cross_site_gate_enabled_tx(
        &self,
        conn: &mut SqliteConnection,
    ) -> FedResult<bool> {
        let flag: Option<i64> = sqlx::query_scalar(
            "SELECT gate_cross_site FROM studio_gate_policy WHERE site_id = $1",
        )
        .bind(self.site_id())
        .fetch_optional(&mut *conn)
        .await?;
        Ok(flag.map(|v| v != 0).unwrap_or(true))
    }

    pub(crate) async fn local_site_admin_addresses_tx(
        &self,
        conn: &mut SqliteConnection,
    ) -> FedResult<Vec<String>> {
        Ok(sqlx::query_scalar::<_, String>(
            "SELECT address FROM fed_users
             WHERE site_id = $1 AND is_admin != 0 AND archived = 0
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .fetch_all(&mut *conn)
        .await?)
    }

    pub(crate) async fn lookup_correspondent_harness_tx(
        &self,
        conn: &mut SqliteConnection,
        addr_canonical: &str,
    ) -> String {
        if let Ok(Some(h)) = sqlx::query_scalar::<_, String>(
            "SELECT harness FROM studio_agents WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(addr_canonical)
        .fetch_optional(&mut *conn)
        .await
            && !h.trim().is_empty()
        {
            return h;
        }
        sqlx::query_scalar::<_, String>(
            "SELECT COALESCE(last_harness, '') FROM fed_correspondents
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(addr_canonical)
        .fetch_optional(&mut *conn)
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    }

    /// Store raw bytes in OpenDAL and record metadata in `CommittedBlobs` (`fed_attachments`).
    pub async fn put_blob(
        &self,
        media_type: &str,
        name: &str,
        bytes: Vec<u8>,
    ) -> FedResult<AttachmentManifest> {
        if (bytes.len() as u64) > self.config.max_blob_bytes {
            return Err(FedError::PayloadTooLarge(format!(
                "Blob exceeds maximum allowed size of {} bytes",
                self.config.max_blob_bytes
            )));
        }
        let sha256 = sha256_hex(&bytes);
        let size_bytes = bytes.len() as u64;
        let media_type_clean = if media_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            media_type.trim()
        };
        let name_clean = if name.trim().is_empty() {
            sha256.as_str()
        } else {
            name.trim()
        };

        self.blobs.put_verified(&sha256, &bytes).await?;

        let manifest = AttachmentManifest {
            name: name_clean.to_owned(),
            media_type: media_type_clean.to_owned(),
            size_bytes,
            sha256,
        };
        let mut tx = self.db.begin_write().await?;
        store_attachments_tx(&mut *tx, self.site_id(), std::slice::from_ref(&manifest)).await?;
        tx.commit().await?;
        Ok(manifest)
    }

    /// Retrieve `(media_type, bytes)` for a known SHA-256 blob from OpenDAL.
    pub async fn get_blob(&self, sha256: &str) -> FedResult<Option<(String, Vec<u8>)>> {
        let lower = sha256.trim().to_ascii_lowercase();
        let Some(media_type) = sqlx::query_scalar::<_, String>(
            "SELECT media_type FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
        )
        .bind(self.site_id())
        .bind(&lower)
        .fetch_optional(self.db.pool())
        .await?
        else {
            return Ok(None);
        };

        Ok(self
            .blobs
            .get_verified(&lower)
            .await?
            .map(|bytes| (media_type, bytes)))
    }

    /// Return `(media_type, size_bytes)` for a known SHA-256 blob in `CommittedBlobs`.
    pub async fn stat_blob(&self, sha256: &str) -> FedResult<Option<(String, u64)>> {
        let lower = sha256.trim().to_ascii_lowercase();
        let _ = BlobStore::blob_key(&lower)?;
        let Some(media_type) = sqlx::query_scalar::<_, String>(
            "SELECT media_type FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
        )
        .bind(self.site_id())
        .bind(&lower)
        .fetch_optional(self.db.pool())
        .await?
        else {
            return Ok(None);
        };
        let Some(size_bytes) = self.blobs.stat_size(&lower).await? else {
            return Ok(None);
        };
        Ok(Some((media_type, size_bytes)))
    }

    /// Open a streaming download `(media_type, size_bytes, chunk_stream)` for HTTP routes.
    pub async fn open_blob_stream(
        &self,
        sha256: &str,
    ) -> FedResult<Option<(String, u64, ReceiverStream<std::result::Result<Bytes, std::io::Error>>)>>
    {
        let lower = sha256.trim().to_ascii_lowercase();
        let _ = BlobStore::blob_key(&lower)?;
        let Some(media_type) = sqlx::query_scalar::<_, String>(
            "SELECT media_type FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
        )
        .bind(self.site_id())
        .bind(&lower)
        .fetch_optional(self.db.pool())
        .await?
        else {
            return Ok(None);
        };
        Ok(self
            .blobs
            .open_chunk_stream(&lower)
            .await?
            .map(|(size_bytes, stream)| (media_type, size_bytes, stream)))
    }

    /// Stream an HTTP request body to a temp file, ingest it via OpenDAL, and record `CommittedBlobs`.
    pub async fn put_blob_from_body(
        &self,
        media_type: &str,
        name: &str,
        body: Body,
    ) -> FedResult<AttachmentManifest> {
        let max_bytes = self.config.max_blob_bytes;
        let temp = tempfile::NamedTempFile::new()
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Create temp upload file: {e}")))?;
        let (std_file, temp_path) = temp.into_parts();
        let mut out = tokio::fs::File::from_std(std_file);
        let mut stream = body.into_data_stream();
        let mut total_bytes = 0u64;

        let write_res: FedResult<()> = async {
            while let Some(chunk_res) = StreamExt::next(&mut stream).await {
                let chunk = chunk_res.map_err(|e| {
                    FedError::BadRequest(format!("Failed reading upload body stream: {e}"))
                })?;
                total_bytes = total_bytes
                    .checked_add(chunk.len() as u64)
                    .ok_or_else(|| FedError::PayloadTooLarge("Upload size overflow".into()))?;
                if total_bytes > max_bytes {
                    return Err(FedError::PayloadTooLarge(format!(
                        "Uploaded blob exceeds maximum allowed size of {max_bytes} bytes"
                    )));
                }
                out.write_all(&chunk)
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
            }
            out.flush()
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            Ok(())
        }
        .await;

        drop(out);
        if let Err(err) = write_res {
            let _ = temp_path.close();
            return Err(err);
        }

        let put_res = self
            .blobs
            .put_file_streaming(&temp_path, None, max_bytes)
            .await;
        let _ = temp_path.close();
        let (sha256, size_bytes) = put_res?;

        let media_type_clean = if media_type.trim().is_empty() {
            "application/octet-stream"
        } else {
            media_type.trim()
        };
        let name_clean = if name.trim().is_empty() {
            sha256.as_str()
        } else {
            name.trim()
        };
        let manifest = AttachmentManifest {
            name: sanitize_attachment_name(name_clean),
            media_type: media_type_clean.to_owned(),
            size_bytes,
            sha256,
        };
        let mut tx = self.db.begin_write().await?;
        store_attachments_tx(&mut *tx, self.site_id(), std::slice::from_ref(&manifest)).await?;
        tx.commit().await?;
        Ok(manifest)
    }

    /// Resolve a conversation or thread's workspace directory on disk (`<workspaces_dir>/<slug>`).
    pub fn conversation_workspace_dir(&self, workspace_key: &str) -> FedResult<PathBuf> {
        let root = self.config.workspaces_dir.as_ref().ok_or_else(|| {
            FedError::BadRequest(
                "Conversation workspaces are not configured on this site; cannot resolve workspace attachments".into(),
            )
        })?;
        let slug = crate::federation::blobs::slugify_workspace_key(workspace_key)?;
        Ok(root.join(slug))
    }

    #[allow(dead_code)]
    pub(crate) fn workspace_key_for_input_snapshot(
        input_snapshot_json: &str,
        fallback_workspace_id: &str,
    ) -> String {
        if let Ok(val) = serde_json::from_str::<Value>(input_snapshot_json)
            && let Some(tid) = val
                .get("payload")
                .and_then(|p| p.get("metadata"))
                .and_then(|m| m.get("studio_thread_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
        {
            return tid.to_owned();
        }
        fallback_workspace_id.to_owned()
    }

    /// Validate, stream-hash, deduplicate, and register a file from a contained workspace.
    pub async fn import_workspace_file(
        &self,
        workspace_key: &str,
        raw_rel: &str,
        explicit_name: Option<&str>,
        explicit_media_type: Option<&str>,
    ) -> FedResult<AttachmentManifest> {
        let ws_dir = self.conversation_workspace_dir(workspace_key)?;
        let resolved = crate::federation::blobs::resolve_workspace_file(&ws_dir, raw_rel)?;
        let (sha256, size_bytes) = self
            .blobs
            .put_file_streaming(&resolved, None, self.config.max_blob_bytes)
            .await?;

        let fallback_name = resolved
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("attachment.bin");
        let chosen_name = explicit_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(fallback_name);
        let safe_name = sanitize_attachment_name(chosen_name);
        let media_type = explicit_media_type
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| guess_media_type(&safe_name))
            .to_owned();

        let manifest = AttachmentManifest {
            name: safe_name,
            media_type,
            size_bytes,
            sha256,
        };
        let mut tx = self.db.begin_write().await?;
        store_attachments_tx(&mut *tx, self.site_id(), std::slice::from_ref(&manifest)).await?;
        tx.commit().await?;
        Ok(manifest)
    }

    /// Rewrite `chobits-file://` references for MCP/Studio callers (NEVER for human `POST /fed/v1/messages`).
    pub async fn rewrite_outbound_file_refs(
        &self,
        workspace_key: &str,
        text: &str,
    ) -> FedResult<(String, Vec<AttachmentManifest>)> {
        let refs = extract_chobits_file_refs(text);
        if refs.is_empty() {
            return Ok((text.to_string(), Vec::new()));
        }

        let mut cache: std::collections::HashMap<String, AttachmentManifest> =
            std::collections::HashMap::new();
        let mut manifests = Vec::new();
        let mut seen_sha = BTreeSet::new();
        let mut out = String::with_capacity(text.len());
        let mut last = 0usize;

        for r in refs {
            let manifest = if let Some(cached) = cache.get(&r.rel_path) {
                cached.clone()
            } else {
                let imported = self
                    .import_workspace_file(workspace_key, &r.rel_path, None, None)
                    .await?;
                cache.insert(r.rel_path.clone(), imported.clone());
                imported
            };
            if seen_sha.insert(manifest.sha256.clone()) {
                manifests.push(manifest.clone());
            }
            out.push_str(&text[last..r.start]);
            out.push_str(&crate::federation::blobs::format_blob_uri(
                &manifest.sha256,
                &manifest.name,
            ));
            last = r.end;
        }
        out.push_str(&text[last..]);
        Ok((out, manifests))
    }

    /// Verify that `conversation_address` sent, received, or produced a message carrying `sha256`.
    pub async fn conversation_can_access_blob(
        &self,
        conversation_address: &str,
        sha256: &str,
    ) -> FedResult<bool> {
        let lower = sha256.trim().to_ascii_lowercase();
        let _ = BlobStore::blob_key(&lower)?;
        let pattern = format!("%\"{lower}\"%");
        let target_addr = Address::from_str(conversation_address).ok();

        let env_rows = sqlx::query(
            "SELECT e.from_address, e.envelope_json, md.local_recipient, md.bound_child_address
             FROM fed_envelopes e
             LEFT JOIN fed_mailbox_deliveries md
               ON md.site_id = e.site_id
              AND md.origin_site = e.origin_site
              AND md.message_id = e.message_id
             WHERE e.site_id = $1 AND e.envelope_json LIKE $2",
        )
        .bind(self.site_id())
        .bind(&pattern)
        .fetch_all(self.db.pool())
        .await?;

        for row in env_rows {
            let from_str: String = row.get(0);
            let raw_env: String = row.get(1);
            let recip_opt: Option<String> = row.get(2);
            let bound_opt: Option<String> = row.get(3);

            let matches_actor = if let Some(ref ta) = target_addr {
                Address::from_str(&from_str)
                    .is_ok_and(|a| same_account_id(&a, ta))
                    || recip_opt
                        .as_deref()
                        .and_then(|s| Address::from_str(s).ok())
                        .is_some_and(|a| same_account_id(&a, ta))
                    || bound_opt
                        .as_deref()
                        .and_then(|s| Address::from_str(s).ok())
                        .is_some_and(|a| same_account_id(&a, ta))
            } else {
                from_str == conversation_address
                    || recip_opt.as_deref() == Some(conversation_address)
                    || bound_opt.as_deref() == Some(conversation_address)
            };

            if matches_actor
                && let Ok(env) = serde_json::from_str::<Envelope>(&raw_env)
                && env.attachments.iter().any(|m| m.sha256 == lower)
            {
                return Ok(true);
            }
        }

        // Also check turns / thread posts referencing the blob for this conversation.
        let turn_rows = sqlx::query(
            "SELECT input_snapshot FROM fed_turns
             WHERE site_id = $1 AND conversation_address = $2 AND input_snapshot LIKE $3",
        )
        .bind(self.site_id())
        .bind(conversation_address)
        .bind(&pattern)
        .fetch_all(self.db.pool())
        .await?;
        if !turn_rows.is_empty() {
            return Ok(true);
        }

        Ok(false)
    }

    /// Stream an authorized blob into `<workspace_root>/<dest_path>` using descriptor-relative containment.
    pub async fn fetch_conversation_attachment(
        &self,
        workspace_key: &str,
        sha256: &str,
        dest_rel_path: &str,
    ) -> FedResult<(AttachmentManifest, PathBuf)> {
        let lower = sha256.trim().to_ascii_lowercase();
        let _ = BlobStore::blob_key(&lower)?;
        let Some((media_type, _)) = self.stat_blob(&lower).await? else {
            return Err(FedError::NotFound(format!("Blob '{lower}' not found")));
        };
        let ws_dir = self.conversation_workspace_dir(workspace_key)?;
        let dest = crate::federation::blobs::resolve_workspace_dest(&ws_dir, dest_rel_path)?;
        let size_bytes = self.blobs.read_to_file_streaming(&lower, &dest).await?;
        let name = dest
            .file_name()
            .and_then(|s| s.to_str())
            .map(sanitize_attachment_name)
            .unwrap_or_else(|| sanitize_attachment_name(&lower));
        Ok((
            AttachmentManifest {
                name,
                media_type,
                size_bytes,
                sha256: lower,
            },
            dest,
        ))
    }

    pub(crate) async fn store_blobs_verified(
        &self,
        attachments: &[VerifiedAttachment],
    ) -> FedResult<()> {
        for att in attachments {
            if (att.bytes.len() as u64) > self.config.max_blob_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Attachment {} exceeds maximum allowed size of {} bytes",
                    att.manifest.name, self.config.max_blob_bytes
                )));
            }
            self.blobs
                .put_verified(&att.manifest.sha256, &att.bytes)
                .await?;
        }
        Ok(())
    }

    /// Verify inline `AttachmentUpload`s and referenced `attachment_refs` (`CommittedBlobs`).
    pub(crate) async fn prepare_attachments(
        &self,
        uploads: &[AttachmentUpload],
        refs: &[AttachmentManifest],
    ) -> FedResult<(Vec<AttachmentManifest>, Vec<VerifiedAttachment>)> {
        let verified_atts = verify_attachments(uploads, None)?;
        self.store_blobs_verified(&verified_atts).await?;

        let mut manifests: Vec<AttachmentManifest> =
            verified_atts.iter().map(|a| a.manifest.clone()).collect();
        for ref_m in refs {
            let Some((_, stored_size)) = self.stat_blob(&ref_m.sha256).await? else {
                return Err(FedError::BadRequest(format!(
                    "Referenced attachment blob {} ({}) not found in CommittedBlobs on site {}",
                    ref_m.name,
                    ref_m.sha256,
                    self.site_id()
                )));
            };
            if stored_size > self.config.max_blob_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Referenced attachment {} exceeds site limit",
                    ref_m.name
                )));
            }
            if stored_size != ref_m.size_bytes {
                return Err(FedError::BadRequest(format!(
                    "Referenced attachment {} size mismatch: expected {}, stored {}",
                    ref_m.name, ref_m.size_bytes, stored_size
                )));
            }
            if !manifests.iter().any(|m| m.sha256 == ref_m.sha256) {
                manifests.push(ref_m.clone());
            }
        }
        Ok((manifests, verified_atts))
    }

    /// Pull missing attachment blobs (`> 256 KiB` or uninlined) from a peer over SPIFFE mTLS
    /// into temporary staging BEFORE acquiring the SQLite write lock (§4.1, §6).
    async fn fetch_and_stage_peer_attachments(
        &self,
        origin_site: &str,
        peer_endpoint: &str,
        inline_uploads: &[AttachmentUpload],
        manifests: &[AttachmentManifest],
    ) -> FedResult<Vec<VerifiedAttachment>> {
        let inline_atts = verify_attachments(inline_uploads, None)?;
        self.store_blobs_verified(&inline_atts).await?;
        let mut by_sha: BTreeMap<String, u64> = inline_atts
            .iter()
            .map(|a| (a.manifest.sha256.clone(), a.manifest.size_bytes))
            .collect();

        for exp in manifests {
            if let Some(&actual_size) = by_sha.get(&exp.sha256) {
                if actual_size != exp.size_bytes {
                    return Err(FedError::BadRequest(format!(
                        "Attachment {} size mismatch: expected {}, got {actual_size}",
                        exp.name, exp.size_bytes
                    )));
                }
                continue;
            }
            if let Some(existing_size) = self.blobs.stat_size(&exp.sha256).await? {
                if existing_size != exp.size_bytes {
                    return Err(FedError::BadRequest(format!(
                        "Attachment {} size mismatch: expected {}, stored {}",
                        exp.name, exp.size_bytes, existing_size
                    )));
                }
                by_sha.insert(exp.sha256.clone(), existing_size);
                continue;
            }
            if exp.size_bytes > self.config.max_blob_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Attachment {} ({} bytes) exceeds site limit of {} bytes",
                    exp.name, exp.size_bytes, self.config.max_blob_bytes
                )));
            }

            let blob_url = format!(
                "{}/fed/v1/peer/blobs/{}",
                peer_endpoint.trim_end_matches('/'),
                exp.sha256
            );
            let client = self.http_client_for_pinned_peer(origin_site).await?;
            let mut resp = client.get(&blob_url).send().await.map_err(|e| {
                FedError::Unavailable(format!(
                    "Failed fetching attachment {} from {origin_site}: {e}",
                    exp.sha256
                ))
            })?;
            if !resp.status().is_success() {
                return Err(FedError::Unavailable(format!(
                    "Peer {origin_site} blob fetch {} returned HTTP {}",
                    exp.sha256,
                    resp.status()
                )));
            }

            let st_dir = self.blobs.staging_root();
            let _ = std::fs::create_dir_all(st_dir);
            let temp = tempfile::NamedTempFile::new_in(st_dir).map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Create temp peer staging file: {e}"))
            })?;

            let (std_file, temp_path) = temp.into_parts();
            let mut out = tokio::fs::File::from_std(std_file);
            let mut downloaded = 0u64;
            let write_res: FedResult<()> = async {
                while let Some(chunk) = resp.chunk().await.map_err(|e| {
                    FedError::Unavailable(format!(
                        "Failed streaming attachment {} body: {e}",
                        exp.sha256
                    ))
                })? {
                    downloaded = downloaded
                        .checked_add(chunk.len() as u64)
                        .ok_or_else(|| FedError::PayloadTooLarge("Attachment size overflow".into()))?;
                    if downloaded > self.config.max_blob_bytes || downloaded > exp.size_bytes {
                        return Err(FedError::BadRequest(format!(
                            "Fetched attachment {} exceeded declared size {} bytes",
                            exp.name, exp.size_bytes
                        )));
                    }
                    out.write_all(&chunk)
                        .await
                        .map_err(|e| FedError::Internal(e.into()))?;
                }
                out.flush()
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
                Ok(())
            }
            .await;

            drop(out);
            if let Err(err) = write_res {
                let _ = temp_path.close();
                return Err(err);
            }
            if downloaded != exp.size_bytes {
                let _ = temp_path.close();
                return Err(FedError::BadRequest(format!(
                    "Fetched attachment {} size mismatch: expected {}, got {downloaded}",
                    exp.name, exp.size_bytes
                )));
            }
            let put_res = self
                .blobs
                .put_file_streaming(&temp_path, Some(&exp.sha256), self.config.max_blob_bytes)
                .await;
            let _ = temp_path.close();
            let (_hash, actual_len) = put_res?;
            by_sha.insert(exp.sha256.clone(), actual_len);
        }

        Ok(inline_atts)
    }

    /// Submit a message (`POST /fed/v1/messages`, §2.2, §4.1):
    /// - Forbids `chobits-file://` on human `/messages` (§6).
    /// - Enforces `Idempotency-Key` with 24h TTL (`fed_idempotency_keys`) and pre-rewrite `intent_hash`.
    /// - Ignores any client-supplied `from`, `invoked_by`, `sponsored_by`.
    /// - Rejects unpaired cross-site targets (`403 Forbidden`).
    /// - Stores verbatim signed JSON envelope.
    pub async fn submit_message(
        &self,
        actor: &Actor,
        req: SubmitMessageRequest,
    ) -> FedResult<SubmitMessageResponse> {
        let now = Utc::now();
        let now_ms = dt_to_ms(now);

        if actor.address.site != self.site_id() {
            return Err(FedError::Forbidden(format!(
                "Actor {} does not belong to site {}",
                actor.address,
                self.site_id()
            )));
        }
        if actor.is_human && !extract_chobits_file_refs(&req.payload.text).is_empty() {
            return Err(FedError::BadRequest(
                "Server-side chobits-file:// ingestion is forbidden on /fed/v1/messages; upload blobs via POST /fed/v1/blobs".into(),
            ));
        }
        if let Some(exp) = req.expires_at
            && exp <= now
        {
            return Err(FedError::BadRequest(
                "Envelope expires_at must be in the future".into(),
            ));
        }
        if let Some(ref key) = req.idempotency_key {
            let _ = validate_idempotency_key(key)?;
        }

        let (manifests, _verified_atts) = self
            .prepare_attachments(&req.attachments, &req.attachment_refs)
            .await?;

        // Compute deterministic intent_hash BEFORE any rewriting (§2.2).
        let intent_hash = intent_hash_for_message(
            &manifests,
            &req.cc,
            req.expires_at.as_ref(),
            &actor.address,
            req.hold_outbound,
            req.in_reply_to.as_deref(),
            req.kind,
            &req.payload,
            &req.references,
            &req.to,
        )
        .map_err(|e| FedError::BadRequest(e.to_string()))?;

        let mut tx = self.db.begin_write().await?;
        if !self.is_account_active_tx(&mut *tx, &actor.address).await? {
            return Err(FedError::Forbidden(format!(
                "Sender {} is archived or deleted",
                actor.address
            )));
        }

        // 1. Check Idempotency-Key (scoped to (actor_key, endpoint, key), 24h TTL).
        let actor_key = actor.address.as_canonical();
        let endpoint = "POST /fed/v1/messages";
        if let Some(raw_key) = req.idempotency_key.as_deref() {
            let key = validate_idempotency_key(raw_key)?;
            sqlx::query(
                "DELETE FROM fed_idempotency_keys
                 WHERE site_id = $1 AND expires_at <= $2",
            )
            .bind(self.site_id())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            if let Some(existing) = sqlx::query(
                "SELECT intent_hash, response_json FROM fed_idempotency_keys
                 WHERE site_id = $1 AND actor_key = $2 AND endpoint = $3 AND idempotency_key = $4
                   AND expires_at > $5",
            )
            .bind(self.site_id())
            .bind(&actor_key)
            .bind(endpoint)
            .bind(key)
            .bind(now_ms)
            .fetch_optional(&mut *tx)
            .await?
            {
                let old_intent: String = existing.get(0);
                if old_intent != intent_hash {
                    return Err(FedError::conflict(
                        "Idempotency-Key already used with different intent",
                    ));
                }
                let cached_resp: SubmitMessageResponse =
                    serde_json::from_str(existing.get::<&str, _>(1)).map_err(|e| {
                        FedError::Internal(anyhow::anyhow!("Invalid cached idempotency response: {e}"))
                    })?;
                tx.commit().await?;
                return Ok(cached_resp);
            }
        }

        // 2. Verify all remote target sites are paired and pinned (§3.2),
        // and prevent agents from messaging agents bound to another thread.
        let sender_origin_tid: Option<String> = if !actor.is_human {
            sqlx::query_scalar::<_, Option<String>>(
                "SELECT NULLIF(TRIM(origin_thread_id), '')
                 FROM studio_agents
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(actor.address.as_canonical())
            .fetch_optional(&mut *tx)
            .await?
            .flatten()
        } else {
            None
        };

        for addr in req.to.iter().chain(req.cc.iter()) {
            if addr.site != self.site_id() {
                if self.resolve_pinned_peer_tx(&mut *tx, &addr.site).await?.is_none() {
                    return Err(FedError::Forbidden(format!(
                        "Remote site '{}' is not paired and pinned; pair before sending messages",
                        addr.site
                    )));
                }
            } else if !actor.is_human {
                let target_origin_tid: Option<String> = sqlx::query_scalar::<_, Option<String>>(
                    "SELECT NULLIF(TRIM(origin_thread_id), '')
                     FROM studio_agents
                     WHERE site_id = $1 AND address = $2",
                )
                .bind(self.site_id())
                .bind(addr.as_canonical())
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
                if let Some(ref target_tid) = target_origin_tid
                    && sender_origin_tid.as_ref() != Some(target_tid)
                {
                    return Err(FedError::conflict(
                        "Cannot message an agent belonging to another thread; request a new agent spawn instead",
                    ));
                }
            }
        }

        // 3. Derive sponsored_by from delegated peer slot policy or active unarchived ResourceShare rows (never client-supplied).
        let mut slot_outbound_hold: Option<(Address, String)> = None;
        let sponsored_by = if req.kind == MessageKind::JobRequest {
            if let Some(target) = req.to.first() {
                match self
                    .evaluate_outbound_remote_slot_tx(&mut *tx, &actor.address, target, now)
                    .await?
                {
                    crate::federation::account_pool::OutboundSlotDecision::Reject(reason) => {
                        return Err(FedError::Forbidden(reason));
                    }
                    crate::federation::account_pool::OutboundSlotDecision::Hold {
                        approver,
                        reason,
                    } => {
                        slot_outbound_hold = Some((approver, reason));
                        None
                    }
                    crate::federation::account_pool::OutboundSlotDecision::Allow { sponsor } => {
                        match sponsor {
                            Some(sp) => Some(sp),
                            None => {
                                self.resolve_outbound_sponsor_tx(&mut *tx, &actor.address, target)
                                    .await?
                            }
                        }
                    }
                    crate::federation::account_pool::OutboundSlotDecision::NoSlotContext => {
                        self.resolve_outbound_sponsor_tx(&mut *tx, &actor.address, target)
                            .await?
                    }
                }
            } else {
                None
            }
        } else {
            None
        };

        let message_id = Uuid::new_v4().to_string();
        let envelope = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: self.site_id().to_owned(),
            message_id: message_id.clone(),
            from: actor.address.clone(),
            to: req.to.clone(),
            cc: req.cc.clone(),
            in_reply_to: req.in_reply_to.clone(),
            references: req.references.clone(),
            issued_at: now,
            expires_at: req.expires_at,
            kind: req.kind,
            payload: req.payload.clone(),
            attachments: manifests.clone(),
            sponsored_by,
            invoked_by: None,
        };
        let signed = self
            .identity
            .sign_envelope(envelope)
            .map_err(|e| FedError::BadRequest(e.to_string()))?;

        let env_json_str = String::from_utf8(
            crate::federation::crypto::canonical_bytes(&signed.envelope)
                .map_err(FedError::Internal)?,
        )
        .map_err(|e| FedError::Internal(e.into()))?;
        let references_json_str = to_json(&signed.envelope.references)?;

        sqlx::query(
            "INSERT INTO fed_envelopes
                (site_id, origin_site, message_id, content_hash, envelope_json, signature_b64,
                 from_address, kind, in_reply_to, references_json, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(self.site_id())
        .bind(&signed.envelope.origin_site)
        .bind(&signed.envelope.message_id)
        .bind(&signed.content_hash)
        .bind(&env_json_str)
        .bind(&signed.signature_b64)
        .bind(signed.envelope.from.as_canonical())
        .bind(signed.envelope.kind.as_str())
        .bind(&signed.envelope.in_reply_to)
        .bind(&references_json_str)
        .bind(dt_to_ms(signed.envelope.issued_at))
        .bind(signed.envelope.expires_at.map(dt_to_ms))
        .execute(&mut *tx)
        .await?;

        store_attachments_tx(&mut *tx, self.site_id(), &manifests).await?;

        let sender_paused: Option<String> = sqlx::query_scalar(
            "SELECT reason FROM fed_sender_pauses
             WHERE site_id = $1 AND sender_address = $2 AND paused = 1",
        )
        .bind(self.site_id())
        .bind(actor.address.as_canonical())
        .fetch_optional(&mut *tx)
        .await?;

        let gate_cross_site = self.is_cross_site_gate_enabled_tx(&mut *tx).await?;
        let base_should_hold =
            req.hold_outbound || sender_paused.is_some() || slot_outbound_hold.is_some();
        let base_hold_reason = req
            .hold_reason
            .clone()
            .or_else(|| slot_outbound_hold.as_ref().map(|(_, r)| r.clone()))
            .or(sender_paused.clone())
            .unwrap_or_else(|| "Held by outbound stop control".into());
        let att_paths_json = attachment_names_json(&signed.envelope.attachments);
        let preview: String = signed.envelope.payload.text.chars().take(160).collect();
        let sender_canon = actor.address.as_canonical();
        let sender_harness = self
            .lookup_correspondent_harness_tx(&mut *tx, &sender_canon)
            .await;
        let admin_approvers = self.local_site_admin_addresses_tx(&mut *tx).await?;

        let mut recipients: Vec<(Address, &'static str)> = Vec::new();
        for addr in &signed.envelope.to {
            recipients.push((addr.clone(), "to"));
        }
        for addr in &signed.envelope.cc {
            recipients.push((addr.clone(), "cc"));
        }

        let recip_hash = recipients_hash(&signed.envelope.to, &signed.envelope.cc)?;
        let att_hash = attachments_hash(&signed.envelope.attachments)?;

        let mut enqueued_remote = false;
        let mut admitted_local_recipients: Vec<Address> = Vec::new();

        for (recipient, role) in recipients {
            let delivery_id = Uuid::new_v4().to_string();
            let recip_canonical = recipient.as_canonical();

            let is_blocked: bool = sqlx::query_scalar::<_, i64>(
                "SELECT blocked FROM fed_directory_resources
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&recip_canonical)
            .fetch_optional(&mut *tx)
            .await?
            .unwrap_or(0)
                != 0;

            if is_blocked {
                sqlx::query(
                    "INSERT INTO fed_origin_deliveries
                        (id, site_id, message_id, recipient_address, recipient_site, role, status, last_error)
                     VALUES ($1, $2, $3, $4, $5, $6, 'rejected', 'Recipient is blocked by local policy')",
                )
                .bind(&delivery_id)
                .bind(self.site_id())
                .bind(&message_id)
                .bind(&recip_canonical)
                .bind(&recipient.site)
                .bind(role)
                .execute(&mut *tx)
                .await?;
                continue;
            }

            let cross_site_outbound_hold = gate_cross_site
                && recipient.site != self.site_id()
                && signed.envelope.kind != MessageKind::Result;
            let should_hold = base_should_hold || cross_site_outbound_hold;
            let hold_reason = if base_should_hold {
                base_hold_reason.clone()
            } else if cross_site_outbound_hold {
                "Cross-site Mail Gate policy requires outbound approval".into()
            } else {
                base_hold_reason.clone()
            };

            let initial_status = if should_hold {
                "held_for_decision"
            } else if recipient.site == self.site_id() {
                "delivering_local"
            } else {
                "pending_delivery"
            };

            sqlx::query(
                "INSERT INTO fed_origin_deliveries
                    (id, site_id, message_id, recipient_address, recipient_site, role, status)
                 VALUES ($1, $2, $3, $4, $5, $6, $7)",
            )
            .bind(&delivery_id)
            .bind(self.site_id())
            .bind(&message_id)
            .bind(&recip_canonical)
            .bind(&recipient.site)
            .bind(role)
            .bind(initial_status)
            .execute(&mut *tx)
            .await?;

            if should_hold {
                let hold_id = Uuid::new_v4().to_string();
                let manual_hold_flag = i64::from(req.hold_outbound);
                sqlx::query(
                    "INSERT INTO fed_holds
                        (id, site_id, direction, origin_site, message_id, origin_delivery_id,
                         target_address, revision, authorized_content_hash, recipients_hash,
                         attachments_hash, manual_hold, expires_at, reason, status, created_at)
                     VALUES ($1, $2, 'outbound', $2, $3, $4, $5, 1, $6, $7, $8, $9, $10, $11, 'pending', $12)",
                )
                .bind(&hold_id)
                .bind(self.site_id())
                .bind(&message_id)
                .bind(&delivery_id)
                .bind(&recip_canonical)
                .bind(&signed.content_hash)
                .bind(&recip_hash)
                .bind(&att_hash)
                .bind(manual_hold_flag)
                .bind(signed.envelope.expires_at.map(dt_to_ms))
                .bind(&hold_reason)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                let scope = if slot_outbound_hold.is_some() {
                    "account-borrow"
                } else if cross_site_outbound_hold {
                    "cross-site"
                } else {
                    "local"
                };
                let approvers_vec = if let Some((ref approver, _)) = slot_outbound_hold {
                    vec![approver.as_canonical()]
                } else {
                    admin_approvers.clone()
                };
                let approvers_json = to_json(&approvers_vec)?;
                let recipient_harness = self
                    .lookup_correspondent_harness_tx(&mut *tx, &recip_canonical)
                    .await;
                sqlx::query(
                    "INSERT OR IGNORE INTO studio_hold_meta
                        (hold_id, thread_id, triggered_by_seq, run_id, sender, sender_harness,
                         sender_site, recipient, recipient_harness, recipient_site, scope,
                         payload_preview, attachment_paths_json, approvers_json)
                     VALUES ($1, '', NULL, NULL, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
                )
                .bind(&hold_id)
                .bind(&sender_canon)
                .bind(&sender_harness)
                .bind(&actor.address.site)
                .bind(&recip_canonical)
                .bind(&recipient_harness)
                .bind(&recipient.site)
                .bind(scope)
                .bind(&preview)
                .bind(&att_paths_json)
                .bind(&approvers_json)
                .execute(&mut *tx)
                .await?;
            } else if recipient.site == self.site_id() {
                match self
                    .record_delivery_internal_tx(
                        &mut *tx,
                        &signed,
                        &env_json_str,
                        &recipient,
                        role,
                        AuthMetadataSource::LocalSubmission,
                        Some(actor),
                        None,
                        false,
                        now,
                    )
                    .await
                {
                    Ok(receipt) => {
                        if receipt.admitted_turn_id.is_some() {
                            admitted_local_recipients.push(recipient.clone());
                        }
                        self.apply_receipt_to_origin_delivery_tx(
                            &mut *tx,
                            self.site_id(),
                            &message_id,
                            &recip_canonical,
                            &receipt,
                        )
                        .await?;
                    }
                    Err(err) => {
                        // §4.2: Rejected local job_requests fail before MailboxDelivery persistence (403/400).
                        if signed.envelope.kind == MessageKind::JobRequest && role == "to" {
                            return Err(err);
                        }
                        let msg = err.to_string();
                        sqlx::query(
                            "UPDATE fed_origin_deliveries
                             SET status = 'rejected', last_error = $4,
                                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                             WHERE site_id = $1 AND message_id = $2 AND recipient_address = $3",
                        )
                        .bind(self.site_id())
                        .bind(&message_id)
                        .bind(&recip_canonical)
                        .bind(&msg)
                        .execute(&mut *tx)
                        .await?;
                    }
                }
            } else {
                let outbox_id = Uuid::new_v4().to_string();
                let inbox_payload = PeerInboxPayload {
                    signed_envelope: signed.clone(),
                    target_recipient: recipient.clone(),
                    delivery_role: role.to_owned(),
                    attachments: inline_uploads_within_threshold(&req.attachments, &manifests),
                };
                let payload_json = to_json(&inbox_payload)?;
                sqlx::query(
                    "INSERT INTO fed_outbox
                        (id, site_id, kind, target_site, target_recipient, message_id, payload_json)
                     VALUES ($1, $2, 'envelope', $3, $4, $5, $6)",
                )
                .bind(&outbox_id)
                .bind(self.site_id())
                .bind(&recipient.site)
                .bind(&recip_canonical)
                .bind(&message_id)
                .bind(&payload_json)
                .execute(&mut *tx)
                .await?;
                enqueued_remote = true;
            }
        }

        let resp = self
            .load_message_status_tx(&mut *tx, &message_id, now)
            .await?;

        if let Some(raw_key) = req.idempotency_key.as_deref() {
            let key = validate_idempotency_key(raw_key)?;
            let resp_json = to_json(&resp)?;
            sqlx::query(
                "INSERT INTO fed_idempotency_keys
                    (site_id, actor_key, endpoint, idempotency_key, intent_hash,
                     status_code, response_json, expires_at)
                 VALUES ($1, $2, $3, $4, $5, 202, $6, $7)",
            )
            .bind(self.site_id())
            .bind(&actor_key)
            .bind(endpoint)
            .bind(key)
            .bind(&intent_hash)
            .bind(&resp_json)
            .bind(now_ms + IDEMPOTENCY_TTL_MS)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        if enqueued_remote {
            self.notify_outbox();
        }
        for recip in &admitted_local_recipients {
            self.notify_turn_queued_for_agent(recip).await;
        }
        self.refresh_deadline_timer();
        Ok(resp)
    }

    /// Server-originated Studio Thread wake submission inside an existing write transaction (§3.4, §7.3).
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn submit_studio_wake_tx(
        &self,
        tx: &mut SqliteConnection,
        requester: &Actor,
        transport_sender: &Address,
        target_conv: &Address,
        payload: Payload,
        attachments: &[AttachmentManifest],
        studio_ctx: &StudioWakeContext,
        force_hold: bool,
        hold_reason: Option<&str>,
        sponsored_by: Option<&Address>,
        now: DateTime<Utc>,
    ) -> FedResult<StudioWakeSubmitResult> {
        if target_conv.site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Studio Thread wakes only support local active agents (got {})",
                target_conv
            )));
        }

        self.materialize_expired_state_tx(
            &mut *tx,
            ExpiryScope::Conversation(target_conv.clone()),
            now,
        )
        .await?;

        let message_id = Uuid::new_v4().to_string();
        let invoked_by = if !same_account_id(&requester.address, transport_sender) {
            Some(requester.address.clone())
        } else {
            None
        };
        let in_reply_to = studio_ctx
            .in_reply_to
            .map(|seq| format!("studio-{}-seq{seq}", studio_ctx.thread_id));
        let envelope = Envelope {
            version: ENVELOPE_VERSION,
            origin_site: self.site_id().to_owned(),
            message_id: message_id.clone(),
            from: transport_sender.clone(),
            to: vec![target_conv.clone()],
            cc: Vec::new(),
            in_reply_to,
            references: Vec::new(),
            issued_at: now,
            expires_at: None,
            kind: MessageKind::JobRequest,
            payload,
            attachments: attachments.to_vec(),
            sponsored_by: sponsored_by.cloned(),
            invoked_by,
        };
        let signed = self
            .identity
            .sign_envelope(envelope)
            .map_err(|e| FedError::BadRequest(e.to_string()))?;
        let env_json_str = String::from_utf8(
            crate::federation::crypto::canonical_bytes(&signed.envelope)
                .map_err(FedError::Internal)?,
        )
        .map_err(|e| FedError::Internal(e.into()))?;
        let references_json_str = to_json(&signed.envelope.references)?;

        sqlx::query(
            "INSERT INTO fed_envelopes
                (site_id, origin_site, message_id, content_hash, envelope_json, signature_b64,
                 from_address, kind, in_reply_to, references_json, issued_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(self.site_id())
        .bind(&signed.envelope.origin_site)
        .bind(&signed.envelope.message_id)
        .bind(&signed.content_hash)
        .bind(&env_json_str)
        .bind(&signed.signature_b64)
        .bind(signed.envelope.from.as_canonical())
        .bind(signed.envelope.kind.as_str())
        .bind(&signed.envelope.in_reply_to)
        .bind(&references_json_str)
        .bind(dt_to_ms(signed.envelope.issued_at))
        .bind(signed.envelope.expires_at.map(dt_to_ms))
        .execute(&mut *tx)
        .await?;

        store_attachments_tx(&mut *tx, self.site_id(), attachments).await?;

        let delivery_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO fed_origin_deliveries
                (id, site_id, message_id, recipient_address, recipient_site, role, status)
             VALUES ($1, $2, $3, $4, $5, 'to', 'delivering_local')",
        )
        .bind(&delivery_id)
        .bind(self.site_id())
        .bind(&message_id)
        .bind(target_conv.as_canonical())
        .bind(&target_conv.site)
        .execute(&mut *tx)
        .await?;

        let receipt = self
            .record_delivery_internal_tx(
                &mut *tx,
                &signed,
                &env_json_str,
                target_conv,
                "to",
                AuthMetadataSource::LocalStudioWake,
                Some(requester),
                Some(studio_ctx),
                force_hold,
                now,
            )
            .await?;

        if let (Some(hid), Some(reason)) = (receipt.hold_id, hold_reason) {
            sqlx::query("UPDATE fed_holds SET reason = $2 WHERE id = $1")
                .bind(hid.to_string())
                .bind(reason)
                .execute(&mut *tx)
                .await?;
        }

        self.apply_receipt_to_origin_delivery_tx(
            &mut *tx,
            self.site_id(),
            &message_id,
            &target_conv.as_canonical(),
            &receipt,
        )
        .await?;

        let delivery_seq: i64 = sqlx::query_scalar(
            "SELECT seq FROM fed_mailbox_deliveries
             WHERE site_id = $1 AND origin_site = $1 AND message_id = $2 AND local_recipient = $3",
        )
        .bind(self.site_id())
        .bind(&message_id)
        .bind(target_conv.as_canonical())
        .fetch_one(&mut *tx)
        .await?;

        let pending_request_id = receipt.pending_request_id.ok_or_else(|| {
            FedError::Internal(anyhow::anyhow!("Studio wake missing pending_request_id"))
        })?;

        Ok(StudioWakeSubmitResult {
            message_id,
            delivery_seq,
            pending_request_id,
            hold_id: receipt.hold_id,
            admitted_turn_id: receipt.admitted_turn_id,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn submit_studio_wake(
        &self,
        requester: &Actor,
        target_conv: &Address,
        payload: Payload,
        attachments: &[AttachmentManifest],
        studio_ctx: &StudioWakeContext,
        now: DateTime<Utc>,
    ) -> FedResult<StudioWakeSubmitResult> {
        let mut tx = self.db.begin_write().await?;
        let res = self
            .submit_studio_wake_tx(
                &mut *tx,
                requester,
                &requester.address,
                target_conv,
                payload,
                attachments,
                studio_ctx,
                false,
                None,
                None,
                now,
            )
            .await?;
        tx.commit().await?;
        if res.admitted_turn_id.is_some() {
            self.notify_turn_queued_for_agent(target_conv).await;
        }
        self.refresh_deadline_timer();
        Ok(res)
    }

    /// Receive a raw JSON envelope on `POST /fed/v1/inbox` (§2.2, §4.1):
    /// - Verifies verbatim JSON ML-DSA-44 signature (`"chobits/envelope/v2"`) against pinned peer key.
    /// - Returns `"rejected"` `DeliveryReceipt` for non-UUID account addresses or policy rejections.
    pub async fn receive_peer_envelope_raw(
        &self,
        expected_peer_site: Option<&str>,
        raw_body: &[u8],
    ) -> FedResult<DeliveryReceipt> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("Inbox payload must be valid UTF-8".into()))?;
        let raw_val: Value = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid inbox JSON: {e}")))?;

        let raw_signed_env = extract_raw_json_member(raw_str, "signed_envelope")
            .map_err(|e| FedError::BadRequest(format!("Invalid signed_envelope JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'signed_envelope'".into()))?;
        let raw_env_json = extract_raw_json_member(&raw_signed_env, "envelope")
            .map_err(|e| FedError::BadRequest(format!("Invalid envelope JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'envelope'".into()))?;

        // Check basic fields before Address deserialization so non-UUID rejection yields "rejected" receipt (§1.2).
        let payload: PeerInboxPayload = match serde_json::from_str(raw_str) {
            Ok(p) => p,
            Err(err) => {
                if let (Some(orig), Some(mid), Some(recip_str), Some(role), Some(ch)) = (
                    raw_val.pointer("/signed_envelope/envelope/origin_site").and_then(Value::as_str),
                    raw_val.pointer("/signed_envelope/envelope/message_id").and_then(Value::as_str),
                    raw_val.pointer("/target_recipient").and_then(Value::as_str),
                    raw_val.pointer("/delivery_role").and_then(Value::as_str),
                    raw_val.pointer("/signed_envelope/content_hash").and_then(Value::as_str),
                ) {
                    if let Some(exp) = expected_peer_site
                        && exp != orig
                    {
                        return Err(FedError::Forbidden(format!(
                            "Peer site {exp} cannot deliver envelope claiming origin {orig}"
                        )));
                    }
                    let peer = self.require_pinned_peer(orig).await?;
                    let sig = raw_val
                        .pointer("/signed_envelope/signature_b64")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    // Verify signature verbatim first before returning a "rejected" receipt.
                    if let Ok(canon) = crate::federation::crypto::canonical_bytes_from_json_str(&raw_env_json)
                        && sha256_hex(&canon) == ch
                        && let Ok(vk) = crate::federation::crypto::decode_ml_dsa_44_public_key(&peer.public_key_b64)
                        && let Ok(sig_bytes) = STANDARD.decode(sig.trim())
                        && let Ok(signature) = ml_dsa::Signature::<ml_dsa::MlDsa44>::try_from(sig_bytes.as_slice())
                        && vk.verify_with_context(&canon, crate::federation::crypto::ENVELOPE_CONTEXT, &signature)
                        && let Ok(parsed_recip) = Address::from_str(recip_str)
                    {
                        return Ok(rejected_receipt(
                            orig.to_owned(),
                            mid.to_owned(),
                            parsed_recip,
                            role.to_owned(),
                            ch.to_owned(),
                        ));
                    }
                }
                return Err(FedError::BadRequest(format!(
                    "Invalid PeerInboxPayload: {err}"
                )));
            }
        };

        self.receive_peer_envelope_impl(expected_peer_site, payload, Some(raw_env_json))
            .await
    }

    /// Typed `receive_peer_envelope` entry point.
    pub async fn receive_peer_envelope(
        &self,
        expected_peer_site: Option<&str>,
        payload: PeerInboxPayload,
    ) -> FedResult<DeliveryReceipt> {
        self.receive_peer_envelope_impl(expected_peer_site, payload, None)
            .await
    }

    async fn receive_peer_envelope_impl(
        &self,
        expected_peer_site: Option<&str>,
        payload: PeerInboxPayload,
        verbatim_env_json: Option<String>,
    ) -> FedResult<DeliveryReceipt> {
        let now = Utc::now();
        let env = &payload.signed_envelope.envelope;
        let origin_site = &env.origin_site;

        if let Some(expected) = expected_peer_site
            && expected != origin_site
        {
            return Err(FedError::Forbidden(format!(
                "Peer site {expected} cannot deliver envelope claiming origin {origin_site}"
            )));
        }
        if payload.target_recipient.site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Recipient {} does not belong to site {}",
                payload.target_recipient,
                self.site_id()
            )));
        }
        if !matches!(payload.delivery_role.as_str(), "to" | "cc") {
            return Err(FedError::BadRequest(format!(
                "Invalid delivery role: {}",
                payload.delivery_role
            )));
        }

        // Require paired & pinned peer key in fed_site_pins (§3.1, §3.2).
        let peer = self.require_pinned_peer(origin_site).await?;
        if peer.blocked {
            return Err(FedError::Forbidden(format!(
                "Origin site {origin_site} is blocked"
            )));
        }

        // Verify ML-DSA-44 signature + canonical digest (verbatim when raw JSON supplied).
        let raw_env_str = match verbatim_env_json {
            Some(raw) => {
                verify_signed_envelope_verbatim(
                    &raw,
                    &payload.signed_envelope.content_hash,
                    &payload.signed_envelope.signature_b64,
                    &peer.public_key_b64,
                )
                .map_err(|e| FedError::Forbidden(format!("Envelope verification failed: {e}")))?;
                raw
            }
            None => {
                verify_signed_envelope(&payload.signed_envelope, &peer.public_key_b64)
                    .map_err(|e| FedError::Forbidden(format!("Envelope verification failed: {e}")))?;
                String::from_utf8(
                    crate::federation::crypto::canonical_bytes(env).map_err(FedError::Internal)?,
                )
                .map_err(|e| FedError::Internal(e.into()))?
            }
        };

        // Verify target_recipient is listed in `to` or `cc` by (site, id).
        let listed = if payload.delivery_role == "to" {
            env.to
                .iter()
                .any(|a| same_account_id(a, &payload.target_recipient))
        } else {
            env.cc
                .iter()
                .any(|a| same_account_id(a, &payload.target_recipient))
        };
        if !listed {
            return Err(FedError::BadRequest(format!(
                "Target {} is not listed in envelope's {} recipients",
                payload.target_recipient, payload.delivery_role
            )));
        }

        if env.expires_at.is_some_and(|exp| exp <= now) {
            return Ok(rejected_receipt(
                origin_site.clone(),
                env.message_id.clone(),
                payload.target_recipient,
                payload.delivery_role,
                payload.signed_envelope.content_hash,
            ));
        }

        // Phase 0 (read-only): deduplication check BEFORE live AgentProfile lookup (§4.1).
        let recip_canonical = payload.target_recipient.as_canonical();
        if let Some(existing) = sqlx::query(
            "SELECT receipt_id, receipt_seq, content_hash, delivery_role, bound_child_address, received_at
             FROM fed_mailbox_deliveries
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3
               AND local_recipient = $4 AND delivery_role = $5",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(&env.message_id)
        .bind(&recip_canonical)
        .bind(&payload.delivery_role)
        .fetch_optional(self.db.pool())
        .await?
        {
            let existing_hash: String = existing.get(2);
            if existing_hash != payload.signed_envelope.content_hash {
                return Err(FedError::conflict(
                    "Message ID already delivered with different content",
                ));
            }
            let mut conn = self.db.pool().acquire().await?;
            return self
                .build_receipt_from_existing_tx(
                    &mut conn,
                    parse_uuid(existing.get::<&str, _>(0))?,
                    (existing.get::<i64, _>(1).max(1)) as u64,
                    origin_site,
                    &env.message_id,
                    &payload.target_recipient,
                    existing.get::<&str, _>(3),
                    &existing_hash,
                    existing.get(4),
                    ms_to_dt(existing.get(5)),
                )
                .await;
        }

        // Phase 1: Pre-lock ACL & metadata pre-check before pulling large blobs (§4.1).
        {
            let mut conn = self.db.pool().acquire().await?;
            let resolved_recip = self
                .resolve_retired_alias_for_delivery_tx(
                    &mut conn,
                    &payload.target_recipient,
                    env.kind,
                    &payload.delivery_role,
                )
                .await?;
            let eff_target = resolved_recip.as_ref().unwrap_or(&payload.target_recipient);
            let decision = self
                .evaluate_inbound_access_tx(
                    &mut conn,
                    eff_target,
                    &env.from,
                    env.invoked_by.as_ref(),
                    env.sponsored_by.as_ref(),
                    now,
                )
                .await?;
            if matches!(decision, AgentAccessDecision::Reject { .. }) {
                return Ok(rejected_receipt(
                    origin_site.clone(),
                    env.message_id.clone(),
                    payload.target_recipient,
                    payload.delivery_role,
                    payload.signed_envelope.content_hash,
                ));
            }
            if payload.delivery_role == "to" && env.kind == MessageKind::JobRequest {
                let auth_res = self
                    .authorize_execution_metadata_tx(
                        &mut conn,
                        AuthMetadataSource::PeerInbox,
                        &env.from,
                        false,
                        eff_target,
                        &env.payload,
                        env.invoked_by.as_ref(),
                        env.sponsored_by.as_ref(),
                        None,
                        now,
                    )
                    .await;
                if auth_res.is_err() {
                    return Ok(rejected_receipt(
                        origin_site.clone(),
                        env.message_id.clone(),
                        payload.target_recipient,
                        payload.delivery_role,
                        payload.signed_envelope.content_hash,
                    ));
                }
            }
        }

        // Phase 2: Pre-lock private staging pull of any missing attachment blobs.
        let _inline = self
            .fetch_and_stage_peer_attachments(
                origin_site,
                &peer.endpoint,
                &payload.attachments,
                &env.attachments,
            )
            .await?;

        // Phase 3: Serialized write transaction re-checking tombstones, dedup, policy, and admission.
        let mut tx = self.db.begin_write().await?;
        let resolved_recip = self
            .resolve_retired_alias_for_delivery_tx(
                &mut *tx,
                &payload.target_recipient,
                env.kind,
                &payload.delivery_role,
            )
            .await?;
        let scope_conv = resolved_recip
            .clone()
            .unwrap_or_else(|| payload.target_recipient.clone());
        self.materialize_expired_state_tx(&mut *tx, ExpiryScope::Conversation(scope_conv), now)
            .await?;

        let receipt = match self
            .record_delivery_internal_tx(
                &mut *tx,
                &payload.signed_envelope,
                &raw_env_str,
                &payload.target_recipient,
                &payload.delivery_role,
                AuthMetadataSource::PeerInbox,
                None,
                None,
                false,
                now,
            )
            .await
        {
            Ok(r) => r,
            Err(FedError::Forbidden(_)) | Err(FedError::BadRequest(_)) => {
                tx.rollback().await?;
                return Ok(rejected_receipt(
                    origin_site.clone(),
                    env.message_id.clone(),
                    payload.target_recipient,
                    payload.delivery_role,
                    payload.signed_envelope.content_hash,
                ));
            }
            Err(e) => return Err(e),
        };
        tx.commit().await?;
        if receipt.admitted_turn_id.is_some() {
            self.notify_turn_queued_for_agent(&receipt.local_recipient).await;
        }
        self.refresh_deadline_timer();
        Ok(receipt)
    }

    async fn resolve_retired_alias_for_delivery_tx(
        &self,
        conn: &mut SqliteConnection,
        recipient: &Address,
        kind: MessageKind,
        delivery_role: &str,
    ) -> FedResult<Option<Address>> {
        let is_passive =
            matches!(kind, MessageKind::Message | MessageKind::Result) || delivery_role == "cc";
        if !is_passive {
            return Ok(None);
        }
        let Some(old_id) = recipient.discriminator_id() else {
            return Ok(None);
        };
        let Some(new_id) = sqlx::query_scalar::<_, String>(
            "SELECT target_id FROM fed_retired_session_aliases
             WHERE site_id = $1 AND old_id = $2",
        )
        .bind(self.site_id())
        .bind(old_id)
        .fetch_optional(&mut *conn)
        .await?
        else {
            return Ok(None);
        };
        if let Some(new_addr_str) = sqlx::query_scalar::<_, String>(
            "SELECT address FROM studio_agents WHERE site_id = $1 AND agent_id = $2",
        )
        .bind(self.site_id())
        .bind(&new_id)
        .fetch_optional(&mut *conn)
        .await?
        {
            return Ok(Address::from_str(&new_addr_str).ok());
        }
        Ok(None)
    }

    /// Public transactional entry point for `record_delivery_tx` (used by `gate.rs` and tests).
    pub(crate) async fn record_delivery_tx(
        &self,
        tx: &mut SqliteConnection,
        signed: &SignedEnvelope,
        local_recipient: &Address,
        delivery_role: &str,
    ) -> FedResult<DeliveryReceipt> {
        let raw_env_str = String::from_utf8(
            crate::federation::crypto::canonical_bytes(&signed.envelope)
                .map_err(FedError::Internal)?,
        )
        .map_err(|e| FedError::Internal(e.into()))?;
        self.record_delivery_internal_tx(
            tx,
            signed,
            &raw_env_str,
            local_recipient,
            delivery_role,
            AuthMetadataSource::PeerInbox,
            None,
            None,
            false,
            Utc::now(),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn record_delivery_internal_tx(
        &self,
        tx: &mut SqliteConnection,
        signed: &SignedEnvelope,
        raw_env_json: &str,
        local_recipient: &Address,
        delivery_role: &str,
        source: AuthMetadataSource,
        auth_actor: Option<&Actor>,
        local_studio_ctx: Option<&StudioWakeContext>,
        force_hold: bool,
        now: DateTime<Utc>,
    ) -> FedResult<DeliveryReceipt> {
        let env = &signed.envelope;
        let recip_canonical = local_recipient.as_canonical();
        let now_ms = dt_to_ms(now);

        // 1. Check deduplication by (site_id, origin_site, message_id, local_recipient, delivery_role).
        if let Some(existing) = sqlx::query(
            "SELECT receipt_id, receipt_seq, content_hash, delivery_role, bound_child_address, received_at
             FROM fed_mailbox_deliveries
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3
               AND local_recipient = $4 AND delivery_role = $5",
        )
        .bind(self.site_id())
        .bind(&env.origin_site)
        .bind(&env.message_id)
        .bind(&recip_canonical)
        .bind(delivery_role)
        .fetch_optional(&mut *tx)
        .await?
        {
            let existing_hash: String = existing.get(2);
            if existing_hash != signed.content_hash {
                return Err(FedError::conflict(
                    "Message ID already delivered with different content",
                ));
            }
            return self
                .build_receipt_from_existing_tx(
                    &mut *tx,
                    parse_uuid(existing.get::<&str, _>(0))?,
                    (existing.get::<i64, _>(1).max(1)) as u64,
                    &env.origin_site,
                    &env.message_id,
                    local_recipient,
                    existing.get::<&str, _>(3),
                    &existing_hash,
                    existing.get(4),
                    ms_to_dt(existing.get(5)),
                )
                .await;
        }

        // 2. Check pre-arrival withdrawal tombstone (§4.1).
        let tombstoned: bool = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fed_withdrawal_tombstones
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
        )
        .bind(self.site_id())
        .bind(&env.origin_site)
        .bind(&env.message_id)
        .fetch_one(&mut *tx)
        .await?
            > 0;

        // 3. Resolve RetiredSessionAlias for passive deliveries, and load target account.
        let alias_target = self
            .resolve_retired_alias_for_delivery_tx(&mut *tx, local_recipient, env.kind, delivery_role)
            .await?;
        let effective_recipient = alias_target.as_ref().unwrap_or(local_recipient);
        let replacement_address = alias_target.clone();
        let eff_canonical = effective_recipient.as_canonical();

        let (recip_kind, hold_inbound, is_archived) = if let Some(id) = effective_recipient.discriminator_id()
            && let Some(arow) = sqlx::query(
                "SELECT a.archived, COALESCE(c.hold_inbound, 0)
                 FROM studio_agents a
                 LEFT JOIN fed_correspondents c
                   ON c.site_id = a.site_id AND c.address = a.address
                 WHERE a.site_id = $1 AND a.agent_id = $2",
            )
            .bind(self.site_id())
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?
        {
            (
                CorrespondentKind::Conversation,
                arow.get::<i64, _>(1) != 0,
                arow.get::<i64, _>(0) != 0,
            )
        } else {
            let crow = sqlx::query(
                "SELECT kind, hold_inbound, archived FROM fed_correspondents
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&eff_canonical)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Unknown local recipient: {eff_canonical}")))?;
            (
                CorrespondentKind::from_str(crow.get::<&str, _>(0))?,
                crow.get::<i64, _>(1) != 0,
                crow.get::<i64, _>(2) != 0,
            )
        };

        if is_archived {
            return Err(FedError::conflict(format!(
                "Recipient {} is archived",
                eff_canonical
            )));
        }

        // 4. Evaluate universal inbound ACL BEFORE MailboxDelivery persistence (§4.2).
        let access_decision = if recip_kind != CorrespondentKind::Human {
            self.evaluate_inbound_access_tx(
                &mut *tx,
                effective_recipient,
                &env.from,
                env.invoked_by.as_ref(),
                env.sponsored_by.as_ref(),
                now,
            )
            .await?
        } else {
            AgentAccessDecision::Allow { sponsor: None }
        };
        if let AgentAccessDecision::Reject { reason } = &access_decision {
            return Err(FedError::Forbidden(reason.clone()));
        }

        // 5. Persist verbatim signed envelope and CommittedBlobs metadata.
        if let Some(existing_hash) = sqlx::query_scalar::<_, String>(
            "SELECT content_hash FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
        )
        .bind(self.site_id())
        .bind(&env.origin_site)
        .bind(&env.message_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            if existing_hash != signed.content_hash {
                return Err(FedError::conflict(
                    "Envelope ID already exists with different content",
                ));
            }
        } else {
            let refs_json = to_json(&env.references)?;
            sqlx::query(
                "INSERT INTO fed_envelopes
                    (site_id, origin_site, message_id, content_hash, envelope_json, signature_b64,
                     from_address, kind, in_reply_to, references_json, issued_at, expires_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
            )
            .bind(self.site_id())
            .bind(&env.origin_site)
            .bind(&env.message_id)
            .bind(&signed.content_hash)
            .bind(raw_env_json)
            .bind(&signed.signature_b64)
            .bind(env.from.as_canonical())
            .bind(env.kind.as_str())
            .bind(&env.in_reply_to)
            .bind(&refs_json)
            .bind(dt_to_ms(env.issued_at))
            .bind(env.expires_at.map(dt_to_ms))
            .execute(&mut *tx)
            .await?;
        }
        store_attachments_tx(&mut *tx, self.site_id(), &env.attachments).await?;

        // 6. Insert MailboxDelivery row.
        let receipt_id = Uuid::new_v4();
        let receipt_id_str = receipt_id.to_string();
        let bound_child_str = alias_target.as_ref().map(Address::as_canonical);
        let delivery_row = sqlx::query(
            "INSERT INTO fed_mailbox_deliveries
                (receipt_id, receipt_seq, site_id, origin_site, message_id, local_recipient,
                 delivery_role, content_hash, from_address, kind, in_reply_to,
                 bound_child_address, retracted, expires_at, received_at)
             VALUES ($1, 1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)
             RETURNING seq, received_at",
        )
        .bind(&receipt_id_str)
        .bind(self.site_id())
        .bind(&env.origin_site)
        .bind(&env.message_id)
        .bind(&recip_canonical)
        .bind(delivery_role)
        .bind(&signed.content_hash)
        .bind(env.from.as_canonical())
        .bind(env.kind.as_str())
        .bind(&env.in_reply_to)
        .bind(bound_child_str.as_deref())
        .bind(if tombstoned { 1i64 } else { 0i64 })
        .bind(env.expires_at.map(dt_to_ms))
        .bind(now_ms)
        .fetch_one(&mut *tx)
        .await?;
        let delivery_seq: i64 = delivery_row.get(0);
        let received_at = ms_to_dt(delivery_row.get(1));

        if tombstoned {
            return Ok(DeliveryReceipt {
                receipt_id,
                receipt_seq: 1,
                origin_site: env.origin_site.clone(),
                message_id: env.message_id.clone(),
                local_recipient: local_recipient.clone(),
                delivery_role: delivery_role.to_owned(),
                content_hash: signed.content_hash.clone(),
                status: "withdrawn".into(),
                pending_request_id: None,
                bound_child_address: alias_target,
                replacement_address,
                admitted_turn_id: None,
                hold_id: None,
                received_at,
            });
        }

        let effective_caller = env.invoked_by.as_ref().unwrap_or(&env.from);
        let local_gate_share_active = env.from.site == self.site_id()
            && effective_caller.site == self.site_id()
            && self
                .has_active_local_gate_share_tx(&mut *tx, effective_recipient, effective_caller, now)
                .await?;

        // 7. Handle direct `job_request` (`delivery_role == "to"`).
        if delivery_role == "to" && env.kind == MessageKind::JobRequest {
            if recip_kind == CorrespondentKind::Human {
                return Err(FedError::BadRequest(format!(
                    "Cannot submit job_request directly to human mailbox {eff_canonical}"
                )));
            }
            let requester_addr = auth_actor
                .map(|a| &a.address)
                .unwrap_or(&env.from);
            let requester_is_human = auth_actor.is_some_and(|a| a.is_human);

            let (authorized_payload, perm_auth) = self
                .authorize_execution_metadata_tx(
                    &mut *tx,
                    source,
                    requester_addr,
                    requester_is_human,
                    effective_recipient,
                    &env.payload,
                    env.invoked_by.as_ref(),
                    env.sponsored_by.as_ref(),
                    local_studio_ctx,
                    now,
                )
                .await?;

            let request_id = Uuid::new_v4();
            let req_id_str = request_id.to_string();
            let raw_payload_str = to_json(&env.payload)?;
            let auth_payload_str = to_json(&authorized_payload)?;
            let atts_json_str = to_json(&env.attachments)?;
            let eff_att_hash = attachments_hash(&env.attachments)?;
            let recip_hash = recipients_hash(&env.to, &env.cc)?;
            let auth_hash = authorized_content_hash(&env.attachments, &authorized_payload, 1)
                .map_err(FedError::Internal)?;
            let perm_auth_str = to_json(&perm_auth)?;
            let studio_ctx_str = local_studio_ctx.map(to_json).transpose()?;

            sqlx::query(
                "INSERT INTO fed_pending_requests
                    (id, site_id, delivery_seq, origin_site, message_id, original_from,
                     target_address, conversation_address, invoked_by, sponsored_by,
                     local_studio_ctx, current_revision, effective_payload, effective_attachments,
                     wire_content_hash, authorized_content_hash, permission_auth,
                     effective_attachments_hash, recipients_hash, status, expires_at, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, 1, $12, $13, $14, $15, $16, $17, $18, 'waiting', $19, $20, $20)",
            )
            .bind(&req_id_str)
            .bind(self.site_id())
            .bind(delivery_seq)
            .bind(&env.origin_site)
            .bind(&env.message_id)
            .bind(env.from.as_canonical())
            .bind(&recip_canonical)
            .bind(&eff_canonical)
            .bind(env.invoked_by.as_ref().map(Address::as_canonical))
            .bind(env.sponsored_by.as_ref().map(Address::as_canonical))
            .bind(studio_ctx_str.as_deref())
            .bind(&auth_payload_str)
            .bind(&atts_json_str)
            .bind(&signed.content_hash)
            .bind(&auth_hash)
            .bind(&perm_auth_str)
            .bind(&eff_att_hash)
            .bind(&recip_hash)
            .bind(env.expires_at.map(dt_to_ms))
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query(
                "UPDATE fed_mailbox_deliveries SET pending_request_id = $2 WHERE seq = $1",
            )
            .bind(delivery_seq)
            .bind(&req_id_str)
            .execute(&mut *tx)
            .await?;

            let rev_id = Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO fed_request_revisions
                    (id, request_id, revision, action_id, raw_payload_json, authorized_payload_json,
                     attachments_json, wire_content_hash, authorized_content_hash, attachments_hash, edited_by, created_at)
                 VALUES ($1, $2, 1, NULL, $3, $4, $5, $6, $7, $8, $9, $10)",
            )
            .bind(&rev_id)
            .bind(&req_id_str)
            .bind(&raw_payload_str)
            .bind(&auth_payload_str)
            .bind(&atts_json_str)
            .bind(&signed.content_hash)
            .bind(&auth_hash)
            .bind(&eff_att_hash)
            .bind(env.from.as_canonical())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            let has_causal_ancestors = self
                .pending_causal_ancestors_for_request_tx(&mut *tx, request_id, effective_recipient)
                .await?;
            let gate_cross_site = self.is_cross_site_gate_enabled_tx(&mut *tx).await?;
            let cross_site_inbound_hold = gate_cross_site && env.origin_site != self.site_id();
            let routine_hold =
                matches!(access_decision, AgentAccessDecision::Hold { .. }) || hold_inbound;
            let needs_approval = force_hold
                || cross_site_inbound_hold
                || (routine_hold && !local_gate_share_active)
                || has_causal_ancestors;

            let mut hold_id_out = None;
            if needs_approval {
                let hold_reason = match &access_decision {
                    AgentAccessDecision::Hold { reason, .. } if !has_causal_ancestors => reason.clone(),
                    _ if cross_site_inbound_hold && !has_causal_ancestors && !routine_hold && !force_hold => {
                        "Cross-site Mail Gate policy requires inbound approval".to_owned()
                    }
                    _ if has_causal_ancestors && !routine_hold && !force_hold => {
                        "Ancestor correspondence in reply chain awaits approval".to_owned()
                    }
                    _ if hold_inbound => "Inbound hold enabled on target resource".to_owned(),
                    _ => "Inbound Mail Gate approval required".to_owned(),
                };
                sqlx::query(
                    "UPDATE fed_pending_requests SET status = 'held', updated_at = $2 WHERE id = $1",
                )
                .bind(&req_id_str)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                let hold_id = Uuid::new_v4();
                let hold_id_str = hold_id.to_string();
                let tid_opt = local_studio_ctx.map(|c| c.thread_id.as_str());
                let tseq_opt = local_studio_ctx.map(|c| c.post_seq);
                sqlx::query(
                    "INSERT INTO fed_holds
                        (id, site_id, direction, origin_site, message_id, delivery_seq,
                         pending_request_id, target_address, revision, authorized_content_hash,
                         recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                         expires_at, reason, status, created_at)
                     VALUES ($1, $2, 'inbound', $3, $4, $5, $6, $7, 1, $8, $9, $10, 0, $11, $12, $13, $14, 'pending', $15)",
                )
                .bind(&hold_id_str)
                .bind(self.site_id())
                .bind(&env.origin_site)
                .bind(&env.message_id)
                .bind(delivery_seq)
                .bind(&req_id_str)
                .bind(&eff_canonical)
                .bind(&auth_hash)
                .bind(&recip_hash)
                .bind(&eff_att_hash)
                .bind(tid_opt)
                .bind(tseq_opt)
                .bind(env.expires_at.map(dt_to_ms))
                .bind(&hold_reason)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;

                sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                    .bind(delivery_seq)
                    .bind(&hold_id_str)
                    .execute(&mut *tx)
                    .await?;

                let (scope, approvers_vec) = match &access_decision {
                    AgentAccessDecision::Hold { approvers, reason } => {
                        let sc = if reason.contains("Account slot") {
                            "account-borrow"
                        } else if cross_site_inbound_hold {
                            "cross-site"
                        } else {
                            "resource-owner"
                        };
                        let apps = if !approvers.is_empty() {
                            approvers.clone()
                        } else {
                            self.local_site_admin_addresses_tx(&mut *tx).await?
                        };
                        (sc, apps)
                    }
                    _ => {
                        let sc = if cross_site_inbound_hold {
                            "cross-site"
                        } else if hold_inbound || force_hold || has_causal_ancestors {
                            "local"
                        } else {
                            "resource-owner"
                        };
                        (sc, self.local_site_admin_addresses_tx(&mut *tx).await?)
                    }
                };
                let approvers_json = to_json(&approvers_vec)?;
                let preview: String = authorized_payload.text.chars().take(160).collect();
                let att_paths_json = attachment_names_json(&env.attachments);
                let sender_canon = effective_caller.as_canonical();
                let sender_harness = self
                    .lookup_correspondent_harness_tx(&mut *tx, &sender_canon)
                    .await;
                let recipient_harness = self
                    .lookup_correspondent_harness_tx(&mut *tx, &eff_canonical)
                    .await;
                sqlx::query(
                    "INSERT OR IGNORE INTO studio_hold_meta
                        (hold_id, thread_id, triggered_by_seq, run_id, sender, sender_harness,
                         sender_site, recipient, recipient_harness, recipient_site, scope,
                         payload_preview, attachment_paths_json, approvers_json)
                     VALUES ($1, $2, $3, NULL, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
                )
                .bind(&hold_id_str)
                .bind(tid_opt.unwrap_or(""))
                .bind(tseq_opt)
                .bind(&sender_canon)
                .bind(&sender_harness)
                .bind(&effective_caller.site)
                .bind(&eff_canonical)
                .bind(&recipient_harness)
                .bind(&effective_recipient.site)
                .bind(scope)
                .bind(&preview)
                .bind(&att_paths_json)
                .bind(&approvers_json)
                .execute(&mut *tx)
                .await?;

                self.cascade_causal_hold_to_waiting_descendants_tx(
                    &mut *tx,
                    &env.origin_site,
                    &env.message_id,
                    tid_opt,
                    tseq_opt,
                    effective_recipient,
                    now,
                )
                .await?;
                hold_id_out = Some(hold_id);
            } else {
                let _ = self
                    .admit_next_turn_tx(&mut *tx, effective_recipient, now)
                    .await?;
            }

            let row = sqlx::query(
                "SELECT status, conversation_address, admitted_turn_id
                 FROM fed_pending_requests WHERE id = $1",
            )
            .bind(&req_id_str)
            .fetch_one(&mut *tx)
            .await?;
            let status: String = row.get(0);
            let turn_id = row
                .get::<Option<String>, _>(2)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            return Ok(DeliveryReceipt {
                receipt_id,
                receipt_seq: 1,
                origin_site: env.origin_site.clone(),
                message_id: env.message_id.clone(),
                local_recipient: local_recipient.clone(),
                delivery_role: delivery_role.to_owned(),
                content_hash: signed.content_hash.clone(),
                status,
                pending_request_id: Some(request_id),
                bound_child_address: alias_target,
                replacement_address,
                admitted_turn_id: turn_id,
                hold_id: hold_id_out,
                received_at,
            });
        }

        // 8. Passive inbound delivery hold check (non-job_request or CC, §4.2).
        let gate_cross_site = self.is_cross_site_gate_enabled_tx(&mut *tx).await?;
        let cross_site_passive_hold = gate_cross_site
            && env.origin_site != self.site_id()
            && env.kind != MessageKind::Result;
        let routine_hold =
            matches!(access_decision, AgentAccessDecision::Hold { .. }) || hold_inbound;
        if recip_kind != CorrespondentKind::Human
            && (cross_site_passive_hold || (routine_hold && !local_gate_share_active))
        {
            let hold_id = Uuid::new_v4();
            let hold_id_str = hold_id.to_string();
            let recip_hash = recipients_hash(&env.to, &env.cc)?;
            let att_hash = attachments_hash(&env.attachments)?;
            let hold_reason = match &access_decision {
                AgentAccessDecision::Hold { reason, .. } => reason.clone(),
                _ if cross_site_passive_hold => {
                    "Cross-site Mail Gate policy requires inbound approval".to_owned()
                }
                _ => "Inbound passive delivery requires Mail Gate approval".to_owned(),
            };
            sqlx::query(
                "INSERT INTO fed_holds
                    (id, site_id, direction, origin_site, message_id, delivery_seq,
                     pending_request_id, target_address, revision, authorized_content_hash,
                     recipients_hash, attachments_hash, manual_hold, expires_at, reason, status, created_at)
                 VALUES ($1, $2, 'inbound', $3, $4, $5, NULL, $6, 1, $7, $8, $9, 0, $10, $11, 'pending', $12)",
            )
            .bind(&hold_id_str)
            .bind(self.site_id())
            .bind(&env.origin_site)
            .bind(&env.message_id)
            .bind(delivery_seq)
            .bind(&eff_canonical)
            .bind(&signed.content_hash)
            .bind(&recip_hash)
            .bind(&att_hash)
            .bind(env.expires_at.map(dt_to_ms))
            .bind(&hold_reason)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                .bind(delivery_seq)
                .bind(&hold_id_str)
                .execute(&mut *tx)
                .await?;

            let scope = if cross_site_passive_hold {
                "cross-site"
            } else {
                "resource-owner"
            };
            let approvers_vec = match &access_decision {
                AgentAccessDecision::Hold { approvers, .. } if !approvers.is_empty() => {
                    approvers.clone()
                }
                _ => self.local_site_admin_addresses_tx(&mut *tx).await?,
            };
            let approvers_json = to_json(&approvers_vec)?;
            let preview: String = env.payload.text.chars().take(160).collect();
            let att_paths_json = attachment_names_json(&env.attachments);
            let sender_canon = effective_caller.as_canonical();
            let sender_harness = self
                .lookup_correspondent_harness_tx(&mut *tx, &sender_canon)
                .await;
            let recipient_harness = self
                .lookup_correspondent_harness_tx(&mut *tx, &eff_canonical)
                .await;
            sqlx::query(
                "INSERT OR IGNORE INTO studio_hold_meta
                    (hold_id, thread_id, triggered_by_seq, run_id, sender, sender_harness,
                     sender_site, recipient, recipient_harness, recipient_site, scope,
                     payload_preview, attachment_paths_json, approvers_json)
                 VALUES ($1, '', NULL, NULL, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
            )
            .bind(&hold_id_str)
            .bind(&sender_canon)
            .bind(&sender_harness)
            .bind(&effective_caller.site)
            .bind(&eff_canonical)
            .bind(&recipient_harness)
            .bind(&effective_recipient.site)
            .bind(scope)
            .bind(&preview)
            .bind(&att_paths_json)
            .bind(&approvers_json)
            .execute(&mut *tx)
            .await?;

            return Ok(DeliveryReceipt {
                receipt_id,
                receipt_seq: 1,
                origin_site: env.origin_site.clone(),
                message_id: env.message_id.clone(),
                local_recipient: local_recipient.clone(),
                delivery_role: delivery_role.to_owned(),
                content_hash: signed.content_hash.clone(),
                status: "held".into(),
                pending_request_id: None,
                bound_child_address: alias_target,
                replacement_address,
                admitted_turn_id: None,
                hold_id: Some(hold_id),
                received_at,
            });
        }

        // 9. Handle Result correlation on origin and optional result_wake admission.
        let mut woke_turn = None;
        if env.kind == MessageKind::Result && delivery_role == "to" {
            self.correlate_result_tx(&mut *tx, env).await?;
            if self.config.auto_wake_on_result && recip_kind == CorrespondentKind::Conversation {
                woke_turn = self
                    .admit_next_turn_tx(&mut *tx, effective_recipient, now)
                    .await?;
            }
        }

        Ok(DeliveryReceipt {
            receipt_id,
            receipt_seq: 1,
            origin_site: env.origin_site.clone(),
            message_id: env.message_id.clone(),
            local_recipient: local_recipient.clone(),
            delivery_role: delivery_role.to_owned(),
            content_hash: signed.content_hash.clone(),
            status: "delivered".into(),
            pending_request_id: None,
            bound_child_address: alias_target,
            replacement_address,
            admitted_turn_id: woke_turn,
            hold_id: None,
            received_at,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_receipt_from_existing_tx(
        &self,
        tx: &mut SqliteConnection,
        receipt_id: Uuid,
        receipt_seq: u64,
        origin_site: &str,
        message_id: &str,
        local_recipient: &Address,
        delivery_role: &str,
        content_hash: &str,
        bound_child: Option<String>,
        received_at: DateTime<Utc>,
    ) -> FedResult<DeliveryReceipt> {
        let req_row = sqlx::query(
            "SELECT id, status, conversation_address, admitted_turn_id, wire_content_hash
             FROM fed_pending_requests
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3 AND target_address = $4",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(message_id)
        .bind(local_recipient.as_canonical())
        .fetch_optional(&mut *tx)
        .await?;

        let bound_addr = bound_child.as_deref().map(Address::from_str).transpose()?;
        let replacement = bound_addr
            .as_ref()
            .filter(|b| !same_account_id(b, local_recipient))
            .cloned();

        if let Some(row) = req_row {
            let req_id_str: String = row.get(0);
            let request_id = parse_uuid(&req_id_str)?;
            let status: String = row.get(1);
            let conv: Option<String> = row.get(2);
            let admitted_turn_id = row
                .get::<Option<String>, _>(3)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let wire_hash: String = row.get(4);
            let hold_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM fed_holds
                 WHERE site_id = $1 AND pending_request_id = $2 AND status = 'pending'
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&req_id_str)
            .fetch_optional(&mut *tx)
            .await?
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
            let eff_rep = replacement.or_else(|| {
                conv.as_deref()
                    .and_then(|c| Address::from_str(c).ok())
                    .filter(|c| !same_account_id(c, local_recipient))
            });
            return Ok(DeliveryReceipt {
                receipt_id,
                receipt_seq,
                origin_site: origin_site.to_owned(),
                message_id: message_id.to_owned(),
                local_recipient: local_recipient.clone(),
                delivery_role: delivery_role.to_owned(),
                content_hash: if wire_hash.is_empty() {
                    content_hash.to_owned()
                } else {
                    wire_hash
                },
                status,
                pending_request_id: Some(request_id),
                bound_child_address: bound_addr,
                replacement_address: eff_rep,
                admitted_turn_id,
                hold_id,
                received_at,
            });
        }

        Ok(DeliveryReceipt {
            receipt_id,
            receipt_seq,
            origin_site: origin_site.to_owned(),
            message_id: message_id.to_owned(),
            local_recipient: local_recipient.clone(),
            delivery_role: delivery_role.to_owned(),
            content_hash: content_hash.to_owned(),
            status: "delivered".into(),
            pending_request_id: None,
            bound_child_address: bound_addr,
            replacement_address: replacement,
            admitted_turn_id: None,
            hold_id: None,
            received_at,
        })
    }

    /// Check whether a `MailboxDelivery` row is eligible as passive correspondence (§4.3).
    pub(crate) async fn is_eligible_correspondence_tx(
        &self,
        tx: &mut SqliteConnection,
        delivery_seq: i64,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        let now_ms = dt_to_ms(now);
        let Some(row) = sqlx::query(
            "SELECT included_in_turn_id, retracted, expires_at, kind, delivery_role,
                    hold_id, pending_request_id
             FROM fed_mailbox_deliveries
             WHERE site_id = $1 AND seq = $2",
        )
        .bind(self.site_id())
        .bind(delivery_seq)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(false);
        };

        let included: Option<String> = row.get(0);
        let retracted = row.get::<i64, _>(1) != 0;
        let expires_at: Option<i64> = row.get(2);
        let kind: String = row.get(3);
        let role: String = row.get(4);
        let hold_id: Option<String> = row.get(5);
        let pr_id: Option<String> = row.get(6);

        if included.is_some() || retracted {
            return Ok(false);
        }
        if expires_at.is_some_and(|exp| exp <= now_ms) {
            return Ok(false);
        }
        if kind == "job_request" && role == "to" {
            return Ok(false);
        }
        if let Some(hid) = hold_id {
            let h_status: Option<String> =
                sqlx::query_scalar("SELECT status FROM fed_holds WHERE id = $1")
                    .bind(&hid)
                    .fetch_optional(&mut *tx)
                    .await?;
            if h_status.as_deref() != Some("released") {
                return Ok(false);
            }
        }
        if let Some(pid) = pr_id {
            let p_status: Option<String> =
                sqlx::query_scalar("SELECT status FROM fed_pending_requests WHERE id = $1")
                    .bind(&pid)
                    .fetch_optional(&mut *tx)
                    .await?;
            if matches!(
                p_status.as_deref(),
                Some("held" | "rejected" | "withdrawn" | "expired")
            ) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Advance `fed_correspondents.mailbox_cursor` contiguously past finalized deliveries
    /// (§4.3 `advance_contiguous_mailbox_cursor`).
    pub(crate) async fn advance_contiguous_mailbox_cursor_tx(
        &self,
        tx: &mut SqliteConnection,
        conv_addr: &Address,
        now: DateTime<Utc>,
    ) -> FedResult<i64> {
        let conv_rows = sqlx::query(
            "SELECT address, mailbox_cursor
             FROM fed_correspondents
             WHERE site_id = $1 AND kind = 'conversation'",
        )
        .bind(self.site_id())
        .fetch_all(&mut *tx)
        .await?;

        let Some((corr_addr_str, initial_cursor)) = conv_rows.into_iter().find_map(|r| {
            let addr_str: String = r.get(0);
            let cursor: i64 = r.get(1);
            Address::from_str(&addr_str)
                .ok()
                .filter(|a| same_account_id(a, conv_addr))
                .map(|_| (addr_str, cursor))
        }) else {
            return Ok(0);
        };

        let now_ms = dt_to_ms(now);
        let suffix_like = conv_addr
            .id
            .as_deref()
            .map(|id| format!("%@{}~{}", conv_addr.site, id));
        let rows = sqlx::query(
            "SELECT seq, COALESCE(bound_child_address, local_recipient) AS eff_addr,
                    included_in_turn_id, retracted, expires_at, hold_id, pending_request_id
             FROM fed_mailbox_deliveries
             WHERE site_id = $1
               AND seq > $2
               AND (COALESCE(bound_child_address, local_recipient) = $3
                    OR ($4 IS NOT NULL AND LOWER(COALESCE(bound_child_address, local_recipient)) LIKE LOWER($4)))
             ORDER BY seq ASC",
        )
        .bind(self.site_id())
        .bind(initial_cursor)
        .bind(&corr_addr_str)
        .bind(suffix_like.as_deref())
        .fetch_all(&mut *tx)
        .await?;

        let mut cursor = initial_cursor;
        for row in rows {
            let seq: i64 = row.get(0);
            let eff_addr_str: String = row.get(1);
            let Ok(eff_addr) = Address::from_str(&eff_addr_str) else {
                continue;
            };
            if !same_account_id(&eff_addr, conv_addr) {
                continue;
            }
            let included_in_turn_id: Option<String> = row.get(2);
            let retracted = row.get::<i64, _>(3) != 0;
            let expires_at: Option<i64> = row.get(4);
            let hold_id: Option<String> = row.get(5);
            let pending_request_id: Option<String> = row.get(6);

            let finalized = if included_in_turn_id.is_some()
                || retracted
                || expires_at.is_some_and(|exp| exp <= now_ms)
            {
                true
            } else if pending_request_id.is_none()
                && let Some(hid) = hold_id
            {
                let h_status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM fed_holds WHERE id = $1")
                        .bind(&hid)
                        .fetch_optional(&mut *tx)
                        .await?;
                matches!(h_status.as_deref(), Some("rejected" | "invalidated"))
            } else if let Some(pr_id) = pending_request_id {
                let p_status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM fed_pending_requests WHERE id = $1")
                        .bind(&pr_id)
                        .fetch_optional(&mut *tx)
                        .await?;
                matches!(
                    p_status.as_deref(),
                    Some("rejected" | "withdrawn" | "expired")
                )
            } else {
                false
            };

            if !finalized {
                break;
            }
            cursor = seq;
        }

        if cursor != initial_cursor {
            sqlx::query(
                "UPDATE fed_correspondents
                 SET mailbox_cursor = $3, updated_at = $4
                 WHERE site_id = $1 AND address = $2",
            )
            .bind(self.site_id())
            .bind(&corr_addr_str)
            .bind(cursor)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
        }

        Ok(cursor)
    }

    /// Retract unconsumed passive CC deliveries for `(origin_site, message_id)` (§4.1, §4.2).
    pub(crate) async fn retract_unconsumed_cc_deliveries_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        message_id: &str,
        _now: DateTime<Utc>,
    ) -> FedResult<u64> {
        let count = sqlx::query(
            "UPDATE fed_mailbox_deliveries
             SET retracted = 1
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3
               AND delivery_role = 'cc' AND included_in_turn_id IS NULL",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(message_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        Ok(count)
    }

    async fn update_unconsumed_cc_deliveries_tx(
        &self,
        tx: &mut SqliteConnection,
        origin_site: &str,
        message_id: &str,
        authorized_payload: &Payload,
        new_attachments: &[AttachmentManifest],
    ) -> FedResult<u64> {
        let payload_json = to_json(authorized_payload)?;
        let atts_json =
            serde_json::to_string(new_attachments).map_err(|e| FedError::Internal(e.into()))?;
        let count = sqlx::query(
            "UPDATE fed_mailbox_deliveries
             SET effective_payload = $4, effective_attachments = $5
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3
               AND delivery_role = 'cc' AND included_in_turn_id IS NULL AND retracted = 0",
        )
        .bind(self.site_id())
        .bind(origin_site)
        .bind(message_id)
        .bind(&payload_json)
        .bind(&atts_json)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        Ok(count)
    }

    /// Synchronize local `OriginDelivery` or enqueue a monotonic `SignedReceipt` in `fed_outbox` (§4.1, §4.2).
    pub(crate) async fn sync_origin_delivery_and_optional_peer_receipt_tx(
        &self,
        tx: &mut SqliteConnection,
        pr_id: Uuid,
        push_receipt: bool,
        replacement_address: Option<&Address>,
        now: DateTime<Utc>,
    ) -> FedResult<bool> {
        let pr_id_str = pr_id.to_string();
        let Some(row) = sqlx::query(
            "SELECT pr.delivery_seq, pr.origin_site, pr.message_id, pr.target_address,
                    pr.conversation_address, pr.wire_content_hash, pr.status, pr.admitted_turn_id,
                    md.receipt_id, md.receipt_seq, md.delivery_role, md.bound_child_address, md.received_at
             FROM fed_pending_requests pr
             JOIN fed_mailbox_deliveries md ON md.seq = pr.delivery_seq
             WHERE pr.id = $1",
        )
        .bind(&pr_id_str)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(false);
        };

        let delivery_seq: i64 = row.get(0);
        let origin_site: String = row.get(1);
        let message_id: String = row.get(2);
        let target_address = Address::from_str(row.get::<&str, _>(3))?;
        let conv_opt: Option<String> = row.get(4);
        let wire_hash: String = row.get(5);
        let pr_status: String = row.get(6);
        let admitted_turn_id = row
            .get::<Option<String>, _>(7)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let receipt_id = parse_uuid(row.get::<&str, _>(8))?;
        let prev_seq = (row.get::<i64, _>(9).max(0)) as u64;
        let next_seq = prev_seq + 1;
        let delivery_role: String = row.get(10);
        let bound_child = row
            .get::<Option<String>, _>(11)
            .as_deref()
            .map(Address::from_str)
            .transpose()?;
        let received_at = ms_to_dt(row.get(12));

        sqlx::query("UPDATE fed_mailbox_deliveries SET receipt_seq = $2 WHERE seq = $1")
            .bind(delivery_seq)
            .bind(next_seq as i64)
            .execute(&mut *tx)
            .await?;

        let hold_id = sqlx::query_scalar::<_, String>(
            "SELECT id FROM fed_holds
             WHERE site_id = $1 AND pending_request_id = $2 AND status = 'pending'
             ORDER BY created_at DESC LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&pr_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .as_deref()
        .map(parse_uuid)
        .transpose()?;

        let effective_replacement = replacement_address.cloned().or_else(|| {
            conv_opt
                .as_deref()
                .and_then(|c| Address::from_str(c).ok())
                .filter(|c| !same_account_id(c, &target_address))
        });

        let receipt = DeliveryReceipt {
            receipt_id,
            receipt_seq: next_seq,
            origin_site: origin_site.clone(),
            message_id: message_id.clone(),
            local_recipient: target_address.clone(),
            delivery_role,
            content_hash: wire_hash,
            status: pr_status,
            pending_request_id: Some(pr_id),
            bound_child_address: bound_child,
            replacement_address: effective_replacement,
            admitted_turn_id,
            hold_id,
            received_at,
        };

        if origin_site == self.site_id() {
            self.apply_receipt_to_origin_delivery_tx(
                &mut *tx,
                self.site_id(),
                &message_id,
                &target_address.as_canonical(),
                &receipt,
            )
            .await?;
            let _ = now;
            return Ok(false);
        }

        if !push_receipt {
            return Ok(false);
        }

        let signed_receipt = self
            .identity
            .sign_receipt(receipt)
            .map_err(FedError::Internal)?;
        let payload_json = to_json(&signed_receipt)?;
        let outbox_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO fed_outbox
                (id, site_id, kind, target_site, target_recipient, message_id, payload_json)
             VALUES ($1, $2, 'receipt', $3, $4, $5, $6)",
        )
        .bind(&outbox_id)
        .bind(self.site_id())
        .bind(&origin_site)
        .bind(target_address.as_canonical())
        .bind(&message_id)
        .bind(&payload_json)
        .execute(&mut *tx)
        .await?;
        Ok(true)
    }

    /// Receive a raw JSON `SignedReceipt` (`POST /fed/v1/peer/receipt`, §4.1).
    pub async fn receive_peer_receipt_raw(
        &self,
        expected_peer_site: Option<&str>,
        raw_body: &[u8],
    ) -> FedResult<()> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("Receipt payload must be valid UTF-8".into()))?;
        let signed: SignedReceipt = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedReceipt JSON: {e}")))?;
        let raw_receipt = extract_raw_json_member(raw_str, "receipt")
            .map_err(|e| FedError::BadRequest(format!("Invalid receipt JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'receipt' member".into()))?;
        self.receive_peer_receipt_impl(expected_peer_site, signed, Some(raw_receipt))
            .await
    }

    /// Receive a typed `SignedReceipt` (`POST /fed/v1/peer/receipt`, §4.1).
    pub async fn receive_peer_receipt(
        &self,
        expected_peer_site: Option<&str>,
        signed: SignedReceipt,
    ) -> FedResult<()> {
        self.receive_peer_receipt_impl(expected_peer_site, signed, None)
            .await
    }

    async fn receive_peer_receipt_impl(
        &self,
        expected_peer_site: Option<&str>,
        signed: SignedReceipt,
        verbatim_receipt_json: Option<String>,
    ) -> FedResult<()> {
        if let Some(expected) = expected_peer_site
            && expected != signed.signer_site
        {
            return Err(FedError::Forbidden(format!(
                "Peer site {expected} cannot deliver receipt signed by {}",
                signed.signer_site
            )));
        }
        if signed.signer_site != signed.receipt.local_recipient.site {
            return Err(FedError::Forbidden(format!(
                "Receipt signer {} does not match local_recipient site {}",
                signed.signer_site, signed.receipt.local_recipient.site
            )));
        }
        if signed.receipt.origin_site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Receipt origin_site {} does not match this site {}",
                signed.receipt.origin_site,
                self.site_id()
            )));
        }
        let peer = self.require_pinned_peer(&signed.signer_site).await?;
        if peer.blocked {
            return Err(FedError::Forbidden(format!(
                "Peer site {} is blocked",
                signed.signer_site
            )));
        }
        if let Some(raw_receipt) = verbatim_receipt_json {
            verify_signed_receipt_verbatim(
                &raw_receipt,
                &signed.signer_site,
                &signed.signature_b64,
                &peer.public_key_b64,
            )
            .map_err(|e| FedError::Forbidden(format!("Receipt verification failed: {e}")))?;
        } else {
            verify_signed_receipt(&signed, &peer.public_key_b64)
                .map_err(|e| FedError::Forbidden(format!("Receipt verification failed: {e}")))?;
        }

        let mut tx = self.db.begin_write().await?;
        self.apply_receipt_to_origin_delivery_tx(
            &mut *tx,
            self.site_id(),
            &signed.receipt.message_id,
            &signed.receipt.local_recipient.as_canonical(),
            &signed.receipt,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Edit a waiting or held pending request (`POST /fed/v1/requests/{id}/edit` or `SignedPeerControl::Edit`, §4.2).
    pub async fn edit_pending_request(
        &self,
        actor: &Actor,
        request_id: Uuid,
        body: EditPendingRequestBody,
    ) -> FedResult<EditPendingResponse> {
        let now = Utc::now();
        let (manifests, _) = self
            .prepare_attachments(&body.attachments, &body.attachment_refs)
            .await?;
        let mut tx = self.db.begin_write().await?;
        let resp = self
            .edit_pending_request_tx(
                &mut *tx,
                AuthMetadataSource::LocalEdit,
                &actor.address,
                actor.is_human,
                request_id,
                body.expected_revision,
                body.action_id,
                &body.payload,
                &manifests,
                now,
            )
            .await?;
        tx.commit().await?;
        self.notify_outbox();
        self.notify_turn_queued_for_request(request_id).await;
        self.refresh_deadline_timer();
        Ok(resp)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn edit_pending_request_tx(
        &self,
        tx: &mut SqliteConnection,
        source: AuthMetadataSource,
        editor: &Address,
        editor_is_human: bool,
        request_id: Uuid,
        expected_revision: Option<u64>,
        action_id: Option<Uuid>,
        new_payload: &Payload,
        new_attachments: &[AttachmentManifest],
        now: DateTime<Utc>,
    ) -> FedResult<EditPendingResponse> {
        let req_id_str = request_id.to_string();
        let now_ms = dt_to_ms(now);

        let pre = sqlx::query(
            "SELECT original_from, target_address, conversation_address
             FROM fed_pending_requests WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Pending request {request_id} not found")))?;

        let orig_from = Address::from_str(pre.get::<&str, _>(0))?;
        if !same_account_id(editor, &orig_from) {
            return Err(FedError::Forbidden(
                "Only the original sender may edit a pending request".into(),
            ));
        }

        let eff_conv_addr = Address::from_str(
            pre.get::<Option<String>, _>(2)
                .as_deref()
                .unwrap_or_else(|| pre.get::<&str, _>(1)),
        )?;

        self.materialize_expired_state_tx(
            &mut *tx,
            ExpiryScope::Conversation(eff_conv_addr.clone()),
            now,
        )
        .await?;

        let row = sqlx::query(
            "SELECT status, current_revision, admitted_turn_id, origin_site, message_id,
                    delivery_seq, target_address, conversation_address, invoked_by, sponsored_by,
                    local_studio_ctx, recipients_hash, expires_at
             FROM fed_pending_requests WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_one(&mut *tx)
        .await?;

        // Idempotent replay for retried edit actions.
        if let Some(aid) = action_id
            && let Some(prev_rev) = sqlx::query(
                "SELECT revision, wire_content_hash FROM fed_request_revisions
                 WHERE request_id = $1 AND action_id = $2",
            )
            .bind(&req_id_str)
            .bind(aid.to_string())
            .fetch_optional(&mut *tx)
            .await?
        {
            return Ok(EditPendingResponse {
                confirmed: true,
                status: "confirmed".into(),
                request_id: Some(request_id),
                revision: Some((prev_rev.get::<i64, _>(0).max(1)) as u64),
                content_hash: Some(prev_rev.get(1)),
                invalidated_holds: Some(0),
            });
        }

        let status: String = row.get(0);
        let current_rev = (row.get::<i64, _>(1).max(1)) as u64;
        if let Some(exp_rev) = expected_revision
            && exp_rev != current_rev
        {
            return Err(FedError::conflict(format!(
                "Revision mismatch: expected {exp_rev}, current is {current_rev}"
            )));
        }

        let admitted_turn_id = row
            .get::<Option<String>, _>(2)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        match status.as_str() {
            "admitted" => {
                return Err(FedError::conflict_with_details(
                    "Request already admitted; send a correction message or cancel the turn",
                    json!({
                        "admitted_turn_id": admitted_turn_id,
                        "suggestion": "correction_or_cancellation"
                    }),
                ));
            }
            "withdrawn" | "expired" | "rejected" => {
                return Err(FedError::conflict(format!(
                    "Cannot edit request in terminal state '{status}'"
                )));
            }
            "waiting" | "held" => {}
            other => {
                return Err(FedError::conflict(format!(
                    "Unexpected request status '{other}'"
                )));
            }
        }

        // Verify all new_attachments exist in CommittedBlobs with matching size <= max_blob_bytes.
        for att in new_attachments {
            let stored = sqlx::query_scalar::<_, i64>(
                "SELECT size_bytes FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
            )
            .bind(self.site_id())
            .bind(&att.sha256)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| {
                FedError::BadRequest(format!(
                    "Attachment {} ({}) not found in CommittedBlobs",
                    att.name, att.sha256
                ))
            })?;
            if (stored as u64) != att.size_bytes || att.size_bytes > self.config.max_blob_bytes {
                return Err(FedError::BadRequest(format!(
                    "Attachment {} size invalid or exceeds site limit",
                    att.name
                )));
            }
        }

        let conv = self
            .load_agent_config_tx(&mut *tx, &eff_conv_addr)
            .await?
            .ok_or_else(|| FedError::conflict("Target agent no longer exists"))?;
        if conv.archived {
            return Err(FedError::conflict("Target agent is archived"));
        }
        let conv_addr = conv.address.clone();

        let origin_site: String = row.get(3);
        let message_id: String = row.get(4);
        let delivery_seq: i64 = row.get(5);
        let invoked_by = row
            .get::<Option<String>, _>(8)
            .as_deref()
            .map(Address::from_str)
            .transpose()?;
        let mut effective_sponsor = row
            .get::<Option<String>, _>(9)
            .as_deref()
            .map(Address::from_str)
            .transpose()?;
        let local_studio_ctx: Option<StudioWakeContext> = row
            .get::<Option<String>, _>(10)
            .as_deref()
            .and_then(|s| serde_json::from_str(s).ok());
        let recip_hash: String = row.get(11);
        let expires_at_ms: Option<i64> = row.get(12);

        let effective_caller = invoked_by.as_ref().unwrap_or(&orig_from);
        if source == AuthMetadataSource::LocalEdit
            && let Some(ref sp) = effective_sponsor
            && !self
                .has_active_sponsor_share_tx(&mut *tx, &conv_addr, sp, effective_caller, now)
                .await?
        {
            effective_sponsor = None;
        }

        let (authorized_payload, perm_auth) = self
            .authorize_execution_metadata_tx(
                &mut *tx,
                source,
                editor,
                editor_is_human,
                &conv_addr,
                new_payload,
                invoked_by.as_ref(),
                effective_sponsor.as_ref(),
                local_studio_ctx.as_ref(),
                now,
            )
            .await?;

        let decision = self
            .evaluate_inbound_access_tx(
                &mut *tx,
                &conv_addr,
                &orig_from,
                invoked_by.as_ref(),
                effective_sponsor.as_ref(),
                now,
            )
            .await?;
        if let AgentAccessDecision::Reject { reason } = &decision {
            return Err(FedError::Forbidden(reason.clone()));
        }

        let next_rev = current_rev + 1;
        let new_wire_hash = wire_content_hash_edited(new_attachments, new_payload, next_rev)
            .map_err(FedError::Internal)?;
        let new_auth_hash = authorized_content_hash(new_attachments, &authorized_payload, next_rev)
            .map_err(FedError::Internal)?;
        let new_att_hash = attachments_hash(new_attachments).map_err(FedError::Internal)?;

        let raw_payload_str = to_json(new_payload)?;
        let auth_payload_str = to_json(&authorized_payload)?;
        let atts_str =
            serde_json::to_string(new_attachments).map_err(|e| FedError::Internal(e.into()))?;
        let perm_auth_str = to_json(&perm_auth)?;

        let rev_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO fed_request_revisions
                (id, request_id, revision, action_id, raw_payload_json, authorized_payload_json,
                 attachments_json, wire_content_hash, authorized_content_hash, attachments_hash,
                 edited_by, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)",
        )
        .bind(&rev_id)
        .bind(&req_id_str)
        .bind(next_rev as i64)
        .bind(action_id.map(|u| u.to_string()))
        .bind(&raw_payload_str)
        .bind(&auth_payload_str)
        .bind(&atts_str)
        .bind(&new_wire_hash)
        .bind(&new_auth_hash)
        .bind(&new_att_hash)
        .bind(editor.as_canonical())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        sqlx::query(
            "UPDATE fed_pending_requests
             SET current_revision = $2,
                 conversation_address = $3,
                 effective_payload = $4,
                 permission_auth = $5,
                 sponsored_by = $6,
                 effective_attachments = $7,
                 wire_content_hash = $8,
                 authorized_content_hash = $9,
                 effective_attachments_hash = $10,
                 updated_at = $11
             WHERE id = $1",
        )
        .bind(&req_id_str)
        .bind(next_rev as i64)
        .bind(conv_addr.as_canonical())
        .bind(&auth_payload_str)
        .bind(&perm_auth_str)
        .bind(effective_sponsor.as_ref().map(Address::as_canonical))
        .bind(&atts_str)
        .bind(&new_wire_hash)
        .bind(&new_auth_hash)
        .bind(&new_att_hash)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        self.update_unconsumed_cc_deliveries_tx(
            &mut *tx,
            &origin_site,
            &message_id,
            &authorized_payload,
            new_attachments,
        )
        .await?;

        // Mandatory hold invalidation & return-to-held check (§4.2).
        let had_manual_hold: bool = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM fed_holds
             WHERE site_id = $1 AND pending_request_id = $2
               AND manual_hold = 1 AND status IN ('pending', 'released')",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_one(&mut *tx)
        .await?
            > 0;

        let old_hold_ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM fed_holds
             WHERE site_id = $1 AND pending_request_id = $2 AND status IN ('pending', 'released')",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_all(&mut *tx)
        .await?;

        let invalidated_count = self
            .invalidate_open_holds_count_tx(&mut *tx, request_id, now)
            .await?;

        let local_gate_share_active = orig_from.site == self.site_id()
            && effective_caller.site == self.site_id()
            && self
                .has_active_local_gate_share_tx(&mut *tx, &conv_addr, effective_caller, now)
                .await?;
        let has_causal_ancestors = self
            .pending_causal_ancestors_for_request_tx(&mut *tx, request_id, &conv_addr)
            .await?;
        let gate_cross_site = self.is_cross_site_gate_enabled_tx(&mut *tx).await?;
        let cross_site_inbound_hold = gate_cross_site && origin_site != self.site_id();
        let routine_hold =
            matches!(decision, AgentAccessDecision::Hold { .. }) || conv.hold_inbound;
        let needs_approval = cross_site_inbound_hold
            || (routine_hold && !local_gate_share_active)
            || had_manual_hold
            || has_causal_ancestors;

        if needs_approval {
            sqlx::query(
                "UPDATE fed_pending_requests SET status = 'held', updated_at = $2 WHERE id = $1",
            )
            .bind(&req_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            let new_hold_id = Uuid::new_v4().to_string();
            let reason = if cross_site_inbound_hold && !routine_hold && !had_manual_hold && !has_causal_ancestors {
                "Cross-site Mail Gate policy requires inbound approval"
            } else if has_causal_ancestors && !routine_hold && !had_manual_hold {
                "Ancestor correspondence in reply chain awaits approval"
            } else {
                "Inbound Mail Gate approval required"
            };
            let tid_opt = local_studio_ctx.as_ref().map(|c| c.thread_id.as_str());
            let tseq_opt = local_studio_ctx.as_ref().map(|c| c.post_seq);
            sqlx::query(
                "INSERT INTO fed_holds
                    (id, site_id, direction, origin_site, message_id, delivery_seq,
                     pending_request_id, target_address, revision, authorized_content_hash,
                     recipients_hash, attachments_hash, manual_hold, thread_id, thread_post_seq,
                     reason, status, expires_at, created_at)
                 VALUES ($1, $2, 'inbound', $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, 'pending', $16, $17)",
            )
            .bind(&new_hold_id)
            .bind(self.site_id())
            .bind(&origin_site)
            .bind(&message_id)
            .bind(delivery_seq)
            .bind(&req_id_str)
            .bind(conv_addr.as_canonical())
            .bind(next_rev as i64)
            .bind(&new_auth_hash)
            .bind(&recip_hash)
            .bind(&new_att_hash)
            .bind(if had_manual_hold { 1i64 } else { 0i64 })
            .bind(tid_opt)
            .bind(tseq_opt)
            .bind(reason)
            .bind(expires_at_ms)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;

            sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = $2 WHERE seq = $1")
                .bind(delivery_seq)
                .bind(&new_hold_id)
                .execute(&mut *tx)
                .await?;

            for old_hid in &old_hold_ids {
                sqlx::query("UPDATE studio_hold_meta SET hold_id = $2 WHERE hold_id = $1")
                    .bind(old_hid)
                    .bind(&new_hold_id)
                    .execute(&mut *tx)
                    .await?;
            }
            let preview: String = authorized_payload.text.chars().take(180).collect();
            let att_paths_json = attachment_names_json(new_attachments);
            let scope = if cross_site_inbound_hold {
                "cross-site"
            } else {
                "resource-owner"
            };
            let approvers_vec = match &decision {
                AgentAccessDecision::Hold { approvers, .. } if !approvers.is_empty() => {
                    approvers.clone()
                }
                _ => self.local_site_admin_addresses_tx(&mut *tx).await?,
            };
            let approvers_json = to_json(&approvers_vec)?;
            let sender_canon = orig_from.as_canonical();
            let sender_harness = if local_studio_ctx.is_some() {
                "studio".to_owned()
            } else {
                self.lookup_correspondent_harness_tx(&mut *tx, &sender_canon)
                    .await
            };
            sqlx::query(
                "INSERT INTO studio_hold_meta
                    (hold_id, thread_id, triggered_by_seq, sender, sender_harness, sender_site,
                     recipient, recipient_harness, recipient_site, scope, payload_preview,
                     attachment_paths_json, approvers_json)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
                 ON CONFLICT (hold_id) DO UPDATE SET
                    payload_preview = excluded.payload_preview,
                    attachment_paths_json = excluded.attachment_paths_json",
            )
            .bind(&new_hold_id)
            .bind(tid_opt.unwrap_or(""))
            .bind(tseq_opt)
            .bind(&sender_canon)
            .bind(&sender_harness)
            .bind(&orig_from.site)
            .bind(conv_addr.as_canonical())
            .bind(&conv.harness)
            .bind(&conv_addr.site)
            .bind(scope)
            .bind(&preview)
            .bind(&att_paths_json)
            .bind(&approvers_json)
            .execute(&mut *tx)
            .await?;

            self.cascade_causal_hold_to_waiting_descendants_tx(
                &mut *tx,
                &origin_site,
                &message_id,
                tid_opt,
                tseq_opt,
                &conv_addr,
                now,
            )
            .await?;
        } else {
            sqlx::query(
                "UPDATE fed_pending_requests SET status = 'waiting', updated_at = $2 WHERE id = $1",
            )
            .bind(&req_id_str)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query("UPDATE fed_mailbox_deliveries SET hold_id = NULL WHERE seq = $1")
                .bind(delivery_seq)
                .execute(&mut *tx)
                .await?;
            let _ = self
                .admit_next_turn_tx(&mut *tx, &conv_addr, now)
                .await?;
        }

        let _ = self
            .sync_origin_delivery_and_optional_peer_receipt_tx(
                &mut *tx,
                request_id,
                origin_site != self.site_id(),
                None,
                now,
            )
            .await?;

        Ok(EditPendingResponse {
            confirmed: true,
            status: "confirmed".into(),
            request_id: Some(request_id),
            revision: Some(next_rev),
            content_hash: Some(new_wire_hash),
            invalidated_holds: Some(invalidated_count),
        })
    }

    /// Withdraw a waiting or held pending request permanently (§4.2).
    pub async fn withdraw_pending_request(
        &self,
        actor: &Actor,
        request_id: Uuid,
    ) -> FedResult<WithdrawPendingResponse> {
        let now = Utc::now();
        let mut tx = self.db.begin_write().await?;
        let resp = self
            .withdraw_pending_request_tx(&mut *tx, &actor.address, request_id, now)
            .await?;
        tx.commit().await?;
        self.notify_outbox();
        self.refresh_deadline_timer();
        Ok(resp)
    }

    pub(crate) async fn withdraw_pending_request_tx(
        &self,
        tx: &mut SqliteConnection,
        requester: &Address,
        request_id: Uuid,
        now: DateTime<Utc>,
    ) -> FedResult<WithdrawPendingResponse> {
        let req_id_str = request_id.to_string();
        let now_ms = dt_to_ms(now);

        let pre = sqlx::query(
            "SELECT original_from, target_address, conversation_address
             FROM fed_pending_requests WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Pending request {request_id} not found")))?;

        let orig_from = Address::from_str(pre.get::<&str, _>(0))?;
        if !same_account_id(requester, &orig_from) {
            return Err(FedError::Forbidden(
                "Only the original sender may withdraw a pending request".into(),
            ));
        }

        let conv_addr = Address::from_str(
            pre.get::<Option<String>, _>(2)
                .as_deref()
                .unwrap_or_else(|| pre.get::<&str, _>(1)),
        )?;
        self.materialize_expired_state_tx(
            &mut *tx,
            ExpiryScope::Conversation(conv_addr.clone()),
            now,
        )
        .await?;

        let row = sqlx::query(
            "SELECT status, admitted_turn_id, origin_site, message_id
             FROM fed_pending_requests WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(&req_id_str)
        .fetch_one(&mut *tx)
        .await?;

        let status: String = row.get(0);
        let admitted_turn_id = row
            .get::<Option<String>, _>(1)
            .as_deref()
            .map(parse_uuid)
            .transpose()?;
        let origin_site: String = row.get(2);
        let message_id: String = row.get(3);

        match status.as_str() {
            "admitted" => {
                return Err(FedError::conflict_with_details(
                    "Request already admitted; request turn cancellation instead",
                    json!({
                        "admitted_turn_id": admitted_turn_id,
                        "suggestion": "cancel_turn"
                    }),
                ));
            }
            "withdrawn" => {
                return Ok(WithdrawPendingResponse {
                    status: "withdrawn".into(),
                    request_id: Some(request_id),
                });
            }
            "expired" | "rejected" => {
                return Err(FedError::conflict(format!(
                    "Request already in terminal state '{status}'"
                )));
            }
            "waiting" | "held" => {}
            other => {
                return Err(FedError::conflict(format!(
                    "Unexpected request status '{other}'"
                )));
            }
        }

        sqlx::query(
            "UPDATE fed_pending_requests SET status = 'withdrawn', updated_at = $2 WHERE id = $1",
        )
        .bind(&req_id_str)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        self.invalidate_open_holds_tx(&mut *tx, request_id, now)
            .await?;
        let _ = self
            .finalize_pre_admission_thread_run_tx(
                &mut *tx,
                request_id,
                "cancelled",
                "Withdrawn by requester",
                now,
            )
            .await?;
        let _ = self
            .retract_unconsumed_cc_deliveries_tx(&mut *tx, &origin_site, &message_id, now)
            .await?;
        let _ = self
            .advance_contiguous_mailbox_cursor_tx(&mut *tx, &conv_addr, now)
            .await?;
        let _ = self
            .sync_origin_delivery_and_optional_peer_receipt_tx(
                &mut *tx,
                request_id,
                origin_site != self.site_id(),
                None,
                now,
            )
            .await?;

        Ok(WithdrawPendingResponse {
            status: "withdrawn".into(),
            request_id: Some(request_id),
        })
    }

    /// Request a signed edit or withdrawal on a remote peer (`POST /fed/v1/requests/remote-control`, §4.1).
    pub async fn request_remote_control(
        &self,
        actor: &Actor,
        req: RemoteControlBody,
    ) -> FedResult<Value> {
        let now = Utc::now();
        if actor.address.site != self.site_id() {
            return Err(FedError::Forbidden("Actor not from this site".into()));
        }

        let (manifests, inline_uploads) = if req.action == PeerControlActionKind::Edit {
            let (m, _) = self
                .prepare_attachments(&req.attachments, &req.attachment_refs)
                .await?;
            let inline = inline_uploads_within_threshold(&req.attachments, &m);
            (m, inline)
        } else {
            (Vec::new(), Vec::new())
        };

        let mut tx = self.db.begin_write().await?;

        // Verify original sender owns this message: same_account_id(actor, original.from).
        let env_from_str: String = sqlx::query_scalar(
            "SELECT from_address FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $1 AND message_id = $2",
        )
        .bind(self.site_id())
        .bind(&req.message_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Message '{}' not found", req.message_id)))?;
        let original_from = Address::from_str(&env_from_str)?;
        if !same_account_id(&actor.address, &original_from) {
            return Err(FedError::Forbidden(
                "Only the original sender may issue remote control actions".into(),
            ));
        }

        // Look up origin deliveries (both direct target and any passive cc recipients).
        let del_rows = sqlx::query(
            "SELECT id, recipient_address, recipient_site, role, bound_child_address, replacement_address, status
             FROM fed_origin_deliveries
             WHERE site_id = $1 AND message_id = $2",
        )
        .bind(self.site_id())
        .bind(&req.message_id)
        .fetch_all(&mut *tx)
        .await?;

        let matching_to = del_rows.iter().find(|r| {
            r.get::<&str, _>(2) == req.target_recipient.site
                && Address::from_str(r.get::<&str, _>(1))
                    .is_ok_and(|a| same_account_id(&a, &req.target_recipient))
        });

        let effective_target = matching_to
            .and_then(|r| {
                r.get::<Option<String>, _>(5)
                    .or_else(|| r.get::<Option<String>, _>(4))
                    .and_then(|s| Address::from_str(&s).ok())
            })
            .unwrap_or_else(|| req.target_recipient.clone());

        if req.action == PeerControlActionKind::Edit {
            let Some(ref _payload) = req.payload else {
                return Err(FedError::BadRequest(
                    "Edit control requires non-null payload".into(),
                ));
            };
            // Re-evaluate outbound Mail Gate policy & same-site sponsorship at `now` (§4.1).
            let sender_paused: bool = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM fed_sender_pauses
                 WHERE site_id = $1 AND sender_address = $2 AND paused = 1",
            )
            .bind(self.site_id())
            .bind(actor.address.as_canonical())
            .fetch_one(&mut *tx)
            .await?
                > 0;
            if sender_paused {
                return Err(FedError::Forbidden(
                    "Sender is paused by outbound Mail Gate policy; edit requires human approval".into(),
                ));
            }
            let out_dec = self
                .evaluate_outbound_resource_access_tx(&mut *tx, &actor.address, &effective_target)
                .await?;
            if matches!(
                out_dec,
                crate::federation::peering::OutboundResourceDecision::NeedsApproval { .. }
            ) {
                return Err(FedError::Forbidden(
                    "Outbound resource access requires human approval; edit rejected".into(),
                ));
            }
        } else {
            // Withdraw: cancel any unsent Outbox /inbox entries before remote dispatch.
            let cancelled = sqlx::query(
                "UPDATE fed_outbox
                 SET status = 'failed_permanent', last_error = 'Withdrawn before remote delivery',
                     updated_at = $3
                 WHERE site_id = $1 AND kind = 'envelope' AND message_id = $2 AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(&req.message_id)
            .bind(dt_to_ms(now))
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if cancelled > 0 {
                sqlx::query(
                    "UPDATE fed_origin_deliveries
                     SET status = 'withdrawn', updated_at = $3
                     WHERE site_id = $1 AND message_id = $2 AND status IN ('pending_delivery', 'held_for_decision')",
                )
                .bind(self.site_id())
                .bind(&req.message_id)
                .bind(dt_to_ms(now))
                .execute(&mut *tx)
                .await?;
            }
        }

        // Enqueue SignedPeerControl for target + unconsumed passive CC recipients on remote sites.
        let mut targets: Vec<Address> = vec![req.target_recipient.clone()];
        for r in &del_rows {
            if r.get::<&str, _>(3) == "cc"
                && r.get::<&str, _>(2) != self.site_id()
                && let Ok(cc_addr) = Address::from_str(r.get::<&str, _>(1))
                && !targets.iter().any(|t| same_account_id(t, &cc_addr))
            {
                targets.push(cc_addr);
            }
        }

        let mut primary_outbox_id = None;
        for tgt in targets {
            let control = PeerControlPayload {
                version: ENVELOPE_VERSION,
                action: req.action,
                action_id: Uuid::new_v4(),
                origin_site: self.site_id().to_owned(),
                message_id: req.message_id.clone(),
                target_address: tgt.clone(),
                actor: actor.address.clone(),
                expected_revision: req.expected_revision,
                payload: if req.action == PeerControlActionKind::Edit {
                    req.payload.clone()
                } else {
                    None
                },
                attachments: manifests.clone(),
                issued_at: now,
            };
            let signed_ctrl = self
                .identity
                .sign_peer_control(control, inline_uploads.clone())
                .map_err(FedError::Internal)?;
            let payload_json = to_json(&signed_ctrl)?;
            let outbox_id = Uuid::new_v4();
            if primary_outbox_id.is_none() {
                primary_outbox_id = Some(outbox_id);
            }
            sqlx::query(
                "INSERT INTO fed_outbox
                    (id, site_id, kind, target_site, target_recipient, message_id, payload_json)
                 VALUES ($1, $2, 'control', $3, $4, $5, $6)",
            )
            .bind(outbox_id.to_string())
            .bind(self.site_id())
            .bind(&tgt.site)
            .bind(tgt.as_canonical())
            .bind(&req.message_id)
            .bind(&payload_json)
            .execute(&mut *tx)
            .await?;
        }

        tx.commit().await?;
        self.notify_outbox();
        Ok(json!({
            "status": "requested",
            "outbox_id": primary_outbox_id,
            "message_id": req.message_id,
            "target_recipient": req.target_recipient,
        }))
    }

    /// Handle incoming raw JSON `SignedPeerControl` (`POST /fed/v1/peer/control`, §4.1).
    pub async fn handle_peer_control_raw(
        &self,
        peer_site: Option<&str>,
        raw_body: &[u8],
    ) -> FedResult<Value> {
        let raw_str = std::str::from_utf8(raw_body)
            .map_err(|_| FedError::BadRequest("PeerControl payload must be valid UTF-8".into()))?;
        let signed: SignedPeerControl = serde_json::from_str(raw_str)
            .map_err(|e| FedError::BadRequest(format!("Invalid SignedPeerControl JSON: {e}")))?;
        let raw_control = extract_raw_json_member(raw_str, "control")
            .map_err(|e| FedError::BadRequest(format!("Invalid control JSON: {e}")))?
            .ok_or_else(|| FedError::BadRequest("Missing 'control' member".into()))?;
        self.handle_peer_control_impl(peer_site, signed, Some(raw_control))
            .await
    }

    /// Handle typed `SignedPeerControl` (`POST /fed/v1/peer/control`, §4.1).
    pub async fn handle_peer_control(
        &self,
        peer_site: Option<&str>,
        signed: SignedPeerControl,
    ) -> FedResult<Value> {
        self.handle_peer_control_impl(peer_site, signed, None).await
    }

    async fn handle_peer_control_impl(
        &self,
        peer_site: Option<&str>,
        signed: SignedPeerControl,
        verbatim_control_json: Option<String>,
    ) -> FedResult<Value> {
        let now = Utc::now();
        let ctrl = &signed.control;
        if let Some(peer) = peer_site
            && peer != ctrl.origin_site
        {
            return Err(FedError::Forbidden(format!(
                "Peer site {peer} cannot issue control for origin {}",
                ctrl.origin_site
            )));
        }
        if ctrl.origin_site != ctrl.actor.site {
            return Err(FedError::Forbidden(
                "PeerControl origin_site must match actor site".into(),
            ));
        }
        if ctrl.target_address.site != self.site_id() {
            return Err(FedError::BadRequest(format!(
                "Target {} does not belong to site {}",
                ctrl.target_address,
                self.site_id()
            )));
        }

        let peer = self.require_pinned_peer(&ctrl.origin_site).await?;
        if peer.blocked {
            return Err(FedError::Forbidden(format!(
                "Peer site {} is blocked",
                ctrl.origin_site
            )));
        }

        if let Some(raw_ctrl) = verbatim_control_json {
            verify_signed_peer_control_verbatim(&raw_ctrl, &signed.signature_b64, &peer.public_key_b64)
                .map_err(|e| FedError::Forbidden(format!("PeerControl verification failed: {e}")))?;
        } else {
            verify_signed_peer_control(&signed, &peer.public_key_b64)
                .map_err(|e| FedError::Forbidden(format!("PeerControl verification failed: {e}")))?;
        }

        // Pre-lock attachment staging for Edit controls.
        if ctrl.action == PeerControlActionKind::Edit {
            let _ = self
                .fetch_and_stage_peer_attachments(
                    &ctrl.origin_site,
                    &peer.endpoint,
                    &signed.inline_attachments,
                    &ctrl.attachments,
                )
                .await?;
        }

        let mut tx = self.db.begin_write().await?;

        // Match PendingRequest by (origin_site, message_id) where control.target_address matches target or conversation_address.
        let pr_rows = sqlx::query(
            "SELECT id, target_address, conversation_address
             FROM fed_pending_requests
             WHERE site_id = $1 AND origin_site = $2 AND message_id = $3",
        )
        .bind(self.site_id())
        .bind(&ctrl.origin_site)
        .bind(&ctrl.message_id)
        .fetch_all(&mut *tx)
        .await?;

        let matched_pr_id = pr_rows.into_iter().find_map(|r| {
            let tgt_ok = Address::from_str(r.get::<&str, _>(1))
                .is_ok_and(|a| same_account_id(&a, &ctrl.target_address));
            let conv_ok = r
                .get::<Option<String>, _>(2)
                .as_deref()
                .and_then(|s| Address::from_str(s).ok())
                .is_some_and(|a| same_account_id(&a, &ctrl.target_address));
            if tgt_ok || conv_ok {
                parse_uuid(r.get::<&str, _>(0)).ok()
            } else {
                None
            }
        });

        let result = match ctrl.action {
            PeerControlActionKind::Edit => {
                let payload = ctrl.payload.as_ref().ok_or_else(|| {
                    FedError::BadRequest("PeerControl edit missing payload".into())
                })?;
                if let Some(req_id) = matched_pr_id {
                    let resp = self
                        .edit_pending_request_tx(
                            &mut *tx,
                            AuthMetadataSource::PeerControlEdit,
                            &ctrl.actor,
                            false,
                            req_id,
                            ctrl.expected_revision,
                            Some(ctrl.action_id),
                            payload,
                            &ctrl.attachments,
                            now,
                        )
                        .await?;
                    serde_json::to_value(resp).map_err(anyhow::Error::from)?
                } else {
                    // Remote CC-only edit: update matching unconsumed CC deliveries if present (§4.2).
                    let cc_rows = sqlx::query(
                        "SELECT seq, from_address, included_in_turn_id, retracted,
                                COALESCE(bound_child_address, local_recipient) AS eff_addr
                         FROM fed_mailbox_deliveries
                         WHERE site_id = $1 AND origin_site = $2 AND message_id = $3
                           AND delivery_role = 'cc'",
                    )
                    .bind(self.site_id())
                    .bind(&ctrl.origin_site)
                    .bind(&ctrl.message_id)
                    .fetch_all(&mut *tx)
                    .await?;
                    let matching: Vec<_> = cc_rows
                        .into_iter()
                        .filter(|r| {
                            Address::from_str(r.get::<&str, _>(4))
                                .is_ok_and(|a| same_account_id(&a, &ctrl.target_address))
                        })
                        .collect();
                    if matching.is_empty() {
                        return Err(FedError::NotFound("Pending request not found".into()));
                    }
                    let mut authorized_sender = false;
                    let mut has_unconsumed = false;
                    let mut has_consumed = false;
                    for r in &matching {
                        if let Ok(from_addr) = Address::from_str(r.get::<&str, _>(1))
                            && same_account_id(&from_addr, &ctrl.actor)
                        {
                            authorized_sender = true;
                        }
                        if r.get::<Option<String>, _>(2).is_some() {
                            has_consumed = true;
                        } else if r.get::<i64, _>(3) == 0 {
                            has_unconsumed = true;
                        }
                    }
                    if !authorized_sender {
                        return Err(FedError::Forbidden(
                            "Only the original sender may edit a delivery".into(),
                        ));
                    }
                    if !has_unconsumed {
                        return Err(FedError::conflict(if has_consumed {
                            "CC delivery already admitted into a turn"
                        } else {
                            "CC delivery was already retracted"
                        }));
                    }
                    for att in &ctrl.attachments {
                        let stored = sqlx::query_scalar::<_, i64>(
                            "SELECT size_bytes FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
                        )
                        .bind(self.site_id())
                        .bind(&att.sha256)
                        .fetch_optional(&mut *tx)
                        .await?
                        .ok_or_else(|| {
                            FedError::BadRequest(format!(
                                "Attachment {} ({}) not found in CommittedBlobs",
                                att.name, att.sha256
                            ))
                        })?;
                        if (stored as u64) != att.size_bytes
                            || att.size_bytes > self.config.max_blob_bytes
                        {
                            return Err(FedError::BadRequest(format!(
                                "Attachment {} size invalid or exceeds site limit",
                                att.name
                            )));
                        }
                    }
                    let next_rev = ctrl.expected_revision.unwrap_or(1) + 1;
                    let new_wire_hash =
                        wire_content_hash_edited(&ctrl.attachments, payload, next_rev)
                            .map_err(FedError::Internal)?;
                    self.update_unconsumed_cc_deliveries_tx(
                        &mut *tx,
                        &ctrl.origin_site,
                        &ctrl.message_id,
                        payload,
                        &ctrl.attachments,
                    )
                    .await?;
                    serde_json::to_value(EditPendingResponse {
                        confirmed: true,
                        status: "confirmed".into(),
                        request_id: None,
                        revision: Some(next_rev),
                        content_hash: Some(new_wire_hash),
                        invalidated_holds: Some(0),
                    })
                    .map_err(anyhow::Error::from)?
                }
            }
            PeerControlActionKind::Withdraw => {
                let _ = self
                    .retract_unconsumed_cc_deliveries_tx(
                        &mut *tx,
                        &ctrl.origin_site,
                        &ctrl.message_id,
                        now,
                    )
                    .await?;
                if let Some(req_id) = matched_pr_id {
                    let resp = self
                        .withdraw_pending_request_tx(&mut *tx, &ctrl.actor, req_id, now)
                        .await?;
                    serde_json::to_value(resp).map_err(anyhow::Error::from)?
                } else {
                    // Pre-arrival withdrawal tombstone (§4.1).
                    sqlx::query(
                        "INSERT INTO fed_withdrawal_tombstones
                            (site_id, origin_site, message_id, target_address, action_id, created_at)
                         VALUES ($1, $2, $3, $4, $5, $6)
                         ON CONFLICT (site_id, origin_site, message_id, target_address) DO NOTHING",
                    )
                    .bind(self.site_id())
                    .bind(&ctrl.origin_site)
                    .bind(&ctrl.message_id)
                    .bind(ctrl.target_address.as_canonical())
                    .bind(ctrl.action_id.to_string())
                    .bind(dt_to_ms(now))
                    .execute(&mut *tx)
                    .await?;
                    json!({
                        "status": "withdrawn",
                        "tombstoned": true,
                        "message_id": ctrl.message_id,
                    })
                }
            }
        };

        tx.commit().await?;
        self.notify_outbox();
        self.notify_turn_queued_for_agent(&ctrl.target_address).await;
        self.refresh_deadline_timer();
        Ok(result)
    }

    async fn correlate_result_tx(&self, tx: &mut SqliteConnection, env: &Envelope) -> FedResult<()> {
        let Some(req_msg_id) = env
            .payload
            .request_message_id
            .as_deref()
            .or(env.in_reply_to.as_deref())
        else {
            return Ok(());
        };
        let outcome = env
            .payload
            .outcome
            .unwrap_or(TurnOutcome::Completed)
            .as_str()
            .to_owned();
        let payload_json = to_json(&env.payload)?;

        let corr_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO fed_pending_correlations
                (id, site_id, request_message_id, result_origin_site, result_message_id,
                 result_from, outcome, result_payload, reconciled)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 0)
             ON CONFLICT (site_id, result_origin_site, result_message_id) DO NOTHING",
        )
        .bind(&corr_id)
        .bind(self.site_id())
        .bind(req_msg_id)
        .bind(&env.origin_site)
        .bind(&env.message_id)
        .bind(env.from.as_canonical())
        .bind(&outcome)
        .bind(&payload_json)
        .execute(&mut *tx)
        .await?;

        Self::try_reconcile_correlations_for_request_tx(&mut *tx, self.site_id(), req_msg_id).await
    }

    /// Apply a receipt strictly when `receipt.receipt_seq > origin_delivery.last_receipt_seq` (§4.1),
    /// rekeying any `ResourceShare` on `replacement_address` and reconciling out-of-order results.
    pub(crate) async fn apply_receipt_to_origin_delivery_tx(
        &self,
        tx: &mut SqliteConnection,
        site_id: &str,
        message_id: &str,
        recipient_address: &str,
        receipt: &DeliveryReceipt,
    ) -> FedResult<()> {
        let existing_seq: Option<i64> = sqlx::query_scalar(
            "SELECT last_receipt_seq FROM fed_origin_deliveries
             WHERE site_id = $1 AND message_id = $2 AND recipient_address = $3 AND role = $4",
        )
        .bind(site_id)
        .bind(message_id)
        .bind(recipient_address)
        .bind(&receipt.delivery_role)
        .fetch_optional(&mut *tx)
        .await?;

        if let Some(prev_seq) = existing_seq
            && (receipt.receipt_seq as i64) <= prev_seq
        {
            return Ok(());
        }

        let mapped_status = match receipt.status.as_str() {
            "held" => "held_for_decision",
            "waiting" => "delivered_waiting",
            "admitted" => "admitted_waiting_for_worker",
            "withdrawn" => "withdrawn",
            "expired" => "expired",
            "rejected" => "rejected",
            _ => "delivered",
        };
        let child_str = receipt
            .bound_child_address
            .as_ref()
            .map(Address::as_canonical);
        let replacement_str = receipt
            .replacement_address
            .as_ref()
            .map(Address::as_canonical);
        let receipt_id_str = receipt.receipt_id.to_string();
        let pending_req_str = receipt.pending_request_id.map(|u| u.to_string());
        let admitted_turn_str = receipt.admitted_turn_id.map(|u| u.to_string());

        sqlx::query(
            "UPDATE fed_origin_deliveries
             SET status = CASE WHEN result_verified != 0 THEN status ELSE $5 END,
                 last_receipt_seq = $6,
                 remote_receipt_id = $7,
                 bound_child_address = COALESCE($8, bound_child_address),
                 replacement_address = COALESCE($9, replacement_address),
                 pending_request_id = COALESCE($10, pending_request_id),
                 admitted_turn_id = COALESCE($11, admitted_turn_id),
                 last_error = NULL,
                 updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
             WHERE site_id = $1 AND message_id = $2 AND recipient_address = $3 AND role = $4",
        )
        .bind(site_id)
        .bind(message_id)
        .bind(recipient_address)
        .bind(&receipt.delivery_role)
        .bind(mapped_status)
        .bind(receipt.receipt_seq as i64)
        .bind(&receipt_id_str)
        .bind(&child_str)
        .bind(&replacement_str)
        .bind(&pending_req_str)
        .bind(&admitted_turn_str)
        .execute(&mut *tx)
        .await?;

        // Rekey any origin ResourceShare matching local_recipient when replacement_address is present (§4.1).
        if let Some(ref rep_addr) = receipt.replacement_address {
            let share_rows = sqlx::query(
                "SELECT id, resource_address FROM fed_resource_shares WHERE site_id = $1",
            )
            .bind(site_id)
            .fetch_all(&mut *tx)
            .await?;
            for sr in share_rows {
                if let Ok(res_addr) = Address::from_str(sr.get::<&str, _>(1))
                    && same_account_id(&res_addr, &receipt.local_recipient)
                {
                    let share_id: String = sr.get(0);
                    let _ = sqlx::query(
                        "UPDATE fed_resource_shares SET resource_address = $2 WHERE id = $1",
                    )
                    .bind(&share_id)
                    .bind(rep_addr.as_canonical())
                    .execute(&mut *tx)
                    .await;
                }
            }
        }

        Self::try_reconcile_correlations_for_request_tx(&mut *tx, site_id, message_id).await
    }

    pub(crate) async fn try_reconcile_correlations_for_request_tx(
        tx: &mut SqliteConnection,
        site_id: &str,
        request_message_id: &str,
    ) -> FedResult<()> {
        let delivery = sqlx::query(
            "SELECT id, recipient_address, bound_child_address, replacement_address, remote_receipt_id
             FROM fed_origin_deliveries
             WHERE site_id = $1 AND message_id = $2 AND role = 'to'",
        )
        .bind(site_id)
        .bind(request_message_id)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(delivery) = delivery else {
            return Ok(());
        };
        let delivery_id: String = delivery.get(0);
        let target_address: String = delivery.get(1);
        let bound_child: Option<String> = delivery.get(2);
        let replacement_addr: Option<String> = delivery.get(3);
        let remote_receipt_id: Option<String> = delivery.get(4);

        let pending_corrs = sqlx::query(
            "SELECT id, result_message_id, result_from
             FROM fed_pending_correlations
             WHERE site_id = $1 AND request_message_id = $2 AND reconciled = 0
             ORDER BY created_at ASC",
        )
        .bind(site_id)
        .bind(request_message_id)
        .fetch_all(&mut *tx)
        .await?;

        let target_parsed = Address::from_str(&target_address).ok();
        let child_parsed = bound_child.as_deref().and_then(|s| Address::from_str(s).ok());
        let rep_parsed = replacement_addr
            .as_deref()
            .and_then(|s| Address::from_str(s).ok());

        for corr in pending_corrs {
            let corr_id: String = corr.get(0);
            let result_msg_id: String = corr.get(1);
            let result_from: String = corr.get(2);
            let from_parsed = Address::from_str(&result_from).ok();

            let matches_expected = match (&rep_parsed, &child_parsed, &target_parsed, &from_parsed) {
                (Some(rep), _, _, Some(f)) => same_account_id(f, rep),
                (_, Some(child), _, Some(f)) => same_account_id(f, child),
                (None, None, Some(tgt), Some(f)) => {
                    same_account_id(f, tgt) && remote_receipt_id.is_some()
                }
                _ => false,
            };
            if matches_expected {
                sqlx::query("UPDATE fed_pending_correlations SET reconciled = 1 WHERE id = $1")
                    .bind(&corr_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query(
                    "UPDATE fed_origin_deliveries
                     SET status = 'finished',
                         result_message_id = $2,
                         result_verified = 1,
                         updated_at = CAST(unixepoch('now', 'subsec') * 1000 AS INTEGER)
                     WHERE id = $1",
                )
                .bind(&delivery_id)
                .bind(&result_msg_id)
                .execute(&mut *tx)
                .await?;
                break;
            }
        }
        Ok(())
    }

    async fn load_message_status_tx(
        &self,
        conn: &mut SqliteConnection,
        message_id: &str,
        now: DateTime<Utc>,
    ) -> FedResult<SubmitMessageResponse> {
        let now_ms = dt_to_ms(now);
        let env_row = sqlx::query(
            "SELECT origin_site, from_address, content_hash
             FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $1 AND message_id = $2",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Message {message_id} not found")))?;
        let origin_site: String = env_row.get(0);
        let from_str: String = env_row.get(1);
        let content_hash: String = env_row.get(2);

        let rows = sqlx::query(
            "SELECT d.id, d.recipient_address, d.role, d.status, d.remote_receipt_id,
                    d.bound_child_address, d.replacement_address, d.pending_request_id,
                    d.admitted_turn_id, d.result_message_id, d.result_verified
             FROM fed_origin_deliveries d
             WHERE d.site_id = $1 AND d.message_id = $2
             ORDER BY d.created_at ASC",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_all(&mut *conn)
        .await?;

        let mut deliveries = Vec::with_capacity(rows.len());
        for row in rows {
            let delivery_id_str: String = row.get(0);
            let delivery_id = parse_uuid(&delivery_id_str)?;
            let recip_str: String = row.get(1);
            let role: String = row.get(2);
            let mut raw_status: String = row.get(3);
            let remote_receipt_id: Option<String> = row.get(4);
            let bound_child_str: Option<String> = row.get(5);
            let replacement_str: Option<String> = row.get(6);
            let pending_req_str: Option<String> = row.get(7);
            let pending_request_id = pending_req_str.as_deref().map(parse_uuid).transpose()?;
            let mut admitted_turn_id = row
                .get::<Option<String>, _>(8)
                .as_deref()
                .map(parse_uuid)
                .transpose()?;
            let result_message_id: Option<String> = row.get(9);
            let result_verified = row.get::<i64, _>(10) != 0;

            if let Some(req_id_s) = pending_req_str.as_deref()
                && let Some(pr) = sqlx::query(
                    "SELECT status, admitted_turn_id, expires_at FROM fed_pending_requests
                     WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(req_id_s)
                .fetch_optional(&mut *conn)
                .await?
            {
                let mut pr_status: String = pr.get(0);
                let exp: Option<i64> = pr.get(2);
                if matches!(pr_status.as_str(), "held" | "waiting")
                    && exp.is_some_and(|e| e <= now_ms)
                {
                    pr_status = "expired".into();
                }
                admitted_turn_id = pr
                    .get::<Option<String>, _>(1)
                    .as_deref()
                    .map(parse_uuid)
                    .transpose()?;
                raw_status = match pr_status.as_str() {
                    "held" => "held_for_decision".into(),
                    "waiting" => "delivered_waiting".into(),
                    "withdrawn" => "withdrawn".into(),
                    "expired" => "expired".into(),
                    "rejected" => "rejected".into(),
                    "admitted" => "admitted_waiting_for_worker".into(),
                    other => other.to_owned(),
                };
            }
            if let Some(turn_id) = admitted_turn_id
                && let Some(turn_status) = sqlx::query_scalar::<_, String>(
                    "SELECT status FROM fed_turns WHERE site_id = $1 AND id = $2",
                )
                .bind(self.site_id())
                .bind(turn_id.to_string())
                .fetch_optional(&mut *conn)
                .await?
            {
                raw_status = match turn_status.as_str() {
                    "queued" | "claimed" => "admitted_waiting_for_worker".into(),
                    "running" | "reconciling" => "running".into(),
                    "completed" | "failed" | "cancelled" | "session_lost" | "uncertain" => {
                        "finished".into()
                    }
                    other => other.to_owned(),
                };
            }

            let hold_id = sqlx::query_scalar::<_, String>(
                "SELECT id FROM fed_holds
                 WHERE site_id = $1 AND status = 'pending'
                   AND (origin_delivery_id = $2 OR pending_request_id = $3)
                 ORDER BY created_at DESC LIMIT 1",
            )
            .bind(self.site_id())
            .bind(&delivery_id_str)
            .bind(&pending_req_str)
            .fetch_optional(&mut *conn)
            .await?
            .as_deref()
            .map(parse_uuid)
            .transpose()?;

            let state = match raw_status.as_str() {
                "held_for_decision" | "held" => SenderState::HeldForDecision,
                "pending_delivery" | "delivering_local" => SenderState::PendingDelivery,
                "delivered_waiting" | "waiting" | "delivered" => SenderState::DeliveredWaiting,
                "admitted_waiting_for_worker" | "admitted" => SenderState::AdmittedWaitingForWorker,
                "running" => SenderState::Running,
                "finished" => SenderState::Finished,
                "withdrawn" => SenderState::Withdrawn,
                "expired" => SenderState::Expired,
                _ => SenderState::Rejected,
            };

            deliveries.push(OriginDeliveryStatus {
                delivery_id,
                recipient: Address::from_str(&recip_str)?,
                role,
                state,
                raw_status,
                remote_receipt_id,
                bound_child_address: bound_child_str
                    .as_deref()
                    .map(Address::from_str)
                    .transpose()?,
                replacement_address: replacement_str
                    .as_deref()
                    .map(Address::from_str)
                    .transpose()?,
                pending_request_id,
                admitted_turn_id,
                result_message_id,
                result_verified,
                hold_id,
            });
        }

        Ok(SubmitMessageResponse {
            message_id: message_id.to_owned(),
            origin_site,
            from: Address::from_str(&from_str)?,
            content_hash,
            deliveries,
        })
    }

    /// Query sender-facing status of a message (`GET /fed/v1/messages/{id}`, §7.1 RBAC enforced).
    pub async fn get_message_status(
        &self,
        actor: &Actor,
        message_id: &str,
    ) -> FedResult<SubmitMessageResponse> {
        let mut conn = self.db.pool().acquire().await?;
        let env_row = sqlx::query(
            "SELECT envelope_json FROM fed_envelopes
             WHERE site_id = $1 AND origin_site = $1 AND message_id = $2",
        )
        .bind(self.site_id())
        .bind(message_id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Message {message_id} not found")))?;

        let env: Envelope = serde_json::from_str(env_row.get::<&str, _>(0))
            .map_err(|e| FedError::Internal(e.into()))?;
        let is_party = same_account_id(&actor.address, &env.from)
            || env
                .to
                .iter()
                .chain(env.cc.iter())
                .any(|a| same_account_id(&actor.address, a));
        let is_admin = self.is_site_admin_tx(&mut *conn, actor).await?;
        let mut authorized = is_party || is_admin;

        if !authorized {
            for recip in env.to.iter().chain(env.cc.iter()) {
                if recip.site == self.site_id()
                    && let Some(conv) = self.load_agent_config_tx(&mut *conn, recip).await?
                    && (same_account_id(&actor.address, &conv.creator_address)
                        || self
                            .is_worker_owner_or_admin_tx(
                                &mut *conn,
                                &actor.address,
                                &conv.worker_address,
                            )
                            .await?)
                {
                    authorized = true;
                    break;
                }
            }
        }
        if !authorized {
            let ctx_rows: Vec<Option<String>> = sqlx::query_scalar(
                "SELECT local_studio_ctx FROM fed_pending_requests
                 WHERE site_id = $1 AND origin_site = $1 AND message_id = $2
                   AND local_studio_ctx IS NOT NULL",
            )
            .bind(self.site_id())
            .bind(message_id)
            .fetch_all(&mut *conn)
            .await?;
            let actor_canon = actor.address.as_canonical();
            for ctx_raw in ctx_rows.into_iter().flatten() {
                if let Ok(ctx_val) = serde_json::from_str::<Value>(&ctx_raw)
                    && let Some(thread_id) = ctx_val.get("thread_id").and_then(Value::as_str)
                {
                    let has_thread_access: Option<i64> = sqlx::query_scalar(
                        "SELECT 1
                         FROM studio_threads t
                         LEFT JOIN studio_projects sp
                           ON sp.site_id = t.site_id AND sp.id = t.project_id
                         LEFT JOIN studio_project_members pm
                           ON pm.project_id = t.project_id AND pm.address = $3
                         LEFT JOIN studio_thread_participants tp
                           ON tp.thread_id = t.id AND tp.address = $3
                         WHERE t.id = $1 AND t.site_id = $2
                           AND (
                               t.starter = $3
                               OR (t.project_id IS NOT NULL AND (
                                   sp.creator = $3
                                   OR pm.permission IN ('read', 'talk', 'admin')
                               ))
                               OR (t.project_id IS NULL AND tp.address IS NOT NULL)
                           )
                         LIMIT 1",
                    )
                    .bind(thread_id)
                    .bind(self.site_id())
                    .bind(&actor_canon)
                    .fetch_optional(&mut *conn)
                    .await?;
                    if has_thread_access.is_some() {
                        authorized = true;
                        break;
                    }
                }
            }
        }
        if !authorized {
            return Err(FedError::Forbidden(
                "Not authorized to view status of this message".into(),
            ));
        }

        self.load_message_status_tx(&mut *conn, message_id, Utc::now())
            .await
    }

    /// Fetch mailbox correspondence for a local account (`GET /fed/v1/conversations/{addr}/mailbox`, §7.1 RBAC).
    /// Excludes retracted/unreleased-held items and never marks mail read.
    pub async fn fetch_mailbox(
        &self,
        actor: &Actor,
        local_recipient: &Address,
        after_cursor: i64,
        limit: i64,
    ) -> FedResult<Vec<MailboxEntry>> {
        let mut conn = self.db.pool().acquire().await?;
        let is_self = same_account_id(&actor.address, local_recipient);
        let is_admin = self.is_site_admin_tx(&mut *conn, actor).await?;
        let mut authorized = is_self || is_admin;
        if !authorized
            && local_recipient.site == self.site_id()
            && let Some(conv) = self.load_agent_config_tx(&mut *conn, local_recipient).await?
        {
            authorized = same_account_id(&actor.address, &conv.creator_address)
                || self
                    .is_worker_owner_or_admin_tx(&mut *conn, &actor.address, &conv.worker_address)
                    .await?;
        }
        if !authorized {
            return Err(FedError::Forbidden(format!(
                "Not authorized to read mailbox of {}",
                local_recipient
            )));
        }

        let limit = limit.clamp(1, 500);
        let conv_str = local_recipient.as_canonical();
        let suffix_like = local_recipient
            .id
            .as_deref()
            .map(|id| format!("%@{}~{}", local_recipient.site, id));
        let rows = sqlx::query(
            "SELECT md.seq, md.receipt_id, md.origin_site, md.message_id, md.from_address,
                    md.delivery_role, md.kind, md.in_reply_to, md.bound_child_address,
                    e.envelope_json, md.received_at, md.hold_id, md.retracted, md.expires_at,
                    COALESCE(pr.effective_payload, md.effective_payload) AS eff_payload,
                    COALESCE(pr.effective_attachments, md.effective_attachments) AS eff_attachments,
                    COALESCE(md.bound_child_address, md.local_recipient) AS eff_addr
             FROM fed_mailbox_deliveries md
             JOIN fed_envelopes e
               ON e.site_id = md.site_id
              AND e.origin_site = md.origin_site
              AND e.message_id = md.message_id
             LEFT JOIN fed_pending_requests pr
               ON pr.id = md.pending_request_id
              AND pr.site_id = md.site_id
             WHERE md.site_id = $1
               AND (COALESCE(md.bound_child_address, md.local_recipient) = $2
                    OR ($3 IS NOT NULL AND LOWER(COALESCE(md.bound_child_address, md.local_recipient)) LIKE LOWER($3)))
               AND md.seq > $4
               AND md.retracted = 0
             ORDER BY md.seq ASC
             LIMIT $5",
        )
        .bind(self.site_id())
        .bind(&conv_str)
        .bind(suffix_like.as_deref())
        .bind(after_cursor)
        .bind(limit)
        .fetch_all(&mut *conn)
        .await?;

        let now_ms = dt_to_ms(Utc::now());
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            let eff_addr_str: String = row.get(16);
            if Address::from_str(&eff_addr_str)
                .ok()
                .is_none_or(|a| !a.same_account_id(local_recipient))
            {
                continue;
            }
            let expires_at: Option<i64> = row.get(13);
            if expires_at.is_some_and(|e| e <= now_ms) {
                continue;
            }
            if let Some(hid) = row.get::<Option<String>, _>(11) {
                let h_status: Option<String> =
                    sqlx::query_scalar("SELECT status FROM fed_holds WHERE id = $1")
                        .bind(&hid)
                        .fetch_optional(&mut *conn)
                        .await?;
                if h_status.as_deref() != Some("released") {
                    continue;
                }
            }
            let env_val = parse_json(row.get::<&str, _>(9))?;
            let env: Envelope = serde_json::from_value(env_val).map_err(anyhow::Error::from)?;
            let eff_payload: Option<String> = row.get(14);
            let payload: Payload = match eff_payload {
                Some(raw) => serde_json::from_str(&raw).map_err(anyhow::Error::from)?,
                None => env.payload,
            };
            let eff_atts: Option<String> = row.get(15);
            let attachments: Vec<AttachmentManifest> = match eff_atts {
                Some(raw) => serde_json::from_str(&raw).map_err(anyhow::Error::from)?,
                None => env.attachments,
            };
            let bound_child: Option<String> = row.get(8);
            out.push(MailboxEntry {
                seq: row.get(0),
                receipt_id: parse_uuid(row.get::<&str, _>(1))?,
                origin_site: row.get(2),
                message_id: row.get(3),
                from: Address::from_str(row.get::<&str, _>(4))?,
                delivery_role: row.get(5),
                kind: MessageKind::from_str(row.get::<&str, _>(6))?,
                in_reply_to: row.get(7),
                bound_child_address: bound_child
                    .as_deref()
                    .map(Address::from_str)
                    .transpose()?,
                payload,
                attachments,
                issued_at: env.issued_at,
                received_at: ms_to_dt(row.get(10)),
            });
        }
        Ok(out)
    }
}
