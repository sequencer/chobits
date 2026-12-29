//! Aigis owns mutable workspaces, Git and preview execution.
pub mod internal_rpc;
pub mod preview;
mod repositories;
pub mod workspace_fs;
pub mod workspace_service;
use chobits_protocol::{config, init_logging, spiffe};
