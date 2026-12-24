//! CLI subcommands for `chobits` (`serve`, `status`, `configure`, `peer`, help, version).

use crate::admin_tui::{
    TuiOutcome, apply_selected_admins, load_registered_candidates, run_interactive_tty_selector,
};
use crate::config::{
    ManagedWorkerSpec, Settings, default_config_path, default_state_dir,
    detect_default_site_domain, detect_site_features, is_trusted_proxy_peer, parse_settings_str,
};
use crate::federation::db::FedDb;
use crate::supervisor::find_executable;
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ServeArgs {
    pub config: Option<PathBuf>,
    pub listen: Option<String>,
    pub proxy_listen: Option<String>,
    pub trusted_proxies: Option<Vec<String>>,
    pub proxy_socket: Option<PathBuf>,
    pub no_proxy_socket: bool,
    pub admin_socket: Option<PathBuf>,
    pub no_admin_socket: bool,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub site_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigureArgs {
    pub config: Option<PathBuf>,
    pub site_id: Option<String>,
    pub admin: bool,
    pub admins: Vec<String>,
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
    pub claude_wrapper: Option<String>,
    pub claude_bin: Option<String>,
    pub non_interactive: bool,
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PeerCommand {
    Pair {
        endpoint: String,
        admin_socket: Option<PathBuf>,
        config: Option<PathBuf>,
    },
    List {
        status: Option<String>,
        admin_socket: Option<PathBuf>,
        config: Option<PathBuf>,
    },
    Approve {
        id: String,
        admin_socket: Option<PathBuf>,
        config: Option<PathBuf>,
    },
    Reject {
        id: String,
        admin_socket: Option<PathBuf>,
        config: Option<PathBuf>,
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
    Help,
    Version,
}

pub fn help_text() -> &'static str {
    "\
Usage:
  chobits [serve] [OPTIONS]
  chobits status [--json] [--config <PATH>] [--env-file <PATH>]
  chobits configure [OPTIONS]
  chobits configure --admin [--config <PATH>] [--state-dir <PATH>]
  chobits peer <pair|list|approve|reject> [ARGS] [OPTIONS]

Subcommands:
  serve                Start the Chobits server, embedded WebUI, and configured workers (default)
  status               Validate configuration and probe live site listener readiness
  configure            Interactive/scripted wizard to write Chobits config or select site admins
  peer                 Manage console-only SPIFFE federation peer pairing over admin.sock

Serve Options:
  --config <PATH>            Path to JSON config file (default: CHOBITS_CONFIG_FILE, XDG config, or /etc/chobits/config.json)
  --domain <DOMAIN>          Site domain name used in @<domain> addresses (alias: --site-id)
  --listen <ADDR>            Worker/agent HTTP listen IP:port (default: 127.0.0.1:8787)
  --proxy-listen <ADDR>      Dedicated human/Studio proxy HTTP listen IP:port
  --trusted-proxy <IP/CIDR>  Trusted proxy peer IP or CIDR (repeatable/comma-separated; default deny)
  --proxy-socket <PATH>      Reverse-proxy Unix socket path (default: <runtime_dir>/proxy/http.sock)
  --no-proxy-socket          Disable the reverse-proxy Unix domain socket
  --admin-socket <PATH>      Console control Unix socket path (default: <runtime_dir>/admin.sock, mode 0600)
  --no-admin-socket          Disable the console control Unix domain socket
  --state-dir <PATH>         State/database directory (default: ~/.local/share/chobits)
  --runtime-dir <PATH>       Ephemeral runtime directory (default: $XDG_RUNTIME_DIR/chobits or <state_dir>/run)

Configure Options:
  --config <PATH>            Target JSON config file path (default: ~/.config/chobits/config.json)
  --domain <DOMAIN>          Site domain name used in @<domain> addresses (alias: --site-id)
  --admin [<USER>]           Select site administrators from registered users via TUI (or set in --non-interactive)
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
  --claude-wrapper <PATH>    Claude Code worker wrapper executable or name
  --claude-bin <PATH>        Claude Code CLI (`claude`) binary path or name
  --non-interactive          Run without interactive prompts
  --print                    Print generated config to stdout

Peer Subcommands:
  peer pair <ENDPOINT>       Initiate SPIFFE pairing with a remote peer site
  peer list [--status <S>]   List inbound/outbound peer pairing requests
  peer approve <ID>          Approve a pending peer pairing request
  peer reject <ID>           Reject a pending peer pairing request

Peer Control Options:
  --admin-socket <PATH>      Local console control Unix socket (default: <runtime_dir>/admin.sock)
  --config <PATH>            Config file used to locate admin.sock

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
            "--no-proxy-socket" => {
                parsed.no_proxy_socket = true;
            }
            "--no-admin-socket" => {
                parsed.no_admin_socket = true;
            }
            _ if arg.starts_with("--config")
                || arg.starts_with("--listen")
                || arg.starts_with("--proxy-listen")
                || arg.starts_with("--trusted-proxy")
                || arg.starts_with("--proxy-socket")
                || arg.starts_with("--admin-socket")
                || arg.starts_with("--state-dir")
                || arg.starts_with("--runtime-dir")
                || arg.starts_with("--domain")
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
                    "--admin-socket" => parsed.admin_socket = Some(PathBuf::from(val)),
                    "--state-dir" => parsed.state_dir = Some(PathBuf::from(val)),
                    "--runtime-dir" => parsed.runtime_dir = Some(PathBuf::from(val)),
                    "--domain" | "--site-id" => parsed.site_id = Some(val),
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
            "--admin" => {
                parsed.admin = true;
                if let Some(next) = items.get(idx + 1)
                    && !next.starts_with('-')
                {
                    idx += 1;
                    for part in next.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                        parsed.admins.push(part.to_owned());
                    }
                }
            }
            _ if arg.starts_with("--admin=") => {
                parsed.admin = true;
                let (_, val) = arg.split_once('=').unwrap();
                for part in val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                    parsed.admins.push(part.to_owned());
                }
            }
            _ if arg.starts_with("--config")
                || arg.starts_with("--domain")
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
                || arg.starts_with("--agy-bin")
                || arg.starts_with("--claude-wrapper")
                || arg.starts_with("--claude-bin") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--domain" | "--site-id" => parsed.site_id = Some(val),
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
                    "--claude-wrapper" => parsed.claude_wrapper = Some(val),
                    "--claude-bin" => parsed.claude_bin = Some(val),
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

    let mut admin_socket: Option<PathBuf> = None;
    let mut config: Option<PathBuf> = None;
    let mut status: Option<String> = None;
    let mut positionals: Vec<String> = Vec::new();
    let mut idx = 1usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            _ if arg.starts_with("--admin-socket")
                || arg.starts_with("--config")
                || arg.starts_with("--status") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--admin-socket" => admin_socket = Some(PathBuf::from(val)),
                    "--config" => config = Some(PathBuf::from(val)),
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
                bail!("Usage: chobits peer pair <ENDPOINT> [--admin-socket <PATH>] [--config <PATH>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Pair {
                endpoint: positionals.remove(0),
                admin_socket,
                config,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!("Usage: chobits peer list [--status <STATUS>] [--admin-socket <PATH>] [--config <PATH>]");
            }
            Ok(CliCommand::Peer(PeerCommand::List {
                status,
                admin_socket,
                config,
            }))
        }
        "approve" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits peer approve <ID> [--admin-socket <PATH>] [--config <PATH>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Approve {
                id: positionals.remove(0),
                admin_socket,
                config,
            }))
        }
        "reject" => {
            if positionals.len() != 1 {
                bail!("Usage: chobits peer reject <ID> [--admin-socket <PATH>] [--config <PATH>]");
            }
            Ok(CliCommand::Peer(PeerCommand::Reject {
                id: positionals.remove(0),
                admin_socket,
                config,
            }))
        }
        other => bail!(
            "Unknown `chobits peer` subcommand '{other}'. Expected `pair`, `list`, `approve`, or `reject`."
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
        .unwrap_or_else(|| PathBuf::from("/etc/chobits/config.json"));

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
    let detected_claude_wrapper = find_executable("claude-chan", &extra_dirs);
    let detected_claude_bin = find_executable("claude", &[]);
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
    if detected_claude_bin.is_some()
        || args.claude_bin.is_some()
        || existing_site
            .as_ref()
            .is_some_and(|s| s.worker_entries.iter().any(|e| e.name == "claude"))
    {
        preview_harnesses.push("claude".to_owned());
    }
    let preview_features = detect_site_features(preview_harnesses);

    writeln!(writer, "Chobits configuration wizard")?;
    writeln!(writer, "Target config: {}", target_path.display())?;
    writeln!(
        writer,
        "Detected executables: codex-chan={}, codex={}, omp-chan={}, omp={}, agy-chan={}, agy={}, claude-chan={}, claude={}, bwrap={}",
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
        detected_claude_wrapper
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
        detected_claude_bin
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

    let explicit_domain = non_empty(args.site_id.clone())
        .or_else(|| existing_site.as_ref().map(|s| s.site_id.clone()))
        .or_else(|| non_empty(std::env::var("CHOBITS_SITE_DOMAIN").ok()))
        .or_else(|| non_empty(std::env::var("CHOBITS_SITE_ID").ok()));
    let mut site_id = if args.non_interactive {
        explicit_domain.ok_or_else(|| {
            anyhow::anyhow!(
                "Site domain is required in non-interactive mode (pass `--domain <DOMAIN>`)"
            )
        })?
    } else {
        explicit_domain
            .or_else(detect_default_site_domain)
            .unwrap_or_default()
    };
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
        .unwrap_or_else(|| PathBuf::from("/var/lib/chobits"));
    let existing_codex = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "codex"));
    let existing_omp = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "omp"));
    let existing_agy = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "agy"));
    let existing_claude = existing_site
        .as_ref()
        .and_then(|s| s.worker_entries.iter().find(|e| e.name == "claude"));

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
    let mut claude_wrapper = args
        .claude_wrapper
        .clone()
        .or_else(|| existing_claude.and_then(|e| e.wrapper.clone()))
        .unwrap_or_else(|| "claude-chan".into());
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
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Site domain (address suffix, e.g. team.example.com)",
                &site_id,
            )?;
            let clean = candidate.trim();
            if !clean.is_empty()
                && clean.len() <= 128
                && clean
                    .bytes()
                    .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
            {
                site_id = clean.to_owned();
                break;
            }
            writeln!(
                writer,
                "Invalid site domain '{candidate}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            )?;
        }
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
        claude_wrapper = prompt_value(
            reader,
            writer,
            "Claude Code wrapper path or command",
            &claude_wrapper,
        )?;
        claude_bin = prompt_value(
            reader,
            writer,
            "Claude Code CLI (`claude`) binary (leave empty to auto-find `claude` in PATH)",
            &claude_bin,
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
    let claude_bin_opt = non_empty(Some(claude_bin));
    let directory_url_opt = non_empty(Some(directory_url));

    let any_explicit_worker_flag = args.codex_bin.is_some()
        || args.codex_wrapper.is_some()
        || args.omp_bin.is_some()
        || args.omp_wrapper.is_some()
        || args.agy_bin.is_some()
        || args.agy_wrapper.is_some()
        || args.claude_bin.is_some()
        || args.claude_wrapper.is_some();

    let is_disabled_token = |s: &str| matches!(s.trim(), "" | "-" | "none" | "false" | "off");

    let mut entries: Vec<ManagedWorkerSpec> = Vec::new();
    let mut configured_harnesses = Vec::new();
    let include_codex = !is_disabled_token(&codex_wrapper)
        && (codex_bin_opt.is_some()
            || codex_wrapper != "codex-chan"
            || existing_codex.is_some()
            || (!any_explicit_worker_flag
                && args.non_interactive
                && detected_codex_wrapper.is_some()
                && detected_codex_bin.is_some()));
    if include_codex {
        entries.push(ManagedWorkerSpec {
            name: "codex".into(),
            wrapper: Some(codex_wrapper),
            harness: Some("codex".into()),
            harness_bin: codex_bin_opt,
            permission: existing_codex.and_then(|e| e.permission.clone()),
            default_agent_policy: existing_codex.and_then(|e| e.default_agent_policy.clone()),
            enabled: Some(true),
            env: existing_codex.map(|e| e.env.clone()).unwrap_or_default(),
        });
        configured_harnesses.push("codex".to_owned());
    } else if detected_codex_bin.is_some() {
        configured_harnesses.push("codex".to_owned());
    }

    let include_omp = !is_disabled_token(&omp_wrapper)
        && (omp_bin_opt.is_some()
            || omp_wrapper != "omp-chan"
            || existing_omp.is_some()
            || (!any_explicit_worker_flag
                && args.non_interactive
                && detected_omp_wrapper.is_some()
                && detected_omp_bin.is_some()));
    if include_omp {
        entries.push(ManagedWorkerSpec {
            name: "omp".into(),
            wrapper: Some(omp_wrapper),
            harness: Some("omp".into()),
            harness_bin: omp_bin_opt,
            permission: existing_omp.and_then(|e| e.permission.clone()),
            default_agent_policy: existing_omp.and_then(|e| e.default_agent_policy.clone()),
            enabled: Some(true),
            env: existing_omp.map(|e| e.env.clone()).unwrap_or_default(),
        });
        configured_harnesses.push("omp".to_owned());
    } else if detected_omp_bin.is_some() {
        configured_harnesses.push("omp".to_owned());
    }

    let include_agy = !is_disabled_token(&agy_wrapper)
        && (agy_bin_opt.is_some()
            || agy_wrapper != "agy-chan"
            || existing_agy.is_some()
            || (!any_explicit_worker_flag
                && args.non_interactive
                && detected_agy_wrapper.is_some()
                && detected_agy_bin.is_some()));
    if include_agy {
        entries.push(ManagedWorkerSpec {
            name: "agy".into(),
            wrapper: Some(agy_wrapper),
            harness: Some("agy".into()),
            harness_bin: agy_bin_opt,
            permission: existing_agy.and_then(|e| e.permission.clone()),
            default_agent_policy: existing_agy.and_then(|e| e.default_agent_policy.clone()),
            enabled: Some(true),
            env: existing_agy.map(|e| e.env.clone()).unwrap_or_default(),
        });
        configured_harnesses.push("agy".to_owned());
    } else if detected_agy_bin.is_some() {
        configured_harnesses.push("agy".to_owned());
    }

    let include_claude = !is_disabled_token(&claude_wrapper)
        && (claude_bin_opt.is_some()
            || claude_wrapper != "claude-chan"
            || existing_claude.is_some()
            || (!any_explicit_worker_flag
                && args.non_interactive
                && detected_claude_wrapper.is_some()
                && detected_claude_bin.is_some()));
    if include_claude {
        entries.push(ManagedWorkerSpec {
            name: "claude".into(),
            wrapper: Some(claude_wrapper),
            harness: Some("claude".into()),
            harness_bin: claude_bin_opt,
            permission: existing_claude.and_then(|e| e.permission.clone()),
            default_agent_policy: existing_claude.and_then(|e| e.default_agent_policy.clone()),
            enabled: Some(true),
            env: existing_claude.map(|e| e.env.clone()).unwrap_or_default(),
        });
        configured_harnesses.push("claude".to_owned());
    } else if detected_claude_bin.is_some() {
        configured_harnesses.push("claude".to_owned());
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
    site_obj.insert("workspaces_dir".into(), json!(workspaces_dir));
    site_obj.insert("http".into(), Value::Object(http_obj));
    if let Some(dir_url) = directory_url_opt {
        site_obj.insert("directory_url".into(), Value::String(dir_url));
    }
    if let Some(existing) = existing_site.as_ref()
        && !existing.outbound_approvers.is_empty()
    {
        site_obj.insert(
            "outbound_approvers".into(),
            serde_json::to_value(&existing.outbound_approvers)?,
        );
    }
    let mut workers_obj = Map::new();
    workers_obj.insert("entries".into(), serde_json::to_value(&entries)?);
    if let Some(existing) = existing_site.as_ref()
        && !existing.worker_local_owners.is_empty()
    {
        workers_obj.insert(
            "local_owners".into(),
            serde_json::to_value(&existing.worker_local_owners)?,
        );
    }
    site_obj.insert("workers".into(), Value::Object(workers_obj));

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
    let formatted = serde_json::to_string_pretty(&doc)? + "\n";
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

pub async fn run_configure_admin(args: ConfigureArgs, writer: &mut dyn Write) -> Result<()> {
    let mut settings = Settings::load_from_path(args.config.as_deref())?;
    settings.apply_cli_serve_overrides(
        args.listen.as_deref(),
        None,
        None,
        None,
        false,
        None,
        false,
        args.state_dir.as_deref(),
        None,
        args.site_id.as_deref(),
    );
    let site = settings.site()?;
    let db = FedDb::open(&site.database_url).await?;
    let candidates = load_registered_candidates(&db, &site.site_id).await?;

    if candidates.is_empty() {
        if !args.admins.is_empty() || args.non_interactive {
            bail!(
                "No registered users found for site '{}' in {}. Log into Studio once so your account is registered, then re-run `chobits configure --admin`.",
                site.site_id,
                site.database_url
            );
        }
        writeln!(
            writer,
            "No registered users found for site '{}' in {}.",
            site.site_id, site.database_url
        )?;
        writeln!(
            writer,
            "Log into Studio once so your account is registered, then re-run `chobits configure --admin`."
        )?;
        return Ok(());
    }

    let selected_ids: HashSet<String> = if !args.admins.is_empty() || args.non_interactive {
        let mut chosen = HashSet::new();
        for query in &args.admins {
            let matches: Vec<&crate::admin_tui::RegisteredAdminCandidate> = candidates
                .iter()
                .filter(|c| c.matches_principal(query))
                .collect();
            if matches.is_empty() {
                bail!(
                    "No registered active user matches '{}' on site '{}'",
                    query,
                    site.site_id
                );
            }
            for m in matches {
                chosen.insert(m.id.clone());
            }
        }
        chosen
    } else {
        match run_interactive_tty_selector(&candidates)? {
            TuiOutcome::Confirmed(ids) => ids,
            TuiOutcome::Cancelled => {
                writeln!(writer, "Cancelled; site administrator list unchanged.")?;
                return Ok(());
            }
        }
    };

    let active_admins = apply_selected_admins(&db, &site.site_id, &selected_ids).await?;
    if active_admins.is_empty() {
        writeln!(
            writer,
            "Updated site administrators for '{}': (none — nobody has site admin access)",
            site.site_id
        )?;
    } else {
        writeln!(
            writer,
            "Updated site administrators for '{}' ({} active):",
            site.site_id,
            active_admins.len()
        )?;
        for addr in active_admins {
            writeln!(writer, "  - {addr}")?;
        }
    }
    Ok(())
}

fn resolve_admin_socket_path(
    explicit_socket: Option<&Path>,
    config_path: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(sock) = explicit_socket {
        return Ok(sock.to_path_buf());
    }
    if let Some(env_sock) = std::env::var_os("CHOBITS_ADMIN_SOCKET")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
    {
        return Ok(env_sock);
    }
    let mut settings = Settings::load_from_path(config_path)?;
    // Allow `chobits peer` to resolve `admin.sock` even if `site.id` was only passed on `serve` CLI.
    if let Ok(site) = settings.site() {
        return Ok(site.admin_socket);
    }
    settings.apply_cli_serve_overrides(
        None,
        None,
        None,
        None,
        false,
        None,
        false,
        None,
        None,
        Some("placeholder.local"),
    );
    Ok(settings.site()?.admin_socket)
}

#[cfg(unix)]
async fn unix_admin_json_request(
    sock_path: &Path,
    method: &str,
    path_and_query: &str,
    body: Option<&Value>,
) -> Result<(u16, Value)> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        tokio::net::UnixStream::connect(sock_path),
    )
    .await
    .with_context(|| format!("Timed out connecting to admin socket {}", sock_path.display()))?
    .with_context(|| {
        format!(
            "Failed connecting to admin socket {} (is `chobits serve` running?)",
            sock_path.display()
        )
    })?;

    let payload_bytes = match body {
        Some(v) => serde_json::to_vec(v)?,
        None => Vec::new(),
    };
    let req_head = if body.is_some() {
        format!(
            "{method} {path_and_query} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload_bytes.len()
        )
    } else {
        format!("{method} {path_and_query} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
    };
    stream.write_all(req_head.as_bytes()).await?;
    if !payload_bytes.is_empty() {
        stream.write_all(&payload_bytes).await?;
    }

    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).await?;
    let raw_str = String::from_utf8_lossy(&raw);
    let (head, body_part) = raw_str
        .split_once("\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("Malformed HTTP response from {}", sock_path.display()))?;
    let status_line = head.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| anyhow::anyhow!("Invalid HTTP status line '{status_line}'"))?;

    let is_chunked = head.lines().any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let decoded_body = if is_chunked {
        decode_chunked_http_body(body_part.as_bytes())
    } else {
        body_part.to_owned()
    };
    let parsed: Value = serde_json::from_str(&decoded_body)
        .unwrap_or_else(|_| json!({ "raw": decoded_body.trim() }));
    Ok((status_code, parsed))
}

#[cfg(unix)]
fn decode_chunked_http_body(mut bytes: &[u8]) -> String {
    let mut out = Vec::new();
    loop {
        let Some(pos) = bytes.windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_str = String::from_utf8_lossy(&bytes[..pos]);
        let hex_part = size_str.split(';').next().unwrap_or("").trim();
        let Ok(len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        bytes = &bytes[pos + 2..];
        if len == 0 || bytes.len() < len {
            break;
        }
        out.extend_from_slice(&bytes[..len]);
        bytes = &bytes[len..];
        if bytes.starts_with(b"\r\n") {
            bytes = &bytes[2..];
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub async fn run_peer_command(cmd: PeerCommand) -> Result<()> {
    #[cfg(not(unix))]
    {
        let _ = cmd;
        bail!("`chobits peer` console control requires a Unix domain socket (`admin.sock`)");
    }
    #[cfg(unix)]
    {
        match cmd {
            PeerCommand::Pair {
                endpoint,
                admin_socket,
                config,
            } => {
                let sock =
                    resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    "/admin/v1/peers/pair",
                    Some(&json!({ "peerEndpoint": endpoint })),
                )
                .await?;
                if !(200..300).contains(&status) {
                    bail!("Peer pair failed ({status}): {body}");
                }
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            PeerCommand::List {
                status,
                admin_socket,
                config,
            } => {
                let sock =
                    resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let path = match status {
                    Some(ref s) => format!("/admin/v1/peers/requests?status={s}"),
                    None => "/admin/v1/peers/requests".to_owned(),
                };
                let (http_status, body) =
                    unix_admin_json_request(&sock, "GET", &path, None).await?;
                if !(200..300).contains(&http_status) {
                    bail!("Peer list failed ({http_status}): {body}");
                }
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            PeerCommand::Approve {
                id,
                admin_socket,
                config,
            } => {
                let sock =
                    resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let path = format!("/admin/v1/peers/requests/{id}/decision");
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    &path,
                    Some(&json!({ "approved": true })),
                )
                .await?;
                if !(200..300).contains(&status) {
                    bail!("Peer approve failed ({status}): {body}");
                }
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
            PeerCommand::Reject {
                id,
                admin_socket,
                config,
            } => {
                let sock =
                    resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let path = format!("/admin/v1/peers/requests/{id}/decision");
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    &path,
                    Some(&json!({ "approved": false })),
                )
                .await?;
                if !(200..300).contains(&status) {
                    bail!("Peer reject failed ({status}): {body}");
                }
                println!("{}", serde_json::to_string_pretty(&body)?);
            }
        }
        Ok(())
    }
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
                OsString::from("--domain"),
                OsString::from("eng.example.org"),
                OsString::from("--no-admin-socket"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                config: None,
                listen: Some("127.0.0.1:9000".into()),
                proxy_listen: None,
                trusted_proxies: None,
                proxy_socket: None,
                no_proxy_socket: false,
                admin_socket: None,
                no_admin_socket: true,
                state_dir: None,
                runtime_dir: None,
                site_id: Some("eng.example.org".into()),
            })
        );
        // `--no-workers` and `share` are removed.
        assert!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("serve"),
                OsString::from("--no-workers"),
            ])
            .is_err()
        );
        assert!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("share"),
                OsString::from("list"),
            ])
            .is_err()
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
                OsString::from("--domain=solo.example.org"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                site_id: Some("solo.example.org".into()),
                non_interactive: true,
                ..ConfigureArgs::default()
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--admin"),
                OsString::from("--config=/etc/chobits/config.json"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                config: Some(PathBuf::from("/etc/chobits/config.json")),
                admin: true,
                admins: Vec::new(),
                ..ConfigureArgs::default()
            })
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--admin"),
                OsString::from("alice@solo.example.org"),
                OsString::from("--non-interactive"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                admin: true,
                admins: vec!["alice@solo.example.org".into()],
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
    fn cli_parser_supports_peer_subcommands_over_admin_socket() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("peer"),
                OsString::from("pair"),
                OsString::from("https://node-2:8788"),
                OsString::from("--admin-socket"),
                OsString::from("/run/chobits/admin.sock"),
            ])
            .unwrap(),
            CliCommand::Peer(PeerCommand::Pair {
                endpoint: "https://node-2:8788".into(),
                admin_socket: Some(PathBuf::from("/run/chobits/admin.sock")),
                config: None,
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
                admin_socket: None,
                config: None,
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
                admin_socket: None,
                config: None,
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
                admin_socket: None,
                config: None,
            })
        );
    }

    #[test]
    fn configure_wizard_writes_and_reloads_json_config() {
        let dir = tempfile::tempdir().unwrap();
        let cfg_json = dir.path().join("config.json");
        let args = ConfigureArgs {
            config: Some(cfg_json.clone()),
            site_id: Some("json-box".into()),
            listen: Some("127.0.0.1:18788".into()),
            state_dir: Some(dir.path().join("json-state")),
            codex_bin: Some("/usr/bin/mock-codex".into()),
            non_interactive: true,
            ..ConfigureArgs::default()
        };
        let mut out = Vec::new();
        run_configure(args, &mut Cursor::new(Vec::<u8>::new()), &mut out).unwrap();
        let written = std::fs::read_to_string(&cfg_json).unwrap();
        assert!(written.contains("\"site\""));
        assert!(written.contains("\"workspaces_dir\""));
        let loaded = Settings::load_from_path(Some(&cfg_json)).unwrap();
        assert_eq!(loaded.site().unwrap().site_id, "json-box");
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
    fn configure_wizard_supports_claude_flags_and_entries() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("configure"),
                OsString::from("--non-interactive"),
                OsString::from("--claude-wrapper=/opt/claude-chan"),
                OsString::from("--claude-bin=/opt/claude"),
            ])
            .unwrap(),
            CliCommand::Configure(ConfigureArgs {
                non_interactive: true,
                claude_wrapper: Some("/opt/claude-chan".into()),
                claude_bin: Some("/opt/claude".into()),
                ..ConfigureArgs::default()
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("claude.json");
        let mut out = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                site_id: Some("claude-box".into()),
                listen: Some("127.0.0.1:18791".into()),
                state_dir: Some(dir.path().join("claude-state")),
                claude_wrapper: Some("/opt/claude-chan".into()),
                claude_bin: Some("/opt/claude".into()),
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
        assert_eq!(site.worker_entries[0].name, "claude");
        assert_eq!(
            site.worker_entries[0].wrapper.as_deref(),
            Some("/opt/claude-chan")
        );
        assert_eq!(site.worker_entries[0].harness.as_deref(), Some("claude"));
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/claude")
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
                OsString::from("--config=/etc/chobits/config.json"),
            ])
            .unwrap(),
            CliCommand::Status(StatusArgs {
                config: Some(PathBuf::from("/etc/chobits/config.json")),
                env_file: None,
                json: true,
            })
        );

        let dir = tempfile::tempdir().unwrap();
        let sys_dir = dir.path().join("etc-chobits");
        std::fs::create_dir_all(&sys_dir).unwrap();
        std::fs::write(sys_dir.join("chobits.json"), r#"{"site":{"id":"ignored"}}"#).unwrap();
        std::fs::write(sys_dir.join("config.toml"), "[site]\nid = \"ignored\"\n").unwrap();
        assert_eq!(
            resolve_active_config_path_with(
                None,
                |key| match key {
                    "CHOBITS_SYSTEM_CONFIG_DIR" => Some(sys_dir.clone().into_os_string()),
                    _ => None,
                },
                false,
            ),
            None
        );
        std::fs::write(sys_dir.join("config.json"), r#"{"site":{"id":"s-json"}}"#).unwrap();
        let resolved = resolve_active_config_path_with(
            None,
            |key| match key {
                "CHOBITS_SYSTEM_CONFIG_DIR" => Some(sys_dir.clone().into_os_string()),
                _ => None,
            },
            false,
        );
        assert_eq!(resolved, Some(sys_dir.join("config.json")));
    }
}
