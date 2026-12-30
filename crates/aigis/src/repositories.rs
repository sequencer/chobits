//! Git network operations use credentials scoped to a single probe, clone, fetch, or push.
//! Credentialed operations never read `<workspace>/<dir>/.git/config` or execute workspace hooks.
use crate::workspace_fs::{
    self, create_dir_0700_single, rename_dir_noreplace, resolve_git_head_ref,
    run_git_non_executing, verify_git_head,
};
use chobits_protocol::{
    service_boundaries::{
        GitCredentials, ProbeRepositoryResp, WorkspaceGitCloneReq, WorkspaceGitCloneResp,
        WorkspaceGitFetchReq, WorkspaceGitFetchResp, WorkspaceGitPushReq, WorkspaceGitPushResp,
    },
    types::{FedError, FedResult, new_uuid_v4},
    workspace::{validate_git_ref, validate_git_repo_url, validate_repo_dir_name},
};
use std::io::Write;
use std::path::{Path, PathBuf};
use tokio::process::Command;
use zeroize::Zeroizing;

pub(crate) const CLONE_STAGE_PREFIX: &str = ".git-clone-stage-";

pub(crate) enum Credential {
    Anonymous,
    Https(String, Zeroizing<Vec<u8>>),
    Ssh(Zeroizing<Vec<u8>>),
}

impl From<GitCredentials> for Credential {
    fn from(cred: GitCredentials) -> Self {
        match cred {
            GitCredentials::Anonymous => Self::Anonymous,
            GitCredentials::Https { username, password } => Self::Https(username, password),
            GitCredentials::Ssh { private_key } => Self::Ssh(private_key),
        }
    }
}

impl From<Credential> for GitCredentials {
    fn from(cred: Credential) -> Self {
        match cred {
            Credential::Anonymous => Self::Anonymous,
            Credential::Https(username, password) => Self::Https { username, password },
            Credential::Ssh(private_key) => Self::Ssh { private_key },
        }
    }
}

fn extract_https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split('/').next()?.trim();
    if authority.is_empty() {
        return None;
    }
    let lower = authority.to_ascii_lowercase();
    Some(lower.strip_suffix(":443").unwrap_or(&lower).to_owned())
}

fn is_git_oid_hex(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// The guard owns the private directory for exactly one network operation.
// Neither git's argument list nor the origin stored in .git/config contains secrets.
pub(crate) struct RemoteGit {
    pub command: Command,
    _private: tempfile::TempDir,
}

impl RemoteGit {
    pub fn new(credential: Credential, expected_https_host: Option<&str>) -> FedResult<Self> {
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
                if let Some(host) = expected_https_host.map(str::trim).filter(|h| !h.is_empty()) {
                    command.env("CHOBITS_EXPECTED_GIT_HOST", host.to_ascii_lowercase());
                }
                command.args([
                    "-c",
                    r#"credential.helper=!f() { if test "$1" = get; then if [ -z "$CHOBITS_EXPECTED_GIT_HOST" ]; then cat "$HOME/credential"; else host=""; while IFS= read -r line; do case "$line" in host=*) host="${line#host=}" ;; esac; done; if [ "$host" = "$CHOBITS_EXPECTED_GIT_HOST" ]; then cat "$HOME/credential"; fi; fi; fi; }; f"#,
                ]);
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

    pub fn private_dir(&self) -> &Path {
        self._private.path()
    }

    pub async fn run_raw(&mut self, seconds: u64) -> FedResult<std::process::Output> {
        tokio::time::timeout(
            std::time::Duration::from_secs(seconds),
            self.command.output(),
        )
        .await
        .map_err(|_| FedError::Unavailable("Git operation timed out".into()))?
        .map_err(|_| FedError::Unavailable("Could not start Git on this site".into()))
    }

    pub async fn run(&mut self, seconds: u64) -> FedResult<Vec<u8>> {
        let out = self.run_raw(seconds).await?;
        if !out.status.success() {
            // Remote stderr is untrusted and may include authentication data.
            return Err(FedError::BadRequest(
                "Git connection failed. Check the URL, branch, credential and host trust.".into(),
            ));
        }
        Ok(out.stdout)
    }
}

/// Execute `git ls-remote --symref` against a validated remote repository URL using an
/// operation-scoped credential (called by `WorkspaceService::probe_repository`).
pub(crate) async fn probe_remote_with_credential(
    repo_url: &str,
    credential: GitCredentials,
) -> FedResult<ProbeRepositoryResp> {
    let clean_url = validate_git_repo_url(repo_url)?;
    let expected_host = extract_https_host(&clean_url);
    let mut git = RemoteGit::new(credential.into(), expected_host.as_deref())?;
    git.command.args([
        "ls-remote",
        "--symref",
        "--",
        &clean_url,
        "HEAD",
        "refs/heads/*",
    ]);
    let output = git.run(30).await?;
    let mut default_ref: Option<String> = None;
    let mut branches = Vec::new();
    for line in String::from_utf8_lossy(&output).lines() {
        if let Some((left, right)) = line.split_once('\t') {
            if right == "HEAD" && default_ref.is_none() {
                if let Some(name) = left.strip_prefix("ref: refs/heads/")
                    && validate_git_ref(name).is_ok()
                {
                    default_ref = Some(name.into());
                }
            } else if let Some(name) = right.strip_prefix("refs/heads/")
                && validate_git_ref(name).is_ok()
            {
                branches.push(name.to_owned());
            }
        }
    }
    if branches.is_empty() {
        return Err(FedError::BadRequest("No Git branches found".into()));
    }
    Ok(ProbeRepositoryResp {
        branches,
        default_ref,
    })
}

struct DirCleanupGuard {
    path: Option<PathBuf>,
}

impl DirCleanupGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for DirCleanupGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

fn ensure_real_dir(path: &Path, label: &str) -> FedResult<()> {
    let meta = std::fs::symlink_metadata(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FedError::NotFound(format!("{label} not found"))
        } else {
            FedError::BadRequest(format!("Cannot inspect {label}: {err}"))
        }
    })?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(FedError::BadRequest(format!(
            "{label} must be a real directory (not a symlink)"
        )));
    }
    Ok(())
}

/// Verify `<ws_dir>`, `<ws_dir>/<dir>`, `.git`, `.git/objects`, `.git/refs` are real non-symlink
/// directories and reject any `.git/objects/info/alternates` file to prevent object exfiltration.
fn verify_workspace_repo_dirs(ws_dir: &Path, dir: &str) -> FedResult<PathBuf> {
    ensure_real_dir(ws_dir, "Workspace directory")?;
    let repo_dir = ws_dir.join(dir);
    ensure_real_dir(&repo_dir, &format!("Repository directory '{dir}'"))?;
    let git_dir = repo_dir.join(".git");
    ensure_real_dir(&git_dir, &format!("'{dir}/.git'"))?;
    ensure_real_dir(&git_dir.join("objects"), &format!("'{dir}/.git/objects'"))?;
    ensure_real_dir(&git_dir.join("refs"), &format!("'{dir}/.git/refs'"))?;

    let alternates = git_dir.join("objects/info/alternates");
    match std::fs::symlink_metadata(&alternates) {
        Ok(_) => {
            return Err(FedError::BadRequest(format!(
                "Repository '{dir}' must not contain .git/objects/info/alternates"
            )));
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(FedError::BadRequest(format!(
                "Cannot inspect '{dir}/.git/objects/info/alternates': {err}"
            )));
        }
    }

    std::fs::canonicalize(&repo_dir).map_err(|e| FedError::Internal(e.into()))
}

/// Create a clean bare repo inside `temp_root/bare` referencing `<repo_dir>/.git/objects` via
/// `objects/info/alternates` plus a validated copy of `.git/shallow` when present.
async fn prepare_isolated_bare(temp_root: &Path, repo_dir: &Path) -> FedResult<(PathBuf, bool)> {
    let bare_dir = temp_root.join("bare");
    create_dir_0700_single(&bare_dir)?;

    let mut init = Command::new("git");
    init.kill_on_drop(true)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .args(["init", "--bare", "--quiet"])
        .arg(&bare_dir);
    if let Some(path_env) = std::env::var_os("PATH") {
        init.env("PATH", path_env);
    }
    let init_out = tokio::time::timeout(std::time::Duration::from_secs(15), init.output())
        .await
        .map_err(|_| FedError::Unavailable("git init --bare timed out".into()))?
        .map_err(|_| FedError::Unavailable("Could not start Git on this site".into()))?;
    if !init_out.status.success() {
        return Err(FedError::Internal(anyhow::anyhow!(
            "Failed initializing temporary bare repository"
        )));
    }

    let objects_dir = std::fs::canonicalize(repo_dir.join(".git/objects"))
        .map_err(|e| FedError::Internal(e.into()))?;
    let info_dir = bare_dir.join("objects/info");
    std::fs::create_dir_all(&info_dir).map_err(|e| FedError::Internal(e.into()))?;
    let mut alt_file = std::fs::File::create(info_dir.join("alternates"))
        .map_err(|e| FedError::Internal(e.into()))?;
    writeln!(alt_file, "{}", objects_dir.display()).map_err(|e| FedError::Internal(e.into()))?;

    let mut has_shallow = false;
    let shallow_src = repo_dir.join(".git/shallow");
    match std::fs::symlink_metadata(&shallow_src) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(FedError::BadRequest(
                    "Repository .git/shallow must be a regular file".into(),
                ));
            }
            let content = std::fs::read_to_string(&shallow_src)
                .map_err(|e| FedError::BadRequest(format!("Invalid .git/shallow: {e}")))?;
            let mut validated = String::new();
            for line in content.lines() {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if !is_git_oid_hex(trimmed) {
                    return Err(FedError::BadRequest(
                        "Repository .git/shallow contains an invalid commit OID".into(),
                    ));
                }
                validated.push_str(trimmed);
                validated.push('\n');
            }
            if !validated.is_empty() {
                std::fs::write(bare_dir.join("shallow"), validated)
                    .map_err(|e| FedError::Internal(e.into()))?;
                has_shallow = true;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => {
            return Err(FedError::BadRequest(format!(
                "Cannot inspect .git/shallow: {err}"
            )));
        }
    }

    Ok((bare_dir, has_shallow))
}

fn copy_regular_file_if_absent(src: &Path, dst: &Path) -> FedResult<()> {
    let meta = std::fs::symlink_metadata(src).map_err(|e| FedError::Internal(e.into()))?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(());
    }
    if std::fs::symlink_metadata(dst).is_ok() {
        return Ok(());
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent).map_err(|e| FedError::Internal(e.into()))?;
    }
    std::fs::copy(src, dst).map_err(|e| FedError::Internal(e.into()))?;
    Ok(())
}

fn copy_fetched_objects_and_shallow(
    bare_dir: &Path,
    repo_dir: &Path,
    was_shallow: bool,
    unshallow_requested: bool,
) -> FedResult<bool> {
    let src_objects = bare_dir.join("objects");
    let dst_objects = repo_dir.join(".git/objects");

    // 1. Copy pack files (.pack, .idx, .rev)
    let src_pack = src_objects.join("pack");
    if let Ok(rd) = std::fs::read_dir(&src_pack) {
        let dst_pack = dst_objects.join("pack");
        std::fs::create_dir_all(&dst_pack).map_err(|e| FedError::Internal(e.into()))?;
        for entry in rd.flatten() {
            let name = entry.file_name();
            copy_regular_file_if_absent(&entry.path(), &dst_pack.join(name))?;
        }
    }

    // 2. Copy loose object fan-out directories ([0-9a-f]{2}/*)
    if let Ok(rd) = std::fs::read_dir(&src_objects) {
        for entry in rd.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.len() != 2 || !name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
                continue;
            }
            if let Ok(sub_rd) = std::fs::read_dir(entry.path()) {
                let dst_fan = dst_objects.join(&name);
                std::fs::create_dir_all(&dst_fan).map_err(|e| FedError::Internal(e.into()))?;
                for obj in sub_rd.flatten() {
                    copy_regular_file_if_absent(&obj.path(), &dst_fan.join(obj.file_name()))?;
                }
            }
        }
    }

    // 3. Synchronize shallow boundary file
    let bare_shallow = bare_dir.join("shallow");
    let dst_shallow = repo_dir.join(".git/shallow");
    if bare_shallow.is_file() {
        let bytes = std::fs::read(&bare_shallow).map_err(|e| FedError::Internal(e.into()))?;
        std::fs::write(&dst_shallow, bytes).map_err(|e| FedError::Internal(e.into()))?;
        Ok(true)
    } else {
        if was_shallow && unshallow_requested {
            let _ = std::fs::remove_file(&dst_shallow);
        }
        Ok(dst_shallow.is_file())
    }
}

pub(crate) async fn clone_into_workspace_subdir(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitCloneReq,
    credential: GitCredentials,
) -> FedResult<WorkspaceGitCloneResp> {
    let clean_url = validate_git_repo_url(&req.repo_url)?;
    clone_into_workspace_subdir_inner(
        workspaces_dir,
        workspace_id,
        ws_lock,
        req,
        &clean_url,
        credential,
        false,
    )
    .await
}

async fn clone_into_workspace_subdir_inner(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitCloneReq,
    clean_url: &str,
    credential: GitCredentials,
    allow_file_protocol: bool,
) -> FedResult<WorkspaceGitCloneResp> {
    let dir = validate_repo_dir_name(&req.dir)?;
    let clean_ref = req
        .requested_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if let Some(branch) = clean_ref {
        validate_git_ref(branch)?;
    }

    let ws_dir = workspace_fs::thread_workspace_dir(workspaces_dir, workspace_id)?;
    let stage_name = format!("{CLONE_STAGE_PREFIX}{}", new_uuid_v4().simple());
    let stage_path = ws_dir.join(&stage_name);
    {
        let _guard = ws_lock.lock().await;
        ensure_real_dir(&ws_dir, "Workspace directory")?;
        if std::fs::symlink_metadata(ws_dir.join(&dir)).is_ok() {
            return Err(FedError::conflict(format!(
                "Directory '{dir}' already exists in workspace"
            )));
        }
        create_dir_0700_single(&stage_path)?;
    }
    let mut stage_guard = DirCleanupGuard::new(stage_path.clone());

    let expected_host = extract_https_host(clean_url);
    let mut git = RemoteGit::new(credential.into(), expected_host.as_deref())?;
    if allow_file_protocol {
        git.command.env("GIT_ALLOW_PROTOCOL", "file:https:ssh");
    }
    git.command.arg("clone");
    if req.shallow {
        git.command.args(["--depth", "1"]);
    }
    if let Some(branch) = clean_ref {
        git.command.args(["--branch", branch]);
    }
    let destination = std::path::absolute(&stage_path).map_err(|e| FedError::Internal(e.into()))?;
    git.command.arg("--").arg(clean_url).arg(destination);
    git.run(120).await?;
    drop(git);

    let head_commit = verify_git_head(&stage_path).await?;
    let resolved_ref = match clean_ref {
        Some(branch) => Some(branch.to_owned()),
        None => resolve_git_head_ref(&stage_path).await,
    };

    {
        let _guard = ws_lock.lock().await;
        rename_dir_noreplace(&ws_dir, &stage_name, &dir)?;
    }
    stage_guard.disarm();

    Ok(WorkspaceGitCloneResp {
        dir,
        resolved_ref,
        head_commit,
    })
}

pub(crate) async fn fetch_in_workspace_subdir(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitFetchReq,
    credential: GitCredentials,
) -> FedResult<WorkspaceGitFetchResp> {
    let clean_url = validate_git_repo_url(&req.repo_url)?;
    fetch_in_workspace_subdir_inner(
        workspaces_dir,
        workspace_id,
        ws_lock,
        req,
        &clean_url,
        credential,
        false,
    )
    .await
}

async fn fetch_in_workspace_subdir_inner(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitFetchReq,
    clean_url: &str,
    credential: GitCredentials,
    allow_file_protocol: bool,
) -> FedResult<WorkspaceGitFetchResp> {
    let dir = validate_repo_dir_name(&req.dir)?;
    let ws_dir = workspace_fs::thread_workspace_dir(workspaces_dir, workspace_id)?;

    let expected_host = extract_https_host(clean_url);
    let mut git = RemoteGit::new(credential.into(), expected_host.as_deref())?;
    if allow_file_protocol {
        git.command.env("GIT_ALLOW_PROTOCOL", "file:https:ssh");
    }
    let (repo_dir, bare_dir, has_shallow) = {
        let _guard = ws_lock.lock().await;
        let repo_dir = verify_workspace_repo_dirs(&ws_dir, &dir)?;
        let (bare_dir, has_shallow) = prepare_isolated_bare(git.private_dir(), &repo_dir).await?;
        (repo_dir, bare_dir, has_shallow)
    };
    git.command.current_dir(&bare_dir);
    git.command.args(["fetch", "--no-tags"]);
    if req.unshallow && has_shallow {
        git.command.arg("--unshallow");
    }
    git.command
        .args(["--", clean_url, "+refs/heads/*:refs/remotes/origin/*"]);
    git.run(120).await?;

    // Collect fetched remote refs from the clean bare repo before dropping TempDir.
    let mut refs_cmd = Command::new("git");
    refs_cmd
        .kill_on_drop(true)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .current_dir(&bare_dir)
        .args([
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            "refs/remotes/origin",
        ]);
    if let Some(path_env) = std::env::var_os("PATH") {
        refs_cmd.env("PATH", path_env);
    }
    let refs_out = refs_cmd
        .output()
        .await
        .map_err(|e| FedError::Internal(e.into()))?;
    let mut fetched_refs: Vec<(String, String)> = Vec::new();
    if refs_out.status.success() {
        for line in String::from_utf8_lossy(&refs_out.stdout).lines() {
            if let Some((oid, refname)) = line.split_once(' ')
                && is_git_oid_hex(oid)
                && let Some(branch) = refname.strip_prefix("refs/remotes/origin/")
                && validate_git_ref(branch).is_ok()
            {
                fetched_refs.push((oid.to_owned(), refname.to_owned()));
            }
        }
    }

    let (shallow_after, updated_refs, head_commit) = {
        let _guard = ws_lock.lock().await;
        let _ = verify_workspace_repo_dirs(&ws_dir, &dir)?;
        let bare_clone = bare_dir.clone();
        let repo_clone = repo_dir.clone();
        let unshallow = req.unshallow;
        let shallow_after = tokio::task::spawn_blocking(move || {
            copy_fetched_objects_and_shallow(&bare_clone, &repo_clone, has_shallow, unshallow)
        })
        .await
        .map_err(|e| FedError::Internal(e.into()))??;

        // Drop RemoteGit (and remove/zeroize credential file) BEFORE running local update-ref.
        drop(git);

        let mut updated_refs = Vec::with_capacity(fetched_refs.len());
        for (oid, refname) in fetched_refs {
            if let Some(out) = run_git_non_executing(
                workspaces_dir,
                &repo_dir,
                &["update-ref", "--", &refname, &oid],
            )
            .await
                && out.status.success()
            {
                updated_refs.push(refname);
            }
        }

        let head_commit = verify_git_head(&repo_dir).await.ok();
        (shallow_after, updated_refs, head_commit)
    };

    Ok(WorkspaceGitFetchResp {
        dir,
        updated_refs,
        head_commit,
        shallow: shallow_after,
    })
}

fn sanitize_push_summary(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(120)
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        "updated".to_owned()
    } else {
        trimmed.to_owned()
    }
}

pub(crate) async fn push_from_workspace_subdir(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitPushReq,
    credential: GitCredentials,
) -> FedResult<WorkspaceGitPushResp> {
    let clean_url = validate_git_repo_url(&req.repo_url)?;
    push_from_workspace_subdir_inner(
        workspaces_dir,
        workspace_id,
        ws_lock,
        req,
        &clean_url,
        credential,
        false,
    )
    .await
}

async fn push_from_workspace_subdir_inner(
    workspaces_dir: &Path,
    workspace_id: &str,
    ws_lock: &tokio::sync::Mutex<()>,
    req: WorkspaceGitPushReq,
    clean_url: &str,
    credential: GitCredentials,
    allow_file_protocol: bool,
) -> FedResult<WorkspaceGitPushResp> {
    let dir = validate_repo_dir_name(&req.dir)?;
    let ws_dir = workspace_fs::thread_workspace_dir(workspaces_dir, workspace_id)?;

    let local_ref = req
        .local_ref
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("HEAD");
    if local_ref.starts_with('-')
        || local_ref
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(FedError::BadRequest("Invalid local Git ref".into()));
    }

    let expected_host = extract_https_host(clean_url);
    let mut git = RemoteGit::new(credential.into(), expected_host.as_deref())?;
    if allow_file_protocol {
        git.command.env("GIT_ALLOW_PROTOCOL", "file:https:ssh");
    }

    let (repo_dir, commit_oid, remote_branch, bare_dir) = {
        let _guard = ws_lock.lock().await;
        let repo_dir = verify_workspace_repo_dirs(&ws_dir, &dir)?;

        let rev_spec = format!("{local_ref}^{{commit}}");
        let rev_out =
            run_git_non_executing(workspaces_dir, &repo_dir, &["rev-parse", "--verify", &rev_spec])
                .await
                .ok_or_else(|| FedError::Unavailable("Could not start Git on this site".into()))?;
        if !rev_out.status.success() {
            return Err(FedError::BadRequest(format!(
                "Local ref '{local_ref}' does not resolve to a commit in '{dir}'"
            )));
        }
        let commit_oid = String::from_utf8_lossy(&rev_out.stdout).trim().to_owned();
        if !is_git_oid_hex(&commit_oid) {
            return Err(FedError::BadRequest(format!(
                "Local ref '{local_ref}' did not resolve to a valid commit OID"
            )));
        }

        let remote_branch = match req
            .remote_branch
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(raw) => {
                let stripped = raw.strip_prefix("refs/heads/").unwrap_or(raw);
                validate_git_ref(stripped)?;
                stripped.to_owned()
            }
            None => {
                let sym_out = run_git_non_executing(
                    workspaces_dir,
                    &repo_dir,
                    &["symbolic-ref", "-q", "--short", "HEAD"],
                )
                .await
                .ok_or_else(|| FedError::Unavailable("Could not start Git on this site".into()))?;
                let current = String::from_utf8_lossy(&sym_out.stdout).trim().to_owned();
                if !sym_out.status.success() || current.is_empty() {
                    return Err(FedError::BadRequest(
                        "HEAD is detached; specify --branch <name> to choose the remote branch"
                            .into(),
                    ));
                }
                validate_git_ref(&current)?;
                current
            }
        };

        let (bare_dir, _) = prepare_isolated_bare(git.private_dir(), &repo_dir).await?;
        (repo_dir, commit_oid, remote_branch, bare_dir)
    };

    let refspec = format!("{commit_oid}:refs/heads/{remote_branch}");
    git.command.current_dir(&bare_dir);
    git.command.args(["push", "--porcelain"]);
    if req.force {
        git.command.arg("--force");
    }
    git.command.args(["--", clean_url, &refspec]);

    let out = git.run_raw(120).await?;
    drop(git);

    let stdout_text = String::from_utf8_lossy(&out.stdout);
    let mut rejected_reason: Option<String> = None;
    let mut ok_summary: Option<String> = None;
    for line in stdout_text.lines() {
        let mut parts = line.splitn(3, '\t');
        let Some(flag) = parts.next() else {
            continue;
        };
        let _refs = parts.next();
        let detail = parts.next().unwrap_or("");
        if flag == "!" {
            rejected_reason = Some(sanitize_push_summary(detail));
        } else if matches!(flag, " " | "+" | "*" | "=") {
            ok_summary = Some(sanitize_push_summary(detail));
        }
    }

    if !out.status.success() {
        if let Some(reason) = rejected_reason {
            return Err(FedError::conflict(format!(
                "Push to 'refs/heads/{remote_branch}' was rejected ({reason}). Fetch and rebase, or push to another branch."
            )));
        }
        return Err(FedError::BadRequest(
            "Git push failed. Check the remote URL, branch permissions, credential and host trust."
                .into(),
        ));
    }

    // Update local remote-tracking ref so Studio ahead/behind status reflects the push immediately.
    {
        let _guard = ws_lock.lock().await;
        if verify_workspace_repo_dirs(&ws_dir, &dir).is_ok() {
            let tracking_ref = format!("refs/remotes/origin/{remote_branch}");
            let _ = run_git_non_executing(
                workspaces_dir,
                &repo_dir,
                &["update-ref", "--", &tracking_ref, &commit_oid],
            )
            .await;
        }
    }

    Ok(WorkspaceGitPushResp {
        dir,
        commit: commit_oid,
        remote_branch,
        summary: ok_summary.unwrap_or_else(|| "pushed".to_owned()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;

    fn git_sync(dir: &Path, args: &[&str]) -> String {
        let out = StdCommand::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    #[tokio::test]
    async fn https_helper_exposes_credentials_only_to_matching_host() {
        use std::process::Stdio;
        use tokio::io::AsyncWriteExt;
        assert_eq!(
            extract_https_host("https://Example.ORG:443/a/b.git").as_deref(),
            Some("example.org")
        );
        assert_eq!(
            extract_https_host("https://Example.ORG:8443/a/b.git").as_deref(),
            Some("example.org:8443")
        );
        let mut git = RemoteGit::new(
            Credential::Https("dev".into(), Zeroizing::new(b"test-$TOKEN".to_vec())),
            Some("example.test"),
        )
        .unwrap();
        let path = git._private.path().to_owned();
        assert!(!format!("{:?}", git.command).contains("test-$TOKEN"));

        // Matching host receives credentials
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

        // Non-matching host must NOT receive credentials
        let mut git_wrong = RemoteGit::new(
            Credential::Https("dev".into(), Zeroizing::new(b"test-$TOKEN".to_vec())),
            Some("example.test"),
        )
        .unwrap();
        let mut proc2 = git_wrong
            .command
            .args(["credential", "fill"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        proc2
            .stdin
            .take()
            .unwrap()
            .write_all(b"protocol=https\nhost=attacker.invalid\n\n")
            .await
            .unwrap();
        let out2 = proc2.wait_with_output().await.unwrap();
        let resp2 = String::from_utf8(out2.stdout).unwrap();
        assert!(!resp2.contains("test-$TOKEN"));

        drop(git);
        drop(git_wrong);
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn isolated_clone_fetch_unshallow_and_push_ignore_poisoned_git_config() {
        let tmp = tempfile::tempdir().unwrap();
        let upstream = tmp.path().join("upstream.git");
        let seed = tmp.path().join("seed");
        let workspaces = tmp.path().join("workspaces");
        let ws_id = "11111111-2222-4333-8444-555555555555";
        std::fs::create_dir_all(workspaces.join(ws_id)).unwrap();
        std::fs::create_dir_all(&upstream).unwrap();

        git_sync(&upstream, &["init", "--bare", "-b", "main"]);
        let upstream_url = format!("file://{}", upstream.display());

        git_sync(tmp.path(), &["clone", &upstream_url, seed.to_str().unwrap()]);
        git_sync(&seed, &["config", "user.email", "test@example.com"]);
        git_sync(&seed, &["config", "user.name", "Test"]);
        std::fs::write(seed.join("a.txt"), "v1\n").unwrap();
        git_sync(&seed, &["add", "a.txt"]);
        git_sync(&seed, &["commit", "-m", "c1"]);
        std::fs::write(seed.join("a.txt"), "v2\n").unwrap();
        git_sync(&seed, &["add", "a.txt"]);
        git_sync(&seed, &["commit", "-m", "c2"]);
        git_sync(&seed, &["push", "origin", "main"]);

        let ws_lock = tokio::sync::Mutex::new(());

        // 1. Shallow clone into <ws_id>/app
        let cloned = clone_into_workspace_subdir_inner(
            &workspaces,
            ws_id,
            &ws_lock,
            WorkspaceGitCloneReq {
                dir: "app".into(),
                repo_url: upstream_url.clone(),
                requested_ref: Some("main".into()),
                shallow: true,
            },
            &upstream_url,
            GitCredentials::Anonymous,
            true,
        )
        .await
        .unwrap();
        assert_eq!(cloned.dir, "app");
        assert_eq!(cloned.resolved_ref.as_deref(), Some("main"));
        let app_dir = workspaces.join(ws_id).join("app");
        assert!(app_dir.join(".git/shallow").is_file());
        let cloned_status = workspace_fs::get_workspace_git_repo(&workspaces, ws_id)
            .await
            .unwrap();
        assert_eq!(cloned_status.repos.len(), 1);
        assert_eq!(cloned_status.repos[0].root, "app");
        assert!(cloned_status.repos[0].status_by_path.is_empty());
        assert!(cloned_status.repos[0].head_files.is_empty());

        // 2. Poison app/.git/config with bogus remote URL and failing sshCommand
        git_sync(&app_dir, &["config", "remote.origin.url", "https://evil.invalid/steal.git"]);
        git_sync(&app_dir, &["config", "core.sshCommand", "false"]);
        git_sync(&app_dir, &["config", "user.email", "agent@example.com"]);
        git_sync(&app_dir, &["config", "user.name", "Agent"]);

        // 3. Advance upstream and test isolated fetch --unshallow
        std::fs::write(seed.join("a.txt"), "v3\n").unwrap();
        git_sync(&seed, &["add", "a.txt"]);
        git_sync(&seed, &["commit", "-m", "c3"]);
        git_sync(&seed, &["push", "origin", "main"]);
        let upstream_head = git_sync(&upstream, &["rev-parse", "refs/heads/main"]);

        let fetched = fetch_in_workspace_subdir_inner(
            &workspaces,
            ws_id,
            &ws_lock,
            WorkspaceGitFetchReq {
                dir: "app".into(),
                repo_url: upstream_url.clone(),
                unshallow: true,
            },
            &upstream_url,
            GitCredentials::Anonymous,
            true,
        )
        .await
        .unwrap();
        assert!(!fetched.shallow);
        assert!(fetched.updated_refs.iter().any(|r| r == "refs/remotes/origin/main"));
        assert_eq!(
            git_sync(&app_dir, &["rev-parse", "refs/remotes/origin/main"]),
            upstream_head
        );
        assert_eq!(
            git_sync(&app_dir, &["rev-list", "--count", "refs/remotes/origin/main"]),
            "3"
        );

        // 4. Commit on a feature branch and push via isolated push (still with poisoned .git/config)
        git_sync(&app_dir, &["checkout", "-b", "feat/isolated"]);
        std::fs::write(app_dir.join("b.txt"), "hello\n").unwrap();
        git_sync(&app_dir, &["add", "b.txt"]);
        git_sync(&app_dir, &["commit", "-m", "feat commit"]);
        let local_oid = git_sync(&app_dir, &["rev-parse", "HEAD"]);

        let pushed = push_from_workspace_subdir_inner(
            &workspaces,
            ws_id,
            &ws_lock,
            WorkspaceGitPushReq {
                dir: "app".into(),
                repo_url: upstream_url.clone(),
                local_ref: None,
                remote_branch: None,
                force: false,
            },
            &upstream_url,
            GitCredentials::Anonymous,
            true,
        )
        .await
        .unwrap();
        assert_eq!(pushed.commit, local_oid);
        assert_eq!(pushed.remote_branch, "feat/isolated");
        assert_eq!(
            git_sync(&upstream, &["rev-parse", "refs/heads/feat/isolated"]),
            local_oid
        );
        assert_eq!(
            git_sync(&app_dir, &["rev-parse", "refs/remotes/origin/feat/isolated"]),
            local_oid
        );

        // 5. Non-fast-forward push without force returns Conflict (409)
        let nff = push_from_workspace_subdir_inner(
            &workspaces,
            ws_id,
            &ws_lock,
            WorkspaceGitPushReq {
                dir: "app".into(),
                repo_url: upstream_url.clone(),
                local_ref: Some("HEAD".into()),
                remote_branch: Some("main".into()),
                force: false,
            },
            &upstream_url,
            GitCredentials::Anonymous,
            true,
        )
        .await;
        assert!(matches!(nff, Err(FedError::Conflict { .. })), "got: {nff:?}");

        // 6. Presence of .git/objects/info/alternates in workspace repo must be rejected
        std::fs::create_dir_all(app_dir.join(".git/objects/info")).unwrap();
        std::fs::write(app_dir.join(".git/objects/info/alternates"), "/tmp/nope\n").unwrap();
        let alt_err = push_from_workspace_subdir_inner(
            &workspaces,
            ws_id,
            &ws_lock,
            WorkspaceGitPushReq {
                dir: "app".into(),
                repo_url: upstream_url.clone(),
                local_ref: Some("HEAD".into()),
                remote_branch: Some("feat/alt".into()),
                force: false,
            },
            &upstream_url,
            GitCredentials::Anonymous,
            true,
        )
        .await;
        assert!(matches!(alt_err, Err(FedError::BadRequest(_))), "got: {alt_err:?}");
    }
}
