//! Site-local project Git bindings. Only the site server uses the credential.
use super::{
    FederationEngine,
    secrets::secret_aad,
    types::{Actor, Address, FedError, FedResult},
    workspace_fs::{validate_git_ref, validate_git_repo_url},
};
use axum::{
    Extension, Json,
    extract::{Path, State},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use std::io::Write;
use tokio::process::Command;
use zeroize::Zeroizing;

#[derive(Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
enum Auth {
    None,
    Token,
    Password,
    SshKey,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Repository {
    repo_url: String,
    #[serde(default)]
    base_ref: String,
    shallow: bool,
    auth: Auth,
    #[serde(default)]
    username: String,
    secret_id: Option<String>,
}

impl Repository {
    fn validate(&mut self) -> FedResult<()> {
        self.repo_url = validate_git_repo_url(&self.repo_url)?;
        self.base_ref = self.base_ref.trim().to_owned();
        if !self.base_ref.is_empty() {
            validate_git_ref(&self.base_ref)?;
        }
        self.username = self.username.trim().to_owned();
        let https = self.repo_url.starts_with("https://");
        let valid = match self.auth {
            Auth::None => self.secret_id.is_none() && self.username.is_empty(),
            Auth::Token | Auth::Password => {
                https
                    && self.secret_id.is_some()
                    && !self.username.is_empty()
                    && !self.username.chars().any(char::is_control)
            }
            Auth::SshKey => !https && self.secret_id.is_some() && self.username.is_empty(),
        };
        if !valid {
            return Err(FedError::BadRequest(
                "Check the Git URL, authentication method, username and saved secret".into(),
            ));
        }
        Ok(())
    }
}

pub(super) enum Credential {
    Anonymous,
    Https(String, Zeroizing<Vec<u8>>),
    Ssh(Zeroizing<Vec<u8>>),
}

// The guard owns the private directory for exactly one network operation.
// Neither git's argument list nor the origin stored in .git/config contains secrets.
pub(super) struct RemoteGit {
    pub command: Command,
    _private: tempfile::TempDir,
}

impl RemoteGit {
    pub fn new(credential: Credential) -> FedResult<Self> {
        let private = tempfile::Builder::new()
            .permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .tempdir()
            .map_err(|e| FedError::Internal(e.into()))?;
        let mut command = Command::new("git");
        command
            .kill_on_drop(true)
            .env_clear()
            .current_dir(private.path())
            .env("HOME", private.path())
            .env(
                "GIT_CEILING_DIRECTORIES",
                private.path().parent().unwrap_or(private.path()),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "https:ssh")
            .env("GIT_SSH_VARIANT", "ssh")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "http.followRedirects=false",
                "-c",
                "credential.helper=",
            ]);
        for name in [
            "PATH",
            "SSL_CERT_FILE",
            "NIX_SSL_CERT_FILE",
            "GIT_SSL_CAINFO",
        ] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let ssh = "ssh -F /dev/null -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o ConnectTimeout=15";
        command.env("GIT_SSH_COMMAND", format!("{ssh} -o IdentityFile=none"));
        let write = |bytes: &[u8]| -> FedResult<()> {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(private.path().join("credential"))
                .map_err(|e| FedError::Internal(e.into()))?;
            file.write_all(bytes)
                .map_err(|e| FedError::Internal(e.into()))
        };
        match credential {
            Credential::Anonymous => {}
            Credential::Https(username, password) => {
                if password.is_empty() || password.iter().any(|b| matches!(b, b'\r' | b'\n' | 0)) {
                    return Err(FedError::BadRequest(
                        "HTTPS credentials must be a single line".into(),
                    ));
                }
                let mut data =
                    Zeroizing::new(format!("username={username}\npassword=").into_bytes());
                data.extend_from_slice(&password);
                data.push(b'\n');
                write(&data)?;
                command.args(["-c",r#"credential.helper=!f() { if test "$1" = get; then cat "$HOME/credential"; fi; }; f"#]);
            }
            Credential::Ssh(mut key) => {
                if !key.ends_with(b"\n") {
                    key.push(b'\n');
                }
                write(&key)?;
                command.env("GIT_SSH_COMMAND", format!(r#"{ssh} -i "$HOME/credential""#));
            }
        }
        Ok(Self {
            command,
            _private: private,
        })
    }

    pub async fn run(&mut self, seconds: u64) -> FedResult<Vec<u8>> {
        let out = tokio::time::timeout(
            std::time::Duration::from_secs(seconds),
            self.command.output(),
        )
        .await
        .map_err(|_| FedError::Unavailable("Git operation timed out".into()))?
        .map_err(|_| FedError::Unavailable("Could not start Git on this site".into()))?;
        if !out.status.success() {
            // Remote stderr is untrusted and may include authentication data.
            return Err(FedError::BadRequest(
                "Git connection failed. Check the URL, branch, credential and host trust.".into(),
            ));
        }
        Ok(out.stdout)
    }
}

impl FederationEngine {
    async fn repository_admin(&self, project: &str, actor: &Actor) -> FedResult<()> {
        if !self
            .get_project_permission_pool(project, actor)
            .await?
            .is_some_and(|r| r.can_admin())
        {
            return Err(FedError::Forbidden(
                "Project admin permission required".into(),
            ));
        }
        Ok(())
    }

    async fn git_credential(&self, repo: &Repository, owner: &str) -> FedResult<Credential> {
        let Some(id) = &repo.secret_id else {
            return Ok(Credential::Anonymous);
        };
        let row = sqlx::query(
            "SELECT value_ciphertext_b64, nonce_b64 FROM user_secrets
            WHERE site_id=$1 AND owner_address=$2 AND id=$3",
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
        Ok(match repo.auth {
            Auth::SshKey => Credential::Ssh(bytes),
            _ => Credential::Https(repo.username.clone(), bytes),
        })
    }

    pub(super) async fn checkout_access(
        &self,
        workspace: &str,
        url: &str,
    ) -> FedResult<(Credential, bool)> {
        let Some(row) = sqlx::query(
            "SELECT w.project_id, w.shallow, r.auth, r.secret_id, r.username, r.owner_address
            FROM workspace_repositories w
            JOIN thread_workspaces ws USING(workspace_id)
            LEFT JOIN threads t ON t.site_id=ws.site_id AND t.home_site=ws.home_site AND t.thread_id=ws.thread_id
            LEFT JOIN project_repositories r ON r.project_id=w.project_id AND r.project_id=t.project_id
                AND r.repo_url=$2 WHERE w.workspace_id=$1",
        )
        .bind(workspace)
        .bind(url)
        .fetch_optional(self.db.pool())
        .await?
        else {
            return Ok((Credential::Anonymous, true));
        };
        let owner: String = row
            .try_get::<Option<String>, _>("owner_address")?
            .ok_or_else(|| {
                FedError::Forbidden("Project repository disconnected or changed".into())
            })?;
        let mut repo = Repository {
            repo_url: url.into(),
            base_ref: String::new(),
            shallow: row.try_get("shallow")?,
            auth: serde_json::from_value(Value::String(row.try_get("auth")?))
                .map_err(|e| FedError::Internal(e.into()))?,
            username: row.try_get("username")?,
            secret_id: row.try_get("secret_id")?,
        };
        repo.validate()?;
        if repo.secret_id.is_some() {
            let address: Address = owner.parse().map_err(FedError::Internal)?;
            let actor = self.resolve_local_actor(&address).await?;
            self.repository_admin(row.try_get("project_id")?, &actor)
                .await?;
        }
        Ok((self.git_credential(&repo, &owner).await?, repo.shallow))
    }

    async fn probe(
        &self,
        actor: &Actor,
        project: &str,
        repo: &mut Repository,
    ) -> FedResult<Vec<String>> {
        self.repository_admin(project, actor).await?;
        repo.validate()?;
        let mut git = RemoteGit::new(
            self.git_credential(repo, &actor.address.as_canonical())
                .await?,
        )?;
        git.command.args([
            "ls-remote",
            "--symref",
            "--",
            &repo.repo_url,
            "HEAD",
            "refs/heads/*",
        ]);
        let output = git.run(30).await?;
        let mut branches = Vec::new();
        for line in String::from_utf8_lossy(&output).lines() {
            if let Some((left, right)) = line.split_once('\t') {
                if right == "HEAD" && repo.base_ref.is_empty() {
                    if let Some(name) = left.strip_prefix("ref: refs/heads/") {
                        repo.base_ref = name.into();
                    }
                } else if let Some(name) = right.strip_prefix("refs/heads/") {
                    if validate_git_ref(name).is_ok() {
                        branches.push(name.to_owned());
                    }
                }
            }
        }
        if branches.is_empty() {
            return Err(FedError::BadRequest("No Git branches found".into()));
        }
        Ok(branches)
    }
}

pub(super) async fn get_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project): Path<String>,
) -> FedResult<Json<Value>> {
    let role = engine
        .get_project_permission_pool(&project, &actor)
        .await?
        .filter(|r| r.can_talk())
        .ok_or_else(|| FedError::Forbidden("Project write access required".into()))?;
    let Some(row) = sqlx::query("SELECT * FROM project_repositories WHERE project_id=$1")
        .bind(project)
        .fetch_optional(engine.db.pool())
        .await?
    else {
        return Ok(Json(Value::Null));
    };
    let mut response = json!({"baseRef":row.try_get::<String,_>("base_ref")?,
        "branches":super::db::parse_json(row.try_get("branches_json")?)?});
    if role.can_admin() {
        let own = row.try_get::<String, _>("owner_address")? == actor.address.as_canonical();
        response["repoUrl"] = json!(row.try_get::<String, _>("repo_url")?);
        response["auth"] = json!(row.try_get::<String, _>("auth")?);
        response["shallow"] = json!(row.try_get::<bool, _>("shallow")?);
        if own {
            response["secretId"] = json!(row.try_get::<Option<String>, _>("secret_id")?);
            response["username"] = json!(row.try_get::<String, _>("username")?);
        }
    }
    Ok(Json(response))
}

pub(super) async fn test_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project): Path<String>,
    Json(mut repo): Json<Repository>,
) -> FedResult<Json<Value>> {
    let branches = engine.probe(&actor, &project, &mut repo).await?;
    Ok(Json(json!({"branches":branches,"baseRef":repo.base_ref})))
}

pub(super) async fn save_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project): Path<String>,
    Json(mut repo): Json<Repository>,
) -> FedResult<Json<Value>> {
    let branches = engine.probe(&actor, &project, &mut repo).await?;
    if !branches.contains(&repo.base_ref) {
        return Err(FedError::BadRequest("Choose an existing branch".into()));
    }
    let mut tx = engine.db.begin_write().await?;
    if !engine
        .get_project_permission_tx(&mut tx, &project, &actor)
        .await?
        .is_some_and(|r| r.can_admin())
    {
        return Err(FedError::Forbidden(
            "Project admin permission required".into(),
        ));
    }
    sqlx::query("INSERT INTO project_repositories
        (project_id,repo_url,base_ref,shallow,branches_json,auth,username,secret_id,owner_address)
        VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
        ON CONFLICT(project_id) DO UPDATE SET repo_url=excluded.repo_url,base_ref=excluded.base_ref,
        shallow=excluded.shallow,branches_json=excluded.branches_json,auth=excluded.auth,
        username=excluded.username,secret_id=excluded.secret_id,owner_address=excluded.owner_address")
        .bind(&project).bind(&repo.repo_url).bind(&repo.base_ref).bind(repo.shallow)
        .bind(super::db::to_json(&branches)?).bind(json!(repo.auth).as_str().unwrap())
        .bind(repo.username).bind(repo.secret_id).bind(actor.address.as_canonical())
        .execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(Json(json!({"branches":branches,"baseRef":repo.base_ref})))
}

pub(super) async fn disconnect_repository(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(project): Path<String>,
) -> FedResult<Json<Value>> {
    let mut tx = engine.db.begin_write().await?;
    if !engine
        .get_project_permission_tx(&mut tx, &project, &actor)
        .await?
        .is_some_and(|r| r.can_admin())
    {
        return Err(FedError::Forbidden(
            "Project admin permission required".into(),
        ));
    }
    sqlx::query("DELETE FROM project_repositories WHERE project_id=$1")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Json(json!({"deleted":true})))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn https_helper_exposes_credentials_only_to_git() {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        let mut git = RemoteGit::new(Credential::Https(
            "dev".into(),
            Zeroizing::new(b"test-$TOKEN".to_vec()),
        ))
        .unwrap();
        let path = git._private.path().to_owned();
        assert!(!format!("{:?}", git.command).contains("test-$TOKEN"));
        let mut process = git
            .command
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        process
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=example.test\n\n")
            .await
            .unwrap();
        let out = process.wait_with_output().await.unwrap();
        assert!(out.status.success());
        let response = String::from_utf8(out.stdout).unwrap();
        assert!(response.contains("username=dev\npassword=test-$TOKEN\n"));
        drop(git);
        assert!(!path.exists());
    }

    #[test]
    fn reject_mismatched_credential_and_remote() {
        let mut repo = Repository {
            repo_url: "https://example.org/team/project.git".into(),
            base_ref: "main".into(),
            shallow: false,
            auth: Auth::SshKey,
            secret_id: Some("key".into()),
            username: String::new(),
        };
        assert!(repo.validate().is_err());
        repo.auth = Auth::Token;
        repo.username = "user".into();
        repo.validate().unwrap();
        repo.repo_url = "ssh://git@example.org/team/project.git".into();
        assert!(repo.validate().is_err());
        for url in [
            "file:///bad",
            "ext::cmd",
            "other::cmd",
            "./local",
            "--help",
            "https://user:password@example.org/repo",
            "https://example.org/repo?token=secret",
            "ssh://-bad/repo",
        ] {
            assert!(validate_git_repo_url(url).is_err(), "{url}");
        }
        for branch in [
            "--upload-pack",
            "invalid..rev",
            "x/.hidden",
            "a:b",
            "a\nb",
            "ref.lock",
        ] {
            assert!(validate_git_ref(branch).is_err());
        }
    }
}
