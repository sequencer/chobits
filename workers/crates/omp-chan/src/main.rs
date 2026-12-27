//! CLI entrypoint for the Oh My Pi worker.

use chobits_core::ConnectArgs;
use clap::Parser;
use omp_chan::{
    OmpWorkerAdapter, default_omp_session_dir, default_omp_state_dirs, resolve_omp_binary,
};
use std::process::ExitCode;

#[derive(Parser)]
#[command(version, about = "Chobits Oh My Pi worker")]
enum Cli {
    Connect(ConnectArgs),
}

fn main() -> ExitCode {
    let Cli::Connect(args) = Cli::parse();
    let session_dir = default_omp_session_dir();
    let state_dirs = default_omp_state_dirs(&session_dir);
    args.run("omp", Some(&state_dirs), |cfg| {
        Ok(OmpWorkerAdapter::new(
            cfg.clone(),
            resolve_omp_binary(cfg),
            Some(session_dir),
        ))
    })
}
