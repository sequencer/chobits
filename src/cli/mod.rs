//! CLI subcommands for `chobits` (`serve`, `status`, `configure`, `person`, `harness`, `peer`).

pub mod configure;
pub mod harness;
pub mod person;

pub use configure::{ConfigureArgs, run_configure};
pub use harness::{HarnessCommand, HarnessSetupArgs, HarnessUpsertArgs, run_harness_command};
pub use person::{
    PersonAdminArgs, PersonCommand, PersonCommonArgs, PersonListArgs, PersonLoginArgs,
    run_person_command,
};

use crate::config::{Settings, is_trusted_proxy_peer, parse_settings_str};
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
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
    ConfigSchema,
    Serve(ServeArgs),
    Status(StatusArgs),
    Configure(ConfigureArgs),
    Person(PersonCommand),
    Harness(HarnessCommand),
    Peer(PeerCommand),
    Help,
    Version,
}

pub fn help_text() -> &'static str {
    "\
Usage:
  chobits [serve] [OPTIONS]
  chobits status [--json] [--config <PATH>] [--env-file <PATH>]
  chobits config-schema
  chobits configure [OPTIONS]
  chobits person <list|login|admin|archive|unarchive|delete> [ARGS] [OPTIONS]
  chobits harness [list|setup|add|set|remove|enable|disable] [ARGS] [OPTIONS]
  chobits peer <pair|list|approve|reject> [ARGS] [OPTIONS]

Subcommands:
  serve                Start the Chobits server, embedded WebUI, and configured workers (default)
  status               Validate configuration and probe live site listener readiness
  config-schema        Print the JSON Schema for config.json
  configure            Interactive/scripted wizard to configure server bring-up settings
  person               Manage local human login identities and site administrators in SQLite
  harness              Manage supervised harness entries and per-harness defaults in config
  peer                 Manage console-only SPIFFE federation peer pairing over admin.sock

Default Paths:
  System mode (--system, system UID, or system HOME):
    config: /etc/chobits/config.json   state: /var/lib/chobits   runtime: /run/chobits
  User mode (regular user with non-system HOME or explicit XDG_*):
    config: $XDG_CONFIG_HOME/chobits/config.json (~/.config/chobits/config.json)
    state:  $XDG_DATA_HOME/chobits (~/.local/share/chobits)
    runtime: $XDG_RUNTIME_DIR/chobits (fallback: <state_dir>/run)

Serve Options:
  --config <PATH>            Path to JSON config file (CHOBITS_CONFIG_FILE, XDG, or /etc/chobits/config.json)
  --site-id <DOMAIN>         Site ID used in addresses (alias: --domain)
  --worker-listen <ADDR>     Worker/agent HTTP listen IP:port (default: 127.0.0.1:8787)
  --studio-listen <ADDR>     Dedicated human/Studio proxy HTTP listen IP:port
  --trusted-proxy <IP/CIDR>  Trusted proxy peer IP or CIDR (repeatable/comma-separated; default deny)
  --proxy-socket <PATH>      Reverse-proxy Unix socket path (default: <runtime_dir>/proxy/http.sock)
  --no-proxy-socket          Disable the reverse-proxy Unix domain socket
  --admin-socket <PATH>      Console control Unix socket path (default: <runtime_dir>/admin.sock, mode 0600)
  --no-admin-socket          Disable the console control Unix domain socket
  --state-dir <PATH>         State/database directory
  --runtime-dir <PATH>       Ephemeral runtime directory

Configure Options (server bring-up; preserves existing harness entries):
  --config <PATH>            Target JSON config file path
  --system                   Use system paths (/etc/chobits/config.json, /var/lib/chobits, /run/chobits)
  --site-id <DOMAIN>         Site ID used in addresses (alias: --domain)
  --description <TEXT>       Human description of site capabilities for discovery
  --state-dir <PATH>         Persistent state/database directory
  --runtime-dir <PATH>       Ephemeral runtime directory
  --workspaces-dir <PATH>    Per-thread workspaces root directory
  --database-path <PATH>     SQLite database path (default: <state_dir>/site.db)
  --studio-assets-dir <PATH> Path to prebuilt Studio SPA directory
  --secrets-key-file <PATH>  Path to site secrets encryption key file
  --max-agent-hop-depth <N>  Autonomous agent hop budget (1..=256)
  --max-worker-permission <PERM>  Site permission ceiling, default workspace-write (read-only|workspace-write|full-access)
  --worker-listen <ADDR>     Worker/agent HTTP listen IP:port
  --allow-non-loopback       Allow worker HTTP listener to bind non-loopback address
  --no-allow-non-loopback    Disallow non-loopback worker HTTP listener binding
  --advertised-url <URL>     HTTPS origin advertised to peers
  --studio-listen <ADDR>     Dedicated human/Studio proxy HTTP listen IP:port (empty clears)
  --trusted-proxy <IP/CIDR>  Trusted proxy peer IP or CIDR (repeatable/comma-separated)
  --clear-trusted-proxies    Clear trusted proxy allowlist
  --proxy-socket <PATH>      Reverse-proxy Unix socket path
  --enable-proxy-socket      Enable the reverse-proxy Unix socket
  --no-proxy-socket          Disable the reverse-proxy Unix socket
  --admin-socket <PATH>      Console control Unix socket path
  --enable-admin-socket      Enable the console control Unix socket
  --no-admin-socket          Disable the console control Unix socket
  --peer-listen <ADDR>       Dedicated peer SPIFFE mTLS listen IP:port (empty clears)
  --max-request-bytes <N>    Maximum HTTP JSON request body size in bytes
  --worker-token-file <PATH> Path to file containing worker bearer token
  --generate-worker-token    Create a private worker-token file beside the config or at --worker-token-file
  --worker-heartbeat-ms <N>  Worker heartbeat interval in milliseconds
  --worker-poll-ms <N>       Worker poll interval in milliseconds
  --worker-max-concurrency <N>       Max concurrent turns per worker
  --max-idle-sessions <N>    Max warm harness sessions per worker
  --idle-session-timeout-secs <N> Idle warm session TTL in seconds
  --bwrap-bin <PATH>         Bubblewrap executable path (empty clears)
  --sandbox-mask-path <PATH> Sandbox mask path (repeatable, ':' or ',' separated)
  --harness-state-dir <PATH> Harness state dir for sandbox (repeatable, ':' or ',' separated)
  --storage-backend <TYPE>   Blob storage backend: fs | s3 | memory
  --storage-root <PATH>      Filesystem blob storage root directory
  --s3-bucket <NAME>         S3 bucket name
  --s3-prefix <PREFIX>       S3 object prefix
  --s3-region <REGION>       S3 region
  --s3-endpoint <URL>        S3 custom endpoint URL
  --max-blob-bytes <N>       Maximum blob upload size in bytes
  --directory-url <URL>      Optional federation directory URL (empty clears)
  --directory-spiffe-path <PATH> Expected SPIFFE path for directory
  --allow-loopback-peers     Allow loopback peer endpoints during pairing
  --no-allow-loopback-peers  Disallow loopback peer endpoints during pairing
  --spiffe-socket <PATH>     SPIRE Workload API Unix socket path
  --spiffe-trust-domain <D>  Allowed SPIFFE trust domain (repeatable/comma-separated)
  --spiffe-auto-accept-peer <P> Auto-accepted peer SPIFFE/site pattern (repeatable/comma-separated)
  --spiffe-peer <URL>        Bootstrap peer endpoint URL (repeatable/comma-separated)
  --tls-cert <PATH>          SPIFFE/mTLS PEM certificate path
  --tls-key <PATH>           SPIFFE/mTLS PEM private key path
  --tls-bundle <PATH>        SPIFFE/mTLS PEM CA bundle path
  --directory-listen <ADDR>  Directory service listen IP:port
  --directory-db-path <PATH> Directory service SQLite database path
  --directory-require-spiffe-read     Require SPIFFE cert on directory reads
  --no-directory-require-spiffe-read  Allow unauthenticated directory reads
  --log-filter <DIRECTIVES>  Tracing log filter directive (e.g. info,chobits=debug)
  --non-interactive          Run without interactive prompts
  --print                    Print generated config to stdout

Person Subcommands (local accounts & site admins in SQLite):
  person list [--all] [--json] [COMMON]
  person login [--issuer <URL>] [--subject <SUB>] [--name <HANDLE>] [--display-name <TEXT>]
               [--admin] [--non-interactive] [COMMON]
  person admin [<USER>...] [--grant <U>] [--revoke <U>] [--clear] [--non-interactive] [COMMON]
  person archive <USER> [COMMON]
  person unarchive <USER> [COMMON]
  person delete <USER> [COMMON]
  Common flags: --config <PATH> --system --domain <DOMAIN> --state-dir <PATH> --database-url <PATH> --json

Harness Subcommands (supervised harnesses in config.json):
  harness list [--config <PATH>] [--system] [--json]
  harness setup [--config <PATH>] [--system] [--non-interactive] [--print]
  harness add <HARNESS> [--adapter-binary <PATH>] [--cli-binary <PATH>] [OPTIONS]
  harness set <HARNESS> [OPTIONS]
  harness remove <HARNESS> [--config <PATH>] [--system] [--print]
  harness enable <HARNESS> [--config <PATH>] [--system] [--print]
  harness disable <HARNESS> [--config <PATH>] [--system] [--print]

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
        "config-schema" if items.len() == 1 => Ok(CliCommand::ConfigSchema),
        "-h" | "--help" | "help" => Ok(CliCommand::Help),
        "-V" | "--version" => Ok(CliCommand::Version),
        "configure" => configure::parse_configure(&items[1..]),
        "person" => person::parse_person(&items[1..]),
        "harness" => harness::parse_harness(&items[1..]),
        "serve" => parse_serve(&items[1..]),
        "status" => parse_status(&items[1..]),
        "peer" => parse_peer(&items[1..]),
        first if first.starts_with('-') => parse_serve(&items),
        other => bail!("Unknown subcommand '{other}'. Run `chobits --help` for usage."),
    }
}

pub(crate) fn take_flag_value(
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

pub(crate) fn push_csv_values(target: &mut Option<Vec<String>>, raw: &str) {
    let list = target.get_or_insert_with(Vec::new);
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        list.push(part.to_owned());
    }
}

pub(crate) fn push_path_list_values(target: &mut Option<Vec<PathBuf>>, raw: &str) {
    let list = target.get_or_insert_with(Vec::new);
    for part in raw
        .split([':', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        list.push(PathBuf::from(part));
    }
}

pub(crate) fn flag_matches(arg: &str, name: &str) -> bool {
    arg == name || arg.starts_with(&format!("{name}="))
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
            _ if flag_matches(arg, "--config")
                || flag_matches(arg, "--listen") || flag_matches(arg, "--worker-listen")
                || flag_matches(arg, "--proxy-listen") || flag_matches(arg, "--studio-listen")
                || flag_matches(arg, "--trusted-proxy")
                || flag_matches(arg, "--proxy-socket")
                || flag_matches(arg, "--admin-socket")
                || flag_matches(arg, "--state-dir")
                || flag_matches(arg, "--runtime-dir")
                || flag_matches(arg, "--domain")
                || flag_matches(arg, "--site-id") =>
            {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--worker-listen" | "--listen" => parsed.listen = Some(val),
                    "--studio-listen" | "--proxy-listen" => parsed.proxy_listen = Some(val),
                    "--trusted-proxy" => push_csv_values(&mut parsed.trusted_proxies, &val),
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
            _ if flag_matches(arg, "--config") || flag_matches(arg, "--env-file") => {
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

fn parse_peer(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!(
            "Missing `chobits peer` subcommand (expected `pair`, `list`, `approve`, or `reject`)."
        );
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
            _ if flag_matches(arg, "--admin-socket")
                || flag_matches(arg, "--config")
                || flag_matches(arg, "--status") =>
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
                bail!(
                    "Usage: chobits peer pair <ENDPOINT> [--admin-socket <PATH>] [--config <PATH>]"
                );
            }
            Ok(CliCommand::Peer(PeerCommand::Pair {
                endpoint: positionals.remove(0),
                admin_socket,
                config,
            }))
        }
        "list" => {
            if !positionals.is_empty() {
                bail!(
                    "Usage: chobits peer list [--status <STATUS>] [--admin-socket <PATH>] [--config <PATH>]"
                );
            }
            Ok(CliCommand::Peer(PeerCommand::List {
                status,
                admin_socket,
                config,
            }))
        }
        "approve" => {
            if positionals.len() != 1 {
                bail!(
                    "Usage: chobits peer approve <ID> [--admin-socket <PATH>] [--config <PATH>]"
                );
            }
            Ok(CliCommand::Peer(PeerCommand::Approve {
                id: positionals.remove(0),
                admin_socket,
                config,
            }))
        }
        "reject" => {
            if positionals.len() != 1 {
                bail!(
                    "Usage: chobits peer reject <ID> [--admin-socket <PATH>] [--config <PATH>]"
                );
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

pub(crate) fn prompt_value(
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

pub(crate) fn prompt_bool(
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
    label: &str,
    default: bool,
) -> Result<bool> {
    let hint = if default { "Y/n" } else { "y/N" };
    loop {
        write!(writer, "{label} [{hint}]: ")?;
        writer.flush()?;
        let mut line = String::new();
        let bytes = reader.read_line(&mut line)?;
        if bytes == 0 {
            return Ok(default);
        }
        match line.trim().to_ascii_lowercase().as_str() {
            "" => return Ok(default),
            "y" | "yes" | "true" | "1" => return Ok(true),
            "n" | "no" | "false" | "0" => return Ok(false),
            other => {
                writeln!(writer, "Please answer 'y' or 'n' (got '{other}').")?;
            }
        }
    }
}

pub(crate) fn non_empty(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// Load a JSON config file strictly from disk WITHOUT applying runtime environment variables,
/// so editing commands never bake shell env vars (like `CHOBITS_STUDIO_DIST`, `RUST_LOG`, or
/// `CHOBITS_WORKER_TOKEN`) into the config file.
pub(crate) fn load_raw_settings_for_edit(path: &Path) -> Result<Option<Settings>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Reading existing config {}", path.display()))?;
    let parsed: Settings = parse_settings_str(&raw, Some(path))
        .with_context(|| format!("Parsing existing config {}", path.display()))?;
    Ok(Some(parsed))
}

/// Validate and serialize `Settings` to pretty JSON, writing atomically to `path`.
pub(crate) fn write_validated_settings(
    path: &Path,
    settings: &Settings,
    validate_directory: bool,
) -> Result<String> {
    // Editing can happen before provisioning credentials on the target host.
    let mut check = settings.clone();
    check.worker.token_file = None;
    check.site().context("Generated configuration failed site validation")?;
    if validate_directory && !settings.directory.is_empty() {
        let _ = settings
            .directory()
            .context("Generated configuration failed directory validation")?;
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    let document = chobits_config::encode(serde_json::to_value(settings)?)?;
    let formatted = serde_json::to_string_pretty(&document)? + "\n";
    let _: Settings = parse_settings_str(&formatted, Some(path))
        .context("Serialized configuration failed schema round-trip check")?;
    anyhow::ensure!(!path.is_symlink(), "Refusing to replace configuration symlink {}. Edit its source instead.", path.display());
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(formatted.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path).with_context(|| format!("Writing configuration to {}", path.display()))?;
    Ok(formatted)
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
        format!(
            "{method} {path_and_query} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
        )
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
                let sock = resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    "/admin/v1/peers/pair",
                    Some(&json!({ "endpoint": endpoint })),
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
                let sock = resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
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
                let sock = resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let path = format!("/admin/v1/peers/requests/{id}/decision");
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    &path,
                    Some(&json!({ "approve": true })),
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
                let sock = resolve_admin_socket_path(admin_socket.as_deref(), config.as_deref())?;
                let path = format!("/admin/v1/peers/requests/{id}/decision");
                let (status, body) = unix_admin_json_request(
                    &sock,
                    "POST",
                    &path,
                    Some(&json!({ "approve": false })),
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

    let worker_target = chobits_config::connect_target_for_bind_addr(site.listen_addr);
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
        let proxy_target = chobits_config::connect_target_for_bind_addr(proxy_bind);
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

    #[test]
    fn cli_parser_supports_bare_serve_status_peer_and_rejects_unknown_flags() {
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
        assert!(parse_args([OsString::from("chobits"), OsString::from("--bogus")]).is_err());
        assert!(parse_args([OsString::from("chobits"), OsString::from("wat")]).is_err());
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
}
