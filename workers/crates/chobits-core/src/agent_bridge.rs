//! Per-child loopback HTTP bridge backing the `chobits-agent` CLI.
//!
//! Each spawned harness child receives an unguessable `CHOBITS_AGENT_URL`
//! (`http://127.0.0.1:<port>/agent/<child_token>`) in its environment. The worker
//! swaps the active turn's `agent_token`, `thread_id`, `working_dir`, attachment
//! manifest, and secret leases in memory on every claimed turn and clears them on
//! turn completion so `agent_token` and secret lease tokens never appear in LLM
//! prompts, transcripts, or child environment variables.

use crate::checkpoint::SteerSecretSink;
use crate::config::realpath_best_effort;
use crate::prompt::{
    ParticipantDirectory, extract_secret_lease_tokens, rewrite_blobs_for_cli,
    rewrite_secrets_for_cli, unique_attachments,
};
use crate::runtime::TurnContext;
use crate::types::AttachmentManifest;
use regex::Regex;
use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use url::{Url, form_urlencoded};
use uuid::Uuid;

/// Environment variable carrying the per-child loopback agent bridge URL.
pub const AGENT_BRIDGE_URL_ENV: &str = "CHOBITS_AGENT_URL";

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_JSON_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_BLOB_UPLOAD_BYTES: usize = 128 * 1024 * 1024;
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(30);
const UPSTREAM_HTTP_TIMEOUT: Duration = Duration::from_secs(60);

static HTTP_BLOB_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:https?://[^\s<>"'`]+)?/fed/v1/blobs/([0-9a-f]{64})"#)
        .expect("HTTP_BLOB_URL_RE must compile")
});

static HTTP_SECRET_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\$([A-Za-z_][A-Za-z0-9_]*)\s*\((?:https?://[^\s\)]+)?/fed/v1/secret-leases/([A-Za-z0-9_-]{16,128})\)"#,
    )
    .expect("HTTP_SECRET_URL_RE must compile")
});

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_sha256_lower(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_hex_prefix(s: &str) -> bool {
    s.len() >= 6 && s.len() <= 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn xml_escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\r' => {}
            '\n' => out.push(' '),
            other => out.push(other),
        }
    }
    out
}

fn format_bytes_human(size: u64) -> String {
    if size < 1024 {
        format!("{size} B")
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", (size as f64) / 1024.0)
    } else {
        format!("{:.1} MB", (size as f64) / (1024.0 * 1024.0))
    }
}

/// Active turn credentials and context bound to an [`AgentSessionHandle`].
#[derive(Debug, Clone)]
pub struct ActiveAgentTurn {
    pub agent_token: String,
    pub conversation_address: String,
    pub thread_id: Option<String>,
    pub working_dir: PathBuf,
    pub read_only: bool,
    pub participants: Vec<(String, String)>,
    pub attachments: Vec<AttachmentManifest>,
    pub secret_leases: HashMap<String, String>,
}

impl ActiveAgentTurn {
    /// Construct active turn state from a [`TurnContext`].
    pub fn from_turn_context(ctx: &TurnContext, read_only: bool) -> Self {
        let snap = &ctx.claimed.input_snapshot;
        let meta = snap.payload.metadata_map();
        let thread_id = meta
            .and_then(|m| m.get("studio_thread_id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let participants_dir = ParticipantDirectory::from_snapshot(snap);
        let attachments = unique_attachments(snap);

        let mut secret_leases = HashMap::new();
        let mut scan_secrets = |text: &str| {
            for (name, token) in extract_secret_lease_tokens(text) {
                secret_leases.entry(name).or_insert(token);
            }
        };
        for c in &snap.correspondence {
            scan_secrets(&c.payload.text);
        }
        for p in &snap.thread_context {
            scan_secrets(&p.body);
        }
        scan_secrets(&snap.payload.text);
        if let Some(q) = meta
            .and_then(|m| m.get("btw_quote").or_else(|| m.get("quote")))
            .and_then(Value::as_str)
        {
            scan_secrets(q);
        }

        let effective_ro = read_only
            || ctx.is_btw()
            || ctx.effective_permission.eq_ignore_ascii_case("read-only");

        Self {
            agent_token: ctx.agent_token.clone(),
            conversation_address: ctx.conversation_address.clone(),
            thread_id,
            working_dir: realpath_best_effort(&ctx.working_dir),
            read_only: effective_ro,
            participants: participants_dir.ordered().to_vec(),
            attachments,
            secret_leases,
        }
    }

    fn merge_attachment(&mut self, att: AttachmentManifest) {
        let sha = att.sha256.trim().to_ascii_lowercase();
        if !is_sha256_lower(&sha) {
            return;
        }
        if let Some(existing) = self.attachments.iter_mut().find(|a| a.sha256 == sha) {
            if (existing.name.is_empty() || existing.name == "attachment.bin") && !att.name.is_empty()
            {
                existing.name = att.name;
            }
            if existing.size_bytes == 0 && att.size_bytes > 0 {
                existing.size_bytes = att.size_bytes;
            }
            if (existing.media_type.is_empty() || existing.media_type == "application/octet-stream")
                && !att.media_type.is_empty()
            {
                existing.media_type = att.media_type;
            }
            return;
        }
        self.attachments.push(AttachmentManifest {
            sha256: sha,
            ..att
        });
    }

    fn register_secret_leases(&mut self, leases: &[(String, String)]) {
        for (name, token) in leases {
            let clean_name = name.trim();
            let clean_tok = token.trim();
            if !clean_name.is_empty() && !clean_tok.is_empty() {
                self.secret_leases
                    .insert(clean_name.to_owned(), clean_tok.to_owned());
            }
        }
    }

    fn allowed_hashes_and_names(&self) -> (HashSet<String>, HashMap<String, String>) {
        let mut allowed = HashSet::with_capacity(self.attachments.len());
        let mut names = HashMap::with_capacity(self.attachments.len());
        for a in &self.attachments {
            let sha = a.sha256.trim().to_ascii_lowercase();
            if is_sha256_lower(&sha) {
                allowed.insert(sha.clone());
                if !a.name.trim().is_empty() {
                    names.insert(sha, a.name.clone());
                }
            }
        }
        (allowed, names)
    }
}

struct SessionState {
    active_turn: Mutex<Option<ActiveAgentTurn>>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            active_turn: Mutex::new(None),
        }
    }
}

struct ServerInner {
    port: u16,
    server_url: String,
    http: Client,
    stop: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<SessionState>>>,
}

/// Loopback HTTP/1.1 server (`127.0.0.1:0`) routing `/agent/<child_token>/*` per harness child.
pub struct AgentBridgeServer {
    inner: Arc<ServerInner>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

impl AgentBridgeServer {
    /// Bind an ephemeral loopback port and start the background accept loop.
    pub fn bind(server_url: impl Into<String>) -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let http = Client::builder()
            .timeout(UPSTREAM_HTTP_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|err| io::Error::other(format!("Failed to build reqwest client: {err}")))?;
        let inner = Arc::new(ServerInner {
            port,
            server_url: server_url.into().trim_end_matches('/').to_owned(),
            http,
            stop: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
        });
        let inner_bg = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("chobits-agent-bridge".to_owned())
            .spawn(move || {
                for incoming in listener.incoming() {
                    if inner_bg.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(stream) = incoming else {
                        continue;
                    };
                    if inner_bg.stop.load(Ordering::Acquire) {
                        break;
                    }
                    let inner_conn = Arc::clone(&inner_bg);
                    let _ = thread::Builder::new()
                        .name("chobits-agent-conn".to_owned())
                        .spawn(move || handle_connection(stream, &inner_conn));
                }
            })?;
        Ok(Arc::new(Self {
            inner,
            accept_thread: Mutex::new(Some(handle)),
        }))
    }

    pub fn port(&self) -> u16 {
        self.inner.port
    }

    /// Register a new random-token session route (`/agent/<token>`).
    pub fn register_session(self: &Arc<Self>) -> AgentSessionHandle {
        let token = Uuid::new_v4().to_string();
        let state = Arc::new(SessionState::new());
        lock_unpoisoned(&self.inner.sessions).insert(token.clone(), Arc::clone(&state));
        AgentSessionHandle {
            server: Arc::clone(self),
            token,
            state,
        }
    }
}

impl Drop for AgentBridgeServer {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect_timeout(
            &format!("127.0.0.1:{}", self.inner.port)
                .parse()
                .expect("valid loopback addr"),
            Duration::from_millis(200),
        );
        if let Some(handle) = lock_unpoisoned(&self.accept_thread).take() {
            let _ = handle.join();
        }
    }
}

/// Handle representing one registered child session on an [`AgentBridgeServer`].
/// Automatically unregisters its token when dropped.
pub struct AgentSessionHandle {
    server: Arc<AgentBridgeServer>,
    token: String,
    state: Arc<SessionState>,
}

impl AgentSessionHandle {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/agent/{}",
            self.server.port(),
            self.token
        )
    }

    /// Inject `CHOBITS_AGENT_URL` and prepend the directory containing `chobits-agent` to `PATH`
    /// when `chobits-agent` is located beside the worker binary or via `CHOBITS_AGENT_BIN`.
    pub fn apply_env(&self, env: &mut HashMap<String, String>) {
        env.insert(AGENT_BRIDGE_URL_ENV.to_owned(), self.url());
        if let Some(bin_dir) = resolve_agent_cli_dir() {
            let dir_str = bin_dir.to_string_lossy().into_owned();
            let current_path = env.get("PATH").cloned().unwrap_or_default();
            let already_present = std::env::split_paths(&current_path).any(|p| p == bin_dir);
            if !already_present {
                let next_path = if current_path.is_empty() {
                    dir_str
                } else {
                    format!("{dir_str}:{current_path}")
                };
                env.insert("PATH".to_owned(), next_path);
            }
        }
    }

    /// Bind active turn state to this session until the returned [`ActiveTurnGuard`] is dropped.
    pub fn activate_turn(&self, turn: ActiveAgentTurn) -> ActiveTurnGuard {
        *lock_unpoisoned(&self.state.active_turn) = Some(turn);
        ActiveTurnGuard {
            state: Arc::clone(&self.state),
        }
    }

    /// Register newly delivered `(secret_name, lease_token)` pairs (e.g. from mid-turn steers).
    pub fn register_secret_leases(&self, leases: &[(String, String)]) {
        if leases.is_empty() {
            return;
        }
        if let Some(active) = lock_unpoisoned(&self.state.active_turn).as_mut() {
            active.register_secret_leases(leases);
        }
    }

    /// Return a lightweight sink callback updating this session's active turn secret leases.
    pub fn secret_sink(&self) -> SteerSecretSink {
        let state = Arc::clone(&self.state);
        Arc::new(move |leases: &[(String, String)]| {
            if leases.is_empty() {
                return;
            }
            if let Some(active) = lock_unpoisoned(&state.active_turn).as_mut() {
                active.register_secret_leases(leases);
            }
        })
    }
}

impl Drop for AgentSessionHandle {
    fn drop(&mut self) {
        *lock_unpoisoned(&self.state.active_turn) = None;
        lock_unpoisoned(&self.server.inner.sessions).remove(&self.token);
    }
}

/// RAII guard clearing `active_turn` when a turn finishes, cancels, or unwinds.
pub struct ActiveTurnGuard {
    state: Arc<SessionState>,
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        *lock_unpoisoned(&self.state.active_turn) = None;
    }
}

fn resolve_agent_cli_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("CHOBITS_AGENT_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return p.parent().map(Path::to_path_buf);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        if parent.join("chobits-agent").is_file() {
            return Some(parent.to_path_buf());
        }
        if parent.file_name().and_then(|s| s.to_str()) == Some("deps")
            && let Some(target_dir) = parent.parent()
            && target_dir.join("chobits-agent").is_file()
        {
            return Some(target_dir.to_path_buf());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP/1.1 framing & response helpers
// ---------------------------------------------------------------------------

struct BridgeResponse {
    status: u16,
    reason: &'static str,
    content_type: String,
    extra_headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl BridgeResponse {
    fn text(status: u16, reason: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: body.into().into_bytes(),
        }
    }

    fn xml(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: status_reason(status),
            content_type: "text/plain; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: body.into().into_bytes(),
        }
    }

    fn json(status: u16, value: &Value) -> Self {
        let bytes = serde_json::to_vec_pretty(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason: status_reason(status),
            content_type: "application/json; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: bytes,
        }
    }

    fn err(status: u16, msg: impl Into<String>) -> Self {
        Self::text(status, status_reason(status), msg)
    }
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        _ => "Internal Server Error",
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn decode_chunked_body(raw: &[u8], max_bytes: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    loop {
        let rel_end = raw[pos..].windows(2).position(|w| w == b"\r\n")?;
        let size_line = std::str::from_utf8(&raw[pos..pos + rel_end]).ok()?;
        let size_hex = size_line.split(';').next()?.trim();
        let chunk_len = usize::from_str_radix(size_hex, 16).ok()?;
        pos += rel_end + 2;
        if chunk_len == 0 {
            return Some(out);
        }
        if out.len().saturating_add(chunk_len) > max_bytes {
            return None;
        }
        if pos.saturating_add(chunk_len).saturating_add(2) > raw.len() {
            return None;
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if &raw[pos..pos + 2] != b"\r\n" {
            return None;
        }
        pos += 2;
    }
}

struct ParsedHttpRequest {
    method: String,
    target: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Option<ParsedHttpRequest> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = find_header_end(&buf) {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return None;
        }
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
    };

    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = header_str.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();

    let max_body = if target.contains("/blob") && method == "POST" {
        MAX_BLOB_UPLOAD_BYTES
    } else {
        MAX_JSON_BODY_BYTES
    };

    let mut headers = HashMap::new();
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expect_continue = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim().to_owned();
            if key == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "expect" && val.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
            headers.insert(key, val);
        }
    }

    if expect_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
    }

    let body_start = header_end + 4;
    let body = if is_chunked {
        while !buf[body_start..].windows(5).any(|w| w == b"0\r\n\r\n") {
            if buf.len() >= max_body + MAX_HEADER_BYTES {
                return None;
            }
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        decode_chunked_body(&buf[body_start..], max_body)?
    } else {
        let len = content_length.unwrap_or(0);
        if len > max_body {
            return None;
        }
        while buf.len() < body_start + len {
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        if buf.len() < body_start + len {
            return None;
        }
        buf[body_start..body_start + len].to_vec()
    };

    Some(ParsedHttpRequest {
        method,
        target,
        headers,
        body,
    })
}

fn write_http_response(stream: &mut TcpStream, resp: &BridgeResponse) {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.reason,
        resp.content_type,
        resp.body.len()
    );
    for (k, v) in &resp.extra_headers {
        let clean_k: String = k.chars().filter(|c| !matches!(c, '\r' | '\n' | ':')).collect();
        let clean_v: String = v.chars().filter(|c| !matches!(c, '\r' | '\n')).collect();
        head.push_str(&format!("{clean_k}: {clean_v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&resp.body);
    let _ = stream.flush();
}

fn handle_connection(mut stream: TcpStream, inner: &Arc<ServerInner>) {
    let _ = stream.set_read_timeout(Some(SOCKET_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(SOCKET_IO_TIMEOUT));

    let Some(req) = read_http_request(&mut stream) else {
        write_http_response(
            &mut stream,
            &BridgeResponse::err(400, "Malformed or oversized HTTP request"),
        );
        let _ = stream.shutdown(Shutdown::Both);
        return;
    };

    let resp = dispatch_request(inner, req);
    write_http_response(&mut stream, &resp);
    let _ = stream.shutdown(Shutdown::Both);
}

fn percent_decode_path_segment(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_owned())
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn parse_query_map(query: Option<&str>) -> HashMap<String, String> {
    let mut map = HashMap::new();
    if let Some(q) = query {
        for (k, v) in form_urlencoded::parse(q.as_bytes()) {
            map.insert(k.into_owned(), v.into_owned());
        }
    }
    map
}

fn query_bool(q: &HashMap<String, String>, key: &str) -> bool {
    q.get(key)
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false)
}

fn query_i64(q: &HashMap<String, String>, key: &str) -> Option<i64> {
    q.get(key).and_then(|v| v.trim().parse::<i64>().ok())
}

fn want_json(q: &HashMap<String, String>) -> bool {
    q.get("format")
        .map(|v| v.trim().eq_ignore_ascii_case("json"))
        .unwrap_or(false)
}

fn dispatch_request(inner: &ServerInner, req: ParsedHttpRequest) -> BridgeResponse {
    let parsed_url = match Url::parse(&format!("http://127.0.0.1{}", req.target)) {
        Ok(u) => u,
        Err(_) => return BridgeResponse::err(400, "Invalid request target"),
    };
    let full_path = parsed_url.path();
    let Some(rest) = full_path.strip_prefix("/agent/") else {
        return BridgeResponse::err(404, "Not found");
    };
    let (token, sub_path) = match rest.split_once('/') {
        Some((tok, tail)) => (tok, format!("/{tail}")),
        None => (rest, "/".to_owned()),
    };

    let state = {
        let sessions = lock_unpoisoned(&inner.sessions);
        sessions.get(token).cloned()
    };
    let Some(state) = state else {
        return BridgeResponse::err(401, "Unknown or expired agent session");
    };
    let active_snapshot = {
        let guard = lock_unpoisoned(&state.active_turn);
        guard.clone()
    };
    let Some(active) = active_snapshot else {
        return BridgeResponse::err(401, "No active turn for this agent session");
    };

    let query = parse_query_map(parsed_url.query());

    match (req.method.as_str(), sub_path.as_str()) {
        ("GET", "/thread") => handle_get_thread(inner, &state, active, &query),
        ("GET", p) if p.starts_with("/post/") => {
            let seq_raw = p.trim_start_matches("/post/");
            handle_get_post(inner, &state, active, seq_raw, &query)
        }
        ("POST", "/blob") => handle_post_blob(inner, &active, &query, &req.headers, req.body),
        ("POST", "/send") => handle_post_send(inner, &active, &req.body),
        ("GET", p) if p.starts_with("/status/") => {
            let msg_id = p.trim_start_matches("/status/");
            handle_get_status(inner, &active, msg_id, &query)
        }
        ("GET", "/mailbox") => handle_get_mailbox(inner, &state, active, &query),
        ("GET", "/harnesses") => handle_get_harnesses(inner, &active, &query),
        ("POST", "/spawn") => handle_post_spawn(inner, &active, &req.body),
        ("GET", "/spawns") => handle_get_spawns(inner, &active, None, &query),
        ("GET", p) if p.starts_with("/spawn/") => {
            let req_id = p.trim_start_matches("/spawn/");
            handle_get_spawns(inner, &active, Some(req_id), &query)
        }
        ("GET", p) if p.starts_with("/blob/") => {
            let target = p.trim_start_matches("/blob/");
            let decoded = percent_decode_path_segment(target);
            handle_get_blob(inner, &active, &decoded)
        }
        ("GET", "/blob") => {
            let target = query.get("ref").map(String::as_str).unwrap_or("");
            handle_get_blob(inner, &active, target)
        }
        ("GET", p) if p.starts_with("/secret/") => {
            let name = p.trim_start_matches("/secret/");
            handle_get_secret(inner, &active, name)
        }
        _ => BridgeResponse::err(404, format!("Unknown agent bridge route: {} {sub_path}", req.method)),
    }
}

// ---------------------------------------------------------------------------
// Upstream HTTP & content scrubbing helpers
// ---------------------------------------------------------------------------

fn upstream_error_response(status: u16, body: &[u8]) -> BridgeResponse {
    if let Ok(val) = serde_json::from_slice::<Value>(body)
        && let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(Value::as_str)
            .or_else(|| val.get("message").and_then(Value::as_str))
    {
        return BridgeResponse::err(status, msg);
    }
    let text = String::from_utf8_lossy(body).trim().to_owned();
    if text.is_empty() {
        BridgeResponse::err(status, format!("Upstream server returned HTTP {status}"))
    } else {
        BridgeResponse::err(status, text)
    }
}

fn fetch_json_upstream(
    inner: &ServerInner,
    agent_token: &str,
    url: &str,
) -> Result<Value, BridgeResponse> {
    let mut builder = inner.http.get(url);
    if !agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
    }
    let resp = builder
        .send()
        .map_err(|e| BridgeResponse::err(502, format!("Upstream request failed: {e}")))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|e| BridgeResponse::err(502, format!("Failed reading upstream body: {e}")))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &bytes));
    }
    serde_json::from_slice::<Value>(&bytes)
        .map_err(|e| BridgeResponse::err(502, format!("Invalid JSON from upstream: {e}")))
}

fn extract_sha_from_blob_uri(uri: &str) -> Option<String> {
    if let Some(rest) = uri.strip_prefix("chobits-blob://sha256/") {
        let sha = rest.split('/').next()?.trim().to_ascii_lowercase();
        if is_sha256_lower(&sha) {
            return Some(sha);
        }
    }
    if let Some(caps) = HTTP_BLOB_URL_RE.captures(uri)
        && let Some(sha) = caps.get(1).map(|m| m.as_str().to_ascii_lowercase())
        && is_sha256_lower(&sha)
    {
        return Some(sha);
    }
    None
}

fn scrub_text_and_collect_secrets(
    raw: &str,
    allowed_hashes: &HashSet<String>,
    names_by_sha: &HashMap<String, String>,
    discovered_secrets: &mut Vec<(String, String)>,
    seen_secrets: &mut HashSet<(String, String)>,
) -> String {
    // 1. Collect and scrub raw chobits-secret:// URIs
    for (name, tok) in extract_secret_lease_tokens(raw) {
        if seen_secrets.insert((name.clone(), tok.clone())) {
            discovered_secrets.push((name, tok));
        }
    }
    let step1 = rewrite_secrets_for_cli(raw);

    // 2. Collect and scrub HTTP secret-lease URLs rewritten by server's rewrite_post_for_agent
    let step2 = HTTP_SECRET_URL_RE
        .replace_all(&step1, |caps: &regex::Captures<'_>| {
            let name = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let tok = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if !name.is_empty()
                && !tok.is_empty()
                && seen_secrets.insert((name.to_owned(), tok.to_owned()))
            {
                discovered_secrets.push((name.to_owned(), tok.to_owned()));
            }
            format!("${name}")
        })
        .into_owned();

    // 3. Scrub chobits-blob:// URIs
    let step3 = rewrite_blobs_for_cli(&step2, allowed_hashes, names_by_sha);

    // 4. Scrub HTTP blob URLs rewritten by server's rewrite_post_for_agent
    HTTP_BLOB_URL_RE
        .replace_all(&step3, |caps: &regex::Captures<'_>| {
            let full = caps.get(0).map(|m| m.as_str()).unwrap_or("");
            let sha = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if !allowed_hashes.contains(sha) {
                return full.to_owned();
            }
            let name = names_by_sha
                .get(sha)
                .map(String::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("blob");
            format!("{name} (sha256:{})", &sha[..12])
        })
        .into_owned()
}

struct ThreadFetchResult {
    iid: i64,
    title: String,
    status: String,
    summary: String,
    participants_dir: ParticipantDirectory,
    posts: Vec<ScrubbedPost>,
    attachments: Vec<AttachmentManifest>,
}

#[derive(Clone)]
struct ScrubbedPost {
    seq: i64,
    author_short: String,
    author_canonical: String,
    in_reply_to: Option<i64>,
    body: String,
    created_at: String,
    attachments: Vec<AttachmentManifest>,
    secret_names: Vec<String>,
}

fn fetch_and_scrub_thread(
    inner: &ServerInner,
    state: &SessionState,
    active: &mut ActiveAgentTurn,
    thread_id: &str,
    include_folded: bool,
) -> Result<ThreadFetchResult, BridgeResponse> {
    let encoded_tid: String = form_urlencoded::byte_serialize(thread_id.as_bytes()).collect();
    let url = format!(
        "{}/fed/v1/threads/{}?include_folded={}",
        inner.server_url, encoded_tid, include_folded
    );
    let dto = fetch_json_upstream(inner, &active.agent_token, &url)?;

    let iid = dto.get("iid").and_then(Value::as_i64).unwrap_or(0);
    let title = dto
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or("Untitled thread")
        .to_owned();
    let status = dto
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("open")
        .to_owned();
    let summary = dto
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();

    // Collect participants and post attachments first so short names & allowed hashes are complete.
    let mut participant_addrs: Vec<String> = Vec::new();
    for (_, canonical) in &active.participants {
        participant_addrs.push(canonical.clone());
    }
    if let Some(parts) = dto.get("participants").and_then(Value::as_array) {
        for p in parts {
            if let Some(addr) = p.get("address").and_then(Value::as_str) {
                participant_addrs.push(addr.to_owned());
            }
        }
    }

    let items = dto
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut raw_posts = Vec::new();
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("post") {
            continue;
        }
        let author = item
            .get("author")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        if !author.is_empty() {
            participant_addrs.push(author.clone());
        }
        let mut post_atts = Vec::new();
        if let Some(atts) = item.get("attachments").and_then(Value::as_array) {
            for att in atts {
                let uri = att.get("uri").and_then(Value::as_str).unwrap_or("");
                if let Some(sha) = extract_sha_from_blob_uri(uri) {
                    let name = att
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("attachment.bin")
                        .to_owned();
                    let media_type = att
                        .get("kind")
                        .and_then(Value::as_str)
                        .unwrap_or("application/octet-stream")
                        .to_owned();
                    let manifest = AttachmentManifest {
                        name,
                        media_type,
                        size_bytes: 0,
                        sha256: sha,
                    };
                    active.merge_attachment(manifest.clone());
                    post_atts.push(manifest);
                }
            }
        }
        raw_posts.push((item, author, post_atts));
    }

    let participants_dir = ParticipantDirectory::from_addresses(
        participant_addrs.iter().map(String::as_str),
    );
    let (allowed_hashes, names_by_sha) = active.allowed_hashes_and_names();

    let mut discovered_secrets: Vec<(String, String)> = Vec::new();
    let mut seen_secrets: HashSet<(String, String)> = HashSet::new();
    let mut scrubbed_posts = Vec::with_capacity(raw_posts.len());
    let mut thread_secret_names = Vec::new();
    let mut seen_secret_names = HashSet::new();

    for (item, author, post_atts) in raw_posts {
        let seq = item.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let in_reply_to = item.get("inReplyTo").and_then(Value::as_i64);
        let created_at = item
            .get("createdAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let raw_body = item.get("body").and_then(Value::as_str).unwrap_or("");

        let mut post_secrets = Vec::new();
        let mut post_seen = HashSet::new();
        let clean_body = scrub_text_and_collect_secrets(
            raw_body,
            &allowed_hashes,
            &names_by_sha,
            &mut post_secrets,
            &mut post_seen,
        );
        let mut post_secret_names = Vec::new();
        for (s_name, s_tok) in post_secrets {
            if seen_secrets.insert((s_name.clone(), s_tok.clone())) {
                discovered_secrets.push((s_name.clone(), s_tok));
            }
            if seen_secret_names.insert(s_name.clone()) {
                thread_secret_names.push(s_name.clone());
            }
            if !post_secret_names.contains(&s_name) {
                post_secret_names.push(s_name);
            }
        }
        let author_short = participants_dir.short(&author).to_owned();
        scrubbed_posts.push(ScrubbedPost {
            seq,
            author_short,
            author_canonical: author,
            in_reply_to,
            body: clean_body,
            created_at,
            attachments: post_atts,
            secret_names: post_secret_names,
        });
    }

    if !discovered_secrets.is_empty() || !active.attachments.is_empty() {
        if let Some(guard_active) = lock_unpoisoned(&state.active_turn).as_mut() {
            guard_active.register_secret_leases(&discovered_secrets);
            for att in &active.attachments {
                guard_active.merge_attachment(att.clone());
            }
        }
    }

    Ok(ThreadFetchResult {
        iid,
        title,
        status,
        summary,
        participants_dir,
        posts: scrubbed_posts,
        attachments: active.attachments.clone(),
    })
}

fn append_posts_aux_xml(
    lines: &mut Vec<String>,
    posts: &[&ScrubbedPost],
    all_attachments: &[AttachmentManifest],
) {
    let mut secret_names = Vec::new();
    let mut seen_sec = HashSet::new();
    let mut att_shas = Vec::new();
    let mut seen_att = HashSet::new();

    for p in posts {
        for s in &p.secret_names {
            if seen_sec.insert(s.clone()) {
                secret_names.push(s.clone());
            }
        }
        for a in &p.attachments {
            if seen_att.insert(a.sha256.clone()) {
                att_shas.push(a.sha256.clone());
            }
        }
    }

    if !secret_names.is_empty() {
        lines.push("<secrets>".to_owned());
        for s in secret_names {
            lines.push(format!("- ${s} (run: `chobits-agent secret {s}`)"));
        }
        lines.push("</secrets>".to_owned());
    }

    if !att_shas.is_empty() {
        let mut by_sha: HashMap<&str, &AttachmentManifest> = HashMap::new();
        let mut name_counts: HashMap<&str, usize> = HashMap::new();
        for a in all_attachments {
            by_sha.insert(a.sha256.as_str(), a);
            *name_counts.entry(a.name.as_str()).or_insert(0) += 1;
        }
        lines.push("<attachments>".to_owned());
        for sha in att_shas {
            if let Some(a) = by_sha.get(sha.as_str()) {
                let fetch_arg = if name_counts.get(a.name.as_str()).copied().unwrap_or(0) > 1 {
                    &a.sha256[..12]
                } else {
                    a.name.as_str()
                };
                lines.push(format!(
                    "- {} (type={}, sha256={}; run: `chobits-agent blob {fetch_arg}`)",
                    a.name, a.media_type, a.sha256
                ));
            }
        }
        lines.push("</attachments>".to_owned());
    }
}

fn post_to_json(p: &ScrubbedPost) -> Value {
    json!({
        "seq": p.seq,
        "author": p.author_short,
        "author_canonical": p.author_canonical,
        "in_reply_to": p.in_reply_to,
        "body": p.body,
        "created_at": p.created_at,
        "attachments": p.attachments.iter().map(|a| json!({
            "name": a.name,
            "media_type": a.media_type,
            "sha256": a.sha256,
        })).collect::<Vec<_>>(),
    })
}

fn handle_get_thread(
    inner: &ServerInner,
    state: &SessionState,
    mut active: ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let tid = query
        .get("thread_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| active.thread_id.clone());
    let Some(tid) = tid else {
        return BridgeResponse::err(
            400,
            "No thread_id provided and current turn has no Studio thread",
        );
    };

    let include_folded = query_bool(query, "include_folded");
    let summary_only = query_bool(query, "summary");
    let before = query_i64(query, "before");
    let after = query_i64(query, "after");
    let around = query_i64(query, "around");
    if [before.is_some(), after.is_some(), around.is_some()]
        .into_iter()
        .filter(|b| *b)
        .count()
        > 1
    {
        return BridgeResponse::err(400, "Specify at most one of before, after, or around");
    }
    let limit = query_i64(query, "limit").unwrap_or(20).clamp(1, 50) as usize;

    let fetched = match fetch_and_scrub_thread(inner, state, &mut active, &tid, include_folded) {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    if summary_only {
        if want_json(query) {
            return BridgeResponse::json(
                200,
                &json!({
                    "thread_id": tid,
                    "iid": fetched.iid,
                    "title": fetched.title,
                    "status": fetched.status,
                    "total_posts": fetched.posts.len(),
                    "participants": fetched.participants_dir.ordered().iter().map(|(s, c)| json!({"short": s, "address": c})).collect::<Vec<_>>(),
                    "summary": fetched.summary,
                }),
            );
        }
        let mut lines = vec![format!(
            "<thread iid=\"{}\" title=\"{}\" status=\"{}\" total_posts=\"{}\">",
            fetched.iid,
            xml_escape_attr(&fetched.title),
            xml_escape_attr(&fetched.status),
            fetched.posts.len()
        )];
        fetched.participants_dir.append_xml_lines(&mut lines);
        lines.push("<summary>".to_owned());
        if fetched.summary.trim().is_empty() {
            lines.push("(no summary yet)".to_owned());
        } else {
            lines.push(fetched.summary.trim().to_owned());
        }
        lines.push("</summary>".to_owned());
        lines.push("</thread>".to_owned());
        return BridgeResponse::xml(200, lines.join("\n"));
    }

    let total_posts = fetched.posts.len();
    let selected: Vec<&ScrubbedPost> = if let Some(b_seq) = before {
        let mut filtered: Vec<&ScrubbedPost> =
            fetched.posts.iter().filter(|p| p.seq < b_seq).collect();
        if filtered.len() > limit {
            filtered = filtered.split_off(filtered.len() - limit);
        }
        filtered
    } else if let Some(a_seq) = after {
        fetched
            .posts
            .iter()
            .filter(|p| p.seq > a_seq)
            .take(limit)
            .collect()
    } else if let Some(center_seq) = around {
        if fetched.posts.is_empty() {
            Vec::new()
        } else {
            let center_idx = fetched
                .posts
                .iter()
                .position(|p| p.seq >= center_seq)
                .unwrap_or_else(|| fetched.posts.len().saturating_sub(1));
            let half = limit / 2;
            let mut start = center_idx.saturating_sub(half);
            let end = (start + limit).min(fetched.posts.len());
            if end - start < limit {
                start = end.saturating_sub(limit);
            }
            fetched.posts[start..end].iter().collect()
        }
    } else {
        let start = fetched.posts.len().saturating_sub(limit);
        fetched.posts[start..].iter().collect()
    };

    let older_count = selected
        .first()
        .map(|first| fetched.posts.iter().filter(|p| p.seq < first.seq).count())
        .unwrap_or(0);
    let newer_count = selected
        .last()
        .map(|last| fetched.posts.iter().filter(|p| p.seq > last.seq).count())
        .unwrap_or(0);

    if want_json(query) {
        return BridgeResponse::json(
            200,
            &json!({
                "thread_id": tid,
                "iid": fetched.iid,
                "title": fetched.title,
                "status": fetched.status,
                "total_posts": total_posts,
                "older_count": older_count,
                "newer_count": newer_count,
                "posts": selected.iter().map(|p| post_to_json(p)).collect::<Vec<_>>(),
            }),
        );
    }

    let mut lines = vec![format!(
        "<thread iid=\"{}\" title=\"{}\" status=\"{}\" total_posts=\"{}\">",
        fetched.iid,
        xml_escape_attr(&fetched.title),
        xml_escape_attr(&fetched.status),
        total_posts
    )];
    if older_count > 0
        && let Some(first) = selected.first()
    {
        lines.push(format!(
            "<!-- {older_count} older posts before #{} (use --before {}) -->",
            first.seq, first.seq
        ));
    }
    for p in &selected {
        let reply_attr = p
            .in_reply_to
            .map(|r| format!(" reply_to=\"{r}\""))
            .unwrap_or_default();
        lines.push(format!(
            "<post seq=\"{}\" author=\"{}\"{reply_attr}>\n{}\n</post>",
            p.seq,
            xml_escape_attr(&p.author_short),
            p.body.trim()
        ));
    }
    if newer_count > 0
        && let Some(last) = selected.last()
    {
        lines.push(format!(
            "<!-- {newer_count} newer posts after #{} (use --after {}) -->",
            last.seq, last.seq
        ));
    }
    append_posts_aux_xml(&mut lines, &selected, &fetched.attachments);
    lines.push("</thread>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn handle_get_post(
    inner: &ServerInner,
    state: &SessionState,
    mut active: ActiveAgentTurn,
    seq_raw: &str,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let Ok(target_seq) = seq_raw.trim().parse::<i64>() else {
        return BridgeResponse::err(400, format!("Invalid post sequence number: '{seq_raw}'"));
    };
    let tid = query
        .get("thread_id")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| active.thread_id.clone());
    let Some(tid) = tid else {
        return BridgeResponse::err(
            400,
            "No thread_id provided and current turn has no Studio thread",
        );
    };

    let include_folded = query_bool(query, "include_folded");
    let chain = query_bool(query, "chain");
    let replies = query_bool(query, "replies");

    let fetched = match fetch_and_scrub_thread(inner, state, &mut active, &tid, include_folded) {
        Ok(res) => res,
        Err(resp) => return resp,
    };

    let by_seq: HashMap<i64, &ScrubbedPost> =
        fetched.posts.iter().map(|p| (p.seq, p)).collect();
    let Some(target_post) = by_seq.get(&target_seq).copied() else {
        let range_hint = match (fetched.posts.first(), fetched.posts.last()) {
            (Some(f), Some(l)) => format!(" (available visible posts: #{}..#{})", f.seq, l.seq),
            _ => " (thread has no visible posts)".to_owned(),
        };
        return BridgeResponse::err(404, format!("Post #{target_seq} not found{range_hint}"));
    };

    let mut chosen_seqs: HashSet<i64> = HashSet::new();
    chosen_seqs.insert(target_seq);

    if chain {
        let mut cursor = target_post.in_reply_to;
        let mut guard = 0usize;
        while let Some(parent_seq) = cursor {
            if !chosen_seqs.insert(parent_seq) || guard >= 200 {
                break;
            }
            guard += 1;
            cursor = by_seq.get(&parent_seq).and_then(|p| p.in_reply_to);
        }
    }
    if replies {
        for p in &fetched.posts {
            if p.in_reply_to == Some(target_seq) {
                chosen_seqs.insert(p.seq);
            }
        }
    }

    let selected: Vec<&ScrubbedPost> = fetched
        .posts
        .iter()
        .filter(|p| chosen_seqs.contains(&p.seq))
        .collect();

    if want_json(query) {
        return BridgeResponse::json(
            200,
            &json!({
                "thread_id": tid,
                "iid": fetched.iid,
                "title": fetched.title,
                "focus_seq": target_seq,
                "posts": selected.iter().map(|p| post_to_json(p)).collect::<Vec<_>>(),
            }),
        );
    }

    let mut lines = Vec::new();
    if chain || replies {
        lines.push(format!(
            "<thread iid=\"{}\" title=\"{}\" focus_seq=\"{target_seq}\">",
            fetched.iid,
            xml_escape_attr(&fetched.title)
        ));
        for p in &selected {
            let reply_attr = p
                .in_reply_to
                .map(|r| format!(" reply_to=\"{r}\""))
                .unwrap_or_default();
            let focus_attr = if p.seq == target_seq {
                " focus=\"true\""
            } else {
                ""
            };
            lines.push(format!(
                "<post seq=\"{}\" author=\"{}\"{reply_attr}{focus_attr}>\n{}\n</post>",
                p.seq,
                xml_escape_attr(&p.author_short),
                p.body.trim()
            ));
        }
        append_posts_aux_xml(&mut lines, &selected, &fetched.attachments);
        lines.push("</thread>".to_owned());
    } else {
        let reply_attr = target_post
            .in_reply_to
            .map(|r| format!(" reply_to=\"{r}\""))
            .unwrap_or_default();
        lines.push(format!(
            "<post seq=\"{}\" author=\"{}\"{reply_attr}>\n{}\n</post>",
            target_post.seq,
            xml_escape_attr(&target_post.author_short),
            target_post.body.trim()
        ));
        append_posts_aux_xml(&mut lines, &[target_post], &fetched.attachments);
    }
    BridgeResponse::xml(200, lines.join("\n"))
}

fn upload_blob_upstream(
    inner: &ServerInner,
    agent_token: &str,
    name: &str,
    media_type: &str,
    bytes: Vec<u8>,
) -> Result<AttachmentManifest, BridgeResponse> {
    let clean_name = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("blob.bin");
    let encoded_name: String = form_urlencoded::byte_serialize(clean_name.as_bytes()).collect();
    let url = format!("{}/fed/v1/blobs?name={encoded_name}", inner.server_url);

    let mut builder = inner
        .http
        .post(&url)
        .header(CONTENT_TYPE, media_type)
        .body(bytes);
    if !agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
    }
    let resp = builder
        .send()
        .map_err(|e| BridgeResponse::err(502, format!("Upstream blob upload failed: {e}")))?;
    let status = resp.status().as_u16();
    let body = resp
        .bytes()
        .map_err(|e| BridgeResponse::err(502, format!("Failed reading blob upload response: {e}")))?;
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &body));
    }
    serde_json::from_slice::<AttachmentManifest>(&body)
        .map_err(|e| BridgeResponse::err(502, format!("Invalid blob manifest JSON: {e}")))
}

fn handle_post_blob(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
    headers: &HashMap<String, String>,
    body: Vec<u8>,
) -> BridgeResponse {
    if active.read_only {
        return BridgeResponse::err(403, "Blob uploads are disabled for read-only turns");
    }
    let name = query
        .get("name")
        .map(String::as_str)
        .unwrap_or("blob.bin");
    let media_type = headers
        .get("content-type")
        .map(String::as_str)
        .unwrap_or("application/octet-stream");
    match upload_blob_upstream(inner, &active.agent_token, name, media_type, body) {
        Ok(manifest) => BridgeResponse::json(
            201,
            &serde_json::to_value(manifest).unwrap_or(Value::Null),
        ),
        Err(resp) => resp,
    }
}

#[derive(Debug, Deserialize)]
struct BridgeSpawnBody {
    #[serde(default, alias = "workerAddress")]
    worker_address: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default, alias = "reasoningEffort", alias = "effort")]
    reasoning_effort: Option<String>,
    #[serde(default, alias = "permission", alias = "sandboxMode")]
    sandbox_mode: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default, alias = "initialPrompt", alias = "prompt")]
    initial_prompt: Option<String>,
    #[serde(default, alias = "idempotencyKey")]
    idempotency_key: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

fn handle_get_harnesses(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let url = format!("{}/fed/v1/agent/workers", inner.server_url);
    let val = match fetch_json_upstream(inner, &active.agent_token, &url) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let site_filter = query
        .get("site")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let items: Vec<Value> = val
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter(|w| match site_filter.as_deref() {
            Some(sf) => w
                .get("site")
                .and_then(Value::as_str)
                .map(|s| s.eq_ignore_ascii_case(sf))
                .unwrap_or(false),
            None => true,
        })
        .collect();

    if want_json(query) {
        return BridgeResponse::json(200, &Value::Array(items));
    }

    let mut lines = vec![format!("<harnesses count=\"{}\">", items.len())];
    for w in &items {
        let worker = w.get("address").and_then(Value::as_str).unwrap_or("");
        let name = w.get("name").and_then(Value::as_str).unwrap_or("");
        let site = w.get("site").and_then(Value::as_str).unwrap_or("");
        let harness = w.get("harness").and_then(Value::as_str).unwrap_or("");
        let default_model = w.get("defaultModel").and_then(Value::as_str).unwrap_or("");
        let permission = w.get("permission").and_then(Value::as_str).unwrap_or("");
        let status = w.get("status").and_then(Value::as_str).unwrap_or("");
        let models_loading = w.get("modelsLoading").and_then(Value::as_bool).unwrap_or(false);
        let models = w.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
        let attrs = format!(
            "worker=\"{}\" name=\"{}\" site=\"{}\" harness=\"{}\" default_model=\"{}\" permission=\"{}\" status=\"{}\" models_loading=\"{models_loading}\"",
            xml_escape_attr(worker),
            xml_escape_attr(name),
            xml_escape_attr(site),
            xml_escape_attr(harness),
            xml_escape_attr(default_model),
            xml_escape_attr(permission),
            xml_escape_attr(status),
        );
        if models.is_empty() {
            lines.push(format!("<harness {attrs} />"));
        } else {
            lines.push(format!("<harness {attrs}>"));
            for m in &models {
                let mid = m.get("id").and_then(Value::as_str).unwrap_or("");
                let mname = m.get("displayName").and_then(Value::as_str).unwrap_or("");
                let is_def = m.get("isDefault").and_then(Value::as_bool).unwrap_or(false);
                let efforts = m
                    .get("reasoningEfforts")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(",")
                    })
                    .unwrap_or_default();
                let def_eff = m
                    .get("defaultReasoningEffort")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                lines.push(format!(
                    "  <model id=\"{}\" display_name=\"{}\" default=\"{is_def}\" efforts=\"{}\" default_effort=\"{}\" />",
                    xml_escape_attr(mid),
                    xml_escape_attr(mname),
                    xml_escape_attr(&efforts),
                    xml_escape_attr(def_eff),
                ));
            }
            lines.push("</harness>".to_owned());
        }
    }
    lines.push("</harnesses>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn format_spawn_request_xml(sr: &Value) -> String {
    let id = sr.get("id").and_then(Value::as_str).unwrap_or("");
    let status = sr.get("status").and_then(Value::as_str).unwrap_or("");
    let worker = sr.get("workerAddress").and_then(Value::as_str).unwrap_or("");
    let harness = sr.get("harness").and_then(Value::as_str).unwrap_or("");
    let model = sr.get("model").and_then(Value::as_str).unwrap_or("");
    let effort = sr.get("reasoningEffort").and_then(Value::as_str).unwrap_or("");
    let perm = sr.get("sandboxMode").and_then(Value::as_str).unwrap_or("");
    let name = sr.get("requestedName").and_then(Value::as_str).unwrap_or("");
    let spawned = sr.get("spawnedAgentAddress").and_then(Value::as_str).unwrap_or("");
    let note = sr.get("decisionNote").and_then(Value::as_str).unwrap_or("");
    let mut attrs = format!(
        "id=\"{}\" status=\"{}\" worker=\"{}\" harness=\"{}\" model=\"{}\" effort=\"{}\"",
        xml_escape_attr(id),
        xml_escape_attr(status),
        xml_escape_attr(worker),
        xml_escape_attr(harness),
        xml_escape_attr(model),
        xml_escape_attr(effort),
    );
    if !perm.is_empty() {
        attrs.push_str(&format!(" permission=\"{}\"", xml_escape_attr(perm)));
    }
    if !name.is_empty() {
        attrs.push_str(&format!(" name=\"{}\"", xml_escape_attr(name)));
    }
    if !spawned.is_empty() {
        attrs.push_str(&format!(" spawned_agent=\"{}\"", xml_escape_attr(spawned)));
    }
    if !note.is_empty() {
        attrs.push_str(&format!(" note=\"{}\"", xml_escape_attr(note)));
    }
    format!("<spawn_request {attrs} />")
}

fn handle_post_spawn(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    if active.read_only {
        return BridgeResponse::err(403, "Agent spawn requests are disabled for read-only turns");
    }
    let req: BridgeSpawnBody = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(400, format!("Invalid spawn payload JSON: {e}")),
    };
    let mut obj = Map::new();
    if let Some(w) = req.worker_address.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("workerAddress".into(), Value::String(w.to_owned()));
    }
    if let Some(h) = req.harness.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("harness".into(), Value::String(h.to_owned()));
    }
    if let Some(m) = req.model.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("model".into(), Value::String(m.to_owned()));
    }
    if let Some(e) = req.reasoning_effort.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("reasoningEffort".into(), Value::String(e.to_owned()));
    }
    if let Some(p) = req.sandbox_mode.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("sandboxMode".into(), Value::String(p.to_owned()));
    }
    if let Some(n) = req.name.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("name".into(), Value::String(n.to_owned()));
    }
    if let Some(r) = req.reason.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("reason".into(), Value::String(r.to_owned()));
    }
    if let Some(ip) = req.initial_prompt.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        obj.insert("initialPrompt".into(), Value::String(ip.to_owned()));
    }
    let idem_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if let Some(ref k) = idem_key {
        obj.insert("idempotencyKey".into(), Value::String(k.clone()));
    }

    let payload_bytes = match serde_json::to_vec(&Value::Object(obj)) {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(500, format!("Failed encoding spawn payload: {e}")),
    };
    let url = format!("{}/fed/v1/agent/spawn-requests", inner.server_url);
    let mut builder = inner
        .http
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .body(payload_bytes);
    if !active.agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", active.agent_token.trim()));
    }
    if let Some(ref k) = idem_key {
        builder = builder.header("Idempotency-Key", k);
    }
    let resp = match builder.send() {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(502, format!("Upstream spawn request failed: {e}")),
    };
    let status = resp.status().as_u16();
    let resp_bytes = match resp.bytes() {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(502, format!("Failed reading spawn response: {e}")),
    };
    if !(200..300).contains(&status) {
        return upstream_error_response(status, &resp_bytes);
    }
    let val: Value = match serde_json::from_slice(&resp_bytes) {
        Ok(v) => v,
        Err(e) => return BridgeResponse::err(502, format!("Invalid spawn response JSON: {e}")),
    };
    if req.format.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case("json")) {
        return BridgeResponse::json(202, &val);
    }
    BridgeResponse::xml(202, format_spawn_request_xml(&val))
}

fn handle_get_spawns(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    request_id: Option<&str>,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let url = match request_id.map(str::trim).filter(|s| !s.is_empty()) {
        Some(id) => {
            let enc: String = form_urlencoded::byte_serialize(id.as_bytes()).collect();
            format!("{}/fed/v1/agent/spawn-requests/{enc}", inner.server_url)
        }
        None => format!("{}/fed/v1/agent/spawn-requests", inner.server_url),
    };
    let val = match fetch_json_upstream(inner, &active.agent_token, &url) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if want_json(query) {
        return BridgeResponse::json(200, &val);
    }
    if let Some(arr) = val.as_array() {
        let mut lines = vec![format!("<spawn_requests count=\"{}\">", arr.len())];
        for item in arr {
            lines.push(format!("  {}", format_spawn_request_xml(item)));
        }
        lines.push("</spawn_requests>".to_owned());
        BridgeResponse::xml(200, lines.join("\n"))
    } else {
        BridgeResponse::xml(200, format_spawn_request_xml(&val))
    }
}

#[derive(Debug, Deserialize)]
struct BridgeSendBody {
    to: Vec<String>,
    #[serde(default)]
    cc: Vec<String>,
    #[serde(default)]
    kind: Option<String>,
    text: String,
    #[serde(default)]
    in_reply_to: Option<String>,
    #[serde(default)]
    harness: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
    #[serde(default)]
    uploaded_attachments: Vec<AttachmentManifest>,
    #[serde(default)]
    attach_shas: Vec<String>,
    #[serde(default)]
    format: Option<String>,
}

fn markdown_code_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut fence_char: Option<u8> = None;
    let mut fence_len: usize = 0;
    let mut fence_start: usize = 0;

    while pos < bytes.len() {
        let line_start = pos;
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|rel| pos + rel + 1)
            .unwrap_or(bytes.len());
        let line = &text[line_start..line_end];
        let line_no_nl = line.trim_end_matches(['\r', '\n']);

        let mut spaces = 0usize;
        while spaces < 3 && line_no_nl.as_bytes().get(spaces) == Some(&b' ') {
            spaces += 1;
        }
        let after_indent = &line_no_nl.as_bytes()[spaces..];

        if let Some(fc) = fence_char {
            let count = after_indent.iter().take_while(|&&b| b == fc).count();
            if count >= fence_len
                && after_indent[count..]
                    .iter()
                    .all(|&b| matches!(b, b' ' | b'\t'))
            {
                ranges.push((fence_start, line_end));
                fence_char = None;
                fence_len = 0;
            }
        } else if let Some(&first) = after_indent.first()
            && matches!(first, b'`' | b'~')
        {
            let count = after_indent.iter().take_while(|&&b| b == first).count();
            if count >= 3 {
                let info = &after_indent[count..];
                if first != b'`' || !info.contains(&b'`') {
                    fence_char = Some(first);
                    fence_len = count;
                    fence_start = line_start;
                }
            }
        }
        pos = line_end;
    }
    if fence_char.is_some() {
        ranges.push((fence_start, bytes.len()));
    }

    let mut idx = 0usize;
    let mut fence_idx = 0usize;
    while idx < bytes.len() {
        while fence_idx < ranges.len() && idx >= ranges[fence_idx].1 {
            fence_idx += 1;
        }
        if fence_idx < ranges.len() && idx >= ranges[fence_idx].0 {
            idx = ranges[fence_idx].1;
            continue;
        }
        if bytes[idx] == b'`' {
            let run_start = idx;
            while idx < bytes.len() && bytes[idx] == b'`' {
                idx += 1;
            }
            let open_len = idx - run_start;
            let limit = if fence_idx < ranges.len() {
                ranges[fence_idx].0
            } else {
                bytes.len()
            };
            let mut search = idx;
            let mut closed_end = None;
            while search < limit {
                if bytes[search] == b'`' {
                    let close_start = search;
                    while search < limit && bytes[search] == b'`' {
                        search += 1;
                    }
                    if search - close_start == open_len {
                        closed_end = Some(search);
                        break;
                    }
                } else {
                    search += 1;
                }
            }
            if let Some(end_pos) = closed_end {
                ranges.push((run_start, end_pos));
                idx = end_pos;
            }
        } else {
            idx += 1;
        }
    }
    ranges.sort_by_key(|r| r.0);
    ranges
}

struct FileRefSpan {
    start: usize,
    end: usize,
    rel_path: String,
}

fn extract_chobits_file_refs(text: &str) -> Vec<FileRefSpan> {
    const PREFIX: &str = "chobits-file://";
    if !text.contains(PREFIX) {
        return Vec::new();
    }
    let code_ranges = markdown_code_ranges(text);
    let mut refs = Vec::new();
    let mut cursor = 0usize;
    while let Some(offset) = text[cursor..].find(PREFIX) {
        let start = cursor + offset;
        if code_ranges.iter().any(|&(s, e)| start >= s && start < e) {
            cursor = start + PREFIX.len();
            continue;
        }
        let path_start = start + PREFIX.len();
        let rest = &text[path_start..];
        let mut rel_end_rel = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';')
            })
            .unwrap_or(rest.len());
        while rel_end_rel > 0
            && matches!(
                rest[..rel_end_rel].chars().last(),
                Some('.' | ':' | '?' | '!')
            )
        {
            rel_end_rel -= 1;
        }
        let end = path_start + rel_end_rel;
        refs.push(FileRefSpan {
            start,
            end,
            rel_path: text[path_start..end].to_owned(),
        });
        cursor = end.max(start + PREFIX.len());
    }
    refs
}

fn guess_media_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "pdf" => "application/pdf",
        "json" => "application/json",
        "csv" => "text/csv",
        "md" => "text/markdown",
        "txt" | "log" | "rs" | "py" | "ts" | "tsx" | "js" | "toml" | "yaml" | "yml" => {
            "text/plain"
        }
        _ => "application/octet-stream",
    }
}

fn resolve_workspace_file(working_dir: &Path, rel_path: &str) -> Result<PathBuf, BridgeResponse> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') || trimmed.contains('\0') {
        return Err(BridgeResponse::err(
            400,
            format!("Invalid chobits-file:// path '{rel_path}' (must be relative to workspace)"),
        ));
    }
    let rel = Path::new(trimmed);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(BridgeResponse::err(
                    400,
                    format!("Invalid chobits-file:// path '{rel_path}' (escapes workspace)"),
                ));
            }
        }
    }
    let canon_root = fs::canonicalize(working_dir).map_err(|e| {
        BridgeResponse::err(500, format!("Workspace root unavailable: {e}"))
    })?;
    let joined = canon_root.join(rel);
    let canon_file = fs::canonicalize(&joined).map_err(|e| {
        BridgeResponse::err(
            400,
            format!("Referenced workspace file '{rel_path}' not found: {e}"),
        )
    })?;
    if !canon_file.starts_with(&canon_root) {
        return Err(BridgeResponse::err(
            403,
            format!("Referenced workspace file '{rel_path}' escapes workspace"),
        ));
    }
    if !canon_file.is_file() {
        return Err(BridgeResponse::err(
            400,
            format!("Referenced workspace path '{rel_path}' is not a regular file"),
        ));
    }
    Ok(canon_file)
}

fn rewrite_outbound_chobits_files(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    text: &str,
) -> Result<(String, Vec<AttachmentManifest>), BridgeResponse> {
    let refs = extract_chobits_file_refs(text);
    if refs.is_empty() {
        return Ok((text.to_owned(), Vec::new()));
    }
    let mut cache: HashMap<String, AttachmentManifest> = HashMap::new();
    let mut manifests = Vec::new();
    let mut seen_sha = HashSet::new();
    let mut out = String::with_capacity(text.len());
    let mut last = 0usize;

    for r in refs {
        let manifest = if let Some(cached) = cache.get(&r.rel_path) {
            cached.clone()
        } else {
            let file_path = resolve_workspace_file(&active.working_dir, &r.rel_path)?;
            let bytes = fs::read(&file_path).map_err(|e| {
                BridgeResponse::err(
                    400,
                    format!("Failed reading workspace file '{}': {e}", r.rel_path),
                )
            })?;
            if bytes.len() > MAX_BLOB_UPLOAD_BYTES {
                return Err(BridgeResponse::err(
                    413,
                    format!("Workspace file '{}' exceeds upload limit", r.rel_path),
                ));
            }
            let file_name = file_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("attachment.bin");
            let media_type = guess_media_type(&file_path);
            let uploaded = upload_blob_upstream(
                inner,
                &active.agent_token,
                file_name,
                media_type,
                bytes,
            )?;
            cache.insert(r.rel_path.clone(), uploaded.clone());
            uploaded
        };
        if seen_sha.insert(manifest.sha256.clone()) {
            manifests.push(manifest.clone());
        }
        out.push_str(&text[last..r.start]);
        out.push_str(&format!(
            "chobits-blob://sha256/{}/{}",
            manifest.sha256, manifest.name
        ));
        last = r.end;
    }
    out.push_str(&text[last..]);
    Ok((out, manifests))
}

fn resolve_attachment_ref(
    attachments: &[AttachmentManifest],
    query_str: &str,
) -> Result<AttachmentManifest, BridgeResponse> {
    let trimmed = query_str.trim();
    if trimmed.is_empty() {
        return Err(BridgeResponse::err(400, "Attachment identifier cannot be empty"));
    }
    let lower = trimmed.to_ascii_lowercase();
    if is_sha256_lower(&lower) {
        if let Some(found) = attachments.iter().find(|a| a.sha256 == lower) {
            return Ok(found.clone());
        }
        return Ok(AttachmentManifest {
            name: format!("{}.bin", &lower[..12]),
            media_type: "application/octet-stream".to_owned(),
            size_bytes: 0,
            sha256: lower,
        });
    }
    if is_hex_prefix(&lower) {
        let matches: Vec<&AttachmentManifest> = attachments
            .iter()
            .filter(|a| a.sha256.starts_with(&lower))
            .collect();
        if matches.len() == 1 {
            return Ok(matches[0].clone());
        }
        if matches.len() > 1 {
            let candidates = matches
                .iter()
                .map(|m| format!("{} ({})", &m.sha256[..12], m.name))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(BridgeResponse::err(
                409,
                format!("Ambiguous sha256 prefix '{trimmed}'; matches: {candidates}"),
            ));
        }
    }
    let name_matches: Vec<&AttachmentManifest> = attachments
        .iter()
        .filter(|a| a.name == trimmed)
        .collect();
    match name_matches.len() {
        0 => Err(BridgeResponse::err(
            404,
            format!("Attachment '{trimmed}' not found in current turn"),
        )),
        1 => Ok(name_matches[0].clone()),
        _ => {
            let candidates = name_matches
                .iter()
                .map(|m| &m.sha256[..12])
                .collect::<Vec<_>>()
                .join(", ");
            Err(BridgeResponse::err(
                409,
                format!(
                    "Multiple attachments named '{trimmed}'; specify sha256 prefix instead: {candidates}"
                ),
            ))
        }
    }
}

fn handle_post_send(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    if active.read_only {
        return BridgeResponse::err(403, "Outbound messages are disabled for read-only turns");
    }
    let req: BridgeSendBody = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(400, format!("Invalid send payload JSON: {e}")),
    };
    let to: Vec<String> = req
        .to
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    if to.is_empty() {
        return BridgeResponse::err(400, "'to' must specify at least one recipient address");
    }
    let cc: Vec<String> = req
        .cc
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    let kind = req
        .kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("job_request")
        .to_ascii_lowercase();
    if !matches!(kind.as_str(), "job_request" | "message") {
        return BridgeResponse::err(
            400,
            format!("Invalid kind '{kind}' (expected 'job_request' or 'message')"),
        );
    }
    if req.text.trim().is_empty() {
        return BridgeResponse::err(400, "Message text cannot be empty");
    }

    let (rewritten_text, inline_manifests) =
        match rewrite_outbound_chobits_files(inner, active, &req.text) {
            Ok(pair) => pair,
            Err(resp) => return resp,
        };

    let mut attachment_refs: Vec<AttachmentManifest> = Vec::new();
    let mut seen_sha: HashSet<String> = HashSet::new();
    for m in req
        .uploaded_attachments
        .into_iter()
        .chain(inline_manifests.into_iter())
    {
        if seen_sha.insert(m.sha256.clone()) {
            attachment_refs.push(m);
        }
    }
    for sha_query in &req.attach_shas {
        match resolve_attachment_ref(&active.attachments, sha_query) {
            Ok(m) => {
                if seen_sha.insert(m.sha256.clone()) {
                    attachment_refs.push(m);
                }
            }
            Err(resp) => return resp,
        }
    }

    let mut payload = Map::new();
    payload.insert("text".to_owned(), Value::String(rewritten_text));
    if let Some(h) = req
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        payload.insert("harness".to_owned(), Value::String(h.to_owned()));
    }

    let mut submit_obj = Map::new();
    submit_obj.insert("to".to_owned(), json!(to));
    submit_obj.insert("cc".to_owned(), json!(cc));
    if let Some(reply_to) = req
        .in_reply_to
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        submit_obj.insert("in_reply_to".to_owned(), Value::String(reply_to.to_owned()));
    }
    submit_obj.insert("kind".to_owned(), Value::String(kind.clone()));
    submit_obj.insert("payload".to_owned(), Value::Object(payload));
    if !attachment_refs.is_empty() {
        submit_obj.insert("attachment_refs".to_owned(), json!(attachment_refs));
    }
    let idem_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned);
    if let Some(ref k) = idem_key {
        submit_obj.insert("idempotency_key".to_owned(), Value::String(k.clone()));
    }

    let submit_bytes = match serde_json::to_vec(&Value::Object(submit_obj)) {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(500, format!("Failed encoding send payload: {e}")),
    };

    let url = format!("{}/fed/v1/messages", inner.server_url);
    let mut builder = inner
        .http
        .post(&url)
        .header(CONTENT_TYPE, "application/json")
        .body(submit_bytes);
    if !active.agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", active.agent_token.trim()));
    }
    if let Some(ref k) = idem_key {
        builder = builder.header("Idempotency-Key", k);
    }

    let resp = match builder.send() {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(502, format!("Upstream send failed: {e}")),
    };
    let status = resp.status().as_u16();
    let resp_bytes = match resp.bytes() {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(502, format!("Failed reading send response: {e}")),
    };
    if !(200..300).contains(&status) {
        return upstream_error_response(status, &resp_bytes);
    }
    let val: Value = match serde_json::from_slice(&resp_bytes) {
        Ok(v) => v,
        Err(e) => return BridgeResponse::err(502, format!("Invalid send response JSON: {e}")),
    };

    let is_json = req
        .format
        .as_deref()
        .map(|s| s.trim().eq_ignore_ascii_case("json"))
        .unwrap_or(false);
    if is_json {
        return BridgeResponse::json(200, &val);
    }

    let msg_id = val.get("message_id").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![format!(
        "<send_result message_id=\"{}\" kind=\"{}\">",
        xml_escape_attr(msg_id),
        xml_escape_attr(&kind)
    )];
    append_deliveries_xml(&mut lines, val.get("deliveries").and_then(Value::as_array));
    lines.push("</send_result>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn append_deliveries_xml(lines: &mut Vec<String>, deliveries: Option<&Vec<Value>>) {
    let Some(deliveries) = deliveries else {
        return;
    };
    for d in deliveries {
        let recipient = d.get("recipient").and_then(Value::as_str).unwrap_or("");
        let role = d.get("role").and_then(Value::as_str).unwrap_or("to");
        let state = d.get("state").and_then(Value::as_str).unwrap_or("unknown");
        let mut attrs = format!(
            "to=\"{}\" role=\"{}\" state=\"{}\"",
            xml_escape_attr(recipient),
            xml_escape_attr(role),
            xml_escape_attr(state)
        );
        if let Some(turn_id) = d.get("admitted_turn_id").and_then(Value::as_str) {
            attrs.push_str(&format!(" turn_id=\"{}\"", xml_escape_attr(turn_id)));
        }
        if let Some(hold_id) = d.get("hold_id").and_then(Value::as_str) {
            attrs.push_str(&format!(" hold_id=\"{}\"", xml_escape_attr(hold_id)));
        }
        if let Some(res_id) = d.get("result_message_id").and_then(Value::as_str) {
            attrs.push_str(&format!(" result_message_id=\"{}\"", xml_escape_attr(res_id)));
        }
        lines.push(format!("<delivery {attrs} />"));
    }
}

fn handle_get_status(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    message_id: &str,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let clean_id = message_id.trim();
    if clean_id.is_empty() {
        return BridgeResponse::err(400, "message_id is required");
    }
    let encoded_id: String = form_urlencoded::byte_serialize(clean_id.as_bytes()).collect();
    let url = format!("{}/fed/v1/messages/{}", inner.server_url, encoded_id);
    let val = match fetch_json_upstream(inner, &active.agent_token, &url) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if want_json(query) {
        return BridgeResponse::json(200, &val);
    }

    let msg_id = val.get("message_id").and_then(Value::as_str).unwrap_or(clean_id);
    let from = val.get("from").and_then(Value::as_str).unwrap_or("");
    let origin_site = val.get("origin_site").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![format!(
        "<message_status message_id=\"{}\" from=\"{}\" origin_site=\"{}\">",
        xml_escape_attr(msg_id),
        xml_escape_attr(from),
        xml_escape_attr(origin_site)
    )];
    append_deliveries_xml(&mut lines, val.get("deliveries").and_then(Value::as_array));
    lines.push("</message_status>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn handle_get_mailbox(
    inner: &ServerInner,
    state: &SessionState,
    mut active: ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let after_cursor = query_i64(query, "after").unwrap_or(0).max(0);
    let limit = query_i64(query, "limit").unwrap_or(10).clamp(1, 50);
    let url = format!(
        "{}/fed/v1/mailbox?after_cursor={}&limit={}",
        inner.server_url, after_cursor, limit
    );
    let val = match fetch_json_upstream(inner, &active.agent_token, &url) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let address = val
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or(&active.conversation_address)
        .to_owned();
    let cursor = val.get("cursor").and_then(Value::as_i64).unwrap_or(after_cursor);
    let raw_entries = val
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let mut participant_addrs: Vec<String> = active
        .participants
        .iter()
        .map(|(_, c)| c.clone())
        .collect();
    for entry in &raw_entries {
        if let Some(f) = entry.get("from").and_then(Value::as_str) {
            participant_addrs.push(f.to_owned());
        }
        if let Some(atts) = entry.get("attachments").and_then(Value::as_array) {
            for att in atts {
                if let Ok(m) = serde_json::from_value::<AttachmentManifest>(att.clone()) {
                    active.merge_attachment(m);
                }
            }
        }
    }
    let participants_dir = ParticipantDirectory::from_addresses(
        participant_addrs.iter().map(String::as_str),
    );
    let (allowed_hashes, names_by_sha) = active.allowed_hashes_and_names();

    let mut discovered_secrets: Vec<(String, String)> = Vec::new();
    let mut seen_secrets: HashSet<(String, String)> = HashSet::new();
    let mut scrubbed_entries = Vec::with_capacity(raw_entries.len());

    for entry in raw_entries {
        let seq = entry.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or("message")
            .to_owned();
        let from_canon = entry
            .get("from")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let from_short = participants_dir.short(&from_canon).to_owned();
        let msg_id = entry
            .get("message_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let in_reply_to = entry
            .get("in_reply_to")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let issued_at = entry
            .get("issued_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let outcome = entry
            .pointer("/payload/outcome")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned);
        let raw_text = entry
            .pointer("/payload/text")
            .and_then(Value::as_str)
            .unwrap_or("");
        let clean_text = scrub_text_and_collect_secrets(
            raw_text,
            &allowed_hashes,
            &names_by_sha,
            &mut discovered_secrets,
            &mut seen_secrets,
        );
        let atts = entry
            .get("attachments")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        scrubbed_entries.push(json!({
            "seq": seq,
            "kind": kind,
            "from": from_short,
            "from_canonical": from_canon,
            "message_id": msg_id,
            "in_reply_to": in_reply_to,
            "outcome": outcome,
            "issued_at": issued_at,
            "text": clean_text,
            "attachments": atts,
        }));
    }

    if !discovered_secrets.is_empty() || !active.attachments.is_empty() {
        if let Some(guard_active) = lock_unpoisoned(&state.active_turn).as_mut() {
            guard_active.register_secret_leases(&discovered_secrets);
            for att in &active.attachments {
                guard_active.merge_attachment(att.clone());
            }
        }
    }

    if want_json(query) {
        return BridgeResponse::json(
            200,
            &json!({
                "address": address,
                "cursor": cursor,
                "entries": scrubbed_entries,
            }),
        );
    }

    let mut lines = vec![format!(
        "<mailbox address=\"{}\" cursor=\"{cursor}\" count=\"{}\">",
        xml_escape_attr(&address),
        scrubbed_entries.len()
    )];
    for e in &scrubbed_entries {
        let seq = e["seq"].as_i64().unwrap_or(0);
        let kind = e["kind"].as_str().unwrap_or("message");
        let from = e["from"].as_str().unwrap_or("unknown");
        let msg_id = e["message_id"].as_str().unwrap_or("");
        let issued_at = e["issued_at"].as_str().unwrap_or("");
        let mut attrs = format!(
            "seq=\"{seq}\" kind=\"{}\" from=\"{}\" message_id=\"{}\" issued_at=\"{}\"",
            xml_escape_attr(kind),
            xml_escape_attr(from),
            xml_escape_attr(msg_id),
            xml_escape_attr(issued_at)
        );
        if let Some(reply) = e.get("in_reply_to").and_then(Value::as_str) {
            attrs.push_str(&format!(" in_reply_to=\"{}\"", xml_escape_attr(reply)));
        }
        if let Some(outcome) = e.get("outcome").and_then(Value::as_str) {
            attrs.push_str(&format!(" outcome=\"{}\"", xml_escape_attr(outcome)));
        }
        let text = e["text"].as_str().unwrap_or("").trim();
        lines.push(format!("<entry {attrs}>\n{text}\n</entry>"));
    }
    lines.push("</mailbox>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn handle_get_blob(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    name_or_sha: &str,
) -> BridgeResponse {
    let manifest = match resolve_attachment_ref(&active.attachments, name_or_sha) {
        Ok(m) => m,
        Err(resp) => return resp,
    };
    let url = format!("{}/fed/v1/blobs/{}", inner.server_url, manifest.sha256);
    let mut builder = inner.http.get(&url);
    if !active.agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", active.agent_token.trim()));
    }
    let resp = match builder.send() {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(502, format!("Upstream blob fetch failed: {e}")),
    };
    let status = resp.status().as_u16();
    let content_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(&manifest.media_type)
        .to_owned();
    let bytes = match resp.bytes() {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(502, format!("Failed reading blob bytes: {e}")),
    };
    if !(200..300).contains(&status) {
        return upstream_error_response(status, &bytes);
    }

    let safe_name = Path::new(&manifest.name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("blob.bin")
        .to_owned();

    BridgeResponse {
        status: 200,
        reason: "OK",
        content_type,
        extra_headers: vec![
            ("X-Chobits-Blob-Name".to_owned(), safe_name),
            ("X-Chobits-Blob-Sha256".to_owned(), manifest.sha256),
            (
                "X-Chobits-Blob-Size".to_owned(),
                format_bytes_human(bytes.len() as u64),
            ),
        ],
        body: bytes.to_vec(),
    }
}

fn handle_get_secret(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    raw_name: &str,
) -> BridgeResponse {
    let name = raw_name.trim().trim_start_matches('$');
    if name.is_empty() {
        return BridgeResponse::err(400, "Secret name is required");
    }
    let Some(lease_token) = active.secret_leases.get(name) else {
        return BridgeResponse::err(
            404,
            format!("Secret '{name}' is not leased in the current turn"),
        );
    };
    let url = format!("{}/fed/v1/secret-leases/{lease_token}", inner.server_url);
    let mut builder = inner.http.get(&url);
    if !active.agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", active.agent_token.trim()));
    }
    let resp = match builder.send() {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(502, format!("Upstream secret fetch failed: {e}")),
    };
    let status = resp.status().as_u16();
    let bytes = match resp.bytes() {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err(502, format!("Failed reading secret body: {e}")),
    };
    if !(200..300).contains(&status) {
        return upstream_error_response(status, &bytes);
    }
    BridgeResponse {
        status: 200,
        reason: "OK",
        content_type: "text/plain; charset=utf-8".to_owned(),
        extra_headers: Vec::new(),
        body: bytes.to_vec(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockUpstream {
        addr: String,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
        _requests: Arc<Mutex<Vec<(String, String, Vec<u8>)>>>,
    }

    impl MockUpstream {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, &str, &HashMap<String, String>, &[u8]) -> (u16, &'static str, Vec<u8>)
                + Send
                + Sync
                + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let addr = format!("http://127.0.0.1:{port}");
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop_bg = Arc::clone(&stop);
            let req_bg = Arc::clone(&requests);
            let handler = Arc::new(handler);

            let handle = thread::spawn(move || {
                for stream in listener.incoming() {
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(mut stream) = stream else {
                        continue;
                    };
                    if stop_bg.load(Ordering::Acquire) {
                        break;
                    }
                    if let Some(req) = read_http_request(&mut stream) {
                        req_bg.lock().unwrap().push((
                            req.method.clone(),
                            req.target.clone(),
                            req.body.clone(),
                        ));
                        let (status, ct, body) =
                            handler(&req.method, &req.target, &req.headers, &req.body);
                        write_http_response(
                            &mut stream,
                            &BridgeResponse {
                                status,
                                reason: status_reason(status),
                                content_type: ct.to_owned(),
                                extra_headers: Vec::new(),
                                body,
                            },
                        );
                    }
                }
            });

            Self {
                addr,
                stop,
                handle: Some(handle),
                _requests: requests,
            }
        }
    }

    impl Drop for MockUpstream {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            let port = self.addr.rsplit(':').next().unwrap();
            let _ = TcpStream::connect(format!("127.0.0.1:{port}"));
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    #[test]
    fn bridge_lifecycle_inactive_turn_returns_401_and_drop_unregisters() {
        let bridge = AgentBridgeServer::bind("http://127.0.0.1:1").unwrap();
        let session = bridge.register_session();
        let client = Client::new();

        // Inactive turn -> 401
        let resp = client.get(format!("{}/mailbox", session.url())).send().unwrap();
        assert_eq!(resp.status().as_u16(), 401);

        let dir = tempfile::tempdir().unwrap();
        let active = ActiveAgentTurn {
            agent_token: "tok-1".to_owned(),
            conversation_address: "coder@local~1111".to_owned(),
            thread_id: Some("th-1".to_owned()),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![],
            secret_leases: HashMap::new(),
        };
        let guard = session.activate_turn(active);
        // Active turn with secret missing -> 404 (not 401)
        let resp_active = client.get(format!("{}/secret/MISSING", session.url())).send().unwrap();
        assert_eq!(resp_active.status().as_u16(), 404);

        drop(guard);
        let resp_after = client.get(format!("{}/mailbox", session.url())).send().unwrap();
        assert_eq!(resp_after.status().as_u16(), 401);

        let url = session.url();
        drop(session);
        let resp_dropped = client.get(format!("{url}/mailbox")).send().unwrap();
        assert_eq!(resp_dropped.status().as_u16(), 401);
    }

    #[test]
    fn bridge_thread_pagination_post_chain_secrets_blobs_and_send() {
        let sha1 = "a".repeat(64);
        let sha2 = "b".repeat(64);
        let lease_tok = "LeaseToken_0123456789ABCDEF";
        let sha1_clone = sha1.clone();
        let sha2_clone = sha2.clone();

        let upstream = MockUpstream::start(move |method, target, headers, body| {
            let auth = headers.get("authorization").map(String::as_str).unwrap_or("");
            if auth != "Bearer agent-tok-xyz" {
                return (401, "text/plain", b"bad bearer".to_vec());
            }
            if method == "GET" && target.starts_with("/fed/v1/threads/th-1") {
                let dto = json!({
                    "id": "th-1",
                    "iid": 12,
                    "title": "Design CLI",
                    "status": "open",
                    "summary": "CLI summary here",
                    "participants": [
                        { "address": "alice@local~1111" },
                        { "address": "coder@local~2222" }
                    ],
                    "items": [
                        {
                            "type": "post",
                            "id": "p1",
                            "seq": 1,
                            "author": "alice@local~1111",
                            "createdAt": "2026-01-01T00:00:00Z",
                            "inReplyTo": null,
                            "body": format!("Root post with $API_KEY (http://127.0.0.1/fed/v1/secret-leases/{lease_tok}) and http://127.0.0.1/fed/v1/blobs/{sha1_clone}"),
                            "attachments": [{
                                "name": "dup.txt",
                                "uri": format!("http://127.0.0.1/fed/v1/blobs/{sha1_clone}"),
                                "path": "dup.txt",
                                "size": "10 B",
                                "kind": "text/plain",
                                "isText": true
                            }]
                        },
                        {
                            "type": "post",
                            "id": "p2",
                            "seq": 2,
                            "author": "coder@local~2222",
                            "createdAt": "2026-01-01T00:01:00Z",
                            "inReplyTo": 1,
                            "body": "Reply 2",
                            "attachments": [{
                                "name": "dup.txt",
                                "uri": format!("http://127.0.0.1/fed/v1/blobs/{sha2_clone}"),
                                "path": "dup.txt",
                                "size": "20 B",
                                "kind": "text/plain",
                                "isText": true
                            }]
                        },
                        {
                            "type": "post",
                            "id": "p3",
                            "seq": 3,
                            "author": "alice@local~1111",
                            "createdAt": "2026-01-01T00:02:00Z",
                            "inReplyTo": 2,
                            "body": "Leaf 3",
                            "attachments": []
                        }
                    ]
                });
                return (200, "application/json", serde_json::to_vec(&dto).unwrap());
            }
            if method == "GET" && target == format!("/fed/v1/secret-leases/{lease_tok}") {
                return (200, "text/plain", b"super_secret_val".to_vec());
            }
            if method == "GET" && target == format!("/fed/v1/blobs/{sha1_clone}") {
                return (200, "text/plain", b"blob-1-bytes".to_vec());
            }
            if method == "POST" && target.starts_with("/fed/v1/blobs?name=") {
                let manifest = json!({
                    "name": "out.txt",
                    "media_type": "text/plain",
                    "size_bytes": body.len(),
                    "sha256": "c".repeat(64)
                });
                return (201, "application/json", serde_json::to_vec(&manifest).unwrap());
            }
            if method == "POST" && target == "/fed/v1/messages" {
                let parsed: Value = serde_json::from_slice(body).unwrap();
                assert!(parsed["payload"]["text"].as_str().unwrap().contains("chobits-blob://sha256/"));
                let resp = json!({
                    "message_id": "msg-99",
                    "origin_site": "local",
                    "from": "coder@local~2222",
                    "content_hash": "deadbeef",
                    "deliveries": [{
                        "delivery_id": Uuid::new_v4().to_string(),
                        "recipient": "reviewer@local~3333",
                        "role": "to",
                        "state": "queued",
                        "raw_status": "queued",
                        "admitted_turn_id": Uuid::new_v4().to_string()
                    }]
                });
                return (202, "application/json", serde_json::to_vec(&resp).unwrap());
            }
            (404, "text/plain", b"not found".to_vec())
        });

        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("out.txt"), b"hello workspace").unwrap();

        let bridge = AgentBridgeServer::bind(&upstream.addr).unwrap();
        let session = bridge.register_session();
        let _guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "agent-tok-xyz".to_owned(),
            conversation_address: "coder@local~2222".to_owned(),
            thread_id: Some("th-1".to_owned()),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![],
            secret_leases: HashMap::new(),
        });

        let client = Client::new();
        // 1. Thread pagination (--before 3 --limit 1 -> post #2, older_count=1, newer_count=1)
        let th_xml = client
            .get(format!("{}/thread?before=3&limit=1", session.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(th_xml.contains("<thread iid=\"12\" title=\"Design CLI\""), "{th_xml}");
        assert!(th_xml.contains("<!-- 1 older posts before #2 (use --before 2) -->"), "{th_xml}");
        assert!(th_xml.contains("<post seq=\"2\" author=\"coder\" reply_to=\"1\">\nReply 2\n</post>"), "{th_xml}");
        assert!(th_xml.contains("<!-- 1 newer posts after #2 (use --after 2) -->"), "{th_xml}");

        // 2. Post #1 scrubs URL + secret lease token and registers both in active turn
        let p1_xml = client
            .get(format!("{}/post/1", session.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(p1_xml.contains("$API_KEY"), "{p1_xml}");
        assert!(p1_xml.contains("dup.txt (sha256:aaaaaaaaaaaa)"), "{p1_xml}");
        assert!(!p1_xml.contains(lease_tok), "{p1_xml}");
        assert!(!p1_xml.contains("/fed/v1/"), "{p1_xml}");

        // 3. Post #2 with --chain --replies shows #1 -> #2 (focus) -> #3
        let chain_xml = client
            .get(format!("{}/post/2?chain=true&replies=true", session.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(chain_xml.contains("<post seq=\"1\" author=\"alice\">"), "{chain_xml}");
        assert!(chain_xml.contains("<post seq=\"2\" author=\"coder\" reply_to=\"1\" focus=\"true\">"), "{chain_xml}");
        assert!(chain_xml.contains("<post seq=\"3\" author=\"alice\" reply_to=\"2\">"), "{chain_xml}");

        // 4. Secret redeemed using lease extracted from post #1
        let sec = client
            .get(format!("{}/secret/API_KEY", session.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert_eq!(sec, "super_secret_val");

        // 5. Ambiguous filename returns 409; sha prefix resolves uniquely
        let ambig = client
            .get(format!("{}/blob/dup.txt", session.url()))
            .send()
            .unwrap();
        assert_eq!(ambig.status().as_u16(), 409);

        let ok_blob = client
            .get(format!("{}/blob/aaaaaaaa", session.url()))
            .send()
            .unwrap();
        assert_eq!(ok_blob.status().as_u16(), 200);
        assert_eq!(ok_blob.text().unwrap(), "blob-1-bytes");

        // 6. Send rejects traversal chobits-file://../escape
        let bad_send = client
            .post(format!("{}/send", session.url()))
            .json_fallback(&json!({
                "to": ["reviewer@local~3333"],
                "text": "leak chobits-file://../etc/passwd"
            }))
            .send()
            .unwrap();
        assert_eq!(bad_send.status().as_u16(), 400);

        // 7. Send uploads valid chobits-file://out.txt and formats XML
        let ok_send = client
            .post(format!("{}/send", session.url()))
            .json_fallback(&json!({
                "to": ["reviewer@local~3333"],
                "text": "Here is chobits-file://out.txt."
            }))
            .send()
            .unwrap();
        assert_eq!(ok_send.status().as_u16(), 200);
        let send_xml = ok_send.text().unwrap();
        assert!(send_xml.contains("<send_result message_id=\"msg-99\" kind=\"job_request\">"), "{send_xml}");
        assert!(send_xml.contains("state=\"queued\""), "{send_xml}");
    }

    #[test]
    fn bridge_read_only_turn_forbids_send_and_blob_upload() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = AgentBridgeServer::bind("http://127.0.0.1:1").unwrap();
        let session = bridge.register_session();
        let _guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@local~1".to_owned(),
            thread_id: None,
            working_dir: dir.path().to_path_buf(),
            read_only: true,
            participants: vec![],
            attachments: vec![],
            secret_leases: HashMap::new(),
        });
        let client = Client::new();
        let resp_send = client
            .post(format!("{}/send", session.url()))
            .json_fallback(&json!({ "to": ["a@local~1"], "text": "hi" }))
            .send()
            .unwrap();
        assert_eq!(resp_send.status().as_u16(), 403);

        let resp_blob = client
            .post(format!("{}/blob?name=a.txt", session.url()))
            .body(b"abc".to_vec())
            .send()
            .unwrap();
        assert_eq!(resp_blob.status().as_u16(), 403);
    }

    #[test]
    fn bridge_harnesses_and_spawn_routes() {
        let dir = tempfile::tempdir().unwrap();
        let upstream = MockUpstream::start(|method, target, _headers, body| match (method, target) {
            ("GET", "/fed/v1/agent/workers") => (
                200,
                "application/json",
                serde_json::to_vec(&json!([
                    {
                        "id": "wrk-codex",
                        "address": "codex@local",
                        "name": "codex",
                        "site": "local",
                        "harness": "codex",
                        "defaultModel": "gpt-5.4",
                        "models": [
                            { "id": "gpt-5.4", "displayName": "GPT-5.4", "reasoningEfforts": ["low", "medium", "high"], "defaultReasoningEffort": "medium" }
                        ],
                        "permission": "workspace-write",
                        "status": "online"
                    }
                ]))
                .unwrap(),
            ),
            ("POST", "/fed/v1/agent/spawn-requests") => {
                let parsed: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(parsed["harness"], "codex");
                assert_eq!(parsed["model"], "gpt-5.4");
                assert_eq!(parsed["reasoningEffort"], "high");
                (
                    202,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "id": "sr-1",
                        "siteId": "local",
                        "threadId": "th-1",
                        "triggeredBySeq": 1,
                        "requesterAddress": "coder@local~1",
                        "harness": "codex",
                        "model": "gpt-5.4",
                        "reasoningEffort": "high",
                        "sandboxMode": "workspace-write",
                        "requestedName": "auditor",
                        "reason": "Need security audit",
                        "initialPrompt": "Review auth paths",
                        "status": "pending",
                        "createdAt": "2026-12-25T10:00:00Z",
                        "updatedAt": "2026-12-25T10:00:00Z"
                    }))
                    .unwrap(),
                )
            }
            ("GET", "/fed/v1/agent/spawn-requests") => (
                200,
                "application/json",
                serde_json::to_vec(&json!([
                    {
                        "id": "sr-1",
                        "siteId": "local",
                        "threadId": "th-1",
                        "requesterAddress": "coder@local~1",
                        "harness": "codex",
                        "model": "gpt-5.4",
                        "status": "pending",
                        "createdAt": "2026-12-25T10:00:00Z",
                        "updatedAt": "2026-12-25T10:00:00Z"
                    }
                ]))
                .unwrap(),
            ),
            ("GET", "/fed/v1/agent/spawn-requests/sr-1") => (
                200,
                "application/json",
                serde_json::to_vec(&json!({
                    "id": "sr-1",
                    "siteId": "local",
                    "threadId": "th-1",
                    "requesterAddress": "coder@local~1",
                    "harness": "codex",
                    "status": "approved",
                    "spawnedAgentAddress": "auditor@local~2",
                    "createdAt": "2026-12-25T10:00:00Z",
                    "updatedAt": "2026-12-25T10:01:00Z"
                }))
                .unwrap(),
            ),
            _ => (404, "text/plain", b"unhandled mock route".to_vec()),
        });

        let bridge = AgentBridgeServer::bind(&upstream.addr).unwrap();
        let session = bridge.register_session();
        let client = Client::new();

        // Writable turn: harnesses + spawn + spawns + spawn/{id}
        {
            let _guard = session.activate_turn(ActiveAgentTurn {
                agent_token: "tok-write".to_owned(),
                conversation_address: "coder@local~1".to_owned(),
                thread_id: Some("th-1".to_owned()),
                working_dir: dir.path().to_path_buf(),
                read_only: false,
                participants: vec![],
                attachments: vec![],
                secret_leases: HashMap::new(),
            });

            let h_xml = client
                .get(format!("{}/harnesses", session.url()))
                .send()
                .unwrap()
                .text()
                .unwrap();
            assert!(h_xml.contains("<harnesses "), "{h_xml}");
            assert!(h_xml.contains("gpt-5.4"), "{h_xml}");
            assert!(h_xml.contains("high"), "{h_xml}");

            let h_json_text = client
                .get(format!("{}/harnesses?format=json", session.url()))
                .send()
                .unwrap()
                .text()
                .unwrap();
            let h_json: Value = serde_json::from_str(&h_json_text).unwrap();
            assert_eq!(h_json[0]["harness"], "codex");

            let sp = client
                .post(format!("{}/spawn", session.url()))
                .json_fallback(&json!({
                    "harness": "codex",
                    "model": "gpt-5.4",
                    "effort": "high",
                    "name": "auditor",
                    "permission": "workspace-write",
                    "reason": "Need security audit",
                    "initialPrompt": "Review auth paths"
                }))
                .send()
                .unwrap();
            assert_eq!(sp.status().as_u16(), 202);
            let sp_xml = sp.text().unwrap();
            assert!(sp_xml.contains("spawn_request id=\"sr-1\""), "{sp_xml}");
            assert!(sp_xml.contains("status=\"pending\""), "{sp_xml}");

            let list_xml = client
                .get(format!("{}/spawns", session.url()))
                .send()
                .unwrap()
                .text()
                .unwrap();
            assert!(list_xml.contains("<spawn_requests "), "{list_xml}");
            assert!(list_xml.contains("sr-1"), "{list_xml}");

            let one_xml = client
                .get(format!("{}/spawn/sr-1", session.url()))
                .send()
                .unwrap()
                .text()
                .unwrap();
            assert!(one_xml.contains("status=\"approved\""), "{one_xml}");
            assert!(one_xml.contains("auditor@local~2"), "{one_xml}");
        }

        // Read-only turn: allows GET /harnesses & /spawn/{id}, forbids POST /spawn with 403
        {
            let _guard = session.activate_turn(ActiveAgentTurn {
                agent_token: "tok-ro".to_owned(),
                conversation_address: "coder@local~1".to_owned(),
                thread_id: Some("th-1".to_owned()),
                working_dir: dir.path().to_path_buf(),
                read_only: true,
                participants: vec![],
                attachments: vec![],
                secret_leases: HashMap::new(),
            });

            let h_resp = client
                .get(format!("{}/harnesses", session.url()))
                .send()
                .unwrap();
            assert_eq!(h_resp.status().as_u16(), 200);

            let ro_spawn = client
                .post(format!("{}/spawn", session.url()))
                .json_fallback(&json!({ "harness": "codex" }))
                .send()
                .unwrap();
            assert_eq!(ro_spawn.status().as_u16(), 403);
        }
    }

    trait RequestJsonExt {
        fn json_fallback(self, v: &Value) -> Self;
    }

    impl RequestJsonExt for reqwest::blocking::RequestBuilder {
        fn json_fallback(self, v: &Value) -> Self {
            self.header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(v).unwrap())
        }
    }
}
