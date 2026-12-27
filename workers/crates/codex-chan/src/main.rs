//! CLI entrypoint for the Codex worker.

use chobits_core::{ConnectArgs, which};
use clap::Parser;
use codex_chan::CodexWorkerAdapter;
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Chobits Codex worker")]
enum Cli {
    Connect(ConnectArgs),
}

fn main() -> ExitCode {
    let Cli::Connect(args) = Cli::parse();
    args.run("codex", None, |cfg| {
        let setting = |name: &str, key: &str| {
            std::env::var(name)
                .ok()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    cfg.worker_section()?
                        .get("codex")?
                        .get(key)?
                        .as_str()
                        .map(str::to_owned)
                })
        };
        let binary = setting("CHOBITS_CODEX_BIN", "binary")
            .or_else(|| which("codex").map(|p| p.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "codex".to_owned());
        let approval = setting("CHOBITS_CODEX_APPROVAL_POLICY", "approval_policy")
            .unwrap_or_else(|| "never".to_owned());
        CodexWorkerAdapter::new(cfg.clone(), binary, approval, None)
    })
}
