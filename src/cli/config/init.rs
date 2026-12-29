//! Interactive server configuration wizard.

use super::{load_document_for_edit, write_config_document};
use crate::cli::{non_empty, prompt_bool};
use crate::config::{ResolvedConfigDefaults, detect_default_site_domain, detect_site_features};
use crate::federation::types::normalize_permission;
use anyhow::{Context, Result, bail};
use chobits_config::{
    AuthGatewayConfig, BlobBackend, BlobsConfig, FederationConfig, PathsConfig, Permission,
    SiteConfig, SpiffeConfig, WorkerApiConfig, WorkerSection,
};
use clap::Args;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigInitArgs {
    /// Site ID used in addresses.
    #[arg(long, alias = "domain")]
    pub site_id: Option<String>,
    /// Create a private worker-token file at the selected path or beside the config.
    #[arg(long)]
    pub generate_worker_token: bool,
    /// Print generated config to stdout.
    #[arg(long)]
    pub print: bool,
}

fn prompt_value(
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
    label: &str,
    default: &str,
) -> Result<String> {
    let answer = crate::cli::prompt_value(reader, writer, label, default)?;
    Ok(if answer == "-" { String::new() } else { answer })
}

fn valid_site_domain(clean: &str) -> bool {
    !clean.is_empty()
        && clean.len() <= 128
        && clean
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

fn parse_perm(raw: &str) -> Result<Permission> {
    match normalize_permission(raw)? {
        Some("read-only") => Ok(Permission::ReadOnly),
        Some("workspace-write") => Ok(Permission::WorkspaceWrite),
        Some("full-access") => Ok(Permission::FullAccess),
        other => bail!("Invalid permission '{other:?}'"),
    }
}

fn parse_num<T: std::str::FromStr>(label: &str, val: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    val.trim()
        .parse::<T>()
        .map_err(|e| anyhow::anyhow!("Invalid value '{val}' for {label}: {e}"))
}

fn split_csv_opt(raw: &str) -> Option<Vec<String>> {
    let items: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    (!items.is_empty()).then_some(items)
}

fn write_secret_file(path: &Path, content: &str) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .with_context(|| format!("Creating new worker token file {}", path.display()))?;
    writeln!(file, "{content}")?;
    Ok(())
}

fn prompt_gateway(
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
    current: Option<&Option<AuthGatewayConfig>>,
) -> Result<Option<Option<AuthGatewayConfig>>> {
    let default_mode = match current {
        Some(None) => "disabled",
        Some(Some(g)) if g.listen_addr.is_some() || g.trusted_ips.is_some() => "tcp",
        _ => "unix",
    };
    let previous = current.and_then(Option::as_ref);
    loop {
        let mode = prompt_value(
            reader,
            writer,
            "Auth gateway for Studio (unix/tcp/disabled)",
            default_mode,
        )?;
        let gateway = match mode.as_str() {
            "disabled" => return Ok(Some(None)),
            "unix" => {
                let path = prompt_value(
                    reader,
                    writer,
                    "Unix socket path (empty for <runtime_dir>/proxy/http.sock)",
                    previous
                        .and_then(|g| g.socket_path.as_deref())
                        .unwrap_or_default(),
                )?;
                let Some(path) = non_empty(Some(path)) else {
                    return Ok(None);
                };
                AuthGatewayConfig {
                    socket_path: Some(path),
                    ..Default::default()
                }
            }
            "tcp" => {
                let addr = prompt_value(
                    reader,
                    writer,
                    "Auth gateway listener (IP:port)",
                    previous
                        .and_then(|g| g.listen_addr.as_deref())
                        .unwrap_or_default(),
                )?;
                let trusted = previous
                    .and_then(|g| g.trusted_ips.as_ref())
                    .map(|v| v.join(","))
                    .unwrap_or_default();
                let peers = prompt_value(
                    reader,
                    writer,
                    "Trusted gateway source IPs or CIDRs (comma-separated)",
                    &trusted,
                )?;
                AuthGatewayConfig {
                    listen_addr: Some(addr),
                    trusted_ips: split_csv_opt(&peers),
                    ..Default::default()
                }
            }
            _ => {
                writeln!(writer, "Choose unix, tcp or disabled.")?;
                continue;
            }
        };
        match gateway.resolve() {
            Ok(_) => return Ok(Some(Some(gateway))),
            Err(err) => writeln!(writer, "{err}")?,
        }
    }
}

pub(super) fn run_init(
    args: ConfigInitArgs,
    defaults: ResolvedConfigDefaults,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    let target_path = defaults.config_path;
    let mut doc = load_document_for_edit(&target_path)?.unwrap_or_default();

    let preview_features = detect_site_features();

    writeln!(writer, "Chobits server configuration wizard")?;
    writeln!(writer, "Target config: {}", target_path.display())?;
    writeln!(
        writer,
        "Detected host: os={}, arch={}, hostname={}, cpu_cores={}, memory_gb={}",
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
    writeln!(
        writer,
        "Press Enter to accept a default. Type - to clear an optional value."
    )?;

    {
        let site = doc.site.get_or_insert_with(SiteConfig::default);
        let initial_domain = non_empty(args.site_id)
            .or_else(|| non_empty(site.id.clone()))
            .or_else(|| non_empty(std::env::var("CHOBITS_SITE_DOMAIN").ok()))
            .or_else(|| non_empty(std::env::var("CHOBITS_SITE_ID").ok()))
            .or_else(detect_default_site_domain)
            .unwrap_or_default();
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Site domain (address suffix, e.g. team.example.com)",
                &initial_domain,
            )?;
            let clean = candidate.trim();
            if valid_site_domain(clean) {
                site.id = Some(clean.to_owned());
                break;
            }
            writeln!(
                writer,
                "Invalid site domain '{candidate}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            )?;
        }

        let desc_default = site.description.clone().unwrap_or_default();
        site.description = non_empty(Some(prompt_value(
            reader,
            writer,
            "Site description (e.g. EDA software, KVM testing)",
            &desc_default,
        )?));

        let paths = doc.paths.get_or_insert_with(PathsConfig::default);
        let prev_state = paths
            .state_dir
            .clone()
            .unwrap_or_else(|| defaults.state_dir.to_string_lossy().into_owned());
        let state_raw = prompt_value(reader, writer, "State directory", &prev_state)?;
        let next_state = state_raw.trim().to_owned();
        paths.state_dir = Some(next_state.clone());

        let prev_runtime = paths.runtime_dir.clone().unwrap_or_else(|| {
            if !defaults.is_system && defaults.runtime_dir == defaults.state_dir.join("run") {
                PathBuf::from(&next_state)
                    .join("run")
                    .to_string_lossy()
                    .into_owned()
            } else {
                defaults.runtime_dir.to_string_lossy().into_owned()
            }
        });
        let runtime_raw = prompt_value(
            reader,
            writer,
            "Runtime directory (sockets & ephemeral state)",
            &prev_runtime,
        )?;
        paths.runtime_dir = Some(runtime_raw.trim().to_owned());

        let prev_ws = paths.workspaces_dir.clone().unwrap_or_else(|| {
            PathBuf::from(&next_state)
                .join("workspaces")
                .to_string_lossy()
                .into_owned()
        });
        let ws_raw = prompt_value(reader, writer, "Workspaces directory", &prev_ws)?;
        paths.workspaces_dir = Some(ws_raw.trim().to_owned());

        let db_default = site.database_path.clone().unwrap_or_default();
        site.database_path = non_empty(Some(prompt_value(
            reader,
            writer,
            "SQLite database path (empty for <state_dir>/site.db)",
            &db_default,
        )?));

        let studio_assets_default = site.studio_assets_dir.clone().unwrap_or_default();
        site.studio_assets_dir = non_empty(Some(prompt_value(
            reader,
            writer,
            "Studio dist path (empty for default/env)",
            &studio_assets_default,
        )?));

        let api_default = site
            .worker_api
            .as_ref()
            .and_then(|a| a.listen_addr.clone())
            .unwrap_or_else(|| "127.0.0.1:8787".into());
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Worker/agent HTTP listen address",
                &api_default,
            )?;
            if let Ok(addr) = candidate.parse::<SocketAddr>() {
                let api = site.worker_api.get_or_insert_with(WorkerApiConfig::default);
                if !addr.ip().is_loopback() && !api.allow_non_loopback.unwrap_or(false) {
                    if !prompt_bool(
                        reader,
                        writer,
                        "Allow the worker API outside loopback?",
                        false,
                    )? {
                        writeln!(writer, "Choose a loopback address.")?;
                        continue;
                    }
                    api.allow_non_loopback = Some(true);
                }
                if addr.ip().is_loopback() {
                    api.allow_non_loopback = None;
                }
                api.listen_addr = Some(candidate);
                break;
            }
            writeln!(
                writer,
                "Invalid SocketAddr '{candidate}'; expected IP:port such as 127.0.0.1:8787."
            )?;
        }

        site.auth_gateway = prompt_gateway(reader, writer, site.auth_gateway.as_ref())?;

        let enable_admin_default = !matches!(site.admin_socket_path, Some(None));
        let enable_admin_sock = prompt_bool(
            reader,
            writer,
            "Enable console control Unix socket (admin.sock)?",
            enable_admin_default,
        )?;
        if enable_admin_sock {
            let admin_sock_default = site
                .admin_socket_path
                .as_ref()
                .and_then(|o| o.clone())
                .unwrap_or_default();
            site.admin_socket_path = non_empty(Some(prompt_value(
                reader,
                writer,
                "Admin Unix socket path (empty for <runtime_dir>/admin.sock)",
                &admin_sock_default,
            )?))
            .map(Some);
        } else {
            site.admin_socket_path = Some(None);
        }

        let api = site.worker_api.get_or_insert_with(WorkerApiConfig::default);
        let shared_file = doc.worker.as_ref().and_then(|w| w.token_file.as_deref());
        let token_path = non_empty(Some(prompt_value(
            reader,
            writer,
            "Worker token file path (empty for environment or systemd credential)",
            api.token_file
                .as_deref()
                .or(shared_file)
                .unwrap_or_default(),
        )?));
        if api.token_file.is_some() {
            api.token_file = token_path;
        } else if token_path.is_some() || shared_file.is_some() {
            doc.worker
                .get_or_insert_with(WorkerSection::default)
                .token_file = token_path;
        }

        let perm_default = site
            .max_worker_permission
            .map(Permission::as_str)
            .unwrap_or("");
        loop {
            let p_raw = prompt_value(
                reader,
                writer,
                "Maximum worker permission (read-only|workspace-write|full-access, default workspace-write)",
                perm_default,
            )?;
            let Some(clean) = non_empty(Some(p_raw)) else {
                site.max_worker_permission = None;
                break;
            };
            match parse_perm(&clean) {
                Ok(p) => {
                    site.max_worker_permission = Some(p);
                    break;
                }
                Err(e) => writeln!(writer, "Invalid permission: {e}")?,
            }
        }

        if prompt_bool(
            reader,
            writer,
            "Configure blob storage?",
            site.blobs.is_some(),
        )? {
            let blobs = site.blobs.get_or_insert_with(BlobsConfig::default);
            let backend_default = match blobs.backend.unwrap_or_default() {
                BlobBackend::Fs => "fs",
                BlobBackend::S3 => "s3",
                BlobBackend::Memory => "memory",
            };
            loop {
                let b_raw = prompt_value(
                    reader,
                    writer,
                    "Storage backend (fs|s3|memory)",
                    backend_default,
                )?;
                match b_raw.trim().to_ascii_lowercase().as_str() {
                    "fs" | "filesystem" => {
                        blobs.backend = Some(BlobBackend::Fs);
                        let r_def = blobs.root_dir.clone().unwrap_or_default();
                        blobs.root_dir = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "Filesystem blob root (empty for <state_dir>/blobs)",
                            &r_def,
                        )?));
                        break;
                    }
                    "s3" => {
                        blobs.backend = Some(BlobBackend::S3);
                        blobs.root_dir = None;
                        let def = |o: &Option<String>| o.clone().unwrap_or_default();
                        blobs.bucket = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 bucket",
                            &def(&blobs.bucket),
                        )?));
                        blobs.prefix = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 prefix (optional)",
                            &def(&blobs.prefix),
                        )?));
                        blobs.region = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 region (optional)",
                            &def(&blobs.region),
                        )?));
                        blobs.endpoint_url = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 endpoint URL (optional)",
                            &def(&blobs.endpoint_url),
                        )?));
                        break;
                    }
                    "memory" => {
                        blobs.backend = Some(BlobBackend::Memory);
                        blobs.root_dir = None;
                        break;
                    }
                    _ => writeln!(writer, "Expected 'fs', 's3', or 'memory'.")?,
                }
            }
            if blobs.backend != Some(BlobBackend::S3) {
                blobs.bucket = None;
                blobs.prefix = None;
                blobs.region = None;
                blobs.endpoint_url = None;
            }
            let mb_def = blobs
                .max_blob_bytes
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max blob upload bytes (empty for default 512 MiB)",
                &mb_def,
            )?)) {
                blobs.max_blob_bytes = Some(parse_num("max_blob_bytes", &clean)?);
            } else {
                blobs.max_blob_bytes = None;
            }
        }

        let fed_already_set = site.federation.is_some() || doc.spiffe.is_some();
        if prompt_bool(
            reader,
            writer,
            "Configure federation / SPIFFE mTLS?",
            fed_already_set,
        )? {
            let fed = site
                .federation
                .get_or_insert_with(FederationConfig::default);
            let dir_url_def = fed.directory_url.clone().unwrap_or_default();
            fed.directory_url = non_empty(Some(prompt_value(
                reader,
                writer,
                "Federation directory URL (empty for standalone)",
                &dir_url_def,
            )?));
            if fed.directory_url.is_none() {
                fed.directory_spiffe_path = None;
            }
            let pub_def = fed.advertised_url.clone().unwrap_or_default();
            fed.advertised_url = non_empty(Some(prompt_value(
                reader,
                writer,
                "Advertised HTTPS origin (required for peering)",
                &pub_def,
            )?));
            let peer_def = fed.listen_addr.clone().unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Peer SPIFFE mTLS listen address (required for peering)",
                &peer_def,
            )?)) {
                clean
                    .parse::<SocketAddr>()
                    .with_context(|| format!("Invalid peer listen address '{clean}'"))?;
                fed.listen_addr = Some(clean);
            } else {
                fed.listen_addr = None;
            }
            if fed.listen_addr.is_some() {
                fed.allow_loopback_peers = Some(prompt_bool(
                    reader,
                    writer,
                    "Allow loopback peer endpoints?",
                    fed.allow_loopback_peers.unwrap_or(false),
                )?);
            }
            let spiffe = doc.spiffe.get_or_insert_with(SpiffeConfig::default);
            let sock_def = spiffe.workload_socket.clone().unwrap_or_default();
            spiffe.workload_socket = non_empty(Some(prompt_value(
                reader,
                writer,
                "SPIRE Workload API socket (empty to skip)",
                &sock_def,
            )?));
            if spiffe.workload_socket.is_some() {
                spiffe.tls_files = None;
            }
            let td_def = spiffe
                .trust_domains
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            spiffe.trust_domains = split_csv_opt(&prompt_value(
                reader,
                writer,
                "SPIFFE trust domains (comma-separated, optional)",
                &td_def,
            )?);
            let aa_def = fed
                .auto_accept_peers
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            fed.auto_accept_peers = split_csv_opt(&prompt_value(
                reader,
                writer,
                "Auto-accept peer patterns (comma-separated, optional)",
                &aa_def,
            )?);
            if fed.listen_addr.is_none() && fed.advertised_url.is_none() {
                fed.allow_loopback_peers = None;
            }
            if *fed == FederationConfig::default() {
                site.federation = None;
            }
            if *spiffe == SpiffeConfig::default() {
                doc.spiffe = None;
            }
        }

        let adv_already_set = site.max_request_bytes.is_some()
            || site.max_agent_hop_depth.is_some()
            || site.secrets_key_file.is_some()
            || doc.log_filter.is_some();
        if prompt_bool(
            reader,
            writer,
            "Configure advanced HTTP, Studio and logging settings?",
            adv_already_set,
        )? {
            let body_def = site
                .max_request_bytes
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max HTTP JSON body bytes (empty for default 16 MiB)",
                &body_def,
            )?)) {
                site.max_request_bytes = Some(parse_num("max_request_bytes", &clean)?);
            } else {
                site.max_request_bytes = None;
            }
            let hop_def = site
                .max_agent_hop_depth
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max agent hop depth (1..=256, empty for default 16)",
                &hop_def,
            )?)) {
                let hop: u32 = parse_num("max_agent_hop_depth", &clean)?;
                if !(1..=256).contains(&hop) {
                    bail!("max_agent_hop_depth must be within 1..=256 (got {hop})");
                }
                site.max_agent_hop_depth = Some(hop);
            } else {
                site.max_agent_hop_depth = None;
            }
            let sk_def = site.secrets_key_file.clone().unwrap_or_default();
            site.secrets_key_file = non_empty(Some(prompt_value(
                reader,
                writer,
                "Secrets key file path (empty for default)",
                &sk_def,
            )?));
            let log_def = doc.log_filter.clone().unwrap_or_default();
            doc.log_filter = non_empty(Some(prompt_value(
                reader,
                writer,
                "Log filter directive (empty for default 'info')",
                &log_def,
            )?));
        }
    }

    doc.validate_server()
        .context("Configuration failed validation")?;
    let mut created_token_path: Option<PathBuf> = None;
    if args.generate_worker_token {
        let api_token_file = doc
            .site
            .as_ref()
            .and_then(|s| s.worker_api.as_ref())
            .and_then(|api| api.token_file.as_deref());
        let dest = api_token_file
            .or_else(|| doc.worker.as_ref().and_then(|w| w.token_file.as_deref()))
            .map(PathBuf::from)
            .unwrap_or_else(|| target_path.with_file_name("worker-token"));
        let dest = std::path::absolute(dest)?;
        anyhow::ensure!(
            dest != std::path::absolute(&target_path)?,
            "Token and configuration files must be separate"
        );
        let mut raw = [0u8; 32];
        rand::fill(&mut raw[..]);
        write_secret_file(&dest, &hex::encode(raw))?;
        created_token_path = Some(dest.clone());
        if api_token_file.is_none() {
            doc.worker
                .get_or_insert_with(WorkerSection::default)
                .token_file = Some(dest.to_string_lossy().into_owned());
        }
    }

    let formatted = write_config_document(&target_path, &doc).inspect_err(|_| {
        if let Some(dest) = &created_token_path {
            let _ = std::fs::remove_file(dest);
        }
    })?;

    if args.print {
        write!(writer, "{formatted}")?;
    }
    let listen_addr = doc
        .site
        .as_ref()
        .and_then(|s| s.worker_api.as_ref())
        .and_then(|a| a.listen_addr.as_deref())
        .unwrap_or("127.0.0.1:8787");
    let gateway = match doc.site.as_ref().and_then(|s| s.auth_gateway.as_ref()) {
        Some(None) => "disabled",
        Some(Some(g)) if g.listen_addr.is_some() || g.trusted_ips.is_some() => "tcp",
        _ => "unix",
    };
    let admin_enabled = !matches!(
        doc.site.as_ref().and_then(|s| s.admin_socket_path.as_ref()),
        Some(None)
    );
    writeln!(writer, "Wrote configuration to {}", target_path.display())?;
    let workspace_enabled = match doc.site.as_ref().and_then(|site| site.workspace.as_ref()) {
        Some(None) => false,
        Some(Some(workspace)) => workspace.enabled.unwrap_or(true),
        None => true,
    };
    writeln!(
        writer,
        "Start each service in a separate terminal. Add --check to validate first."
    )?;
    for command in ["chobits serve", "babylon", "aigis"] {
        if command != "aigis" || workspace_enabled {
            writeln!(writer, "  {command} --config {}", target_path.display())?;
        }
    }
    writeln!(
        writer,
        "Listeners: worker=http://{listen_addr} auth_gateway={gateway} admin_socket={}",
        if admin_enabled { "enabled" } else { "disabled" },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::config::resolve_config_defaults;
    use std::io::Cursor;

    #[test]
    fn wizard_selects_one_gateway_mode_and_clears_other_transport_settings() {
        let tcp = prompt_gateway(
            &mut Cursor::new(b"tcp\n127.0.0.1:8789\n127.0.0.1,10.0.0.0/24\n"),
            &mut Vec::new(),
            None,
        )
        .unwrap();
        let gateway = tcp.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(gateway.socket_path, None);
        assert_eq!(gateway.trusted_ips.as_ref().unwrap().len(), 2);
        let unix = prompt_gateway(
            &mut Cursor::new(b"unix\n/run/chobits/local.sock\n"),
            &mut Vec::new(),
            tcp.as_ref(),
        )
        .unwrap();
        let gateway = unix.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(gateway.listen_addr, None);
        assert_eq!(gateway.trusted_ips, None);
        assert_eq!(
            gateway.socket_path.as_deref(),
            Some("/run/chobits/local.sock")
        );
        assert_eq!(
            prompt_gateway(
                &mut Cursor::new(b"disabled\n"),
                &mut Vec::new(),
                unix.as_ref()
            )
            .unwrap(),
            Some(None)
        );
    }

    #[test]
    fn wizard_cancels_on_eof_without_writing_a_config_or_token() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.json");
        let result = run_init(
            ConfigInitArgs {
                generate_worker_token: true,
                ..ConfigInitArgs::default()
            },
            resolve_config_defaults(Some(&cfg)),
            &mut Cursor::new(b"dev\n"),
            &mut Vec::new(),
        );
        assert!(result.is_err());
        assert!(!cfg.exists());
        assert!(!dir.path().join("worker-token").exists());
    }

    #[test]
    fn wizard_switches_backends_and_allows_directory_only_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("config.json");
        std::fs::write(&cfg, r#"{"site":{"id":"dev","blobs":{"backend":"s3","bucket":"old","prefix":"old","region":"old","endpoint_url":"https://example.org"}}}"#).unwrap();
        // Accept the site, transport and permission defaults, then choose
        // memory storage and directory discovery without a SPIFFE identity.
        let answers = format!(
            "{}y\nmemory\n\ny\nhttps://directory.example.org\n{}",
            "\n".repeat(14),
            "\n".repeat(7)
        );
        run_init(
            ConfigInitArgs::default(),
            resolve_config_defaults(Some(&cfg)),
            &mut Cursor::new(answers),
            &mut Vec::new(),
        )
        .unwrap();
        let doc = load_document_for_edit(&cfg).unwrap().unwrap();
        assert!(doc.spiffe.is_none());
        let site = doc.site.unwrap();
        assert_eq!(
            site.blobs.unwrap(),
            BlobsConfig {
                backend: Some(BlobBackend::Memory),
                ..BlobsConfig::default()
            }
        );
        assert_eq!(
            site.federation.unwrap().directory_url.as_deref(),
            Some("https://directory.example.org")
        );
    }

    #[test]
    fn init_interactive_prompts_cleanly_for_server_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("inter.json");
        let input = b"my-box\nKVM host\n\n\n\n\n\n127.0.0.1:9191\nunix\n\ny\n\n\n\n\n\nn\nn\nn\n";
        let mut out = Vec::new();
        run_init(
            ConfigInitArgs::default(),
            resolve_config_defaults(Some(&cfg)),
            &mut Cursor::new(&input[..]),
            &mut out,
        )
        .unwrap();
        let loaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.site_id, "my-box");
        assert_eq!(site.description, "KVM host");
        assert_eq!(site.listen_addr.port(), 9191);
        assert!(site.harness_permission_limits.is_empty());
    }
}
