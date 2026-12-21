//! OpenBao SPIFFE mTLS client, standalone `chobits-bao-mcp` (`bao_list` / `bao_exec`), and
//! Control-Group IM Gate (`chobits-bao-gate`).
//!
//! Security model:
//! - Inner sandboxed commands (`bwrap`) NEVER see SPIFFE sockets, OpenBao client tokens, or
//!   `wrapping_token`s. Only `bao_list` (non-secret metadata) and `bao_exec` (injecting env/temp
//!   secrets into an isolated subprocess and redacting stdout/stderr) are exposed over MCP.
//! - Sensitive OpenBao paths protected by a `control_group` ACL policy suspend execution and
//!   return `wrap_info { token, accessor }`. `token` stays strictly in `OpenBaoClient` RAM.
//! - `chobits-bao-gate` receives OpenBao synchronous HTTP Audit events (`hmac_accessor=false`),
//!   returns `204 No Content` immediately, queries OpenBao's `POST /v1/sys/control-group/request`
//!   for unforgeable `(request_entity, request_path)` metadata, merges optional caller context, and
//!   notifies an IM webhook (Slack / Telegram / Discord bridge) with Approve / Deny endpoints.

use crate::config::{GateSettings, McpSettings};
use crate::spiffe::SpiffeTransport;
use anyhow::{Context, Result, anyhow, bail};
use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path as FsPath, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;
use tokio::process::Command;
use tokio::sync::Mutex;
use uuid::Uuid;
use zeroize::{Zeroize, Zeroizing};

/// Configuration for connecting to OpenBao (`2.7.3+` recommended for `#4499` / `#4510` single-use fix).
#[derive(Clone)]
pub struct OpenBaoClientConfig {
    pub url: String,
    pub cert_role: Option<String>,
    pub static_token: Option<Zeroizing<String>>,
    pub ca_cert_path: Option<PathBuf>,
    pub bao_spiffe_path: Option<String>,
    pub gate_context_url: Option<String>,
    pub gate_spiffe_path: Option<String>,
    pub gate_decision_token: Option<Zeroizing<String>>,
    pub approval_timeout: Duration,
    pub poll_interval: Duration,
}

pub use crate::sandbox::{is_sensitive_sandbox_env, scrub_sensitive_child_env};

/// Optional caller context passed to `OpenBaoClient::checkout_secret`.
#[derive(Debug, Clone, Default)]
pub struct CheckoutCallerMeta {
    pub caller_id: Option<String>,
    pub reason: String,
    pub argv: Option<Vec<String>>,
}

/// Non-secret metadata entry returned by `OpenBaoClient::list_secrets` (`bao_list`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretCatalogEntry {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_version: Option<u64>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub custom_metadata: Value,
}

/// Optional caller metadata attached to an OpenBao `wrapping_accessor` for human IM display.
/// Never trusted as OpenBao identity (OpenBao verifies `request_entity` & `request_path` independently).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckoutContextPayload {
    pub accessor: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_spiffe_id: Option<String>,
    pub path: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub argv: Option<Vec<String>>,
}

/// OpenBao HTTP client supporting SPIFFE `auth/cert` login and Control Group wrapping/polling/unwrap.
#[derive(Clone)]
pub struct OpenBaoClient {
    config: Arc<OpenBaoClientConfig>,
    bao_http: reqwest::Client,
    gate_http: reqwest::Client,
    cached_token: Arc<Mutex<Option<Zeroizing<String>>>>,
}

impl std::fmt::Debug for OpenBaoClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBaoClient")
            .field("url", &self.config.url)
            .field("cert_role", &self.config.cert_role)
            .finish()
    }
}

impl OpenBaoClient {
    pub fn new(config: OpenBaoClientConfig, transport: &SpiffeTransport) -> Result<Self> {
        let bao_http = if let Some(svid) = &transport.svid {
            if let Some(ca_path) = &config.ca_cert_path {
                let ca_pem = std::fs::read(ca_path).with_context(|| {
                    format!("Reading OpenBao CA cert {}", ca_path.display())
                })?;
                crate::spiffe::build_reqwest_client_with_ca_pem(
                    svid,
                    &ca_pem,
                    Duration::from_secs(15),
                )?
            } else if let Some(spiffe_path) = &config.bao_spiffe_path {
                let domains = if transport.domains.is_empty() {
                    vec![svid.current_spiffe_id().trust_domain().to_owned()]
                } else {
                    transport.domains.clone()
                };
                crate::spiffe::build_reqwest_client(
                    svid,
                    domains,
                    Some(spiffe_path.clone()),
                    Duration::from_secs(15),
                )?
            } else if config.url.starts_with("http://") {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(15))
                    .build()?
            } else {
                bail!(
                    "HTTPS OpenBao URL {} requires CHOBITS_BAO_CA_CERT or CHOBITS_BAO_SPIFFE_PATH",
                    config.url
                );
            }
        } else {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(15))
                .build()?
        };

        let gate_http = if let Some(svid) = &transport.svid {
            if config
                .gate_context_url
                .as_deref()
                .is_some_and(|u| u.starts_with("https://"))
            {
                let domains = if transport.domains.is_empty() {
                    vec![svid.current_spiffe_id().trust_domain().to_owned()]
                } else {
                    transport.domains.clone()
                };
                crate::spiffe::build_reqwest_client(
                    svid,
                    domains,
                    config.gate_spiffe_path.clone(),
                    Duration::from_secs(5),
                )?
            } else {
                reqwest::Client::builder()
                    .timeout(Duration::from_secs(5))
                    .build()?
            }
        } else {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()?
        };

        Ok(Self {
            config: Arc::new(config),
            bao_http,
            gate_http,
            cached_token: Arc::new(Mutex::new(None)),
        })
    }

    async fn acquire_client_token(&self, force_refresh: bool) -> Result<Zeroizing<String>> {
        if let Some(static_tok) = &self.config.static_token {
            return Ok(static_tok.clone());
        }
        if !force_refresh
            && let Some(tok) = self.cached_token.lock().await.clone()
        {
            return Ok(tok);
        }
        let mut body = serde_json::Map::new();
        if let Some(role) = &self.config.cert_role {
            body.insert("name".into(), json!(role));
        }
        let resp = self
            .bao_http
            .post(format!("{}/v1/auth/cert/login", self.config.url))
            .json(&Value::Object(body))
            .send()
            .await
            .context("POST /v1/auth/cert/login to OpenBao")?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            bail!("OpenBao auth/cert login failed ({status}): {text}");
        }
        let val: Value = resp.json().await?;
        let tok = val["auth"]["client_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("OpenBao auth/cert response missing auth.client_token"))?;
        let token = Zeroizing::new(tok.to_owned());
        *self.cached_token.lock().await = Some(token.clone());
        Ok(token)
    }

    async fn post_with_auth(&self, api_path: &str, payload: Value) -> Result<(StatusCode, Value)> {
        let mut tok = self.acquire_client_token(false).await?;
        let url = format!("{}/v1/{}", self.config.url, api_path.trim_start_matches('/'));
        let mut resp = self
            .bao_http
            .post(&url)
            .header("X-Vault-Token", tok.as_str())
            .json(&payload)
            .send()
            .await?;
        if resp.status() == StatusCode::FORBIDDEN && self.config.static_token.is_none() {
            tok = self.acquire_client_token(true).await?;
            resp = self
                .bao_http
                .post(&url)
                .header("X-Vault-Token", tok.as_str())
                .json(&payload)
                .send()
                .await?;
        }
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let json_val = if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }))
        };
        Ok((status, json_val))
    }

    async fn get_bao_raw(&self, path_and_query: &str) -> Result<(StatusCode, Value)> {
        let clean_path = path_and_query
            .trim_start_matches('/')
            .trim_start_matches("v1/");
        let url = format!("{}/v1/{clean_path}", self.config.url);
        let mut tok = self.acquire_client_token(false).await?;
        let mut resp = self
            .bao_http
            .get(&url)
            .header("X-Vault-Token", tok.as_str())
            .send()
            .await?;
        if resp.status() == StatusCode::FORBIDDEN && self.config.static_token.is_none() {
            tok = self.acquire_client_token(true).await?;
            resp = self
                .bao_http
                .get(&url)
                .header("X-Vault-Token", tok.as_str())
                .send()
                .await?;
        }
        let status = resp.status();
        let val: Value = resp.json().await.unwrap_or(Value::Null);
        Ok((status, val))
    }

    /// Lists available secrets and non-secret KV metadata within `allowed_prefixes`.
    pub async fn list_secrets(
        &self,
        allowed_prefixes: &[String],
        filter_prefix: Option<&str>,
    ) -> Result<Vec<SecretCatalogEntry>> {
        const MAX_DEPTH: usize = 4;
        const MAX_ENTRIES: usize = 100;

        let roots = resolve_catalog_roots(allowed_prefixes, filter_prefix)?;
        let mut queue: VecDeque<(String, String, bool, usize)> = VecDeque::new();
        for (data_dir, meta_dir, is_kv2) in roots {
            queue.push_back((data_dir, meta_dir, is_kv2, 0));
        }

        let mut visited_dirs: HashSet<String> = HashSet::new();
        let mut entries: HashMap<String, SecretCatalogEntry> = HashMap::new();

        while let Some((data_dir, meta_dir, is_kv2, depth)) = queue.pop_front() {
            if !visited_dirs.insert(meta_dir.clone()) {
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                break;
            }

            let list_path = format!("{meta_dir}?list=true");
            let (status, val) = self.get_bao_raw(&list_path).await?;
            if status == StatusCode::NOT_FOUND {
                if depth == 0 && is_kv2 {
                    let exact_meta = meta_dir.trim_end_matches('/');
                    let exact_data = data_dir.trim_end_matches('/');
                    if !exact_meta.is_empty()
                        && path_allowed(exact_data, allowed_prefixes)
                        && let Ok((ms, mval)) = self.get_bao_raw(exact_meta).await
                        && ms.is_success()
                    {
                        entries.insert(
                            exact_data.to_owned(),
                            extract_catalog_entry(exact_data, &mval),
                        );
                    }
                }
                continue;
            }
            if !status.is_success() {
                bail!("OpenBao LIST {meta_dir} failed ({status}): {val}");
            }

            let Some(keys) = val["data"]["keys"].as_array() else {
                continue;
            };
            for key_val in keys {
                let Some(key) = key_val.as_str() else {
                    continue;
                };
                if key.ends_with('/') {
                    if depth < MAX_DEPTH {
                        queue.push_back((
                            format!("{data_dir}{key}"),
                            format!("{meta_dir}{key}"),
                            is_kv2,
                            depth + 1,
                        ));
                    }
                    continue;
                }

                let data_path = format!("{data_dir}{key}");
                if !path_allowed(&data_path, allowed_prefixes) {
                    continue;
                }
                let entry = if is_kv2
                    && let Ok((ms, mval)) = self.get_bao_raw(&format!("{meta_dir}{key}")).await
                    && ms.is_success()
                {
                    extract_catalog_entry(&data_path, &mval)
                } else {
                    SecretCatalogEntry {
                        path: data_path.clone(),
                        current_version: None,
                        custom_metadata: Value::Null,
                    }
                };
                entries.insert(data_path, entry);
                if entries.len() >= MAX_ENTRIES {
                    break;
                }
            }
        }

        let mut list: Vec<SecretCatalogEntry> = entries.into_values().collect();
        list.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(list)
    }

    /// Checkout a secret from OpenBao, supporting both immediate reads and `control_group`
    /// wrapped responses (holding the single-use `wrapping_token` strictly in RAM until
    /// `POST /v1/sys/control-group/request` reports `approved: true`, then unwrapping once).
    pub async fn checkout_secret(
        &self,
        path: &str,
        caller_context: Option<CheckoutCallerMeta>,
    ) -> Result<Value> {
        let (status, val) = self.get_bao_raw(path).await?;
        if !status.is_success() {
            bail!("OpenBao GET {path} failed ({status}): {val}");
        }

        let Some(wrap_info) = val.get("wrap_info").filter(|w| !w.is_null()) else {
            return Ok(val.get("data").cloned().unwrap_or(val));
        };

        let wrapping_token = Zeroizing::new(
            wrap_info["token"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| anyhow!("OpenBao wrap_info missing token"))?
                .to_owned(),
        );
        let accessor = wrap_info["accessor"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("OpenBao wrap_info missing accessor"))?
            .to_owned();

        if let (Some(gate_url), Some(meta)) = (&self.config.gate_context_url, caller_context) {
            let ctx_payload = CheckoutContextPayload {
                accessor: accessor.clone(),
                caller_id: meta.caller_id,
                caller_spiffe_id: None,
                path: path.to_owned(),
                reason: meta.reason,
                argv: meta.argv,
            };
            let _ = self
                .gate_http
                .post(format!("{gate_url}/gate/v1/context"))
                .json(&ctx_payload)
                .send()
                .await;
        }

        let deadline = tokio::time::Instant::now() + self.config.approval_timeout;
        loop {
            let (cg_status, cg_val) = self
                .post_with_auth("sys/control-group/request", json!({ "accessor": accessor }))
                .await?;
            if cg_status.is_success() {
                if cg_val["data"]["approved"].as_bool() == Some(true) {
                    break;
                }
            } else if cg_status == StatusCode::BAD_REQUEST || cg_status == StatusCode::NOT_FOUND {
                let err_txt = cg_val.to_string();
                bail!("OpenBao credential request denied or expired ({cg_status}): {err_txt}");
            }

            if tokio::time::Instant::now() >= deadline {
                bail!("Timed out waiting for OpenBao control-group approval (accessor={accessor})");
            }
            tokio::time::sleep(self.config.poll_interval).await;
        }

        let unwrap_resp = self
            .bao_http
            .post(format!("{}/v1/sys/wrapping/unwrap", self.config.url))
            .header("X-Vault-Token", wrapping_token.as_str())
            .json(&json!({}))
            .send()
            .await
            .context("POST /v1/sys/wrapping/unwrap")?;
        if !unwrap_resp.status().is_success() {
            let st = unwrap_resp.status();
            let txt = unwrap_resp.text().await.unwrap_or_default();
            bail!("OpenBao wrapping unwrap failed ({st}): {txt}");
        }
        let unwrapped: Value = unwrap_resp.json().await?;
        Ok(unwrapped.get("data").cloned().unwrap_or(unwrapped))
    }

    pub async fn inspect_control_group(&self, accessor: &str) -> Result<Value> {
        let (status, val) = self
            .post_with_auth("sys/control-group/request", json!({ "accessor": accessor }))
            .await?;
        if !status.is_success() {
            bail!("sys/control-group/request failed ({status}): {val}");
        }
        Ok(val)
    }

    pub async fn authorize_control_group(&self, accessor: &str) -> Result<Value> {
        let (status, val) = self
            .post_with_auth(
                "sys/control-group/authorize",
                json!({ "accessor": accessor }),
            )
            .await?;
        if !status.is_success() {
            bail!("sys/control-group/authorize failed ({status}): {val}");
        }
        Ok(val)
    }

    pub async fn revoke_accessor(&self, accessor: &str) -> Result<()> {
        let (status, val) = self
            .post_with_auth("auth/token/revoke-accessor", json!({ "accessor": accessor }))
            .await?;
        if !status.is_success() {
            bail!("auth/token/revoke-accessor failed ({status}): {val}");
        }
        Ok(())
    }
}

/// Runtime execution settings for `BaoMcpService` (`bao_exec` sandbox & subprocess timeout).
#[derive(Debug, Clone)]
pub struct BaoExecConfig {
    pub default_cwd: PathBuf,
    pub bwrap_bin: Option<String>,
    pub sandbox_mask_paths: Vec<PathBuf>,
    pub command_timeout: Duration,
}

impl Default for BaoExecConfig {
    fn default() -> Self {
        Self {
            default_cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            bwrap_bin: None,
            sandbox_mask_paths: Vec::new(),
            command_timeout: Duration::from_secs(120),
        }
    }
}

/// Optional per-request caller identifier carried in URL query parameters (`POST /mcp?caller_id=...`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct McpCallerQuery {
    #[serde(default)]
    pub caller_id: Option<String>,
}

/// Configuration for the standalone OpenBao + SPIFFE Streamable HTTP MCP daemon (`BaoMcpService`).
#[derive(Clone)]
pub struct BaoMcpConfig {
    pub client: Arc<OpenBaoClient>,
    pub allowed_prefixes: Vec<String>,
    pub exec_cfg: BaoExecConfig,
    pub auth_token: Option<Zeroizing<String>>,
    pub caller_id: Option<String>,
}

#[derive(Clone)]
struct BaoMcpState {
    client: Arc<OpenBaoClient>,
    default_caller_id: Option<String>,
    auth_token: Option<Zeroizing<String>>,
    allowed_prefixes: Vec<String>,
    exec_cfg: Arc<BaoExecConfig>,
}

fn non_empty_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

impl BaoMcpState {
    fn build_caller_meta(
        &self,
        caller_q: &McpCallerQuery,
        reason: String,
        argv: Option<Vec<String>>,
    ) -> CheckoutCallerMeta {
        CheckoutCallerMeta {
            caller_id: non_empty_opt(caller_q.caller_id.as_deref())
                .or_else(|| self.default_caller_id.clone()),
            reason,
            argv,
        }
    }

    fn authorize_bearer(&self, headers: &HeaderMap) -> std::result::Result<(), StatusCode> {
        let Some(expected) = &self.auth_token else {
            return Ok(());
        };
        let auth = headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let bearer = auth.strip_prefix("Bearer ").unwrap_or("");
        if !constant_time_eq(bearer.as_bytes(), expected.as_bytes()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(())
    }

    fn authorize_cap(&self, cap: &str) -> std::result::Result<(), StatusCode> {
        let Some(expected) = &self.auth_token else {
            return Err(StatusCode::UNAUTHORIZED);
        };
        if !constant_time_eq(cap.as_bytes(), expected.as_bytes()) {
            return Err(StatusCode::UNAUTHORIZED);
        }
        Ok(())
    }
}

#[derive(Deserialize)]
struct BaoExecRequest {
    argv: Vec<String>,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    env_secrets: HashMap<String, String>,
    #[serde(default)]
    file_secrets: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
}

fn clean_openbao_path(path: &str) -> Option<String> {
    let trimmed = path.trim().trim_start_matches('/').trim_start_matches("v1/");
    if trimmed.is_empty()
        || trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return None;
    }
    Some(trimmed.to_owned())
}

fn path_allowed(path: &str, allowed_prefixes: &[String]) -> bool {
    let Some(trimmed) = clean_openbao_path(path) else {
        return false;
    };
    if allowed_prefixes.is_empty() {
        return false;
    }
    allowed_prefixes
        .iter()
        .any(|prefix| trimmed.starts_with(prefix.trim().trim_start_matches('/')))
}

fn ensure_trailing_slash(s: &str) -> String {
    let t = s.trim_end_matches('/');
    if t.is_empty() {
        String::new()
    } else {
        format!("{t}/")
    }
}

fn to_kv_dirs(data_prefix: &str) -> (String, String, bool) {
    let clean = data_prefix.trim_matches('/');
    if let Some((mount, rest)) = clean.split_once('/') {
        if rest == "data" {
            return (format!("{mount}/data/"), format!("{mount}/metadata/"), true);
        }
        if let Some(sub) = rest.strip_prefix("data/") {
            let sub_clean = sub.trim_matches('/');
            return if sub_clean.is_empty() {
                (format!("{mount}/data/"), format!("{mount}/metadata/"), true)
            } else {
                (
                    format!("{mount}/data/{sub_clean}/"),
                    format!("{mount}/metadata/{sub_clean}/"),
                    true,
                )
            };
        }
    }
    let dir = ensure_trailing_slash(clean);
    (dir.clone(), dir, false)
}

fn normalize_filter_to_data(raw: &str) -> Option<String> {
    let clean = clean_openbao_path(raw)?;
    if let Some((mount, rest)) = clean.split_once('/') {
        if rest == "metadata" {
            return Some(format!("{mount}/data"));
        }
        if let Some(sub) = rest.strip_prefix("metadata/") {
            return Some(format!("{mount}/data/{sub}"));
        }
    }
    Some(clean)
}

fn resolve_catalog_roots(
    allowed_prefixes: &[String],
    filter_prefix: Option<&str>,
) -> Result<Vec<(String, String, bool)>> {
    let mut allowed_norm: Vec<String> = Vec::new();
    for raw in allowed_prefixes {
        if let Some(c) = clean_openbao_path(raw) {
            allowed_norm.push(c);
        }
    }
    anyhow::ensure!(
        !allowed_norm.is_empty(),
        "No valid allowed OpenBao prefixes configured for this worker"
    );

    let mut chosen: Vec<String> = Vec::new();
    match filter_prefix.map(str::trim).filter(|s| !s.is_empty()) {
        None => chosen = allowed_norm,
        Some(raw_fp) => {
            let fp = normalize_filter_to_data(raw_fp)
                .ok_or_else(|| anyhow!("Invalid OpenBao prefix '{raw_fp}'"))?;
            let fp_dir = ensure_trailing_slash(&fp);
            for allow in &allowed_norm {
                let allow_dir = ensure_trailing_slash(allow);
                if fp == *allow || fp_dir.starts_with(&allow_dir) {
                    chosen.push(fp.clone());
                } else if allow_dir.starts_with(&fp_dir) {
                    chosen.push(allow.clone());
                }
            }
            anyhow::ensure!(
                !chosen.is_empty(),
                "Prefix '{raw_fp}' is outside this worker's allowed prefixes"
            );
        }
    }

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in chosen {
        let (data_dir, meta_dir, is_kv2) = to_kv_dirs(&item);
        if seen.insert(meta_dir.clone()) {
            out.push((data_dir, meta_dir, is_kv2));
        }
    }
    Ok(out)
}

fn extract_catalog_entry(data_path: &str, meta_val: &Value) -> SecretCatalogEntry {
    let data = &meta_val["data"];
    let current_version = data["current_version"].as_u64();
    let custom_metadata = match data.get("custom_metadata") {
        Some(Value::Object(map)) if !map.is_empty() => Value::Object(map.clone()),
        _ => Value::Null,
    };
    SecretCatalogEntry {
        path: data_path.to_owned(),
        current_version,
        custom_metadata,
    }
}

fn parse_secret_ref(spec: &str) -> Result<(&str, Option<&str>)> {
    let trimmed = spec.trim();
    anyhow::ensure!(!trimmed.is_empty(), "Empty secret reference");
    if let Some((path, field)) = trimmed.split_once('#') {
        let path = path.trim();
        let field = field.trim();
        anyhow::ensure!(!path.is_empty(), "Secret reference '{spec}' missing path");
        anyhow::ensure!(
            !field.is_empty(),
            "Secret reference '{spec}' has empty '#field'"
        );
        Ok((path, Some(field)))
    } else {
        Ok((trimmed, None))
    }
}

fn validate_exec_env_key(key: &str) -> Result<()> {
    anyhow::ensure!(!key.is_empty(), "Environment variable name cannot be empty");
    let mut chars = key.chars();
    let first = chars.next().unwrap();
    anyhow::ensure!(
        first.is_ascii_alphabetic() || first == '_',
        "Invalid environment variable name '{key}'"
    );
    anyhow::ensure!(
        chars.all(|c| c.is_ascii_alphanumeric() || c == '_'),
        "Invalid environment variable name '{key}'"
    );
    anyhow::ensure!(
        !is_sensitive_sandbox_env(key),
        "Refusing to overwrite protected variable '{key}'"
    );
    let upper = key.to_ascii_uppercase();
    anyhow::ensure!(
        !upper.starts_with("LD_")
            && !upper.starts_with("DYLD_")
            && !matches!(
                upper.as_str(),
                "PATH" | "HOME" | "IFS" | "ENV" | "BASH_ENV" | "CDPATH" | "GLOBIGNORE"
            ),
        "Refusing to override loader/shell control variable '{key}'"
    );
    Ok(())
}

fn scalar_json_to_secret(val: &Value, name_hint: &str) -> Result<Zeroizing<String>> {
    match val {
        Value::String(s) => Ok(Zeroizing::new(s.clone())),
        Value::Number(n) => Ok(Zeroizing::new(n.to_string())),
        Value::Bool(b) => Ok(Zeroizing::new(b.to_string())),
        _ => bail!("Secret field '{name_hint}' must be a scalar string, number, or bool"),
    }
}

fn extract_secret_value(payload: &Value, field: Option<&str>) -> Result<Zeroizing<String>> {
    let target = payload
        .get("data")
        .filter(|v| v.is_object())
        .unwrap_or(payload);
    match (field, target) {
        (Some(f), Value::Object(map)) => {
            let val = map
                .get(f)
                .ok_or_else(|| anyhow!("Secret payload missing field '{f}'"))?;
            scalar_json_to_secret(val, f)
        }
        (None, Value::Object(map)) => {
            if map.len() == 1 {
                let (k, v) = map.iter().next().unwrap();
                scalar_json_to_secret(v, k)
            } else {
                let mut keys: Vec<&str> = map.keys().map(String::as_str).collect();
                keys.sort_unstable();
                bail!(
                    "Secret has multiple fields ({}); specify 'path#field'",
                    keys.join(", ")
                );
            }
        }
        (_, Value::String(s)) => Ok(Zeroizing::new(s.clone())),
        _ => bail!("Unsupported OpenBao secret payload shape"),
    }
}

struct EphemeralSecretDir {
    dir: PathBuf,
    files: Vec<PathBuf>,
}

impl EphemeralSecretDir {
    fn create() -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("chobits-bao-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        Ok(Self {
            dir,
            files: Vec::new(),
        })
    }

    fn write_secret_file(&mut self, env_key: &str, value: &str) -> Result<PathBuf> {
        let path = self.dir.join(format!("{env_key}.secret"));
        std::fs::write(&path, value.as_bytes())?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o400))?;
        self.files.push(path.clone());
        Ok(path)
    }

    fn path(&self) -> &FsPath {
        &self.dir
    }
}

impl Drop for EphemeralSecretDir {
    fn drop(&mut self) {
        for file in &self.files {
            if let Ok(meta) = std::fs::metadata(file) {
                let _ = std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o600));
                let len = meta.len().min(4 * 1024 * 1024) as usize;
                let mut zeros = vec![0u8; len];
                let _ = std::fs::write(file, &zeros);
                zeros.zeroize();
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn redact_secret_output(bytes: &[u8], secrets: &[Zeroizing<String>]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    let mut needles: Vec<(Zeroizing<String>, &'static str)> = Vec::new();
    for sec in secrets {
        for candidate in [sec.as_str(), sec.trim()] {
            if candidate.len() >= 4 {
                needles.push((Zeroizing::new(candidate.to_owned()), "[REDACTED]"));
                let b64_std = base64::engine::general_purpose::STANDARD.encode(candidate.as_bytes());
                if b64_std.len() >= 4 {
                    needles.push((Zeroizing::new(b64_std), "[REDACTED_B64]"));
                }
                let b64_url =
                    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(candidate.as_bytes());
                if b64_url.len() >= 4 {
                    needles.push((Zeroizing::new(b64_url), "[REDACTED_B64]"));
                }
            }
        }
    }
    needles.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
    needles.dedup_by(|a, b| a.0 == b.0);
    for (needle, repl) in &needles {
        if text.contains(needle.as_str()) {
            text = text.replace(needle.as_str(), repl);
        }
    }

    const MAX_OUT_BYTES: usize = 256 * 1024;
    if text.len() > MAX_OUT_BYTES {
        let mut end = MAX_OUT_BYTES;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
        text.push_str("\n...[truncated]");
    }
    text
}

async fn run_bao_exec(
    st: &BaoMcpState,
    caller_q: &McpCallerQuery,
    req: BaoExecRequest,
) -> Result<Value> {
    anyhow::ensure!(
        !req.argv.is_empty() && !req.argv[0].trim().is_empty(),
        "argv must be a non-empty list starting with an executable"
    );
    let reason = if req.reason.trim().is_empty() {
        "Requested by sandboxed bao_exec tool".to_owned()
    } else {
        req.reason.trim().to_owned()
    };

    let mut env_refs: Vec<(String, String, Option<String>)> =
        Vec::with_capacity(req.env_secrets.len());
    let mut file_refs: Vec<(String, String, Option<String>)> =
        Vec::with_capacity(req.file_secrets.len());
    let mut seen_keys: HashSet<String> = HashSet::new();
    let mut unique_paths: Vec<String> = Vec::new();
    let mut seen_paths: HashSet<String> = HashSet::new();

    for (dst_vec, src_map) in [
        (&mut env_refs, &req.env_secrets),
        (&mut file_refs, &req.file_secrets),
    ] {
        for (key, spec) in src_map {
            validate_exec_env_key(key)?;
            anyhow::ensure!(
                seen_keys.insert(key.clone()),
                "Duplicate variable '{key}' across env_secrets and file_secrets"
            );
            let (raw_path, field) = parse_secret_ref(spec)?;
            let clean_path = clean_openbao_path(raw_path)
                .ok_or_else(|| anyhow!("Invalid OpenBao secret path '{raw_path}'"))?;
            anyhow::ensure!(
                path_allowed(&clean_path, &st.allowed_prefixes),
                "Secret path '{clean_path}' is outside this worker's allowed prefixes"
            );
            if seen_paths.insert(clean_path.clone()) {
                unique_paths.push(clean_path.clone());
            }
            dst_vec.push((key.clone(), clean_path, field.map(str::to_owned)));
        }
    }

    let mut fetched_payloads: HashMap<String, Value> = HashMap::new();
    for path in unique_paths {
        let val = st
            .client
            .checkout_secret(
                &path,
                Some(st.build_caller_meta(caller_q, reason.clone(), Some(req.argv.clone()))),
            )
            .await?;
        fetched_payloads.insert(path, val);
    }

    let mut all_secret_values: Vec<Zeroizing<String>> = Vec::new();
    let mut resolved_env: Vec<(String, Zeroizing<String>)> = Vec::with_capacity(env_refs.len());
    for (key, path, field) in env_refs {
        let payload = &fetched_payloads[&path];
        let val = extract_secret_value(payload, field.as_deref())?;
        all_secret_values.push(val.clone());
        resolved_env.push((key, val));
    }

    let mut secret_dir: Option<EphemeralSecretDir> = if !file_refs.is_empty() {
        Some(EphemeralSecretDir::create()?)
    } else {
        None
    };
    let mut resolved_file_env: Vec<(String, PathBuf)> = Vec::with_capacity(file_refs.len());
    if let Some(dir) = secret_dir.as_mut() {
        for (key, path, field) in file_refs {
            let payload = &fetched_payloads[&path];
            let val = extract_secret_value(payload, field.as_deref())?;
            let fpath = dir.write_secret_file(&key, val.as_str())?;
            all_secret_values.push(val);
            resolved_file_env.push((key, fpath));
        }
    }

    let cwd = match req.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(c) => {
            let p = FsPath::new(c);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                st.exec_cfg.default_cwd.join(p)
            }
        }
        None => st.exec_cfg.default_cwd.clone(),
    };
    anyhow::ensure!(cwd.is_dir(), "Working directory {} does not exist", cwd.display());

    let mut cmd = if let Some(bwrap) = &st.exec_cfg.bwrap_bin {
        let mut c = Command::new(bwrap);
        c.args(["--bind", "/", "/", "--dev", "/dev", "--proc", "/proc"]);
        for mask in &st.exec_cfg.sandbox_mask_paths {
            if mask.exists() {
                c.arg("--tmpfs").arg(mask);
            }
        }
        if let Some(dir) = &secret_dir {
            c.arg("--ro-bind").arg(dir.path()).arg(dir.path());
        }
        c.arg("--die-with-parent").arg("--");
        c.args(&req.argv);
        c
    } else {
        let mut c = Command::new(&req.argv[0]);
        c.args(&req.argv[1..]);
        c
    };

    cmd.current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    scrub_sensitive_child_env(&mut cmd);
    for (k, v) in &resolved_env {
        cmd.env(k, v.as_str());
    }
    for (k, p) in &resolved_file_env {
        cmd.env(k, p);
    }

    let child = cmd
        .spawn()
        .with_context(|| format!("Spawning command '{}'", req.argv[0]))?;
    let output_res = tokio::time::timeout(st.exec_cfg.command_timeout, child.wait_with_output())
        .await
        .with_context(|| {
            format!(
                "Command '{}' timed out after {}s",
                req.argv[0],
                st.exec_cfg.command_timeout.as_secs()
            )
        })?
        .context("Waiting for bao_exec subprocess output")?;
    drop(secret_dir);

    let stdout = redact_secret_output(&output_res.stdout, &all_secret_values);
    let stderr = redact_secret_output(&output_res.stderr, &all_secret_values);
    Ok(json!({
        "exit_code": output_res.status.code(),
        "success": output_res.status.success(),
        "stdout": stdout,
        "stderr": stderr,
    }))
}

fn mcp_tools_schema() -> Value {
    json!({
        "tools": [
            {
                "name": "bao_list",
                "description": "List available OpenBao secret paths and non-secret metadata within this worker's allowed prefixes.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "prefix": {
                            "type": "string",
                            "description": "Optional OpenBao prefix filter (for example 'secret/data/prod/')."
                        }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "bao_exec",
                "description": "Run a subprocess with OpenBao secrets injected into environment variables ('ENV -> path#field') or read-only mode-0400 files ('ENV -> path#field') outside the LLM context. Raw secret values are redacted from stdout/stderr.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "argv": {
                            "type": "array",
                            "items": { "type": "string" },
                            "minItems": 1,
                            "description": "Executable and arguments to run."
                        },
                        "reason": {
                            "type": "string",
                            "description": "Human-readable reason displayed to reviewers if OpenBao control-group approval is required."
                        },
                        "env_secrets": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Mapping of child env var name -> OpenBao secret reference 'secret/data/...#field'."
                        },
                        "file_secrets": {
                            "type": "object",
                            "additionalProperties": { "type": "string" },
                            "description": "Mapping of child env var name (receiving temp mode-0400 file path) -> 'secret/data/...#field'."
                        },
                        "cwd": {
                            "type": "string",
                            "description": "Optional working directory (relative to worker working directory or absolute)."
                        }
                    },
                    "required": ["argv", "reason"],
                    "additionalProperties": false
                }
            }
        ]
    })
}

async fn handle_mcp_tool_call(
    st: &BaoMcpState,
    caller_q: &McpCallerQuery,
    params: &Value,
) -> Value {
    let tool_name = params["name"].as_str().unwrap_or("");
    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
    let outcome: Result<Value> = match tool_name {
        "bao_list" => {
            let prefix = args
                .get("prefix")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            st.client
                .list_secrets(&st.allowed_prefixes, prefix)
                .await
                .map(|entries| json!({ "entries": entries }))
        }
        "bao_exec" => match serde_json::from_value::<BaoExecRequest>(args) {
            Ok(exec_req) => run_bao_exec(st, caller_q, exec_req).await,
            Err(err) => Err(anyhow!("Invalid bao_exec arguments: {err}")),
        },
        other => Err(anyhow!("Unknown MCP tool '{other}'")),
    };

    match outcome {
        Ok(val) => json!({
            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&val).unwrap_or_else(|_| val.to_string()) }],
            "structuredContent": val,
            "isError": false,
        }),
        Err(err) => json!({
            "content": [{ "type": "text", "text": format!("{err:#}") }],
            "isError": true,
        }),
    }
}

async fn process_mcp_post(
    st: &BaoMcpState,
    caller_q: &McpCallerQuery,
    msg: Value,
) -> std::result::Result<Json<Value>, StatusCode> {
    let Some(id) = msg.get("id").cloned().filter(|v| !v.is_null()) else {
        return Err(StatusCode::ACCEPTED);
    };
    let method = msg["method"].as_str().unwrap_or("");
    let params = msg.get("params").unwrap_or(&Value::Null);

    let body = match method {
        "initialize" => {
            let proto = params["protocolVersion"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("2025-06-18");
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": proto,
                    "capabilities": { "tools": {} },
                    "serverInfo": {
                        "name": "chobits-bao",
                        "version": env!("CARGO_PKG_VERSION"),
                    },
                    "instructions": "Use bao_list to discover permitted OpenBao secret paths and metadata, and bao_exec to execute commands with secret env vars or temp files without revealing raw secrets."
                }
            })
        }
        "ping" | "resources/list" | "resources/templates/list" | "prompts/list" => {
            let result = match method {
                "resources/list" => json!({ "resources": [] }),
                "resources/templates/list" => json!({ "resourceTemplates": [] }),
                "prompts/list" => json!({ "prompts": [] }),
                _ => json!({}),
            };
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        "tools/list" => {
            json!({ "jsonrpc": "2.0", "id": id, "result": mcp_tools_schema() })
        }
        "tools/call" => {
            let result = handle_mcp_tool_call(st, caller_q, params).await;
            json!({ "jsonrpc": "2.0", "id": id, "result": result })
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": -32601, "message": format!("Method not found: {method}") }
        }),
    };
    Ok(Json(body))
}

async fn mcp_cap_post_handler(
    State(st): State<BaoMcpState>,
    Path(cap): Path<String>,
    Query(caller_q): Query<McpCallerQuery>,
    Json(msg): Json<Value>,
) -> std::result::Result<Json<Value>, StatusCode> {
    st.authorize_cap(&cap)?;
    process_mcp_post(&st, &caller_q, msg).await
}

async fn mcp_bearer_post_handler(
    State(st): State<BaoMcpState>,
    headers: HeaderMap,
    Query(caller_q): Query<McpCallerQuery>,
    Json(msg): Json<Value>,
) -> std::result::Result<Json<Value>, StatusCode> {
    st.authorize_bearer(&headers)?;
    process_mcp_post(&st, &caller_q, msg).await
}

async fn mcp_get_not_allowed() -> StatusCode {
    StatusCode::METHOD_NOT_ALLOWED
}

async fn mcp_delete_ok() -> StatusCode {
    StatusCode::OK
}

/// Standalone OpenBao + SPIFFE Streamable HTTP MCP service (`bao_list`, `bao_exec`).
#[derive(Clone)]
pub struct BaoMcpService {
    state: BaoMcpState,
}

impl BaoMcpService {
    pub fn from_settings(settings: McpSettings, transport: &SpiffeTransport) -> Result<Self> {
        Ok(Self::new(BaoMcpConfig {
            client: Arc::new(OpenBaoClient::new(settings.client, transport)?),
            allowed_prefixes: settings.allowed_prefixes,
            exec_cfg: settings.exec_cfg,
            auth_token: settings.auth_token,
            caller_id: settings.caller_id,
        }))
    }

    pub fn new(cfg: BaoMcpConfig) -> Self {
        Self {
            state: BaoMcpState {
                client: cfg.client,
                default_caller_id: non_empty_opt(cfg.caller_id.as_deref()),
                auth_token: cfg.auth_token,
                allowed_prefixes: cfg.allowed_prefixes,
                exec_cfg: Arc::new(cfg.exec_cfg),
            },
        }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route(
                "/mcp/{cap}",
                post(mcp_cap_post_handler)
                    .get(mcp_get_not_allowed)
                    .delete(mcp_delete_ok),
            )
            .route(
                "/mcp",
                post(mcp_bearer_post_handler)
                    .get(mcp_get_not_allowed)
                    .delete(mcp_delete_ok),
            )
            .with_state(self.state)
    }
}

/// Configuration for `chobits-bao-gate` (OpenBao Audit Webhook -> IM approval bridge).
#[derive(Clone)]
pub struct BaoGateConfig {
    pub bao_client: Arc<OpenBaoClient>,
    pub im_webhook_url: Option<String>,
    pub public_base_url: String,
    pub decision_token: Option<Zeroizing<String>>,
    pub audit_token: Option<Zeroizing<String>>,
    pub context_grace: Duration,
    pub spiffe_trust_domains: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingGateRecord {
    pub accessor: String,
    pub status: String,
    pub request_path: String,
    pub request_operation: String,
    pub request_entity: Value,
    pub context: Option<CheckoutContextPayload>,
    pub created_at: DateTime<Utc>,
    pub decided_at: Option<DateTime<Utc>>,
    pub decided_by: Option<String>,
}

#[derive(Clone)]
pub struct BaoGateService {
    cfg: Arc<BaoGateConfig>,
    im_http: reqwest::Client,
    inner: Arc<Mutex<BaoGateState>>,
}

#[derive(Default)]
struct BaoGateState {
    contexts: HashMap<String, CheckoutContextPayload>,
    records: HashMap<String, PendingGateRecord>,
    in_flight: HashSet<String>,
    notified: HashSet<String>,
}

#[derive(Deserialize)]
pub struct GateDecisionBody {
    pub action: String,
    #[serde(default)]
    pub approver: Option<String>,
}

impl BaoGateService {
    pub fn from_settings(
        settings: GateSettings,
        local: std::net::SocketAddr,
        transport: &SpiffeTransport,
    ) -> Result<Self> {
        let tls = transport.svid.is_some() && !settings.plaintext;
        let scheme = if tls { "https" } else { "http" };
        let domains = if tls {
            transport.domains.clone()
        } else {
            Vec::new()
        };
        Self::new(BaoGateConfig {
            bao_client: Arc::new(OpenBaoClient::new(settings.client, transport)?),
            im_webhook_url: settings.im_webhook_url,
            public_base_url: settings
                .public_url
                .unwrap_or_else(|| format!("{scheme}://{local}")),
            decision_token: settings.decision_token,
            audit_token: settings.audit_token,
            context_grace: Duration::from_secs(2),
            spiffe_trust_domains: domains,
        })
    }

    pub fn new(config: BaoGateConfig) -> Result<Self> {
        let im_http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self {
            cfg: Arc::new(config),
            im_http,
            inner: Arc::new(Mutex::new(BaoGateState::default())),
        })
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/bao/audit", post(handle_bao_audit))
            .route("/gate/v1/context", post(handle_gate_context))
            .route("/gate/v1/requests", get(handle_list_requests))
            .route("/gate/v1/requests/{accessor}", get(handle_get_request))
            .route(
                "/gate/v1/requests/{accessor}/decision",
                post(handle_gate_decision),
            )
            .with_state(self)
    }

    /// Loopback-only HTTP audit sink router (OpenBao's built-in HTTP audit backend uses
    /// Go's default HTTP client, so loopback HTTP stays cleanly isolated from the SPIFFE port).
    pub fn audit_router(self) -> Router {
        Router::new()
            .route("/bao/audit", post(handle_bao_audit))
            .with_state(self)
    }

    fn check_decision_auth(&self, headers: &HeaderMap) -> std::result::Result<(), StatusCode> {
        if let Some(expected) = &self.cfg.decision_token {
            let auth = headers
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            let tok = auth.strip_prefix("Bearer ").unwrap_or("");
            if !constant_time_eq(tok.as_bytes(), expected.as_bytes()) {
                return Err(StatusCode::UNAUTHORIZED);
            }
        }
        Ok(())
    }

    /// Inspect a control-group wrapping accessor directly via OpenBao (`/v1/sys/control-group/request`)
    /// so request_entity and request_path come authoritatively from OpenBao (unforgeable by workers),
    /// then dispatch an IM notification card at most once per accessor.
    async fn inspect_and_notify(&self, accessor: String, wait_for_context: bool) {
        {
            let mut st = self.inner.lock().await;
            if st.notified.contains(&accessor) || !st.in_flight.insert(accessor.clone()) {
                return;
            }
        }

        if wait_for_context && !self.cfg.context_grace.is_zero() {
            let deadline = tokio::time::Instant::now() + self.cfg.context_grace;
            while tokio::time::Instant::now() < deadline {
                if self.inner.lock().await.contexts.contains_key(&accessor) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }

        let res = self.cfg.bao_client.inspect_control_group(&accessor).await;
        let Ok(cg_val) = res else {
            self.inner.lock().await.in_flight.remove(&accessor);
            return;
        };
        let data = &cg_val["data"];
        if data["approved"].as_bool() == Some(true) {
            let mut st = self.inner.lock().await;
            st.in_flight.remove(&accessor);
            st.notified.insert(accessor);
            return;
        }

        let context = self.inner.lock().await.contexts.get(&accessor).cloned();
        let record = PendingGateRecord {
            accessor: accessor.clone(),
            status: "pending".into(),
            request_path: data["request_path"].as_str().unwrap_or_default().to_owned(),
            request_operation: data["request_operation"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            request_entity: data["request_entity"].clone(),
            context: context.clone(),
            created_at: Utc::now(),
            decided_at: None,
            decided_by: None,
        };

        let should_notify = {
            let mut st = self.inner.lock().await;
            st.in_flight.remove(&accessor);
            st.records.entry(accessor.clone()).or_insert_with(|| record.clone());
            st.notified.insert(accessor.clone())
        };

        if should_notify && let Some(webhook) = &self.cfg.im_webhook_url {
            let entity_name = record
                .request_entity
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let reason_line = context
                .as_ref()
                .map(|c| {
                    let mut details = Vec::new();
                    if let Some(caller) = &c.caller_id {
                        details.push(format!("caller={caller}"));
                    }
                    if let Some(spiffe) = &c.caller_spiffe_id {
                        details.push(format!("spiffe={spiffe}"));
                    }
                    details.push(format!("reason={}", c.reason));
                    if let Some(argv) = c.argv.as_ref().filter(|a| !a.is_empty()) {
                        details.push(format!("argv={argv:?}"));
                    }
                    format!(" | {}", details.join(" "))
                })
                .unwrap_or_default();
            let base = self.cfg.public_base_url.trim_end_matches('/');
            let card = json!({
                "text": format!(
                    "OpenBao Control Group Approval Required: entity={} path={} op={}{}",
                    entity_name, record.request_path, record.request_operation, reason_line
                ),
                "accessor": accessor,
                "request_path": record.request_path,
                "request_operation": record.request_operation,
                "request_entity": record.request_entity,
                "context": context,
                "approve_url": format!("{base}/gate/v1/requests/{}/decision", record.accessor),
                "deny_url": format!("{base}/gate/v1/requests/{}/decision", record.accessor),
            });
            if let Err(err) = self.im_http.post(webhook).json(&card).send().await {
                tracing::warn!(error = %err.without_url(), "Failed to post IM webhook");
            }
        }
    }
}

async fn handle_bao_audit(
    State(svc): State<BaoGateService>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if let Some(expected) = &svc.cfg.audit_token {
        let presented = headers
            .get("x-bao-audit-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if !constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
            return StatusCode::UNAUTHORIZED;
        }
    }

    // OpenBao's `http` audit backend omits `Content-Type: application/json`, so parse
    // raw JSON/NDJSON bytes directly instead of using Axum's `Json` extractor.
    let stream = serde_json::Deserializer::from_slice(&body).into_iter::<Value>();
    for item in stream {
        let Ok(event) = item else {
            return StatusCode::BAD_REQUEST;
        };
        if event["type"].as_str() == Some("response")
            && let Some(accessor) = event["response"]["wrap_info"]["accessor"].as_str()
            && !accessor.is_empty()
            && !accessor.starts_with("hmac-sha256:")
        {
            let accessor = accessor.to_owned();
            let bg = svc.clone();
            // MUST return immediately so OpenBao's synchronous HTTP audit device never deadlocks.
            tokio::spawn(async move {
                bg.inspect_and_notify(accessor, true).await;
            });
        }
    }

    StatusCode::NO_CONTENT
}

async fn handle_gate_context(
    State(svc): State<BaoGateService>,
    peer: Option<axum::Extension<crate::spiffe::PeerSpiffeId>>,
    Json(mut payload): Json<CheckoutContextPayload>,
) -> StatusCode {
    if !svc.cfg.spiffe_trust_domains.is_empty() {
        let Some(peer_id) = peer else {
            return StatusCode::FORBIDDEN;
        };
        if !peer_id
            .0
            .0
            .is_bao_context_caller_in(&svc.cfg.spiffe_trust_domains)
        {
            return StatusCode::FORBIDDEN;
        }
        payload.caller_spiffe_id = Some(peer_id.0.0.as_str().to_owned());
    } else {
        payload.caller_spiffe_id = None;
    }
    let accessor = payload.accessor.clone();
    {
        let mut st = svc.inner.lock().await;
        st.contexts.insert(accessor.clone(), payload.clone());
        if let Some(rec) = st.records.get_mut(&accessor) {
            rec.context = Some(payload);
        }
    }
    let bg = svc.clone();
    tokio::spawn(async move {
        bg.inspect_and_notify(accessor, false).await;
    });
    StatusCode::ACCEPTED
}

async fn handle_list_requests(
    State(svc): State<BaoGateService>,
    headers: HeaderMap,
) -> std::result::Result<Json<Vec<PendingGateRecord>>, StatusCode> {
    svc.check_decision_auth(&headers)?;
    let st = svc.inner.lock().await;
    let mut items: Vec<_> = st.records.values().cloned().collect();
    items.sort_by_key(|r| r.created_at);
    Ok(Json(items))
}

async fn handle_get_request(
    State(svc): State<BaoGateService>,
    headers: HeaderMap,
    Path(accessor): Path<String>,
) -> std::result::Result<Json<PendingGateRecord>, StatusCode> {
    svc.check_decision_auth(&headers)?;
    let st = svc.inner.lock().await;
    st.records
        .get(&accessor)
        .cloned()
        .map(Json)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn handle_gate_decision(
    State(svc): State<BaoGateService>,
    headers: HeaderMap,
    Path(accessor): Path<String>,
    Json(body): Json<GateDecisionBody>,
) -> std::result::Result<Json<Value>, (StatusCode, Json<Value>)> {
    if svc.check_decision_auth(&headers).is_err() {
        return Err((
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Invalid gate decision token" })),
        ));
    }

    match body.action.as_str() {
        "approve" => {
            let bao_resp = svc
                .cfg
                .bao_client
                .authorize_control_group(&accessor)
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "error": format!("{e:#}") }))))?;
            let mut st = svc.inner.lock().await;
            if let Some(rec) = st.records.get_mut(&accessor) {
                rec.status = "approved".into();
                rec.decided_at = Some(Utc::now());
                rec.decided_by = body.approver.clone();
            }
            Ok(Json(json!({
                "accessor": accessor,
                "action": "approve",
                "approved": bao_resp["data"]["approved"],
            })))
        }
        "deny" => {
            svc.cfg
                .bao_client
                .revoke_accessor(&accessor)
                .await
                .map_err(|e| (StatusCode::BAD_GATEWAY, Json(json!({ "error": format!("{e:#}") }))))?;
            let mut st = svc.inner.lock().await;
            if let Some(rec) = st.records.get_mut(&accessor) {
                rec.status = "denied".into();
                rec.decided_at = Some(Utc::now());
                rec.decided_by = body.approver.clone();
            }
            Ok(Json(json!({
                "accessor": accessor,
                "action": "deny",
                "revoked": true,
            })))
        }
        other => Err((
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": format!("Unsupported gate action: {other}") })),
        )),
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::net::TcpListener;

    #[derive(Clone, Default)]
    struct MockOpenBao {
        inner: Arc<Mutex<MockBaoState>>,
        audit_target: Arc<Mutex<Option<String>>>,
    }

    #[derive(Default)]
    struct MockBaoState {
        wraps: HashMap<String, MockWrap>,
        accessor_to_token: HashMap<String, String>,
    }

    struct MockWrap {
        path: String,
        entity_name: String,
        approved: bool,
        consumed: AtomicBool,
        secret: Value,
    }

    struct MockHarness {
        gate_addr: std::net::SocketAddr,
        im_cards: Arc<Mutex<Vec<Value>>>,
        worker_bao_client: Arc<OpenBaoClient>,
        tasks: Vec<tokio::task::JoinHandle<()>>,
    }

    impl Drop for MockHarness {
        fn drop(&mut self) {
            for t in &self.tasks {
                t.abort();
            }
        }
    }

    async fn spawn_mock_harness() -> MockHarness {
        let mock_bao = MockOpenBao::default();
        let im_cards: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));

        let im_cards_srv = im_cards.clone();
        let im_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let im_addr = im_listener.local_addr().unwrap();
        let im_app = Router::new().route(
            "/webhook",
            post(move |Json(card): Json<Value>| {
                let cards = im_cards_srv.clone();
                async move {
                    cards.lock().await.push(card);
                    StatusCode::OK
                }
            }),
        );
        let im_task = tokio::spawn(async move {
            let _ = axum::serve(im_listener, im_app).await;
        });

        let bao_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bao_addr = bao_listener.local_addr().unwrap();
        let bao_app = Router::new()
            .route(
                "/v1/secret/metadata/prod/",
                get(|Query(q): Query<HashMap<String, String>>| async move {
                    if q.get("list").map(String::as_str) == Some("true") {
                        Json(json!({ "data": { "keys": ["token"] } })).into_response()
                    } else {
                        StatusCode::NOT_FOUND.into_response()
                    }
                }),
            )
            .route(
                "/v1/secret/metadata/prod/token",
                get(|| async {
                    Json(json!({
                        "data": {
                            "current_version": 1,
                            "custom_metadata": {
                                "description": "Production deploy token",
                                "field": "token"
                            }
                        }
                    }))
                }),
            )
            .route(
                "/v1/secret/data/prod/token",
                get({
                    let mb = mock_bao.clone();
                    move |headers: HeaderMap| {
                        let mb = mb.clone();
                        async move {
                            let caller = headers
                                .get("X-Vault-Token")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("unknown");
                            let wrap_tok = format!("hvs.wrap.{}", Uuid::new_v4());
                            let accessor = format!("acc-{}", Uuid::new_v4());
                            let mut st = mb.inner.lock().await;
                            st.accessor_to_token.insert(accessor.clone(), wrap_tok.clone());
                            st.wraps.insert(
                                wrap_tok.clone(),
                                MockWrap {
                                    path: "secret/data/prod/token".into(),
                                    entity_name: format!("entity-{caller}"),
                                    approved: false,
                                    consumed: AtomicBool::new(false),
                                    secret: json!({ "data": { "token": "secret-prod-val" } }),
                                },
                            );
                            drop(st);
                            if let Some(target) = mb.audit_target.lock().await.clone() {
                                let _ = reqwest::Client::new()
                                    .post(target)
                                    .json(&json!({
                                        "type": "response",
                                        "response": { "wrap_info": { "accessor": accessor } }
                                    }))
                                    .send()
                                    .await;
                            }
                            Json(json!({
                                "data": Value::Null,
                                "wrap_info": {
                                    "token": wrap_tok,
                                    "accessor": accessor,
                                    "ttl": 300
                                }
                            }))
                        }
                    }
                }),
            )
            .route(
                "/v1/sys/control-group/request",
                post({
                    let mb = mock_bao.clone();
                    move |Json(body): Json<Value>| {
                        let mb = mb.clone();
                        async move {
                            let acc = body["accessor"].as_str().unwrap_or("");
                            let st = mb.inner.lock().await;
                            let Some(tok) = st.accessor_to_token.get(acc) else {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["invalid accessor"] })));
                            };
                            let Some(w) = st.wraps.get(tok) else {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["invalid wrapping token"] })));
                            };
                            (
                                StatusCode::OK,
                                Json(json!({
                                    "data": {
                                        "approved": w.approved,
                                        "request_path": w.path,
                                        "request_operation": "read",
                                        "request_entity": { "name": w.entity_name },
                                        "authorizations": []
                                    }
                                })),
                            )
                        }
                    }
                }),
            )
            .route(
                "/v1/sys/control-group/authorize",
                post({
                    let mb = mock_bao.clone();
                    move |Json(body): Json<Value>| {
                        let mb = mb.clone();
                        async move {
                            let acc = body["accessor"].as_str().unwrap_or("");
                            let mut st = mb.inner.lock().await;
                            let Some(tok) = st.accessor_to_token.get(acc).cloned() else {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["invalid accessor"] })));
                            };
                            if let Some(w) = st.wraps.get_mut(&tok) {
                                w.approved = true;
                                return (StatusCode::OK, Json(json!({ "data": { "approved": true } })));
                            }
                            (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["invalid accessor"] })))
                        }
                    }
                }),
            )
            .route(
                "/v1/auth/token/revoke-accessor",
                post({
                    let mb = mock_bao.clone();
                    move |Json(body): Json<Value>| {
                        let mb = mb.clone();
                        async move {
                            let acc = body["accessor"].as_str().unwrap_or("");
                            let mut st = mb.inner.lock().await;
                            if let Some(tok) = st.accessor_to_token.remove(acc) {
                                st.wraps.remove(&tok);
                            }
                            StatusCode::NO_CONTENT
                        }
                    }
                }),
            )
            .route(
                "/v1/sys/wrapping/unwrap",
                post({
                    let mb = mock_bao.clone();
                    move |headers: HeaderMap| {
                        let mb = mb.clone();
                        async move {
                            let tok = headers
                                .get("X-Vault-Token")
                                .and_then(|v| v.to_str().ok())
                                .unwrap_or("");
                            let st = mb.inner.lock().await;
                            let Some(w) = st.wraps.get(tok) else {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["invalid wrapping token"] })));
                            };
                            if !w.approved || w.consumed.swap(true, Ordering::SeqCst) {
                                return (StatusCode::BAD_REQUEST, Json(json!({ "errors": ["not approved or already consumed"] })));
                            }
                            (StatusCode::OK, Json(json!({ "data": w.secret })))
                        }
                    }
                }),
            );
        let bao_task = tokio::spawn(async move {
            let _ = axum::serve(bao_listener, bao_app).await;
        });

        let gate_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let gate_addr = gate_listener.local_addr().unwrap();
        *mock_bao.audit_target.lock().await = Some(format!("http://{gate_addr}/bao/audit"));

        let gate_bao_client = Arc::new(
            OpenBaoClient::new(
                OpenBaoClientConfig {
                    url: format!("http://{bao_addr}"),
                    cert_role: None,
                    static_token: Some(Zeroizing::new("approver-tok".into())),
                    ca_cert_path: None,
                    bao_spiffe_path: None,
                    gate_context_url: None,
                    gate_spiffe_path: None,
                    gate_decision_token: None,
                    approval_timeout: Duration::from_secs(10),
                    poll_interval: Duration::from_millis(50),
                },
                &SpiffeTransport::default(),
            )
            .unwrap(),
        );
        let gate_svc = BaoGateService::new(BaoGateConfig {
            bao_client: gate_bao_client,
            im_webhook_url: Some(format!("http://{im_addr}/webhook")),
            public_base_url: format!("http://{gate_addr}"),
            decision_token: Some(Zeroizing::new("human-secret".into())),
            audit_token: None,
            context_grace: Duration::from_millis(200),
            spiffe_trust_domains: vec![],
        })
        .unwrap();
        let gate_task = tokio::spawn(async move {
            let _ = axum::serve(gate_listener, gate_svc.router()).await;
        });

        let worker_bao_client = Arc::new(
            OpenBaoClient::new(
                OpenBaoClientConfig {
                    url: format!("http://{bao_addr}"),
                    cert_role: None,
                    static_token: Some(Zeroizing::new("worker-deploy".into())),
                    ca_cert_path: None,
                    bao_spiffe_path: None,
                    gate_context_url: Some(format!("http://{gate_addr}")),
                    gate_spiffe_path: None,
                    gate_decision_token: None,
                    approval_timeout: Duration::from_secs(10),
                    poll_interval: Duration::from_millis(50),
                },
                &SpiffeTransport::default(),
            )
            .unwrap(),
        );

        MockHarness {
            gate_addr,
            im_cards,
            worker_bao_client,
            tasks: vec![im_task, bao_task, gate_task],
        }
    }

    use axum::response::IntoResponse;

    #[tokio::test]
    async fn bao_mcp_and_im_gate_enforce_auth_deny_approval_and_redaction() {
        let h = spawn_mock_harness().await;

        let auth_svc = BaoMcpService::new(BaoMcpConfig {
            client: h.worker_bao_client.clone(),
            allowed_prefixes: vec!["secret/data/prod/".into()],
            exec_cfg: BaoExecConfig::default(),
            auth_token: Some(Zeroizing::new("mcp-secret-token".into())),
            caller_id: Some("codex-deploy".into()),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mcp_addr = listener.local_addr().unwrap();
        let mcp_task = tokio::spawn(async move {
            let _ = axum::serve(listener, auth_svc.router()).await;
        });

        let http = reqwest::Client::new();
        let mcp_url = format!("http://{mcp_addr}/mcp/mcp-secret-token");

        // 1. Unauthorized MCP requests rejected (both /mcp/{cap} and /mcp bearer).
        let bad_cap = http
            .post(format!("http://{mcp_addr}/mcp/wrong-token"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(bad_cap, StatusCode::UNAUTHORIZED);

        let missing_bearer = http
            .post(format!("http://{mcp_addr}/mcp"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(missing_bearer, StatusCode::UNAUTHORIZED);

        // 2. Legacy /v1/checkout endpoint no longer exists.
        let legacy_st = http
            .post(format!("http://{mcp_addr}/v1/checkout"))
            .json(&json!({ "path": "secret/data/prod/token", "reason": "raw try" }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(legacy_st, StatusCode::NOT_FOUND);

        // 3. Streamable HTTP MCP handshake: initialize -> notification -> tools/list -> bao_list.
        let init_res: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2025-06-18" }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(init_res["result"]["serverInfo"]["name"], "chobits-bao");

        let notif = http
            .post(&mcp_url)
            .json(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .send()
            .await
            .unwrap();
        assert_eq!(notif.status(), StatusCode::ACCEPTED);

        let list_tools: Value = http
            .post(format!("http://{mcp_addr}/mcp"))
            .bearer_auth("mcp-secret-token")
            .json(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tool_names: Vec<&str> = list_tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(tool_names, vec!["bao_list", "bao_exec"]);

        let catalog_res: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": { "name": "bao_list", "arguments": {} }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(catalog_res["result"]["isError"], false);
        assert_eq!(
            catalog_res["result"]["structuredContent"]["entries"][0]["path"],
            "secret/data/prod/token"
        );
        assert_eq!(
            catalog_res["result"]["structuredContent"]["entries"][0]["custom_metadata"]["description"],
            "Production deploy token"
        );
        assert!(!catalog_res.to_string().contains("secret-prod-val"));

        // 4. Disallowed secret prefix fails before hitting OpenBao or gate.
        let disallowed_res: Value = http
            .post(&mcp_url)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 31,
                "method": "tools/call",
                "params": {
                    "name": "bao_exec",
                    "arguments": {
                        "argv": ["true"],
                        "reason": "Out of scope secret",
                        "env_secrets": { "BAD": "secret/data/other/key#token" }
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(disallowed_res["result"]["isError"], true);
        assert!(h.im_cards.lock().await.is_empty());

        // 5. Deny path: control_group card arrives with argv & caller_id, IM deny aborts immediately.
        let deny_fut = tokio::spawn({
            let http = http.clone();
            let mcp_url = mcp_url.clone();
            async move {
                http.post(mcp_url)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": 4,
                        "method": "tools/call",
                        "params": {
                            "name": "bao_exec",
                            "arguments": {
                                "argv": ["sh", "-c", "echo should-not-run"],
                                "reason": "Denied deploy",
                                "env_secrets": { "DEPLOY_TOKEN": "secret/data/prod/token#token" }
                            }
                        }
                    }))
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        });

        let deny_card = loop {
            if let Some(c) = h.im_cards.lock().await.first().cloned() {
                break c;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(deny_card["request_path"], "secret/data/prod/token");
        assert!(deny_card.get("wrapping_token").is_none());
        assert_eq!(deny_card["context"]["caller_id"], "codex-deploy");

        let deny_acc = deny_card["accessor"].as_str().unwrap();
        let deny_resp = http
            .post(format!("http://{}/gate/v1/requests/{deny_acc}/decision", h.gate_addr))
            .bearer_auth("human-secret")
            .json(&json!({ "action": "deny", "approver": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(deny_resp.status(), StatusCode::OK);
        let deny_res = deny_fut.await.unwrap();
        assert_eq!(deny_res["result"]["isError"], true);

        // 6. Approve path: injects env_secrets + file_secrets, sends argv in IM card, redacts stdout/stderr,
        //    and cleans up temp 0400 files afterwards.
        let argv = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            concat!(
                "printf \"%s\" \"$DEPLOY_TOKEN\" | sha256sum; ",
                "printf \"raw=%s\\n\" \"$DEPLOY_TOKEN\"; ",
                "printf \"file=%s\\n\" \"$(cat \"$KEY_FILE\")\"; ",
                "printf \"b64=%s\\n\" \"$(printf '%s' \"$DEPLOY_TOKEN\" | base64)\" >&2"
            )
            .to_owned(),
        ];
        let exec_fut = tokio::spawn({
            let http = http.clone();
            let argv = argv.clone();
            async move {
                http.post(mcp_url)
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": 5,
                        "method": "tools/call",
                        "params": {
                            "name": "bao_exec",
                            "arguments": {
                                "argv": argv,
                                "reason": "Run production deployment script",
                                "env_secrets": { "DEPLOY_TOKEN": "secret/data/prod/token#token" },
                                "file_secrets": { "KEY_FILE": "secret/data/prod/token#token" }
                            }
                        }
                    }))
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        });

        let card = loop {
            let cards = h.im_cards.lock().await;
            if cards.len() >= 2 {
                break cards[1].clone();
            }
            drop(cards);
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(card["context"]["reason"], "Run production deployment script");
        assert_eq!(card["context"]["argv"], json!(argv));

        let acc = card["accessor"].as_str().unwrap();
        let dec = http
            .post(format!("http://{}/gate/v1/requests/{acc}/decision", h.gate_addr))
            .bearer_auth("human-secret")
            .json(&json!({ "action": "approve", "approver": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(dec.status(), StatusCode::OK);

        let exec_res = exec_fut.await.unwrap();
        assert_eq!(exec_res["result"]["isError"], false, "unexpected error: {exec_res}");
        let structured = &exec_res["result"]["structuredContent"];
        assert_eq!(structured["exit_code"], 0);
        let expected_digest = hex::encode(Sha256::digest(b"secret-prod-val"));
        let stdout = structured["stdout"].as_str().unwrap();
        let stderr = structured["stderr"].as_str().unwrap();
        assert!(stdout.contains(&expected_digest), "stdout={stdout}");
        assert!(stdout.contains("raw=[REDACTED]"), "stdout={stdout}");
        assert!(stdout.contains("file=[REDACTED]"), "stdout={stdout}");
        assert!(stderr.contains("b64=[REDACTED_B64]"), "stderr={stderr}");

        let serialized = exec_res.to_string();
        assert!(!serialized.contains("secret-prod-val"), "raw secret leaked: {serialized}");
        let b64_secret = base64::engine::general_purpose::STANDARD.encode(b"secret-prod-val");
        assert!(!serialized.contains(&b64_secret), "b64 secret leaked: {serialized}");

        let leftover_temp_files = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().starts_with("chobits-bao-"))
            .count();
        assert_eq!(leftover_temp_files, 0);

        mcp_task.abort();
    }

    #[tokio::test]
    async fn standalone_bao_mcp_service_serves_tokenless_loopback_and_query_caller() {
        let h = spawn_mock_harness().await;

        let svc = BaoMcpService::new(BaoMcpConfig {
            client: h.worker_bao_client.clone(),
            allowed_prefixes: vec!["secret/data/prod/".into()],
            exec_cfg: BaoExecConfig::default(),
            auth_token: None,
            caller_id: Some("default-caller".into()),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv_task = tokio::spawn(async move {
            let _ = axum::serve(listener, svc.router()).await;
        });

        let http = reqwest::Client::new();

        // Tokenless /mcp/{cap} is rejected when no auth_token is configured.
        let cap_st = http
            .post(format!("http://{addr}/mcp/anything"))
            .json(&json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" }))
            .send()
            .await
            .unwrap()
            .status();
        assert_eq!(cap_st, StatusCode::UNAUTHORIZED);

        // Standalone /mcp executes bao_exec with query-supplied caller_id override and redacts output.
        let exec_fut = tokio::spawn({
            let http = http.clone();
            async move {
                http.post(format!("http://{addr}/mcp?caller_id=standalone-codex"))
                    .json(&json!({
                        "jsonrpc": "2.0",
                        "id": 2,
                        "method": "tools/call",
                        "params": {
                            "name": "bao_exec",
                            "arguments": {
                                "argv": ["sh", "-c", "printf 'val=%s\\n' \"$DEPLOY_TOKEN\""],
                                "reason": "Standalone agent checkout",
                                "env_secrets": { "DEPLOY_TOKEN": "secret/data/prod/token#token" }
                            }
                        }
                    }))
                    .send()
                    .await
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap()
            }
        });

        let card = loop {
            if let Some(c) = h.im_cards.lock().await.first().cloned() {
                break c;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        };
        assert_eq!(card["context"]["caller_id"], "standalone-codex");
        assert_eq!(card["context"]["reason"], "Standalone agent checkout");

        let acc = card["accessor"].as_str().unwrap();
        let dec = http
            .post(format!("http://{}/gate/v1/requests/{acc}/decision", h.gate_addr))
            .bearer_auth("human-secret")
            .json(&json!({ "action": "approve", "approver": "alice" }))
            .send()
            .await
            .unwrap();
        assert_eq!(dec.status(), StatusCode::OK);

        let exec_res = exec_fut.await.unwrap();
        assert_eq!(exec_res["result"]["isError"], false, "unexpected error: {exec_res}");
        let stdout = exec_res["result"]["structuredContent"]["stdout"]
            .as_str()
            .unwrap();
        assert_eq!(stdout.trim(), "val=[REDACTED]");
        assert!(!exec_res.to_string().contains("secret-prod-val"));

        srv_task.abort();
    }
}
