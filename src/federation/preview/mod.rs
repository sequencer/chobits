//! Local, administrator-installed preview plugins. No workspace or launch inputs
//! are published, persisted in the site database, or sent to a worker.
mod gateway;
mod plugin;
use super::{
    FederationEngine,
    types::{Actor, FedError, FedResult, ThreadRef},
};
use axum::{
    Extension, Json, Router,
    extract::{DefaultBodyLimit, Path as Route, State},
    routing::{delete, get, post, put},
};
use plugin::{Installation, Plugin, Process};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    listen_addr: SocketAddr,
    domain: String,
    studio_origin: String,
    plugins: Vec<Installation>,
}

pub struct PreviewManager {
    pub listen_addr: SocketAddr,
    domain: String,
    studio_origin: String,
    plugins: BTreeMap<String, Plugin>,
    enabled_path: PathBuf,
    runtime: Mutex<Runtime>,
    capacity: tokio::sync::Semaphore,
}

#[derive(Default)]
struct Runtime {
    enabled: BTreeSet<String>,
    instances: BTreeMap<String, Instance>,
}

struct Instance {
    actor: Actor,
    thread: ThreadRef,
    workspace: Uuid,
    plugin: String,
    name: String,
    process: Process,
    fragment: String,
    tickets: BTreeMap<String, Instant>,
    cookie: String,
    accessed: Instant,
    // Dropping the sender also cancels upgraded connections.
    cancel: watch::Sender<()>,
}

impl PreviewManager {
    pub fn load(state: &Path) -> anyhow::Result<Option<Arc<Self>>> {
        let Some(path) = std::env::var_os("CHOBITS_PREVIEW_CONFIG") else {
            return Ok(None);
        };
        let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
        Self::new(config, state).map(|m| Some(Arc::new(m)))
    }

    fn new(config: Config, state: &Path) -> anyhow::Result<Self> {
        let origin: axum::http::Uri = config.studio_origin.parse()?;
        anyhow::ensure!(
            config.listen_addr.ip().is_loopback()
                && origin.scheme_str() == Some("https")
                && origin
                    .authority()
                    .is_some_and(|a| format!("https://{a}") == config.studio_origin)
                && config.domain.split('.').all(|s| !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
                && !origin
                    .host()
                    .unwrap_or_default()
                    .ends_with(&format!(".{}", config.domain)),
            "Previews require a loopback listener, separate DNS suffix and HTTPS Studio origin"
        );
        let mut plugins = BTreeMap::new();
        for installation in config.plugins {
            let plugin = Plugin::load(installation)?;
            anyhow::ensure!(
                plugins.insert(plugin.manifest.id.clone(), plugin).is_none(),
                "Duplicate preview plugin"
            );
        }
        let enabled_path = state.join("preview-enabled.json");
        let enabled = match std::fs::read(&enabled_path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(err) => return Err(err.into()),
        };
        Ok(Self {
            listen_addr: config.listen_addr,
            domain: config.domain,
            studio_origin: config.studio_origin,
            plugins,
            enabled_path,
            runtime: Mutex::new(Runtime {
                enabled,
                ..Default::default()
            }),
            capacity: tokio::sync::Semaphore::new(8),
        })
    }

    fn set_enabled(&self, id: &str, enabled: bool) -> anyhow::Result<()> {
        let mut state = self.runtime.lock().unwrap();
        let mut next = state.enabled.clone();
        if enabled {
            next.insert(id.to_owned());
        } else {
            next.remove(id);
        }
        let mut tmp = tempfile::NamedTempFile::new_in(self.enabled_path.parent().unwrap())?;
        serde_json::to_writer(&mut tmp, &next)?;
        tmp.persist(&self.enabled_path)?;
        state.enabled = next;
        if !enabled {
            state.instances.retain(|_, i| i.plugin != id);
        }
        Ok(())
    }

    pub(super) fn permits_studio_mutation(&self, headers: &axum::http::HeaderMap) -> bool {
        // Preview applications run on sibling origins. SameSite cookies alone
        // cannot distinguish browser writes originating in those applications.
        headers
            .get("sec-fetch-site")
            .is_none_or(|site| site == "same-origin")
            && headers
                .get("origin")
                .is_none_or(|origin| origin == self.studio_origin.as_str())
    }

    fn origin(&self, id: &str) -> String {
        format!("https://{id}.{}", self.domain)
    }

    fn sweep(&self) -> Vec<(String, Actor, ThreadRef)> {
        let mut state = self.runtime.lock().unwrap();
        state.instances.retain(|_, i| {
            i.accessed.elapsed() < Duration::from_secs(1800)
                && matches!(i.process.child.try_wait(), Ok(None))
        });
        state
            .instances
            .iter()
            .map(|(id, i)| (id.clone(), i.actor.clone(), i.thread.clone()))
            .collect()
    }
}

fn manager(engine: &FederationEngine) -> FedResult<&PreviewManager> {
    engine
        .previews
        .as_deref()
        .ok_or_else(|| FedError::NotFound("Preview service disabled".into()))
}

async fn check_access(
    engine: &FederationEngine,
    actor: &Actor,
    thread: &ThreadRef,
) -> FedResult<()> {
    let active: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM threads t JOIN users u ON u.site_id=t.site_id
         WHERE t.site_id=$1 AND t.home_site=$2 AND t.thread_id=$3 AND t.status='open'
           AND u.id=$4 AND u.archived=0 AND u.retired=0)",
    )
    .bind(engine.site_id())
    .bind(&thread.home_site)
    .bind(&thread.thread_id)
    .bind(actor.user_id.map(|v| v.to_string()))
    .fetch_one(engine.db.pool())
    .await?;
    if !active
        || !actor.is_human
        || !engine
            .get_actor_thread_role_pool(thread, actor)
            .await?
            .is_some_and(|(_, r)| r.can_talk())
    {
        return Err(FedError::Forbidden(
            "Open thread and workspace write access required".into(),
        ));
    }
    Ok(())
}

pub(super) fn routes() -> Router<FederationEngine> {
    Router::new()
        .route("/fed/v1/studio/previews", get(catalog))
        .route("/fed/v1/threads/{thread}/previews/files", get(files))
        .route("/fed/v1/studio/previews/{plugin}", put(configure))
        .route("/fed/v1/threads/{thread}/previews", get(list).post(start))
        .route("/fed/v1/threads/{thread}/previews/{id}", delete(stop))
        .route(
            "/fed/v1/threads/{thread}/previews/{id}/ticket",
            post(ticket),
        )
        .layer(DefaultBodyLimit::max(32768))
}

async fn catalog(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    let Some(m) = &engine.previews else {
        return Ok(Json(json!({"installed":false,"plugins":[]})));
    };
    let admin = engine.is_site_admin_async(&actor).await?;
    let state = m.runtime.lock().unwrap();
    let rows: Vec<_> = m
        .plugins
        .iter()
        .filter_map(|(id, p)| {
            let enabled = state.enabled.contains(id);
            (enabled || admin).then(|| json!({"manifest":p.manifest,"enabled":enabled}))
        })
        .collect();
    Ok(Json(json!({"installed":true,"plugins":rows})))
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
    let m = manager(&engine)?;
    if !m.plugins.contains_key(&id) {
        return Err(missing());
    }
    m.set_enabled(&id, req.enabled)
        .map_err(FedError::Internal)?;
    Ok(Json(json!({"enabled":req.enabled})))
}

fn missing() -> FedError {
    FedError::NotFound("Preview unavailable".into())
}

async fn files(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(route): Route<String>,
) -> FedResult<Json<Vec<String>>> {
    manager(&engine)?;
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let workspace = engine.ensure_workspace_initialized(&thread).await?;
    Ok(Json(
        super::workspace_fs::list_workspace_paths(
            &engine.config.effective_workspaces_dir(),
            &workspace.to_string(),
        )
        .await?,
    ))
}

async fn list(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route(route): Route<String>,
) -> FedResult<Json<Value>> {
    let m = manager(&engine)?;
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let workspace = engine.ensure_workspace_initialized(&thread).await?;
    let state = m.runtime.lock().unwrap();
    let active: Vec<_> = state
        .instances
        .iter()
        .filter(|(_, i)| i.workspace == workspace && i.actor.user_id == actor.user_id)
        .map(|(id, i)| json!({"id":id,"plugin":i.plugin,"name":i.name}))
        .collect();
    Ok(Json(
        json!({"workspace":workspace,"site":engine.site_id(),"user":actor.user_id,"active":active}),
    ))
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
    let m = manager(&engine)?;
    let (_, thread) = engine.resolve_thread_ref(&route).await?;
    check_access(&engine, &actor, &thread).await?;
    let plugin = m.plugins.get(&req.plugin).ok_or_else(missing)?;
    if req.name.trim().is_empty() || req.name.len() > 160 {
        return Err(FedError::BadRequest("Invalid preview name".into()));
    }
    let _permit = m
        .capacity
        .try_acquire()
        .map_err(|_| FedError::Unavailable("Preview launch limit reached".into()))?;
    {
        let state = m.runtime.lock().unwrap();
        if !state.enabled.contains(&req.plugin) {
            return Err(missing());
        }
        if state.instances.len() >= 16 {
            return Err(FedError::Unavailable("Site preview limit reached".into()));
        }
    }
    let workspace = engine.ensure_workspace_initialized(&thread).await?;
    let root = engine
        .config
        .effective_workspaces_dir()
        .join(workspace.to_string());
    let inputs = plugin.inputs(&root, req.inputs)?;
    let id = Uuid::new_v4().simple().to_string();
    let mut process = plugin
        .spawn(&root, &m.origin(&id), inputs)
        .map_err(FedError::Internal)?;
    let fragment = tokio::time::timeout(Duration::from_secs(45), process.ready()).await
        .map_err(|_| FedError::Unavailable("Preview did not listen on port 4173 within 45 seconds".into()))?
        .map_err(|_| FedError::Unavailable(
            "Preview exited during startup. Check the command, installed tools and workspace dependencies.".into()
        ))?;
    check_access(&engine, &actor, &thread).await?;
    let mut state = m.runtime.lock().unwrap();
    if !state.enabled.contains(&req.plugin) || state.instances.len() >= 16 {
        return Err(missing());
    }
    state.instances.insert(
        id.clone(),
        Instance {
            actor,
            thread,
            workspace,
            plugin: req.plugin,
            name: req.name,
            process,
            fragment,
            tickets: BTreeMap::new(),
            cookie: Uuid::new_v4().to_string(),
            accessed: Instant::now(),
            cancel: watch::channel(()).0,
        },
    );
    Ok(Json(json!({"id":id})))
}

async fn owned(engine: &FederationEngine, actor: &Actor, route: &str, id: &str) -> FedResult<()> {
    let (_, thread) = engine.resolve_thread_ref(route).await?;
    check_access(engine, actor, &thread).await?;
    let state = manager(engine)?.runtime.lock().unwrap();
    if !state
        .instances
        .get(id)
        .is_some_and(|i| i.thread == thread && i.actor.user_id == actor.user_id)
    {
        return Err(missing());
    }
    Ok(())
}

async fn stop(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route((route, id)): Route<(String, String)>,
) -> FedResult<Json<Value>> {
    owned(&engine, &actor, &route, &id).await?;
    manager(&engine)?
        .runtime
        .lock()
        .unwrap()
        .instances
        .remove(&id);
    Ok(Json(json!({"stopped":true})))
}

async fn ticket(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Route((route, id)): Route<(String, String)>,
    Json(_): Json<Value>,
) -> FedResult<Json<Value>> {
    owned(&engine, &actor, &route, &id).await?;
    let m = manager(&engine)?;
    let mut state = m.runtime.lock().unwrap();
    let instance = state.instances.get_mut(&id).ok_or_else(missing)?;
    let token = Uuid::new_v4().to_string();
    instance
        .tickets
        .retain(|_, at| at.elapsed() < Duration::from_secs(30));
    if instance.tickets.len() >= 16 {
        return Err(FedError::Unavailable("Too many open requests".into()));
    }
    instance.tickets.insert(token.clone(), Instant::now());
    Ok(Json(json!({"origin":m.origin(&id),"ticket":token})))
}

#[cfg(test)]
mod tests;
