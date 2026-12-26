//! Shared JSON boundary for the site, console and independent worker executables.
//! Keep the operator-facing vocabulary here. The runtime structs and adapter
//! environment remain independent of file format changes.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::net::{IpAddr, SocketAddr};
use url::Url;

pub const SCHEMA: &str = include_str!("../config.schema.json");
pub const DEFAULT_PERMISSION: &str = "workspace-write";

/// Wildcard addresses are valid bind targets. Clients on this host dial loopback.
pub fn connect_target_for_bind_addr(addr: SocketAddr) -> SocketAddr {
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

type Object = Map<String, Value>;

// serde_json::Value alone silently discards duplicate keys, including duplicate
// worker harnesses. Check each object while the original keys are still visible.
struct Unique(Value);
impl<'de> Deserialize<'de> for Unique {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = Unique;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a JSON value")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Unique, A::Error> {
                let mut map = Object::new();
                while let Some((k, Unique(v))) = input.next_entry::<String, Unique>()? {
                    if map.contains_key(&k) {
                        return Err(serde::de::Error::custom(format!(
                            "duplicate configuration key '{k}'"
                        )));
                    }
                    map.insert(k, v);
                }
                Ok(Unique(Value::Object(map)))
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Unique, A::Error> {
                let mut items = vec![];
                while let Some(Unique(v)) = input.next_element()? {
                    items.push(v)
                }
                Ok(Unique(Value::Array(items)))
            }
            fn visit_u64<E>(self, x: u64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_i64<E>(self, x: i64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_f64<E>(self, x: f64) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_str<E>(self, x: &str) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_bool<E>(self, x: bool) -> Result<Unique, E> {
                Ok(Unique(x.into()))
            }
            fn visit_unit<E>(self) -> Result<Unique, E> {
                Ok(Unique(Value::Null))
            }
        }
        d.deserialize_any(Visitor)
    }
}

// Each row gives the public path, the runtime path and the value constraint.
// The writer uses the same rows in reverse so it never silently loses an option.
#[derive(Clone, Copy)]
enum Kind {
    Text,
    Description,
    Path,
    Bool,
    Port,
    Number,
    Count,
    List,
    Paths,
    Permission,
    Url,
}
use Kind::*;
const FIELDS: &[(&str, &str, Kind)] = &[
    ("site.id", "site.id", Text),
    ("site.description", "site.description", Description),
    ("site.database_path", "site.database_url", Path),
    ("site.secrets_key_file", "site.secrets_key_file", Path),
    ("site.studio_assets_dir", "site.studio_dist", Path),
    (
        "site.max_agent_hop_depth",
        "site.studio.max_agent_hop_depth",
        Number,
    ),
    ("site.max_request_bytes", "site.http.max_body_bytes", Number),
    (
        "site.max_worker_permission",
        "site.default_worker_permission",
        Permission,
    ),
    ("site.worker_api.listen_addr", "site.http.listen_addr", Port),
    (
        "site.worker_api.allow_non_loopback",
        "site.http.allow_non_loopback",
        Bool,
    ),
    (
        "site.studio.listen_addr",
        "site.http.proxy_listen_addr",
        Port,
    ),
    (
        "site.studio.trusted_proxies",
        "site.http.trusted_proxies",
        List,
    ),
    ("site.studio.socket_path", "site.http.proxy_socket", Path),
    ("site.admin_socket_path", "site.http.admin_socket", Path),
    (
        "site.federation.listen_addr",
        "site.http.peer_listen_addr",
        Port,
    ),
    (
        "site.federation.advertised_url",
        "site.http.public_url",
        Url,
    ),
    ("site.federation.directory_url", "site.directory_url", Url),
    (
        "site.federation.directory_spiffe_path",
        "site.directory_spiffe_path",
        Path,
    ),
    ("site.federation.bootstrap_peers", "spiffe.peers", List),
    (
        "site.federation.auto_accept_peers",
        "spiffe.auto_accept_peers",
        List,
    ),
    (
        "site.federation.allow_loopback_peers",
        "site.allow_loopback_peers",
        Bool,
    ),
    ("site.blobs.backend", "site.storage.backend", Text),
    ("site.blobs.root_dir", "site.storage.root", Path),
    (
        "site.blobs.max_blob_bytes",
        "site.storage.max_blob_bytes",
        Number,
    ),
    ("site.blobs.bucket", "site.storage.bucket", Text),
    ("site.blobs.prefix", "site.storage.prefix", Description),
    ("site.blobs.region", "site.storage.region", Text),
    ("site.blobs.endpoint_url", "site.storage.endpoint", Url),
    ("paths.state_dir", "site.state_dir", Path),
    ("paths.runtime_dir", "site.runtime_dir", Path),
    ("paths.workspaces_dir", "site.workspaces_dir", Path),
    ("worker.api_url", "worker.server_url", Url),
    ("worker.token_file", "worker.token_file", Path),
    (
        "worker.heartbeat_interval_ms",
        "worker.heartbeat_interval_ms",
        Number,
    ),
    ("worker.poll_interval_ms", "worker.poll_interval_ms", Number),
    ("worker.max_concurrency", "worker.max_concurrency", Number),
    (
        "worker.max_idle_sessions",
        "worker.max_warm_sessions",
        Count,
    ),
    (
        "worker.idle_session_timeout_secs",
        "worker.session_idle_ttl_secs",
        Number,
    ),
    (
        "worker.sandbox.bubblewrap_binary",
        "sandbox.bwrap_bin",
        Text,
    ),
    ("worker.sandbox.mask_paths", "sandbox.mask_paths", Paths),
    (
        "worker.sandbox.writable_state_dirs",
        "sandbox.harness_state_dirs",
        Paths,
    ),
    ("directory.listen_addr", "directory.listen_addr", Port),
    ("directory.database_path", "directory.database_path", Path),
    (
        "directory.require_spiffe_read",
        "directory.require_spiffe_read",
        Bool,
    ),
    ("spiffe.workload_socket", "spiffe.socket", Path),
    ("spiffe.trust_domains", "spiffe.trust_domains", List),
    ("spiffe.tls_files.certificate", "spiffe.tls.cert", Path),
    ("spiffe.tls_files.private_key", "spiffe.tls.key", Path),
    ("spiffe.tls_files.ca_bundle", "spiffe.tls.bundle", Path),
    ("log_filter", "logging.filter", Text),
];

fn check(name: &str, v: &Value, kind: Kind) -> Result<()> {
    let string = v.as_str().unwrap_or("");
    let valid = match kind {
        Text => !string.trim().is_empty(),
        Description => v.is_string(),
        Path => string.starts_with('/') && string.len() > 1 && !string.contains('\0'),
        Bool => v.is_boolean(),
        Port => string.parse::<SocketAddr>().is_ok_and(|a| a.port() != 0),
        Number => v.as_u64().is_some_and(|n| n > 0),
        Count => v.is_u64(),
        List | Paths => v.as_array().is_some_and(|a| {
            let mut seen = std::collections::BTreeSet::new();
            a.iter().all(|i| {
                check(name, i, if matches!(kind, Paths) { Path } else { Text }).is_ok()
                    && seen.insert(i.as_str())
            })
        }),
        Permission => matches!(string, "read-only" | "workspace-write" | "full-access"),
        Url => Url::parse(string).is_ok_and(|url| {
            matches!(url.scheme(), "https" | "http")
                && url.has_host()
                && !string.contains(char::is_whitespace)
                && !string.contains(['?', '#', '@'])
                && string
                    .split_once("://")
                    .is_some_and(|(_, s)| !s.is_empty() && !s.starts_with('/'))
        }),
    };
    ensure!(valid, "invalid value for {name}");
    Ok(())
}

fn take(root: &mut Value, path: &str) -> Option<Value> {
    let Some((head, rest)) = path.split_once('.') else {
        return root.as_object_mut()?.remove(path);
    };
    let child = root.get_mut(head)?;
    let out = take(child, rest);
    if child.as_object().is_some_and(Object::is_empty) {
        root.as_object_mut()?.remove(head);
    }
    out
}
fn put(root: &mut Value, path: &str, value: Value) {
    let mut ptr = root;
    for key in path.split('.') {
        ptr = &mut ptr[key];
    }
    *ptr = value;
}
fn translate(input: &mut Value, output: &mut Value, write: bool) -> Result<()> {
    for &(public, internal, kind) in FIELDS {
        let (from, to) = if write {
            (internal, public)
        } else {
            (public, internal)
        };
        if let Some(v) = take(input, from) {
            check(public, &v, kind)?;
            put(output, to, v);
        }
    }
    Ok(())
}
fn leftovers(input: &Value, prefix: &str) -> Result<()> {
    if let Some(map) = input.as_object() {
        for (key, val) in map {
            let name = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            if val.as_object().is_some_and(|o| !o.is_empty()) {
                leftovers(val, &name)?
            }
            bail!("unknown or unsupported configuration field '{name}'")
        }
    }
    Ok(())
}

fn https_origin(s: &str) -> bool {
    s.starts_with("https://")
        && !s.contains(['@', '?', '#'])
        && Url::parse(s).is_ok_and(|url| url.has_host() && url.path() == "/")
}

fn validate(doc: &Value) -> Result<()> {
    ensure!(doc.is_object(), "configuration must be a JSON object");
    ensure!(
        ["site", "worker", "directory"]
            .iter()
            .any(|k| doc.get(k).is_some()),
        "expected a site, worker or directory section"
    );
    if let Some(addr) = doc["site"]["worker_api"]["listen_addr"].as_str() {
        let bind = addr
            .parse::<SocketAddr>()
            .context("invalid site.worker_api.listen_addr")?;
        ensure!(
            bind.ip().is_loopback() || doc["site"]["worker_api"]["allow_non_loopback"] == true,
            "site.worker_api.listen_addr needs a loopback address or explicit allow_non_loopback"
        );
    }
    if let Some(site) = doc.get("site") {
        let id = site["id"].as_str().context("site.id is required")?;
        ensure!(
            !id.is_empty()
                && id.len() <= 128
                && id
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)),
            "invalid site.id"
        );
        if let Some(studio) = site.get("studio").filter(|s| !s.is_null()) {
            if let Some(peers) = studio["trusted_proxies"].as_array() {
                for peer in peers {
                    let raw = peer.as_str().unwrap_or("");
                    ensure!(
                        raw.parse::<IpAddr>().is_ok() || raw.parse::<ipnet::IpNet>().is_ok(),
                        "invalid IP or CIDR in site.studio.trusted_proxies"
                    );
                }
            }
            let tcp = studio.get("listen_addr").is_some();
            ensure!(
                tcp || studio.get("socket_path").is_some(),
                "site.studio requires listen_addr or socket_path"
            );
            ensure!(
                tcp == studio.get("trusted_proxies").is_some()
                    && (!tcp
                        || studio["trusted_proxies"]
                            .as_array()
                            .is_some_and(|a| !a.is_empty())),
                "site.studio.trusted_proxies must be nonempty for TCP and omitted for Unix-only Studio"
            );
        }
        if let Some(depth) = site["max_agent_hop_depth"].as_u64() {
            ensure!(depth <= 256, "site.max_agent_hop_depth must be in 1..=256")
        }
        if let Some(fed) = site.get("federation") {
            if fed.get("listen_addr").is_some()
                || fed.get("advertised_url").is_some()
                || fed.get("directory_url").is_none()
            {
                ensure!(
                    fed.get("listen_addr").is_some()
                        && fed["advertised_url"].as_str().is_some_and(https_origin),
                    "site.federation requires listen_addr and an HTTPS advertised_url for peering"
                );
            }
            if let Some(urls) = fed["bootstrap_peers"].as_array() {
                ensure!(
                    urls.iter().all(|u| u.as_str().is_some_and(https_origin)),
                    "site.federation.bootstrap_peers must be HTTPS origins"
                );
            }
            ensure!(
                fed.get("directory_spiffe_path").is_none() || fed.get("directory_url").is_some(),
                "directory_spiffe_path requires directory_url"
            );
        }
        if let Some(blobs) = site.get("blobs") {
            let backend = blobs["backend"].as_str().unwrap_or("fs");
            ensure!(
                matches!(backend, "fs" | "s3" | "memory"),
                "site.blobs.backend must be fs, s3 or memory"
            );
            if backend == "s3" {
                ensure!(
                    blobs.get("bucket").is_some(),
                    "site.blobs.bucket is required for s3"
                );
            } else {
                ensure!(
                    ["bucket", "prefix", "region", "endpoint_url"]
                        .iter()
                        .all(|k| blobs.get(k).is_none()),
                    "S3 options require site.blobs.backend = s3"
                );
            }
            ensure!(
                backend == "fs" || blobs.get("root_dir").is_none(),
                "site.blobs.root_dir requires fs"
            );
        }
    }
    if let Some(n) = doc["worker"]["heartbeat_interval_ms"].as_u64() {
        ensure!(
            n < 30000,
            "worker.heartbeat_interval_ms must be shorter than the 30s lease"
        )
    }
    if let Some(spiffe) = doc.get("spiffe") {
        if let Some(domains) = spiffe.get("trust_domains") {
            ensure!(
                domains.as_array().is_some_and(|v| !v.is_empty()),
                "omit spiffe.trust_domains to use the identity trust domain"
            );
        }
        ensure!(
            spiffe.get("workload_socket").is_some() ^ spiffe.get("tls_files").is_some(),
            "select exactly one of spiffe.workload_socket and spiffe.tls_files"
        );
        if let Some(files) = spiffe.get("tls_files") {
            ensure!(
                ["certificate", "private_key", "ca_bundle"]
                    .iter()
                    .all(|k| files.get(k).is_some()),
                "spiffe.tls_files requires certificate, private_key and ca_bundle"
            );
        }
    }
    Ok(())
}

fn old_format(doc: &Value) -> bool {
    let has = |v: &Value, keys: &[&str]| keys.iter().any(|k| v.get(k).is_some());
    has(doc, &["sandbox", "logging"])
        || has(
            &doc["site"],
            &[
                "http",
                "domain",
                "workers",
                "storage",
                "features",
                "state_dir",
                "workspaces_dir",
                "runtime_dir",
                "database_url",
                "directory_url",
                "studio_dist",
                "default_worker_permission",
                "directory_spiffe_path",
                "allow_loopback_peers",
                "require_spiffe_peers",
            ],
        )
        || doc["site"]["studio"].get("max_agent_hop_depth").is_some()
        || has(
            &doc["worker"],
            &[
                "server_url",
                "token",
                "harness_name",
                "id",
                "permission",
                "state_dir",
                "workspaces_dir",
                "max_warm_sessions",
                "session_idle_ttl_secs",
                "server_spiffe_path",
                "codex",
                "agy",
                "claude",
                "omp",
                "mcp",
            ],
        )
        || has(
            &doc["spiffe"],
            &["socket", "peers", "auto_accept_peers", "tls"],
        )
}

fn validate_harness(h: &str) -> Result<()> {
    ensure!(
        h.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && h.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_' || c == b'-'),
        "invalid harness name '{h}'"
    );
    Ok(())
}
fn decode_harnesses(doc: &mut Value, out: &mut Value) -> Result<()> {
    let mut entries = Vec::new();
    let mut harnesses = take(doc, "worker.harnesses").unwrap_or(json!({}));
    let map = harnesses
        .as_object_mut()
        .context("worker.harnesses must be an object keyed by harness name")?;
    for (name, opts) in map.iter() {
        ensure!(
            opts.get("permission").is_none(),
            "use site.harness_permission_limits.{name}"
        );
    }
    if let Some(limits) = take(doc, "site.harness_permission_limits") {
        for (h, limit) in limits
            .as_object()
            .context("site.harness_permission_limits must be an object")?
        {
            check("site.harness_permission_limits", limit, Permission)?;
            let entry = map.entry(h).or_insert(json!({}));
            let obj = entry
                .as_object_mut()
                .context("expected harness settings object")?;
            obj.insert("permission".into(), limit.clone());
        }
    }
    for (name, options) in map {
        validate_harness(name)?;
        let o = options
            .as_object_mut()
            .context("expected harness settings object")?;
        let managed = o.remove("managed").unwrap_or(Value::Bool(false));
        check("managed", &managed, Bool)?;
        ensure!(
            managed != true || doc.get("site").is_some(),
            "managed harness '{name}' requires a site"
        );
        let mut item = json!({"name":name,"harness":name,"enabled":managed});
        for (k, v) in o {
            match k.as_str() {
                "adapter_binary" | "cli_binary" | "label" => {
                    check(k, v, Text)?;
                    let target = match k.as_str() {
                        "adapter_binary" => "wrapper",
                        "cli_binary" => "harness_bin",
                        _ => "name",
                    };
                    item[target] = v.clone();
                    if k == "cli_binary"
                        && matches!(name.as_str(), "codex" | "agy" | "claude" | "omp")
                    {
                        out["worker"][name]["binary"] = v.clone();
                    }
                }
                "adapter_env" => {
                    let vars = v.as_object().context("adapter_env must be an object")?;
                    for (key, value) in vars {
                        ensure!(
                            !key.is_empty()
                                && !key.contains(['=', '\0'])
                                && value.as_str().is_some_and(|s| !s.contains('\0'))
                                && !matches!(
                                    key.as_str(),
                                    "CHOBITS_WORKER_TOKEN"
                                        | "CHOBITS_WORKER_TOKEN_FILE"
                                        | "CHOBITS_CONFIG_FILE"
                                        | "CHOBITS_HARNESS_NAME"
                                        | "CHOBITS_SERVER_URL"
                                        | "CHOBITS_WORKSPACES_DIR"
                                        | "CHOBITS_STATE_DIR"
                                ),
                            "invalid or reserved adapter_env key {key}"
                        );
                    }
                    item["env"] = v.clone()
                }
                "default_agent_policy" => {
                    for (field, value) in v
                        .as_object()
                        .context("expected a default_agent_policy object")?
                    {
                        let kind = match field.as_str() {
                            "access_mode" | "unmatched_action" => Text,
                            "allow" | "hold" | "approvers" => List,
                            "sharable" => Bool,
                            _ => bail!("unknown field default_agent_policy.{field}"),
                        };
                        check(field, value, kind)?;
                    }
                    item[k] = v.clone()
                }
                "permission" => item["permission"] = v.clone(),
                "mcp_servers" if name == "codex" => {
                    let mut names = std::collections::BTreeSet::new();
                    for server in v.as_array().context("mcp_servers must be an array")? {
                        let id = server["name"].as_str().context("missing MCP server name")?;
                        ensure!(
                            !id.is_empty()
                                && id
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                                && names.insert(id),
                            "invalid or duplicate MCP server name"
                        );
                        check("MCP server URL", &server["url"], Url)?;
                        if let Some(timeout) = server.get("tool_timeout_secs") {
                            check("tool_timeout_secs", timeout, Number)?;
                        }
                        ensure!(
                            server.as_object().unwrap().keys().all(|k| matches!(
                                k.as_str(),
                                "name" | "url" | "tool_timeout_secs"
                            )),
                            "unknown MCP server field"
                        );
                    }
                    out["worker"]["mcp"]["servers"] = v.clone()
                }
                "approval_policy" if name == "codex" => {
                    check(k, v, Text)?;
                    out["worker"]["codex"]["approval_policy"] = v.clone()
                }
                "cli_permission" if matches!(name.as_str(), "codex" | "agy" | "omp" | "claude") => {
                    check(k, v, Permission)?;
                    out["worker"][name][if name == "codex" {
                        "sandbox"
                    } else {
                        "permission"
                    }] = v.clone();
                }
                _ => bail!("unknown field worker.harnesses.{name}.{k}"),
            }
        }
        if item["name"] != *name && item.get("wrapper").is_none() {
            item["wrapper"] = format!("{name}-chan").into();
        }
        entries.push(item);
    }
    if !entries.is_empty() {
        out["site"]["workers"]["entries"] = Value::Array(entries)
    }
    Ok(())
}

pub fn parse(raw: &str) -> Result<Value> {
    let Unique(mut doc) = serde_json::from_str(raw)?;
    ensure!(doc.is_object(), "configuration must be a JSON object");
    if old_format(&doc) {
        // Existing files are read in their original shape. Never silently mix
        // old and new listener, worker or state settings.
        for &(public, internal, _) in FIELDS {
            if public != internal
                && doc
                    .pointer(&format!("/{}", public.replace('.', "/")))
                    .is_some()
            {
                bail!("cannot mix previous configuration keys with '{public}'");
            }
        }
        if let Some(studio) = doc["site"].get("studio") {
            ensure!(
                studio.get("max_agent_hop_depth").is_some(),
                "cannot mix legacy keys and site.studio"
            );
        }
        ensure!(
            doc.get("paths").is_none()
                && doc["worker"].get("sandbox").is_none()
                && doc["site"].get("worker_api").is_none()
                && doc["site"].get("blobs").is_none()
                && doc["site"].get("federation").is_none(),
            "cannot mix legacy and current configuration sections"
        );
        ensure!(
            doc["worker"].get("harnesses").is_none()
                && doc["site"].get("harness_permission_limits").is_none(),
            "cannot mix previous configuration keys and harness maps"
        );
        ensure!(
            doc["site"]["workers"].get("local_owners").is_none(),
            "site.workers.local_owners has been removed; configure resource approvals in the site"
        );
        // In the old format TCP was additive to the default Unix socket.
        if doc["site"]["http"].get("proxy_listen_addr").is_some()
            && doc["site"]["http"].get("enable_proxy_socket").is_none()
        {
            doc["site"]["http"]["enable_proxy_socket"] = true.into();
        }
        return Ok(doc);
    }
    validate(&doc)?;
    let mut out = json!({});
    if let Some(studio) = doc["site"].get("studio") {
        out["site"]["http"]["enable_proxy_socket"] =
            Value::Bool(studio.get("socket_path").is_some());
        if studio.is_null() {
            take(&mut doc, "site.studio");
        }
    }
    if doc["site"]
        .get("admin_socket_path")
        .is_some_and(Value::is_null)
    {
        take(&mut doc, "site.admin_socket_path");
        out["site"]["http"]["enable_admin_socket"] = false.into();
    }

    decode_harnesses(&mut doc, &mut out)?;
    translate(&mut doc, &mut out, false)?;
    leftovers(&doc, "")?;
    Ok(out)
}

fn encode_harnesses(input: &mut Value, out: &mut Value) -> Result<()> {
    if let Some(entries) = take(input, "site.workers.entries") {
        for e in entries.as_array().context("expected worker entries")? {
            let name = e["name"].as_str().context("missing worker name")?;
            let h = e["harness"].as_str().unwrap_or(name);
            validate_harness(h)?;
            ensure!(
                out["worker"]["harnesses"].get(h).is_none(),
                "duplicate harness '{h}'"
            );
            let mut opts = json!({});
            if name != h {
                opts["label"] = name.into()
            }
            if e["enabled"] != false {
                opts["managed"] = true.into()
            }
            for (old, new) in [
                ("wrapper", "adapter_binary"),
                ("harness_bin", "cli_binary"),
                ("env", "adapter_env"),
                ("default_agent_policy", "default_agent_policy"),
            ] {
                if let Some(v) = e.get(old) {
                    opts[new] = v.clone()
                }
            }
            if let Some(limit) = e.get("permission") {
                out["site"]["harness_permission_limits"][h] = limit.clone()
            }
            if opts != json!({}) || e.get("permission").is_none() {
                out["worker"]["harnesses"][h] = opts;
            }
        }
    }
    for name in ["codex", "agy", "omp", "claude"] {
        for (key, new) in [
            ("binary", "cli_binary"),
            ("approval_policy", "approval_policy"),
            ("sandbox", "cli_permission"),
            ("permission", "cli_permission"),
        ] {
            if let Some(v) = take(input, &format!("worker.{name}.{key}")) {
                let value = &mut out["worker"]["harnesses"][name][new];
                ensure!(
                    value.is_null() || *value == v,
                    "conflicting values for worker.harnesses.{name}.{new}"
                );
                *value = v;
            }
        }
    }
    if let Some(servers) = take(input, "worker.mcp.servers") {
        out["worker"]["harnesses"]["codex"]["mcp_servers"] = servers;
    }
    Ok(())
}

/// Convert settings loaded for editing, before runtime credentials or environment
/// overrides have been applied. Never drop an unrepresentable setting silently.
pub fn encode(mut input: Value) -> Result<Value> {
    let mut out = json!({});
    let tcp = input["site"]["http"].get("proxy_listen_addr").is_some();
    let socket = take(&mut input, "site.http.enable_proxy_socket")
        .and_then(|v| v.as_bool())
        .unwrap_or(!tcp);
    if !socket {
        take(&mut input, "site.http.proxy_socket");
        if !tcp {
            out["site"]["studio"] = Value::Null;
        }
    } else if tcp && input["site"]["http"].get("proxy_socket").is_none() {
        let runtime = input["site"]["runtime_dir"]
            .as_str()
            .context("explicit proxy socket path required with TCP")?;
        input["site"]["http"]["proxy_socket"] = format!("{runtime}/proxy/http.sock").into();
    }
    if take(&mut input, "site.http.enable_admin_socket") == Some(Value::Bool(false)) {
        take(&mut input, "site.http.admin_socket");
        out["site"]["admin_socket_path"] = Value::Null;
    }
    if let Some(require) = take(&mut input, "site.require_spiffe_peers") {
        ensure!(
            require == true,
            "disabling peer authentication is unsupported"
        );
    }
    ensure!(
        input["site"].get("features").is_none(),
        "site.features is now detected automatically. Review and remove legacy feature overrides before editing"
    );
    if input["site"]["storage"]["backend"] == "filesystem" {
        input["site"]["storage"]["backend"] = "fs".into();
    }
    ensure!(
        input["worker"].get("token").is_none(),
        "move worker.token to worker.token_file or a systemd credential before editing"
    );
    ensure!(
        input["site"]["storage"].get("access_key_id").is_none()
            && input["site"]["storage"].get("secret_access_key").is_none(),
        "move inline S3 credentials to runtime credentials before editing"
    );
    encode_harnesses(&mut input, &mut out)?;
    translate(&mut input, &mut out, true)?;
    leftovers(&input, "")?;
    validate(&out)?;
    Ok(out)
}
