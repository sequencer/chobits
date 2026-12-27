//! CLI subcommands for `chobits` (`serve`, `status`, `config`, `configure`, `person`, `harness`, `peer`).

pub mod config;
pub mod configure;
pub mod harness;
pub mod person;

pub use config::{
    ConfigCommand, ConfigDescribeArgs, ConfigGetArgs, ConfigSetArgs, ConfigUnsetArgs,
    ConfigValidateArgs, run_config_command,
};
pub use configure::{ConfigureArgs, run_configure};
pub use harness::{HarnessCommand, HarnessSetupArgs, HarnessUpsertArgs, run_harness_command};
pub use person::{
    PersonAdminArgs, PersonCommand, PersonCommonArgs, PersonListArgs, PersonLoginArgs,
    run_person_command,
};

use crate::config::{Settings, is_trusted_proxy_peer, parse_settings_str};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ServeArgs {
    /// Path to JSON config file (CHOBITS_CONFIG_FILE, XDG, or /etc/chobits/config.json).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Worker/agent HTTP listen IP:port (default: 127.0.0.1:8787).
    #[arg(long = "worker-listen", alias = "listen")]
    pub listen: Option<String>,
    /// Dedicated human/Studio proxy HTTP listen IP:port.
    #[arg(long = "studio-listen", alias = "proxy-listen")]
    pub proxy_listen: Option<String>,
    /// Trusted proxy peer IP or CIDR (repeatable/comma-separated; default deny).
    #[arg(long = "trusted-proxy", value_delimiter = ',')]
    pub trusted_proxies: Option<Vec<String>>,
    /// Reverse-proxy Unix socket path (default: <runtime_dir>/proxy/http.sock).
    #[arg(long)]
    pub proxy_socket: Option<PathBuf>,
    /// Disable the reverse-proxy Unix domain socket.
    #[arg(long)]
    pub no_proxy_socket: bool,
    /// Console control Unix socket path (default: <runtime_dir>/admin.sock, mode 0600).
    #[arg(long)]
    pub admin_socket: Option<PathBuf>,
    /// Disable the console control Unix domain socket.
    #[arg(long)]
    pub no_admin_socket: bool,
    /// State/database directory.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Ephemeral runtime directory.
    #[arg(long)]
    pub runtime_dir: Option<PathBuf>,
    /// Site ID used in addresses.
    #[arg(long, alias = "domain")]
    pub site_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PeerCommand {
    /// Initiate SPIFFE pairing with a remote peer site.
    Pair {
        /// Remote peer HTTPS endpoint URL.
        endpoint: String,
        /// Local console control Unix socket (default: <runtime_dir>/admin.sock).
        #[arg(long)]
        admin_socket: Option<PathBuf>,
        /// Config file used to locate admin.sock.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// List inbound/outbound peer pairing requests.
    List {
        /// Optional status filter.
        #[arg(long)]
        status: Option<String>,
        /// Local console control Unix socket (default: <runtime_dir>/admin.sock).
        #[arg(long)]
        admin_socket: Option<PathBuf>,
        /// Config file used to locate admin.sock.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Approve a pending peer pairing request.
    Approve {
        /// Pairing request ID.
        id: String,
        /// Local console control Unix socket (default: <runtime_dir>/admin.sock).
        #[arg(long)]
        admin_socket: Option<PathBuf>,
        /// Config file used to locate admin.sock.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Reject a pending peer pairing request.
    Reject {
        /// Pairing request ID.
        id: String,
        /// Local console control Unix socket (default: <runtime_dir>/admin.sock).
        #[arg(long)]
        admin_socket: Option<PathBuf>,
        /// Config file used to locate admin.sock.
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct StatusArgs {
    /// Path to JSON config file.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Optional dotenv file to load for status resolution.
    #[arg(long)]
    pub env_file: Option<PathBuf>,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve(ServeArgs),
    Status(StatusArgs),
    Config(ConfigCommand),
    Configure(ConfigureArgs),
    Person(PersonCommand),
    Harness(HarnessCommand),
    Peer(PeerCommand),
}

#[derive(Debug, Parser)]
#[command(
    name = "chobits",
    version,
    about = "Chobits server, embedded Studio, worker supervisor, and operator CLI",
    args_conflicts_with_subcommands = true
)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<CliSubcommand>,
    #[command(flatten)]
    serve: ServeArgs,
}

#[derive(Debug, Subcommand)]
enum CliSubcommand {
    /// Start the Chobits server, embedded WebUI, and configured workers (default).
    Serve(ServeArgs),
    /// Validate configuration and probe live site listener readiness.
    Status(StatusArgs),
    /// Inspect, modify, document, and validate config.json using the typed schema.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Interactive/scripted wizard to bootstrap server settings.
    Configure(ConfigureArgs),
    /// Manage local human login identities and site administrators in SQLite.
    Person {
        #[command(subcommand)]
        command: PersonCommand,
    },
    /// Manage supervised harness entries and per-harness defaults in config.
    #[command(args_conflicts_with_subcommands = true)]
    Harness {
        #[command(subcommand)]
        command: Option<HarnessCommand>,
        #[command(flatten)]
        setup: HarnessSetupArgs,
    },
    /// Manage console-only SPIFFE federation peer pairing over admin.sock.
    Peer {
        #[command(subcommand)]
        command: PeerCommand,
    },
}

impl Cli {
    pub fn into_command(self) -> CliCommand {
        match self.command {
            None => CliCommand::Serve(self.serve),
            Some(CliSubcommand::Serve(args)) => CliCommand::Serve(args),
            Some(CliSubcommand::Status(args)) => CliCommand::Status(args),
            Some(CliSubcommand::Config { command }) => CliCommand::Config(command),
            Some(CliSubcommand::Configure(args)) => CliCommand::Configure(args),
            Some(CliSubcommand::Person { command }) => CliCommand::Person(command),
            Some(CliSubcommand::Harness { command, setup }) => match command {
                Some(cmd) => CliCommand::Harness(cmd.finalize_flags()),
                None => CliCommand::Harness(HarnessCommand::Setup(setup)),
            },
            Some(CliSubcommand::Peer { command }) => CliCommand::Peer(command),
        }
    }
}

pub fn parse_args<I>(args: I) -> Result<CliCommand>
where
    I: IntoIterator<Item = OsString>,
{
    let cli = Cli::try_parse_from(args)?;
    Ok(cli.into_command())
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

/// Atomically validate and write a [`chobits_config::ConfigDocument`] to `path`.
pub(crate) fn write_config_document(
    path: &Path,
    document: &chobits_config::ConfigDocument,
) -> Result<String> {
    document
        .validate()
        .context("Configuration failed validation")?;
    let formatted = serde_json::to_string_pretty(document)? + "\n";
    let _: Settings = parse_settings_str(&formatted, Some(path))
        .context("Serialized configuration failed schema round-trip check")?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    anyhow::ensure!(
        !path.is_symlink(),
        "Refusing to replace configuration symlink {}. Edit its source instead.",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(formatted.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .with_context(|| format!("Writing configuration to {}", path.display()))?;
    Ok(formatted)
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
    check
        .site()
        .context("Generated configuration failed site validation")?;
    if validate_directory && !settings.directory.is_empty() {
        let _ = settings
            .directory()
            .context("Generated configuration failed directory validation")?;
    }
    let encoded = chobits_config::encode(serde_json::to_value(settings)?)?;
    let document: chobits_config::ConfigDocument = serde_json::from_value(encoded)?;
    write_config_document(path, &document)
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
        assert!(parse_args([OsString::from("chobits"), OsString::from("config-schema")]).is_err());
    }

    #[test]
    fn cli_parser_supports_config_subcommands() {
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("config"),
                OsString::from("get"),
                OsString::from("site.id"),
                OsString::from("--json"),
            ])
            .unwrap(),
            CliCommand::Config(ConfigCommand::Get(ConfigGetArgs {
                key: Some("site.id".into()),
                config: None,
                system: false,
                json: true,
            }))
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("config"),
                OsString::from("set"),
                OsString::from("+worker.sandbox.mask_paths=/run/spire"),
                OsString::from("-worker.sandbox.mask_paths=/old"),
            ])
            .unwrap(),
            CliCommand::Config(ConfigCommand::Set(ConfigSetArgs {
                exprs: vec![
                    "+worker.sandbox.mask_paths=/run/spire".into(),
                    "-worker.sandbox.mask_paths=/old".into(),
                ],
                config: None,
                system: false,
                json: false,
                print: false,
            }))
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("config"),
                OsString::from("describe"),
                OsString::from("site.studio"),
            ])
            .unwrap(),
            CliCommand::Config(ConfigCommand::Describe(ConfigDescribeArgs {
                prefix: Some("site.studio".into()),
                json: false,
            }))
        );
        assert_eq!(
            parse_args([
                OsString::from("chobits"),
                OsString::from("config"),
                OsString::from("validate"),
                OsString::from("--system"),
            ])
            .unwrap(),
            CliCommand::Config(ConfigCommand::Validate(ConfigValidateArgs {
                config: None,
                system: true,
            }))
        );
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
