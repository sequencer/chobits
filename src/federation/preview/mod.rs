//! Core preview authorization and lifecycle operations over the Aigis RPC client.
use super::{
    FederationEngine,
    db::dt_to_ms,
    internal_rpc::{
        InternalPreviewInstanceOpReq, InternalPreviewRevokeReq, InternalPreviewStartReq,
    },
    types::{Actor, Address, FedError, FedResult, ThreadRef},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path as Route, State},
    routing::{delete, get, post, put},
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};
use uuid::Uuid;
impl FederationEngine {
    /// Ensure `preview_plugin_enablement` table exists and migrate legacy `preview-enabled.json`
    /// from `<state_dir>` on first cutover (`docs/server-spec.md` §8.1).
    pub async fn init_preview_enablement_table(&self) -> anyhow::Result<()> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS preview_plugin_enablement (
                site_id TEXT NOT NULL,
                plugin_id TEXT NOT NULL,
                enabled INTEGER NOT NULL DEFAULT 0,
                updated_at INTEGER NOT NULL,
                PRIMARY KEY (site_id, plugin_id)
            )",
        )
        .execute(self.db.pool())
        .await?;

        let legacy_path = self
            .config
            .effective_state_dir()
            .join("preview-enabled.json");
        if legacy_path.is_file()
            && let Ok(bytes) = std::fs::read(&legacy_path)
            && let Ok(enabled_ids) = serde_json::from_slice::<BTreeSet<String>>(&bytes)
        {
            let now_ms = dt_to_ms(Utc::now());
            let mut tx = self.db.begin_write().await?;
            for pid in enabled_ids {
                sqlx::query(
                    "INSERT OR IGNORE INTO preview_plugin_enablement (site_id, plugin_id, enabled, updated_at)
                     VALUES ($1, $2, 1, $3)",
                )
                .bind(self.site_id())
                .bind(&pid)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
        }
        Ok(())
    }

    pub async fn is_preview_plugin_enabled(&self, plugin_id: &str) -> FedResult<bool> {
        let db_val: Option<i64> = sqlx::query_scalar(
            "SELECT enabled FROM preview_plugin_enablement WHERE site_id = $1 AND plugin_id = $2",
        )
        .bind(self.site_id())
        .bind(plugin_id)
        .fetch_optional(self.db.pool())
        .await?;
        if let Some(v) = db_val {
            return Ok(v != 0);
        }
        Ok(false)
    }

    pub async fn set_preview_plugin_enabled(
        &self,
        plugin_id: &str,
        enabled: bool,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        sqlx::query(
            "INSERT INTO preview_plugin_enablement (site_id, plugin_id, enabled, updated_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT(site_id, plugin_id) DO UPDATE SET
                 enabled = excluded.enabled,
                 updated_at = excluded.updated_at",
        )
        .bind(self.site_id())
        .bind(plugin_id)
        .bind(if enabled { 1i64 } else { 0i64 })
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;

        if !enabled && let Some(ws_rpc) = &self.workspace_rpc {
            ws_rpc
                .preview_revoke(InternalPreviewRevokeReq {
                    plugin_id: Some(plugin_id.to_owned()),
                    thread: None,
                    user_id: None,
                })
                .await;
        }
        Ok(())
    }

    /// Core-only preview authorization decision answered strictly from SQLite.
    pub async fn check_preview_access_from_db(
        &self,
        user_id: Uuid,
        actor_address: &str,
        thread: &ThreadRef,
        plugin_id: Option<&str>,
    ) -> FedResult<()> {
        if let Some(pid) = plugin_id
            && !self.is_preview_plugin_enabled(pid).await?
        {
            return Err(FedError::NotFound("Preview plugin is disabled".into()));
        }
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM threads t JOIN users u ON u.site_id=t.site_id
             WHERE t.site_id=$1 AND t.home_site=$2 AND t.thread_id=$3 AND t.status='open'
               AND u.id=$4 AND u.archived=0 AND u.retired=0)",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(user_id.hyphenated().to_string())
        .fetch_one(self.db.pool())
        .await?;
        if !active {
            return Err(FedError::Forbidden(
                "Open thread and workspace write access required".into(),
            ));
        }
        let actor = Actor {
            address: Address::from_str(actor_address)?,
            is_human: true,
            user_id: Some(user_id),
        };
        if !self
            .get_actor_thread_role_pool(thread, &actor)
            .await?
            .is_some_and(|(_, r)| r.can_talk())
        {
            return Err(FedError::Forbidden(
                "Open thread and workspace write access required".into(),
            ));
        }
        Ok(())
    }
}

async fn check_access(
    engine: &FederationEngine,
    actor: &Actor,
    thread: &ThreadRef,
) -> FedResult<()> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Open thread and workspace write access required".into(),
        ));
    }
    let Some(user_id) = actor.user_id else {
        return Err(FedError::Forbidden(
            "Open thread and workspace write access required".into(),
        ));
    };
    engine
        .check_preview_access_from_db(user_id, &actor.address.as_canonical(), thread, None)
        .await
}

pub(super) fn permits_studio_mutation(
    studio_origin: &str,
    headers: &axum::http::HeaderMap,
) -> bool {
    // Preview applications run on sibling origins. SameSite cookies alone
    // cannot distinguish browser writes originating in those applications.
    headers
        .get("sec-fetch-site")
        .is_none_or(|site| site == "same-origin")
        && headers
            .get("origin")
            .is_none_or(|origin| origin == studio_origin)
}

pub(super) fn routes() -> Router<FederationEngine> {
    Router::new()
        .route("/api/v1/studio/previews", get(catalog))
        .route("/api/v1/threads/{thread}/previews/files", get(files))
        .route("/api/v1/studio/previews/{plugin}", put(configure))
        .route("/api/v1/threads/{thread}/previews", get(list).post(start))
        .route("/api/v1/threads/{thread}/previews/{id}", delete(stop))
        .route(
            "/api/v1/threads/{thread}/previews/{id}/ticket",
            post(ticket),
        )
        .layer(DefaultBodyLimit::max(32768))
}

async fn catalog(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let admin = engine.is_site_admin_async(&actor).await?;
    if let Some(ws_rpc) = &engine.workspace_rpc {
        let remote = ws_rpc.preview_catalog().await?;
        let installed = remote
            .get("installed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !installed {
            return Ok(Json(json!({"installed": false, "plugins": []})));
        }
        let mut rows = Vec::new();
        if let Some(manifests) = remote.get("manifests").and_then(Value::as_array) {
            for manifest in manifests {
                if let Some(id) = manifest.get("id").and_then(Value::as_str) {
                    let enabled = engine.is_preview_plugin_enabled(id).await?;
                    if enabled || admin {
                        rows.push(json!({"manifest": manifest, "enabled": enabled}));
                    }
                }
            }
        }
        return Ok(Json(json!({"installed": true, "plugins": rows})));
    }
    Ok(Json(json!({"installed": false, "plugins": []})))
}

#[derive(Deserialize)]
struct Enable {
    enabled: bool,
}

async fn configure(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(id): Route<String>,
    Json(req): Json<Enable>,
) -> FedResult<Json<Value>> {
    if !actor.is_human || !engine.is_site_admin_async(&actor).await? {
        return Err(FedError::Forbidden("Site administrator required".into()));
    }
    if let Some(ws_rpc) = &engine.workspace_rpc {
        let remote = ws_rpc.preview_catalog().await?;
        let exists = remote
            .get("manifests")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|m| m.get("id").and_then(Value::as_str) == Some(&id))
            });
        if !exists {
            return Err(missing());
        }
    } else {
        return Err(missing());
    }
    engine.set_preview_plugin_enabled(&id, req.enabled).await?;
    Ok(Json(json!({"enabled": req.enabled})))
}

fn missing() -> FedError {
    FedError::NotFound("Preview unavailable".into())
}

async fn files(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(route): Route<String>,
) -> FedResult<Json<Vec<String>>> {
    if engine.workspace_rpc.is_none() {
        return Err(FedError::NotFound("Preview service disabled".into()));
    }
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let workspace = engine.ensure_workspace_initialized(&thread).await?;
    Ok(Json(
        engine
            .workspace
            .list_paths(workspace.hyphenated().to_string())
            .await?,
    ))
}

async fn list(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(route): Route<String>,
) -> FedResult<Json<Value>> {
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let workspace = engine.ensure_workspace_initialized(&thread).await?;
    let user_id = actor
        .user_id
        .ok_or_else(|| FedError::Forbidden("Human user required".into()))?;
    if let Some(ws_rpc) = &engine.workspace_rpc {
        let res = ws_rpc.preview_list_instances(workspace, user_id).await?;
        let active = res.get("active").cloned().unwrap_or_else(|| json!([]));
        return Ok(Json(json!({
            "workspace": workspace,
            "site": engine.site_id(),
            "user": actor.user_id,
            "active": active,
        })));
    }
    Err(FedError::NotFound("Preview service disabled".into()))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Launch {
    plugin: String,
    name: String,
    inputs: BTreeMap<String, Value>,
}

async fn start(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(route): Route<String>,
    Json(req): Json<Launch>,
) -> FedResult<Json<Value>> {
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    if !engine.is_preview_plugin_enabled(&req.plugin).await? {
        return Err(missing());
    }
    let user_id = actor
        .user_id
        .ok_or_else(|| FedError::Forbidden("Human user required".into()))?;
    let workspace = engine.ensure_workspace_initialized(&thread).await?;

    if let Some(ws_rpc) = &engine.workspace_rpc {
        let res = ws_rpc
            .preview_start(InternalPreviewStartReq {
                actor_address: actor.address.as_canonical(),
                user_id,
                thread: thread.clone(),
                workspace_id: workspace,
                plugin: req.plugin.clone(),
                name: req.name,
                inputs: req.inputs,
            })
            .await?;
        let id = res
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        if check_access(&engine, &actor, &thread).await.is_err()
            || !engine.is_preview_plugin_enabled(&req.plugin).await?
        {
            let _ = ws_rpc
                .preview_stop(InternalPreviewInstanceOpReq {
                    instance_id: id,
                    user_id,
                    thread,
                })
                .await;
            return Err(missing());
        }
        return Ok(Json(res));
    }
    Err(FedError::NotFound("Preview service disabled".into()))
}

async fn stop(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route((route, id)): Route<(String, String)>,
) -> FedResult<Json<Value>> {
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let user_id = actor
        .user_id
        .ok_or_else(|| FedError::Forbidden("Human user required".into()))?;
    if let Some(ws_rpc) = &engine.workspace_rpc {
        let res = ws_rpc
            .preview_stop(InternalPreviewInstanceOpReq {
                instance_id: id,
                user_id,
                thread,
            })
            .await?;
        return Ok(Json(res));
    }
    Err(FedError::NotFound("Preview service disabled".into()))
}

async fn ticket(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route((route, id)): Route<(String, String)>,
    Json(_): Json<Value>,
) -> FedResult<Json<Value>> {
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let user_id = actor
        .user_id
        .ok_or_else(|| FedError::Forbidden("Human user required".into()))?;
    if let Some(ws_rpc) = &engine.workspace_rpc {
        let res = ws_rpc
            .preview_ticket(InternalPreviewInstanceOpReq {
                instance_id: id,
                user_id,
                thread,
            })
            .await?;
        return Ok(Json(res));
    }
    Err(FedError::NotFound("Preview service disabled".into()))
}

#[cfg(test)]
mod tests;
