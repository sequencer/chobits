//! Site protocol, shared wire types, transport and process configuration.
pub mod blobs;
pub mod config;
pub mod grants;
pub mod internal_rpc;
pub mod service_boundaries;
pub mod spiffe;
pub mod types;
pub mod workspace;

use anyhow::{Context, Result};
use std::net::IpAddr;
use types::{FedError, FedResult};

pub fn init_logging(directives: &str) -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_new(directives)
        .context("Invalid log_filter or RUST_LOG directive")?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init()
        .map_err(|e| anyhow::anyhow!("Initializing tracing subscriber: {e}"))
}

/// Validate a peer endpoint URL per §3.1:
/// Must be an `https://` origin without userinfo, path, query, fragment, link-local IP
/// (`169.254.0.0/16` / `fe80::/10`), or loopback IP (unless `allow_loopback == true`).
pub fn validate_peer_endpoint_url(endpoint: &str, allow_loopback: bool) -> FedResult<String> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Peer endpoint must not be empty".into(),
        ));
    }
    let url = reqwest::Url::parse(trimmed)
        .map_err(|e| FedError::BadRequest(format!("Invalid peer endpoint URL '{trimmed}': {e}")))?;
    if url.scheme() != "https" {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must use https:// scheme"
        )));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must not contain userinfo"
        )));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must be an origin without a path"
        )));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(FedError::BadRequest(format!(
            "Peer endpoint '{trimmed}' must not contain query or fragment"
        )));
    }
    let host = url
        .host_str()
        .ok_or_else(|| FedError::BadRequest(format!("Peer endpoint '{trimmed}' missing host")))?;
    let host_unbracketed = host.trim_start_matches('[').trim_end_matches(']');

    let check_ip = |ip: IpAddr| -> FedResult<()> {
        match ip {
            IpAddr::V4(v4) => {
                if v4.is_link_local()
                    || v4.is_unspecified()
                    || v4.is_multicast()
                    || v4.is_broadcast()
                {
                    return Err(FedError::BadRequest(format!(
                        "Peer endpoint host '{host}' uses forbidden IP range"
                    )));
                }
                if v4.is_loopback() && !allow_loopback {
                    return Err(FedError::BadRequest(format!(
                        "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
                    )));
                }
            }
            IpAddr::V6(v6) => {
                if (v6.segments()[0] & 0xffc0) == 0xfe80 || v6.is_unspecified() || v6.is_multicast()
                {
                    return Err(FedError::BadRequest(format!(
                        "Peer endpoint host '{host}' uses forbidden IPv6 range"
                    )));
                }
                if v6.is_loopback() && !allow_loopback {
                    return Err(FedError::BadRequest(format!(
                        "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
                    )));
                }
                if let Some(mapped) = v6.to_ipv4_mapped() {
                    if mapped.is_link_local() || mapped.is_unspecified() || mapped.is_multicast() {
                        return Err(FedError::BadRequest(format!(
                            "Peer endpoint host '{host}' uses forbidden IPv4-mapped range"
                        )));
                    }
                    if mapped.is_loopback() && !allow_loopback {
                        return Err(FedError::BadRequest(format!(
                            "Loopback peer endpoint '{trimmed}' is disabled"
                        )));
                    }
                }
            }
        }
        Ok(())
    };

    if let Ok(ip) = host_unbracketed.parse::<IpAddr>() {
        check_ip(ip)?;
    } else {
        let lower = host_unbracketed.to_ascii_lowercase();
        if (lower == "localhost" || lower.ends_with(".localhost")) && !allow_loopback {
            return Err(FedError::BadRequest(format!(
                "Loopback peer endpoint '{trimmed}' is disabled (set allow_loopback_peers = true to enable)"
            )));
        }
    }

    Ok(trimmed.trim_end_matches('/').to_owned())
}
