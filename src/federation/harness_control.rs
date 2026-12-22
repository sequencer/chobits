//! Worker-pulled local control channel. Only configuration is durable. Each
//! login belongs to one human, one harness, and one private worker incarnation.
use super::FederationEngine;
use super::agent_config::{AgentDefaults, WorkerDefaults, valid_selector};
use super::types::{Actor, FedError, FedResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;
use zeroize::Zeroizing;

const LIVE: Duration = Duration::from_secs(30);
const LOGIN_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(super) enum Kind {
    Codex,
    Agy,
    Claude,
    Meka,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Agy => "agy",
            Self::Claude => "claude",
            Self::Meka => "meka",
        }
    }

    fn accepts(self, link: &str) -> bool {
        if link.len() > 8192 || link.contains(['\\', '\r', '\n']) {
            return false;
        }
        let Ok(url) = reqwest::Url::parse(link) else {
            return false;
        };
        if url.scheme() != "https"
            || url.port().is_some()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return false;
        }
        matches!(
            (
                self,
                url.host_str().unwrap_or(""),
                url.path().trim_end_matches('/')
            ),
            (
                Self::Agy,
                "accounts.google.com",
                "/o/oauth2/auth" | "/o/oauth2/v2/auth"
            ) | (
                Self::Claude,
                "claude.ai" | "console.anthropic.com" | "platform.claude.com" | "auth.claude.com",
                "/oauth/authorize"
            ) | (Self::Codex, "auth.openai.com", "/codex/device" | "/device")
                | (Self::Codex, "chatgpt.com", "/codex/device")
        )
    }
}

fn invalid() -> FedError {
    FedError::BadRequest("Invalid harness settings or action".into())
}
fn valid_name(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && !s.starts_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-:/@+".contains(&b))
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Settings {
    paused: bool,
    model: Option<String>,
    effort: Option<String>,
    permission_cap: Option<String>,
    concurrency: Option<u16>,
    warm_sessions: Option<u16>,
    idle_seconds: Option<u32>,
    // Profile is a Meka session profile. The credential is an alias, never a token.
    profile: Option<String>,
    credential: Option<String>,
    agy_agent: Option<String>,
}

impl Settings {
    fn validate(&self, kind: Kind, aliases: &[String]) -> FedResult<()> {
        let levels = super::agent_config::effort_levels(kind.name());
        let bad_effort = self.effort.as_deref().is_some_and(|s| !levels.contains(&s));
        if bad_effort
            || self.model.as_deref().is_some_and(|s| !valid_name(s))
            || self
                .permission_cap
                .as_deref()
                .is_some_and(|s| !matches!(s, "read-only" | "workspace-write" | "full-access"))
            || self.concurrency.is_some_and(|n| !(1..=64).contains(&n))
            || self.warm_sessions.is_some_and(|n| n > 128)
            || self.idle_seconds.is_some_and(|n| !(1..=86400).contains(&n))
            || (!matches!(kind, Kind::Claude | Kind::Codex)
                && (self.warm_sessions.is_some() || self.idle_seconds.is_some()))
            || self
                .profile
                .as_deref()
                .is_some_and(|s| kind != Kind::Meka || !valid_name(s))
            || self
                .credential
                .as_ref()
                .is_some_and(|s| kind != Kind::Meka || !aliases.contains(s))
            || self
                .agy_agent
                .as_deref()
                .is_some_and(|s| kind != Kind::Agy || !valid_name(s))
        {
            return Err(invalid());
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Auth {
    Ready,
    SignedOut,
    Error,
    Environment,
    Anonymous,
    MissingCredential,
}
#[derive(Deserialize, Serialize, Clone, Copy, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Queued,
    Starting,
    Waiting,
    Submitted,
    Done,
    Failed,
    Expired,
}
impl Phase {
    fn terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Expired)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Progress {
    id: Uuid,
    phase: Phase,
    url: Option<String>,
    device_code: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Defaults {
    concurrency: u32,
    warm_sessions: u32,
    idle_seconds: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Pulse {
    harness: String,
    worker: String,
    instance: Uuid,
    kind: Kind,
    active: u32,
    auth: Auth,
    applied: Option<i64>,
    defaults: Option<Defaults>,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    profiles: Vec<String>,
    #[serde(default)]
    projects: Vec<String>,
    progress: Option<Progress>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Action {
    Save { revision: i64, settings: Settings },
    Login,
    Console,
    Logout,
    Refresh,
    Cancel { id: Uuid },
    Submit { id: Uuid, code: String },
}

struct Job {
    id: Uuid,
    owner: String,
    op: &'static str,
    expires: Instant,
    phase: Phase,
    url: Option<String>,
    device_code: Option<String>,
    input: Option<Zeroizing<String>>,
}

impl Job {
    fn clear(&mut self, phase: Phase) {
        self.phase = phase;
        self.url = None;
        self.device_code = None;
        self.input = None;
    }

    fn update(&mut self, kind: Kind, p: Progress) -> FedResult<()> {
        if self.id != p.id || self.phase.terminal() {
            return Ok(());
        }
        match p.phase {
            Phase::Waiting
                if self.phase != Phase::Submitted && matches!(self.op, "login" | "console") =>
            {
                if !p.url.as_deref().is_some_and(|url| kind.accepts(url))
                    || match (&p.device_code, kind) {
                        (Some(code), Kind::Codex) => {
                            !(6..=24).contains(&code.len())
                                || !code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
                        }
                        (None, Kind::Codex) | (Some(_), _) => true,
                        _ => false,
                    }
                {
                    return Err(invalid());
                }
                self.phase = Phase::Waiting;
                self.url = p.url;
                self.device_code = p.device_code;
            }
            Phase::Starting if self.phase == Phase::Queued => self.phase = Phase::Starting,
            phase if phase.terminal() => self.clear(phase),
            _ => {}
        }
        Ok(())
    }
}

struct Entry {
    last: Instant,
    pulse: Pulse,
    job: Option<Job>,
    settings: Settings,
    revision: i64,
}

impl Entry {
    fn expired(&self) -> bool {
        self.last.elapsed() > LIVE
    }
    fn busy(&self) -> bool {
        self.job.as_ref().is_some_and(|j| !j.phase.terminal())
    }
    fn view(&self, actor: &Actor) -> Value {
        let p = &self.pulse;
        let job = self.job.as_ref().filter(|j| j.owner == actor.address.as_canonical()).map(|j| {
            json!({"id": j.id, "op": j.op, "phase": j.phase, "url": j.url, "deviceCode": j.device_code})
        });
        json!({"harness": p.harness, "kind": p.kind, "worker": p.worker, "active": p.active,
           "online": !self.expired(), "auth": p.auth, "applied": p.applied, "aliases": p.aliases, "defaults":p.defaults,
           "job": job, "busy": self.busy(), "settings": self.settings, "revision": self.revision})
    }
}

#[derive(Default)]
pub(super) struct Registry(BTreeMap<String, Entry>);

impl Registry {
    pub(super) fn agent_defaults(&self) -> WorkerDefaults {
        self.0
            .iter()
            .map(|(name, e)| {
                let s = &e.settings;
                let p = &e.pulse;
                (
                    name.clone(),
                    AgentDefaults {
                        kind: p.kind.name().into(),
                        model: s.model.clone(),
                        effort: s.effort.clone(),
                        permission_cap: s.permission_cap.clone(),
                        agy_agent: s.agy_agent.clone(),
                        profile: s.profile.clone(),
                        profiles: p.profiles.clone(),
                        projects: p.projects.clone(),
                    },
                )
            })
            .collect()
    }

    pub(super) fn prune(&mut self) {
        self.0.retain(|_, e| {
            if e.expired() {
                e.job = None;
            }
            if let Some(j) = &mut e.job
                && j.expires <= Instant::now()
                && !j.phase.terminal()
            {
                j.clear(Phase::Expired);
            }
            e.last.elapsed() < Duration::from_secs(3600)
        });
    }
}

impl FederationEngine {
    pub(super) async fn harness_pulse(&self, mut p: Pulse) -> FedResult<Value> {
        if matches!(p.harness.as_str(), "." | "..")
            || !valid_name(&p.harness)
            || !valid_name(&p.worker)
            || p.aliases.len() > 64
            || p.aliases.iter().any(|a| !valid_name(a))
            || p.profiles.len() + p.projects.len() > 64
            || p.profiles
                .iter()
                .chain(&p.projects)
                .any(|s| !valid_selector(s))
            || (p.kind != Kind::Meka
                && !(p.aliases.is_empty() && p.profiles.is_empty() && p.projects.is_empty()))
        {
            return Err(invalid());
        }
        let mut r = self.harnesses.lock().await;
        r.prune();
        let key = p.harness.clone();
        let progress = p.progress.take();
        if let Some(e) = r.0.get_mut(&key)
            && !e.expired()
        {
            if e.pulse.instance != p.instance
                || e.pulse.kind != p.kind
                || e.pulse.worker != p.worker
            {
                return Err(FedError::conflict("Harness already registered"));
            }
            if let (Some(job), Some(progress)) = (&mut e.job, progress) {
                job.update(p.kind, progress)?;
            }
            e.pulse = p;
            e.last = Instant::now();
        } else {
            let row: Option<(i64,String)> = sqlx::query_as(
                "SELECT revision,settings FROM studio_harness_settings WHERE site_id=? AND harness=? AND kind=?")
                .bind(self.site_id()).bind(&key).bind(p.kind.name()).fetch_optional(self.db.pool()).await?;
            let (revision, settings) = match row {
                Some((rev, s)) => (rev, serde_json::from_str(&s).map_err(anyhow::Error::from)?),
                None => (0, Settings::default()),
            };
            r.0.insert(
                key.clone(),
                Entry {
                    pulse: p,
                    last: Instant::now(),
                    job: None,
                    revision,
                    settings,
                },
            );
        }
        let e = r.0.get_mut(&key).unwrap();
        let command = e.job.as_mut().filter(|j| !j.phase.terminal()).map(|j| {
            // At most one delivery of a pasted authorization code. On transport
            // loss the user cancels and starts a fresh challenge.
            let input = j.input.take();
            json!({"id": j.id, "op": j.op, "code": input.as_deref()})
        });
        Ok(json!({"revision":e.revision, "settings":e.settings, "command":command}))
    }

    pub(super) async fn harness_list(&self, actor: &Actor) -> Value {
        let mut r = self.harnesses.lock().await;
        r.prune();
        json!({"items": r.0.values().map(|e| e.view(actor)).collect::<Vec<_>>()})
    }

    pub(super) async fn harness_action(
        &self,
        actor: &Actor,
        harness: &str,
        action: Action,
    ) -> FedResult<Value> {
        let mut r = self.harnesses.lock().await;
        r.prune();
        let e =
            r.0.get_mut(harness)
                .ok_or_else(|| FedError::NotFound("Unknown harness".into()))?;
        let owner = actor.address.as_canonical();
        if e.expired() {
            return Err(FedError::Unavailable("Worker is offline".into()));
        }
        match action {
            Action::Cancel { id } | Action::Submit { id, .. } => {
                let job = e
                    .job
                    .as_mut()
                    .filter(|j| j.id == id && j.owner == owner && !j.phase.terminal())
                    .ok_or_else(|| FedError::conflict("Login no longer active"))?;
                if let Action::Submit { code, .. } = action {
                    let code = Zeroizing::new(code);
                    if job.phase != Phase::Waiting
                        || e.pulse.kind == Kind::Codex
                        || !(1..=2048).contains(&code.len())
                        || !code.bytes().all(|b| b.is_ascii_graphic())
                        || code.contains("://")
                    {
                        return Err(invalid());
                    }
                    job.clear(Phase::Submitted);
                    job.input = Some(code);
                } else {
                    e.job = None;
                }
            }
            _ if e.busy() => return Err(FedError::conflict("Another action is active")),
            Action::Save { revision, settings } => {
                if revision != e.revision {
                    return Err(FedError::conflict(
                        "Configuration changed. Reload before saving.",
                    ));
                }
                settings.validate(e.pulse.kind, &e.pulse.aliases)?;
                let raw = serde_json::to_string(&settings).map_err(anyhow::Error::from)?;
                let changes = sqlx::query("INSERT INTO studio_harness_settings (site_id,harness,kind,revision,settings,updated_by,updated_at)
                     VALUES (?,?,?,?,?,?,?) ON CONFLICT(site_id,harness,kind) DO UPDATE SET
                     revision=excluded.revision,settings=excluded.settings,updated_by=excluded.updated_by,updated_at=excluded.updated_at
                     WHERE studio_harness_settings.revision=?")
                    .bind(self.site_id()).bind(harness).bind(e.pulse.kind.name()).bind(revision+1)
                    .bind(raw).bind(&owner).bind(chrono::Utc::now().timestamp_millis()).bind(revision)
                    .execute(self.db.pool()).await?.rows_affected();
                if changes != 1 {
                    return Err(FedError::conflict("Stale revision"));
                }
                e.settings = settings;
                e.revision += 1;
            }
            _ => {
                let op = match action {
                    Action::Refresh => "refresh",
                    _ if e.pulse.kind == Kind::Meka => return Err(invalid()),
                    Action::Console if e.pulse.kind == Kind::Claude => "console",
                    Action::Login => "login",
                    Action::Logout => "logout",
                    _ => return Err(invalid()),
                };
                e.job = Some(Job {
                    id: Uuid::new_v4(),
                    owner,
                    op,
                    expires: Instant::now() + LOGIN_TTL,
                    phase: Phase::Queued,
                    url: None,
                    device_code: None,
                    input: None,
                });
            }
        }
        Ok(e.view(actor))
    }
}
