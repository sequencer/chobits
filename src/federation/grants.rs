//! Scoped short-lived bearer grants for direct Studio and worker-bridge access to
//! the Workspace Service and Share Server (`docs/server-spec.md` §7.3).
//!
//! - Read grants (workspace browsing, blob GET): short TTL (60s), reusable within TTL.
//! - Streaming form-POST download grants: single-use, 30s TTL.
//! - Write / mutate grants (workspace PUT/folders/rename/DELETE, share POST):
//!   single-use, consumed atomically at admission in Core (`verify-grant`), binding exact
//!   `method`, `path`, `query`, `threadId`, `workspaceId`, and `intent`.
//! - Agent grants (`POST /agent/v1/grants`): restricted strictly to `service: "babylon"`,
//!   bound to the live attempt (immediately rejected on expiry, cancellation, or fencing).

use crate::federation::FederationEngine;
use crate::federation::blobs::{guess_media_type, sanitize_attachment_name, validate_digest};
use crate::federation::crypto::sha256_hex;
use crate::federation::db::dt_to_ms;
use crate::federation::gc::is_site_gc_active;
use crate::federation::resource_usage::{self, Observation};
use crate::federation::service_boundaries::ServiceReadyState;
use crate::federation::types::{Actor, Address, FedError, FedResult, ThreadRef, new_uuid_v4};
use crate::federation::worker_api::AttemptTokenContext;
use chrono::{DateTime, Duration as ChronoDuration, SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::{BTreeMap, HashMap};
use std::str::FromStr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use uuid::Uuid;

pub const DEFAULT_GRANT_TTL_SECS: i64 = 60;
pub const DOWNLOAD_FORM_GRANT_TTL_SECS: i64 = 30;

pub use chobits_protocol::grants::*;

#[derive(Debug, Clone)]
enum PathMatchMode {
    Exact(String),
    /// Matches `/api/v1/threads/{id}/files`, `/api/v1/threads/{id}/files/{*path}`,
    /// and `/api/v1/threads/{id}/git/status` for read-only Monaco browsing.
    WorkspaceThreadReadPrefix {
        thread_route_id: String,
    },
}

#[derive(Debug, Clone)]
struct StoredGrant {
    grant_id: String,
    service: String,
    method: String,
    path_mode: PathMatchMode,
    query: BTreeMap<String, String>,
    actor_address: String,
    is_human: bool,
    user_id: Option<Uuid>,
    attempt_id: Option<Uuid>,
    thread: Option<ThreadRef>,
    local_thread_id: Option<String>,
    workspace_id: Option<String>,
    require_write: bool,
    is_share_write: bool,
    max_bytes: u64,
    intent: Option<Value>,
    single_use: bool,
    expires_at_instant: Instant,
    expires_at_utc: DateTime<Utc>,
}

/// In-memory core grant store keyed by SHA-256 hash of the opaque bearer token.
#[derive(Default)]
pub struct GrantStore {
    grants: Mutex<HashMap<String, StoredGrant>>,
}

impl GrantStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn insert(&self, token_hash: String, grant: StoredGrant) {
        let now = Instant::now();
        let mut map = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        if map.len() > 2048 {
            map.retain(|_, g| g.expires_at_instant > now);
        }
        map.insert(token_hash, grant);
    }

    fn lookup_and_maybe_consume(
        &self,
        token_hash: &str,
        req: &VerifyGrantRequest,
    ) -> FedResult<StoredGrant> {
        let now = Instant::now();
        let mut map = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        let Some(existing) = map.get(token_hash) else {
            return Err(FedError::Unauthorized(
                "Invalid or already-consumed grant".into(),
            ));
        };
        if existing.expires_at_instant <= now {
            map.remove(token_hash);
            return Err(FedError::Unauthorized("Grant has expired".into()));
        }
        if existing.service != req.service {
            return Err(FedError::Forbidden(format!(
                "Grant is scoped to service '{}', not '{}'",
                existing.service, req.service
            )));
        }
        let req_method = req.method.trim().to_ascii_uppercase();
        if existing.method != req_method {
            return Err(FedError::Forbidden(format!(
                "Grant method '{}' does not match request method '{}'",
                existing.method, req_method
            )));
        }
        let path_matches = match &existing.path_mode {
            PathMatchMode::Exact(p) => p == &req.path,
            PathMatchMode::WorkspaceThreadReadPrefix { thread_route_id } => {
                let files_base = format!("/api/v1/threads/{thread_route_id}/files");
                let files_prefix = format!("/api/v1/threads/{thread_route_id}/files/");
                let git_path = format!("/api/v1/threads/{thread_route_id}/git/status");
                req.path == files_base
                    || req.path.starts_with(&files_prefix)
                    || req.path == git_path
            }
        };
        if !path_matches {
            return Err(FedError::Forbidden(
                "Grant path does not authorize this request path".into(),
            ));
        }
        if !existing.query.is_empty() || !req.query.is_empty() {
            // For exact grants, query parameters must match exactly.
            // For wildcard workspace read grants, empty query is expected.
            if existing.query != req.query {
                return Err(FedError::Forbidden(
                    "Grant query parameters do not match request".into(),
                ));
            }
        }
        if let Some(ref intent) = existing.intent {
            if existing.service == "aigis"
                && existing.method == "PUT"
                && let Some(expected_inm) = intent.get("ifNoneMatch").and_then(Value::as_str)
                && req.if_none_match.as_deref().map(str::trim) != Some(expected_inm)
            {
                return Err(FedError::BadRequest(
                    "Request If-None-Match does not match grant intent".into(),
                ));
            }
            if existing.service == "babylon"
                && existing.method == "POST"
                && let Some(expected_mt) = intent.get("media_type").and_then(Value::as_str)
                && let Some(actual_ct) = req.content_type.as_deref()
            {
                let actual_base = actual_ct.split(';').next().unwrap_or("").trim();
                let expected_base = expected_mt.split(';').next().unwrap_or("").trim();
                if !actual_base.is_empty() && !actual_base.eq_ignore_ascii_case(expected_base) {
                    return Err(FedError::BadRequest(format!(
                        "Request Content-Type '{actual_base}' does not match grant intent.media_type '{expected_base}'"
                    )));
                }
            }
        }

        let grant = if existing.single_use || req.consume {
            map.remove(token_hash)
                .ok_or_else(|| FedError::Unauthorized("Grant already consumed".into()))?
        } else {
            existing.clone()
        };
        Ok(grant)
    }
}

fn generate_grant_token() -> String {
    format!("chg_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn validate_clean_api_path(path: &str) -> FedResult<&str> {
    let trimmed = path.trim();
    if !trimmed.starts_with("/api/v1/")
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('\0')
        || trimmed.contains("//")
        || trimmed.split('/').any(|s| s == "..")
    {
        return Err(FedError::BadRequest(format!(
            "Invalid grant path '{trimmed}'"
        )));
    }
    Ok(trimmed)
}

fn parse_thread_route_from_workspace_path(path: &str) -> FedResult<(String, String)> {
    let rest = path.strip_prefix("/api/v1/threads/").ok_or_else(|| {
        FedError::BadRequest(format!("Path '{path}' is outside workspace allowlist"))
    })?;
    let (tid, tail) = rest.split_once('/').ok_or_else(|| {
        FedError::BadRequest(format!("Path '{path}' is outside workspace allowlist"))
    })?;
    if tid.is_empty() || tid.contains('/') {
        return Err(FedError::BadRequest(
            "Invalid thread ID in workspace path".into(),
        ));
    }
    Ok((tid.to_owned(), tail.to_owned()))
}

fn check_allowed_object_keys(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
) -> FedResult<()> {
    for k in obj.keys() {
        if !allowed.contains(&k.as_str()) {
            return Err(FedError::BadRequest(format!(
                "Unexpected field '{k}' in grant intent"
            )));
        }
    }
    Ok(())
}

fn validate_sha256_hex(raw: &str) -> FedResult<String> {
    let norm = raw.trim().to_ascii_lowercase();
    let _ = validate_digest(&norm)?;
    Ok(norm)
}

/// Issue a scoped grant for an authenticated Studio human (`POST /api/v1/studio/grants`).
pub async fn issue_studio_grant(
    engine: &FederationEngine,
    actor: &Actor,
    req: GrantRequest,
) -> FedResult<GrantResponse> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Studio grant route requires an authenticated human actor".into(),
        ));
    }
    let service = req.service.trim();
    match service {
        "aigis" => issue_workspace_grant(engine, actor, req).await,
        "babylon" => issue_share_grant(engine, actor, None, req).await,
        other => Err(FedError::BadRequest(format!(
            "Unsupported grant service '{other}' (expected 'aigis' or 'babylon')"
        ))),
    }
}

/// Issue a scoped grant for an active worker agent attempt (`POST /agent/v1/grants`).
/// Restricted strictly to `service == "babylon"` and bound to the live attempt.
pub async fn issue_agent_grant(
    engine: &FederationEngine,
    ctx: &AttemptTokenContext,
    mut req: GrantRequest,
) -> FedResult<GrantResponse> {
    let service = req.service.trim();
    if service != "babylon" {
        return Err(FedError::Forbidden(
            "Agent grants are restricted strictly to service 'babylon'".into(),
        ));
    }
    // Derive thread from the live attempt; reject any conflicting caller-supplied threadId.
    let (attempt_local_id, _) = engine.resolve_thread_ref(&ctx.thread.uri(None)).await?;
    if let Some(ref supplied_tid) = req.thread_id {
        let trimmed = supplied_tid.trim();
        if !trimmed.is_empty() {
            let (_, supplied_tref) = engine.resolve_thread_ref(trimmed).await?;
            if supplied_tref != ctx.thread {
                return Err(FedError::Forbidden(
                    "Supplied threadId conflicts with the authenticated agent attempt thread"
                        .into(),
                ));
            }
        }
    }
    req.thread_id = Some(attempt_local_id);

    let method = req.method.trim().to_ascii_uppercase();
    if method == "POST" && req.path.trim() == "/api/v1/blobs" && ctx.read_only {
        return Err(FedError::Forbidden(
            "Artifact upload disabled on read-only or side-query attempts".into(),
        ));
    }

    let actor = Actor {
        address: ctx.conversation_address.clone(),
        is_human: false,
        user_id: None,
    };
    issue_share_grant(engine, &actor, Some(ctx.attempt_id), req).await
}

async fn issue_workspace_grant(
    engine: &FederationEngine,
    actor: &Actor,
    req: GrantRequest,
) -> FedResult<GrantResponse> {
    if engine.workspace.is_disabled() {
        return Err(FedError::aigis_unavailable(
            "Workspace service is disabled on this site",
        ));
    }
    if engine.cached_workspace_state() == ServiceReadyState::Unavailable {
        return Err(FedError::aigis_unavailable(
            "Workspace service is currently unavailable",
        ));
    }

    let path = validate_clean_api_path(&req.path)?.to_owned();
    let method = req.method.trim().to_ascii_uppercase();
    let (path_tid, tail) = parse_thread_route_from_workspace_path(&path)?;

    let body_tid = req
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("threadId is required for workspace grants".into()))?;
    let (local_tid, tref) = engine.resolve_thread_ref(body_tid).await?;
    let (_, path_tref) = engine.resolve_thread_ref(&path_tid).await?;
    if path_tref != tref {
        return Err(FedError::Forbidden(
            "Grant threadId conflicts with thread ID in path".into(),
        ));
    }

    if !req.query.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace grants do not accept query parameters".into(),
        ));
    }

    let (path_mode, require_write, single_use, ttl_secs, max_bytes, normalized_intent) = match (
        method.as_str(),
        tail.as_str(),
    ) {
        ("GET", "files*") => {
            if req.intent.is_some() {
                return Err(FedError::BadRequest(
                    "Workspace read grants must omit intent".into(),
                ));
            }
            (
                PathMatchMode::WorkspaceThreadReadPrefix {
                    thread_route_id: path_tid.clone(),
                },
                false,
                false,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                None,
            )
        }
        ("GET", "files") | ("GET", "git/status") => {
            if req.intent.is_some() {
                return Err(FedError::BadRequest(
                    "Workspace read grants must omit intent".into(),
                ));
            }
            (
                PathMatchMode::Exact(path.clone()),
                false,
                false,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                None,
            )
        }
        ("GET", t) if t.starts_with("files/") && t.len() > "files/".len() => {
            if req.intent.is_some() {
                return Err(FedError::BadRequest(
                    "Workspace read grants must omit intent".into(),
                ));
            }
            (
                PathMatchMode::Exact(path.clone()),
                false,
                false,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                None,
            )
        }
        ("POST", t)
            if t.starts_with("files/")
                && t.ends_with("/download")
                && t.len() > "files//download".len() =>
        {
            if req.intent.is_some() {
                return Err(FedError::BadRequest(
                    "Workspace download grants must omit intent".into(),
                ));
            }
            (
                PathMatchMode::Exact(path.clone()),
                false,
                true,
                DOWNLOAD_FORM_GRANT_TTL_SECS,
                0u64,
                None,
            )
        }
        ("PUT", t) if t.starts_with("files/") && t.len() > "files/".len() => {
            let obj = req
                    .intent
                    .as_ref()
                    .and_then(Value::as_object)
                    .ok_or_else(|| {
                        FedError::BadRequest(
                            "Workspace PUT grant requires intent { size_bytes, sha256, ifNoneMatch: \"*\" }".into(),
                        )
                    })?;
            check_allowed_object_keys(obj, &["size_bytes", "sha256", "ifNoneMatch"])?;
            let size_bytes = obj
                .get("size_bytes")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    FedError::BadRequest("Workspace PUT intent missing u64 size_bytes".into())
                })?;
            if size_bytes > engine.config.max_workspace_upload_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Workspace upload size {size_bytes} exceeds max_workspace_upload_bytes ({})",
                    engine.config.max_workspace_upload_bytes
                )));
            }
            let sha = obj.get("sha256").and_then(Value::as_str).ok_or_else(|| {
                FedError::BadRequest("Workspace PUT intent missing sha256".into())
            })?;
            let norm_sha = validate_sha256_hex(sha)?;
            let inm = obj
                .get("ifNoneMatch")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    FedError::BadRequest("Workspace PUT intent missing ifNoneMatch".into())
                })?;
            if inm.trim() != "*" {
                return Err(FedError::BadRequest(
                    "Workspace PUT is create-only and requires intent.ifNoneMatch = \"*\"".into(),
                ));
            }
            let limit = size_bytes.min(engine.config.max_workspace_upload_bytes);
            (
                PathMatchMode::Exact(path.clone()),
                true,
                true,
                DEFAULT_GRANT_TTL_SECS,
                limit,
                Some(json!({
                    "size_bytes": size_bytes,
                    "sha256": norm_sha,
                    "ifNoneMatch": "*",
                })),
            )
        }
        ("POST", "folders") => {
            let obj = req
                .intent
                .as_ref()
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    FedError::BadRequest("Folder grant requires intent { path }".into())
                })?;
            check_allowed_object_keys(obj, &["path"])?;
            let p = obj
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FedError::BadRequest("Folder intent.path must be non-empty".into())
                })?;
            (
                PathMatchMode::Exact(path.clone()),
                true,
                true,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                Some(json!({ "path": p })),
            )
        }
        ("POST", "files-rename") => {
            let obj = req
                .intent
                .as_ref()
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    FedError::BadRequest("Rename grant requires intent { from, to }".into())
                })?;
            check_allowed_object_keys(obj, &["from", "to"])?;
            let from = obj
                .get("from")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    FedError::BadRequest("Rename intent.from must be non-empty".into())
                })?;
            let to = obj
                .get("to")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FedError::BadRequest("Rename intent.to must be non-empty".into()))?;
            (
                PathMatchMode::Exact(path.clone()),
                true,
                true,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                Some(json!({ "from": from, "to": to })),
            )
        }
        ("DELETE", "files") => {
            let obj = req
                .intent
                .as_ref()
                .and_then(Value::as_object)
                .ok_or_else(|| {
                    FedError::BadRequest("Batch delete grant requires intent { paths }".into())
                })?;
            check_allowed_object_keys(obj, &["paths"])?;
            let paths = obj
                .get("paths")
                .and_then(Value::as_array)
                .filter(|a| {
                    !a.is_empty()
                        && a.iter()
                            .all(|v| v.as_str().is_some_and(|s| !s.trim().is_empty()))
                })
                .ok_or_else(|| {
                    FedError::BadRequest(
                        "Delete intent.paths must be a non-empty string array".into(),
                    )
                })?;
            (
                PathMatchMode::Exact(path.clone()),
                true,
                true,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                Some(json!({ "paths": paths })),
            )
        }
        ("DELETE", t) if t.starts_with("files/") && t.len() > "files/".len() => {
            if req.intent.is_some() {
                return Err(FedError::BadRequest(
                    "Single-path DELETE grant must omit intent".into(),
                ));
            }
            (
                PathMatchMode::Exact(path.clone()),
                true,
                true,
                DEFAULT_GRANT_TTL_SECS,
                0u64,
                None,
            )
        }
        _ => {
            return Err(FedError::BadRequest(format!(
                "Route '{method} {path}' is outside the workspace grant allowlist"
            )));
        }
    };

    // Check thread role before allocating/preparing workspace.
    let role = engine
        .get_actor_thread_role_pool(&tref, actor)
        .await?
        .map(|(_, r)| r)
        .ok_or_else(|| {
            FedError::Forbidden("Not authorized to access this thread workspace".into())
        })?;
    if require_write && !role.can_talk() {
        return Err(FedError::Forbidden(
            "Write access (talk role or higher) required for workspace mutations".into(),
        ));
    }

    // Prepare workspace and bind its UUID into the grant.
    let ws_id = engine.ensure_workspace_initialized(&tref).await?;
    let ws_key = ws_id.hyphenated().to_string();

    let token = generate_grant_token();
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at_utc = Utc::now() + ChronoDuration::seconds(ttl_secs);
    let expires_at_str = expires_at_utc.to_rfc3339_opts(SecondsFormat::Secs, true);

    engine.grants.insert(
        token_hash,
        StoredGrant {
            grant_id: new_uuid_v4().hyphenated().to_string(),
            service: "aigis".to_owned(),
            method,
            path_mode,
            query: req.query,
            actor_address: actor.address.as_canonical(),
            is_human: actor.is_human,
            user_id: actor.user_id,
            attempt_id: None,
            thread: Some(tref),
            local_thread_id: Some(local_tid),
            workspace_id: Some(ws_key),
            require_write,
            is_share_write: false,
            max_bytes,
            intent: normalized_intent,
            single_use,
            expires_at_instant: Instant::now() + Duration::from_secs(ttl_secs as u64),
            expires_at_utc,
        },
    );

    let origin = engine.effective_aigis_origin().unwrap_or_default();
    Ok(GrantResponse {
        grant: token,
        expires_at: expires_at_str,
        origin: origin.clone(),
        aigis_origin: Some(origin),
        babylon_origin: None,
    })
}

async fn issue_share_grant(
    engine: &FederationEngine,
    actor: &Actor,
    attempt_id: Option<Uuid>,
    req: GrantRequest,
) -> FedResult<GrantResponse> {
    if engine.cached_share_state() == ServiceReadyState::Unavailable {
        return Err(FedError::babylon_unavailable(
            "Share Server is currently unavailable",
        ));
    }

    let path = validate_clean_api_path(&req.path)?.to_owned();
    let method = req.method.trim().to_ascii_uppercase();

    if method == "POST" && path == "/api/v1/blobs" {
        if is_site_gc_active(engine.db.pool(), engine.site_id()).await? {
            return Err(FedError::babylon_unavailable(
                "Share Server writes are paused during offline garbage collection",
            ));
        }

        // Validate query parameters: require `name`, allow only `name` (and optional matching `thread_id`).
        for k in req.query.keys() {
            if !matches!(k.as_str(), "name" | "thread_id") {
                return Err(FedError::BadRequest(format!(
                    "Unexpected query parameter '{k}' for Share Server POST"
                )));
            }
        }
        let raw_name = req
            .query
            .get("name")
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                FedError::BadRequest("Share Server POST grant requires query.name".into())
            })?;
        let clean_name = sanitize_attachment_name(raw_name);

        // Resolve thread or allow null threadId ONLY for human pre-thread private upload.
        let (local_tid, tref) = match req
            .thread_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(tid) => {
                let (lid, tr) = engine.resolve_thread_ref(tid).await?;
                if let Some(q_tid) = req
                    .query
                    .get("thread_id")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let (_, q_tr) = engine.resolve_thread_ref(q_tid).await?;
                    if q_tr != tr {
                        return Err(FedError::Forbidden(
                            "query.thread_id conflicts with threadId".into(),
                        ));
                    }
                }
                let role = engine
                    .get_actor_thread_role_pool(&tr, actor)
                    .await?
                    .map(|(_, r)| r);
                if !role.is_some_and(|r| r.can_talk()) {
                    return Err(FedError::Forbidden(
                        "Talk permission on thread required to stage artifacts".into(),
                    ));
                }
                (Some(lid), Some(tr))
            }
            None => {
                if !actor.is_human || attempt_id.is_some() {
                    return Err(FedError::Forbidden(
                        "Null threadId is permitted only for human pre-thread uploads".into(),
                    ));
                }
                if req
                    .query
                    .get("thread_id")
                    .is_some_and(|s| !s.trim().is_empty())
                {
                    return Err(FedError::BadRequest(
                        "query.thread_id conflicts with null threadId".into(),
                    ));
                }
                (
                    None,
                    Some(ThreadRef {
                        home_site: engine.site_id().to_owned(),
                        thread_id: String::new(),
                    }),
                )
            }
        };

        // Validate optional/required intent fields.
        let mut max_bytes = engine.config.max_blob_bytes;
        let normalized_intent = if let Some(val) = req.intent {
            let obj = val.as_object().ok_or_else(|| {
                FedError::BadRequest("Share Server POST intent must be a JSON object".into())
            })?;
            check_allowed_object_keys(
                obj,
                &[
                    "media_type",
                    "sha256",
                    "size_bytes",
                    "format",
                    "file_count",
                    "base_commit",
                    "max_bytes",
                ],
            )?;
            let mut norm = serde_json::Map::new();
            let media_type = obj
                .get("media_type")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| guess_media_type(&clean_name));
            norm.insert("media_type".into(), Value::String(media_type.to_owned()));

            match (obj.get("sha256"), obj.get("size_bytes")) {
                (Some(s), Some(sz)) => {
                    let sha = validate_sha256_hex(s.as_str().ok_or_else(|| {
                        FedError::BadRequest("intent.sha256 must be a string".into())
                    })?)?;
                    let size = sz.as_u64().ok_or_else(|| {
                        FedError::BadRequest("intent.size_bytes must be an unsigned integer".into())
                    })?;
                    if size > engine.config.max_blob_bytes {
                        return Err(FedError::PayloadTooLarge(format!(
                            "Blob size {size} exceeds max_blob_bytes ({})",
                            engine.config.max_blob_bytes
                        )));
                    }
                    max_bytes = max_bytes.min(size);
                    norm.insert("sha256".into(), Value::String(sha));
                    norm.insert("size_bytes".into(), json!(size));
                }
                (None, None) => {}
                _ => {
                    return Err(FedError::BadRequest(
                        "Share Server POST intent must specify sha256 and size_bytes together"
                            .into(),
                    ));
                }
            }
            if let Some(limit) = obj.get("max_bytes").and_then(Value::as_u64) {
                max_bytes = max_bytes.min(limit);
            }
            if let Some(fmt) = obj.get("format").and_then(Value::as_str) {
                norm.insert("format".into(), Value::String(fmt.to_owned()));
            }
            if let Some(fc) = obj.get("file_count").and_then(Value::as_i64) {
                norm.insert("file_count".into(), json!(fc));
            }
            if let Some(bc) = obj.get("base_commit").and_then(Value::as_str) {
                norm.insert("base_commit".into(), Value::String(bc.to_owned()));
            }
            Some(Value::Object(norm))
        } else {
            Some(json!({
                "media_type": guess_media_type(&clean_name),
            }))
        };

        let token = generate_grant_token();
        let token_hash = sha256_hex(token.as_bytes());
        let expires_at_utc = Utc::now() + ChronoDuration::seconds(DEFAULT_GRANT_TTL_SECS);
        let expires_at_str = expires_at_utc.to_rfc3339_opts(SecondsFormat::Secs, true);

        engine.grants.insert(
            token_hash,
            StoredGrant {
                grant_id: new_uuid_v4().hyphenated().to_string(),
                service: "babylon".to_owned(),
                method,
                path_mode: PathMatchMode::Exact(path),
                query: req.query,
                actor_address: actor.address.as_canonical(),
                is_human: actor.is_human,
                user_id: actor.user_id,
                attempt_id,
                thread: tref,
                local_thread_id: local_tid,
                workspace_id: None,
                require_write: true,
                is_share_write: true,
                max_bytes,
                intent: normalized_intent,
                single_use: true,
                expires_at_instant: Instant::now()
                    + Duration::from_secs(DEFAULT_GRANT_TTL_SECS as u64),
                expires_at_utc,
            },
        );

        let origin = engine.effective_babylon_origin();
        return Ok(GrantResponse {
            grant: token,
            expires_at: expires_at_str,
            origin: origin.clone(),
            aigis_origin: None,
            babylon_origin: Some(origin),
        });
    }

    // Read / streaming form-POST download: `GET /api/v1/blobs/{sha256}` or `POST /api/v1/blobs/{sha256}/download`.
    let (sha_raw, single_use, ttl_secs) = if method == "GET"
        && let Some(rest) = path.strip_prefix("/api/v1/blobs/")
        && !rest.contains('/')
    {
        (rest, false, DEFAULT_GRANT_TTL_SECS)
    } else if method == "POST"
        && let Some(rest) = path.strip_prefix("/api/v1/blobs/")
        && let Some(sha_part) = rest.strip_suffix("/download")
        && !sha_part.contains('/')
    {
        (sha_part, true, DOWNLOAD_FORM_GRANT_TTL_SECS)
    } else {
        return Err(FedError::BadRequest(format!(
            "Route '{method} {path}' is outside the Share Server grant allowlist"
        )));
    };

    if !req.query.is_empty() {
        return Err(FedError::BadRequest(
            "Share Server download grants do not accept query parameters".into(),
        ));
    }

    let sha = validate_sha256_hex(sha_raw)?;

    // Optional intent: `{ name?, media_type? }`.
    let mut intent_name: Option<String> = None;
    let mut intent_media_type: Option<String> = None;
    if let Some(ref val) = req.intent {
        let obj = val.as_object().ok_or_else(|| {
            FedError::BadRequest("Share download grant intent must be a JSON object".into())
        })?;
        check_allowed_object_keys(obj, &["name", "media_type"])?;
        if let Some(n) = obj.get("name").and_then(Value::as_str) {
            intent_name = Some(sanitize_attachment_name(n));
        }
        if let Some(mt) = obj.get("media_type").and_then(Value::as_str) {
            intent_media_type = Some(mt.trim().to_owned());
        }
    }

    // Authorize read access to `sha` in the requested thread (or any authorized stage/thread if threadId omitted for human).
    let (local_tid, authorized_tref, fallback_name) =
        authorize_blob_read_for_actor(engine, actor, req.thread_id.as_deref(), &sha).await?;

    // Ensure bytes are present locally (fetching from home site if this is a replica).
    let fetched_name = ensure_blob_local_for_grant(engine, &authorized_tref, &sha).await?;

    // Resolve media_type from core DB if not provided in intent.
    let db_media_type: Option<String> =
        sqlx::query_scalar("SELECT media_type FROM blobs WHERE site_id = $1 AND sha256 = $2")
            .bind(engine.site_id())
            .bind(&sha)
            .fetch_optional(engine.db.pool())
            .await?;

    let final_name = intent_name
        .or(fetched_name)
        .or(fallback_name)
        .unwrap_or_else(|| "artifact.bin".to_owned());
    let final_mt = intent_media_type
        .or(db_media_type)
        .unwrap_or_else(|| guess_media_type(&final_name).to_owned());

    let token = generate_grant_token();
    let token_hash = sha256_hex(token.as_bytes());
    let expires_at_utc = Utc::now() + ChronoDuration::seconds(ttl_secs);
    let expires_at_str = expires_at_utc.to_rfc3339_opts(SecondsFormat::Secs, true);

    engine.grants.insert(
        token_hash,
        StoredGrant {
            grant_id: new_uuid_v4().hyphenated().to_string(),
            service: "babylon".to_owned(),
            method,
            path_mode: PathMatchMode::Exact(path),
            query: req.query,
            actor_address: actor.address.as_canonical(),
            is_human: actor.is_human,
            user_id: actor.user_id,
            attempt_id,
            thread: Some(authorized_tref),
            local_thread_id: local_tid,
            workspace_id: None,
            require_write: false,
            is_share_write: false,
            max_bytes: engine.config.max_blob_bytes,
            intent: Some(json!({
                "name": final_name,
                "media_type": final_mt,
            })),
            single_use,
            expires_at_instant: Instant::now() + Duration::from_secs(ttl_secs as u64),
            expires_at_utc,
        },
    );

    let origin = engine.effective_babylon_origin();
    Ok(GrantResponse {
        grant: token,
        expires_at: expires_at_str,
        origin: origin.clone(),
        aigis_origin: None,
        babylon_origin: Some(origin),
    })
}

async fn authorize_blob_read_for_actor(
    engine: &FederationEngine,
    actor: &Actor,
    thread_id_opt: Option<&str>,
    sha: &str,
) -> FedResult<(Option<String>, ThreadRef, Option<String>)> {
    let actor_canon = actor.address.as_canonical();
    if let Some(tid) = thread_id_opt.map(str::trim).filter(|s| !s.is_empty()) {
        let (lid, tref) = engine.resolve_thread_ref(tid).await?;
        let role = engine.get_actor_thread_role_pool(&tref, actor).await?;
        if role.is_none() {
            return Err(FedError::Forbidden(
                "Not authorized to read artifacts in this thread".into(),
            ));
        }
        // Check published ref in this thread OR private stage by this actor in this thread.
        let published: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM blob_post_refs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND sha256 = $4
             LIMIT 1",
        )
        .bind(engine.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(sha)
        .fetch_optional(engine.db.pool())
        .await?;
        if published.is_some() {
            return Ok((Some(lid), tref, None));
        }
        let staged_name: Option<String> = sqlx::query_scalar(
            "SELECT name FROM blob_stages
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(actor_address) = lower($4) AND sha256 = $5
             LIMIT 1",
        )
        .bind(engine.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&actor_canon)
        .bind(sha)
        .fetch_optional(engine.db.pool())
        .await?;
        if let Some(name) = staged_name {
            return Ok((Some(lid), tref, Some(name)));
        }
        return Err(FedError::Forbidden(
            "Blob is not attached to or staged in this thread".into(),
        ));
    }

    // Without threadId: check private pre-thread/thread stage owned by this human.
    if let Some(sr) = sqlx::query(
        "SELECT home_site, thread_id, name FROM blob_stages
         WHERE site_id = $1 AND sha256 = $2 AND lower(actor_address) = lower($3)
         LIMIT 1",
    )
    .bind(engine.site_id())
    .bind(sha)
    .bind(&actor_canon)
    .fetch_optional(engine.db.pool())
    .await?
    {
        return Ok((
            None,
            ThreadRef {
                home_site: sr.get(0),
                thread_id: sr.get(1),
            },
            Some(sr.get(2)),
        ));
    }
    Err(FedError::Forbidden(
        "Not authorized to download this blob".into(),
    ))
}

async fn ensure_blob_local_for_grant(
    engine: &FederationEngine,
    tref: &ThreadRef,
    sha: &str,
) -> FedResult<Option<String>> {
    let manifest_rows: Vec<String> = if tref.thread_id.is_empty() {
        Vec::new()
    } else {
        sqlx::query_scalar(
            "SELECT p.attachments_json
             FROM blob_post_refs r
             JOIN thread_posts p
               ON p.site_id = r.site_id AND p.home_site = r.home_site
              AND p.thread_id = r.thread_id AND p.seq = r.post_seq
             WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3 AND r.sha256 = $4
             ORDER BY r.post_seq DESC LIMIT 5",
        )
        .bind(engine.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(sha)
        .fetch_all(engine.db.pool())
        .await
        .unwrap_or_default()
    };
    let mut found_manifest = None;
    for raw in manifest_rows {
        if let Ok(atts) =
            serde_json::from_str::<Vec<crate::federation::types::AttachmentManifest>>(&raw)
            && let Some(m) = atts
                .into_iter()
                .find(|a| a.sha256.eq_ignore_ascii_case(sha))
        {
            found_manifest = Some(m);
            break;
        }
    }
    let name = found_manifest.as_ref().map(|m| m.name.clone());

    let local_db_row = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM blobs WHERE site_id = $1 AND sha256 = $2",
    )
    .bind(engine.site_id())
    .bind(sha)
    .fetch_one(engine.db.pool())
    .await?
        > 0;
    let has_local = if local_db_row {
        engine.share.exists(sha.to_owned()).await?
    } else {
        false
    };
    if !has_local && !tref.thread_id.is_empty() && tref.home_site != engine.site_id() {
        let Some(m) = found_manifest else {
            return Err(FedError::NotFound(format!(
                "Blob manifest '{sha}' not found"
            )));
        };
        engine
            .fetch_blob_from_peer_for_thread(
                &tref.home_site,
                tref,
                None,
                sha,
                m.size_bytes,
                Some(&m.media_type),
            )
            .await?;
    }
    Ok(name)
}

/// Check live attempt validity strictly from Core SQLite (never waits on any external service).
pub async fn verify_live_attempt_by_id(
    engine: &FederationEngine,
    attempt_id: Uuid,
) -> FedResult<()> {
    let now_ms = dt_to_ms(Utc::now());
    let att_id_str = attempt_id.hyphenated().to_string();
    let row = sqlx::query(
        "SELECT a.worker_instance_id, a.lease_expires_at, a.status,
                t.current_attempt_id, t.status AS turn_status, t.cancel_requested_at,
                t.membership_id, t.input_snapshot,
                hl.worker_instance_id AS lease_owner_inst,
                hl.lease_expires_at AS harness_lease_exp,
                ag.archived AS agent_archived, ag.retired AS agent_retired,
                tm.active AS mem_active
         FROM turn_attempts a
         JOIN turns t ON t.id = a.turn_id
         LEFT JOIN harness_worker_leases hl
           ON hl.site_id = a.site_id AND LOWER(hl.harness) = LOWER(a.harness)
         LEFT JOIN agents ag
           ON ag.site_id = t.site_id AND ag.address = t.conversation_address
         LEFT JOIN thread_memberships tm
           ON tm.site_id = t.site_id AND tm.home_site = t.home_site
          AND tm.thread_id = t.thread_id AND tm.membership_id = t.membership_id
         WHERE a.site_id = $1 AND a.id = $2",
    )
    .bind(engine.site_id())
    .bind(&att_id_str)
    .fetch_optional(engine.db.pool())
    .await?
    .ok_or_else(|| FedError::Unauthorized("Attempt not found".into()))?;

    let cur_att: Option<String> = row.try_get("current_attempt_id")?;
    if cur_att.as_deref() != Some(&att_id_str) {
        return Err(FedError::Unauthorized(
            "Attempt has been superseded or fenced".into(),
        ));
    }
    let status: String = row.try_get("status")?;
    let turn_status: String = row.try_get("turn_status")?;
    if !matches!(status.as_str(), "claimed" | "running")
        || !matches!(turn_status.as_str(), "claimed" | "running")
    {
        return Err(FedError::Unauthorized("Attempt is no longer active".into()));
    }
    if row
        .try_get::<Option<i64>, _>("cancel_requested_at")?
        .is_some()
    {
        return Err(FedError::Unauthorized("Turn has been cancelled".into()));
    }
    let exp_ms: i64 = row.try_get("lease_expires_at")?;
    if exp_ms <= now_ms {
        return Err(FedError::Unauthorized("Attempt lease expired".into()));
    }
    let att_inst: String = row.try_get("worker_instance_id")?;
    let lease_owner: Option<String> = row.try_get("lease_owner_inst")?;
    let harness_exp: Option<i64> = row.try_get("harness_lease_exp")?;
    if lease_owner.as_deref() != Some(&att_inst) || harness_exp.unwrap_or(0) <= now_ms {
        return Err(FedError::Unauthorized(
            "Harness worker lease expired or superseded".into(),
        ));
    }
    if row.try_get::<Option<i64>, _>("agent_archived")? != Some(0)
        || row.try_get::<Option<i64>, _>("agent_retired")? != Some(0)
    {
        return Err(FedError::Unauthorized(
            "Agent is archived or retired".into(),
        ));
    }
    let mem_active: Option<i64> = row.try_get("mem_active")?;
    let target_mid: String = row.try_get("membership_id")?;
    let snap_raw: String = row.try_get("input_snapshot")?;
    let wake_mode = serde_json::from_str::<Value>(&snap_raw)
        .ok()
        .and_then(|v| {
            v.pointer("/payload/metadata/wake_mode")?
                .as_str()
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "thread_wake".to_owned());
    if !(wake_mode == "summary_refresh" && target_mid == "summary") && mem_active != Some(1) {
        return Err(FedError::Unauthorized(
            "Thread membership is inactive".into(),
        ));
    }
    Ok(())
}

/// Core internal callback handler for `POST /internal/v1/callbacks/verify-grant`.
/// Answers strictly from SQLite and memory — NEVER waits on another service or workspace lock.
pub async fn verify_grant_callback(
    engine: &FederationEngine,
    req: VerifyGrantRequest,
) -> FedResult<VerifiedGrant> {
    let token_hash = sha256_hex(req.token.trim().as_bytes());
    let grant = engine.grants.lookup_and_maybe_consume(&token_hash, &req)?;

    // Recheck GC barrier for Share Server writes.
    if grant.is_share_write && is_site_gc_active(engine.db.pool(), engine.site_id()).await? {
        return Err(FedError::babylon_unavailable(
            "Share Server writes are paused during offline garbage collection",
        ));
    }

    // Recheck live authority in SQLite.
    if let Some(att_id) = grant.attempt_id {
        verify_live_attempt_by_id(engine, att_id).await?;
    } else if grant.is_human {
        let uid_str = grant
            .user_id
            .map(|u| u.hyphenated().to_string())
            .ok_or_else(|| FedError::Unauthorized("Invalid human grant actor".into()))?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM users WHERE site_id = $1 AND id = $2 AND archived = 0 AND retired = 0)",
        )
        .bind(engine.site_id())
        .bind(&uid_str)
        .fetch_one(engine.db.pool())
        .await?;
        if !active {
            return Err(FedError::Forbidden(
                "Human account is archived or deleted".into(),
            ));
        }
        if let Some(ref tref) = grant.thread
            && !tref.thread_id.is_empty()
        {
            let actor = Actor {
                address: Address::from_str(&grant.actor_address)?,
                is_human: true,
                user_id: grant.user_id,
            };
            let role = engine
                .get_actor_thread_role_pool(tref, &actor)
                .await?
                .map(|(_, r)| r)
                .ok_or_else(|| FedError::Forbidden("Thread access revoked".into()))?;
            if grant.require_write && !role.can_talk() {
                return Err(FedError::Forbidden("Thread write access revoked".into()));
            }
        }
    }

    Ok(VerifiedGrant {
        grant_id: grant.grant_id,
        service: grant.service,
        actor_address: grant.actor_address,
        is_human: grant.is_human,
        user_id: grant.user_id,
        attempt_id: grant.attempt_id,
        thread: grant.thread,
        local_thread_id: grant.local_thread_id,
        workspace_id: grant.workspace_id,
        max_bytes: grant.max_bytes,
        query: grant.query,
        intent: grant.intent,
        single_use: grant.single_use,
        expires_at: grant
            .expires_at_utc
            .to_rfc3339_opts(SecondsFormat::Secs, true),
    })
}

/// Core internal callback handler for `POST /internal/v1/callbacks/commit-blob-stage`.
/// Rechecks live authority strictly from SQLite and records `blobs` + `blob_stages`.
pub async fn commit_blob_stage_callback(
    engine: &FederationEngine,
    req: CommitBlobStageRequest,
) -> FedResult<Value> {
    if is_site_gc_active(engine.db.pool(), engine.site_id()).await? {
        return Err(FedError::babylon_unavailable(
            "Share Server writes are paused during offline garbage collection",
        ));
    }
    let sha = validate_sha256_hex(&req.sha256)?;
    let clean_name = sanitize_attachment_name(&req.name);
    let media_type = if req.media_type.trim().is_empty() {
        guess_media_type(&clean_name).to_owned()
    } else {
        req.media_type.trim().to_owned()
    };

    // Recheck live authority before committing stage.
    if let Some(att_id) = req.attempt_id {
        verify_live_attempt_by_id(engine, att_id).await?;
    } else if req.is_human {
        let uid_str = req
            .user_id
            .map(|u| u.hyphenated().to_string())
            .ok_or_else(|| FedError::Unauthorized("Missing user_id for human blob stage".into()))?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM users WHERE site_id = $1 AND id = $2 AND archived = 0 AND retired = 0)",
        )
        .bind(engine.site_id())
        .bind(&uid_str)
        .fetch_one(engine.db.pool())
        .await?;
        if !active {
            return Err(FedError::Forbidden(
                "Human account is archived or deleted".into(),
            ));
        }
        if let Some(ref tref) = req.thread
            && !tref.thread_id.is_empty()
        {
            let actor = Actor {
                address: Address::from_str(&req.actor_address)?,
                is_human: true,
                user_id: req.user_id,
            };
            let role = engine
                .get_actor_thread_role_pool(tref, &actor)
                .await?
                .map(|(_, r)| r);
            if !role.is_some_and(|r| r.can_talk()) {
                return Err(FedError::Forbidden(
                    "Thread write access revoked before staging commit".into(),
                ));
            }
        }
    }

    let tref = req.thread.unwrap_or_else(|| ThreadRef {
        home_site: engine.site_id().to_owned(),
        thread_id: String::new(),
    });
    let now_ms = dt_to_ms(Utc::now());
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(engine.site_id())
    .bind(&sha)
    .bind(&media_type)
    .bind(req.size_bytes as i64)
    .execute(&mut *tx)
    .await?;

    let updated = sqlx::query(
        "UPDATE blob_stages
         SET staged_at = $1, media_type = $7, size_bytes = $8, format = $9, file_count = $10, base_commit = $11
         WHERE site_id = $2 AND home_site = $3 AND thread_id = $4
           AND lower(actor_address) = lower($5) AND sha256 = $6 AND name = $12",
    )
    .bind(now_ms)
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(&req.actor_address)
    .bind(&sha)
    .bind(&media_type)
    .bind(req.size_bytes as i64)
    .bind(req.format.as_deref())
    .bind(req.file_count)
    .bind(req.base_commit.as_deref())
    .bind(&clean_name)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, file_count, base_commit, created_at, staged_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)",
        )
        .bind(new_uuid_v4().to_string())
        .bind(engine.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&req.actor_address)
        .bind(&sha)
        .bind(&clean_name)
        .bind(&media_type)
        .bind(req.size_bytes as i64)
        .bind(req.format.as_deref())
        .bind(req.file_count)
        .bind(req.base_commit.as_deref())
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
    }
    // Record verified Studio uploads in the stage transaction. A fresh grant
    // for identical content is a new upload, even when the stage was refreshed.
    if req.is_human
        && req.attempt_id.is_none()
        && let Some(user_id) = req.user_id
    {
        resource_usage::record(
            &mut tx,
            Observation {
                site_id: engine.site_id(),
                user_id,
                source_type: super::blobs::STUDIO_UPLOAD,
                source_id: &req.grant_id,
                metric: super::blobs::UPLOAD_BYTES,
                resource_id: &sha,
                quantity: req.size_bytes as i64,
                created_at: now_ms,
            },
        )
        .await?;
    }
    tx.commit().await?;

    Ok(json!({
        "sha256": sha,
        "name": clean_name,
        "media_type": media_type,
        "size_bytes": req.size_bytes,
        "format": req.format,
        "file_count": req.file_count,
        "base_commit": req.base_commit,
    }))
}
