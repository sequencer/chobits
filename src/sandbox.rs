//! Shared child-process environment scrubbing helpers and sandbox settings (`worker-spec.md` §5.1).

use std::path::PathBuf;
use tokio::process::Command;

/// Configuration forwarded to supervised worker processes for `bubblewrap` isolation.
#[derive(Debug, Clone)]
pub struct SandboxConfig {
    pub bwrap_bin: Option<String>,
    pub mask_paths: Vec<PathBuf>,
    pub harness_state_dirs: Vec<PathBuf>,
}

/// Returns true for environment variables holding SPIFFE, SPIRE, OpenBao, Vault, MCP config,
/// auth proxy tokens, database, or Chobits credentials that must never be inherited by child processes.
pub fn is_sensitive_sandbox_env(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    upper.contains("SPIFFE")
        || upper.contains("SPIRE")
        || upper.starts_with("BAO_")
        || upper.starts_with("VAULT_")
        || upper.starts_with("CHOBITS_BAO")
        || upper.starts_with("CHOBITS_MCP")
        || upper.starts_with("CHOBITS_TLS_")
        || upper.starts_with("CHOBITS_DATABASE_")
        || matches!(
            upper.as_str(),
            "CHOBITS_CONFIG_FILE"
                | "CHOBITS_WORKER_TOKEN"
                | "CHOBITS_WORKER_TOKEN_FILE"
                | "CHOBITS_AGENT_TOKEN"
                | "CHOBITS_AUTH_PROXY_TOKEN"
                | "CREDENTIALS_DIRECTORY"
                | "DATABASE_URL"
        )
}

/// Removes all sensitive Chobits, SPIFFE, SPIRE, OpenBao, MCP, auth proxy, and database env vars from a child command.
pub fn scrub_sensitive_child_env(cmd: &mut Command) {
    for (raw_key, _) in std::env::vars_os() {
        if raw_key.to_str().is_some_and(is_sensitive_sandbox_env) {
            cmd.env_remove(&raw_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::is_sensitive_sandbox_env;

    #[test]
    fn sensitive_sandbox_env_scrubber_filters_credentials_and_allows_normal_vars() {
        for sensitive in [
            "CHOBITS_CONFIG_FILE",
            "CHOBITS_SPIFFE_SOCKET",
            "CHOBITS_BAO_URL",
            "CHOBITS_MCP_SERVERS",
            "CHOBITS_WORKER_TOKEN",
            "CHOBITS_WORKER_TOKEN_FILE",
            "CHOBITS_AGENT_TOKEN",
            "CHOBITS_AUTH_PROXY_TOKEN",
            "chobits_auth_proxy_token",
            "CREDENTIALS_DIRECTORY",
            "credentials_directory",
            "CHOBITS_TLS_KEY",
            "CHOBITS_DATABASE_URL",
            "BAO_TOKEN",
            "DATABASE_URL",
            "vault_addr",
        ] {
            assert!(
                is_sensitive_sandbox_env(sensitive),
                "expected {sensitive} to be scrubbed"
            );
        }
        for allowed in ["PATH", "HOME", "CODEX_HOME", "RUST_LOG", "USER"] {
            assert!(
                !is_sensitive_sandbox_env(allowed),
                "expected {allowed} to remain allowed"
            );
        }
    }
}
