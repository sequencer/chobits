//! Shared command-line options and startup sequence for independent workers.

use crate::config::load_runtime_config;
use crate::runtime::ClaimLoopOptions;
use crate::{
    BtwWorkerWrapper, EXIT_PREFLIGHT_FAILED, HarnessAdapter, WorkerClient, WorkerConfig,
    WorkerError, init_logging, worker_claim_loop,
};
use clap::Args;
use std::collections::HashMap;
use std::process::ExitCode;
use std::sync::Arc;

/// Connect to a site's worker API and claim turns in the foreground.
#[derive(Debug, Args, Default)]
pub struct ConnectArgs {
    /// Worker API base URL. Overrides CHOBITS_SERVER_URL and worker.api_url.
    server_url: Option<String>,
    /// Read the worker credential from this file, overriding all other token sources.
    #[arg(long, value_name = "PATH")]
    token_file: Option<String>,
    /// Read this JSON configuration instead of CHOBITS_CONFIG_FILE or the default file.
    #[arg(long, value_name = "PATH")]
    config: Option<String>,
    /// Protect host files against accidental writes with a Bubblewrap mount namespace.
    #[arg(long)]
    fs_isolate: bool,
    /// Validate local settings and run harness preflight, then exit without polling.
    #[arg(long)]
    check: bool,
}

impl ConnectArgs {
    fn load_config(
        &self,
        harness: &str,
        state_dirs: Option<&[String]>,
        mut env: HashMap<String, String>,
    ) -> Result<WorkerConfig, WorkerError> {
        // Override the loader's private copy. Never export credentials or CLI paths to children.
        for (flag, key, value) in [
            ("SERVER_URL", "CHOBITS_SERVER_URL", &self.server_url),
            (
                "--token-file",
                "CHOBITS_WORKER_TOKEN_FILE",
                &self.token_file,
            ),
            ("--config", "CHOBITS_CONFIG_FILE", &self.config),
        ] {
            if let Some(value) = value {
                if value.trim().is_empty() {
                    return Err(WorkerError::Config(format!("{flag} must not be empty")));
                }
                env.insert(key.to_owned(), value.clone());
            }
        }
        if self.token_file.is_some() {
            env.remove("CHOBITS_WORKER_TOKEN");
        }
        let mut cfg = load_runtime_config(harness, state_dirs, &env)?;
        if self.fs_isolate {
            let binary = env
                .get("CHOBITS_BWRAP_BIN")
                .map(String::as_str)
                .filter(|value| !value.trim().is_empty())
                .or_else(|| cfg.file_cfg.get("sandbox")?.get("bwrap_bin")?.as_str())
                .unwrap_or("bwrap");
            cfg.bwrap_bin = Some(crate::sandbox::preflight_bwrap(binary)?);
        }
        Ok(cfg)
    }

    /// Both modes go through the same startup checks before any server request.
    pub fn run<A: HarnessAdapter + 'static>(
        self,
        harness: &str,
        state_dirs: Option<&[String]>,
        build_adapter: impl FnOnce(&WorkerConfig) -> Result<A, WorkerError>,
    ) -> ExitCode {
        match self.connect(harness, state_dirs, build_adapter) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("error: {err}");
                match err {
                    WorkerError::Preflight(_) => ExitCode::from(EXIT_PREFLIGHT_FAILED as u8),
                    _ => ExitCode::FAILURE,
                }
            }
        }
    }

    fn connect<A: HarnessAdapter + 'static>(
        &self,
        harness: &str,
        state_dirs: Option<&[String]>,
        build_adapter: impl FnOnce(&WorkerConfig) -> Result<A, WorkerError>,
    ) -> Result<(), WorkerError> {
        let cfg = self.load_config(harness, state_dirs, std::env::vars().collect())?;
        init_logging(cfg.log_filter())?;
        let client = WorkerClient::default_timeout(cfg.server_url.clone(), cfg.token.clone())?;
        let adapter = BtwWorkerWrapper(build_adapter(&cfg)?);
        match adapter.check_launch_preflight() {
            // A worker can accept account-slot logins without a global provider login.
            Err(WorkerError::ProviderLogin(detail)) => {
                tracing::warn!(harness, %detail, "No global login, account slots remain available");
            }
            other => other?,
        }
        if self.check {
            tracing::info!(harness = %cfg.harness_name, server = %cfg.server_url, "Worker preflight passed");
            adapter.shutdown();
            return Ok(());
        }
        worker_claim_loop(
            &cfg,
            Arc::new(client),
            Arc::new(adapter),
            ClaimLoopOptions::default(),
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[test]
    fn only_the_flag_enables_filesystem_isolation() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("config.json");
        fs::write(
            &file,
            r#"{"worker":{"sandbox":{"bubblewrap_binary":"/missing/file-bwrap"}}}"#,
        )
        .unwrap();
        let mut env = HashMap::from([
            ("CHOBITS_WORKER_TOKEN".into(), "test-token".into()),
            ("CHOBITS_CONFIG_FILE".into(), file.display().to_string()),
        ]);
        let mut args = ConnectArgs::default();
        assert!(
            args.load_config("codex", None, env.clone())
                .unwrap()
                .bwrap_bin
                .is_none()
        );
        args.fs_isolate = true;
        let err = args.load_config("codex", None, env.clone()).unwrap_err();
        assert!(matches!(err, WorkerError::Preflight(msg) if msg.contains("/missing/file-bwrap")));
        env.insert("CHOBITS_BWRAP_BIN".into(), "/missing/env-bwrap".into());
        let err = args.load_config("codex", None, env.clone()).unwrap_err();
        assert!(matches!(err, WorkerError::Preflight(msg) if msg.contains("/missing/env-bwrap")));
        args.fs_isolate = false;
        assert!(
            args.load_config("codex", None, env)
                .unwrap()
                .bwrap_bin
                .is_none()
        );
    }

    #[test]
    fn explicit_connection_settings_win_and_private_paths_are_masked() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let config = root.join("worker.json");
        let token = root.join("cli-token");
        let runtime = root.join("runtime");
        let proxy = root.join("studio");
        let settings = json!({
            "paths": { "runtime_dir": runtime },
            "site": { "auth_gateway": { "socket_path": proxy.join("studio.sock") } },
            "worker": {
                "api_url": "http://file:8787",
                "token_file": root.join("missing"),
                "max_concurrency": 3
            }
        });
        fs::write(&config, settings.to_string()).unwrap();
        fs::write(&token, "chosen\n").unwrap();
        let env = HashMap::from([
            (
                "CHOBITS_CONFIG_FILE".into(),
                root.join("absent").display().to_string(),
            ),
            ("CHOBITS_WORKER_TOKEN".into(), "env-token".into()),
            (
                "CHOBITS_WORKER_TOKEN_FILE".into(),
                "absent-token-file".into(),
            ),
            ("CHOBITS_SERVER_URL".into(), "http://env:8787".into()),
            ("CHOBITS_SANDBOX_MASK_PATHS".into(), String::new()),
        ]);
        let args = ConnectArgs {
            config: Some(config.display().to_string()),
            token_file: Some(token.display().to_string()),
            server_url: Some("https://cli:9999/".into()),
            fs_isolate: false,
            check: true,
        };
        let cfg = args.load_config("codex", None, env.clone()).unwrap();
        assert_eq!(cfg.server_url, "https://cli:9999");
        assert_eq!(cfg.token.as_deref(), Some("chosen"));
        assert_eq!(cfg.max_concurrency, 3);
        for path in [config, token.clone(), runtime, proxy] {
            assert!(
                cfg.sandbox_mask_paths.contains(&path.display().to_string()),
                "{path:?}"
            );
        }

        for invalid in ["", "invalid\ntoken"] {
            fs::write(&token, invalid).unwrap();
            assert!(args.load_config("codex", None, env.clone()).is_err());
        }
    }
}
