//! Chobits federation agent framework library.

pub mod admin_tui;
pub mod cli;
pub mod federation;
pub mod predict;
pub mod worker;

pub use chobits_protocol::{config, init_logging, spiffe};

#[cfg(test)]
extern crate self as chobits;
#[cfg(test)]
#[path = "../tests/common/services.rs"]
mod test_services;
