//! Site-local per-thread Git repository registry, per-user clone history, and
//! brokered agent Git operations (`docs/server-spec.md` §7.1).
//!
//! Credentials stay strictly in Core (at rest) -> Aigis (ephemeral `RemoteGit` over internal mTLS).
//! Changing a repository's remote URL or escalating push access on another user's entry requires
//! binding the caller's own credential or switching to public (`none`) access.

use super::{
    EventAudience, FederationEngine,
    db::dt_to_ms,
    secrets::secret_aad,
    service_boundaries::{
        GitCredentials, ProbeRepositoryReq, WorkspaceGitCloneReq, WorkspaceGitFetchReq,
        WorkspaceGitPushReq,
    },
    types::{Actor, FedError, FedResult, ThreadRef},
    worker_api::AttemptTokenContext,
    workspace_fs::{
        derive_repo_dir_name, validate_git_ref, validate_git_repo_url, validate_repo_dir_name,
    },
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
};
use chrono::Utc;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};
use std::collections::HashSet;

const MAX_REPOS_PER_THREAD: usize = 32;
const MAX_HISTORY_PER_USER: i64 = 50;

fn default_true() -> bool {
    true
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Deserialize::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoAuth {
    #[default]
    None,
    Token,
    Password,
    SshKey,
}

impl RepoAuth {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Token => "token",
            Self::Password => "password",
            Self::SshKey => "sshKey",
        }
    }

    fn from_db(raw: &str) -> FedResult<Self> {
        match raw {
            "none" => Ok(Self::None),
            "token" => Ok(Self::Token),
            "password" => Ok(Self::Password),
            "sshKey" => Ok(Self::SshKey),
            other => Err(FedError::Internal(anyhow::anyhow!(
                "Invalid repository auth in database: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RepoAccessMode {
    #[default]
    ReadOnly,
    Push,
}

impl RepoAccessMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "readOnly",
            Self::Push => "push",
        }
    }

    fn from_db(raw: &str) -> FedResult<Self> {
        match raw {
            "readOnly" => Ok(Self::ReadOnly),
            "push" => Ok(Self::Push),
            other => Err(FedError::Internal(anyhow::anyhow!(
                "Invalid repository access_mode in database: '{other}'"
            ))),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadRepositoryInitReq {
    pub repo_url: String,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default = "default_true")]
    pub shallow: bool,
    #[serde(default)]
    pub auth: RepoAuth,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub secret_id: Option<String>,
    #[serde(default)]
    pub access_mode: RepoAccessMode,
    #[serde(default)]
    pub allow_force_push: bool,
    #[serde(default = "default_true")]
    pub auto_clone: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThreadRepositoryUpdateReq {
    #[serde(default)]
    pub repo_url: Option<String>,
    #[serde(default)]
    pub base_ref: Option<String>,
    #[serde(default)]
    pub shallow: Option<bool>,
    #[serde(default)]
    pub auth: Option<RepoAuth>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub secret_id: Option<Option<String>>,
    #[serde(default)]
    pub access_mode: Option<RepoAccessMode>,
    #[serde(default)]
    pub allow_force_push: Option<bool>,
    #[serde(default)]
    pub auto_clone: Option<bool>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TestGitRepoReq {
    pub repo_url: String,
    #[serde(default)]
    pub base_ref: String,
    #[serde(default)]
    pub auth: RepoAuth,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub secret_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteGitHistoryQuery {
    pub repo_url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteGitHistoryBody {
    pub repo_url: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FetchRepoHttpReq {
    #[serde(default)]
    pub unshallow: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGitCloneReq {
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub shallow: Option<bool>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGitFetchReq {
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub unshallow: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentGitPushReq {
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default, alias = "local_ref")]
    pub local_ref: Option<String>,
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ValidatedRepoSpec {
    pub dir_name: String,
    pub repo_url: String,
    pub base_ref: String,
    pub shallow: bool,
    pub auth: RepoAuth,
    pub username: String,
    pub secret_id: Option<String>,
    pub access_mode: RepoAccessMode,
    pub allow_force_push: bool,
    pub auto_clone: bool,
}

fn validate_auth_and_url(
    repo_url: &str,
    auth: RepoAuth,
    username: &str,
    secret_id: Option<&str>,
    access_mode: RepoAccessMode,
    allow_force_push: bool,
) -> FedResult<()> {
    let https = repo_url.starts_with("https://");
    let auth_valid = match auth {
        RepoAuth::None => secret_id.is_none() && username.is_empty(),
        RepoAuth::Token | RepoAuth::Password => {
            https
                && secret_id.is_some()
                && !username.is_empty()
                && !username.chars().any(char::is_control)
        }
        RepoAuth::SshKey => !https && secret_id.is_some() && username.is_empty(),
    };
    if !auth_valid {
        return Err(FedError::BadRequest(
            "Check the Git URL, authentication method, username and saved secret".into(),
        ));
    }
    if auth == RepoAuth::None && access_mode == RepoAccessMode::Push {
        return Err(FedError::BadRequest(
            "Push access requires an authenticated Git credential".into(),
        ));
    }
    if allow_force_push && access_mode != RepoAccessMode::Push {
        return Err(FedError::BadRequest(
            "Force-push can only be enabled when push access is allowed".into(),
        ));
    }
    Ok(())
}

impl ThreadRepositoryInitReq {
    pub(crate) fn validate_spec(&self) -> FedResult<ValidatedRepoSpec> {
        let repo_url = validate_git_repo_url(&self.repo_url)?;
        let dir_name = match self
            .dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(explicit) => validate_repo_dir_name(explicit)?,
            None => derive_repo_dir_name(&repo_url)?,
        };
        let base_ref = self.base_ref.trim().to_owned();
        if !base_ref.is_empty() {
            validate_git_ref(&base_ref)?;
        }
        let username = self.username.trim().to_owned();
        let secret_id = self
            .secret_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        validate_auth_and_url(
            &repo_url,
            self.auth,
            &username,
            secret_id.as_deref(),
            self.access_mode,
            self.allow_force_push,
        )?;
        Ok(ValidatedRepoSpec {
            dir_name,
            repo_url,
            base_ref,
            shallow: self.shallow,
            auth: self.auth,
            username,
            secret_id,
            access_mode: self.access_mode,
            allow_force_push: self.allow_force_push,
            auto_clone: self.auto_clone,
        })
    }
}

struct StoredThreadRepoRow {
    dir_name: String,
    repo_url: String,
    base_ref: String,
    resolved_ref: Option<String>,
    head_commit: Option<String>,
    shallow: bool,
    auth: RepoAuth,
    username: String,
    secret_id: Option<String>,
    owner_address: String,
    access_mode: RepoAccessMode,
    allow_force_push: bool,
    auto_clone: bool,
    clone_status: String,
    last_error: Option<String>,
    updated_at: i64,
}

impl StoredThreadRepoRow {
    fn from_row(r: &sqlx::sqlite::SqliteRow) -> FedResult<Self> {
        Ok(Self {
            dir_name: r.try_get("dir_name")?,
            repo_url: r.try_get("repo_url")?,
            base_ref: r.try_get("base_ref")?,
            resolved_ref: r.try_get("resolved_ref")?,
            head_commit: r.try_get("head_commit")?,
            shallow: r.try_get::<i64, _>("shallow")? != 0,
            auth: RepoAuth::from_db(r.try_get::<&str, _>("auth")?)?,
            username: r.try_get("username")?,
            secret_id: r.try_get("secret_id")?,
            owner_address: r.try_get("owner_address")?,
            access_mode: RepoAccessMode::from_db(r.try_get::<&str, _>("access_mode")?)?,
            allow_force_push: r.try_get::<i64, _>("allow_force_push")? != 0,
            auto_clone: r.try_get::<i64, _>("auto_clone")? != 0,
            clone_status: r.try_get("clone_status")?,
            last_error: r.try_get("last_error")?,
            updated_at: r.try_get("updated_at")?,
        })
    }
}

fn sanitize_clone_error(err: &FedError) -> String {
    let msg = err.to_string();
    let clean: String = msg
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(240)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "Git operation failed".into()
    } else {
        trimmed.to_owned()
    }
}

fn looks_like_git_url(raw: &str) -> bool {
    let t = raw.trim();
    t.contains("://") || t.contains(':')
}

impl FederationEngine {
    async fn decrypt_owner_git_secret(
        &self,
        auth: RepoAuth,
        username: &str,
        secret_id: Option<&str>,
        owner: &str,
    ) -> FedResult<GitCredentials> {
        if auth == RepoAuth::None {
            return Ok(GitCredentials::Anonymous);
        }
        let id = secret_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| FedError::Forbidden("Git credential unavailable".into()))?;
        let row = sqlx::query(
            "SELECT value_ciphertext_b64, nonce_b64 FROM user_secrets
             WHERE site_id = $1 AND LOWER(owner_address) = LOWER($2) AND id = $3",
        )
        .bind(self.site_id())
        .bind(owner)
        .bind(id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::Forbidden("Git credential unavailable to this owner".into()))?;
        let bytes = self
            .secrets_key
            .decrypt(
                row.try_get(0)?,
                row.try_get(1)?,
                &secret_aad(self.site_id(), id, owner),
            )
            .map_err(|_| FedError::Unavailable("Update the saved Git credential".into()))?;
        Ok(match auth {
            RepoAuth::SshKey => GitCredentials::Ssh { private_key: bytes },
            RepoAuth::Token | RepoAuth::Password => GitCredentials::Https {
                username: username.to_owned(),
                password: bytes,
            },
            RepoAuth::None => GitCredentials::Anonymous,
        })
    }

    /// Resolve a managed repository's credential for an active thread operation, enforcing
    /// live owner status and active thread membership. Never downgrades authenticated repos.
    async fn resolve_thread_repo_credential(
        &self,
        tref: &ThreadRef,
        row: &StoredThreadRepoRow,
    ) -> FedResult<GitCredentials> {
        if row.auth == RepoAuth::None {
            return Ok(GitCredentials::Anonymous);
        }
        let mut conn = self.db.pool().acquire().await?;
        let owner_active: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM users
                WHERE site_id = $1 AND LOWER(address) = LOWER($2)
                  AND archived = 0 AND retired = 0
             )",
        )
        .bind(self.site_id())
        .bind(&row.owner_address)
        .fetch_one(&mut *conn)
        .await?;
        if !owner_active {
            return Err(FedError::Forbidden(
                "Repository credential owner is no longer active".into(),
            ));
        }
        let has_access = self
            .owner_has_active_thread_access_tx(&mut conn, tref, &row.owner_address)
            .await?;
        if !has_access {
            return Err(FedError::Forbidden(
                "Repository credential owner no longer has access to this thread".into(),
            ));
        }
        drop(conn);
        self.decrypt_owner_git_secret(
            row.auth,
            &row.username,
            row.secret_id.as_deref(),
            &row.owner_address,
        )
        .await
    }

    /// Validate a list of thread repository init entries for `create_thread` before opening a DB tx.
    pub(crate) async fn validate_thread_repo_inits(
        &self,
        actor: &Actor,
        raw_repos: &[ThreadRepositoryInitReq],
    ) -> FedResult<Vec<ValidatedRepoSpec>> {
        if raw_repos.len() > MAX_REPOS_PER_THREAD {
            return Err(FedError::BadRequest(format!(
                "At most {MAX_REPOS_PER_THREAD} repositories can be registered per thread"
            )));
        }
        let owner = actor.address.as_canonical();
        let mut seen_dirs = HashSet::new();
        let mut out = Vec::with_capacity(raw_repos.len());
        for item in raw_repos {
            let spec = item.validate_spec()?;
            if !seen_dirs.insert(spec.dir_name.to_ascii_lowercase()) {
                return Err(FedError::conflict(format!(
                    "Duplicate repository directory '{}'",
                    spec.dir_name
                )));
            }
            if spec.auth != RepoAuth::None {
                if !actor.is_human {
                    return Err(FedError::Forbidden(
                        "Only authenticated humans may bind saved Git credentials".into(),
                    ));
                }
                let _ = self
                    .decrypt_owner_git_secret(
                        spec.auth,
                        &spec.username,
                        spec.secret_id.as_deref(),
                        &owner,
                    )
                    .await?;
            }
            out.push(spec);
        }
        Ok(out)
    }

    pub(crate) async fn insert_thread_repos_and_history_tx(
        &self,
        tx: &mut SqliteConnection,
        ws_id: &str,
        owner_address: &str,
        specs: &[ValidatedRepoSpec],
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(Utc::now());
        for spec in specs {
            sqlx::query(
                "INSERT INTO thread_repositories (
                    site_id, workspace_id, dir_name, repo_url, base_ref, shallow,
                    auth, username, secret_id, owner_address, access_mode,
                    allow_force_push, auto_clone, clone_status, created_at, updated_at
                 ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,'registered',$14,$14)",
            )
            .bind(self.site_id())
            .bind(ws_id)
            .bind(&spec.dir_name)
            .bind(&spec.repo_url)
            .bind(&spec.base_ref)
            .bind(if spec.shallow { 1i64 } else { 0i64 })
            .bind(spec.auth.as_str())
            .bind(&spec.username)
            .bind(spec.secret_id.as_deref())
            .bind(owner_address)
            .bind(spec.access_mode.as_str())
            .bind(if spec.allow_force_push { 1i64 } else { 0i64 })
            .bind(if spec.auto_clone { 1i64 } else { 0i64 })
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            self.upsert_user_git_history_tx(tx, owner_address, spec, now_ms)
                .await?;
        }
        Ok(())
    }

    async fn upsert_user_git_history_tx(
        &self,
        tx: &mut SqliteConnection,
        owner_address: &str,
        spec: &ValidatedRepoSpec,
        now_ms: i64,
    ) -> FedResult<()> {
        sqlx::query(
            "INSERT INTO user_git_clone_history (
                site_id, owner_address, repo_url, dir_name, base_ref, shallow,
                auth, username, secret_id, access_mode, allow_force_push, use_count, last_used_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,1,$12)
             ON CONFLICT(site_id, owner_address, repo_url) DO UPDATE SET
                dir_name = excluded.dir_name,
                base_ref = excluded.base_ref,
                shallow = excluded.shallow,
                auth = excluded.auth,
                username = excluded.username,
                secret_id = excluded.secret_id,
                access_mode = excluded.access_mode,
                allow_force_push = excluded.allow_force_push,
                use_count = user_git_clone_history.use_count + 1,
                last_used_at = excluded.last_used_at",
        )
        .bind(self.site_id())
        .bind(owner_address)
        .bind(&spec.repo_url)
        .bind(&spec.dir_name)
        .bind(&spec.base_ref)
        .bind(if spec.shallow { 1i64 } else { 0i64 })
        .bind(spec.auth.as_str())
        .bind(&spec.username)
        .bind(spec.secret_id.as_deref())
        .bind(spec.access_mode.as_str())
        .bind(if spec.allow_force_push { 1i64 } else { 0i64 })
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;

        // Trim older history entries beyond MAX_HISTORY_PER_USER.
        sqlx::query(
            "DELETE FROM user_git_clone_history
             WHERE site_id = $1 AND LOWER(owner_address) = LOWER($2) AND repo_url NOT IN (
                 SELECT repo_url FROM user_git_clone_history
                 WHERE site_id = $1 AND LOWER(owner_address) = LOWER($2)
                 ORDER BY last_used_at DESC
                 LIMIT $3
             )",
        )
        .bind(self.site_id())
        .bind(owner_address)
        .bind(MAX_HISTORY_PER_USER)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    fn workspace_repo_init_lock(&self, ws_id: &str) -> std::sync::Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .repo_init_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        map.entry(ws_id.to_owned())
            .or_insert_with(|| std::sync::Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Materialize any `auto_clone = 1 AND clone_status = 'registered'` repositories after the
    /// scratchpad workspace directory is published. Serializes concurrent callers per workspace
    /// so `claim_turn` waits for in-flight first-use auto-clones before launching an agent turn.
    pub(crate) async fn materialize_auto_clone_repositories(
        &self,
        tref: &ThreadRef,
        ws_id: &str,
    ) -> FedResult<()> {
        let pending_or_locked = {
            let lock_held = self
                .repo_init_locks
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(ws_id)
                .is_some_and(|l| l.try_lock().is_err());
            if lock_held {
                true
            } else {
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(
                        SELECT 1 FROM thread_repositories
                        WHERE site_id = $1 AND workspace_id = $2
                          AND auto_clone = 1 AND clone_status IN ('registered', 'cloning')
                     )",
                )
                .bind(self.site_id())
                .bind(ws_id)
                .fetch_one(self.db.pool())
                .await?
            }
        };
        if !pending_or_locked {
            return Ok(());
        }
        let lock = self.workspace_repo_init_lock(ws_id);
        let _guard = lock.lock().await;
        let rows = sqlx::query(
            "SELECT * FROM thread_repositories
             WHERE site_id = $1 AND workspace_id = $2
               AND auto_clone = 1 AND clone_status = 'registered'
             ORDER BY created_at ASC, dir_name ASC",
        )
        .bind(self.site_id())
        .bind(ws_id)
        .fetch_all(self.db.pool())
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        let mut changed = false;
        for r in rows {
            let repo = StoredThreadRepoRow::from_row(&r)?;
            let outcome = self.execute_clone_for_row(tref, ws_id, &repo, None, None).await;
            if outcome.is_ok() || outcome.is_err() {
                changed = true;
            }
        }
        if changed {
            self.emit_thread_repositories_updated(tref, ws_id).await;
        }
        Ok(())
    }

    async fn execute_clone_for_row(
        &self,
        tref: &ThreadRef,
        ws_id: &str,
        repo: &StoredThreadRepoRow,
        branch_override: Option<String>,
        shallow_override: Option<bool>,
    ) -> FedResult<Value> {
        let requested_ref = branch_override
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty())
            .or_else(|| {
                let b = repo.base_ref.trim();
                (!b.is_empty()).then(|| b.to_owned())
            });
        let shallow = shallow_override.unwrap_or(repo.shallow);

        let cred = match self.resolve_thread_repo_credential(tref, repo).await {
            Ok(c) => c,
            Err(err) => {
                self.record_repo_clone_failure(ws_id, &repo.dir_name, &err)
                    .await;
                return Err(err);
            }
        };

        {
            let now_ms = dt_to_ms(Utc::now());
            let mut tx = self.db.begin_write().await?;
            sqlx::query(
                "UPDATE thread_repositories
                 SET clone_status = 'cloning', last_error = NULL, updated_at = $4
                 WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE
                   AND clone_status != 'cloned'",
            )
            .bind(self.site_id())
            .bind(ws_id)
            .bind(&repo.dir_name)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
        }
        self.emit_thread_repositories_updated(tref, ws_id).await;

        let res = self
            .workspace
            .git_clone_repo(
                ws_id.to_owned(),
                WorkspaceGitCloneReq {
                    dir: repo.dir_name.clone(),
                    repo_url: repo.repo_url.clone(),
                    requested_ref,
                    shallow,
                },
                Some(cred),
            )
            .await;

        match res {
            Ok(cloned) => {
                let now_ms = dt_to_ms(Utc::now());
                let mut tx = self.db.begin_write().await?;
                sqlx::query(
                    "UPDATE thread_repositories
                     SET clone_status = 'cloned', resolved_ref = $4, head_commit = $5,
                         shallow = $6, last_error = NULL, updated_at = $7
                     WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
                )
                .bind(self.site_id())
                .bind(ws_id)
                .bind(&repo.dir_name)
                .bind(cloned.resolved_ref.as_deref())
                .bind(&cloned.head_commit)
                .bind(if shallow { 1i64 } else { 0i64 })
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                Ok(serde_json::to_value(cloned)?)
            }
            Err(err) => {
                self.record_repo_clone_failure(ws_id, &repo.dir_name, &err)
                    .await;
                Err(err)
            }
        }
    }

    async fn record_repo_clone_failure(&self, ws_id: &str, dir_name: &str, err: &FedError) {
        let now_ms = dt_to_ms(Utc::now());
        let msg = sanitize_clone_error(err);
        if let Ok(mut tx) = self.db.begin_write().await {
            let _ = sqlx::query(
                "UPDATE thread_repositories
                 SET clone_status = 'failed', last_error = $4, updated_at = $5
                 WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE
                   AND clone_status != 'cloned'",
            )
            .bind(self.site_id())
            .bind(ws_id)
            .bind(dir_name)
            .bind(&msg)
            .bind(now_ms)
            .execute(&mut *tx)
            .await;
            let _ = tx.commit().await;
        }
    }

    async fn emit_thread_repositories_updated(&self, tref: &ThreadRef, ws_id: &str) {
        let local_id: Option<String> = sqlx::query_scalar(
            "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await
        .ok()
        .flatten();
        let tid = local_id.unwrap_or_else(|| tref.thread_id.clone());
        self.publish_studio_event_with_audience(
            "thread_repositories_updated",
            Some(&tid),
            None,
            &json!({ "threadId": tid, "workspaceId": ws_id }),
            EventAudience::Thread(tref.clone()),
        );
    }

    async fn row_to_dto(
        &self,
        tref: &ThreadRef,
        r: &StoredThreadRepoRow,
        viewer: Option<&Actor>,
    ) -> FedResult<Value> {
        let is_owner = viewer.is_some_and(|v| {
            v.is_human
                && r.owner_address
                    .eq_ignore_ascii_case(&v.address.as_canonical())
        });
        let credential_healthy = if r.auth == RepoAuth::None {
            true
        } else {
            self.resolve_thread_repo_credential(tref, r).await.is_ok()
        };
        let mut obj = json!({
            "dir": r.dir_name,
            "repoUrl": r.repo_url,
            "baseRef": r.base_ref,
            "resolvedRef": r.resolved_ref,
            "headCommit": r.head_commit,
            "shallow": r.shallow,
            "auth": r.auth.as_str(),
            "hasCredential": r.auth != RepoAuth::None,
            "credentialHealthy": credential_healthy,
            "ownerAddress": r.owner_address,
            "isCredentialOwner": is_owner,
            "accessMode": r.access_mode.as_str(),
            "allowForcePush": r.allow_force_push,
            "autoClone": r.auto_clone,
            "cloneStatus": r.clone_status,
            "lastError": r.last_error,
            "updatedAt": r.updated_at,
        });
        if is_owner {
            obj["secretId"] = json!(r.secret_id);
            obj["username"] = json!(r.username);
        }
        Ok(obj)
    }

    /// Compact redacted metadata array attached to `ClaimedTurn.input_snapshot.payload.metadata.git_repos`.
    pub(crate) async fn list_workspace_repos_for_claim_tx(
        &self,
        tx: &mut SqliteConnection,
        ws_id: &str,
    ) -> FedResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT dir_name, repo_url, base_ref, resolved_ref, head_commit, shallow,
                    access_mode, allow_force_push, clone_status
             FROM thread_repositories
             WHERE site_id = $1 AND workspace_id = $2
             ORDER BY dir_name ASC",
        )
        .bind(self.site_id())
        .bind(ws_id)
        .fetch_all(&mut *tx)
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            out.push(json!({
                "dir": r.try_get::<String, _>("dir_name")?,
                "repoUrl": r.try_get::<String, _>("repo_url")?,
                "baseRef": r.try_get::<String, _>("base_ref")?,
                "resolvedRef": r.try_get::<Option<String>, _>("resolved_ref")?,
                "headCommit": r.try_get::<Option<String>, _>("head_commit")?,
                "shallow": r.try_get::<i64, _>("shallow")? != 0,
                "accessMode": r.try_get::<String, _>("access_mode")?,
                "allowForcePush": r.try_get::<i64, _>("allow_force_push")? != 0,
                "cloneStatus": r.try_get::<String, _>("clone_status")?,
            }));
        }
        Ok(out)
    }

    pub async fn list_user_git_history(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        if !actor.is_human {
            return Ok(Vec::new());
        }
        let owner = actor.address.as_canonical();
        let rows = sqlx::query(
            "SELECT h.repo_url, h.dir_name, h.base_ref, h.shallow, h.auth, h.username,
                    h.secret_id, h.access_mode, h.allow_force_push, h.use_count, h.last_used_at,
                    (s.id IS NOT NULL) AS secret_exists
             FROM user_git_clone_history h
             LEFT JOIN user_secrets s
               ON s.site_id = h.site_id AND LOWER(s.owner_address) = LOWER(h.owner_address) AND s.id = h.secret_id
             WHERE h.site_id = $1 AND LOWER(h.owner_address) = LOWER($2)
             ORDER BY h.last_used_at DESC
             LIMIT $3",
        )
        .bind(self.site_id())
        .bind(&owner)
        .bind(MAX_HISTORY_PER_USER)
        .fetch_all(self.db.pool())
        .await?;

        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let auth = RepoAuth::from_db(r.try_get::<&str, _>("auth")?)?;
            let raw_sid: Option<String> = r.try_get("secret_id")?;
            let secret_exists = r.try_get::<i64, _>("secret_exists")? != 0;
            let secret_missing = auth != RepoAuth::None && !secret_exists;
            let secret_id = if secret_exists { raw_sid } else { None };
            out.push(json!({
                "repoUrl": r.try_get::<String, _>("repo_url")?,
                "dir": r.try_get::<String, _>("dir_name")?,
                "baseRef": r.try_get::<String, _>("base_ref")?,
                "shallow": r.try_get::<i64, _>("shallow")? != 0,
                "auth": auth.as_str(),
                "username": r.try_get::<String, _>("username")?,
                "secretId": secret_id,
                "secretMissing": secret_missing,
                "accessMode": r.try_get::<String, _>("access_mode")?,
                "allowForcePush": r.try_get::<i64, _>("allow_force_push")? != 0,
                "useCount": r.try_get::<i64, _>("use_count")?,
                "lastUsedAt": r.try_get::<i64, _>("last_used_at")?,
            }));
        }
        Ok(out)
    }

    async fn load_thread_repo_row(
        &self,
        ws_id: &str,
        dir: &str,
    ) -> FedResult<Option<StoredThreadRepoRow>> {
        let row = sqlx::query(
            "SELECT * FROM thread_repositories
             WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
        )
        .bind(self.site_id())
        .bind(ws_id)
        .bind(dir)
        .fetch_optional(self.db.pool())
        .await?;
        row.as_ref().map(StoredThreadRepoRow::from_row).transpose()
    }

    async fn list_workspace_repo_rows(&self, ws_id: &str) -> FedResult<Vec<StoredThreadRepoRow>> {
        let rows = sqlx::query(
            "SELECT * FROM thread_repositories
             WHERE site_id = $1 AND workspace_id = $2
             ORDER BY dir_name ASC",
        )
        .bind(self.site_id())
        .bind(ws_id)
        .fetch_all(self.db.pool())
        .await?;
        rows.iter().map(StoredThreadRepoRow::from_row).collect()
    }

    async fn resolve_target_repo_row(
        &self,
        ws_id: &str,
        dir_opt: Option<&str>,
    ) -> FedResult<StoredThreadRepoRow> {
        if let Some(raw_dir) = dir_opt.map(str::trim).filter(|s| !s.is_empty()) {
            let clean = validate_repo_dir_name(raw_dir)?;
            return self
                .load_thread_repo_row(ws_id, &clean)
                .await?
                .ok_or_else(|| {
                    FedError::NotFound(format!(
                        "Repository '{clean}' is not registered in this thread"
                    ))
                });
        }
        let all = self.list_workspace_repo_rows(ws_id).await?;
        match all.len() {
            0 => Err(FedError::NotFound(
                "No repositories are registered in this thread".into(),
            )),
            1 => Ok(all.into_iter().next().unwrap()),
            _ => {
                let names: Vec<&str> = all.iter().map(|r| r.dir_name.as_str()).collect();
                Err(FedError::BadRequest(format!(
                    "Multiple repositories are registered ({}); specify <dir> or run from inside the repository directory",
                    names.join(", ")
                )))
            }
        }
    }

    async fn require_open_thread(&self, tref: &ThreadRef) -> FedResult<()> {
        let row = sqlx::query(
            "SELECT status, sync_state FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await?;
        let Some(row) = row else {
            return Err(FedError::NotFound("Thread not found".into()));
        };
        let sync_state: Option<String> = row.try_get("sync_state").ok().flatten();
        if sync_state.as_deref() == Some("revoked") {
            return Err(FedError::Forbidden(
                "Thread access has been revoked on this site".into(),
            ));
        }
        let status: String = row.try_get("status")?;
        if status == "open" {
            Ok(())
        } else {
            Err(FedError::conflict("Thread is closed"))
        }
    }
}

// ---------------------------------------------------------------------------
// Human HTTP Handlers (`/api/v1/me/git*`, `/api/v1/threads/{thread_id}/repositories*`)
// ---------------------------------------------------------------------------

pub(super) async fn test_git_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Json(req): Json<TestGitRepoReq>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Only authenticated humans may test Git connections".into(),
        ));
    }
    let repo_url = validate_git_repo_url(&req.repo_url)?;
    let dir_name = derive_repo_dir_name(&repo_url)?;
    let username = req.username.trim().to_owned();
    let secret_id = req
        .secret_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    validate_auth_and_url(
        &repo_url,
        req.auth,
        &username,
        secret_id.as_deref(),
        RepoAccessMode::ReadOnly,
        false,
    )?;
    let cred = engine
        .decrypt_owner_git_secret(
            req.auth,
            &username,
            secret_id.as_deref(),
            &actor.address.as_canonical(),
        )
        .await?;
    let resp = engine
        .workspace
        .probe_repository(
            ProbeRepositoryReq {
                repo_url: repo_url.clone(),
            },
            Some(cred),
        )
        .await?;
    let mut base_ref = req.base_ref.trim().to_owned();
    if base_ref.is_empty()
        && let Some(default_ref) = resp.default_ref
    {
        base_ref = default_ref;
    }
    Ok(Json(json!({
        "branches": resp.branches,
        "baseRef": base_ref,
        "dir": dir_name,
    })))
}

pub(super) async fn list_my_git_history(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden("Human authentication required".into()));
    }
    let history = engine.list_user_git_history(&actor).await?;
    Ok(Json(Value::Array(history)))
}

pub(super) async fn delete_my_git_history(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Query(q): Query<DeleteGitHistoryQuery>,
    body: Option<Json<DeleteGitHistoryBody>>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden("Human authentication required".into()));
    }
    let repo_url = q
        .repo_url
        .or_else(|| body.and_then(|Json(b)| b.repo_url))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("repoUrl is required".into()))?;
    let owner = actor.address.as_canonical();
    sqlx::query(
        "DELETE FROM user_git_clone_history
         WHERE site_id = $1 AND LOWER(owner_address) = LOWER($2) AND repo_url = $3",
    )
    .bind(engine.site_id())
    .bind(&owner)
    .bind(&repo_url)
    .execute(engine.db.pool())
    .await?;
    Ok(Json(json!({ "deleted": true })))
}

pub(super) async fn list_thread_repositories(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    if engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .is_none()
    {
        return Err(FedError::Forbidden(
            "Thread read access required to inspect repositories".into(),
        ));
    }
    let ws_id: Option<String> = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_optional(engine.db.pool())
    .await?;
    let Some(ws_id) = ws_id else {
        return Ok(Json(Value::Array(Vec::new())));
    };
    let rows = engine.list_workspace_repo_rows(&ws_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(engine.row_to_dto(&tref, r, Some(&actor)).await?);
    }
    Ok(Json(Value::Array(out)))
}

pub(super) async fn add_thread_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(req): Json<ThreadRepositoryInitReq>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Human authentication required to register a thread repository".into(),
        ));
    }
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .map(|(_, r)| r);
    if !role.is_some_and(|r| r.can_talk()) {
        return Err(FedError::Forbidden(
            "Talk permission or higher required to register repositories".into(),
        ));
    }
    engine.require_open_thread(&tref).await?;

    let specs = engine.validate_thread_repo_inits(&actor, &[req]).await?;
    let spec = &specs[0];
    let ws_uuid = engine.ensure_workspace_initialized(&tref).await?;
    let ws_id = ws_uuid.hyphenated().to_string();
    let owner = actor.address.as_canonical();

    {
        let mut tx = engine.db.begin_write().await?;
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM thread_repositories WHERE site_id = $1 AND workspace_id = $2",
        )
        .bind(engine.site_id())
        .bind(&ws_id)
        .fetch_one(&mut *tx)
        .await?;
        if count as usize >= MAX_REPOS_PER_THREAD {
            return Err(FedError::BadRequest(format!(
                "At most {MAX_REPOS_PER_THREAD} repositories can be registered per thread"
            )));
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM thread_repositories
                WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE
             )",
        )
        .bind(engine.site_id())
        .bind(&ws_id)
        .bind(&spec.dir_name)
        .fetch_one(&mut *tx)
        .await?;
        if exists {
            return Err(FedError::conflict(format!(
                "Repository directory '{}' is already registered in this thread",
                spec.dir_name
            )));
        }
        engine
            .insert_thread_repos_and_history_tx(&mut *tx, &ws_id, &owner, &specs)
            .await?;
        tx.commit().await?;
    }

    if spec.auto_clone
        && let Some(row) = engine.load_thread_repo_row(&ws_id, &spec.dir_name).await?
    {
        let _ = engine
            .execute_clone_for_row(&tref, &ws_id, &row, None, None)
            .await;
    }

    engine.emit_thread_repositories_updated(&tref, &ws_id).await;
    let updated = engine
        .load_thread_repo_row(&ws_id, &spec.dir_name)
        .await?
        .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Inserted repository missing")))?;
    Ok(Json(engine.row_to_dto(&tref, &updated, Some(&actor)).await?))
}

pub(super) async fn update_thread_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, dir)): Path<(String, String)>,
    Json(req): Json<ThreadRepositoryUpdateReq>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Human authentication required to update a thread repository".into(),
        ));
    }
    let clean_dir = validate_repo_dir_name(&dir)?;
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .map(|(_, r)| r);
    if !role.is_some_and(|r| r.can_talk()) {
        return Err(FedError::Forbidden(
            "Talk permission or higher required to update repositories".into(),
        ));
    }
    engine.require_open_thread(&tref).await?;

    let ws_id: String = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_optional(engine.db.pool())
    .await?
    .ok_or_else(|| FedError::NotFound("Repository not found".into()))?;

    let current = engine
        .load_thread_repo_row(&ws_id, &clean_dir)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Repository '{clean_dir}' not found")))?;

    let actor_canon = actor.address.as_canonical();
    let is_owner = current.owner_address.eq_ignore_ascii_case(&actor_canon);

    let next_url = match req.repo_url {
        Some(ref raw) => validate_git_repo_url(raw)?,
        None => current.repo_url.clone(),
    };
    let next_base_ref = match req.base_ref {
        Some(ref raw) => {
            let t = raw.trim().to_owned();
            if !t.is_empty() {
                validate_git_ref(&t)?;
            }
            t
        }
        None => current.base_ref.clone(),
    };
    let next_shallow = req.shallow.unwrap_or(current.shallow);
    let next_auto_clone = req.auto_clone.unwrap_or(current.auto_clone);

    let repo_url_changed = next_url != current.repo_url;
    let auth_supplied = req.auth.is_some();
    let username_supplied = req.username.is_some();
    let secret_supplied = req.secret_id.is_some();
    let access_supplied = req.access_mode.is_some();
    let force_supplied = req.allow_force_push.is_some();

    let next_auth = req.auth.unwrap_or(current.auth);
    let next_username = if next_auth == RepoAuth::None {
        String::new()
    } else if let Some(u) = req.username {
        u.trim().to_owned()
    } else if is_owner {
        current.username.clone()
    } else {
        String::new()
    };
    let next_secret_id = if next_auth == RepoAuth::None {
        None
    } else if let Some(opt_sid) = req.secret_id {
        opt_sid
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    } else if is_owner {
        current.secret_id.clone()
    } else {
        None
    };

    let next_access_mode = if next_auth == RepoAuth::None {
        RepoAccessMode::ReadOnly
    } else {
        req.access_mode.unwrap_or(current.access_mode)
    };
    let next_allow_force_push = if next_access_mode != RepoAccessMode::Push {
        false
    } else {
        req.allow_force_push.unwrap_or(current.allow_force_push)
    };

    let sensitive_change = repo_url_changed
        || auth_supplied
        || username_supplied
        || secret_supplied
        || access_supplied
        || force_supplied;

    // Foreign-credential hijack protection (`server-spec.md` §7.1):
    // A non-owner modifying remote URL, credentials, or push policy must bind their own secret or switch to `none`.
    let next_owner = if !is_owner && sensitive_change {
        if current.secret_id.is_some() && next_auth != RepoAuth::None && !secret_supplied {
            return Err(FedError::Forbidden(
                "Updating remote URL, credentials, or push access on another user's repository requires binding your own secret or switching to public access".into(),
            ));
        }
        actor_canon.clone()
    } else if is_owner {
        actor_canon.clone()
    } else {
        current.owner_address.clone()
    };

    validate_auth_and_url(
        &next_url,
        next_auth,
        &next_username,
        next_secret_id.as_deref(),
        next_access_mode,
        next_allow_force_push,
    )?;

    if next_auth != RepoAuth::None && (next_owner.eq_ignore_ascii_case(&actor_canon)) {
        let _ = engine
            .decrypt_owner_git_secret(
                next_auth,
                &next_username,
                next_secret_id.as_deref(),
                &actor_canon,
            )
            .await?;
    }

    let now_ms = dt_to_ms(Utc::now());
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "UPDATE thread_repositories
         SET repo_url = $4, base_ref = $5, shallow = $6, auth = $7, username = $8,
             secret_id = $9, owner_address = $10, access_mode = $11, allow_force_push = $12,
             auto_clone = $13, updated_at = $14
         WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
    )
    .bind(engine.site_id())
    .bind(&ws_id)
    .bind(&clean_dir)
    .bind(&next_url)
    .bind(&next_base_ref)
    .bind(if next_shallow { 1i64 } else { 0i64 })
    .bind(next_auth.as_str())
    .bind(&next_username)
    .bind(next_secret_id.as_deref())
    .bind(&next_owner)
    .bind(next_access_mode.as_str())
    .bind(if next_allow_force_push { 1i64 } else { 0i64 })
    .bind(if next_auto_clone { 1i64 } else { 0i64 })
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;

    if next_owner.eq_ignore_ascii_case(&actor_canon) {
        let spec = ValidatedRepoSpec {
            dir_name: current.dir_name.clone(),
            repo_url: next_url,
            base_ref: next_base_ref,
            shallow: next_shallow,
            auth: next_auth,
            username: next_username,
            secret_id: next_secret_id,
            access_mode: next_access_mode,
            allow_force_push: next_allow_force_push,
            auto_clone: next_auto_clone,
        };
        engine
            .upsert_user_git_history_tx(&mut *tx, &actor_canon, &spec, now_ms)
            .await?;
    }
    tx.commit().await?;

    engine.emit_thread_repositories_updated(&tref, &ws_id).await;
    let updated = engine
        .load_thread_repo_row(&ws_id, &clean_dir)
        .await?
        .ok_or_else(|| FedError::NotFound("Repository not found".into()))?;
    Ok(Json(engine.row_to_dto(&tref, &updated, Some(&actor)).await?))
}

pub(super) async fn remove_thread_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, dir)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Human authentication required to remove a thread repository".into(),
        ));
    }
    let clean_dir = validate_repo_dir_name(&dir)?;
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .map(|(_, r)| r);
    if !role.is_some_and(|r| r.can_talk()) {
        return Err(FedError::Forbidden(
            "Talk permission or higher required to remove repositories".into(),
        ));
    }
    let ws_id: Option<String> = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .fetch_optional(engine.db.pool())
    .await?;
    let Some(ws_id) = ws_id else {
        return Err(FedError::NotFound("Repository not found".into()));
    };
    let mut tx = engine.db.begin_write().await?;
    let res = sqlx::query(
        "DELETE FROM thread_repositories
         WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
    )
    .bind(engine.site_id())
    .bind(&ws_id)
    .bind(&clean_dir)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    if res.rows_affected() == 0 {
        return Err(FedError::NotFound(format!("Repository '{clean_dir}' not found")));
    }
    engine.emit_thread_repositories_updated(&tref, &ws_id).await;
    Ok(Json(json!({ "deleted": true })))
}

pub(super) async fn clone_thread_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, dir)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Human authentication required".into(),
        ));
    }
    let clean_dir = validate_repo_dir_name(&dir)?;
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .map(|(_, r)| r);
    if !role.is_some_and(|r| r.can_talk()) {
        return Err(FedError::Forbidden(
            "Talk permission or higher required to clone repositories".into(),
        ));
    }
    engine.require_open_thread(&tref).await?;
    let ws_uuid = engine.ensure_workspace_initialized(&tref).await?;
    let ws_id = ws_uuid.hyphenated().to_string();
    let repo = engine
        .load_thread_repo_row(&ws_id, &clean_dir)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Repository '{clean_dir}' not found")))?;
    if repo.clone_status == "cloned" {
        return Err(FedError::conflict(format!(
            "Repository '{clean_dir}' is already cloned; use fetch instead"
        )));
    }
    let result = engine
        .execute_clone_for_row(&tref, &ws_id, &repo, None, None)
        .await;
    engine.emit_thread_repositories_updated(&tref, &ws_id).await;
    let _ = result?;
    let updated = engine
        .load_thread_repo_row(&ws_id, &clean_dir)
        .await?
        .ok_or_else(|| FedError::NotFound("Repository not found".into()))?;
    Ok(Json(engine.row_to_dto(&tref, &updated, Some(&actor)).await?))
}

pub(super) async fn fetch_thread_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, dir)): Path<(String, String)>,
    body: Option<Json<FetchRepoHttpReq>>,
) -> FedResult<Json<Value>> {
    if !actor.is_human {
        return Err(FedError::Forbidden(
            "Human authentication required".into(),
        ));
    }
    let clean_dir = validate_repo_dir_name(&dir)?;
    let (_, tref) = engine.resolve_thread_ref(&thread_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, &actor)
        .await?
        .map(|(_, r)| r);
    if !role.is_some_and(|r| r.can_talk()) {
        return Err(FedError::Forbidden(
            "Talk permission or higher required to fetch repositories".into(),
        ));
    }
    engine.require_open_thread(&tref).await?;
    let ws_uuid = engine.ensure_workspace_initialized(&tref).await?;
    let ws_id = ws_uuid.hyphenated().to_string();
    let repo = engine
        .load_thread_repo_row(&ws_id, &clean_dir)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Repository '{clean_dir}' not found")))?;
    if repo.clone_status != "cloned" {
        return Err(FedError::conflict(format!(
            "Repository '{clean_dir}' is not cloned yet"
        )));
    }
    let cred = engine.resolve_thread_repo_credential(&tref, &repo).await?;
    let unshallow = body.map(|Json(b)| b.unshallow).unwrap_or(false);
    let fetched = engine
        .workspace
        .git_fetch_repo(
            ws_id.clone(),
            WorkspaceGitFetchReq {
                dir: repo.dir_name.clone(),
                repo_url: repo.repo_url.clone(),
                unshallow,
            },
            Some(cred),
        )
        .await?;
    let now_ms = dt_to_ms(Utc::now());
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "UPDATE thread_repositories
         SET head_commit = COALESCE($4, head_commit), shallow = $5, last_error = NULL, updated_at = $6
         WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
    )
    .bind(engine.site_id())
    .bind(&ws_id)
    .bind(&repo.dir_name)
    .bind(fetched.head_commit.as_deref())
    .bind(if fetched.shallow { 1i64 } else { 0i64 })
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    engine.emit_thread_repositories_updated(&tref, &ws_id).await;
    Ok(Json(serde_json::to_value(fetched)?))
}

// ---------------------------------------------------------------------------
// Agent HTTP Handlers on Worker TCP (`/agent/v1/git/*`)
// ---------------------------------------------------------------------------

pub(super) async fn agent_list_git_repos(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
) -> FedResult<Json<Value>> {
    let ws_id: Option<String> = sqlx::query_scalar(
        "SELECT workspace_id FROM thread_workspaces
         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
    )
    .bind(engine.site_id())
    .bind(&ctx.thread.home_site)
    .bind(&ctx.thread.thread_id)
    .fetch_optional(engine.db.pool())
    .await?;
    let Some(ws_id) = ws_id else {
        return Ok(Json(json!({ "repositories": [] })));
    };
    let rows = engine.list_workspace_repo_rows(&ws_id).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        out.push(engine.row_to_dto(&ctx.thread, r, None).await?);
    }
    Ok(Json(json!({ "repositories": out })))
}

pub(super) async fn agent_git_clone(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Json(req): Json<AgentGitCloneReq>,
) -> FedResult<Json<Value>> {
    if ctx.read_only {
        return Err(FedError::with_code(
            403,
            "read_only_turn",
            "Git clone is disabled on read-only or side-query attempts",
            None,
        ));
    }
    engine.require_open_thread(&ctx.thread).await?;
    let ws_uuid = engine.ensure_workspace_initialized(&ctx.thread).await?;
    let ws_id = ws_uuid.hyphenated().to_string();

    let branch_override = match req
        .branch
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(b) => {
            validate_git_ref(b)?;
            Some(b.to_owned())
        }
        None => None,
    };

    let explicit_url = req
        .url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            req.target
                .as_deref()
                .map(str::trim)
                .filter(|s| looks_like_git_url(s))
        });

    let repo_row = if let Some(raw_url) = explicit_url {
        let clean_url = validate_git_repo_url(raw_url)?;
        let explicit_dir = req
            .dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(validate_repo_dir_name)
            .transpose()?;
        let all_rows = engine.list_workspace_repo_rows(&ws_id).await?;
        let matched = if let Some(ref d) = explicit_dir {
            all_rows
                .into_iter()
                .find(|r| r.dir_name.eq_ignore_ascii_case(d) && r.repo_url == clean_url)
        } else {
            all_rows.into_iter().find(|r| r.repo_url == clean_url)
        };
        if let Some(existing) = matched {
            existing
        } else {
            // Unregistered URL clone: strictly public HTTPS anonymous (`1A`).
            if !clean_url.starts_with("https://") {
                return Err(FedError::with_code(
                    403,
                    "unregistered_repository",
                    "Only public https:// URLs may be cloned without pre-registration; ask a human to register SSH or private repositories in the thread Git panel",
                    None,
                ));
            }
            let dir_name = match explicit_dir {
                Some(d) => d,
                None => derive_repo_dir_name(&clean_url)?,
            };
            let now_ms = dt_to_ms(Utc::now());
            let mut tx = engine.db.begin_write().await?;
            let count: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM thread_repositories WHERE site_id = $1 AND workspace_id = $2",
            )
            .bind(engine.site_id())
            .bind(&ws_id)
            .fetch_one(&mut *tx)
            .await?;
            if count as usize >= MAX_REPOS_PER_THREAD {
                return Err(FedError::BadRequest(format!(
                    "At most {MAX_REPOS_PER_THREAD} repositories can be registered per thread"
                )));
            }
            let exists: bool = sqlx::query_scalar(
                "SELECT EXISTS(
                    SELECT 1 FROM thread_repositories
                    WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE
                 )",
            )
            .bind(engine.site_id())
            .bind(&ws_id)
            .bind(&dir_name)
            .fetch_one(&mut *tx)
            .await?;
            if exists {
                return Err(FedError::conflict(format!(
                    "Repository directory '{dir_name}' is already registered with a different URL"
                )));
            }
            sqlx::query(
                "INSERT INTO thread_repositories (
                    site_id, workspace_id, dir_name, repo_url, base_ref, shallow,
                    auth, username, secret_id, owner_address, access_mode,
                    allow_force_push, auto_clone, clone_status, created_at, updated_at
                 ) VALUES ($1,$2,$3,$4,$5,$6,'none','',NULL,$7,'readOnly',0,0,'registered',$8,$8)",
            )
            .bind(engine.site_id())
            .bind(&ws_id)
            .bind(&dir_name)
            .bind(&clean_url)
            .bind(branch_override.as_deref().unwrap_or(""))
            .bind(if req.shallow.unwrap_or(true) { 1i64 } else { 0i64 })
            .bind(ctx.conversation_address.as_canonical())
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            engine
                .load_thread_repo_row(&ws_id, &dir_name)
                .await?
                .ok_or_else(|| FedError::Internal(anyhow::anyhow!("Inserted repository missing")))?
        }
    } else {
        let dir_raw = req
            .dir
            .as_deref()
            .or(req.target.as_deref())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                FedError::BadRequest("Specify a registered repository directory or public HTTPS URL".into())
            })?;
        let clean_dir = validate_repo_dir_name(dir_raw)?;
        engine
            .load_thread_repo_row(&ws_id, &clean_dir)
            .await?
            .ok_or_else(|| {
                FedError::NotFound(format!(
                    "Repository '{clean_dir}' is not registered in this thread"
                ))
            })?
    };

    if repo_row.clone_status == "cloned" {
        return Err(FedError::conflict(format!(
            "Repository '{}' is already cloned; use `erza git fetch {}` instead",
            repo_row.dir_name, repo_row.dir_name
        )));
    }

    let cloned = engine
        .execute_clone_for_row(&ctx.thread, &ws_id, &repo_row, branch_override, req.shallow)
        .await;
    engine
        .emit_thread_repositories_updated(&ctx.thread, &ws_id)
        .await;
    Ok(Json(cloned?))
}

pub(super) async fn agent_git_fetch(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Json(req): Json<AgentGitFetchReq>,
) -> FedResult<Json<Value>> {
    if ctx.read_only {
        return Err(FedError::with_code(
            403,
            "read_only_turn",
            "Git fetch is disabled on read-only or side-query attempts",
            None,
        ));
    }
    engine.require_open_thread(&ctx.thread).await?;
    let ws_uuid = engine.ensure_workspace_initialized(&ctx.thread).await?;
    let ws_id = ws_uuid.hyphenated().to_string();
    let repo = engine
        .resolve_target_repo_row(&ws_id, req.dir.as_deref())
        .await?;
    if repo.clone_status != "cloned" {
        return Err(FedError::conflict(format!(
            "Repository '{}' is not cloned yet; run `erza git clone {}` first",
            repo.dir_name, repo.dir_name
        )));
    }
    let cred = engine
        .resolve_thread_repo_credential(&ctx.thread, &repo)
        .await?;
    let fetched = engine
        .workspace
        .git_fetch_repo(
            ws_id.clone(),
            WorkspaceGitFetchReq {
                dir: repo.dir_name.clone(),
                repo_url: repo.repo_url.clone(),
                unshallow: req.unshallow,
            },
            Some(cred),
        )
        .await?;
    let now_ms = dt_to_ms(Utc::now());
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "UPDATE thread_repositories
         SET head_commit = COALESCE($4, head_commit), shallow = $5, last_error = NULL, updated_at = $6
         WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
    )
    .bind(engine.site_id())
    .bind(&ws_id)
    .bind(&repo.dir_name)
    .bind(fetched.head_commit.as_deref())
    .bind(if fetched.shallow { 1i64 } else { 0i64 })
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    engine
        .emit_thread_repositories_updated(&ctx.thread, &ws_id)
        .await;
    Ok(Json(serde_json::to_value(fetched)?))
}

pub(super) async fn agent_git_push(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Json(req): Json<AgentGitPushReq>,
) -> FedResult<Json<Value>> {
    if ctx.read_only {
        return Err(FedError::with_code(
            403,
            "read_only_turn",
            "Git push is disabled on read-only or side-query attempts",
            None,
        ));
    }
    engine.require_open_thread(&ctx.thread).await?;
    let ws_uuid = engine.ensure_workspace_initialized(&ctx.thread).await?;
    let ws_id = ws_uuid.hyphenated().to_string();
    let repo = engine
        .resolve_target_repo_row(&ws_id, req.dir.as_deref())
        .await?;
    if repo.clone_status != "cloned" {
        return Err(FedError::conflict(format!(
            "Repository '{}' is not cloned yet; run `erza git clone {}` first",
            repo.dir_name, repo.dir_name
        )));
    }
    if repo.access_mode != RepoAccessMode::Push {
        return Err(FedError::with_code(
            403,
            "push_disabled",
            format!(
                "Push is disabled for repository '{}' (access mode is readOnly). Ask a human to enable push in the thread Git panel.",
                repo.dir_name
            ),
            None,
        ));
    }
    if req.force && !repo.allow_force_push {
        return Err(FedError::with_code(
            403,
            "force_push_disabled",
            format!(
                "Force-push is disabled for repository '{}'. Push a fast-forward branch or ask a human to allow force-push in the Git panel.",
                repo.dir_name
            ),
            None,
        ));
    }
    let cred = engine
        .resolve_thread_repo_credential(&ctx.thread, &repo)
        .await?;
    let pushed = engine
        .workspace
        .git_push_repo(
            ws_id.clone(),
            WorkspaceGitPushReq {
                dir: repo.dir_name.clone(),
                repo_url: repo.repo_url.clone(),
                local_ref: req.local_ref,
                remote_branch: req.branch,
                force: req.force,
            },
            Some(cred),
        )
        .await?;
    let now_ms = dt_to_ms(Utc::now());
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "UPDATE thread_repositories
         SET head_commit = $4, last_error = NULL, updated_at = $5
         WHERE site_id = $1 AND workspace_id = $2 AND dir_name = $3 COLLATE NOCASE",
    )
    .bind(engine.site_id())
    .bind(&ws_id)
    .bind(&repo.dir_name)
    .bind(&pushed.commit)
    .bind(now_ms)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    engine
        .emit_thread_repositories_updated(&ctx.thread, &ws_id)
        .await;
    Ok(Json(serde_json::to_value(pushed)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_mismatched_credential_and_remote_and_invalid_dirs() {
        let mut req = ThreadRepositoryInitReq {
            repo_url: "https://example.org/team/project.git".into(),
            dir: None,
            base_ref: "main".into(),
            shallow: false,
            auth: RepoAuth::SshKey,
            username: String::new(),
            secret_id: Some("key".into()),
            access_mode: RepoAccessMode::ReadOnly,
            allow_force_push: false,
            auto_clone: true,
        };
        assert!(req.validate_spec().is_err());

        req.auth = RepoAuth::Token;
        req.username = "user".into();
        let valid = req.validate_spec().unwrap();
        assert_eq!(valid.dir_name, "project");

        // Push on anonymous auth must be rejected
        req.auth = RepoAuth::None;
        req.username.clear();
        req.secret_id = None;
        req.access_mode = RepoAccessMode::Push;
        assert!(req.validate_spec().is_err());

        // Force-push on readOnly must be rejected
        req.auth = RepoAuth::Token;
        req.username = "user".into();
        req.secret_id = Some("key".into());
        req.access_mode = RepoAccessMode::ReadOnly;
        req.allow_force_push = true;
        assert!(req.validate_spec().is_err());

        for bad_dir in ["", ".", "..", ".git", "-flag", "a/b", "a\\b", "foo bar"] {
            assert!(validate_repo_dir_name(bad_dir).is_err(), "{bad_dir}");
        }
        assert_eq!(
            derive_repo_dir_name("git@example.org:team/my-app.git").unwrap(),
            "my-app"
        );
    }
}
