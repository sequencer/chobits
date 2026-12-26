//! `chobits configure`: interactive/scripted wizard for server bring-up settings.
//!
//! Edits server settings while preserving worker harness configuration.

use super::{
    CliCommand, flag_matches, load_raw_settings_for_edit, non_empty, prompt_bool, prompt_value,
    push_csv_values, push_path_list_values, take_flag_value, write_validated_settings,
};
use crate::config::{
    Settings, detect_default_site_domain, detect_site_features, parse_trusted_proxy_net,
    resolve_configure_defaults,
};
use crate::federation::types::normalize_permission;
use crate::supervisor::find_executable;
use anyhow::{Context, Result, bail};
use std::io::{BufRead, Write};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigureArgs {
    // Target / mode
    pub config: Option<PathBuf>,
    pub system: bool,
    pub non_interactive: bool,
    pub print: bool,

    // Site identity & paths
    pub site_id: Option<String>,
    pub description: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub runtime_dir: Option<PathBuf>,
    pub workspaces_dir: Option<PathBuf>,
    pub database_url: Option<String>,
    pub studio_dist: Option<PathBuf>,
    pub secrets_key_file: Option<PathBuf>,
    pub max_agent_hop_depth: Option<u32>,
    pub default_worker_permission: Option<String>,

    // HTTP / sockets
    pub listen: Option<String>,
    pub allow_non_loopback: Option<bool>,
    pub public_url: Option<String>,
    pub proxy_listen: Option<String>,
    pub trusted_proxies: Option<Vec<String>>,
    pub clear_trusted_proxies: bool,
    pub proxy_socket: Option<PathBuf>,
    pub enable_proxy_socket: Option<bool>,
    pub admin_socket: Option<PathBuf>,
    pub enable_admin_socket: Option<bool>,
    pub peer_listen: Option<String>,
    pub max_body_bytes: Option<usize>,

    // Worker auth & runtime (no harness entries)
    pub worker_token_file: Option<PathBuf>,
    pub generate_worker_token: bool,
    pub worker_heartbeat_ms: Option<u64>,
    pub worker_poll_ms: Option<u64>,
    pub worker_max_concurrency: Option<usize>,
    pub worker_max_warm_sessions: Option<usize>,
    pub worker_session_idle_ttl_secs: Option<u64>,

    // Sandbox
    pub bwrap_bin: Option<String>,
    pub sandbox_mask_paths: Option<Vec<PathBuf>>,
    pub harness_state_dirs: Option<Vec<PathBuf>>,

    // Blob storage
    pub storage_backend: Option<String>,
    pub storage_root: Option<PathBuf>,
    pub s3_bucket: Option<String>,
    pub s3_prefix: Option<String>,
    pub s3_region: Option<String>,
    pub s3_endpoint: Option<String>,
    pub max_blob_bytes: Option<u64>,

    // Federation / SPIFFE / Directory
    pub directory_url: Option<String>,
    pub directory_spiffe_path: Option<String>,
    pub allow_loopback_peers: Option<bool>,
    pub spiffe_socket: Option<String>,
    pub spiffe_trust_domains: Option<Vec<String>>,
    pub spiffe_auto_accept_peers: Option<Vec<String>>,
    pub spiffe_peers: Option<Vec<String>>,
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub tls_bundle: Option<String>,
    pub directory_listen: Option<String>,
    pub directory_db_path: Option<String>,
    pub directory_require_spiffe_read: Option<bool>,

    // Logging
    pub log_filter: Option<String>,
}

fn parse_num<T: std::str::FromStr>(flag: &str, val: &str) -> Result<T>
where
    T::Err: std::fmt::Display,
{
    val.trim()
        .parse::<T>()
        .map_err(|e| anyhow::anyhow!("Invalid value '{val}' for {flag}: {e}"))
}

pub(crate) fn parse_configure(items: &[String]) -> Result<CliCommand> {
    let mut parsed = ConfigureArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "-V" | "--version" => return Ok(CliCommand::Version),
            "--system" => parsed.system = true,
            "--non-interactive" => parsed.non_interactive = true,
            "--print" => parsed.print = true,
            "--allow-non-loopback" => parsed.allow_non_loopback = Some(true),
            "--no-allow-non-loopback" => parsed.allow_non_loopback = Some(false),
            "--clear-trusted-proxies" => parsed.clear_trusted_proxies = true,
            "--enable-proxy-socket" => parsed.enable_proxy_socket = Some(true),
            "--no-proxy-socket" => parsed.enable_proxy_socket = Some(false),
            "--enable-admin-socket" => parsed.enable_admin_socket = Some(true),
            "--no-admin-socket" => parsed.enable_admin_socket = Some(false),
            "--generate-worker-token" => parsed.generate_worker_token = true,
            "--allow-loopback-peers" => parsed.allow_loopback_peers = Some(true),
            "--no-allow-loopback-peers" => parsed.allow_loopback_peers = Some(false),
            "--require-spiffe-peers" => {}
            "--no-require-spiffe-peers" => bail!("Peer authentication is required"),
            "--directory-require-spiffe-read" => parsed.directory_require_spiffe_read = Some(true),
            "--no-directory-require-spiffe-read" => {
                parsed.directory_require_spiffe_read = Some(false)
            }
            _ if flag_matches(arg, "--admin") => {
                bail!(
                    "`--admin` was removed from `chobits configure`. Use `chobits person admin` instead."
                );
            }
            _ if flag_matches(arg, "--codex-wrapper")
                || flag_matches(arg, "--codex-bin")
                || flag_matches(arg, "--omp-wrapper")
                || flag_matches(arg, "--omp-bin")
                || flag_matches(arg, "--agy-wrapper")
                || flag_matches(arg, "--agy-bin")
                || flag_matches(arg, "--claude-wrapper")
                || flag_matches(arg, "--claude-bin") =>
            {
                bail!(
                    "Harness option '{arg}' was removed from `chobits configure`. Use `chobits harness` instead."
                );
            }
            _ if arg.starts_with("--") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => parsed.config = Some(PathBuf::from(val)),
                    "--domain" | "--site-id" => parsed.site_id = Some(val),
                    "--description" => parsed.description = Some(val),
                    "--state-dir" => parsed.state_dir = Some(PathBuf::from(val)),
                    "--runtime-dir" => parsed.runtime_dir = Some(PathBuf::from(val)),
                    "--workspaces-dir" => parsed.workspaces_dir = Some(PathBuf::from(val)),
                    "--database-path" | "--database-url" => parsed.database_url = Some(val),
                    "--studio-assets-dir" | "--studio-dist" => {
                        parsed.studio_dist = Some(PathBuf::from(val))
                    }
                    "--secrets-key-file" => parsed.secrets_key_file = Some(PathBuf::from(val)),
                    "--max-agent-hop-depth" => {
                        parsed.max_agent_hop_depth = Some(parse_num(&flag, &val)?)
                    }
                    "--max-worker-permission" | "--default-worker-permission" => {
                        parsed.default_worker_permission = Some(val)
                    }
                    "--worker-listen" | "--listen" => parsed.listen = Some(val),
                    "--advertised-url" | "--public-url" => parsed.public_url = Some(val),
                    "--studio-listen" | "--proxy-listen" => parsed.proxy_listen = Some(val),
                    "--trusted-proxy" => push_csv_values(&mut parsed.trusted_proxies, &val),
                    "--proxy-socket" => parsed.proxy_socket = Some(PathBuf::from(val)),
                    "--admin-socket" => parsed.admin_socket = Some(PathBuf::from(val)),
                    "--peer-listen" => parsed.peer_listen = Some(val),
                    "--max-request-bytes" | "--max-body-bytes" => {
                        parsed.max_body_bytes = Some(parse_num(&flag, &val)?)
                    }
                    "--worker-token-file" => parsed.worker_token_file = Some(PathBuf::from(val)),
                    "--worker-heartbeat-ms" => {
                        parsed.worker_heartbeat_ms = Some(parse_num(&flag, &val)?)
                    }
                    "--worker-poll-ms" => parsed.worker_poll_ms = Some(parse_num(&flag, &val)?),
                    "--worker-max-concurrency" => {
                        parsed.worker_max_concurrency = Some(parse_num(&flag, &val)?)
                    }
                    "--max-idle-sessions" | "--worker-max-warm-sessions" => {
                        parsed.worker_max_warm_sessions = Some(parse_num(&flag, &val)?)
                    }
                    "--idle-session-timeout-secs" | "--worker-session-idle-ttl-secs" => {
                        parsed.worker_session_idle_ttl_secs = Some(parse_num(&flag, &val)?)
                    }
                    "--bwrap-bin" => parsed.bwrap_bin = Some(val),
                    "--sandbox-mask-path" => {
                        push_path_list_values(&mut parsed.sandbox_mask_paths, &val)
                    }
                    "--harness-state-dir" => {
                        push_path_list_values(&mut parsed.harness_state_dirs, &val)
                    }
                    "--storage-backend" => parsed.storage_backend = Some(val),
                    "--storage-root" => parsed.storage_root = Some(PathBuf::from(val)),
                    "--s3-bucket" => parsed.s3_bucket = Some(val),
                    "--s3-prefix" => parsed.s3_prefix = Some(val),
                    "--s3-region" => parsed.s3_region = Some(val),
                    "--s3-endpoint" => parsed.s3_endpoint = Some(val),
                    "--max-blob-bytes" => parsed.max_blob_bytes = Some(parse_num(&flag, &val)?),
                    "--directory-url" => parsed.directory_url = Some(val),
                    "--directory-spiffe-path" => parsed.directory_spiffe_path = Some(val),
                    "--spiffe-socket" => parsed.spiffe_socket = Some(val),
                    "--spiffe-trust-domain" => {
                        push_csv_values(&mut parsed.spiffe_trust_domains, &val)
                    }
                    "--spiffe-auto-accept-peer" => {
                        push_csv_values(&mut parsed.spiffe_auto_accept_peers, &val)
                    }
                    "--spiffe-peer" => push_csv_values(&mut parsed.spiffe_peers, &val),
                    "--tls-cert" => parsed.tls_cert = Some(val),
                    "--tls-key" => parsed.tls_key = Some(val),
                    "--tls-bundle" => parsed.tls_bundle = Some(val),
                    "--directory-listen" => parsed.directory_listen = Some(val),
                    "--directory-db-path" => parsed.directory_db_path = Some(val),
                    "--log-filter" => parsed.log_filter = Some(val),
                    other => bail!("Unknown option '{other}' for `chobits configure`."),
                }
            }
            other => bail!("Unknown option '{other}' for `chobits configure`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Configure(parsed))
}

fn valid_site_domain(clean: &str) -> bool {
    !clean.is_empty()
        && clean.len() <= 128
        && clean
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

fn opt_path_non_empty(p: PathBuf) -> Option<PathBuf> {
    let s = p.to_string_lossy();
    if s.trim().is_empty() {
        None
    } else {
        Some(PathBuf::from(s.trim()))
    }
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

fn apply_flags(settings: &mut Settings, args: &ConfigureArgs) -> Result<()> {
    if let Some(ref id) = args.site_id {
        let clean = id.trim();
        if !valid_site_domain(clean) {
            bail!(
                "Invalid site domain '{id}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            );
        }
        settings.site.id = Some(clean.to_owned());
    }
    if let Some(ref desc) = args.description {
        settings.site.description = non_empty(Some(desc.clone()));
    }
    if let Some(ref dir) = args.state_dir {
        settings.site.state_dir = opt_path_non_empty(dir.clone());
    }
    if let Some(ref dir) = args.runtime_dir {
        settings.site.runtime_dir = opt_path_non_empty(dir.clone());
    }
    if let Some(ref dir) = args.workspaces_dir {
        settings.site.workspaces_dir = opt_path_non_empty(dir.clone());
    }
    if let Some(ref url) = args.database_url {
        settings.site.database_url = non_empty(Some(url.clone()));
    }
    if let Some(ref dist) = args.studio_dist {
        settings.site.studio_dist = opt_path_non_empty(dist.clone());
    }
    if let Some(ref key_file) = args.secrets_key_file {
        settings.site.secrets_key_file = opt_path_non_empty(key_file.clone());
    }
    if let Some(hop) = args.max_agent_hop_depth {
        if !(1..=256).contains(&hop) {
            bail!("--max-agent-hop-depth must be within 1..=256 (got {hop})");
        }
        settings.site.studio.max_agent_hop_depth = Some(hop);
    }
    if let Some(ref perm) = args.default_worker_permission {
        match non_empty(Some(perm.clone())) {
            Some(p) => {
                let norm = normalize_permission(&p)
                    .map_err(|e| anyhow::anyhow!("Invalid --default-worker-permission: {e}"))?;
                settings.site.default_worker_permission = norm.map(str::to_owned);
            }
            None => settings.site.default_worker_permission = None,
        }
    }

    // HTTP / sockets
    if let Some(ref addr) = args.listen {
        addr.trim()
            .parse::<SocketAddr>()
            .with_context(|| format!("Invalid --listen address '{addr}'"))?;
        settings.site.http.listen_addr = Some(addr.trim().to_owned());
    }
    if let Some(allow) = args.allow_non_loopback {
        settings.site.http.allow_non_loopback = Some(allow);
    }
    if let Some(ref url) = args.public_url {
        settings.site.http.public_url = non_empty(Some(url.clone()));
    }
    if let Some(ref addr) = args.proxy_listen {
        match non_empty(Some(addr.clone())) {
            Some(clean) => {
                clean
                    .parse::<SocketAddr>()
                    .with_context(|| format!("Invalid --proxy-listen address '{clean}'"))?;
                settings.site.http.proxy_listen_addr = Some(clean);
            }
            None => {
                settings.site.http.proxy_listen_addr = None;
                settings.site.http.trusted_proxies = None;
            }
        }
    }
    if args.clear_trusted_proxies {
        settings.site.http.trusted_proxies = None;
    } else if let Some(ref proxies) = args.trusted_proxies {
        for p in proxies {
            let _ = parse_trusted_proxy_net(p)?;
        }
        settings.site.http.trusted_proxies = Some(proxies.clone());
    }
    if let Some(ref sock) = args.proxy_socket {
        settings.site.http.proxy_socket = opt_path_non_empty(sock.clone());
        settings.site.http.enable_proxy_socket = Some(true);
    }
    if let Some(enable) = args.enable_proxy_socket {
        settings.site.http.enable_proxy_socket = Some(enable);
    }
    if let Some(ref sock) = args.admin_socket {
        settings.site.http.admin_socket = opt_path_non_empty(sock.clone());
        settings.site.http.enable_admin_socket = Some(true);
    }
    if let Some(enable) = args.enable_admin_socket {
        settings.site.http.enable_admin_socket = Some(enable);
    }
    if let Some(ref addr) = args.peer_listen {
        match non_empty(Some(addr.clone())) {
            Some(clean) => {
                clean
                    .parse::<SocketAddr>()
                    .with_context(|| format!("Invalid --peer-listen address '{clean}'"))?;
                settings.site.http.peer_listen_addr = Some(clean);
            }
            None => settings.site.http.peer_listen_addr = None,
        }
    }
    if let Some(max_body) = args.max_body_bytes {
        settings.site.http.max_body_bytes = Some(max_body);
    }

    // Worker auth & runtime (strictly preserves worker.{codex,agy,omp,claude})
    if let Some(ref tf) = args.worker_token_file {
        settings.worker.token_file = opt_path_non_empty(tf.clone());
        if settings.worker.token_file.is_some() {
            settings.worker.token = None;
        }
    }
    if let Some(ms) = args.worker_heartbeat_ms {
        settings.worker.heartbeat_interval_ms = Some(ms);
    }
    if let Some(ms) = args.worker_poll_ms {
        settings.worker.poll_interval_ms = Some(ms);
    }
    if let Some(n) = args.worker_max_concurrency {
        settings.worker.max_concurrency = Some(n);
    }
    if let Some(n) = args.worker_max_warm_sessions {
        settings.worker.max_warm_sessions = Some(n);
    }
    if let Some(s) = args.worker_session_idle_ttl_secs {
        settings.worker.session_idle_ttl_secs = Some(s);
    }

    // Sandbox
    if let Some(ref bin) = args.bwrap_bin {
        settings.sandbox.bwrap_bin = non_empty(Some(bin.clone()));
    }
    if let Some(ref paths) = args.sandbox_mask_paths {
        settings.sandbox.mask_paths = (!paths.is_empty()).then(|| paths.clone());
    }
    if let Some(ref dirs) = args.harness_state_dirs {
        settings.sandbox.harness_state_dirs = (!dirs.is_empty()).then(|| dirs.clone());
    }

    // Blob storage
    if let Some(ref backend) = args.storage_backend {
        let lower = backend.trim().to_ascii_lowercase();
        match lower.as_str() {
            "fs" | "filesystem" | "s3" | "memory" => {
                settings.site.storage.backend = Some(lower);
            }
            other => {
                bail!("Invalid --storage-backend '{other}' (expected 'fs', 's3', or 'memory')")
            }
        }
    }
    if let Some(ref root) = args.storage_root {
        settings.site.storage.root = opt_path_non_empty(root.clone());
    }
    if let Some(ref v) = args.s3_bucket {
        settings.site.storage.bucket = non_empty(Some(v.clone()));
    }
    if let Some(ref v) = args.s3_prefix {
        settings.site.storage.prefix = non_empty(Some(v.clone()));
    }
    if let Some(ref v) = args.s3_region {
        settings.site.storage.region = non_empty(Some(v.clone()));
    }
    if let Some(ref v) = args.s3_endpoint {
        settings.site.storage.endpoint = non_empty(Some(v.clone()));
    }
    if let Some(max_blob) = args.max_blob_bytes {
        settings.site.storage.max_blob_bytes = Some(max_blob);
    }

    // Federation / SPIFFE / Directory
    if let Some(ref url) = args.directory_url {
        settings.site.directory_url = non_empty(Some(url.clone()));
    }
    if let Some(ref p) = args.directory_spiffe_path {
        settings.site.directory_spiffe_path = non_empty(Some(p.clone()));
    }
    if let Some(v) = args.allow_loopback_peers {
        settings.site.allow_loopback_peers = Some(v);
    }
    if let Some(ref s) = args.spiffe_socket {
        settings.spiffe.socket = non_empty(Some(s.clone()));
    }
    if let Some(ref list) = args.spiffe_trust_domains {
        settings.spiffe.trust_domains = (!list.is_empty()).then(|| list.clone());
    }
    if let Some(ref list) = args.spiffe_auto_accept_peers {
        settings.spiffe.auto_accept_peers = (!list.is_empty()).then(|| list.clone());
    }
    if let Some(ref list) = args.spiffe_peers {
        settings.spiffe.peers = (!list.is_empty()).then(|| list.clone());
    }
    if let Some(ref p) = args.tls_cert {
        settings.spiffe.tls.cert = non_empty(Some(p.clone()));
    }
    if let Some(ref p) = args.tls_key {
        settings.spiffe.tls.key = non_empty(Some(p.clone()));
    }
    if let Some(ref p) = args.tls_bundle {
        settings.spiffe.tls.bundle = non_empty(Some(p.clone()));
    }
    if let Some(ref addr) = args.directory_listen {
        match non_empty(Some(addr.clone())) {
            Some(clean) => {
                clean
                    .parse::<SocketAddr>()
                    .with_context(|| format!("Invalid --directory-listen address '{clean}'"))?;
                settings.directory.listen_addr = Some(clean);
            }
            None => settings.directory.listen_addr = None,
        }
    }
    if let Some(ref p) = args.directory_db_path {
        settings.directory.database_path = non_empty(Some(p.clone()));
    }
    if let Some(v) = args.directory_require_spiffe_read {
        settings.directory.require_spiffe_read = Some(v);
    }

    // Logging
    if let Some(ref filter) = args.log_filter {
        settings.logging.filter = non_empty(Some(filter.clone()));
    }
    Ok(())
}

fn existing_harness_names(settings: &Settings) -> Vec<String> {
    settings
        .site
        .workers
        .entries
        .as_deref()
        .unwrap_or(&[])
        .iter()
        .filter(|e| e.enabled.unwrap_or(true))
        .map(|e| {
            e.harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| e.name.trim())
                .to_owned()
        })
        .collect()
}

pub fn run_configure(
    args: ConfigureArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<PathBuf> {
    let defaults = resolve_configure_defaults(args.config.as_deref(), args.system);
    let target_path = defaults.config_path;
    let existed = target_path.is_file();
    let mut settings = load_raw_settings_for_edit(&target_path)?.unwrap_or_default();

    let detected_bwrap = find_executable("bwrap", &[]);
    let preview_features = detect_site_features(existing_harness_names(&settings));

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

    apply_flags(&mut settings, &args)?;

    // Resolve default site domain / paths if not already set.
    let explicit_domain = non_empty(settings.site.id.clone())
        .or_else(|| non_empty(std::env::var("CHOBITS_SITE_DOMAIN").ok()))
        .or_else(|| non_empty(std::env::var("CHOBITS_SITE_ID").ok()));
    if args.non_interactive {
        let domain = explicit_domain.ok_or_else(|| {
            anyhow::anyhow!(
                "Site domain is required in non-interactive mode (pass `--domain <DOMAIN>`)"
            )
        })?;
        if !valid_site_domain(&domain) {
            bail!(
                "Invalid site domain '{domain}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            );
        }
        settings.site.id = Some(domain);
    } else {
        let initial_domain = explicit_domain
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
                settings.site.id = Some(clean.to_owned());
                break;
            }
            writeln!(
                writer,
                "Invalid site domain '{candidate}'; expected 1..=128 lowercase ASCII [a-z0-9._-] such as team.example.com."
            )?;
        }

        let desc_default = settings.site.description.clone().unwrap_or_default();
        settings.site.description = non_empty(Some(prompt_value(
            reader,
            writer,
            "Site description (e.g. EDA software, KVM testing)",
            &desc_default,
        )?));

        let prev_state = settings
            .site
            .state_dir
            .clone()
            .unwrap_or_else(|| defaults.state_dir.clone());
        let state_raw = prompt_value(
            reader,
            writer,
            "State directory",
            &prev_state.to_string_lossy(),
        )?;
        let next_state = PathBuf::from(state_raw.trim());
        let state_changed = next_state != prev_state;
        settings.site.state_dir = Some(next_state.clone());

        let prev_runtime = settings.site.runtime_dir.clone().unwrap_or_else(|| {
            if defaults.is_system {
                defaults.runtime_dir.clone()
            } else if state_changed {
                next_state.join("run")
            } else {
                defaults.runtime_dir.clone()
            }
        });
        let runtime_raw = prompt_value(
            reader,
            writer,
            "Runtime directory (sockets & ephemeral state)",
            &prev_runtime.to_string_lossy(),
        )?;
        settings.site.runtime_dir = Some(PathBuf::from(runtime_raw.trim()));

        let prev_ws = settings
            .site
            .workspaces_dir
            .clone()
            .filter(|_| !state_changed || existed)
            .unwrap_or_else(|| next_state.join("workspaces"));
        let ws_raw = prompt_value(
            reader,
            writer,
            "Workspaces directory",
            &prev_ws.to_string_lossy(),
        )?;
        settings.site.workspaces_dir = Some(PathBuf::from(ws_raw.trim()));

        let db_default = settings.site.database_url.clone().unwrap_or_default();
        settings.site.database_url = non_empty(Some(prompt_value(
            reader,
            writer,
            "SQLite database path (empty for <state_dir>/site.db)",
            &db_default,
        )?));

        let studio_default = settings
            .site
            .studio_dist
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let studio_raw = prompt_value(
            reader,
            writer,
            "Studio dist path (empty for default/env)",
            &studio_default,
        )?;
        settings.site.studio_dist = non_empty(Some(studio_raw)).map(PathBuf::from);

        let listen_default = settings
            .site
            .http
            .listen_addr
            .clone()
            .unwrap_or_else(|| "127.0.0.1:8787".into());
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Worker/agent HTTP listen address",
                &listen_default,
            )?;
            if let Ok(addr) = candidate.parse::<SocketAddr>() {
                if !addr.ip().is_loopback()
                    && !settings.site.http.allow_non_loopback.unwrap_or(false)
                {
                    if !prompt_bool(
                        reader,
                        writer,
                        "Allow the worker API outside loopback?",
                        false,
                    )? {
                        bail!("Choose a loopback address or explicitly allow a non-loopback bind");
                    }
                    settings.site.http.allow_non_loopback = Some(true);
                }
                settings.site.http.listen_addr = Some(candidate);
                break;
            }
            writeln!(
                writer,
                "Invalid SocketAddr '{candidate}'; expected IP:port such as 127.0.0.1:8787."
            )?;
        }

        let enable_px_sock = prompt_bool(
            reader,
            writer,
            "Enable reverse-proxy Unix socket?",
            settings.site.http.enable_proxy_socket.unwrap_or(true),
        )?;
        settings.site.http.enable_proxy_socket = Some(enable_px_sock);
        if enable_px_sock {
            let px_sock_default = settings
                .site
                .http
                .proxy_socket
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let px_sock_raw = prompt_value(
                reader,
                writer,
                "Reverse-proxy Unix socket path (empty for <runtime_dir>/proxy/http.sock)",
                &px_sock_default,
            )?;
            settings.site.http.proxy_socket = non_empty(Some(px_sock_raw)).map(PathBuf::from);
        }

        let px_listen_default = settings
            .site
            .http
            .proxy_listen_addr
            .clone()
            .unwrap_or_default();
        loop {
            let candidate = prompt_value(
                reader,
                writer,
                "Dedicated human/Studio TCP proxy listen address (empty to disable)",
                &px_listen_default,
            )?;
            let trimmed = candidate.trim();
            if trimmed.is_empty() {
                settings.site.http.proxy_listen_addr = None;
                settings.site.http.trusted_proxies = None;
                break;
            }
            if trimmed.parse::<SocketAddr>().is_ok() {
                settings.site.http.proxy_listen_addr = Some(trimmed.to_owned());
                let trusted_default = settings
                    .site
                    .http
                    .trusted_proxies
                    .as_deref()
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
                    settings.site.http.trusted_proxies = Some(list);
                    break;
                }
                break;
            }
            writeln!(
                writer,
                "Invalid SocketAddr '{candidate}'; expected IP:port or empty."
            )?;
        }

        let enable_admin_sock = prompt_bool(
            reader,
            writer,
            "Enable console control Unix socket (admin.sock)?",
            settings.site.http.enable_admin_socket.unwrap_or(true),
        )?;
        settings.site.http.enable_admin_socket = Some(enable_admin_sock);
        if enable_admin_sock {
            let admin_sock_default = settings
                .site
                .http
                .admin_socket
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let admin_sock_raw = prompt_value(
                reader,
                writer,
                "Admin Unix socket path (empty for <runtime_dir>/admin.sock)",
                &admin_sock_default,
            )?;
            settings.site.http.admin_socket = non_empty(Some(admin_sock_raw)).map(PathBuf::from);
        }

        let tf_default = settings
            .worker
            .token_file
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let tf_raw = prompt_value(
            reader,
            writer,
            "Worker token file path (empty for environment or systemd credential)",
            &tf_default,
        )?;
        if let Some(p) = non_empty(Some(tf_raw)).map(PathBuf::from) {
            settings.worker.token_file = Some(p);
            settings.worker.token = None;
        } else {
            settings.worker.token_file = None;
        }

        let perm_default = settings
            .site
            .default_worker_permission
            .clone()
            .unwrap_or_default();
        loop {
            let p_raw = prompt_value(
                reader,
                writer,
                "Maximum worker permission (read-only|workspace-write|full-access, default workspace-write)",
                &perm_default,
            )?;
            let Some(clean) = non_empty(Some(p_raw)) else {
                settings.site.default_worker_permission = None;
                break;
            };
            match normalize_permission(&clean) {
                Ok(norm) => {
                    settings.site.default_worker_permission = norm.map(str::to_owned);
                    break;
                }
                Err(e) => writeln!(writer, "Invalid permission: {e}")?,
            }
        }

        let bwrap_default = settings.sandbox.bwrap_bin.clone().unwrap_or_default();
        settings.sandbox.bwrap_bin = non_empty(Some(prompt_value(
            reader,
            writer,
            "Bubblewrap binary path (empty to auto-find or leave unset)",
            &bwrap_default,
        )?));

        // Optional section 1: Blob storage
        if prompt_bool(
            reader,
            writer,
            "Configure blob storage?",
            !settings.site.storage.is_empty(),
        )? {
            let backend_default = settings
                .site
                .storage
                .backend
                .clone()
                .unwrap_or_else(|| "fs".into());
            loop {
                let b_raw = prompt_value(
                    reader,
                    writer,
                    "Storage backend (fs|s3|memory)",
                    &backend_default,
                )?;
                let lower = b_raw.trim().to_ascii_lowercase();
                if matches!(lower.as_str(), "fs" | "filesystem" | "s3" | "memory") {
                    settings.site.storage.backend = Some(lower.clone());
                    if lower == "fs" || lower == "filesystem" {
                        let r_def = settings
                            .site
                            .storage
                            .root
                            .as_ref()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default();
                        settings.site.storage.root = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "Filesystem blob root (empty for <state_dir>/blobs)",
                            &r_def,
                        )?))
                        .map(PathBuf::from);
                    } else if lower == "s3" {
                        let def = |o: &Option<String>| o.clone().unwrap_or_default();
                        settings.site.storage.bucket = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 bucket",
                            &def(&settings.site.storage.bucket),
                        )?));
                        settings.site.storage.prefix = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 prefix (optional)",
                            &def(&settings.site.storage.prefix),
                        )?));
                        settings.site.storage.region = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 region (optional)",
                            &def(&settings.site.storage.region),
                        )?));
                        settings.site.storage.endpoint = non_empty(Some(prompt_value(
                            reader,
                            writer,
                            "S3 endpoint URL (optional)",
                            &def(&settings.site.storage.endpoint),
                        )?));
                    }
                    break;
                }
                writeln!(writer, "Expected 'fs', 's3', or 'memory'.")?;
            }
            let mb_def = settings
                .site
                .storage
                .max_blob_bytes
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max blob upload bytes (empty for default 512 MiB)",
                &mb_def,
            )?)) {
                settings.site.storage.max_blob_bytes = Some(parse_num("--max-blob-bytes", &clean)?);
            }
        }

        // Optional section 2: Federation & SPIFFE
        let fed_already_set = settings.site.directory_url.is_some()
            || settings.site.http.public_url.is_some()
            || settings.site.http.peer_listen_addr.is_some()
            || !settings.spiffe.is_empty();
        if prompt_bool(
            reader,
            writer,
            "Configure federation / SPIFFE mTLS?",
            fed_already_set,
        )? {
            let dir_url_def = settings.site.directory_url.clone().unwrap_or_default();
            settings.site.directory_url = non_empty(Some(prompt_value(
                reader,
                writer,
                "Federation directory URL (empty for standalone)",
                &dir_url_def,
            )?));
            let pub_def = settings.site.http.public_url.clone().unwrap_or_default();
            settings.site.http.public_url = non_empty(Some(prompt_value(
                reader,
                writer,
                "Advertised HTTPS origin (required for peering)",
                &pub_def,
            )?));
            let peer_def = settings
                .site
                .http
                .peer_listen_addr
                .clone()
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Peer SPIFFE mTLS listen address (required for peering)",
                &peer_def,
            )?)) {
                clean
                    .parse::<SocketAddr>()
                    .with_context(|| format!("Invalid peer listen address '{clean}'"))?;
                settings.site.http.peer_listen_addr = Some(clean);
            } else {
                settings.site.http.peer_listen_addr = None;
            }
            if settings.site.http.peer_listen_addr.is_some() {
                settings.site.allow_loopback_peers = Some(prompt_bool(
                    reader,
                    writer,
                    "Allow loopback peer endpoints?",
                    settings.site.allow_loopback_peers.unwrap_or(false),
                )?);
            }
            let sock_def = settings.spiffe.socket.clone().unwrap_or_default();
            settings.spiffe.socket = non_empty(Some(prompt_value(
                reader,
                writer,
                "SPIRE Workload API socket (empty to skip)",
                &sock_def,
            )?));
            let td_def = settings
                .spiffe
                .trust_domains
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            settings.spiffe.trust_domains = split_csv_opt(&prompt_value(
                reader,
                writer,
                "SPIFFE trust domains (comma-separated, optional)",
                &td_def,
            )?);
            let aa_def = settings
                .spiffe
                .auto_accept_peers
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            settings.spiffe.auto_accept_peers = split_csv_opt(&prompt_value(
                reader,
                writer,
                "Auto-accept peer patterns (comma-separated, optional)",
                &aa_def,
            )?);
            let peers_def = settings
                .spiffe
                .peers
                .as_deref()
                .map(|v| v.join(","))
                .unwrap_or_default();
            settings.spiffe.peers = split_csv_opt(&prompt_value(
                reader,
                writer,
                "Bootstrap peer URLs (comma-separated, optional)",
                &peers_def,
            )?);
        }

        // Optional section 3: Advanced / Directory / Logging
        let adv_already_set = settings.site.http.max_body_bytes.is_some()
            || !settings.site.studio.is_empty()
            || settings.site.secrets_key_file.is_some()
            || !settings.logging.is_empty()
            || !settings.directory.is_empty();
        if prompt_bool(
            reader,
            writer,
            "Configure advanced HTTP / studio / directory / logging settings?",
            adv_already_set,
        )? {
            let body_def = settings
                .site
                .http
                .max_body_bytes
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max HTTP JSON body bytes (empty for default 16 MiB)",
                &body_def,
            )?)) {
                settings.site.http.max_body_bytes = Some(parse_num("--max-body-bytes", &clean)?);
            }
            let hop_def = settings
                .site
                .studio
                .max_agent_hop_depth
                .map(|n| n.to_string())
                .unwrap_or_default();
            if let Some(clean) = non_empty(Some(prompt_value(
                reader,
                writer,
                "Max agent hop depth (1..=256, empty for default 16)",
                &hop_def,
            )?)) {
                let hop: u32 = parse_num("--max-agent-hop-depth", &clean)?;
                if !(1..=256).contains(&hop) {
                    bail!("max_agent_hop_depth must be within 1..=256 (got {hop})");
                }
                settings.site.studio.max_agent_hop_depth = Some(hop);
            }
            let sk_def = settings
                .site
                .secrets_key_file
                .as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            settings.site.secrets_key_file = non_empty(Some(prompt_value(
                reader,
                writer,
                "Secrets key file path (empty for default)",
                &sk_def,
            )?))
            .map(PathBuf::from);
            let log_def = settings.logging.filter.clone().unwrap_or_default();
            settings.logging.filter = non_empty(Some(prompt_value(
                reader,
                writer,
                "Log filter directive (empty for default 'info')",
                &log_def,
            )?));
        }
    }

    // Keep derived defaults implicit so a moved config follows its installation.
    if settings.site.http.enable_proxy_socket == Some(true)
        && settings.site.http.proxy_listen_addr.is_some()
        && settings.site.http.proxy_socket.is_none()
    {
        let runtime = settings
            .site
            .runtime_dir
            .as_ref()
            .unwrap_or(&defaults.runtime_dir);
        settings.site.http.proxy_socket = Some(runtime.join("proxy/http.sock"));
    }
    let listen_addr: SocketAddr = settings
        .site
        .http
        .listen_addr
        .as_deref()
        .unwrap_or("127.0.0.1:8787")
        .parse()
        .context("Invalid listen address")?;
    if settings.site.http.enable_proxy_socket.is_none()
        && settings.site.http.proxy_listen_addr.is_some()
    {
        settings.site.http.enable_proxy_socket = Some(settings.site.http.proxy_socket.is_some());
    }
    if args.generate_worker_token {
        let dest = settings
            .worker
            .token_file
            .clone()
            .unwrap_or_else(|| target_path.with_file_name("worker-token"));
        let dest = std::path::absolute(dest)?;
        anyhow::ensure!(
            dest != std::path::absolute(&target_path)?,
            "Token and configuration files must be separate"
        );
        let mut raw = [0u8; 32];
        rand::fill(&mut raw[..]);
        write_secret_file(&dest, &hex::encode(raw))?;
        settings.worker.token_file = Some(dest);
        settings.worker.token = None;
    }

    let formatted = write_validated_settings(&target_path, &settings, true).inspect_err(|_| {
        if args.generate_worker_token
            && let Some(dest) = &settings.worker.token_file
        {
            let _ = std::fs::remove_file(dest);
        }
    })?;

    if args.print {
        write!(writer, "{formatted}")?;
    }
    writeln!(writer, "Wrote configuration to {}", target_path.display())?;
    writeln!(
        writer,
        "Start with: chobits serve --config {}",
        target_path.display()
    )?;
    writeln!(
        writer,
        "Listeners: worker=http://{listen_addr} proxy_socket={} admin_socket={}",
        if settings.site.http.enable_proxy_socket.unwrap_or(true) {
            "enabled"
        } else {
            "disabled"
        },
        if settings.site.http.enable_admin_socket.unwrap_or(true) {
            "enabled"
        } else {
            "disabled"
        },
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
    use crate::config::ManagedWorkerSpec;
    use std::io::Cursor;

    #[test]
    fn configure_parser_supports_all_server_flags_and_rejects_person_and_harness_flags() {
        let parsed = parse_configure(&[
            "--system".into(),
            "--non-interactive".into(),
            "--domain=solo.example.org".into(),
            "--proxy-listen=0.0.0.0:8789".into(),
            "--trusted-proxy=127.0.0.1,10.0.0.0/8".into(),
            "--no-proxy-socket".into(),
            "--generate-worker-token".into(),
            "--storage-backend=s3".into(),
            "--s3-bucket=my-bucket".into(),
            "--log-filter=info,chobits=debug".into(),
        ])
        .unwrap();
        match parsed {
            CliCommand::Configure(args) => {
                assert!(args.system);
                assert!(args.non_interactive);
                assert_eq!(args.site_id.as_deref(), Some("solo.example.org"));
                assert_eq!(args.proxy_listen.as_deref(), Some("0.0.0.0:8789"));
                assert_eq!(
                    args.trusted_proxies,
                    Some(vec!["127.0.0.1".into(), "10.0.0.0/8".into()])
                );
                assert_eq!(args.enable_proxy_socket, Some(false));
                assert!(args.generate_worker_token);
                assert_eq!(args.storage_backend.as_deref(), Some("s3"));
                assert_eq!(args.s3_bucket.as_deref(), Some("my-bucket"));
                assert_eq!(args.log_filter.as_deref(), Some("info,chobits=debug"));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        // Removed flags are rejected with helpful guidance.
        let admin_err = parse_configure(&["--admin".into()])
            .unwrap_err()
            .to_string();
        assert!(admin_err.contains("person admin"), "{admin_err}");
        let codex_err = parse_configure(&["--codex-bin=/opt/codex".into()])
            .unwrap_err()
            .to_string();
        assert!(codex_err.contains("chobits harness"), "{codex_err}");
    }

    #[test]
    fn configure_round_trips_all_server_options_and_preserves_harnesses() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("server.json");
        let tok_file = dir.path().join("worker-token");

        let args = ConfigureArgs {
            config: Some(cfg.clone()),
            site_id: Some("full.example.org".into()),
            description: Some("Full test site".into()),
            state_dir: Some(dir.path().join("state")),
            runtime_dir: Some(dir.path().join("run")),
            workspaces_dir: Some(dir.path().join("ws")),
            database_url: Some(dir.path().join("custom.db").to_string_lossy().into_owned()),
            studio_dist: Some(dir.path().join("studio")),
            secrets_key_file: Some(dir.path().join("secrets.key")),
            max_agent_hop_depth: Some(24),
            default_worker_permission: Some("workspace-write".into()),
            listen: Some("127.0.0.1:18787".into()),
            proxy_listen: Some("127.0.0.1:18789".into()),
            trusted_proxies: Some(vec!["127.0.0.1/32".into(), "::1".into()]),
            enable_proxy_socket: Some(true),
            proxy_socket: Some(dir.path().join("run/proxy.sock")),
            enable_admin_socket: Some(true),
            admin_socket: Some(dir.path().join("run/admin.sock")),
            peer_listen: Some("127.0.0.1:18788".into()),
            max_body_bytes: Some(8_388_608),
            worker_token_file: Some(tok_file.clone()),
            generate_worker_token: true,
            worker_heartbeat_ms: Some(4000),
            worker_poll_ms: Some(250),
            worker_max_concurrency: Some(3),
            worker_max_warm_sessions: Some(6),
            worker_session_idle_ttl_secs: Some(300),
            bwrap_bin: Some("/usr/bin/bwrap".into()),
            sandbox_mask_paths: Some(vec![PathBuf::from("/run/spire")]),
            harness_state_dirs: Some(vec![PathBuf::from("/opt/hstate")]),
            storage_backend: Some("s3".into()),
            s3_bucket: Some("blobs".into()),
            s3_prefix: Some("p/".into()),
            s3_region: Some("us-east-1".into()),
            s3_endpoint: Some("http://127.0.0.1:9000".into()),
            max_blob_bytes: Some(1024 * 1024),
            directory_url: Some("http://127.0.0.1:8700".into()),
            public_url: Some("https://full.example.org:8788".into()),
            directory_spiffe_path: Some("/dir".into()),
            allow_loopback_peers: Some(true),
            spiffe_socket: Some("/run/spire/api.sock".into()),
            spiffe_trust_domains: Some(vec!["example.org".into()]),
            spiffe_auto_accept_peers: Some(vec!["peer.example.org".into()]),
            spiffe_peers: Some(vec!["https://peer.example.org:8788".into()]),
            directory_listen: Some("127.0.0.1:8700".into()),
            directory_db_path: Some(dir.path().join("dir.db").to_string_lossy().into_owned()),
            directory_require_spiffe_read: Some(false),
            log_filter: Some("info,chobits=debug".into()),
            non_interactive: true,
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

        // Inject harness entries and per-harness defaults, then re-run configure and confirm preservation.
        let mut settings = load_raw_settings_for_edit(&cfg).unwrap().unwrap();
        settings.site.workers.entries = Some(vec![ManagedWorkerSpec {
            name: "codex".into(),
            wrapper: Some("codex-chan".into()),
            harness: Some("codex".into()),
            harness_bin: Some("/opt/codex".into()),
            permission: Some("read-only".into()),
            enabled: Some(true),
            ..ManagedWorkerSpec::default()
        }]);
        settings.worker.codex.binary = Some("/opt/codex".into());
        settings.worker.codex.sandbox = Some("workspace-write".into());
        write_validated_settings(&cfg, &settings, true).unwrap();

        let mut out2 = Vec::new();
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                description: Some("Updated description".into()),
                non_interactive: true,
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
        assert_eq!(
            site.default_worker_permission.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(
            site.proxy_listen_addr,
            Some("127.0.0.1:18789".parse().unwrap())
        );
        assert_eq!(
            site.peer_listen_addr,
            Some("127.0.0.1:18788".parse().unwrap())
        );
        assert_eq!(site.max_body_bytes, 8_388_608);
        assert_eq!(site.max_blob_bytes, 1024 * 1024);
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(
            site.worker_entries[0].harness_bin.as_deref(),
            Some("/opt/codex")
        );
        assert_eq!(site.default_codex_bin.as_deref(), Some("/opt/codex"));
        assert_eq!(
            site.default_codex_sandbox.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(reloaded.log_filter(), "info,chobits=debug");
        assert!(!reloaded.directory().unwrap().require_read);
        assert!(site.worker_token.is_some());
        site.validate_worker_token().unwrap();
    }

    #[test]
    fn configure_interactive_prompts_cleanly_for_server_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("inter.json");
        // domain, desc, state_dir, runtime_dir, workspaces_dir, db, studio, listen,
        // enable_proxy_sock, proxy_sock, proxy_listen, enable_admin_sock, admin_sock,
        // token_file, perm, bwrap,
        // configure_storage(n), configure_fed(n), configure_adv(n)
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
