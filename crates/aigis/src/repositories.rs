//! Git network operations use credentials scoped to a single checkout or probe.
use chobits_protocol::{
    service_boundaries::{GitCredentials, ProbeRepositoryResp},
    types::{FedError, FedResult},
    workspace::{validate_git_ref, validate_git_repo_url},
};
use std::io::Write;
use tokio::process::Command;
use zeroize::Zeroizing;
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

// The guard owns the private directory for exactly one network operation.
// Neither git's argument list nor the origin stored in .git/config contains secrets.
pub(crate) struct RemoteGit {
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

/// Execute `git ls-remote --symref` against a validated remote repository URL using an
/// operation-scoped credential (called by `WorkspaceService::probe_repository`).
pub(crate) async fn probe_remote_with_credential(
    repo_url: &str,
    credential: GitCredentials,
) -> FedResult<ProbeRepositoryResp> {
    let clean_url = validate_git_repo_url(repo_url)?;
    let mut git = RemoteGit::new(credential.into())?;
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
}
