//! CLI subcommands for `chobits` (`serve`, `status`, `configure`, `peer`, `share`, help, version).

use crate::config::{
    ManagedWorkerSpec, Settings, default_config_path, default_state_dir, detect_site_features,
    is_trusted_proxy_peer, json_to_toml, parse_settings_str,
};
use crate::supervisor::find_executable;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServeArgs {
    pub config: Option<PathBuf>,
    pub listen: Option<String>,
    pub proxy_listen: Option<String>,
    pub trusted_proxies: Option<Vec<String>>,
    pub proxy_socket: Option<PathBuf>,
    pub no_proxy_socket: bool,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub site_id: Option<String>,
    pub no_workers: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigureArgs {
    pub config: Option<PathBuf>,
    pub site_id: Option<String>,
    pub description: Option<String>,
    pub public_url: Option<String>,
    pub listen: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub workspaces_dir: Option<PathBuf>,
    pub directory_url: Option<String>,
    pub codex_wrapper: Option<String>,
    pub codex_bin: Option<String>,
    pub omp_wrapper: Option<String>,
    pub omp_bin: Option<String>,
    pub agy_wrapper: Option<String>,
    pub agy_bin: Option<String>,
    pub non_interactive: bool,
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCommand {
    Pair {
        endpoint: String,
        server: Option<String>,
    },
    List {
        status: Option<String>,
        server: Option<String>,
    },
    Approve {
        id: String,
        server: Option<String>,
    },
    Reject {
        id: String,
        server: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareCommand {
    Grant {
        resource: String,
        grantee: String,
        server: Option<String>,
    },
    Revoke {
        id: String,
        server: Option<String>,
    },
    List {
        server: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatusArgs {
    pub config: Option<PathBuf>,
    pub env_file: Option<PathBuf>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve(ServeArgs),
    Status(StatusArgs),
    Configure(ConfigureArgs),
    Peer(PeerCommand),
    Share(ShareCommand),
    Help,
    Version,
}

pub fn help_text() -> &'static str {
    "\
Usage:
  chobits [serve] [OPTIONS]
  chobits status [--json] [--config <PATH>] [--env-file <PATH>]
  chobits configure [OPTIONS]
  chobits peer <pair|list|approve|reject> [ARGS] [OPTIONS]
  chobits share <grant|revoke|list> [ARGS] [OPTIONS]

Subcommands:
  serve                Start the Chobits server, embedded WebUI, and local workers (default)
  status               Validate configuration and probe live site listener readiness
  configure            Interactive/scripted wizard to write Chobits config JSON/TOML
  peer                 Manage SPIFFE federation peer pairing requests
  share                Manage same-site 1-hop resource shares

Serve Options:
  --config <PATH>            Path to TOML/JSON config file (default: CHOBITS_CONFIG_FILE, XDG config, or /etc/chobits)
  --listen <ADDR>            Worker/agent HTTP listen IP:port (default: 127.0.0.1:8787)
  --proxy-listen <ADDR>      Dedicated human/Studio proxy HTTP listen IP:port
  --trusted-proxy <IP/CIDR>  Trusted proxy peer IP or CIDR (repeatable/comma-separated; default deny)
  --proxy-socket <PATH>      Reverse-proxy Unix socket path (default: <runtime_dir>/proxy/http.sock)
  --no-proxy-socket          Disable the reverse-proxy Unix domain socket
  --state-dir <PATH>         State/database directory (default: ~/.local/share/chobits)
  --runtime-dir <PATH>       Ephemeral runtime directory (default: $XDG_RUNTIME_DIR/chobits or <state_dir>/run)
  --site-id <ID>             Site identifier (default: local)
  --no-workers               Do not spawn or supervise local worker wrappers

Configure Options:
  --config <PATH>            Target config file path (.toml or .json)
  --site-id <ID>             Local site identifier
  --description <TEXT>       Human description of site capabilities for discovery
  --public-url <URL>         Reachable peer HTTP(S) URL advertised to directory
  --listen <ADDR>            Local HTTP listen IP:port
  --state-dir <PATH>         State/database directory
  --workspaces-dir <PATH>    Per-conversation workspaces root directory
  --directory-url <URL>      Optional federation directory URL
  --codex-wrapper <PATH>     Codex worker wrapper executable or name
  --codex-bin <PATH>         Codex CLI binary path or name
  --omp-wrapper <PATH>       Oh My Pi worker wrapper executable or name
  --omp-bin <PATH>           Oh My Pi CLI (`omp`) binary path or name
  --agy-wrapper <PATH>       Antigravity worker wrapper executable or name
  --agy-bin <PATH>           Antigravity CLI (`agy`) binary path or name
  --non-interactive          Write configuration without interactive prompts
  --print                    Print generated config to stdout

Peer Subcommands:
  peer pair <ENDPOINT>       Initiate pairing with a remote peer site
  peer list [--status <S>]   List inbound/outbound peer pairing requests
  peer approve <ID>          Approve a pending peer pairing request
  peer reject <ID>           Reject a pending peer pairing request

Share Subcommands:
  share grant <RES> <GRANTEE>  Grant same-site 1-hop access to a resource
  share revoke <ID>            Revoke an existing resource share
  share list                   List visible resource shares

Control Options (peer, share):
  --server <URL>             Chobits proxy or server URL (default: http://127.0.0.1:8787)

General Options:
  -h, --help                 Show this help message
  -V, --version              Print version information
"
}

pub fn parse_args<I>(args: I) -> Result<CliCommand>
where
    I: IntoIterator<Item = OsString>,
{
    let items: Vec<String> = args
        .into_iter()
        .skip(1)
        .map(|raw| {
            raw.into_string()
                .map_err(|s| anyhow::anyhow!("Non-UTF-8 CLI argument: {s:?}"))
        })
        .collect::<Result<Vec<_>>>()?;

    if items.is_empty() {
        return Ok(CliCommand::Serve(ServeArgs::default()));
    }

    match items[0].as_str() {
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "-V" | "--version" => Ok(CliCommand::Version),
        "configure" => parse_configure(&items[1..]),
        "serve" => parse_serve(&items[1..]),
        "status" => parse_status(&items[1..]),
        "peer" => parse_peer(&items[1..]),
        "share" => parse_share(&items[1..]),
        first if first.starts_with('-') => parse_serve(&items),
        other => bail!("Unknown subcommand '{other}'. Run `chobits --help` for usage."),
    }
}

fn take_flag_value(
    arg: &str,
    items: &[String],
    idx: &mut usize,
) -> Result<Option<(String, String)>> {
    if let Some((flag, value)) = arg.split_once('=') {
        return Ok(Some((flag.to_owned(), value.to_owned())));
    }
    let Some(next) = items.get(*idx + 1) else {
        bail!("Missing value for option {arg}");
    };
    *idx += 1;
    Ok(Some((arg.to_owned(), next.clone())))
}

fn parse_serve(items: &[String]) -> Result<CliCommand> {
    let mut parsed = ServeArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--no-workers" => {
                parsed.no_workers = true;
            }
            "--no-proxy-socket" => {
                parsed.no_proxy_socket = true;
            }
            _ if arg.starts_with("--config")
                || arg.starts_with("--listen")
                || arg.starts_with("--proxy-listen")
                || arg.starts_with("--trusted-proxy")
                || arg.starts_with("--proxy-socket")
                || arg.starts_with("--state-dir")
                || arg.starts_with("--runtime-dir")
                || arg.starts_with("--site-id") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--listen" => parsed.listen = Some(val),
                    "--proxy-listen" => parsed.proxy_listen = Some(val),
                    "--trusted-proxy" => {
                        let list = parsed.trusted_proxies.get_or_insert_with(Vec::new);
                        for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            list.push(part.to_owned());
                        }
                    }
                    "--proxy-socket" => parsed.proxy_socket = Some(PathBuf::from(val)),
                    "--state-dir" => parsed.state_dir = Some(PathBuf::from(val)),
                    "--runtime-dir" => parsed.runtime_dir = Some(PathBuf::from(val)),
                    "--site-id" => parsed.site_id = Some(val),
                    _ => bail!("Unknown option '{flag}'. Run `chobits --help` for usage."),
                }
            }
            other => bail!("Unknown option '{other}' for `chobits serve`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Serve(parsed))
}

fn parse_status(items: &[String]) -> Result<CliCommand> {
    let mut parsed = StatusArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--json" => parsed.json = true,
            _ if arg.starts_with("--config") || arg.starts_with("--env-file") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--env-file" => parsed.env_file = Some(PathBuf::from(val)),
                    _ => bail!("Unknown option '{flag}' for `chobits status`."),
                }
            }
            other => bail!("Unknown option '{other}' for `chobits status`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Status(parsed))
}

fn parse_configure(items: &[String]) -> Result<CliCommand> {
    let mut parsed = ConfigureArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--non-interactive" => parsed.non_interactive = true,
            "--print" => parsed.print = true,
            _ if arg.starts_with("--config")
                || arg.starts_with("--site-id")
                || arg.starts_with("--description")
                || arg.starts_with("--public-url")
                || arg.starts_with("--listen")
                || arg.starts_with("--state-dir")
                || arg.starts_with("--workspaces-dir")
                || arg.starts_with("--directory-url")
                || arg.starts_with("--codex-wrapper")
                || arg.starts_with("--codex-bin")
                || arg.starts_with("--omp-wrapper")
                || arg.starts_with("--omp-bin")
                || arg.starts_with("--agy-wrapper")
                || arg.starts_with("--agy-bin") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--site-id" => parsed.site_id = Some(val),
                    "--description" => parsed.description = Some(val),
                    "--public-url" => parsed.public_url = Some(val),
                    "--listen" => parsed.listen = Some(val),
                    "--state-dir" => parsed.state_dir = Some(PathBuf::from(val)),
                    "--workspaces-dir" => parsed.workspaces_dir = Some(PathBuf::from(val)),
                    "--directory-url" => parsed.directory_url = Some(val),
                    "--codex-wrapper" => parsed.codex_wrapper = Some(val),
                    "--codex-bin" => parsed.codex_bin = Some(val),
                    "--omp-wrapper" => parsed.omp_wrapper = Some(val),
                    "--omp-bin" => parsed.omp_bin = Some(val),
                    "--agy-wrapper" => parsed.agy_wrapper = Some(val),
                    "--agy-bin" => parsed.agy_bin = Some(val),
                    _ => bail!("Unknown option '{flag}'. Run `chobits --help` for usage."),
                }
            }
            other => bail!("Unknown option '{other}' for `chobits configure`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Configure(parsed))
}

fn parse_peer(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!("Missing `chobits peer` subcommand (expected `pair`, `list`, `approve`, or `reject`).");
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    let mut server: Option<String> = None;
    let mut status: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut idx = 1usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with("--server") || arg.starts_with("--status") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--server" => server = Some(val),
                    "--status" => status = Some(val),
                    _ => bail!("Unknown option '{flag}' for `chobits peer {sub}`."),
                }
            }
            other if other.starts_with('-') => {
                bail!("Unknown option '{other}' for `chobits peer {sub}`.");
            }
            pos => positionals.push(pos.to_owned()),
        }
        idx += 1;
    }

    match sub.as_str() {
        "pair" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits peer pair <ENDPOINT> [--server <URL>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Pair {
                endpoint: positionals.remove(0),
                server,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!("Usage: chobits peer list [--status <STATUS>] [--server <URL>]");
            }
            Ok(CliCommand::Peer(PeerCommand::List { status, server }))
        }
        "approve" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits peer approve <ID> [--server <URL>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Approve {
                id: positionals.remove(0),
                server,
            }))
        }
        "reject" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits peer reject <ID> [--server <URL>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Reject {
                id: positionals.remove(0),
                server,
            }))
        }
        other => bail!(
            "Unknown `chobits peer` subcommand '{other}'. Expected `pair`, `list`, `approve`, or `reject`."
        ),
    }
}

fn parse_share(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!("Missing `chobits share` subcommand (expected `grant`, `revoke`, or `list`).");
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    let mut server: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut idx = 1usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with("--server") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--server" => server = Some(val),
                    _ => bail!("Unknown option '{flag}' for `chobits share {sub}`."),
                }
            }
            other if other.starts_with('-') => {
                bail!("Unknown option '{other}' for `chobits share {sub}`.");
            }
            pos => positionals.push(pos.to_owned()),
        }
        idx += 1;
    }

    match sub.as_str() {
        "grant" => {
            if positionals.len() != 2 {
                bail!("Usage: chobits share grant <RESOURCE> <GRANTEE> [--server <URL>]");
            }
            let resource = positionals.remove(0);
            let grantee = positionals.remove(0);
            Ok(CliCommand::Share(ShareCommand::Grant {
                resource,
                grantee,
                server,
            }))
        }
        "revoke" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits share revoke <ID> [--server <URL>]");
            }
            Ok(CliCommand::Share(ShareCommand::Revoke {
                id: positionals.remove(0),
                server,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!("Usage: chobits share list [--server <URL>]");
            }
            Ok(CliCommand::Share(ShareCommand::List { server }))
        }
        other => bail!(
            "Unknown `chobits share` subcommand '{other}'. Expected `grant`, `revoke`, or `list`."
        ),
    }
}

pub fn runtime_wrapper_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        dirs.push(parent.to_path_buf());
    }
    dirs.push(PathBuf::from("workers/target/debug"));
    dirs.push(PathBuf::from("workers/target/release"));
    dirs
}

fn prompt_value(
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
    label: &str,
    default: &str,
) -> Result<String> {
    if default.is_empty() {
        write!(writer, "{label}: ")?;
    } else {
        write!(writer, "{label} [{default}]: ")?;
    }
    writer.flush()?;
    let mut line = String::new();
    let bytes = reader.read_line(&mut line)?;
    if bytes == 0 {
        return Ok(default.to_owned());
    }
    let trimmed = line.trim();
    if trimmed.is_empty() {
        Ok(default.to_owned())
    } else {
        Ok(trimmed.to_owned())
    }
}

fn non_empty(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

pub fn run_configure(
    args: ConfigureArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<PathBuf> {
    let env_cfg = std::env::var_os("CHOBITS_CONFIG_FILE")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let target_path = args
        .config
        .clone()
        .or(env_cfg)
        .or_else(default_config_path)
        .unwrap_or_else(|| PathBuf::from(".chobits/config.json"));

    let existing_site = if target_path.is_file() {
        let raw = std::fs::read_to_string(&target_path)
            .with_context(|| format!("Reading existing config {}", target_path.display()))?;
        let parsed: Settings = parse_settings_str(&raw, Some(&target_path))
            .with_context(|| format!("Parsing existing config {}", target_path.display()))?;
        Some(parsed.site()?)
    } else {
        None
    };

    let extra_dirs = runtime_wrapper_dirs();
    let detected_codex_wrapper = find_executable("codex-chan", &extra_dirs);
    let detected_codex_bin = find_executable("codex", &[]);
    let detected_omp_wrapper = find_executable("omp-chan", &extra_dirs);
    let detected_omp_bin = find_executable("omp", &[]);
    let detected_agy_wrapper = find_executable("agy-chan", &extra_dirs);
    let detected_agy_bin = find_executable("agy", &[]);
    let detected_bwrap = find_executable("bwrap", &[]);

    let mut preview_harnesses = Vec::new();
    if detected_codex_bin.is_some()
        || args.codex_bin.is_some()
        || existing_site
            .as_ref()
            .is_some_and(|s| s.worker_entries.iter().any(|e| e.name == "codex"))
    {
        preview_harnesses.push("codex".to_owned());
    }
    if detected_omp_bin.is_some()
        || args.omp_bin.is_some()
        || existing_site
            .as_ref()
            .is_some_and(|s| s.worker_entries.iter().any(|e| e.name == "omp"))
    {
        preview_harnesses.push("omp".to_owned());
    }
    if detected_agy_bin.is_some()
        || args.agy_bin.is_some()
        || existing_site
            .as_ref()
            .is_some_and(|s| s.worker_entries.iter().any(|e| e.name == "agy"))
    {
        preview_harnesses.push("agy".to_owned());
    }
    let preview_features = detect_site_features(preview_harnesses);

    writeln!(writer, "Chobits configuration wizard")?;
    writeln!(writer, "Target config: {}", target_path.display())?;
    writeln!(
        writer,
        "Detected executables: codex-chan={}, codex={}, omp-chan={}, omp={}, agy-chan={}, agy={}, bwrap={}",
        detected_codex_wrapper
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_codex_bin
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_omp_wrapper
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_omp_bin
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_agy_wrapper
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_agy_bin
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_bwrap
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
    )?;
    writeln!(
        writer,
        "Detected site features: os={}, arch={}, hostname={}, cpu_cores={}, memory_gb={}",
        preview_features.os.as_deref().unwrap_or("unknown"),
        preview_features.arch.as_deref().unwrap_or("unknown"),
        preview_features.hostname.as_deref().unwrap_or("unknown"),
        preview_features
            .cpu_cores
            .map(|n| n.to_string())
            .unwrap_or_else(|| "unknown".into()),
        preview_features
            .memory_gb
            .map(|n| format!("{n} GiB"))
            .unwrap_or_else(|| "unknown".into()),
    )?;

    let mut site_id = args
        .site_id
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.site_id.clone()))
        .unwrap_or_else(|| "local".into());
    let mut description = args
        .description
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.description.clone()))
        .unwrap_or_default();
    let mut public_url = args
        .public_url
        .clone()
        .or_else(|| existing_site.as_ref().and_then(|s| s.endpoint.clone()))
        .unwrap_or_default();
    let mut listen_addr = args
        .listen
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.listen_addr.to_string()))
        .unwrap_or_else(|| "127.0.0.1:8787".into());
    let mut state_dir = args
        .state_dir
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.state_dir.clone()))
        .or_else(default_state_dir)
        .unwrap_or_else(|| PathBuf::from(".chobits"));
    let existing_codex = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "codex"));
    let existing_omp = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "omp"));
    let existing_agy = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "agy"));

    let mut workspaces_dir = args
        .workspaces_dir
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.workspaces_dir.clone()))
        .unwrap_or_else(|| state_dir.join("workspaces"));
    let mut codex_wrapper = args
        .codex_wrapper
        .clone()
        .or_else(|| existing_codex.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "codex-chan".into());
    let mut codex_bin = args
        .codex_bin
        .clone()
        .or_else(|| existing_codex.and_then(|e| e.harness_bin.clone()))
        .unwrap_or_default();
    let mut omp_wrapper = args
        .omp_wrapper
        .clone()
        .or_else(|| existing_omp.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "omp-chan".into());
    let mut omp_bin = args
        .omp_bin
        .clone()
        .or_else(|| existing_omp.and_then(|e| e.harness_bin.clone()))
        .unwrap_or_default();
    let mut agy_wrapper = args
        .agy_wrapper
        .clone()
        .or_else(|| existing_agy.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "agy-chan".into());
    let mut agy_bin = args
        .agy_bin
        .clone()
        .or_else(|| existing_agy.and_then(|e| e.harness_bin.clone()))
        .unwrap_or_default();
    let mut directory_url = args
        .directory_url
        .clone()
        .or_else(|| {
            existing_site
                .as_ref()
                .and_then(|s| s.directory_url.clone())
        })
        .unwrap_or_default();

    if !args.non_interactive {
        site_id = prompt_value(reader, writer, "Site ID", &site_id)?;
        description = prompt_value(
            reader,
            writer,
            "Site description (e.g. EDA software, KVM testing, Europe accelerated network)",
            &description,
        )?;
        loop {
            let candidate = prompt_value(reader, writer, "Local HTTP listen address", &listen_addr)?;
            if candidate.parse::<SocketAddr>().is_ok() {
                listen_addr = candidate;
                break;
            }
            writeln!(writer, "Invalid SocketAddr '{candidate}'; expected IP:port such as 127.0.0.1:8787.")?;
        }
        let state_raw = prompt_value(
            reader,
            writer,
            "State directory",
            &state_dir.to_string_lossy(),
        )?;
        let default_ws = if args.workspaces_dir.is_none()
            && existing_site.is_none()
            && PathBuf::from(&state_raw) != state_dir
        {
            PathBuf::from(&state_raw).join("workspaces")
        } else {
            workspaces_dir.clone()
        };
        state_dir = PathBuf::from(state_raw);
        workspaces_dir = PathBuf::from(prompt_value(
            reader,
            writer,
            "Workspaces directory",
            &default_ws.to_string_lossy(),
        )?);
        codex_wrapper = prompt_value(reader, writer, "Codex wrapper path or command", &codex_wrapper)?;
        codex_bin = prompt_value(
            reader,
            writer,
            "Codex CLI binary (leave empty to auto-find `codex` in PATH)",
            &codex_bin,
        )?;
        omp_wrapper = prompt_value(reader, writer, "Oh My Pi wrapper path or command", &omp_wrapper)?;
        omp_bin = prompt_value(
            reader,
            writer,
            "Oh My Pi CLI (`omp`) binary (leave empty to auto-find `omp` in PATH)",
            &omp_bin,
        )?;
        directory_url = prompt_value(
            reader,
            writer,
            "Optional federation directory URL (leave empty for standalone mode)",
            &directory_url,
        )?;
        if !directory_url.trim().is_empty() || !public_url.trim().is_empty() {
            let default_pub = if public_url.trim().is_empty() {
                format!("http://{listen_addr}")
            } else {
                public_url.clone()
            };
            public_url = prompt_value(
                reader,
                writer,
                "Public site URL (advertised to directory)",
                &default_pub,
            )?;
        }
        agy_wrapper = prompt_value(reader, writer, "Antigravity wrapper path or command", &agy_wrapper)?;
        agy_bin = prompt_value(
            reader,
            writer,
            "Antigravity CLI (`agy`) binary (leave empty to auto-find `agy` in PATH)",
            &agy_bin,
        )?;
    }

    let parsed_addr: SocketAddr = listen_addr
        .parse()
        .with_context(|| format!("Invalid listen address '{listen_addr}'"))?;

    let description_opt = non_empty(Some(description));
    let public_url_opt = non_empty(Some(public_url));
    let codex_bin_opt = non_empty(Some(codex_bin));
    let omp_bin_opt = non_empty(Some(omp_bin));
    let agy_bin_opt = non_empty(Some(agy_bin));
    let directory_url_opt = non_empty(Some(directory_url));

    let mut entries: Vec<ManagedWorkerSpec> = Vec::new();
    let mut configured_harnesses = Vec::new();
    if codex_bin_opt.is_some() || codex_wrapper != "codex-chan" {
        entries.push(ManagedWorkerSpec {
            name: "codex".into(),
            wrapper: Some(codex_wrapper),
            harness: Some("codex".into()),
            harness_bin: codex_bin_opt,
            permission: None,
            default_agent_policy: None,
            enabled: Some(true),
            env: Default::default(),
        });
        configured_harnesses.push("codex".to_owned());
    } else if detected_codex_bin.is_some() {
        configured_harnesses.push("codex".to_owned());
    }
    if omp_bin_opt.is_some() || omp_wrapper != "omp-chan" {
        entries.push(ManagedWorkerSpec {
            name: "omp".into(),
            wrapper: Some(omp_wrapper),
            harness: Some("omp".into()),
            harness_bin: omp_bin_opt,
            permission: None,
            default_agent_policy: None,
            enabled: Some(true),
            env: Default::default(),
        });
        configured_harnesses.push("omp".to_owned());
    } else if detected_omp_bin.is_some() {
        configured_harnesses.push("omp".to_owned());
    }
    if agy_bin_opt.is_some() || agy_wrapper != "agy-chan" {
        entries.push(ManagedWorkerSpec {
            name: "agy".into(),
            wrapper: Some(agy_wrapper),
            harness: Some("agy".into()),
            harness_bin: agy_bin_opt,
            permission: None,
            default_agent_policy: None,
            enabled: Some(true),
            env: Default::default(),
        });
        configured_harnesses.push("agy".to_owned());
    } else if detected_agy_bin.is_some() {
        configured_harnesses.push("agy".to_owned());
    }

    let final_features = {
        let detected = detect_site_features(configured_harnesses);
        match existing_site.as_ref() {
            Some(existing) => detected.merge_overrides(&existing.features),
            None => detected,
        }
    };

    let mut http_obj = Map::new();
    http_obj.insert("listen_addr".into(), Value::String(parsed_addr.to_string()));
    if let Some(pub_url) = public_url_opt {
        http_obj.insert("public_url".into(), Value::String(pub_url));
    }
    if !parsed_addr.ip().is_loopback() {
        http_obj.insert("allow_non_loopback".into(), Value::Bool(true));
    }

    let mut site_obj = Map::new();
    site_obj.insert("id".into(), Value::String(site_id));
    if let Some(desc) = description_opt {
        site_obj.insert("description".into(), Value::String(desc));
    }
    site_obj.insert("features".into(), serde_json::to_value(&final_features)?);
    site_obj.insert("state_dir".into(), json!(state_dir));
    site_obj.insert("http".into(), Value::Object(http_obj));
    if let Some(dir_url) = directory_url_opt {
        site_obj.insert("directory_url".into(), Value::String(dir_url));
    }
    if let Some(existing) = existing_site.as_ref()
        && !existing.publish.is_empty()
    {
        site_obj.insert("publish".into(), serde_json::to_value(&existing.publish)?);
    }
    site_obj.insert(
        "workers".into(),
        json!({
            "managed": true,
            "auto_discover": true,
            "workspaces_dir": workspaces_dir,
            "entries": entries,
        }),
    );

    let doc = json!({ "site": site_obj });
    let validated: Settings = serde_json::from_value(doc.clone())
        .context("Generated configuration failed schema validation")?;
    let _ = validated.site()?;

    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    let is_toml = target_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("toml"));
    let formatted = if is_toml {
        json_to_toml(&doc)
    } else {
        serde_json::to_string_pretty(&doc)? + "\n"
    };
    std::fs::write(&target_path, &formatted)
        .with_context(|| format!("Writing configuration to {}", target_path.display()))?;

    if args.print {
        write!(writer, "{formatted}")?;
    }
    writeln!(writer, "Wrote configuration to {}", target_path.display())?;
    writeln!(
        writer,
        "Start with: chobits serve --config {}",
        target_path.display()
    )?;
    writeln!(writer, "WebUI URL: http://{parsed_addr}/")?;
    Ok(target_path)
}

pub fn default_server_url(explicit: Option<&str>) -> String {
    let raw = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            std::env::var("CHOBITS_SERVER_URL")
                .ok()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "http://127.0.0.1:8787".to_owned());
    let trimmed = raw.trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    }
}

pub async fn run_peer_command(cmd: PeerCommand) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    match cmd {
        PeerCommand::Pair { endpoint, server } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/peers/requests");
            let req = client.post(&url).json(&json!({ "endpoint": endpoint }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer pair failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::List { status, server } => {
            let base = default_server_url(server.as_deref());
            let url = match status {
                Some(ref s) => format!("{base}/fed/v1/peers/requests?status={s}"),
                None => format!("{base}/fed/v1/peers/requests"),
            };
            let req = client.get(&url);
            let resp = req.send().await.with_context(|| format!("GET {url}"))?;
            let http_status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !http_status.is_success() {
                bail!("Peer list failed ({http_status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::Approve { id, server } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/peers/requests/{id}/decision");
            let req = client.post(&url).json(&json!({ "approved": true }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer approve failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::Reject { id, server } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/peers/requests/{id}/decision");
            let req = client.post(&url).json(&json!({ "approved": false }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer reject failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
    }
    Ok(())
}

pub async fn run_share_command(cmd: ShareCommand) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    match cmd {
        ShareCommand::Grant {
            resource,
            grantee,
            server,
        } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/resources/shares");
            let req = client.post(&url).json(&json!({
                "resource_address": resource,
                "grantee_address": grantee,
            }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share grant failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        ShareCommand::Revoke { id, server } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/resources/shares/{id}");
            let req = client.delete(&url);
            let resp = req.send().await.with_context(|| format!("DELETE {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share revoke failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        ShareCommand::List { server } => {
            let base = default_server_url(server.as_deref());
            let url = format!("{base}/fed/v1/resources/shares");
            let req = client.get(&url);
            let resp = req.send().await.with_context(|| format!("GET {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share list failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
    }
    Ok(())
}

fn parse_dotenv_str(raw: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((key, val_raw)) = body.split_once('=') else {
            continue;
        };
        let k = key.trim();
        if k.is_empty() {
            continue;
        }
        let mut v = val_raw.trim();
        if ((v.starts_with('"') && v.ends_with('"')) || (v.starts_with('\'') && v.ends_with('\'')))
            && v.len() >= 2
        {
            v = &v[1..v.len() - 1];
        }
        out.insert(k.to_owned(), v.to_owned());
    }
    out
}

fn connect_target_for_bind_addr(addr: SocketAddr) -> SocketAddr {
    let ip = match addr.ip() {
        std::net::IpAddr::V4(v4) if v4.is_unspecified() => {
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
        }
        std::net::IpAddr::V6(v6) if v6.is_unspecified() => {
            std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST)
        }
        other => other,
    };
    SocketAddr::new(ip, addr.port())
}

async fn probe_tcp_http_status(addr: SocketAddr, path: &str) -> Result<u16, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let timeout = std::time::Duration::from_secs(2);
    let mut stream = tokio::time::timeout(timeout, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| format!("tcp://{addr}{path}: connect timed out"))?
        .map_err(|e| format!("tcp://{addr}{path}: {e}"))?;
    let host_hdr = match addr.ip() {
        std::net::IpAddr::V6(_) => format!("[{}]:{}", addr.ip(), addr.port()),
        std::net::IpAddr::V4(_) => addr.to_string(),
    };
    let req = format!("GET {path} HTTP/1.1\r\nHost: {host_hdr}\r\nConnection: close\r\n\r\n");
    tokio::time::timeout(timeout, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| format!("tcp://{addr}{path}: write timed out"))?
        .map_err(|e| format!("tcp://{addr}{path}: {e}"))?;
    let mut buf = [0u8; 256];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .map_err(|_| format!("tcp://{addr}{path}: read timed out"))?
        .map_err(|e| format!("tcp://{addr}{path}: {e}"))?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let status_line = head.lines().next().unwrap_or("");
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("tcp://{addr}{path}: invalid HTTP response '{status_line}'"))
}

#[cfg(unix)]
async fn probe_unix_http_status(sock_path: &std::path::Path, path: &str) -> Result<u16, String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    if !sock_path.exists() {
        return Err(format!("socket missing: {}", sock_path.display()));
    }
    let timeout = std::time::Duration::from_secs(2);
    let mut stream = tokio::time::timeout(timeout, tokio::net::UnixStream::connect(sock_path))
        .await
        .map_err(|_| format!("unix://{}{path}: connect timed out", sock_path.display()))?
        .map_err(|e| format!("unix://{}{path}: {e}", sock_path.display()))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    tokio::time::timeout(timeout, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| format!("unix://{}{path}: write timed out", sock_path.display()))?
        .map_err(|e| format!("unix://{}{path}: {e}", sock_path.display()))?;
    let mut buf = [0u8; 256];
    let n = tokio::time::timeout(timeout, stream.read(&mut buf))
        .await
        .map_err(|_| format!("unix://{}{path}: read timed out", sock_path.display()))?
        .map_err(|e| format!("unix://{}{path}: {e}", sock_path.display()))?;
    let head = String::from_utf8_lossy(&buf[..n]);
    let status_line = head.lines().next().unwrap_or("");
    status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| {
            format!(
                "unix://{}{path}: invalid HTTP response '{status_line}'",
                sock_path.display()
            )
        })
}

pub async fn run_status_command(args: StatusArgs) -> Result<()> {
    let file_env = match args.env_file.as_deref() {
        Some(explicit_env) => {
            let raw = std::fs::read_to_string(explicit_env)
                .with_context(|| format!("Reading environment file {}", explicit_env.display()))?;
            parse_dotenv_str(&raw)
        }
        None => std::fs::read_to_string("/etc/chobits/chobits.env")
            .map(|raw| parse_dotenv_str(&raw))
            .unwrap_or_default(),
    };
    let merged_env = |key: &str| -> Option<OsString> {
        std::env::var_os(key).or_else(|| file_env.get(key).map(OsString::from))
    };

    let (settings, active_cfg_path) =
        Settings::load_for_status(args.config.as_deref(), &merged_env)?;
    let site = settings.site()?;

    let mut checks: Vec<Value> = Vec::new();
    let mut healthy = true;

    let worker_target = connect_target_for_bind_addr(site.listen_addr);
    match probe_tcp_http_status(worker_target, "/readyz").await {
        Ok(code) if (200..300).contains(&code) => {
            checks.push(json!({
                "name": "worker_listener",
                "ok": true,
                "detail": format!("http://{worker_target}/readyz -> {code}")
            }));
        }
        Ok(code) => {
            healthy = false;
            checks.push(json!({
                "name": "worker_listener",
                "ok": false,
                "detail": format!("http://{worker_target}/readyz -> {code}")
            }));
        }
        Err(err) => {
            healthy = false;
            checks.push(json!({
                "name": "worker_listener",
                "ok": false,
                "detail": err
            }));
        }
    }

    #[cfg(unix)]
    if site.enable_proxy_socket {
        match probe_unix_http_status(&site.proxy_socket, "/readyz").await {
            Ok(code) if (200..300).contains(&code) => {
                checks.push(json!({
                    "name": "proxy_socket",
                    "ok": true,
                    "detail": format!("unix://{}/readyz -> {code}", site.proxy_socket.display())
                }));
            }
            Ok(code) => {
                healthy = false;
                checks.push(json!({
                    "name": "proxy_socket",
                    "ok": false,
                    "detail": format!("unix://{}/readyz -> {code}", site.proxy_socket.display())
                }));
            }
            Err(err) => {
                healthy = false;
                checks.push(json!({
                    "name": "proxy_socket",
                    "ok": false,
                    "detail": err
                }));
            }
        }
    }

    if let Some(proxy_bind) = site.proxy_listen_addr {
        let proxy_target = connect_target_for_bind_addr(proxy_bind);
        let loopback_trusted = is_trusted_proxy_peer(&site.trusted_proxies, proxy_target.ip());
        match probe_tcp_http_status(proxy_target, "/readyz").await {
            Ok(code) if loopback_trusted && (200..300).contains(&code) => {
                checks.push(json!({
                    "name": "proxy_listener",
                    "ok": true,
                    "detail": format!("http://{proxy_target}/readyz -> {code}")
                }));
            }
            Ok(403) if !loopback_trusted => {
                checks.push(json!({
                    "name": "proxy_listener",
                    "ok": true,
                    "detail": format!("http://{proxy_target}/readyz -> 403 (trusted-peer gate active)")
                }));
            }
            Ok(code) => {
                healthy = false;
                checks.push(json!({
                    "name": "proxy_listener",
                    "ok": false,
                    "detail": format!("http://{proxy_target}/readyz -> {code}")
                }));
            }
            Err(err) => {
                healthy = false;
                checks.push(json!({
                    "name": "proxy_listener",
                    "ok": false,
                    "detail": err
                }));
            }
        }
    }

    let payload = json!({
        "healthy": healthy,
        "site_id": site.site_id,
        "config_path": active_cfg_path.as_ref().map(|p| p.display().to_string()),
        "listen_addr": site.listen_addr.to_string(),
        "proxy_socket": site.enable_proxy_socket.then(|| site.proxy_socket.display().to_string()),
        "proxy_listen_addr": site.proxy_listen_addr.map(|a| a.to_string()),
        "checks": checks,
    });

    if args.json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "site={} healthy={} config={}",
            site.site_id,
            healthy,
            active_cfg_path
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<defaults/env>".into())
        );
        if let Some(arr) = payload["checks"].as_array() {
            for item in arr {
                let prefix = if item["ok"].as_bool().unwrap_or(false) {
                    "[OK]  "
                } else {
                    "[FAIL]"
                };
                println!(
                    "{prefix} {}: {}",
                    item["name"].as_str().unwrap_or("check"),
                    item["detail"].as_str().unwrap_or("")
                );
            }
        }
    }

    if !healthy {
        bail!("Site status check failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn cli_parser_supports_bare_serve_configure_and_rejects_unknown_flags() {
        assert_eq!(
            parse_args([OsString::from("chobits")]).unwrap(),
            CliCommand::Serve(ServeArgs::default())
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("serve"),
                OsString::from("--listen"),
                OsString::from("127.0.0.1:9000"),
                OsString::from("--no-workers"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                config: None,
                listen: Some("127.0.0.1:9000".into()),
                proxy_listen: None,
                trusted_proxies: None,
                proxy_socket: None,
                no_proxy_socket: false,
                state_dir: None,
                runtime_dir: None,
                site_id: None,
                no_workers: true,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("serve"),
                OsString::from("--proxy-listen=0.0.0.0:8789"),
                OsString::from("--trusted-proxy=127.0.0.1,10.233.1.0/24"),
                OsString::from("--trusted-proxy"),
                OsString::from("::1"),
                OsString::from("--no-proxy-socket"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                proxy_listen: Some("0.0.0.0:8789".into()),
                trusted_proxies: Some(vec![
                    "127.0.0.1".into(),
                    "10.233.1.0/24".into(),
                    "::1".into(),
                ]),
                no_proxy_socket: true,
                ..ServeArgs::default()
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--non-interactive"),
                OsString::from("--site-id=solo"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                site_id: Some("solo".into()),
                non_interactive: true,
                ..ConfigureArgs::default()
            })
        );
        assert!(parse_args([OsString::from("chobits"), OsString::from("--bogus")]).is_err());
        assert!(parse_args([OsString::from("chobits"), OsString::from("wat")]).is_err());
    }

    #[test]
    fn configure_wizard_writes_valid_round_tripping_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_non_int = dir.path().join("nonint.json");
        let args = ConfigureArgs {
            config: Some(cfg_non_int.clone()),
            site_id: Some("solo".into()),
            description: Some("1TB RAM, EDA software, Europe accelerated network".into()),
            public_url: Some("https://idc.example:8788".into()),
            listen: Some("127.0.0.1:18787".into()),
            state_dir: Some(dir.path().join("solo-state")),
            codex_bin: Some("/usr/bin/mock-codex".into()),
            non_interactive: true,
            ..ConfigureArgs::default()
        };
        let mut out = Vec::new();
        run_configure(args, &mut Cursor::new(Vec::<u8>::new()), &mut out).unwrap();
        let out_str = String::from_utf8_lossy(&out);
        assert!(out_str.contains("Detected site features:"), "{out_str}");
        let loaded = Settings::load_with_override(Some(&cfg_non_int), |_| None).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.site_id, "solo");
        assert_eq!(
            site.description,
            "1TB RAM, EDA software, Europe accelerated network"
        );
        assert_eq!(site.endpoint.as_deref(), Some("https://idc.example:8788"));
        assert!(site.features.cpu_cores.unwrap_or(0) >= 1);
        assert!(site.features.os.is_some());
        assert_eq!(site.listen_addr.port(), 18787);
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/usr/bin/mock-codex")
        );

        let cfg_inter = dir.path().join("inter.json");
        let input = b"my-box\nKVM testing host\n127.0.0.1:9191\n\n\n\n/opt/codex\n\n/opt/omp\nhttp://127.0.0.1:8700\nhttps://my-box.example:8788\n\n\n";
        let mut out2 = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg_inter.clone()),
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(&input[..]),
            &mut out2,
        )
        .unwrap();
        let loaded2 = Settings::load_with_override(Some(&cfg_inter), |_| None).unwrap();
        let site2 = loaded2.site().unwrap();
        assert_eq!(site2.site_id, "my-box");
        assert_eq!(site2.description, "KVM testing host");
        assert_eq!(site2.endpoint.as_deref(), Some("https://my-box.example:8788"));
        assert_eq!(site2.listen_addr.port(), 9191);
        assert_eq!(site2.worker_entries.len(), 2);
        assert_eq!(site2.worker_entries[1].name, "omp");
        assert_eq!(
            site2.worker_entries[1].harness_bin.as_deref(),
            Some("/opt/omp")
        );
    }

    #[test]
    fn proc_meminfo_parser_rounds_to_gb() {
        let sample = "MemTotal:       1073741824 kB\nMemFree:         512000 kB\n";
        assert_eq!(crate::config::parse_proc_meminfo_gb(sample), Some(1024));
        assert_eq!(
            crate::config::parse_proc_meminfo_gb("MemTotal:       500000 kB\n"),
            Some(1)
        );
        assert_eq!(crate::config::parse_proc_meminfo_gb("Empty"), None);
    }

    #[test]
    fn cli_parser_supports_peer_and_share_subcommands() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("peer"),
                OsString::from("pair"),
                OsString::from("https://node-2:8788"),
                OsString::from("--server"),
                OsString::from("http://127.0.0.1:8787"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Pair {
                endpoint: "https://node-2:8788".into(),
                server: Some("http://127.0.0.1:8787".into()),
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("peer"),
                OsString::from("list"),
                OsString::from("--status"),
                OsString::from("pending"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::List {
                status: Some("pending".into()),
                server: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("peer"),
                OsString::from("approve"),
                OsString::from("req-42"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Approve {
                id: "req-42".into(),
                server: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("peer"),
                OsString::from("reject"),
                OsString::from("req-42"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Reject {
                id: "req-42".into(),
                server: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("share"),
                OsString::from("grant"),
                OsString::from("claude@us-site-01"),
                OsString::from("tim@us-site-03"),
            ])
            .unwrap(),
            CliCommand::Share(ShareCommand::Grant {
                resource: "claude@us-site-01".into(),
                grantee: "tim@us-site-03".into(),
                server: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("share"),
                OsString::from("revoke"),
                OsString::from("share-1"),
            ])
            .unwrap(),
            CliCommand::Share(ShareCommand::Revoke {
                id: "share-1".into(),
                server: None,
            })
        );
        assert_eq!(
            parse_args([OsString::from("chobits"), OsString::from("share"), OsString::from("list")])
                .unwrap(),
            CliCommand::Share(ShareCommand::List { server: None })
        );
    }

    #[test]
    fn configure_wizard_writes_and_reloads_toml_when_extension_is_toml() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_toml = dir.path().join("config.toml");
        let args = ConfigureArgs {
            config: Some(cfg_toml.clone()),
            site_id: Some("toml-box".into()),
            listen: Some("127.0.0.1:18788".into()),
            state_dir: Some(dir.path().join("toml-state")),
            codex_bin: Some("/usr/bin/mock-codex".into()),
            non_interactive: true,
            ..ConfigureArgs::default()
        };
        let mut out = Vec::new();
        run_configure(args, &mut Cursor::new(Vec::<u8>::new()), &mut out).unwrap();
        let written = std::fs::read_to_string(&cfg_toml).unwrap();
        assert!(written.contains("[site]"));
        let loaded = Settings::load_from_path(Some(&cfg_toml)).unwrap();
        assert_eq!(loaded.site().unwrap().site_id, "toml-box");
    }

    #[test]
    fn configure_wizard_supports_agy_flags_and_entries() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--non-interactive"),
                OsString::from("--agy-wrapper=/opt/agy-chan"),
                OsString::from("--agy-bin=/opt/agy"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                non_interactive: true,
                agy_wrapper: Some("/opt/agy-chan".into()),
                agy_bin: Some("/opt/agy".into()),
                ..ConfigureArgs::default()
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("agy.json");
        let mut out = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                site_id: Some("agy-box".into()),
                listen: Some("127.0.0.1:18789".into()),
                state_dir: Some(dir.path().join("agy-state")),
                agy_wrapper: Some("/opt/agy-chan".into()),
                agy_bin: Some("/opt/agy".into()),
                non_interactive: true,
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .unwrap();
        let loaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(site.worker_entries[0].name, "agy");
        assert_eq!(
            site.worker_entries[0].wrapper.as_deref(),
            Some("/opt/agy-chan")
        );
        assert_eq!(site.worker_entries[0].harness.as_deref(), Some("agy"));
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/agy")
        );
    }

    #[test]
    fn configure_wizard_supports_omp_flags_and_entries() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--non-interactive"),
                OsString::from("--omp-wrapper=/opt/omp-chan"),
                OsString::from("--omp-bin=/opt/omp"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                non_interactive: true,
                omp_wrapper: Some("/opt/omp-chan".into()),
                omp_bin: Some("/opt/omp".into()),
                ..ConfigureArgs::default()
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("omp.json");
        let mut out = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                site_id: Some("omp-box".into()),
                listen: Some("127.0.0.1:18790".into()),
                state_dir: Some(dir.path().join("omp-state")),
                omp_wrapper: Some("/opt/omp-chan".into()),
                omp_bin: Some("/opt/omp".into()),
                non_interactive: true,
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .unwrap();
        let loaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(site.worker_entries[0].name, "omp");
        assert_eq!(
            site.worker_entries[0].wrapper.as_deref(),
            Some("/opt/omp-chan")
        );
        assert_eq!(site.worker_entries[0].harness.as_deref(), Some("omp"));
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/omp")
        );
    }

    #[test]
    fn cli_parser_supports_status_and_system_config_precedence() {
        use crate::config::resolve_active_config_path_with;
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("status"),
                OsString::from("--json"),
                OsString::from("--config=/etc/chobits/config.toml"),
            ])
            .unwrap(),
            CliCommand::Status(StatusArgs {
                config: Some(PathBuf::from("/etc/chobits/config.toml")),
                env_file: None,
                json: true,
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let sys_dir = dir.path().join("etc-chobits");
        std::fs::create_dir_all(&sys_dir).unwrap();
        std::fs::write(sys_dir.join("chobits.json"), r#"{"site":{"id":"s-json"}}"#).unwrap();
        std::fs::write(sys_dir.join("config.toml"), "[site]\nid = \"s-toml\"\n").unwrap();
        let resolved = resolve_active_config_path_with(
            None,
            |key| match key {
                "CHOBITS_SYSTEM_CONFIG_DIR" => Some(sys_dir.clone().into_os_string()),
                _ => None,
            },
            false,
        );
        assert_eq!(resolved, Some(sys_dir.join("config.toml")));
    }
}
