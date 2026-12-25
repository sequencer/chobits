//! Fenced per-attempt Streamable HTTP MCP endpoint (`/fed/v1/mcp/{attempt_id}`).
//!
//! Each claimed worker attempt gets an ephemeral capability URL on the site's local
//! HTTP listener. The server verifies that the attempt lease is active (`claimed` or `running`,
//! `lease_expires_at > now`) and derives `Actor` strictly from the turn's `conversation_address`,
//! so sandboxed agents cannot spoof `From` or access peer SPIFFE credentials.

use crate::federation::FederationEngine;
use crate::federation::blobs::{BlobStore, sanitize_attachment_name};
use crate::federation::db::parse_uuid;
use crate::federation::mail::SubmitMessageRequest;
use crate::federation::types::{
    Actor, Address, AttachmentManifest, InputSnapshot, MessageKind, Payload, SiteConnectivity,
};
use anyhow::{Context, Result, anyhow, bail};
use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::Row;
use std::collections::{BTreeSet, HashSet};
use std::str::FromStr;

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum OneOrMany {
    One(String),
    Many(Vec<String>),
}

impl OneOrMany {
    fn into_vec(self) -> Vec<String> {
        match self {
            Self::One(s) => vec![s],
            Self::Many(v) => v,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum SendAttachmentArg {
    Path(String),
    Spec {
        #[serde(default)]
        path: Option<String>,
        #[serde(default)]
        sha256: Option<String>,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        media_type: Option<String>,
    },
}

#[derive(Debug, Deserialize)]
struct ChobitsSendArgs {
    to: OneOrMany,
    text: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    cc: Option<OneOrMany>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    in_reply_to: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    attachments: Option<Vec<SendAttachmentArg>>,
}

#[derive(Debug, Deserialize)]
struct ChobitsFetchAttachmentArgs {
    sha256: String,
    dest_path: String,
}

#[derive(Debug, Deserialize, Default)]
struct ChobitsThreadContextArgs {
    #[serde(default)]
    link: Option<String>,
    #[serde(default)]
    before_seq: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    include_folded: Option<bool>,
}

/// Resolve the turn's workspace key matching `server-spec.md` §5.2 & `worker-spec.md` §4.1:
/// `studio_thread_id` (if non-empty) or `"conv-<site>-<workspace_id>"`.
fn resolve_workspace_key(
    input_snapshot_json: &str,
    conv_addr: &Address,
    workspace_id_opt: Option<&str>,
) -> String {
    if let Ok(snap) = serde_json::from_str::<InputSnapshot>(input_snapshot_json) {
        if let Some(tid) = snap
            .payload
            .metadata
            .get("studio_thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return tid.to_owned();
        }
    } else if let Ok(val) = serde_json::from_str::<Value>(input_snapshot_json)
        && let Some(tid) = val
            .pointer("/payload/metadata/studio_thread_id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return tid.to_owned();
    }

    let ws_id = workspace_id_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| conv_addr.discriminator_id())
        .unwrap_or("default");
    format!("conv-{}-{ws_id}", conv_addr.site)
}

async fn authorize_attempt(
    engine: &FederationEngine,
    attempt_id_raw: &str,
) -> std::result::Result<(Actor, String, String), StatusCode> {
    let attempt_id = parse_uuid(attempt_id_raw).map_err(|_| StatusCode::UNAUTHORIZED)?;
    let attempt_str = attempt_id.to_string();

    let row = sqlx::query(
        "SELECT t.conversation_address, t.status, t.current_attempt_id,
                a.status, a.lease_expires_at, t.input_snapshot,
                sa.workspace_id
         FROM fed_turn_attempts a
         JOIN fed_turns t ON t.id = a.turn_id
         LEFT JOIN studio_agents sa
           ON sa.site_id = a.site_id AND sa.address = t.conversation_address
         WHERE a.site_id = $1 AND a.id = $2",
    )
    .bind(engine.site_id())
    .bind(&attempt_str)
    .fetch_optional(engine.db.pool())
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;

    let Some(row) = row else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let conv_str: String = row.get(0);
    let turn_status: String = row.get(1);
    let current_attempt: Option<String> = row.get(2);
    let attempt_status: String = row.get(3);
    let lease_expires_at: i64 = row.get(4);
    let input_snapshot: String = row.get(5);
    let workspace_id_opt: Option<String> = row.get(6);

    let now_ms = Utc::now().timestamp_millis();
    let valid_status = matches!(attempt_status.as_str(), "claimed" | "running")
        && matches!(turn_status.as_str(), "claimed" | "running")
        && current_attempt.as_deref() == Some(&attempt_str)
        && lease_expires_at > now_ms;

    if !valid_status {
        return Err(StatusCode::UNAUTHORIZED);
    }

    let addr = Address::from_str(&conv_str).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    if !addr.is_account() {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let ws_key = resolve_workspace_key(&input_snapshot, &addr, workspace_id_opt.as_deref());
    let actor = engine
        .resolve_local_actor(&addr)
        .await
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    Ok((actor, ws_key, input_snapshot))
}

fn mcp_tools_schema() -> Value {
    json!({
        "tools": [
            {
                "name": "chobits_discover",
                "description": "Discover known Chobits sites (with static host hardware/environment features and human descriptions) and published remote agent/service addresses from the local directory cache.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Optional space-separated keywords matched against site IDs, addresses, descriptions, and capabilities (e.g. '1024', 'EDA', 'KVM', 'europe')."
                        }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "chobits_send",
                "description": "Send a v2 federation message or job_request from this conversation to another agent/human account (<name>@<site>~<id>), checking target site health/connectivity. Any chobits-file://<rel_path> URIs in text or entries in attachments are automatically imported from this conversation's workspace into content-addressed blob storage.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "to": {
                            "oneOf": [
                                { "type": "string" },
                                { "type": "array", "items": { "type": "string" } }
                            ],
                            "description": "Recipient address or list of addresses in canonical <name>@<site>~<id> form."
                        },
                        "text": {
                            "type": "string",
                            "description": "Prompt or message text to deliver. Relative workspace files referenced as chobits-file://<rel_path> are imported automatically."
                        },
                        "kind": {
                            "type": "string",
                            "enum": ["job_request", "message"],
                            "description": "Envelope kind (default 'job_request')."
                        },
                        "cc": {
                            "oneOf": [
                                { "type": "string" },
                                { "type": "array", "items": { "type": "string" } }
                            ],
                            "description": "Optional Cc recipient address(es) in <name>@<site>~<id> form."
                        },
                        "harness": {
                            "type": "string",
                            "description": "Optional target harness hint (must match the target conversation's bound harness if set)."
                        },
                        "in_reply_to": {
                            "type": "string",
                            "description": "Optional message_id this message replies to."
                        },
                        "idempotency_key": {
                            "type": "string",
                            "description": "Optional caller retry idempotency key."
                        },
                        "attachments": {
                            "type": "array",
                            "description": "Optional explicit workspace file paths (string or {path, name?, media_type?}) or previously received accessible {sha256, name?, media_type?}.",
                            "items": {
                                "oneOf": [
                                    { "type": "string" },
                                    {
                                        "type": "object",
                                        "properties": {
                                            "path": { "type": "string" },
                                            "sha256": { "type": "string" },
                                            "name": { "type": "string" },
                                            "media_type": { "type": "string" }
                                        },
                                        "additionalProperties": false
                                    }
                                ]
                            }
                        }
                    },
                    "required": ["to", "text"],
                    "additionalProperties": false
                }
            },
            {
                "name": "chobits_fetch_attachment",
                "description": "Download an attachment blob belonging to this conversation into a relative path inside the conversation workspace.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "sha256": {
                            "type": "string",
                            "description": "Lowercase 64-char SHA-256 hex digest from the attachment manifest or chobits-blob://sha256/<hash>/... URI."
                        },
                        "dest_path": {
                            "type": "string",
                            "description": "Relative destination path inside this conversation's workspace (e.g. '.chobits/inbox/weights.bin')."
                        }
                    },
                    "required": ["sha256", "dest_path"],
                    "additionalProperties": false
                }
            },
            {
                "name": "chobits_message_status",
                "description": "Inspect the delivery and execution status of a previously sent message_id.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "message_id": {
                            "type": "string",
                            "description": "Message ID returned by chobits_send."
                        }
                    },
                    "required": ["message_id"],
                    "additionalProperties": false
                }
            },
            {
                "name": "chobits_mailbox",
                "description": "Read mailbox correspondence delivered to this conversation (never marks mail read).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "after_cursor": {
                            "type": "integer",
                            "description": "Return entries with seq greater than this cursor (default 0)."
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of entries to return (1..=100, default 20)."
                        }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "chobits_thread_context",
                "description": "Fetch gate-filtered Studio thread posts, participants, summary, and the wake-up post given a wake-up message link (e.g. 'chobits-thread://<site>/<thread_id>#post-<seq>' or '<server_url>/threads/<thread_id>#post-<seq>') or thread_id. Omit link to inspect the thread that triggered the current turn.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "link": {
                            "type": "string",
                            "description": "Wake-up message link ('chobits-thread://<site>/<thread_id>#post-<seq>', '<server_url>/threads/<thread_id>#post-<seq>') or thread_id. Omit to inspect the Studio thread that triggered the current turn."
                        },
                        "before_seq": {
                            "type": "integer",
                            "description": "Optional upper post sequence number (inclusive) for paginating earlier thread posts."
                        },
                        "limit": {
                            "type": "integer",
                            "description": "Maximum number of posts to return (1..=200, default 50)."
                        },
                        "include_folded": {
                            "type": "boolean",
                            "description": "Include soft-folded posts that have been fused into an agreement post (default false)."
                        }
                    },
                    "additionalProperties": false
                }
            }
        ]
    })
}

fn parse_account_addresses(raw: Vec<String>) -> Result<Vec<Address>> {
    raw.into_iter()
        .map(|s| {
            let trimmed = s.trim();
            let addr = Address::from_str(trimmed)
                .with_context(|| format!("Invalid address '{trimmed}'"))?;
            anyhow::ensure!(
                addr.is_account(),
                "Recipient address must be a Human or Agent Account (<name>@<site>~<id>): '{trimmed}'"
            );
            Ok(addr)
        })
        .collect()
}

async fn run_chobits_send(
    engine: &FederationEngine,
    actor: &Actor,
    ws_key: &str,
    args: ChobitsSendArgs,
) -> Result<Value> {
    let to_addrs = parse_account_addresses(args.to.into_vec())?;
    if to_addrs.is_empty() {
        bail!("'to' must specify at least one recipient address");
    }
    let cc_addrs = match args.cc {
        Some(raw) => parse_account_addresses(raw.into_vec())?,
        None => Vec::new(),
    };
    let kind = match args.kind.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => MessageKind::JobRequest,
        Some(raw) => match MessageKind::from_str(raw)? {
            MessageKind::Result => bail!("Agents cannot manually send 'result' envelopes"),
            other => other,
        },
    };
    if args.text.trim().is_empty() {
        bail!("'text' cannot be empty");
    }

    let mut attachment_refs: Vec<AttachmentManifest> = Vec::new();
    let mut seen_sha: HashSet<String> = HashSet::new();

    let actor_addr = actor.address.as_canonical();

    for spec in args.attachments.unwrap_or_default() {
        let manifest = match spec {
            SendAttachmentArg::Path(p) => {
                engine
                    .import_workspace_file(ws_key, p.trim(), None, None)
                    .await
                    .map_err(|e| anyhow!("{e}"))?
            }
            SendAttachmentArg::Spec {
                path: Some(p),
                sha256: None,
                name,
                media_type,
            } => {
                engine
                    .import_workspace_file(
                        ws_key,
                        p.trim(),
                        name.as_deref(),
                        media_type.as_deref(),
                    )
                    .await
                    .map_err(|e| anyhow!("{e}"))?
            }
            SendAttachmentArg::Spec {
                path: None,
                sha256: Some(sha),
                name,
                media_type,
            } => {
                let lower = sha.trim().to_ascii_lowercase();
                let _ = BlobStore::blob_key(&lower).map_err(|e| anyhow!("{e}"))?;
                if !engine
                    .conversation_can_access_blob(&actor_addr, &lower)
                    .await
                    .map_err(|e| anyhow!("{e}"))?
                {
                    bail!(
                        "Attachment sha256 '{lower}' does not belong to conversation '{}'",
                        actor.address
                    );
                }
                let Some((stored_mt, size_bytes)) =
                    engine.stat_blob(&lower).await.map_err(|e| anyhow!("{e}"))?
                else {
                    bail!("Attachment blob '{lower}' not found on site");
                };
                let chosen_name = name
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(sanitize_attachment_name)
                    .unwrap_or_else(|| sanitize_attachment_name(&lower));
                let chosen_mt = media_type
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&stored_mt)
                    .to_owned();
                AttachmentManifest {
                    name: chosen_name,
                    media_type: chosen_mt,
                    size_bytes,
                    sha256: lower,
                }
            }
            _ => bail!("Each attachment entry must provide exactly one of 'path' or 'sha256'"),
        };
        if seen_sha.insert(manifest.sha256.clone()) {
            attachment_refs.push(manifest);
        }
    }

    let (rewritten_text, inline_manifests) = engine
        .rewrite_outbound_file_refs(ws_key, &args.text)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    for manifest in inline_manifests {
        if seen_sha.insert(manifest.sha256.clone()) {
            attachment_refs.push(manifest);
        }
    }

    let mut unique_sites = BTreeSet::new();
    for addr in &to_addrs {
        unique_sites.insert(addr.site.clone());
    }
    let mut connectivity: Vec<SiteConnectivity> = Vec::with_capacity(unique_sites.len());
    for site in unique_sites {
        connectivity.push(engine.check_site_health(&site).await);
    }

    let resp = engine
        .submit_message(
            actor,
            SubmitMessageRequest {
                idempotency_key: args.idempotency_key,
                to: to_addrs,
                cc: cc_addrs,
                in_reply_to: args.in_reply_to,
                references: Vec::new(),
                expires_at: None,
                kind,
                payload: Payload {
                    text: rewritten_text,
                    model: None,
                    harness: args.harness,
                    outcome: None,
                    turn_id: None,
                    request_message_id: None,
                    metadata: Value::Object(Map::new()),
                },
                attachments: Vec::new(),
                attachment_refs: attachment_refs.clone(),
                hold_outbound: false,
                hold_reason: None,
            },
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;

    Ok(json!({
        "message_id": resp.message_id,
        "origin_site": resp.origin_site,
        "from": resp.from,
        "content_hash": resp.content_hash,
        "deliveries": resp.deliveries,
        "attachments": attachment_refs,
        "connectivity": connectivity,
    }))
}

async fn run_chobits_fetch_attachment(
    engine: &FederationEngine,
    ws_key: &str,
    args: ChobitsFetchAttachmentArgs,
) -> Result<Value> {
    let (manifest, dest_path) = engine
        .fetch_conversation_attachment(ws_key, &args.sha256, &args.dest_path)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    Ok(json!({
        "sha256": manifest.sha256,
        "media_type": manifest.media_type,
        "size_bytes": manifest.size_bytes,
        "name": manifest.name,
        "dest_path": args.dest_path,
        "absolute_path": dest_path,
    }))
}

async fn handle_tool_call(
    engine: &FederationEngine,
    actor: &Actor,
    ws_key: &str,
    input_snapshot: &str,
    base_url: &str,
    params: &Value,
) -> Value {
    let tool_name = params["name"].as_str().unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));

    let outcome: Result<Value> = match tool_name {
        "chobits_discover" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            // Agent calls read strictly local directory cache without triggering remote sync (§3.2).
            engine
                .discover_all_cached(query)
                .await
                .map(|(sites, resources)| json!({ "sites": sites, "resources": resources }))
                .map_err(|e| anyhow!("{e}"))
        }
        "chobits_send" => match serde_json::from_value::<ChobitsSendArgs>(args) {
            Ok(req) => run_chobits_send(engine, actor, ws_key, req).await,
            Err(err) => Err(anyhow!("Invalid chobits_send arguments: {err}")),
        },
        "chobits_fetch_attachment" => match serde_json::from_value::<ChobitsFetchAttachmentArgs>(args) {
            Ok(req) => run_chobits_fetch_attachment(engine, ws_key, req).await,
            Err(err) => Err(anyhow!("Invalid chobits_fetch_attachment arguments: {err}")),
        },
        "chobits_message_status" => {
            let msg_id = args
                .get("message_id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            match msg_id {
                Some(id) => engine
                    .get_message_status(actor, id)
                    .await
                    .map_err(|e| anyhow!("{e}"))
                    .and_then(|st| serde_json::to_value(st).map_err(Into::into)),
                None => Err(anyhow!("'message_id' string is required")),
            }
        }
        "chobits_mailbox" => {
            let after_cursor = args
                .get("after_cursor")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let limit = args
                .get("limit")
                .and_then(Value::as_i64)
                .unwrap_or(20)
                .clamp(1, 100);
            engine
                .fetch_mailbox(actor, &actor.address, after_cursor, limit)
                .await
                .map(|entries| {
                    json!({
                        "address": actor.address,
                        "entries": entries,
                    })
                })
                .map_err(|e| anyhow!("{e}"))
        }
        "chobits_thread_context" => match serde_json::from_value::<ChobitsThreadContextArgs>(args) {
            Ok(req) => engine
                .get_agent_thread_context(
                    actor,
                    input_snapshot,
                    req.link.as_deref(),
                    req.before_seq,
                    req.limit.unwrap_or(50),
                    base_url,
                    req.include_folded.unwrap_or(false),
                )
                .await
                .map_err(|e| anyhow!("{e}")),
            Err(err) => Err(anyhow!("Invalid chobits_thread_context arguments: {err}")),
        },
        other => Err(anyhow!("Unknown MCP tool '{other}'")),
    };

    match outcome {
        Ok(val) => json!({
            "content": [{
                "type": "text",
                "text": serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()),
            }],
            "structuredContent": val,
            "isError": false,
        }),
        Err(err) => json!({
            "content": [{ "type": "text", "text": format!("{err:#}") }],
            "isError": true,
        }),
    }
}

pub async fn mcp_post(
    State(engine): State<FederationEngine>,
    headers: HeaderMap,
    Path(attempt_id): Path<String>,
    Json(msg): Json<Value>,
) -> std::result::Result<Json<Value>, StatusCode> {
    let (actor, ws_key, input_snapshot) = authorize_attempt(&engine, &attempt_id).await?;
    let base_url = crate::federation::http::derive_agent_base_url(&engine, &headers);
    let Some(id) = msg.get("id").cloned().filter(|v| !v.is_null()) else {
        return Err(StatusCode::ACCEPTED);
    };
    let method = msg["method"].as_str().unwrap_or("");
    let params = msg.get("params").unwrap_or(&Value::Null);

    let body = match method {
        "initialize" => {
            let proto = params["protocolVersion"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("2025-06-18");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "chobits",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Use chobits_discover to inspect sites (features and descriptions) and canonical <name>@<site>~<id> agent addresses, chobits_send to delegate jobs or message remote agents (reference workspace files as chobits-file://<rel_path> or in attachments to share blobs automatically), chobits_fetch_attachment to download oversized blobs by sha256 into your workspace, chobits_message_status to track deliveries, chobits_mailbox to inspect incoming mail, and chobits_thread_context to follow wake-up message links and read gate-filtered Studio thread context."
                }
            })
        }
        "ping" | "resources/list" | "resources/templates/list" | "prompts/list" => {
            let result = match method {
                "resources/list" => json!({ "resources": [] }),
                "resources/templates/list" => json!({ "resourceTemplates": [] }),
                "prompts/list" => json!({ "prompts": [] }),
                _ => json!({}),
            };
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        "tools/list" => {
            json!({ "jsonrpc": "2.0", "id": id, "result": mcp_tools_schema() })
        }
        "tools/call" => {
            let result = handle_tool_call(&engine, &actor, &ws_key, &input_snapshot, &base_url, params).await;
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };
    Ok(Json(body))
}

pub async fn mcp_get_not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

pub async fn mcp_delete_ok() -> StatusCode {
    StatusCode::OK
}
