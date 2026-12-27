//! `chobits configure`: interactive/scripted bootstrap wizard for server settings.
//!
//! Accepts lean bootstrap flags plus repeatable `--set <EXPR>` mutations backed by the
//! `chobits_config` schema engine, and preserves existing worker harness configuration.

use super::config::load_document_for_edit;
use super::{non_empty, prompt_bool, prompt_value, write_config_document};
use crate::config::{
    detect_default_site_domain, detect_site_features, parse_trusted_proxy_net,
    resolve_configure_defaults,
};
use crate::federation::types::normalize_permission;
use crate::supervisor::find_executable;
use anyhow::{Context, Result, bail};
use chobits_config::{
    BlobBackend, BlobsConfig, ConfigDocument, ConfigOp, FederationConfig, PathsConfig, Permission,
    SandboxConfig, SiteConfig, SpiffeConfig, StudioConfig, WorkerApiConfig, WorkerSection,
    apply_mutations, parse_expr,
};
use clap::Args;
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigureArgs {
    /// Target JSON config file path.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Use system paths (/etc/chobits/config.json, /var/lib/chobits, /run/chobits).
    #[arg(long)]
    pub system: bool,
    /// Site ID used in addresses.
    #[arg(long, alias = "domain")]
    pub site_id: Option<String>,
    /// Create a private worker-token file beside the config or at `worker.token_file`.
    #[arg(long)]
    pub generate_worker_token: bool,
    /// Run without interactive prompts.
    #[arg(long)]
    pub non_interactive: bool,
    /// Print generated config to stdout.
    #[arg(long)]
    pub print: bool,
    /// Apply a config mutation (`key=val`, `+list.key=item`, `-list.key=item`); repeatable.
    #[arg(long = "set", value_name = "EXPR", allow_hyphen_values = true)]
    pub sets: Vec<String>,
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

fn existing_harness_names(doc: &ConfigDocument) -> Vec<String> {
    doc.worker
        .as_ref()
        .and_then(|w| w.harnesses.as_ref())
        .map(|map| {
            map.iter()
                .filter(|(_, h)| h.managed.unwrap_or(false))
                .map(|(name, _)| name.clone())
                .collect()
        })
        .unwrap_or_default()
}

pub fn run_configure(
    args: ConfigureArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<PathBuf> {
    let defaults = resolve_configure_defaults(args.config.as_deref(), args.system);
    let target_path = defaults.config_path;
    let existed = target_path.is_file();
    let mut doc = load_document_for_edit(&target_path)?.unwrap_or_default();

    let detected_bwrap = find_executable("bwrap", &[]);
    let preview_features = detect_site_features(existing_harness_names(&doc));

    writeln!(writer, "Chobits server configuration wizard")?;
    writeln!(
        writer,
        "Target config: {} ({} mode)",
        target_path.display(),
        if defaults.is_system { "system" } else { "user" }
    )?;
    writeln!(
        writer,
        "Detected host: os={}, arch={}, hostname={}, cpu_cores={}, memory_gb={}, bwrap={}",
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
        detected_bwrap
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "not found".into()),
    )?;

    // Build initial mutation batch from --site-id and --set expressions so interdependent
    // keys (e.g. studio listen_addr + trusted_proxies, or blobs backend=s3 + bucket) validate together.
    let mut ops: Vec<ConfigOp> = Vec::new();
    if let Some(ref id) = args.site_id {
        let clean = id.trim();
        if !valid_site_domain(clean) {
            bail!(
                "Invalid site domain '{id}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            );
        }
        ops.push(ConfigOp::Set {
            key: "site.id".into(),
            value: clean.to_owned(),
            raw_json: false,
        });
    }
    for expr in &args.sets {
        ops.push(parse_expr(expr)?);
    }

    if args.non_interactive {
        let has_site_id = ops.iter().any(|op| {
            matches!(op, ConfigOp::Set { key, .. } if key == "site.id")
        }) || doc.site.as_ref().is_some_and(|s| !s.id.is_empty());
        if !has_site_id {
            let env_domain = non_empty(std::env::var("CHOBITS_SITE_DOMAIN").ok())
                .or_else(|| non_empty(std::env::var("CHOBITS_SITE_ID").ok()));
            let Some(domain) = env_domain else {
                bail!(
                    "Site domain is required in non-interactive mode (pass `--site-id <DOMAIN>`)"
                );
            };
            if !valid_site_domain(&domain) {
                bail!(
                    "Invalid site domain '{domain}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
                );
            }
            ops.insert(
                0,
                ConfigOp::Set {
                    key: "site.id".into(),
                    value: domain,
                    raw_json: false,
                },
            );
        }
        if !ops.is_empty() {
            doc = apply_mutations(&doc, &ops)?;
        }
    } else {
        if !ops.is_empty() {
            doc = apply_mutations(&doc, &ops)?;
        }
        let site = doc.site.get_or_insert_with(SiteConfig::default);
        let initial_domain = non_empty(Some(site.id.clone()))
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
                site.id = clean.to_owned();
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
        let state_changed = next_state != prev_state;
        paths.state_dir = Some(next_state.clone());

        let prev_runtime = paths.runtime_dir.clone().unwrap_or_else(|| {
            if defaults.is_system {
                defaults.runtime_dir.to_string_lossy().into_owned()
            } else if state_changed {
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

        let prev_ws = paths
            .workspaces_dir
            .clone()
            .filter(|_| !state_changed || existed)
            .unwrap_or_else(|| {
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
                        bail!("Choose a loopback address or explicitly allow a non-loopback bind");
                    }
                    api.allow_non_loopback = Some(true);
                }
                api.listen_addr = Some(candidate);
                break;
            }
            writeln!(
                writer,
                "Invalid SocketAddr '{candidate}'; expected IP:port such as 127.0.0.1:8787."
            )?;
        }

        let current_studio = site.studio.as_ref().and_then(|o| o.as_ref());
        let enable_px_sock_default = match &site.studio {
            None => true,
            Some(None) => false,
            Some(Some(st)) => st.socket_path.is_some(),
        };
        let enable_px_sock = prompt_bool(
            reader,
            writer,
            "Enable reverse-proxy Unix socket?",
            enable_px_sock_default,
        )?;
        let mut px_sock = None;
        if enable_px_sock {
            let px_sock_default = current_studio
                .and_then(|st| st.socket_path.clone())
                .unwrap_or_default();
            px_sock = non_empty(Some(prompt_value(
                reader,
                writer,
                "Reverse-proxy Unix socket path (empty for <runtime_dir>/proxy/http.sock)",
                &px_sock_default,
            )?));
        }

        let px_listen_default = current_studio
            .and_then(|st| st.listen_addr.clone())
            .unwrap_or_default();
        let mut px_listen = None;
        let mut px_trusted = None;
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Dedicated human/Studio TCP proxy listen address (empty to disable)",
                &px_listen_default,
            )?;
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                break;
            }
            if trimmed.parse::<SocketAddr>().is_ok() {
                px_listen = Some(trimmed.to_owned());
                let trusted_default = current_studio
                    .and_then(|st| st.trusted_proxies.as_deref())
                    .map(|v| v.join(","))
                    .unwrap_or_default();
                loop {
                    let t_raw = prompt_value(
                        reader,
                        writer,
                        "Trusted proxy IPs/CIDRs (comma-separated)",
                        &trusted_default,
                    )?;
                    let Some(list) = split_csv_opt(&t_raw) else {
                        bail!("TCP Studio requires at least one trusted proxy IP or CIDR");
                    };
                    if let Err(err) = list
                        .iter()
                        .try_for_each(|e| parse_trusted_proxy_net(e).map(|_| ()))
                    {
                        writeln!(writer, "{err}")?;
                        continue;
                    }
                    px_trusted = Some(list);
                    break;
                }
                break;
            }
            writeln!(
                writer,
                "Invalid SocketAddr '{candidate}'; expected IP:port or empty."
            )?;
        }

        site.studio = match (enable_px_sock, px_listen) {
            (false, None) => Some(None),
            (true, None) => px_sock.map(|socket_path| {
                Some(StudioConfig {
                    socket_path: Some(socket_path),
                    listen_addr: None,
                    trusted_proxies: None,
                })
            }),
            (false, Some(listen_addr)) => Some(Some(StudioConfig {
                socket_path: None,
                listen_addr: Some(listen_addr),
                trusted_proxies: px_trusted,
            })),
            (true, Some(listen_addr)) => {
                let socket_path = px_sock.unwrap_or_else(|| {
                    PathBuf::from(paths.runtime_dir.as_deref().unwrap_or("/run/chobits"))
                        .join("proxy/http.sock")
                        .to_string_lossy()
                        .into_owned()
                });
                Some(Some(StudioConfig {
                    socket_path: Some(socket_path),
                    listen_addr: Some(listen_addr),
                    trusted_proxies: px_trusted,
                }))
            }
        };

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

        let tf_default = doc
            .worker
            .as_ref()
            .and_then(|w| w.token_file.clone())
            .unwrap_or_default();
        let tf_raw = prompt_value(
            reader,
            writer,
            "Worker token file path (empty for environment or systemd credential)",
            &tf_default,
        )?;
        if let Some(p) = non_empty(Some(tf_raw)) {
            doc.worker.get_or_insert_with(WorkerSection::default).token_file = Some(p);
        } else if let Some(w) = doc.worker.as_mut() {
            w.token_file = None;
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

        let bwrap_default = doc
            .worker
            .as_ref()
            .and_then(|w| w.sandbox.as_ref())
            .and_then(|s| s.bubblewrap_binary.clone())
            .unwrap_or_default();
        if let Some(bin) = non_empty(Some(prompt_value(
            reader,
            writer,
            "Bubblewrap binary path (empty to auto-find or leave unset)",
            &bwrap_default,
        )?)) {
            doc.worker
                .get_or_insert_with(WorkerSection::default)
                .sandbox
                .get_or_insert_with(SandboxConfig::default)
                .bubblewrap_binary = Some(bin);
        }

        if prompt_bool(reader, writer, "Configure blob storage?", site.blobs.is_some())? {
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
            }
        }

        let fed_already_set = site.federation.is_some() || doc.spiffe.is_some();
        if prompt_bool(
            reader,
            writer,
            "Configure federation / SPIFFE mTLS?",
            fed_already_set,
        )? {
            let fed = site.federation.get_or_insert_with(FederationConfig::default);
            let dir_url_def = fed.directory_url.clone().unwrap_or_default();
            fed.directory_url = non_empty(Some(prompt_value(
                reader,
                writer,
                "Federation directory URL (empty for standalone)",
                &dir_url_def,
            )?));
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
            let peers_def = fed
                .bootstrap_peers
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            fed.bootstrap_peers = split_csv_opt(&prompt_value(
                reader,
                writer,
                "Bootstrap peer URLs (comma-separated, optional)",
                &peers_def,
            )?);
        }

        let adv_already_set = site.max_request_bytes.is_some()
            || site.max_agent_hop_depth.is_some()
            || site.secrets_key_file.is_some()
            || doc.log_filter.is_some()
            || doc.directory.is_some();
        if prompt_bool(
            reader,
            writer,
            "Configure advanced HTTP / studio / directory / logging settings?",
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

    let mut created_token_path: Option<PathBuf> = None;
    if args.generate_worker_token {
        let dest = doc
            .worker
            .as_ref()
            .and_then(|w| w.token_file.as_deref())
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
        doc.worker.get_or_insert_with(WorkerSection::default).token_file =
            Some(dest.to_string_lossy().into_owned());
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
    let proxy_enabled = match doc.site.as_ref().and_then(|s| s.studio.as_ref()) {
        None => true,
        Some(None) => false,
        Some(Some(st)) => st.socket_path.is_some(),
    };
    let admin_enabled = !matches!(
        doc.site.as_ref().and_then(|s| s.admin_socket_path.as_ref()),
        Some(None)
    );
    writeln!(writer, "Wrote configuration to {}", target_path.display())?;
    writeln!(
        writer,
        "Start with: chobits serve --config {}",
        target_path.display()
    )?;
    writeln!(
        writer,
        "Listeners: worker=http://{listen_addr} proxy_socket={} admin_socket={}",
        if proxy_enabled { "enabled" } else { "disabled" },
        if admin_enabled { "enabled" } else { "disabled" },
    )?;
    writeln!(
        writer,
        "Next steps: `chobits harness setup --config {}` and `chobits person login/admin --config {}`",
        target_path.display(),
        target_path.display()
    )?;
    Ok(target_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{CliCommand, parse_args};
    use crate::config::Settings;
    use std::ffi::OsString;
    use std::io::Cursor;

    #[test]
    fn configure_parser_accepts_lean_flags_and_repeatable_set() {
        let parsed = parse_args(
            [
                "chobits",
                "configure",
                "--system",
                "--non-interactive",
                "--domain=solo.example.org",
                "--generate-worker-token",
                "--set",
                "site.studio.listen_addr=0.0.0.0:8789",
                "--set",
                "+site.studio.trusted_proxies=127.0.0.1",
                "--set",
                "-worker.sandbox.mask_paths=/old",
            ]
            .map(OsString::from),
        )
        .unwrap();
        match parsed {
            CliCommand::Configure(args) => {
                assert!(args.system);
                assert!(args.non_interactive);
                assert_eq!(args.site_id.as_deref(), Some("solo.example.org"));
                assert!(args.generate_worker_token);
                assert_eq!(args.sets.len(), 3);
                assert_eq!(args.sets[2], "-worker.sandbox.mask_paths=/old");
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // Old flat flags are gone.
        assert!(parse_args(["chobits", "configure", "--admin"].map(OsString::from)).is_err());
        assert!(
            parse_args(["chobits", "configure", "--codex-bin=/opt/codex"].map(OsString::from))
                .is_err()
        );
    }

    #[test]
    fn configure_with_set_round_trips_and_preserves_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("server.json");
        let tok_file = dir.path().join("worker-token");

        let args = ConfigureArgs {
            config: Some(cfg.clone()),
            site_id: Some("full.example.org".into()),
            generate_worker_token: true,
            non_interactive: true,
            sets: vec![
                "site.description=Full test site".into(),
                format!("paths.state_dir={}", dir.path().join("state").display()),
                format!("paths.runtime_dir={}", dir.path().join("run").display()),
                "site.max_agent_hop_depth=24".into(),
                "site.worker_api.listen_addr=127.0.0.1:18787".into(),
                "site.studio.listen_addr=127.0.0.1:18789".into(),
                "+site.studio.trusted_proxies=127.0.0.1/32".into(),
                "+site.studio.trusted_proxies=::1".into(),
                format!("worker.token_file={}", tok_file.display()),
                "site.blobs.backend=s3".into(),
                "site.blobs.bucket=blobs".into(),
                "log_filter=info,chobits=debug".into(),
                "worker.harnesses.codex.managed=true".into(),
                "worker.harnesses.codex.cli_binary=/opt/codex".into(),
                "site.harness_permission_limits.codex=read-only".into(),
            ],
            ..ConfigureArgs::default()
        };

        let mut out = Vec::new();
        run_configure(args, &mut Cursor::new(Vec::<u8>::new()), &mut out).unwrap();
        assert!(tok_file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&tok_file).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        // Re-running configure updates requested keys and preserves harnesses.
        let mut out2 = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                non_interactive: true,
                sets: vec!["site.description=Updated description".into()],
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out2,
        )
        .unwrap();

        let reloaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = reloaded.site().unwrap();
        assert_eq!(site.site_id, "full.example.org");
        assert_eq!(site.description, "Updated description");
        assert_eq!(site.max_agent_hop_depth, 24);
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/codex")
        );
        assert_eq!(
            site.worker_entries[0].permission.as_deref(),
            Some("read-only")
        );
        assert_eq!(reloaded.log_filter(), "info,chobits=debug");
        assert!(site.worker_token.is_some());
    }

    #[test]
    fn configure_interactive_prompts_cleanly_for_server_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("inter.json");
        let input = b"my-box\nKVM host\n\n\n\n\n\n127.0.0.1:9191\ny\n\n\ny\n\n\n\n\n\nn\nn\nn\n";
        let mut out = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(&input[..]),
            &mut out,
        )
        .unwrap();
        let loaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.site_id, "my-box");
        assert_eq!(site.description, "KVM host");
        assert_eq!(site.listen_addr.port(), 9191);
        assert!(site.worker_entries.is_empty());
    }
}
