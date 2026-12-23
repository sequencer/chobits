//! Chobits federation agent framework library.

pub mod admin_tui;
pub mod cli;
pub mod config;
pub mod federation;
pub mod openbao;
pub mod predict;
pub mod sandbox;
pub mod spiffe;
pub mod supervisor;
pub mod worker;

use anyhow::{Context, Result};

pub fn init_logging(directives: &str) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_new(directives)
        .context("Invalid logging.filter or RUST_LOG directive")?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init()
        .map_err(|e| anyhow::anyhow!("Initializing tracing subscriber: {e}"))
}
