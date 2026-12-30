//! CLI subcommands for `chobits` (`serve`, `status`, `config`, `person`, `peer`).

pub mod config;
pub mod person;

pub use config::{
    ConfigArgs, ConfigCommand, ConfigDescribeArgs, ConfigGetArgs, ConfigInitArgs, ConfigListArgs,
    ConfigSetArgs, ConfigUnsetArgs, run_config_command,
};
pub use person::{
    PersonAdminArgs, PersonCommand, PersonCommonArgs, PersonListArgs, PersonLoginArgs,
    run_person_command,
};

use crate::config::{AuthGateway, Settings, StudioStatic, is_trusted_gateway_peer};
use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ServeArgs {
    /// Check the server configuration and exit without starting listeners.
    #[arg(long)]
    pub check: bool,
    /// Path to JSON config file (CHOBITS_CONFIG_FILE, XDG, or /etc/chobits/config.json).
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Worker/agent HTTP listen IP:port (default: 127.0.0.1:8787).
    #[arg(long = "worker-listen", alias = "listen")]
    pub listen: Option<String>,
    /// TCP address for the OIDC gateway. Requires at least one trusted gateway IP or CIDR.
    #[arg(long, value_name = "IP:PORT")]
    pub auth_gateway_listen: Option<String>,
    /// Source IP or CIDR allowed to assert identity. Requires TCP and accepts repeated values.
    #[arg(long, value_delimiter = ',', value_name = "IP_OR_CIDR")]
    pub trusted_auth_gateway: Option<Vec<String>>,
    /// Receive Studio HTTP requests from a local auth gateway on this Unix socket.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["auth_gateway_listen", "trusted_auth_gateway"])]
    pub auth_gateway_socket: Option<String>,
    /// Disable the auth gateway HTTP interface.
    #[arg(long, conflicts_with_all = ["auth_gateway_socket", "auth_gateway_listen", "trusted_auth_gateway"])]
    pub no_auth_gateway: bool,
    /// TCP address for unauthenticated static Studio SPA assets.
    #[arg(long, value_name = "IP:PORT")]
    pub studio_static_listen: Option<String>,
    /// Allow binding --studio-static-listen to a non-loopback address.
    #[arg(long)]
    pub studio_static_allow_non_loopback: bool,
    /// Serve unauthenticated static Studio SPA assets on this Unix socket.
    #[arg(long, value_name = "PATH", conflicts_with_all = ["studio_static_listen", "studio_static_allow_non_loopback"])]
    pub studio_static_socket: Option<String>,
    /// Disable the static Studio SPA asset listener.
    #[arg(long, conflicts_with_all = ["studio_static_socket", "studio_static_listen", "studio_static_allow_non_loopback"])]
    pub no_studio_static: bool,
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
    /// Request SPIFFE pairing and wait up to five minutes for remote approval.
    Pair {
        /// Remote peer HTTPS endpoint URL.
        endpoint: String,
        #[command(flatten)]
        console: ConsoleArgs,
    },
    /// List inbound/outbound peer pairing requests.
    List {
        /// Filter by effective request status.
        #[arg(long, value_parser = ["pending", "approved", "rejected", "expired"])]
        status: Option<String>,
        #[command(flatten)]
        console: ConsoleArgs,
    },
    /// Approve a pending inbound pairing request.
    Approve {
        /// Pairing request ID.
        id: String,
        #[command(flatten)]
        console: ConsoleArgs,
    },
    /// Reject a pending inbound pairing request.
    Reject {
        /// Pairing request ID.
        id: String,
        #[command(flatten)]
        console: ConsoleArgs,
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

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum BlobsCommand {
    /// Run offline Share Server garbage collection over the admin Unix socket.
    Gc {
        #[command(flatten)]
        console: ConsoleArgs,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CliCommand {
    Serve(ServeArgs),
    Status(StatusArgs),
    Config(ConfigArgs),
    Person(PersonCommand),
    Peer(PeerCommand),
    Blobs(BlobsCommand),
}

#[derive(Debug, Parser)]
#[command(
    name = "chobits",
    version,
    about = "Chobits server, embedded Studio, and operator CLI",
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
    /// Start the Chobits server and embedded WebUI (default).
    Serve(ServeArgs),
    /// Validate configuration and probe live site listener readiness.
    Status(StatusArgs),
    /// Initialize, inspect, or edit configuration.
    Config(ConfigArgs),
    /// Manage local human login identities and site administrators.
    Person {
        #[command(subcommand)]
        command: PersonCommand,
    },
    /// Manage console-only SPIFFE federation peer pairing over admin.sock.
    Peer {
        #[command(subcommand)]
        command: PeerCommand,
    },
    /// Manage Share Server blob storage maintenance over admin.sock.
    Blobs {
        #[command(subcommand)]
        command: BlobsCommand,
    },
}

impl Cli {
    pub fn into_command(self) -> CliCommand {
        match self.command {
            None => CliCommand::Serve(self.serve),
            Some(CliSubcommand::Serve(args)) => CliCommand::Serve(args),
            Some(CliSubcommand::Status(args)) => CliCommand::Status(args),
            Some(CliSubcommand::Config(args)) => CliCommand::Config(args),
            Some(CliSubcommand::Person { command }) => CliCommand::Person(command),
            Some(CliSubcommand::Peer { command }) => CliCommand::Peer(command),
            Some(CliSubcommand::Blobs { command }) => CliCommand::Blobs(command),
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
        bail!("Input ended before the prompt was answered");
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
            bail!("Input ended before the prompt was answered");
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
    let settings = Settings::load_from_path(config_path)?;
    anyhow::ensure!(
        settings.admin_socket_enabled(),
        "The admin socket is disabled in this configuration"
    );
    Ok(settings.admin_socket_path())
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConsoleArgs {
    /// Local Unix socket (CHOBITS_ADMIN_SOCKET or <runtime_dir>/admin.sock).
    #[arg(long)]
    admin_socket: Option<PathBuf>,
    /// Config file used to locate admin.sock.
    #[arg(long)]
    config: Option<PathBuf>,
}

struct Console {
    path: PathBuf,
    client: reqwest::Client,
}

impl ConsoleArgs {
    #[cfg(unix)]
    fn connect(&self) -> Result<Console> {
        let path = resolve_admin_socket_path(self.admin_socket.as_deref(), self.config.as_deref())?;
        let client = reqwest::Client::builder()
            .unix_socket(path.clone())
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(45))
            .build()?;
        Ok(Console { path, client })
    }

    #[cfg(not(unix))]
    fn connect(&self) -> Result<Console> {
        bail!("Console commands require a Unix domain socket (admin.sock)")
    }
}

impl Console {
    async fn request<T: serde::de::DeserializeOwned>(
        &self,
        path: &str,
        body: Option<Value>,
    ) -> Result<T> {
        let url = format!("http://localhost/admin/v1/{path}");
        let request = match body {
            Some(body) => self.client.post(url).json(&body),
            None => self.client.get(url),
        };
        let response = request.send().await.with_context(|| {
            format!(
                "Failed to contact {} (is `chobits serve` running?)",
                self.path.display()
            )
        })?;
        let status = response.status();
        if !status.is_success() {
            bail!(
                "Console request failed ({status}): {}",
                response.text().await?
            );
        }
        Ok(response.json().await?)
    }

    async fn pair(&self, endpoint: String) -> Result<()> {
        use crate::federation::peering::PeerRequestRecord;
        use tokio::time::{Duration, sleep, timeout};

        let mut request: PeerRequestRecord = self
            .request("peers/pair", Some(json!({ "endpoint": endpoint })))
            .await?;
        if request.status == "pending" {
            eprintln!(
                "Waiting for {} to approve pairing before {}.",
                request.peer_site_id, request.expires_at
            );
            if let Some(id) = request.remote_request_id {
                eprintln!("On the receiving site, run `chobits peer approve {id}`.");
            } else {
                eprintln!(
                    "On the receiving site, find nonce {} in `chobits peer list --status pending`.",
                    request.pair_nonce
                );
            }
            let path = format!("peers/requests/{}", request.id);
            let remaining = (request.expires_at - chrono::Utc::now())
                .to_std()
                .unwrap_or_default();
            // Read the authoritative status once at the deadline, including decisions
            // made between the last poll and expiry.
            let deadline = tokio::time::Instant::now() + remaining;
            while request.status == "pending" {
                sleep(
                    deadline
                        .saturating_duration_since(tokio::time::Instant::now())
                        .min(Duration::from_secs(1)),
                )
                .await;
                let last = tokio::time::Instant::now() >= deadline;
                request = timeout(Duration::from_secs(3), self.request(&path, None))
                    .await
                    .context("Timed out reading peer pairing status")??;
                if last && request.status == "pending" {
                    bail!("Timed out waiting for remote approval");
                }
            }
        }
        println!("{}", serde_json::to_string_pretty(&request)?);
        if request.status != "approved" {
            bail!("Peer pairing {}", request.status);
        }
        Ok(())
    }

    async fn decide(&self, id: String, approve: bool) -> Result<Value> {
        let id = uuid::Uuid::parse_str(&id).context("Invalid pairing request ID")?;
        self.request(
            &format!("peers/requests/{id}/decision"),
            Some(json!({ "approve": approve })),
        )
        .await
    }
}

pub async fn run_blobs_command(cmd: BlobsCommand) -> Result<()> {
    match cmd {
        BlobsCommand::Gc { console } => {
            let result: Value = console.connect()?.request("blobs/gc", Some(json!({}))).await?;
            println!("{}", serde_json::to_string_pretty(&result)?);
            Ok(())
        }
    }
}

pub async fn run_peer_command(cmd: PeerCommand) -> Result<()> {
    let result = match cmd {
        PeerCommand::Pair { endpoint, console } => return console.connect()?.pair(endpoint).await,
        PeerCommand::List { status, console } => {
            let path = match status {
                Some(s) => format!("peers/requests?status={s}"),
                None => "peers/requests".to_owned(),
            };
            console.connect()?.request(&path, None).await?
        }
        PeerCommand::Approve { id, console } => console.connect()?.decide(id, true).await?,
        PeerCommand::Reject { id, console } => console.connect()?.decide(id, false).await?,
    };
    println!("{}", serde_json::to_string_pretty(&result)?);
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

async fn probe_tcp_http_response(addr: SocketAddr, path: &str) -> Result<(u16, String), String> {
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
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    let _ = tokio::time::timeout(timeout, async {
        while buf.len() < 16_384 {
            match stream.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
    })
    .await;
    let raw = String::from_utf8_lossy(&buf);
    let status_line = raw.lines().next().unwrap_or("");
    let code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| format!("tcp://{addr}{path}: invalid HTTP response '{status_line}'"))?;
    let body = raw
        .split_once("\r\n\r\n")
        .map(|(_, b)| b.trim().to_owned())
        .unwrap_or_default();
    Ok((code, body))
}

async fn probe_tcp_http_status(addr: SocketAddr, path: &str) -> Result<u16, String> {
    probe_tcp_http_response(addr, path).await.map(|(c, _)| c)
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
    let mut readiness_detail: Option<Value> = None;
    match probe_tcp_http_response(worker_target, "/readyz").await {
        Ok((code, body)) if (200..300).contains(&code) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                readiness_detail = Some(parsed);
            }
            checks.push(json!({
                "name": "worker_listener",
                "ok": true,
                "detail": format!("http://{worker_target}/readyz -> {code}")
            }));
        }
        Ok((code, body)) => {
            if let Ok(parsed) = serde_json::from_str::<Value>(&body) {
                readiness_detail = Some(parsed);
            }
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

    let gateway = match &site.auth_gateway {
        AuthGateway::Disabled => Value::Null,
        AuthGateway::Unix { socket_path } => {
            #[cfg(unix)]
            {
                let result = probe_unix_http_status(socket_path, "/api/v1/ready").await;
                let ok = matches!(result, Ok(200..=299));
                healthy &= ok;
                let detail = match result {
                    Ok(code) => format!("unix://{}/api/v1/ready -> {code}", socket_path.display()),
                    Err(err) => err.to_string(),
                };
                checks.push(json!({"name": "auth_gateway", "ok": ok, "detail": detail}));
            }
            json!({"socket_path": socket_path})
        }
        AuthGateway::Tcp {
            listen_addr,
            trusted_ips,
        } => {
            let target = chobits_config::connect_target_for_bind_addr(*listen_addr);
            let trusted = is_trusted_gateway_peer(trusted_ips, target.ip());
            let (ok, detail) = match probe_tcp_http_status(target, "/api/v1/ready").await {
                Ok(403) if !trusted => (
                    true,
                    format!("http://{target}/api/v1/ready -> 403 (trusted-peer gate active)"),
                ),
                Ok(code) => (
                    trusted && (200..300).contains(&code),
                    format!("http://{target}/api/v1/ready -> {code}"),
                ),
                Err(err) => (false, err.to_string()),
            };
            healthy &= ok;
            checks.push(json!({"name": "auth_gateway", "ok": ok, "detail": detail}));
            json!({"listen_addr": listen_addr.to_string(), "trusted_ips": trusted_ips.iter().map(ToString::to_string).collect::<Vec<_>>()})
        }
    };

    let studio_static = match &site.studio_static {
        StudioStatic::Disabled => Value::Null,
        StudioStatic::Unix { socket_path } => {
            #[cfg(unix)]
            {
                let result = probe_unix_http_status(socket_path, "/").await;
                let ok = matches!(result, Ok(200..=299));
                healthy &= ok;
                let detail = match result {
                    Ok(code) => format!("unix://{}/ -> {code}", socket_path.display()),
                    Err(err) => err.to_string(),
                };
                checks.push(json!({"name": "studio_static", "ok": ok, "detail": detail}));
            }
            json!({"socket_path": socket_path})
        }
        StudioStatic::Tcp { listen_addr } => {
            let target = chobits_config::connect_target_for_bind_addr(*listen_addr);
            let (ok, detail) = match probe_tcp_http_status(target, "/").await {
                Ok(code) => (
                    (200..=299).contains(&code),
                    format!("http://{target}/ -> {code}"),
                ),
                Err(err) => (false, err.to_string()),
            };
            healthy &= ok;
            checks.push(json!({"name": "studio_static", "ok": ok, "detail": detail}));
            json!({"listen_addr": listen_addr.to_string()})
        }
    };

    let db_state = readiness_detail
        .as_ref()
        .and_then(|v| v.get("database"))
        .and_then(Value::as_str)
        .unwrap_or("unavailable");
    let babylon_state = readiness_detail
        .as_ref()
        .and_then(|v| v.get("babylon"))
        .and_then(Value::as_str)
        .unwrap_or("unavailable");
    let aigis_state = readiness_detail
        .as_ref()
        .and_then(|v| v.get("aigis"))
        .and_then(Value::as_str)
        .unwrap_or(if site.aigis.enabled {
            "unavailable"
        } else {
            "disabled"
        });
    let readiness_status = readiness_detail
        .as_ref()
        .and_then(|v| v.get("status"))
        .and_then(Value::as_str)
        .unwrap_or(if healthy { "ready" } else { "degraded" });

    let payload = json!({
        "healthy": healthy,
        "status": readiness_status,
        "database": db_state,
        "babylon": babylon_state,
        "aigis": aigis_state,
        "site_id": site.site_id,
        "config_path": active_cfg_path.as_ref().map(|p| p.display().to_string()),
        "listen_addr": site.listen_addr.to_string(),
        "auth_gateway": gateway,
        "studio_static": studio_static,
        "checks": checks,
    });

    if args.json {
        println!("{}", serde_json::to_string_pretty(&payload)?);
    } else {
        println!(
            "site={} healthy={} status={} database={} babylon={} aigis={} config={}",
            site.site_id,
            healthy,
            readiness_status,
            db_state,
            babylon_state,
            aigis_state,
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
                OsString::from("--check"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                config: None,
                check: true,
                listen: Some("127.0.0.1:9000".into()),
                auth_gateway_listen: None,
                trusted_auth_gateway: None,
                auth_gateway_socket: None,
                no_auth_gateway: false,
                studio_static_listen: None,
                studio_static_allow_non_loopback: false,
                studio_static_socket: None,
                no_studio_static: false,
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
                OsString::from("--auth-gateway-listen=0.0.0.0:8789"),
                OsString::from("--trusted-auth-gateway=127.0.0.1,10.233.1.0/24"),
                OsString::from("--trusted-auth-gateway"),
                OsString::from("::1"),
            ])
            .unwrap(),
            CliCommand::Serve(ServeArgs {
                auth_gateway_listen: Some("0.0.0.0:8789".into()),
                trusted_auth_gateway: Some(vec![
                    "127.0.0.1".into(),
                    "10.233.1.0/24".into(),
                    "::1".into(),
                ]),
                ..ServeArgs::default()
            })
        );
        assert!(parse_args([OsString::from("chobits"), OsString::from("--bogus")]).is_err());
        assert!(parse_args([OsString::from("chobits"), OsString::from("wat")]).is_err());
        assert!(parse_args([OsString::from("chobits"), OsString::from("config-schema")]).is_err());
    }

    #[test]
    fn cli_parser_supports_config_subcommands() {
        let cfg = |args: &[&str]| {
            let argv = ["chobits", "config"]
                .into_iter()
                .chain(args.iter().copied());
            let CliCommand::Config(parsed) = parse_args(argv.map(OsString::from)).unwrap() else {
                panic!("expected config");
            };
            parsed
        };
        assert_eq!(
            cfg(&["get", "site.id", "--json"]).command,
            ConfigCommand::Get(ConfigGetArgs {
                key: Some("site.id".into()),
                json: true,
            })
        );
        assert_eq!(
            cfg(&["set", "site.id=dev", "log_filter=info"]).command,
            ConfigCommand::Set(ConfigSetArgs {
                exprs: vec!["site.id=dev".into(), "log_filter=info".into()],
                ..Default::default()
            })
        );
        assert_eq!(
            cfg(&["describe", "site.auth_gateway"]).command,
            ConfigCommand::Describe(ConfigDescribeArgs {
                prefix: Some("site.auth_gateway".into()),
                json: false,
            })
        );
        assert_eq!(
            cfg(&["--config", "test.json", "init", "--site-id", "dev"]),
            cfg(&["init", "--site-id", "dev", "--config", "test.json"])
        );
        assert!(parse_args(["chobits", "configure"].map(OsString::from)).is_err());
        assert!(parse_args(["chobits", "config", "validate"].map(OsString::from)).is_err());
        assert!(parse_args(["chobits", "harness", "list"].map(OsString::from)).is_err());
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
                console: ConsoleArgs {
                    admin_socket: Some(PathBuf::from("/run/chobits/admin.sock")),
                    config: None,
                },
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
                console: ConsoleArgs::default(),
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
                console: ConsoleArgs::default(),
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
                console: ConsoleArgs::default(),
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
