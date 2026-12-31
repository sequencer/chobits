use crate::types::ThreadRef;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use uuid::Uuid;

/// Request body for `POST /api/v1/studio/grants` and `POST /agent/v1/grants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GrantRequest {
    pub service: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default, alias = "thread_id")]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub intent: Option<Value>,
}

/// Response body returned by `POST /api/v1/studio/grants` and `POST /agent/v1/grants`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantResponse {
    pub grant: String,
    pub expires_at: String,
    pub origin: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aigis_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub babylon_origin: Option<String>,
}

/// Internal callback request sent by Workspace or Share Server to Core (`POST /internal/v1/callbacks/verify-grant`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifyGrantRequest {
    pub token: String,
    pub service: String,
    pub method: String,
    pub path: String,
    #[serde(default)]
    pub query: BTreeMap<String, String>,
    #[serde(default)]
    pub if_none_match: Option<String>,
    #[serde(default)]
    pub content_type: Option<String>,
    #[serde(default)]
    pub consume: bool,
}

/// Verified grant context returned by Core to Workspace or Share Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerifiedGrant {
    pub grant_id: String,
    pub service: String,
    pub actor_address: String,
    pub is_human: bool,
    pub user_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    pub thread: Option<ThreadRef>,
    pub local_thread_id: Option<String>,
    pub workspace_id: Option<String>,
    pub max_bytes: u64,
    pub query: BTreeMap<String, String>,
    pub intent: Option<Value>,
    pub single_use: bool,
    pub expires_at: String,
}

/// Internal callback request sent by Share Server (or Workspace after direct import) to Core
/// (`POST /internal/v1/callbacks/commit-blob-stage`) after verified bytes are persisted.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitBlobStageRequest {
    /// Non-secret ID of the consumed single-use upload grant.
    pub grant_id: String,
    pub actor_address: String,
    pub is_human: bool,
    pub user_id: Option<Uuid>,
    pub attempt_id: Option<Uuid>,
    pub thread: Option<ThreadRef>,
    pub sha256: String,
    pub name: String,
    pub media_type: String,
    pub size_bytes: u64,
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub file_count: Option<i64>,
    #[serde(default)]
    pub base_commit: Option<String>,
}
