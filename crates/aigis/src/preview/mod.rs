//! Local, administrator-installed preview plugins. No workspace or launch inputs
//! are published, persisted in the site database, or sent to a worker.
//!
//! `aigis` owns `PreviewManager` and serves the
//! preview gateway on the unified Aigis ingress listener (`site.aigis.listen_addr`),
//! while Core owns plugin enablement in `site.db` and human lifecycle routes.

mod gateway;
mod plugin;

use axum::{
    Router,
    extract::{DefaultBodyLimit, State},
    routing::post,
};
use chobits_config::WorkspacePreviewConfig;
use chobits_protocol::{
    internal_rpc::{InternalCoreCallbackClient, PreviewAccessReq, PreviewTicketConsumeReq},
    service_boundaries::BoxFuture,
    types::{Actor, Address, FedError, FedResult, ThreadRef},
};
use plugin::{Installation, Plugin, Process};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::watch;
use uuid::Uuid;

pub use gateway::PreviewAccessChecker;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    domain: String,
    studio_origin: String,
    plugins: Vec<Installation>,
}

pub struct PreviewManager {
    domain: String,
    studio_origin: String,
    plugins: BTreeMap<String, Plugin>,
    workspaces_dir: PathBuf,
    runtime: Mutex<Runtime>,
    capacity: tokio::sync::Semaphore,
}

#[derive(Default)]
struct Runtime {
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

/// Core-backed preview access checker using internal loopback mTLS callbacks (`aigis`).
#[derive(Clone)]
pub struct RemotePreviewAccessChecker {
    core: InternalCoreCallbackClient,
    shutting_down: Arc<AtomicBool>,
}

impl RemotePreviewAccessChecker {
    pub fn new(core: InternalCoreCallbackClient, shutting_down: Arc<AtomicBool>) -> Self {
        Self {
            core,
            shutting_down,
        }
    }
}

impl PreviewAccessChecker for RemotePreviewAccessChecker {
    fn check_access<'a>(
        &'a self,
        actor: &'a Actor,
        thread: &'a ThreadRef,
        plugin_id: Option<&'a str>,
    ) -> BoxFuture<'a, FedResult<()>> {
        Box::pin(async move {
            let user_id = actor
                .user_id
                .ok_or_else(|| FedError::Forbidden("Human user required for preview".into()))?;
            let allowed = self
                .core
                .preview_access(PreviewAccessReq {
                    user_id,
                    actor_address: actor.address.as_canonical(),
                    home_site: thread.home_site.clone(),
                    thread_id: thread.thread_id.clone(),
                    plugin_id: plugin_id.map(str::to_owned),
                })
                .await?;
            if allowed {
                Ok(())
            } else {
                Err(FedError::Forbidden(
                    "Open thread, enabled plugin, and workspace write access required".into(),
                ))
            }
        })
    }

    fn consume_ticket<'a>(
        &'a self,
        instance_id: &'a str,
        ticket: &'a str,
        actor: &'a Actor,
        thread: &'a ThreadRef,
        plugin_id: &'a str,
    ) -> BoxFuture<'a, FedResult<()>> {
        Box::pin(async move {
            let user_id = actor
                .user_id
                .ok_or_else(|| FedError::Forbidden("Human user required for preview".into()))?;
            let allowed = self
                .core
                .consume_preview_ticket(PreviewTicketConsumeReq {
                    instance_id: instance_id.to_owned(),
                    ticket: ticket.to_owned(),
                    user_id,
                    actor_address: actor.address.as_canonical(),
                    home_site: thread.home_site.clone(),
                    thread_id: thread.thread_id.clone(),
                    plugin_id: plugin_id.to_owned(),
                })
                .await?;
            if allowed {
                Ok(())
            } else {
                Err(FedError::Forbidden(
                    "Preview ticket authorization denied".into(),
                ))
            }
        })
    }

    fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }
}

impl PreviewManager {
    pub fn load(state: &Path) -> anyhow::Result<Option<Arc<Self>>> {
        Self::load_with_workspaces_dir(state, state.join("workspaces"))
    }

    pub fn load_with_workspaces_dir(
        state: &Path,
        workspaces_dir: PathBuf,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        let Some(path) = std::env::var_os("CHOBITS_PREVIEW_CONFIG") else {
            return Ok(None);
        };
        let config: Config = serde_json::from_slice(&std::fs::read(path)?)?;
        Self::new(config, Some(state))
            .map(|m| Some(Arc::new(m.with_workspaces_dir(workspaces_dir))))
    }

    /// Build a `PreviewManager` from `site.aigis.preview` configuration (no standalone port).
    pub fn from_workspace_config(
        preview_cfg: &WorkspacePreviewConfig,
        state: Option<&Path>,
        workspaces_dir: PathBuf,
    ) -> anyhow::Result<Option<Arc<Self>>> {
        let Some(domain) = preview_cfg.domain.clone() else {
            return Ok(None);
        };
        let studio_origin = preview_cfg.studio_origin.clone().ok_or_else(|| {
            anyhow::anyhow!("site.aigis.preview.studio_origin is required when domain is set")
        })?;
        let plugins: Vec<Installation> = preview_cfg
            .plugins
            .clone()
            .unwrap_or_default()
            .into_iter()
            .map(|p| Installation {
                directory: PathBuf::from(p.directory),
                assets: p.assets.map(PathBuf::from),
                bin: p.bin.map(PathBuf::from),
            })
            .collect();
        let manager = Self::new(
            Config {
                domain,
                studio_origin,
                plugins,
            },
            state,
        )?;
        Ok(Some(Arc::new(manager.with_workspaces_dir(workspaces_dir))))
    }

    pub fn domain(&self) -> &str {
        &self.domain
    }

    pub fn studio_origin(&self) -> &str {
        &self.studio_origin
    }

    pub fn with_workspaces_dir(mut self, workspaces_dir: PathBuf) -> Self {
        self.workspaces_dir = workspaces_dir;
        self
    }

    pub fn workspaces_dir(&self) -> &Path {
        &self.workspaces_dir
    }

    fn new(config: Config, state: Option<&Path>) -> anyhow::Result<Self> {
        let origin: axum::http::Uri = config.studio_origin.parse()?;
        anyhow::ensure!(
            origin.scheme_str() == Some("https")
                && origin
                    .authority()
                    .is_some_and(|a| format!("https://{a}") == config.studio_origin)
                && !config.domain.is_empty()
                && config.domain.split('.').all(|s| !s.is_empty()
                    && s.bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))
                && !origin
                    .host()
                    .unwrap_or_default()
                    .ends_with(&format!(".{}", config.domain)),
            "Previews require a separate DNS suffix and HTTPS Studio origin"
        );
        let mut plugins = BTreeMap::new();
        for installation in config.plugins {
            let plugin = Plugin::load(installation)?;
            anyhow::ensure!(
                plugins.insert(plugin.manifest.id.clone(), plugin).is_none(),
                "Duplicate preview plugin"
            );
        }
        Ok(Self {
            domain: config.domain,
            studio_origin: config.studio_origin,
            plugins,
            workspaces_dir: state
                .map(|s| s.join("workspaces"))
                .unwrap_or_else(|| PathBuf::from("/var/lib/chobits/workspaces")),
            runtime: Mutex::default(),
            capacity: tokio::sync::Semaphore::new(8),
        })
    }

    pub fn installed_manifests_json(&self) -> Vec<Value> {
        self.plugins
            .values()
            .filter_map(|p| serde_json::to_value(&p.manifest).ok())
            .collect()
    }

    pub fn list_active_for_owner(&self, workspace: Uuid, user_id: Uuid) -> Vec<Value> {
        let state = self.runtime.lock().unwrap();
        state
            .instances
            .iter()
            .filter(|(_, i)| i.workspace == workspace && i.actor.user_id == Some(user_id))
            .map(|(id, i)| json!({ "id": id, "plugin": i.plugin, "name": i.name }))
            .collect()
    }

    pub async fn launch_instance_unchecked(
        &self,
        actor_address: String,
        user_id: Uuid,
        thread: ThreadRef,
        workspace: Uuid,
        plugin_id: String,
        name: String,
        inputs: BTreeMap<String, Value>,
    ) -> FedResult<String> {
        let plugin = self.plugins.get(&plugin_id).ok_or_else(missing)?;
        if name.trim().is_empty() || name.len() > 160 {
            return Err(FedError::BadRequest("Invalid preview name".into()));
        }
        let _permit = self
            .capacity
            .try_acquire()
            .map_err(|_| FedError::Unavailable("Preview launch limit reached".into()))?;
        {
            let state = self.runtime.lock().unwrap();
            if state.instances.len() >= 16 {
                return Err(FedError::Unavailable("Site preview limit reached".into()));
            }
        }
        let root = self
            .workspaces_dir()
            .join(workspace.hyphenated().to_string());
        let validated_inputs = plugin.inputs(&root, inputs)?;
        let id = Uuid::new_v4().simple().to_string();
        let mut process = plugin
            .spawn(&root, &self.origin(&id), validated_inputs)
            .map_err(|e| {
                tracing::warn!(error = %e, plugin = %plugin_id, "Failed to spawn preview sandbox");
                FedError::Unavailable("Could not start preview sandbox on this site.".into())
            })?;
        let fragment = tokio::time::timeout(Duration::from_secs(45), process.ready())
            .await
            .map_err(|_| {
                FedError::Unavailable("Preview did not listen on port 4173 within 45 seconds".into())
            })?
            .map_err(|_| {
                FedError::Unavailable(
                    "Preview exited during startup. Check the command, installed tools and workspace dependencies.".into(),
                )
            })?;
        let actor = Actor {
            address: Address::from_str(&actor_address)?,
            is_human: true,
            user_id: Some(user_id),
        };
        let mut state = self.runtime.lock().unwrap();
        if state.instances.len() >= 16 {
            return Err(FedError::Unavailable("Site preview limit reached".into()));
        }
        state.instances.insert(
            id.clone(),
            Instance {
                actor,
                thread,
                workspace,
                plugin: plugin_id,
                name,
                process,
                fragment,
                tickets: BTreeMap::new(),
                cookie: Uuid::new_v4().to_string(),
                accessed: Instant::now(),
                cancel: watch::channel(()).0,
            },
        );
        Ok(id)
    }

    pub fn stop_instance_for_owner(
        &self,
        id: &str,
        user_id: Uuid,
        thread: &ThreadRef,
    ) -> FedResult<()> {
        let mut state = self.runtime.lock().unwrap();
        if !state
            .instances
            .get(id)
            .is_some_and(|i| i.thread == *thread && i.actor.user_id == Some(user_id))
        {
            return Err(missing());
        }
        state.instances.remove(id);
        Ok(())
    }

    pub fn mint_ticket_for_owner(
        &self,
        id: &str,
        user_id: Uuid,
        thread: &ThreadRef,
    ) -> FedResult<(String, String)> {
        let mut state = self.runtime.lock().unwrap();
        let instance = state.instances.get_mut(id).ok_or_else(missing)?;
        if instance.thread != *thread || instance.actor.user_id != Some(user_id) {
            return Err(missing());
        }
        let token = Uuid::new_v4().to_string();
        instance
            .tickets
            .retain(|_, at| at.elapsed() < Duration::from_secs(30));
        if instance.tickets.len() >= 16 {
            return Err(FedError::Unavailable("Too many open requests".into()));
        }
        instance.tickets.insert(token.clone(), Instant::now());
        Ok((self.origin(id), token))
    }

    /// Immediately terminate running preview instances matching any provided filter,
    /// closing upgraded WebSockets via `cancel` drop.
    pub fn revoke_matching(
        &self,
        plugin_id: Option<&str>,
        thread: Option<&ThreadRef>,
        user_id: Option<Uuid>,
    ) {
        let mut state = self.runtime.lock().unwrap();
        state.instances.retain(|_, inst| {
            if let Some(pid) = plugin_id
                && inst.plugin == pid
            {
                return false;
            }
            if let Some(t) = thread
                && inst.thread == *t
            {
                return false;
            }
            if let Some(uid) = user_id
                && inst.actor.user_id == Some(uid)
            {
                return false;
            }
            true
        });
    }

    fn origin(&self, id: &str) -> String {
        format!("https://{id}.{}", self.domain)
    }

    fn sweep(&self) -> Vec<(String, Actor, ThreadRef, String)> {
        let mut state = self.runtime.lock().unwrap();
        state.instances.retain(|_, i| {
            i.accessed.elapsed() < Duration::from_secs(1800)
                && matches!(i.process.child.try_wait(), Ok(None))
        });
        state
            .instances
            .iter()
            .map(|(id, i)| {
                (
                    id.clone(),
                    i.actor.clone(),
                    i.thread.clone(),
                    i.plugin.clone(),
                )
            })
            .collect()
    }
}
fn missing() -> FedError {
    FedError::NotFound("Preview unavailable".into())
}

#[cfg(test)]
mod tests;
