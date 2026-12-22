//! CLI subcommands for `misakas` (`serve`, `configure`, `tui`, `peer`, `share`, help, version).

use crate::config::{
    ManagedWorkerSpec, Settings, default_config_path, default_state_dir, detect_site_features,
    json_to_toml, parse_settings_str,
};
use crate::supervisor::{find_executable, overrides_worker};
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
    pub state_dir: Option<PathBuf>,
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
    pub meka_wrapper: Option<String>,
    pub meka_url: Option<String>,
    pub agy_wrapper: Option<String>,
    pub agy_bin: Option<String>,
    pub claude_wrapper: Option<String>,
    pub claude_bin: Option<String>,
    pub non_interactive: bool,
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TuiArgs {
    pub server: Option<String>,
    pub actor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCommand {
    Pair {
        endpoint: String,
        server: Option<String>,
        actor: Option<String>,
    },
    List {
        status: Option<String>,
        server: Option<String>,
        actor: Option<String>,
    },
    Approve {
        id: String,
        server: Option<String>,
        actor: Option<String>,
    },
    Reject {
        id: String,
        server: Option<String>,
        actor: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareCommand {
    Grant {
        resource: String,
        grantee: String,
        server: Option<String>,
        actor: Option<String>,
    },
    Revoke {
        id: String,
        server: Option<String>,
        actor: Option<String>,
    },
    List {
        server: Option<String>,
        actor: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve(ServeArgs),
    Configure(ConfigureArgs),
    Tui(TuiArgs),
    Peer(PeerCommand),
    Share(ShareCommand),
    Help,
    Version,
}

pub fn help_text() -> &'static str {
    "\
Usage:
  misakas [serve] [OPTIONS]
  misakas configure [OPTIONS]
  misakas tui [--server <URL>] [--actor <ADDR>]
  misakas peer <pair|list|approve|reject> [ARGS] [OPTIONS]
  misakas share <grant|revoke|list> [ARGS] [OPTIONS]

Subcommands:
  serve                Start the Misakas server, embedded WebUI, and local workers (default)
  configure            Interactive/scripted wizard to write Misakas config JSON/TOML
  tui                  Interactive terminal dashboard for workers, peers, holds, and shares
  peer                 Manage SPIFFE federation peer pairing requests
  share                Manage same-site 1-hop resource shares

Serve Options:
  --config <PATH>      Path to TOML/JSON config file (default: MISAKAS_CONFIG_FILE or XDG config)
  --listen <ADDR>      Local HTTP listen IP:port (default: 127.0.0.1:8787)
  --state-dir <PATH>   State/database directory (default: ~/.local/share/misakas)
  --site-id <ID>       Local site identifier (default: local)
  --no-workers         Do not spawn or supervise local worker wrappers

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
  --meka-wrapper <PATH>      Meka worker wrapper executable or name
  --meka-url <URL>           Optional Meka daemon URL
  --agy-wrapper <PATH>       Antigravity worker wrapper executable or name
  --agy-bin <PATH>           Antigravity CLI (`agy`) binary path or name
  --claude-wrapper <PATH>    Claude Code worker wrapper executable or name
  --claude-bin <PATH>        Claude Code CLI (`claude`) binary path or name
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

Control Options (tui, peer, share):
  --server <URL>             Local Misakas server URL (default: http://127.0.0.1:8787)
  --actor <ADDR>             Local human actor address (x-misakas-actor)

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
        "tui" => parse_tui(&items[1..]),
        "peer" => parse_peer(&items[1..]),
        "share" => parse_share(&items[1..]),
        first if first.starts_with('-') => parse_serve(&items),
        other => bail!("Unknown subcommand '{other}'. Run `misakas --help` for usage."),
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
            _ if arg.starts_with("--config")
                || arg.starts_with("--listen")
                || arg.starts_with("--state-dir")
                || arg.starts_with("--site-id") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--listen" => parsed.listen = Some(val),
                    "--state-dir" => parsed.state_dir = Some(PathBuf::from(val)),
                    "--site-id" => parsed.site_id = Some(val),
                    _ => bail!("Unknown option '{flag}'. Run `misakas --help` for usage."),
                }
            }
            other => bail!("Unknown option '{other}' for `misakas serve`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Serve(parsed))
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
                || arg.starts_with("--meka-wrapper")
                || arg.starts_with("--meka-url")
                || arg.starts_with("--agy-wrapper")
                || arg.starts_with("--agy-bin")
                || arg.starts_with("--claude-wrapper")
                || arg.starts_with("--claude-bin") =>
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
                    "--meka-wrapper" => parsed.meka_wrapper = Some(val),
                    "--meka-url" => parsed.meka_url = Some(val),
                    "--agy-wrapper" => parsed.agy_wrapper = Some(val),
                    "--agy-bin" => parsed.agy_bin = Some(val),
                    "--claude-wrapper" => parsed.claude_wrapper = Some(val),
                    "--claude-bin" => parsed.claude_bin = Some(val),
                    _ => bail!("Unknown option '{flag}'. Run `misakas --help` for usage."),
                }
            }
            other => bail!("Unknown option '{other}' for `misakas configure`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Configure(parsed))
}

fn parse_tui(items: &[String]) -> Result<CliCommand> {
    let mut parsed = TuiArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            _ if arg.starts_with("--server") || arg.starts_with("--actor") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--server" => parsed.server = Some(val),
                    "--actor" => parsed.actor = Some(val),
                    _ => bail!("Unknown option '{flag}' for `misakas tui`."),
                }
            }
            other => bail!("Unknown option '{other}' for `misakas tui`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Tui(parsed))
}

fn parse_peer(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!("Missing `misakas peer` subcommand (expected `pair`, `list`, `approve`, or `reject`).");
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    let mut server: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut status: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut idx = 1usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with("--server")
                || arg.starts_with("--actor")
                || arg.starts_with("--status") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--server" => server = Some(val),
                    "--actor" => actor = Some(val),
                    "--status" => status = Some(val),
                    _ => bail!("Unknown option '{flag}' for `misakas peer {sub}`."),
                }
            }
            other if other.starts_with('-') => {
                bail!("Unknown option '{other}' for `misakas peer {sub}`.");
            }
            pos => positionals.push(pos.to_owned()),
        }
        idx += 1;
    }

    match sub.as_str() {
        "pair" => {
            if positionals.len() != 1 {
                bail!("Usage: misakas peer pair <ENDPOINT> [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Pair {
                endpoint: positionals.remove(0),
                server,
                actor,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!("Usage: misakas peer list [--status <STATUS>] [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Peer(PeerCommand::List {
                status,
                server,
                actor,
            }))
        }
        "approve" => {
            if positionals.len() != 1 {
                bail!("Usage: misakas peer approve <ID> [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Approve {
                id: positionals.remove(0),
                server,
                actor,
            }))
        }
        "reject" => {
            if positionals.len() != 1 {
                bail!("Usage: misakas peer reject <ID> [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Reject {
                id: positionals.remove(0),
                server,
                actor,
            }))
        }
        other => bail!(
            "Unknown `misakas peer` subcommand '{other}'. Expected `pair`, `list`, `approve`, or `reject`."
        ),
    }
}

fn parse_share(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!("Missing `misakas share` subcommand (expected `grant`, `revoke`, or `list`).");
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    let mut server: Option<String> = None;
    let mut actor: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut idx = 1usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with("--server") || arg.starts_with("--actor") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--server" => server = Some(val),
                    "--actor" => actor = Some(val),
                    _ => bail!("Unknown option '{flag}' for `misakas share {sub}`."),
                }
            }
            other if other.starts_with('-') => {
                bail!("Unknown option '{other}' for `misakas share {sub}`.");
            }
            pos => positionals.push(pos.to_owned()),
        }
        idx += 1;
    }

    match sub.as_str() {
        "grant" => {
            if positionals.len() != 2 {
                bail!(
                    "Usage: misakas share grant <RESOURCE> <GRANTEE> [--server <URL>] [--actor <ADDR>]"
                );
            }
            let resource = positionals.remove(0);
            let grantee = positionals.remove(0);
            Ok(CliCommand::Share(ShareCommand::Grant {
                resource,
                grantee,
                server,
                actor,
            }))
        }
        "revoke" => {
            if positionals.len() != 1 {
                bail!("Usage: misakas share revoke <ID> [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Share(ShareCommand::Revoke {
                id: positionals.remove(0),
                server,
                actor,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!("Usage: misakas share list [--server <URL>] [--actor <ADDR>]");
            }
            Ok(CliCommand::Share(ShareCommand::List { server, actor }))
        }
        other => bail!(
            "Unknown `misakas share` subcommand '{other}'. Expected `grant`, `revoke`, or `list`."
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
    dirs.push(PathBuf::from("workers"));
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
    let env_cfg = std::env::var_os("MISAKAS_CONFIG_FILE")
        .and_then(|v| v.into_string().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let target_path = args
        .config
        .clone()
        .or(env_cfg)
        .or_else(default_config_path)
        .unwrap_or_else(|| PathBuf::from(".misakas/config.json"));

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
    let detected_codex_wrapper = find_executable("misaka-worker-codex", &extra_dirs);
    let detected_codex_bin = find_executable("codex", &[]);
    let detected_meka_wrapper = find_executable("misaka-worker-meka", &extra_dirs);
    let detected_agy_wrapper = find_executable("misaka-worker-agy", &extra_dirs);
    let detected_agy_bin = find_executable("agy", &[]);
    let detected_claude_wrapper = find_executable("misaka-worker-claude", &extra_dirs);
    let detected_claude_bin = find_executable("claude", &[]);
    let detected_bwrap = find_executable("bwrap", &[]);
    let preview_features = detect_site_features(Vec::new());

    writeln!(writer, "Misakas configuration wizard")?;
    writeln!(writer, "Target config: {}", target_path.display())?;
    let executables = [
        ("misaka-worker-codex", &detected_codex_wrapper),
        ("codex", &detected_codex_bin),
        ("misaka-worker-meka", &detected_meka_wrapper),
        ("misaka-worker-agy", &detected_agy_wrapper),
        ("agy", &detected_agy_bin),
        ("misaka-worker-claude", &detected_claude_wrapper),
        ("claude", &detected_claude_bin),
        ("bwrap", &detected_bwrap),
    ];
    let report = executables.map(|(name, path)| match path {
        Some(path) => format!("{name}={}", path.display()),
        None => format!("{name}=not found"),
    });
    writeln!(writer, "Detected executables: {}", report.join(", "))?;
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
        .unwrap_or_else(|| PathBuf::from(".misakas"));
    let mut entries = existing_site
        .as_ref()
        .map(|site| site.worker_entries.clone())
        .unwrap_or_default();
    let existing = |name: &str, harness: &str| {
        entries
            .iter()
            .find(|entry| overrides_worker(entry, name, harness))
    };
    let existing_codex = existing("codex", "codex");
    let existing_meka = existing("meka", "meka");
    let existing_agy = existing("agy", "agy");
    let existing_claude = existing("claude", "claude-code");

    let mut workspaces_dir = args
        .workspaces_dir
        .clone()
        .or_else(|| existing_site.as_ref().map(|s| s.workspaces_dir.clone()))
        .unwrap_or_else(|| state_dir.join("workspaces"));
    let mut codex_wrapper = args
        .codex_wrapper
        .clone()
        .or_else(|| existing_codex.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "misaka-worker-codex".into());
    let mut codex_bin = args
        .codex_bin
        .clone()
        .or_else(|| existing_codex.and_then(|e| e.harness_bin.clone()))
        .unwrap_or_default();
    let meka_wrapper = args
        .meka_wrapper
        .clone()
        .or_else(|| existing_meka.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "misaka-worker-meka".into());
    let mut meka_url = args
        .meka_url
        .clone()
        .or_else(|| existing_meka.and_then(|e| e.meka_url.clone()))
        .unwrap_or_default();
    let mut agy_wrapper = args
        .agy_wrapper
        .clone()
        .or_else(|| existing_agy.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "misaka-worker-agy".into());
    let mut agy_bin = args
        .agy_bin
        .clone()
        .or_else(|| existing_agy.and_then(|e| e.harness_bin.clone()))
        .unwrap_or_default();
    let mut claude_wrapper = args
        .claude_wrapper
        .clone()
        .or_else(|| existing_claude.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "misaka-worker-claude".into());
    let mut claude_bin = args
        .claude_bin
        .clone()
        .or_else(|| existing_claude.and_then(|e| e.harness_bin.clone()))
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
        meka_url = prompt_value(
            reader,
            writer,
            "Optional Meka server URL (leave empty to disable)",
            &meka_url,
        )?;
        directory_url = prompt_value(
            reader,
            writer,
            "Optional federation directory URL (leave empty for standalone local mode)",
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
        claude_wrapper = prompt_value(
            reader,
            writer,
            "Claude Code wrapper path or command",
            &claude_wrapper,
        )?;
        claude_bin = prompt_value(
            reader,
            writer,
            "Claude Code CLI binary (leave empty to auto-find `claude` in PATH)",
            &claude_bin,
        )?;
    }

    let parsed_addr: SocketAddr = listen_addr
        .parse()
        .with_context(|| format!("Invalid listen address '{listen_addr}'"))?;

    let description_opt = non_empty(Some(description));
    let public_url_opt = non_empty(Some(public_url));
    let directory_url_opt = non_empty(Some(directory_url));
    let managed = existing_site.as_ref().is_none_or(|s| s.managed_workers);
    let auto_discover = existing_site
        .as_ref()
        .is_none_or(|s| s.auto_discover_workers);
    let mut configured_harnesses = Vec::new();

    // Leave discovered workers implicit. Path overrides must preserve existing
    // names, permissions, disabled flags and per-worker environments.
    for (name, harness, wrapper, value, detected) in [
        (
            "codex",
            "codex",
            codex_wrapper,
            codex_bin,
            detected_codex_wrapper.is_some() && detected_codex_bin.is_some(),
        ),
        ("meka", "meka", meka_wrapper, meka_url, false),
        (
            "agy",
            "agy",
            agy_wrapper,
            agy_bin,
            detected_agy_wrapper.is_some() && detected_agy_bin.is_some(),
        ),
        (
            "claude",
            "claude-code",
            claude_wrapper,
            claude_bin,
            detected_claude_wrapper.is_some() && detected_claude_bin.is_some(),
        ),
    ] {
        let value = non_empty(Some(value));
        let existing = entries
            .iter_mut()
            .find(|entry| overrides_worker(entry, name, harness));
        if value.is_none() && (name == "meka" || wrapper == format!("misaka-worker-{name}")) {
            if existing.is_none() && managed && auto_discover && detected {
                configured_harnesses.push(harness.to_owned());
            }
            continue;
        }
        let entry = match existing {
            Some(entry) => entry,
            None => {
                entries.push(ManagedWorkerSpec {
                    name: name.into(),
                    harness: Some(harness.into()),
                    ..Default::default()
                });
                entries.last_mut().unwrap()
            }
        };
        entry.wrapper = Some(wrapper);
        if name == "meka" {
            entry.meka_url = value;
        } else {
            entry.harness_bin = value;
        }
    }
    configured_harnesses.extend(
        entries
            .iter()
            .filter(|entry| entry.enabled != Some(false))
            .map(|entry| entry.harness.clone().unwrap_or_else(|| entry.name.clone())),
    );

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
            "managed": managed,
            "auto_discover": auto_discover,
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
        "Start with: misakas serve --config {}",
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
            std::env::var("MISAKAS_SERVER_URL")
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

async fn resolve_cli_actor(
    client: &reqwest::Client,
    base_url: &str,
    explicit: Option<&str>,
) -> Option<String> {
    if let Some(addr) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return Some(addr.to_owned());
    }
    if let Ok(env_actor) = std::env::var("MISAKAS_ACTOR") {
        let trimmed = env_actor.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let url = format!("{base_url}/fed/v1/studio/bootstrap");
    if let Ok(resp) = client.get(&url).send().await
        && resp.status().is_success()
        && let Ok(val) = resp.json::<Value>().await
    {
        for key in ["viewer", "current_actor", "actor", "local_owner"] {
            if let Some(s) = val.get(key).and_then(Value::as_str)
                && !s.trim().is_empty()
            {
                return Some(s.trim().to_owned());
            }
        }
    }
    None
}

fn apply_actor_header(
    req: reqwest::RequestBuilder,
    actor: Option<&str>,
) -> reqwest::RequestBuilder {
    match actor {
        Some(a) => req.header("x-misakas-actor", a),
        None => req,
    }
}

pub async fn run_peer_command(cmd: PeerCommand) -> Result<()> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()?;
    match cmd {
        PeerCommand::Pair {
            endpoint,
            server,
            actor,
        } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/peers/requests");
            let req = apply_actor_header(client.post(&url), actor.as_deref())
                .json(&json!({ "endpoint": endpoint }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer pair failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::List {
            status,
            server,
            actor,
        } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = match status {
                Some(ref s) => format!("{base}/fed/v1/peers/requests?status={s}"),
                None => format!("{base}/fed/v1/peers/requests"),
            };
            let req = apply_actor_header(client.get(&url), actor.as_deref());
            let resp = req.send().await.with_context(|| format!("GET {url}"))?;
            let http_status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !http_status.is_success() {
                bail!("Peer list failed ({http_status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::Approve { id, server, actor } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/peers/requests/{id}/decision");
            let req = apply_actor_header(client.post(&url), actor.as_deref())
                .json(&json!({ "approved": true }));
            let resp = req.send().await.with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer approve failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        PeerCommand::Reject { id, server, actor } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/peers/requests/{id}/decision");
            let req = apply_actor_header(client.post(&url), actor.as_deref())
                .json(&json!({ "approved": false }));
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
            actor,
        } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/resources/shares");
            let req = apply_actor_header(client.post(&url), actor.as_deref()).json(&json!({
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
        ShareCommand::Revoke { id, server, actor } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/resources/shares/{id}");
            let req = apply_actor_header(client.delete(&url), actor.as_deref());
            let resp = req.send().await.with_context(|| format!("DELETE {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share revoke failed ({status}): {body}");
            }
            println!("{}", serde_json::to_string_pretty(&body)?);
        }
        ShareCommand::List { server, actor } => {
            let base = default_server_url(server.as_deref());
            let actor = resolve_cli_actor(&client, &base, actor.as_deref()).await;
            let url = format!("{base}/fed/v1/resources/shares");
            let req = apply_actor_header(client.get(&url), actor.as_deref());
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn cli_parser_supports_bare_serve_configure_and_rejects_unknown_flags() {
        assert_eq!(
            parse_args([OsString::from("misakas")]).unwrap(),
            CliCommand::Serve(ServeArgs::default())
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("serve"),
                OsString::from("--listen"),
                OsString::from("127.0.0.1:9000"),
                OsString::from("--no-workers"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                config: None,
                listen: Some("127.0.0.1:9000".into()),
                state_dir: None,
                site_id: None,
                no_workers: true,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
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
        assert!(parse_args([OsString::from("misakas"), OsString::from("--bogus")]).is_err());
        assert!(parse_args([OsString::from("misakas"), OsString::from("wat")]).is_err());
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
        let loaded = Settings::load_from_path(Some(&cfg_non_int)).unwrap();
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
        let input = b"my-box\nKVM testing host\n127.0.0.1:9191\n\n\n\n/opt/codex\nhttp://127.0.0.1:4100\nhttp://127.0.0.1:8700\nhttps://my-box.example:8788\n";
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
        let loaded2 = Settings::load_from_path(Some(&cfg_inter)).unwrap();
        let site2 = loaded2.site().unwrap();
        assert_eq!(site2.site_id, "my-box");
        assert_eq!(site2.description, "KVM testing host");
        assert_eq!(site2.endpoint.as_deref(), Some("https://my-box.example:8788"));
        assert_eq!(site2.listen_addr.port(), 9191);
        assert_eq!(site2.worker_entries.len(), 2);
        assert_eq!(
            site2.worker_entries[1].meka_url.as_deref(),
            Some("http://127.0.0.1:4100")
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
    fn cli_parser_supports_tui_peer_and_share_subcommands() {
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("tui"),
                OsString::from("--server"),
                OsString::from("http://127.0.0.1:9090"),
                OsString::from("--actor=alice@home"),
            ])
            .unwrap(),
            CliCommand::Tui(TuiArgs {
                server: Some("http://127.0.0.1:9090".into()),
                actor: Some("alice@home".into()),
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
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
                actor: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("peer"),
                OsString::from("list"),
                OsString::from("--status"),
                OsString::from("pending"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::List {
                status: Some("pending".into()),
                server: None,
                actor: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("peer"),
                OsString::from("approve"),
                OsString::from("req-42"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Approve {
                id: "req-42".into(),
                server: None,
                actor: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("peer"),
                OsString::from("reject"),
                OsString::from("req-42"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Reject {
                id: "req-42".into(),
                server: None,
                actor: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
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
                actor: None,
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("share"),
                OsString::from("revoke"),
                OsString::from("share-1"),
            ])
            .unwrap(),
            CliCommand::Share(ShareCommand::Revoke {
                id: "share-1".into(),
                server: None,
                actor: None,
            })
        );
        assert_eq!(
            parse_args([OsString::from("misakas"), OsString::from("share"), OsString::from("list")])
                .unwrap(),
            CliCommand::Share(ShareCommand::List {
                server: None,
                actor: None,
            })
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
    fn configure_wizard_supports_claude_and_preserves_disabled_entries() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.json");
        let CliCommand::Configure(mut args) = parse_args(
            [
                "misakas",
                "configure",
                "--non-interactive",
                "--claude-wrapper=/opt/misaka-worker-claude",
                "--claude-bin",
                "/opt/claude",
            ]
            .map(OsString::from),
        )
        .unwrap() else {
            panic!("expected configure");
        };
        args.config = Some(cfg.clone());
        let mut out = Vec::new();
        run_configure(args.clone(), &mut Cursor::new([]), &mut out).unwrap();
        assert!(String::from_utf8_lossy(&out).contains("misaka-worker-claude="));
        let load = || {
            Settings::load_with_override(Some(&cfg), |_| None)
                .unwrap()
                .site()
                .unwrap()
        };
        let site = load();
        assert_eq!(site.worker_entries.len(), 1);
        let entry = &site.worker_entries[0];
        assert_eq!(entry.name, "claude");
        assert_eq!(entry.harness.as_deref(), Some("claude-code"));
        assert_eq!(entry.harness_bin.as_deref(), Some("/opt/claude"));
        assert_eq!(entry.wrapper.as_deref(), Some("/opt/misaka-worker-claude"));

        let config = json!({
            "site": { "workers": {
                "auto_discover": false,
                "entries": [
                    { "name": "codex", "enabled": false },
                    {
                        "name": "review", "harness": "claude-code", "enabled": false,
                        "env": { "CLAUDE_CONFIG_DIR": "/srv/claude" }
                    }
                ]
            }}
        });
        std::fs::write(&cfg, config.to_string()).unwrap();
        run_configure(args, &mut Cursor::new([]), &mut out).unwrap();
        let updated = load();
        assert!(!updated.auto_discover_workers);
        assert_eq!(updated.worker_entries.len(), 2);
        assert_eq!(updated.worker_entries[0].enabled, Some(false));
        let entry = &updated.worker_entries[1];
        assert_eq!(entry.name, "review");
        assert_eq!(entry.enabled, Some(false));
        assert_eq!(entry.env["CLAUDE_CONFIG_DIR"], "/srv/claude");
    }

    #[test]
    fn configure_wizard_supports_agy_flags_and_entries() {
        assert_eq!(
            parse_args([
                OsString::from("misakas"),
                OsString::from("configure"),
                OsString::from("--non-interactive"),
                OsString::from("--agy-wrapper=/opt/misaka-worker-agy"),
                OsString::from("--agy-bin=/opt/agy"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                non_interactive: true,
                agy_wrapper: Some("/opt/misaka-worker-agy".into()),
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
                agy_wrapper: Some("/opt/misaka-worker-agy".into()),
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
            Some("/opt/misaka-worker-agy")
        );
        assert_eq!(site.worker_entries[0].harness.as_deref(), Some("agy"));
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/agy")
        );
    }
}
