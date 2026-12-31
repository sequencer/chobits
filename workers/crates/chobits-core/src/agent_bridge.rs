//! Per-child loopback HTTP bridge backing the `erza` v3 CLI.
//!
//! Each harness receives `CHOBITS_AGENT_URL_FILE` pointing at `<dir>/url` in a
//! private `0700` directory. With `--fs-isolate` the directory is mounted read-only.
//! On every claimed turn the worker mints a fresh unguessable per-attempt token,
//! atomically writes `http://127.0.0.1:<port>/agent/<attempt_token>` (`0600`) to
//! the URL file, binds the turn's credentials in memory, and revokes the token and
//! removes the file on turn completion via RAII guard so credentials never appear
//! in prompts or child environment variables.

use crate::artifacts::{
    CHUNK_SIZE, DEFAULT_MAX_EXTRACT_BYTES, DEFAULT_MAX_EXTRACT_ENTRIES, Sha256Hasher,
    extract_tar_zst_safe, hash_file_streaming, package_directory_tar_zst, validate_rel_components,
    validate_single_file_for_upload, write_file_noreplace_in_workspace,
};
use crate::checkpoint::SecretRedactor;
use crate::config::realpath_best_effort;
use crate::prompt::{
    ParticipantDirectory, rewrite_secrets_for_cli,
    unique_attachments, xml_escape, xml_escape_attr,
};
use crate::runtime::TurnContext;
use crate::types::{AttachmentManifest, ThreadRef};
use regex::Regex;
use reqwest::blocking::{Body, Client};
use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use url::{Url, form_urlencoded};
use uuid::Uuid;

/// Legacy environment variable carrying the per-child loopback agent bridge URL.
pub const AGENT_BRIDGE_URL_ENV: &str = "CHOBITS_AGENT_URL";
/// Environment variable pointing to the per-attempt loopback agent bridge URL file (`0600`).
pub const AGENT_BRIDGE_URL_FILE_ENV: &str = "CHOBITS_AGENT_URL_FILE";

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_JSON_BODY_BYTES: usize = 4 * 1024 * 1024;
const DEFAULT_MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024; // 512 MiB
const SOCKET_IO_TIMEOUT: Duration = Duration::from_secs(60);
const UPSTREAM_HTTP_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_IDEMPOTENT_RETRIES: usize = 3;

static HTTP_SECRET_URL_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\$([A-Za-z_][A-Za-z0-9_]*)\s*\((?:https?://[^\s\)]+)?/(?:fed|api|agent)/v1/secret-leases/([A-Za-z0-9_-]{16,128})\)"#,
    )
    .expect("HTTP_SECRET_URL_RE must compile")
});

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_sha256_lower(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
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

/// Active turn credentials and thread binding scoped to one [`AgentSessionHandle`].
#[derive(Debug, Clone)]
pub struct ActiveAgentTurn {
    pub agent_token: String,
    pub conversation_address: String,
    pub thread: ThreadRef,
    pub working_dir: PathBuf,
    pub read_only: bool,
    pub participants: Vec<(String, String)>,
    pub attachments: Vec<AttachmentManifest>,
    pub redactor: SecretRedactor,
}

impl ActiveAgentTurn {
    /// Construct active turn state strictly from a claimed v3 [`TurnContext`].
    pub fn from_turn_context(ctx: &TurnContext, read_only: bool) -> Self {
        let snap = &ctx.claimed.input_snapshot;
        let participants_dir = ParticipantDirectory::from_claimed(&ctx.claimed);
        let attachments = unique_attachments(snap);

        let effective_ro = read_only
            || ctx.is_btw()
            || ctx.effective_permission.eq_ignore_ascii_case("read-only");

        Self {
            agent_token: ctx.agent_token.clone(),
            conversation_address: ctx.conversation_address.clone(),
            thread: ctx.claimed.thread.clone(),
            working_dir: realpath_best_effort(&ctx.working_dir),
            read_only: effective_ro,
            participants: participants_dir.ordered().to_vec(),
            attachments,
            redactor: ctx.secret_redactor(),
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
            if existing.format.is_none() {
                existing.format = att.format;
            }
            if existing.file_count.is_none() {
                existing.file_count = att.file_count;
            }
            if existing.base_commit.is_none() {
                existing.base_commit = att.base_commit;
            }
            return;
        }
        self.attachments.push(AttachmentManifest {
            sha256: sha,
            ..att
        });
    }
}

struct AttemptSlot {
    token: String,
    active_turn: Mutex<Option<ActiveAgentTurn>>,
}

impl AttemptSlot {
    fn new(token: String, turn: ActiveAgentTurn) -> Self {
        Self {
            token,
            active_turn: Mutex::new(Some(turn)),
        }
    }
}

struct ServerInner {
    port: u16,
    server_url: String,
    max_blob_bytes: u64,
    http: Client,
    stop: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<AttemptSlot>>>,
}

/// Loopback HTTP/1.1 server (`127.0.0.1:0`) routing `/agent/<attempt_token>/*` per active turn.
pub struct AgentBridgeServer {
    inner: Arc<ServerInner>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

impl AgentBridgeServer {
    pub fn bind(server_url: impl Into<String>) -> io::Result<Arc<Self>> {
        Self::bind_with_max_blob_bytes(server_url, DEFAULT_MAX_BLOB_BYTES)
    }

    pub fn bind_with_max_blob_bytes(
        server_url: impl Into<String>,
        max_blob_bytes: u64,
    ) -> io::Result<Arc<Self>> {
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
            max_blob_bytes: max_blob_bytes.max(1),
            http,
            stop: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
        });
        // Bounded worker pool instead of unbounded thread::spawn per connection (R19).
        const BRIDGE_WORKERS: usize = 8;
        const BRIDGE_QUEUE_CAP: usize = 64;
        let (tx, rx) = std::sync::mpsc::sync_channel::<std::net::TcpStream>(BRIDGE_QUEUE_CAP);
        let shared_rx = Arc::new(Mutex::new(rx));
        for worker_idx in 0..BRIDGE_WORKERS {
            let rx_c = Arc::clone(&shared_rx);
            let inner_w = Arc::clone(&inner);
            let _ = thread::Builder::new()
                .name(format!("erza-bridge-w{worker_idx}"))
                .spawn(move || loop {
                    let stream = {
                        let guard = match rx_c.lock() {
                            Ok(g) => g,
                            Err(_) => break,
                        };
                        match guard.recv() {
                            Ok(s) => s,
                            Err(_) => break,
                        }
                    };
                    if inner_w.stop.load(Ordering::Acquire) {
                        break;
                    }
                    handle_connection(stream, &inner_w);
                });
        }
        let inner_bg = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("erza-bridge".to_owned())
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
                    let _ = tx.try_send(stream);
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

    pub fn register_session(self: &Arc<Self>) -> AgentSessionHandle {
        let url_dir = create_private_bridge_dir().unwrap_or_else(|e| {
            panic!("Failed to create private agent bridge directory: {e}")
        });
        AgentSessionHandle {
            server: Arc::clone(self),
            url_dir,
            current_slot: Arc::new(Mutex::new(None)),
        }
    }
}

fn create_private_bridge_dir() -> io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!("chobits-bridge-{}", Uuid::new_v4()));
    fs::create_dir(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

fn write_url_file_atomic(url_dir: &Path, url: &str) -> io::Result<PathBuf> {
    let final_path = url_dir.join("url");
    let tmp_path = url_dir.join(format!(".url.tmp-{}", Uuid::new_v4()));
    {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp_path)?;
        f.write_all(url.as_bytes())?;
        f.write_all(b"\n")?;
        f.flush()?;
    }
    if let Err(e) = fs::rename(&tmp_path, &final_path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(final_path)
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
///
/// Owns a private `0700` directory containing a per-attempt `0600` `url` file.
/// No static bearer URL is placed in child environment variables.
pub struct AgentSessionHandle {
    server: Arc<AgentBridgeServer>,
    url_dir: PathBuf,
    current_slot: Arc<Mutex<Option<Arc<AttemptSlot>>>>,
}

impl AgentSessionHandle {
    pub fn url_file_dir(&self) -> &Path {
        &self.url_dir
    }

    pub fn url_file_path(&self) -> PathBuf {
        self.url_dir.join("url")
    }

    pub fn apply_env(&self, env: &mut HashMap<String, String>) {
        env.remove(AGENT_BRIDGE_URL_ENV);
        env.insert(
            AGENT_BRIDGE_URL_FILE_ENV.to_owned(),
            self.url_file_path().to_string_lossy().into_owned(),
        );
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

    pub fn activate_turn(&self, turn: ActiveAgentTurn) -> ActiveTurnGuard {
        let token = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let url = format!("http://127.0.0.1:{}/agent/{token}", self.server.port());
        let slot = Arc::new(AttemptSlot::new(token.clone(), turn));
        let prev = lock_unpoisoned(&self.current_slot).replace(Arc::clone(&slot));
        {
            let mut sessions = lock_unpoisoned(&self.server.inner.sessions);
            if let Some(old) = prev {
                *lock_unpoisoned(&old.active_turn) = None;
                sessions.remove(&old.token);
            }
            sessions.insert(token, Arc::clone(&slot));
        }
        let url_file_path = write_url_file_atomic(&self.url_dir, &url).unwrap_or_else(|e| {
            let mut sessions = lock_unpoisoned(&self.server.inner.sessions);
            sessions.remove(&slot.token);
            panic!("Failed to write per-attempt agent bridge URL file: {e}")
        });
        ActiveTurnGuard {
            server: Arc::clone(&self.server),
            slot,
            current_slot: Arc::clone(&self.current_slot),
            url_file_path,
        }
    }
}

impl Drop for AgentSessionHandle {
    fn drop(&mut self) {
        if let Some(slot) = lock_unpoisoned(&self.current_slot).take() {
            *lock_unpoisoned(&slot.active_turn) = None;
            lock_unpoisoned(&self.server.inner.sessions).remove(&slot.token);
        }
        let _ = fs::remove_dir_all(&self.url_dir);
    }
}

/// RAII guard revoking the per-attempt token and removing the URL file when a turn ends.
pub struct ActiveTurnGuard {
    server: Arc<AgentBridgeServer>,
    slot: Arc<AttemptSlot>,
    current_slot: Arc<Mutex<Option<Arc<AttemptSlot>>>>,
    url_file_path: PathBuf,
}

impl ActiveTurnGuard {
    pub fn url(&self) -> String {
        format!(
            "http://127.0.0.1:{}/agent/{}",
            self.server.port(),
            self.slot.token
        )
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        *lock_unpoisoned(&self.slot.active_turn) = None;
        lock_unpoisoned(&self.server.inner.sessions).remove(&self.slot.token);
        let mut cur = lock_unpoisoned(&self.current_slot);
        if cur
            .as_ref()
            .is_some_and(|s| Arc::ptr_eq(s, &self.slot))
        {
            *cur = None;
            let _ = fs::remove_file(&self.url_file_path);
        }
    }
}

fn resolve_agent_cli_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("ERZA_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return p.parent().map(Path::to_path_buf);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        if parent.join("erza").is_file() {
            return Some(parent.to_path_buf());
        }
        if parent.file_name().and_then(|s| s.to_str()) == Some("deps")
            && let Some(target_dir) = parent.parent()
            && target_dir.join("erza").is_file()
        {
            return Some(target_dir.to_path_buf());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// HTTP/1.1 framing & response helpers
// ---------------------------------------------------------------------------

enum BridgeBody {
    Bytes(Vec<u8>),
    File {
        path: PathBuf,
        _guard: TempFileGuard,
        len: u64,
    },
}

impl BridgeBody {
    fn len(&self) -> u64 {
        match self {
            Self::Bytes(b) => b.len() as u64,
            Self::File { len, .. } => *len,
        }
    }
}

struct BridgeResponse {
    status: u16,
    reason: &'static str,
    content_type: String,
    extra_headers: Vec<(String, String)>,
    body: BridgeBody,
}

impl BridgeResponse {
    fn text(status: u16, reason: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            reason,
            content_type: "text/plain; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: BridgeBody::Bytes(body.into().into_bytes()),
        }
    }

    fn xml(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            reason: status_reason(status),
            content_type: "text/plain; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: BridgeBody::Bytes(body.into().into_bytes()),
        }
    }

    fn json(status: u16, value: &Value) -> Self {
        let bytes = serde_json::to_vec_pretty(value).unwrap_or_else(|_| b"{}".to_vec());
        Self {
            status,
            reason: status_reason(status),
            content_type: "application/json; charset=utf-8".to_owned(),
            extra_headers: Vec::new(),
            body: BridgeBody::Bytes(bytes),
        }
    }

    fn err(status: u16, msg: impl Into<String>) -> Self {
        Self::text(status, status_reason(status), msg)
    }

    fn err_json_or_text(status: u16, code: &str, msg: impl Into<String>, as_json: bool) -> Self {
        let message = msg.into();
        if as_json {
            Self::json(status, &json!({ "code": code, "message": message }))
        } else {
            Self::err(status, message)
        }
    }
}

fn status_reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        301 => "Moved Permanently",
        302 => "Found",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        410 => "Gone",
        413 => "Payload Too Large",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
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
            if buf.len() >= MAX_JSON_BODY_BYTES + MAX_HEADER_BYTES {
                return None;
            }
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
        }
        decode_chunked_body(&buf[body_start..], MAX_JSON_BODY_BYTES)?
    } else {
        let len = content_length.unwrap_or(0);
        if len > MAX_JSON_BODY_BYTES {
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
    if stream.write_all(head.as_bytes()).is_err() {
        return;
    }
    match &resp.body {
        BridgeBody::Bytes(b) => {
            let _ = stream.write_all(b);
        }
        BridgeBody::File { path, .. } => {
            if let Ok(mut f) = File::open(path) {
                let mut buf = vec![0u8; CHUNK_SIZE];
                while let Ok(n) = f.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    if stream.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
            }
        }
    }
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
        ("GET", "/status") => handle_get_status(inner, &active, &query),
        ("GET", p) if p.starts_with("/post/") => {
            let seq_raw = p.trim_start_matches("/post/");
            handle_get_post(inner, &state, active, seq_raw, &query)
        }
        ("POST", "/reply") => handle_post_reply(inner, &active, &req.body),
        ("GET", "/harnesses") => handle_get_harnesses(inner, &active, &query),
        ("POST", "/spawn") => handle_post_spawn(inner, &active, &req.body),
        ("POST", "/upload") => handle_post_upload(inner, &state, &active, &req.body, &req.headers),
        ("GET", "/download") => handle_get_download(inner, &active, &query),
        ("GET", p) if p.starts_with("/blob/") => {
            let target = p.trim_start_matches("/blob/");
            let decoded = percent_decode_path_segment(target);
            handle_get_blob(inner, &active, &decoded)
        }
        ("GET", "/blob") => {
            let target = query.get("ref").map(String::as_str).unwrap_or("");
            handle_get_blob(inner, &active, target)
        }
        ("GET", "/git/repos") => handle_git_list_repos(inner, &active, &query),
        ("POST", "/git/clone") => handle_git_clone(inner, &active, &req.body),
        ("POST", "/git/fetch") => handle_git_fetch(inner, &active, &req.body),
        ("POST", "/git/push") => handle_git_push(inner, &active, &req.body),
        ("GET", p) if p.starts_with("/secret/") => {
            let name = p.trim_start_matches("/secret/");
            handle_get_secret(inner, &active, &percent_decode_path_segment(name))
        }
        _ => BridgeResponse::err(
            404,
            format!("Unknown agent bridge route: {} {sub_path}", req.method),
        ),
    }
}

// ---------------------------------------------------------------------------
// Upstream HTTP & content scrubbing helpers
// ---------------------------------------------------------------------------

fn upstream_error_response(status: u16, body: &[u8], as_json: bool) -> BridgeResponse {
    if let Ok(val) = serde_json::from_slice::<Value>(body) {
        let message = val
            .get("error")
            .and_then(|e| e.get("message").or(Some(e)))
            .and_then(Value::as_str)
            .or_else(|| val.get("message").and_then(Value::as_str))
            .unwrap_or("Request failed")
            .to_owned();
        let explicit_code = val
            .pointer("/details/code")
            .or_else(|| val.get("code"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if as_json {
            let mut out = Map::new();
            let code = explicit_code.unwrap_or(match status {
                400 => "bad_request",
                401 => "unauthorized",
                403 => "forbidden",
                404 => "not_found",
                409 => "conflict",
                413 => "payload_too_large",
                503 => "service_unavailable",
                _ => "upstream_error",
            });
            out.insert("code".into(), Value::String(code.to_owned()));
            out.insert("message".into(), Value::String(message));
            if let Some(details) = val.get("details").and_then(Value::as_object) {
                for (k, v) in details {
                    if k != "code" && k != "message" {
                        out.insert(k.clone(), v.clone());
                    }
                }
            }
            return BridgeResponse::json(status, &Value::Object(out));
        }
        let formatted = match explicit_code {
            Some(code) if !message.contains(code) => format!("{code}: {message}"),
            _ => message,
        };
        return BridgeResponse::err(status, formatted);
    }
    let text = String::from_utf8_lossy(body).trim().to_owned();
    let msg = if text.is_empty() {
        format!("Upstream server returned HTTP {status}")
    } else {
        text
    };
    let default_code = match status {
        401 => "unauthorized",
        403 => "forbidden",
        409 => "conflict",
        413 => "payload_too_large",
        503 => "service_unavailable",
        _ => "upstream_error",
    };
    BridgeResponse::err_json_or_text(status, default_code, msg, as_json)
}

fn fetch_json_upstream(
    inner: &ServerInner,
    agent_token: &str,
    url: &str,
    as_json_err: bool,
) -> Result<Value, BridgeResponse> {
    let mut builder = inner.http.get(url);
    if !agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
    }
    let resp = builder.send().map_err(|e| {
        BridgeResponse::err_json_or_text(502, "upstream_unavailable", format!("Upstream request failed: {e}"), as_json_err)
    })?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().map_err(|e| {
        BridgeResponse::err_json_or_text(502, "upstream_error", format!("Failed reading upstream body: {e}"), as_json_err)
    })?;
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &bytes, as_json_err));
    }
    serde_json::from_slice::<Value>(&bytes).map_err(|e| {
        BridgeResponse::err_json_or_text(502, "invalid_response", format!("Invalid JSON from upstream: {e}"), as_json_err)
    })
}

fn post_idempotent_upstream(
    inner: &ServerInner,
    agent_token: &str,
    url: &str,
    idempotency_key: &str,
    payload_bytes: &[u8],
    as_json_err: bool,
) -> Result<(u16, Value), BridgeResponse> {
    let mut last_err = String::new();
    for attempt in 0..MAX_IDEMPOTENT_RETRIES {
        let mut builder = inner
            .http
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header("Idempotency-Key", idempotency_key)
            .body(payload_bytes.to_vec());
        if !agent_token.trim().is_empty() {
            builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
        }
        match builder.send() {
            Ok(resp) => {
                let status = resp.status().as_u16();
                let resp_bytes = match resp.bytes() {
                    Ok(b) => b,
                    Err(e) => {
                        last_err = format!("Failed reading upstream response: {e}");
                        if attempt + 1 < MAX_IDEMPOTENT_RETRIES {
                            thread::sleep(Duration::from_millis(100 * (attempt as u64 + 1)));
                            continue;
                        }
                        break;
                    }
                };
                if status >= 500 && attempt + 1 < MAX_IDEMPOTENT_RETRIES {
                    last_err = format!("Upstream HTTP {status}");
                    thread::sleep(Duration::from_millis(100 * (attempt as u64 + 1)));
                    continue;
                }
                if !(200..300).contains(&status) {
                    return Err(upstream_error_response(status, &resp_bytes, as_json_err));
                }
                let val: Value = serde_json::from_slice(&resp_bytes).map_err(|e| {
                    BridgeResponse::err_json_or_text(
                        502,
                        "invalid_response",
                        format!("Invalid JSON response from upstream: {e}"),
                        as_json_err,
                    )
                })?;
                return Ok((status, val));
            }
            Err(e) => {
                last_err = format!("Upstream request failed: {e}");
                if attempt + 1 < MAX_IDEMPOTENT_RETRIES {
                    thread::sleep(Duration::from_millis(100 * (attempt as u64 + 1)));
                    continue;
                }
            }
        }
    }
    Err(BridgeResponse::err_json_or_text(
        502,
        "upstream_unavailable",
        last_err,
        as_json_err,
    ))
}

fn scrub_secret_references(raw: &str) -> String {
    HTTP_SECRET_URL_RE
        .replace_all(&rewrite_secrets_for_cli(raw), "$$$1")
        .into_owned()
}

fn collect_post_objects(val: &Value) -> Vec<&Value> {
    let mut items = Vec::new();
    if let Some(arr) = val.get("posts").and_then(Value::as_array) {
        items.extend(arr.iter());
    }
    if let Some(arr) = val.get("items").and_then(Value::as_array) {
        items.extend(arr.iter());
    }
    if let Some(arr) = val.get("chain").and_then(Value::as_array) {
        items.extend(arr.iter());
    }
    if let Some(post) = val.get("post").filter(|v| v.is_object()) {
        items.push(post);
    }
    if let Some(arr) = val.get("replies").and_then(Value::as_array) {
        items.extend(arr.iter());
    }
    if items.is_empty() && val.is_object() {
        items.push(val);
    }
    items
}

fn record_attachments_from_json(active: &mut ActiveAgentTurn, val: &Value) {
    for post in collect_post_objects(val) {
        let Some(atts) = post.get("attachments").and_then(Value::as_array) else {
            continue;
        };
        for att in atts {
            if let Ok(m) = serde_json::from_value::<AttachmentManifest>(att.clone())
                && is_sha256_lower(&m.sha256.trim().to_ascii_lowercase())
            {
                active.merge_attachment(m);
            }
        }
    }
}

fn scrub_post_body_in_place(post: &mut Value) {
    if let Some(body) = post.get("body").and_then(Value::as_str).map(ToOwned::to_owned) {
        let clean = scrub_secret_references(&body);
        if let Some(obj) = post.as_object_mut() {
            obj.insert("body".into(), Value::String(clean));
        }
    }
}

fn scrub_posts_and_roster(
    state: &AttemptSlot,
    active: &mut ActiveAgentTurn,
    raw_json: &mut Value,
) -> (ParticipantDirectory, HashMap<String, String>) {
    record_attachments_from_json(active, raw_json);

    let mut kind_by_addr: HashMap<String, String> = HashMap::new();
    let mut addrs: Vec<String> = active
        .participants
        .iter()
        .map(|(_, c)| c.clone())
        .collect();
    if let Some(roster) = raw_json.get("participants").and_then(Value::as_array) {
        for entry in roster {
            let addr = entry.get("address").and_then(Value::as_str).unwrap_or("");
            if !addr.is_empty() {
                addrs.push(addr.to_owned());
                if let Some(k) = entry.get("kind").and_then(Value::as_str) {
                    kind_by_addr.insert(addr.to_owned(), k.to_owned());
                }
            }
        }
    }
    for p in collect_post_objects(raw_json) {
        if let Some(a) = p.get("author").and_then(Value::as_str) {
            addrs.push(a.to_owned());
        }
    }

    let participants = ParticipantDirectory::from_addresses(addrs.iter().map(String::as_str));
    if let Some(summary) = raw_json.get("summary").and_then(Value::as_str).map(ToOwned::to_owned) {
        let clean = scrub_secret_references(&summary);
        if let Some(obj) = raw_json.as_object_mut() {
            obj.insert("summary".into(), Value::String(clean));
        }
    }

    let mut scrubbed_any_nested = false;
    for key in ["posts", "items", "chain", "replies"] {
        if let Some(arr) = raw_json.get_mut(key).and_then(Value::as_array_mut) {
            scrubbed_any_nested = true;
            for p in arr {
                scrub_post_body_in_place(p);
            }
        }
    }
    if let Some(post) = raw_json.get_mut("post").filter(|v| v.is_object()) {
        scrubbed_any_nested = true;
        scrub_post_body_in_place(post);
    }
    if !scrubbed_any_nested {
        scrub_post_body_in_place(raw_json);
    }

    if !active.attachments.is_empty()
        && let Some(guard_active) = lock_unpoisoned(&state.active_turn).as_mut()
    {
        for att in &active.attachments {
            guard_active.merge_attachment(att.clone());
        }
    }

    (participants, kind_by_addr)
}

// ---------------------------------------------------------------------------
// 1. `GET /thread` -> `GET /agent/v1/thread`
// ---------------------------------------------------------------------------

fn handle_get_thread(
    inner: &ServerInner,
    state: &AttemptSlot,
    mut active: ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let mut params = Vec::new();
    if let Some(b) = query_i64(query, "before") {
        params.push(format!("before={b}"));
    }
    if let Some(a) = query_i64(query, "after") {
        params.push(format!("after={a}"));
    }
    if let Some(c) = query_i64(query, "around") {
        params.push(format!("around={c}"));
    }
    let limit = query_i64(query, "limit").unwrap_or(20).clamp(1, 50);
    params.push(format!("limit={limit}"));
    if query_bool(query, "include_folded") {
        params.push("include_folded=true".to_owned());
    }
    if query_bool(query, "summary") {
        params.push("summary=true".to_owned());
    }
    let url = format!("{}/agent/v1/thread?{}", inner.server_url, params.join("&"));
    let mut val = match fetch_json_upstream(inner, &active.agent_token, &url, as_json) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let (participants, kind_by_addr) = scrub_posts_and_roster(state, &mut active, &mut val);
    let roster_json: Vec<Value> = participants
        .ordered()
        .iter()
        .map(|(handle, addr)| {
            let kind = kind_by_addr
                .get(addr)
                .map(String::as_str)
                .unwrap_or("unknown");
            json!({
                "handle": handle,
                "address": addr,
                "kind": kind,
            })
        })
        .collect();
    if let Some(obj) = val.as_object_mut() {
        obj.insert("roster".into(), Value::Array(roster_json));
        obj.entry("home_site".to_owned())
            .or_insert_with(|| Value::String(active.thread.home_site.clone()));
        obj.entry("thread_id".to_owned())
            .or_insert_with(|| Value::String(active.thread.thread_id.clone()));
    }

    if as_json {
        return BridgeResponse::json(200, &val);
    }

    let iid = val.get("iid").and_then(Value::as_i64).unwrap_or(0);
    let title = val.get("title").and_then(Value::as_str).unwrap_or("Untitled thread");
    let status = val.get("status").and_then(Value::as_str).unwrap_or("open");
    let summary = val.get("summary").and_then(Value::as_str).unwrap_or("");
    let mut lines = vec![format!(
        "<thread home_site=\"{}\" thread_id=\"{}\" iid=\"{iid}\" title=\"{}\" status=\"{}\">",
        xml_escape_attr(&active.thread.home_site),
        xml_escape_attr(&active.thread.thread_id),
        xml_escape_attr(title),
        xml_escape_attr(status),
    )];
    lines.push("<roster>".to_owned());
    for (handle, addr) in participants.ordered() {
        let kind = kind_by_addr.get(addr).map(String::as_str).unwrap_or("unknown");
        lines.push(format!(
            "  <member handle=\"{}\" kind=\"{}\" address=\"{}\" />",
            xml_escape_attr(handle),
            xml_escape_attr(kind),
            xml_escape_attr(addr),
        ));
    }
    lines.push("</roster>".to_owned());
    if !summary.trim().is_empty() {
        lines.push(format!("<summary>\n{}\n</summary>", xml_escape(summary.trim())));
    }
    if let Some(posts) = val.get("posts").and_then(Value::as_array) {
        for p in posts {
            lines.push(format_post_xml(p, 0, &participants));
        }
    }
    lines.push("</thread>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

// ---------------------------------------------------------------------------
// 2. `GET /post/{seq}` -> `GET /agent/v1/posts/{seq}`
// ---------------------------------------------------------------------------

fn format_post_xml(p: &Value, fallback_seq: u64, participants: &ParticipantDirectory) -> String {
    let pseq = p.get("seq").and_then(Value::as_u64).unwrap_or(fallback_seq);
    let author = p.get("author").and_then(Value::as_str).unwrap_or("unknown");
    let reply_attr = p
        .get("in_reply_to")
        .or_else(|| p.get("inReplyTo"))
        .and_then(Value::as_u64)
        .map(|r| format!(" reply_to=\"{r}\""))
        .unwrap_or_default();
    let created_attr = p
        .get("created_at")
        .or_else(|| p.get("createdAt"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| format!(" created_at=\"{}\"", xml_escape_attr(s)))
        .unwrap_or_default();
    let edit_seq = p
        .get("edit_seq")
        .or_else(|| p.get("editSeq"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let edit_attr = if edit_seq > 0 {
        let eat = p
            .get("edited_at")
            .or_else(|| p.get("editedAt"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" edited_at=\"{}\"", xml_escape_attr(s)))
            .unwrap_or_default();
        format!(" edit_seq=\"{edit_seq}\"{eat}")
    } else {
        String::new()
    };
    let is_agreement = p
        .get("is_agreement")
        .or_else(|| p.get("isAgreement"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let agreement_attr = if is_agreement {
        " is_agreement=\"true\"".to_owned()
    } else {
        String::new()
    };
    let reviewer_attr = p
        .get("reviewer")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| format!(" reviewer=\"{}\"", xml_escape_attr(s)))
        .unwrap_or_default();
    let fused_into_attr = p
        .get("fused_into_seq")
        .or_else(|| p.get("fusedIntoSeq"))
        .and_then(Value::as_u64)
        .map(|s| format!(" fused_into_seq=\"{s}\""))
        .unwrap_or_default();
    let fused_sources = p
        .get("fused_source_seqs")
        .or_else(|| p.get("fusedSourceSeqs"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_u64)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let fused_sources_attr = if fused_sources.is_empty() {
        String::new()
    } else {
        format!(" fused_source_seqs=\"{}\"", fused_sources.join(","))
    };
    let body = p.get("body").and_then(Value::as_str).unwrap_or("");
    let mut inner = xml_escape(body.trim());
    if let Some(atts) = p.get("attachments").and_then(Value::as_array)
        && !atts.is_empty()
    {
        let mut att_lines = Vec::with_capacity(atts.len() + 2);
        att_lines.push("<attachments>".to_owned());
        for a in atts {
            let name = a.get("name").and_then(Value::as_str).unwrap_or("");
            let sha = a.get("sha256").and_then(Value::as_str).unwrap_or("");
            let media = a
                .get("media_type")
                .or_else(|| a.get("mediaType"))
                .and_then(Value::as_str)
                .unwrap_or("application/octet-stream");
            let size = a
                .get("size_bytes")
                .or_else(|| a.get("sizeBytes"))
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let mut extra = String::new();
            if let Some(fmt) = a.get("format").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                extra.push_str(&format!(" format=\"{}\"", xml_escape_attr(fmt)));
            }
            if let Some(fc) = a
                .get("file_count")
                .or_else(|| a.get("fileCount"))
                .and_then(Value::as_u64)
            {
                extra.push_str(&format!(" file_count=\"{fc}\""));
            }
            if let Some(bc) = a
                .get("base_commit")
                .or_else(|| a.get("baseCommit"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                extra.push_str(&format!(" base_commit=\"{}\"", xml_escape_attr(bc)));
            }
            att_lines.push(format!(
                "<attachment name=\"{}\" sha256=\"{}\" media_type=\"{}\" size_bytes=\"{size}\"{extra} />",
                xml_escape_attr(name),
                xml_escape_attr(sha),
                xml_escape_attr(media),
            ));
        }
        att_lines.push("</attachments>".to_owned());
        if inner.is_empty() {
            inner = att_lines.join("\n");
        } else {
            inner.push('\n');
            inner.push_str(&att_lines.join("\n"));
        }
    }
    let site_attr = author
        .trim()
        .split_once('@')
        .map(|(_, rest)| rest.split('~').next().unwrap_or(rest).trim())
        .filter(|s| !s.is_empty())
        .map(|site| format!(" site=\"{}\"", xml_escape_attr(site)))
        .unwrap_or_default();
    format!(
        "<post seq=\"{pseq}\" author=\"{}\"{site_attr}{reply_attr}{created_attr}{edit_attr}{agreement_attr}{reviewer_attr}{fused_into_attr}{fused_sources_attr}>\n{inner}\n</post>",
        xml_escape_attr(participants.short(author)),
    )
}

fn format_post_edit_history_xml(
    p: &Value,
    participants: &ParticipantDirectory,
) -> Option<String> {
    let edits = p.get("edits").and_then(Value::as_array)?;
    if edits.is_empty() {
        return None;
    }
    let pseq = p.get("seq").and_then(Value::as_u64).unwrap_or(0);
    let author = p.get("author").and_then(Value::as_str).unwrap_or("unknown");
    let created_at = p
        .get("created_at")
        .or_else(|| p.get("createdAt"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let orig_body = p
        .get("original_body")
        .or_else(|| p.get("originalBody"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut lines = vec![format!("<edit_history post_seq=\"{pseq}\">")];
    lines.push(format!(
        "<version edit_seq=\"0\" author=\"{}\" created_at=\"{}\">\n{}\n</version>",
        xml_escape_attr(participants.short(author)),
        xml_escape_attr(created_at),
        xml_escape(orig_body.trim()),
    ));
    for e in edits {
        let eseq = e
            .get("edit_seq")
            .or_else(|| e.get("editSeq"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let editor = e.get("editor").and_then(Value::as_str).unwrap_or(author);
        let eat = e
            .get("created_at")
            .or_else(|| e.get("createdAt"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let body = e.get("body").and_then(Value::as_str).unwrap_or("");
        lines.push(format!(
            "<version edit_seq=\"{eseq}\" editor=\"{}\" created_at=\"{}\">\n{}\n</version>",
            xml_escape_attr(participants.short(editor)),
            xml_escape_attr(eat),
            xml_escape(body.trim()),
        ));
    }
    lines.push("</edit_history>".to_owned());
    Some(lines.join("\n"))
}

fn handle_get_post(
    inner: &ServerInner,
    state: &AttemptSlot,
    mut active: ActiveAgentTurn,
    seq_raw: &str,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let Ok(seq) = seq_raw.trim().trim_start_matches('#').parse::<u64>() else {
        return BridgeResponse::err_json_or_text(
            400,
            "invalid_seq",
            format!("Invalid post sequence number: '{seq_raw}'"),
            as_json,
        );
    };
    let mut params = Vec::new();
    if query_bool(query, "chain") {
        params.push("chain=true".to_owned());
    }
    if query_bool(query, "replies") {
        params.push("replies=true".to_owned());
    }
    if query_bool(query, "include_folded") {
        params.push("include_folded=true".to_owned());
    }
    let qs = if params.is_empty() {
        String::new()
    } else {
        format!("?{}", params.join("&"))
    };
    let url = format!("{}/agent/v1/posts/{seq}{qs}", inner.server_url);
    let mut val = match fetch_json_upstream(inner, &active.agent_token, &url, as_json) {
        Ok(v) => v,
        Err(resp) => return resp,
    };

    let (participants, _kinds) = scrub_posts_and_roster(state, &mut active, &mut val);
    if as_json {
        return BridgeResponse::json(200, &val);
    }

    let include_history = query_bool(query, "history");
    let mut lines = Vec::new();
    if let Some(posts) = val.get("posts").and_then(Value::as_array) {
        for p in posts {
            lines.push(format_post_xml(p, 0, &participants));
        }
    } else if val.get("post").is_some()
        || val.get("chain").is_some()
        || val.get("replies").is_some()
    {
        if let Some(chain) = val.get("chain").and_then(Value::as_array) {
            for p in chain {
                lines.push(format_post_xml(p, 0, &participants));
            }
        }
        if let Some(post) = val.get("post").filter(|v| v.is_object()) {
            lines.push(format_post_xml(post, seq, &participants));
            if include_history
                && let Some(hist) = format_post_edit_history_xml(post, &participants)
            {
                lines.push(hist);
            }
        }
        if let Some(replies) = val.get("replies").and_then(Value::as_array) {
            for p in replies {
                lines.push(format_post_xml(p, 0, &participants));
            }
        }
    } else {
        lines.push(format_post_xml(&val, seq, &participants));
        if include_history
            && let Some(hist) = format_post_edit_history_xml(&val, &participants)
        {
            lines.push(hist);
        }
    }
    BridgeResponse::xml(200, lines.join("\n"))
}

// ---------------------------------------------------------------------------
// 3. `POST /reply` -> `POST /agent/v1/reply`
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct BridgeReplyBody {
    #[serde(default)]
    silent: bool,
    to: u64,
    text: String,
    #[serde(default)]
    attach: Vec<String>,
    #[serde(default, alias = "idempotencyKey")]
    idempotency_key: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

fn handle_post_reply(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    let req: BridgeReplyBody = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(400, format!("Invalid reply payload JSON: {e}")),
    };
    let as_json = req
        .format
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Replies are disabled for read-only and side-query turns",
            as_json,
        );
    }
    if req.text.trim().is_empty() && req.attach.is_empty() {
        return BridgeResponse::err_json_or_text(
            400,
            "empty_reply",
            "Reply must contain text or at least one attachment reference",
            as_json,
        );
    }

    let mut resolved_manifests: Vec<AttachmentManifest> = Vec::with_capacity(req.attach.len());
    let mut seen_shas: HashSet<String> = HashSet::new();
    for raw_ref in &req.attach {
        let manifest = match resolve_attachment_ref(&active.attachments, raw_ref) {
            Ok(m) => m,
            Err(resp) => {
                let msg = match resp.body {
                    BridgeBody::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                    BridgeBody::File { .. } => String::new(),
                };
                return BridgeResponse::err_json_or_text(
                    resp.status,
                    "resolve_failed",
                    msg,
                    as_json,
                );
            }
        };
        if seen_shas.insert(manifest.sha256.clone()) {
            resolved_manifests.push(manifest);
        }
    }

    let idem_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().hyphenated().to_string());

    let mut payload = Map::new();
    payload.insert("inReplyTo".into(), json!(req.to));
    if req.silent {
        payload.insert("silent".into(), Value::Bool(true));
    }
    payload.insert("text".into(), Value::String(active.redactor.scrub(req.text)));
    if !resolved_manifests.is_empty() {
        payload.insert("attachments".into(), json!(resolved_manifests));
    }
    let payload_bytes = match serde_json::to_vec(&Value::Object(payload)) {
        Ok(b) => b,
        Err(e) => return BridgeResponse::err_json_or_text(500, "encode_error", e.to_string(), as_json),
    };

    let url = format!("{}/agent/v1/reply", inner.server_url);
    let (status, val) = match post_idempotent_upstream(
        inner,
        &active.agent_token,
        &url,
        &idem_key,
        &payload_bytes,
        as_json,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };

    if as_json {
        return BridgeResponse::json(status, &val);
    }

    let post_seq = val
        .get("post_seq")
        .or_else(|| val.get("postSeq"))
        .or_else(|| val.get("seq"))
        .and_then(Value::as_u64);
    let op_id = val
        .get("operation_id")
        .or_else(|| val.get("operationId"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut attrs = format!("to=\"{}\" idempotency_key=\"{}\"", req.to, xml_escape_attr(&idem_key));
    if let Some(seq) = post_seq {
        attrs.push_str(&format!(" post_seq=\"{seq}\""));
    }
    if !op_id.is_empty() {
        attrs.push_str(&format!(" operation_id=\"{}\"", xml_escape_attr(op_id)));
    }
    BridgeResponse::xml(status, format!("<reply_result {attrs} />"))
}

// ---------------------------------------------------------------------------
// 4. `GET /harnesses` -> `GET /agent/v1/workers`
// ---------------------------------------------------------------------------

fn handle_get_harnesses(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let url = format!("{}/agent/v1/workers", inner.server_url);
    let val = match fetch_json_upstream(inner, &active.agent_token, &url, as_json) {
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

    if as_json {
        return BridgeResponse::json(200, &Value::Array(items));
    }

    let mut lines = vec![format!("<harnesses count=\"{}\">", items.len())];
    for w in &items {
        let worker = w.get("address").and_then(Value::as_str).unwrap_or("");
        let site = w.get("site").and_then(Value::as_str).unwrap_or("");
        let harness = w.get("harness").and_then(Value::as_str).unwrap_or("");
        let default_model = w.get("defaultModel").and_then(Value::as_str).unwrap_or("");
        let permission = w.get("permission").and_then(Value::as_str).unwrap_or("");
        let allowed_perms = w
            .get("allowedPermissions")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .unwrap_or_default();
        let status = w.get("status").and_then(Value::as_str).unwrap_or("");
        let models_loading = w.get("modelsLoading").and_then(Value::as_bool).unwrap_or(false);
        let models = w.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut attrs = format!(
            "worker=\"{}\" site=\"{}\" harness=\"{}\" default_model=\"{}\" permission=\"{}\" allowed_permissions=\"{}\" status=\"{}\" models_loading=\"{models_loading}\"",
            xml_escape_attr(worker),
            xml_escape_attr(site),
            xml_escape_attr(harness),
            xml_escape_attr(default_model),
            xml_escape_attr(permission),
            xml_escape_attr(&allowed_perms),
            xml_escape_attr(status),
        );
        if let Some(r) = w.get("resources") {
            for (field, attr) in [
                ("cpuUsagePct", "cpu_usage_pct"),
                ("memoryUsagePct", "memory_usage_pct"),
                ("memoryAvailableBytes", "memory_available_bytes"),
                ("diskUsagePct", "disk_usage_pct"),
                ("diskAvailableBytes", "disk_available_bytes"),
            ] {
                if let Some(value) = r[field].as_u64() {
                    attrs.push_str(&format!(r#" {attr}="{value}""#));
                }
            }
            if let Some(time) = r["sampledAt"].as_str() {
                attrs.push_str(&format!(r#" sampled_at="{}""#, xml_escape_attr(time)));
            }
        }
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

// ---------------------------------------------------------------------------
// 5 & 6. `POST /spawn` -> `POST /agent/v1/spawn`,
//        `GET /status` -> `GET /agent/v1/thread/status`
// ---------------------------------------------------------------------------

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
    #[serde(default, alias = "idempotencyKey")]
    idempotency_key: Option<String>,
    #[serde(default)]
    format: Option<String>,
}

fn format_reservation_xml(sr: &Value) -> String {
    let id = sr.get("id").and_then(Value::as_str).unwrap_or("");
    let status = sr.get("status").and_then(Value::as_str).unwrap_or("");
    let handle = sr.get("handle").and_then(Value::as_str).unwrap_or("");
    let addr = sr.get("address").and_then(Value::as_str).unwrap_or("");
    let worker = sr.get("workerAddress").and_then(Value::as_str).unwrap_or("");
    let harness = sr.get("harness").and_then(Value::as_str).unwrap_or("");
    let model = sr.get("model").and_then(Value::as_str).unwrap_or("");
    let effort = sr.get("reasoningEffort").and_then(Value::as_str).unwrap_or("");
    let perm = sr.get("sandboxMode").and_then(Value::as_str).unwrap_or("");
    let note = sr.get("decisionNote").and_then(Value::as_str).unwrap_or("");
    let mut attrs = format!(
        "id=\"{}\" status=\"{}\" handle=\"{}\" address=\"{}\" worker=\"{}\" harness=\"{}\" model=\"{}\" effort=\"{}\"",
        xml_escape_attr(id),
        xml_escape_attr(status),
        xml_escape_attr(handle),
        xml_escape_attr(addr),
        xml_escape_attr(worker),
        xml_escape_attr(harness),
        xml_escape_attr(model),
        xml_escape_attr(effort),
    );
    if !perm.is_empty() {
        attrs.push_str(&format!(" permission=\"{}\"", xml_escape_attr(perm)));
    }
    if !note.is_empty() {
        attrs.push_str(&format!(" note=\"{}\"", xml_escape_attr(note)));
    }
    format!("<agent_reservation {attrs} />")
}

fn handle_post_spawn(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    let req: BridgeSpawnBody = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(400, format!("Invalid spawn payload JSON: {e}")),
    };
    let as_json = req
        .format
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "spawn_forbidden",
            "Agent spawn reservations are disabled for read-only and side-query turns",
            as_json,
        );
    }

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
    let idem_key = req
        .idempotency_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().hyphenated().to_string());

    let payload_bytes = match serde_json::to_vec(&Value::Object(obj)) {
        Ok(b) => b,
        Err(e) => {
            return BridgeResponse::err_json_or_text(
                500,
                "encode_error",
                format!("Failed encoding spawn payload: {e}"),
                as_json,
            );
        }
    };
    let url = format!("{}/agent/v1/spawn", inner.server_url);
    let (_status, val) = match post_idempotent_upstream(
        inner,
        &active.agent_token,
        &url,
        &idem_key,
        &payload_bytes,
        as_json,
    ) {
        Ok(pair) => pair,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(201, &val);
    }
    BridgeResponse::xml(201, format_reservation_xml(&val))
}

fn handle_get_status(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let url = format!("{}/agent/v1/thread/status", inner.server_url);
    let val = match fetch_json_upstream(inner, &active.agent_token, &url, as_json) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(200, &val);
    }
    let mut lines = vec!["<thread_status>".to_owned()];
    let runs = val.get("runs").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    lines.push(format!("  <runs count=\"{}\">", runs.len()));
    for run in runs {
        let rid = run.get("runId").and_then(Value::as_str).unwrap_or("");
        let status = run.get("status").and_then(Value::as_str).unwrap_or("");
        let handle = run.get("handle").and_then(Value::as_str).unwrap_or("");
        let site = run.get("executingSite").and_then(Value::as_str).unwrap_or("");
        let trig = run.get("triggeredBySeq").and_then(Value::as_i64);
        let prod = run.get("producedPostSeq").and_then(Value::as_i64);
        let summary = run.get("summary").and_then(Value::as_str).unwrap_or("");
        let mut attrs = format!(
            "run_id=\"{}\" status=\"{}\" handle=\"{}\" site=\"{}\"",
            xml_escape_attr(rid),
            xml_escape_attr(status),
            xml_escape_attr(handle),
            xml_escape_attr(site),
        );
        if let Some(t) = trig {
            attrs.push_str(&format!(" triggered_by_seq=\"{t}\""));
        }
        if let Some(p) = prod {
            attrs.push_str(&format!(" produced_post_seq=\"{p}\""));
        }
        if !summary.is_empty() {
            attrs.push_str(&format!(" summary=\"{}\"", xml_escape_attr(summary)));
        }
        lines.push(format!("    <run {attrs} />"));
    }
    lines.push("  </runs>".to_owned());
    let ress = val
        .get("reservations")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    lines.push(format!("  <reservations count=\"{}\">", ress.len()));
    for rr in ress {
        lines.push(format!("    {}", format_reservation_xml(rr)));
    }
    lines.push("  </reservations>".to_owned());
    lines.push("</thread_status>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

// ---------------------------------------------------------------------------
// Direct Share Server grant helper (`server-spec.md` §7.3, `worker-spec.md` §4.6)
// ---------------------------------------------------------------------------

struct BabylonTransferGrant {
    grant: String,
    babylon_origin: String,
}

fn validate_babylon_origin(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    let url = Url::parse(trimmed).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    if !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || (url.path() != "/" && !url.path().is_empty())
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Request a short-lived Babylon transfer grant from core (`POST /agent/v1/grants`)
/// authenticated with the live attempt `agent_token`. Core derives the thread from the attempt
/// (so `threadId` is intentionally omitted) and returns `{ grant, babylonOrigin }`.
fn request_share_grant(
    inner: &ServerInner,
    agent_token: &str,
    method: &str,
    path: &str,
    query: Map<String, Value>,
    intent: Option<Map<String, Value>>,
    as_json_err: bool,
) -> Result<BabylonTransferGrant, BridgeResponse> {
    let grant_url = format!("{}/agent/v1/grants", inner.server_url);
    let mut payload = Map::new();
    payload.insert("service".into(), Value::String("babylon".to_owned()));
    payload.insert("method".into(), Value::String(method.to_owned()));
    payload.insert("path".into(), Value::String(path.to_owned()));
    payload.insert("query".into(), Value::Object(query));
    if let Some(intent_map) = intent {
        payload.insert("intent".into(), Value::Object(intent_map));
    }
    let payload_bytes = serde_json::to_vec(&Value::Object(payload)).map_err(|e| {
        BridgeResponse::err_json_or_text(
            500,
            "encode_error",
            format!("Failed encoding Share grant request: {e}"),
            as_json_err,
        )
    })?;

    let mut builder = inner
        .http
        .post(&grant_url)
        .header(CONTENT_TYPE, "application/json")
        .body(payload_bytes);
    if !agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
    }
    let resp = builder.send().map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "upstream_unavailable",
            format!("Core grant request failed: {e}"),
            as_json_err,
        )
    })?;
    let status = resp.status().as_u16();
    let body = resp.bytes().map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "upstream_error",
            format!("Failed reading core grant response: {e}"),
            as_json_err,
        )
    })?;
    if (300..400).contains(&status) {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "redirect_rejected",
            format!("Core grant endpoint returned disallowed redirect HTTP {status}"),
            as_json_err,
        ));
    }
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &body, as_json_err));
    }
    let val: Value = serde_json::from_slice(&body).map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "invalid_response",
            format!("Invalid JSON from core grant endpoint: {e}"),
            as_json_err,
        )
    })?;
    let grant = val
        .get("grant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BridgeResponse::err_json_or_text(
                502,
                "invalid_response",
                "Core grant response missing non-empty 'grant'",
                as_json_err,
            )
        })?
        .to_owned();
    let raw_origin = val
        .get("babylonOrigin")
        .or_else(|| val.get("babylon_origin"))
        .or_else(|| val.get("origin"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            BridgeResponse::err_json_or_text(
                502,
                "invalid_response",
                "Core grant response missing non-empty 'babylonOrigin'",
                as_json_err,
            )
        })?;
    let babylon_origin = validate_babylon_origin(raw_origin).ok_or_else(|| {
        BridgeResponse::err_json_or_text(
            502,
            "invalid_response",
            format!("Core grant response returned invalid babylonOrigin: '{raw_origin}'"),
            as_json_err,
        )
    })?;
    Ok(BabylonTransferGrant {
        grant,
        babylon_origin,
    })
}

// ---------------------------------------------------------------------------
// 7. `POST /upload` -> grant from core + direct streaming `POST {babylonOrigin}/api/v1/blobs`
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct BridgeUploadBody {
    path: String,
    #[serde(default)]
    format: Option<String>,
}

#[allow(clippy::too_many_arguments)]
fn stream_blob_upload_upstream(
    inner: &ServerInner,
    agent_token: &str,
    name: &str,
    media_type: &str,
    size_bytes: u64,
    sha256: &str,
    archive_format: Option<&str>,
    file_count: Option<u64>,
    base_commit: Option<&str>,
    file: File,
    as_json_err: bool,
) -> Result<AttachmentManifest, BridgeResponse> {
    if size_bytes > inner.max_blob_bytes {
        return Err(BridgeResponse::err_json_or_text(
            413,
            "blob_too_large",
            format!(
                "Upload exceeds maximum allowed size ({size_bytes} > {})",
                inner.max_blob_bytes
            ),
            as_json_err,
        ));
    }

    let clean_name = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("blob.bin");
    let encoded_name: String = form_urlencoded::byte_serialize(clean_name.as_bytes()).collect();

    let mut grant_query = Map::new();
    grant_query.insert("name".into(), Value::String(clean_name.to_owned()));

    let mut intent = Map::new();
    intent.insert("media_type".into(), Value::String(media_type.to_owned()));
    intent.insert("size_bytes".into(), json!(size_bytes));
    intent.insert("sha256".into(), Value::String(sha256.to_owned()));
    if let Some(fmt) = archive_format {
        intent.insert("format".into(), Value::String(fmt.to_owned()));
    }
    if let Some(fc) = file_count {
        intent.insert("file_count".into(), json!(fc));
    }
    if let Some(bc) = base_commit {
        intent.insert("base_commit".into(), Value::String(bc.to_owned()));
    }

    // Step 1: Request write grant from core using the attempt agent_token (never sent to Share Server).
    let transfer = request_share_grant(
        inner,
        agent_token,
        "POST",
        "/api/v1/blobs",
        grant_query,
        Some(intent),
        as_json_err,
    )?;

    // Step 2: Stream bytes directly to {babylonOrigin}/api/v1/blobs?... authenticated ONLY with Bearer <grant>.
    let url = format!("{}/api/v1/blobs?name={encoded_name}", transfer.babylon_origin);
    let mut builder = inner
        .http
        .post(&url)
        .header(AUTHORIZATION, format!("Bearer {}", transfer.grant))
        .header(CONTENT_TYPE, media_type)
        .body(Body::sized(file, size_bytes));
    if let Some(fmt) = archive_format {
        builder = builder.header("X-Chobits-Format", fmt);
    }
    if let Some(fc) = file_count {
        builder = builder.header("X-Chobits-File-Count", fc.to_string());
    }
    if let Some(bc) = base_commit {
        builder = builder.header("X-Chobits-Base-Commit", bc);
    }

    let resp = builder.send().map_err(|e| {
        BridgeResponse::err_json_or_text(
            503,
            "babylon_unavailable",
            format!("Babylon blob upload failed: {e}"),
            as_json_err,
        )
    })?;
    let status = resp.status().as_u16();
    let body = resp.bytes().map_err(|e| {
        BridgeResponse::err_json_or_text(
            503,
            "babylon_unavailable",
            format!("Failed reading Babylon upload response: {e}"),
            as_json_err,
        )
    })?;
    if (300..400).contains(&status) {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "redirect_rejected",
            format!("Babylon returned disallowed redirect HTTP {status}"),
            as_json_err,
        ));
    }
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &body, as_json_err));
    }
    let manifest = serde_json::from_slice::<AttachmentManifest>(&body).map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "invalid_response",
            format!("Invalid blob manifest JSON: {e}"),
            as_json_err,
        )
    })?;
    if !manifest.sha256.trim().is_empty()
        && !manifest.sha256.trim().eq_ignore_ascii_case(sha256)
    {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "digest_mismatch",
            format!(
                "Share Server returned mismatched SHA-256 digest (expected {sha256}, got {})",
                manifest.sha256
            ),
            as_json_err,
        ));
    }
    Ok(manifest)
}

fn handle_post_upload(
    inner: &ServerInner,
    state: &AttemptSlot,
    active: &ActiveAgentTurn,
    body: &[u8],
    _headers: &HashMap<String, String>,
) -> BridgeResponse {
    let req: BridgeUploadBody = match serde_json::from_slice(body) {
        Ok(r) => r,
        Err(e) => return BridgeResponse::err(400, format!("Invalid upload payload JSON: {e}")),
    };
    let as_json = req
        .format
        .as_deref()
        .is_some_and(|s| s.trim().eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Uploads are disabled for read-only and side-query turns",
            as_json,
        );
    }

    let parts = match validate_rel_components(&req.path) {
        Ok(p) => p,
        Err(e) => {
            return BridgeResponse::err_json_or_text(
                400,
                "invalid_path",
                format!("Invalid upload path '{}': {e}", req.path),
                as_json,
            );
        }
    };

    let target_path = if parts.is_empty() {
        active.working_dir.clone()
    } else {
        active.working_dir.join(parts.join("/"))
    };
    let meta = match fs::symlink_metadata(&target_path) {
        Ok(m) => m,
        Err(e) => {
            return BridgeResponse::err_json_or_text(
                404,
                "not_found",
                format!("Upload path '{}' not found: {e}", req.path),
                as_json,
            );
        }
    };
    if meta.file_type().is_symlink() {
        return BridgeResponse::err_json_or_text(
            400,
            "symlink_rejected",
            format!("Upload path '{}' cannot be a symlink", req.path),
            as_json,
        );
    }

    let (manifest, skipped_symlinks) = if meta.file_type().is_dir() {
        let pkg = match package_directory_tar_zst(&active.working_dir, &req.path) {
            Ok(p) => p,
            Err(e) => {
                return BridgeResponse::err_json_or_text(
                    400,
                    "package_failed",
                    format!("Failed packaging directory '{}': {e}", req.path),
                    as_json,
                );
            }
        };
        let mut file = match File::open(&pkg.temp_path) {
            Ok(f) => f,
            Err(e) => {
                return BridgeResponse::err_json_or_text(
                    500,
                    "io_error",
                    format!("Failed reopening staged archive: {e}"),
                    as_json,
                );
            }
        };
        // Precompute exact archive size_bytes and SHA-256 in bounded 64 KiB chunks from the temp file
        // and rewind to offset 0 before requesting the Share Server upload grant.
        let (archive_size, archive_sha256) = match hash_file_streaming(&mut file) {
            Ok(pair) => pair,
            Err(e) => {
                return BridgeResponse::err_json_or_text(
                    500,
                    "io_error",
                    format!("Failed hashing staged archive: {e}"),
                    as_json,
                );
            }
        };
        let mut m = match stream_blob_upload_upstream(
            inner,
            &active.agent_token,
            &pkg.name,
            "application/zstd",
            archive_size,
            &archive_sha256,
            Some("tar.zst"),
            Some(pkg.file_count),
            pkg.base_commit.as_deref(),
            file,
            as_json,
        ) {
            Ok(m) => m,
            Err(resp) => return resp,
        };
        if m.sha256.trim().is_empty() {
            m.sha256 = archive_sha256;
        }
        m.format.get_or_insert_with(|| "tar.zst".to_owned());
        m.file_count.get_or_insert(pkg.file_count);
        if m.base_commit.is_none() {
            m.base_commit = pkg.base_commit.clone();
        }
        (m, pkg.skipped_symlinks.clone())
    } else {
        let validated = match validate_single_file_for_upload(&active.working_dir, &req.path) {
            Ok(v) => v,
            Err(e) => {
                return BridgeResponse::err_json_or_text(
                    400,
                    "invalid_file",
                    format!("Invalid upload file '{}': {e}", req.path),
                    as_json,
                );
            }
        };
        let m = match stream_blob_upload_upstream(
            inner,
            &active.agent_token,
            &validated.name,
            validated.media_type,
            validated.size_bytes,
            &validated.sha256,
            None,
            None,
            None,
            validated.file,
            as_json,
        ) {
            Ok(m) => m,
            Err(resp) => return resp,
        };
        (m, Vec::new())
    };

    if let Some(guard_active) = lock_unpoisoned(&state.active_turn).as_mut() {
        guard_active.merge_attachment(manifest.clone());
    }

    if as_json {
        let mut obj = Map::new();
        obj.insert("name".into(), json!(manifest.name));
        obj.insert("media_type".into(), json!(manifest.media_type));
        obj.insert("size_bytes".into(), json!(manifest.size_bytes));
        obj.insert("sha256".into(), json!(manifest.sha256));
        if let Some(ref fmt) = manifest.format {
            obj.insert("format".into(), json!(fmt));
        }
        if let Some(fc) = manifest.file_count {
            obj.insert("file_count".into(), json!(fc));
        }
        if let Some(ref bc) = manifest.base_commit {
            obj.insert("base_commit".into(), json!(bc));
        }
        if !skipped_symlinks.is_empty() {
            obj.insert("skipped_symlinks".into(), json!(skipped_symlinks));
        }
        return BridgeResponse::json(201, &Value::Object(obj));
    }

    let mut attrs = format!(
        "name=\"{}\" size_bytes=\"{}\" sha256=\"{}\" media_type=\"{}\"",
        xml_escape_attr(&manifest.name),
        manifest.size_bytes,
        xml_escape_attr(&manifest.sha256),
        xml_escape_attr(&manifest.media_type),
    );
    if let Some(ref fmt) = manifest.format {
        attrs.push_str(&format!(" format=\"{}\"", xml_escape_attr(fmt)));
    }
    if let Some(fc) = manifest.file_count {
        attrs.push_str(&format!(" file_count=\"{fc}\""));
    }
    if let Some(ref bc) = manifest.base_commit {
        attrs.push_str(&format!(" base_commit=\"{}\"", xml_escape_attr(bc)));
    }
    if !skipped_symlinks.is_empty() {
        attrs.push_str(&format!(
            " skipped_symlinks=\"{}\"",
            xml_escape_attr(&skipped_symlinks.join(","))
        ));
    }
    BridgeResponse::xml(201, format!("<upload_result {attrs} />"))
}

// ---------------------------------------------------------------------------
// 8 & 9. `GET /download` and `GET /blob`
// ---------------------------------------------------------------------------

/// Resolve an attachment identifier strictly against `attachments` in the active turn.
/// Accepts only a unique filename or an exact 64-hex lowercase `sha256` digest present in
/// `attachments`; never synthesizes a manifest for unknown hashes or retired `chobits-blob://` URIs.
fn resolve_attachment_ref(
    attachments: &[AttachmentManifest],
    query_str: &str,
) -> Result<AttachmentManifest, BridgeResponse> {
    let trimmed = query_str.trim();
    if trimmed.is_empty() {
        return Err(BridgeResponse::err(400, "Attachment identifier cannot be empty"));
    }
    if trimmed.starts_with("chobits-blob://") {
        return Err(BridgeResponse::err(
            400,
            "chobits-blob:// URIs are retired; specify a unique attachment filename or full 64-hex sha256 digest",
        ));
    }
    if is_sha256_lower(trimmed) {
        if let Some(found) = attachments.iter().find(|a| a.sha256 == trimmed) {
            return Ok(found.clone());
        }
        return Err(BridgeResponse::err(
            404,
            format!("Attachment sha256 '{trimmed}' not found in current turn"),
        ));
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
                .map(|m| m.sha256.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            Err(BridgeResponse::err(
                409,
                format!(
                    "Multiple attachments named '{trimmed}'; specify the full 64-hex sha256 digest instead: {candidates}"
                ),
            ))
        }
    }
}

struct TempFileGuard(Option<PathBuf>);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(p) = self.0.take() {
            let _ = fs::remove_file(&p);
        }
    }
}

fn stream_blob_to_temp_file(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    manifest: &AttachmentManifest,
    expected_size: Option<u64>,
    as_json_err: bool,
) -> Result<(PathBuf, TempFileGuard, String, u64, String), BridgeResponse> {
    if let Some(exp) = expected_size
        && exp > inner.max_blob_bytes
    {
        return Err(BridgeResponse::err_json_or_text(
            413,
            "blob_too_large",
            format!(
                "Blob exceeds maximum allowed size ({} > {})",
                exp, inner.max_blob_bytes
            ),
            as_json_err,
        ));
    }

    // Step 1: Request read grant from core using the attempt agent_token (omit threadId and intent).
    let blob_path = format!("/api/v1/blobs/{}", manifest.sha256);
    let transfer = request_share_grant(
        inner,
        &active.agent_token,
        "GET",
        &blob_path,
        Map::new(),
        None,
        as_json_err,
    )?;

    // Step 2: Stream bytes directly from {babylonOrigin}/api/v1/blobs/<sha256> with ONLY Bearer <grant>.
    let url = format!("{}{blob_path}", transfer.babylon_origin);
    let mut resp = match inner
        .http
        .get(&url)
        .header(AUTHORIZATION, format!("Bearer {}", transfer.grant))
        .send()
    {
        Ok(r) => r,
        Err(e) => {
            return Err(BridgeResponse::err_json_or_text(
                503,
                "babylon_unavailable",
                format!("Babylon blob fetch failed: {e}"),
                as_json_err,
            ));
        }
    };
    let status = resp.status().as_u16();
    if (300..400).contains(&status) {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "redirect_rejected",
            format!("Babylon returned disallowed redirect HTTP {status}"),
            as_json_err,
        ));
    }
    if !(200..300).contains(&status) {
        let mut bytes = Vec::new();
        let _ = resp.take(MAX_JSON_BODY_BYTES as u64).read_to_end(&mut bytes);
        return Err(upstream_error_response(status, &bytes, as_json_err));
    }
    if let Some(cl) = resp
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        && cl > inner.max_blob_bytes
    {
        return Err(BridgeResponse::err_json_or_text(
            413,
            "blob_too_large",
            format!(
                "Blob Content-Length exceeds maximum allowed size ({cl} > {})",
                inner.max_blob_bytes
            ),
            as_json_err,
        ));
    }
    let media_type = resp
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(&manifest.media_type)
        .to_owned();

    let tmp_path = std::env::temp_dir().join(format!("chobits-dl-{}.tmp", Uuid::new_v4()));
    let mut tmp_file = match OpenOptions::new()
        .write(true)
        .read(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp_path)
    {
        Ok(f) => f,
        Err(e) => {
            return Err(BridgeResponse::err_json_or_text(
                500,
                "io_error",
                format!("Failed creating download staging file: {e}"),
                as_json_err,
            ));
        }
    };
    let tmp_guard = TempFileGuard(Some(tmp_path.clone()));
    let mut hasher = Sha256Hasher::new();
    let mut total_bytes = 0u64;
    let mut buf = vec![0u8; CHUNK_SIZE];
    loop {
        let n = match resp.read(&mut buf) {
            Ok(n) => n,
            Err(e) => {
                return Err(BridgeResponse::err_json_or_text(
                    502,
                    "stream_error",
                    format!("Failed reading blob stream: {e}"),
                    as_json_err,
                ));
            }
        };
        if n == 0 {
            break;
        }
        total_bytes = match total_bytes.checked_add(n as u64) {
            Some(v) => v,
            None => {
                return Err(BridgeResponse::err_json_or_text(
                    413,
                    "blob_too_large",
                    "Blob byte counter overflow",
                    as_json_err,
                ));
            }
        };
        if total_bytes > inner.max_blob_bytes {
            return Err(BridgeResponse::err_json_or_text(
                413,
                "blob_too_large",
                format!(
                    "Blob stream exceeded maximum allowed size ({})",
                    inner.max_blob_bytes
                ),
                as_json_err,
            ));
        }
        hasher.update(&buf[..n]);
        if let Err(e) = tmp_file.write_all(&buf[..n]) {
            return Err(BridgeResponse::err_json_or_text(
                500,
                "io_error",
                format!("Failed writing staged blob: {e}"),
                as_json_err,
            ));
        }
    }
    if let Err(e) = tmp_file.flush() {
        return Err(BridgeResponse::err_json_or_text(
            500,
            "io_error",
            e.to_string(),
            as_json_err,
        ));
    }
    let actual_sha = hasher.finalize_hex();
    if actual_sha != manifest.sha256 {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "digest_mismatch",
            format!(
                "Downloaded blob SHA-256 mismatch (expected {}, got {actual_sha})",
                manifest.sha256
            ),
            as_json_err,
        ));
    }
    if let Some(exp) = expected_size
        && total_bytes != exp
    {
        return Err(BridgeResponse::err_json_or_text(
            502,
            "length_mismatch",
            format!("Downloaded blob length mismatch (expected {exp}, got {total_bytes})"),
            as_json_err,
        ));
    }

    Ok((tmp_path, tmp_guard, actual_sha, total_bytes, media_type))
}

fn handle_get_download(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let target = query.get("ref").map(String::as_str).unwrap_or("");
    let extract_dir = query
        .get("extract")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let manifest = match resolve_attachment_ref(&active.attachments, target) {
        Ok(m) => m,
        Err(resp) => {
            let msg = match resp.body {
                BridgeBody::Bytes(b) => String::from_utf8_lossy(&b).into_owned(),
                BridgeBody::File { .. } => String::new(),
            };
            return BridgeResponse::err_json_or_text(resp.status, "resolve_failed", msg, as_json);
        }
    };
    let expected_size = Some(manifest.size_bytes);

    let (tmp_path, tmp_guard, actual_sha, total_bytes, media_type) =
        match stream_blob_to_temp_file(inner, active, &manifest, expected_size, as_json) {
            Ok(tuple) => tuple,
            Err(resp) => return resp,
        };

    if let Some(extract_rel) = extract_dir {
        if active.read_only {
            return BridgeResponse::err_json_or_text(
                403,
                "read_only_turn",
                "Extracting archives into workspace is disabled for read-only turns",
                as_json,
            );
        }
        let read_file = match File::open(&tmp_path) {
            Ok(f) => f,
            Err(e) => return BridgeResponse::err_json_or_text(500, "io_error", e.to_string(), as_json),
        };
        let (file_count, extracted_bytes) = match extract_tar_zst_safe(
            read_file,
            &active.working_dir,
            extract_rel,
            DEFAULT_MAX_EXTRACT_BYTES,
            DEFAULT_MAX_EXTRACT_ENTRIES,
        ) {
            Ok(pair) => pair,
            Err(e) => {
                return BridgeResponse::err_json_or_text(
                    400,
                    "extract_failed",
                    format!("Safe extraction failed: {e}"),
                    as_json,
                );
            }
        };
        if as_json {
            return BridgeResponse::json(
                200,
                &json!({
                    "name": manifest.name,
                    "sha256": actual_sha,
                    "size_bytes": total_bytes,
                    "media_type": media_type,
                    "extracted_to": extract_rel,
                    "file_count": file_count,
                    "extracted_bytes": extracted_bytes,
                }),
            );
        }
        return BridgeResponse::xml(
            200,
            format!(
                "<download_extracted name=\"{}\" sha256=\"{actual_sha}\" extracted_to=\"{}\" file_count=\"{file_count}\" extracted_bytes=\"{extracted_bytes}\" />",
                xml_escape_attr(&manifest.name),
                xml_escape_attr(extract_rel),
            ),
        );
    }

    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Writing downloaded files to workspace is disabled for read-only turns (use `erza blob cat` to inspect)",
            as_json,
        );
    }

    let safe_name = Path::new(&manifest.name)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
        .unwrap_or("blob.bin")
        .to_owned();
    let dest_rel = match validate_rel_components(&safe_name) {
        Ok(p) if !p.is_empty() => p.join("/"),
        _ => {
            return BridgeResponse::err_json_or_text(
                400,
                "invalid_filename",
                format!("Invalid download filename '{safe_name}'"),
                as_json,
            );
        }
    };
    if let Err(e) = write_file_noreplace_in_workspace(&active.working_dir, &dest_rel, &tmp_path) {
        let (status, code) = if e.kind() == io::ErrorKind::AlreadyExists {
            (409, "already_exists")
        } else {
            (400, "write_failed")
        };
        return BridgeResponse::err_json_or_text(
            status,
            code,
            format!("Refusing to write workspace path '{dest_rel}': {e}"),
            as_json,
        );
    }
    drop(tmp_guard);

    if as_json {
        return BridgeResponse::json(
            200,
            &json!({
                "name": manifest.name,
                "sha256": actual_sha,
                "size_bytes": total_bytes,
                "media_type": media_type,
                "path": dest_rel,
            }),
        );
    }
    BridgeResponse::xml(
        200,
        format!(
            "<download_saved name=\"{}\" sha256=\"{actual_sha}\" size_bytes=\"{total_bytes}\" media_type=\"{}\" path=\"{}\" />",
            xml_escape_attr(&manifest.name),
            xml_escape_attr(&media_type),
            xml_escape_attr(&dest_rel),
        ),
    )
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
    let expected_size = Some(manifest.size_bytes);
    let (tmp_path, tmp_guard, _actual_sha, total_bytes, content_type) =
        match stream_blob_to_temp_file(inner, active, &manifest, expected_size, false) {
            Ok(tuple) => tuple,
            Err(resp) => return resp,
        };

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
                format_bytes_human(total_bytes),
            ),
        ],
        body: BridgeBody::File {
            path: tmp_path,
            _guard: tmp_guard,
            len: total_bytes,
        },
    }
}

// ---------------------------------------------------------------------------
// 10. `GET /secret/{name}` -> `GET /agent/v1/secrets/{name}`
// ---------------------------------------------------------------------------

fn handle_get_secret(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    raw_name: &str,
) -> BridgeResponse {
    let name = raw_name.trim().trim_start_matches('$');
    if name.is_empty() {
        return BridgeResponse::err(400, "Secret name is required");
    }
    // Grants can change during a turn. The server checks the active attempt,
    // membership, site consent and remaining uses on every request.
    if !name.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        || !name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'@' | b'.' | b'-'))
    {
        return BridgeResponse::err(400, "Invalid secret reference");
    }
    let encoded_name: String = form_urlencoded::byte_serialize(name.as_bytes()).collect();
    let url = format!("{}/agent/v1/secrets/{encoded_name}", inner.server_url);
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
        return upstream_error_response(status, &bytes, false);
    }
    let Ok(value) = std::str::from_utf8(&bytes) else {
        return BridgeResponse::err(502, "Invalid upstream secret response");
    };
    active.redactor.register(value);
    BridgeResponse {
        status: 200,
        reason: "OK",
        content_type: "text/plain; charset=utf-8".to_owned(),
        extra_headers: vec![("Cache-Control".into(), "no-store".into())],
        body: BridgeBody::Bytes(bytes.to_vec()),
    }
}

// ---------------------------------------------------------------------------
// 10. Brokered Git commands (`/git/{repos,clone,fetch,push}` -> `/agent/v1/git/*`)
// ---------------------------------------------------------------------------

fn infer_repo_dir_from_cwd(working_dir: &Path, cwd_opt: Option<&str>) -> Option<String> {
    let raw = cwd_opt?.trim();
    if raw.is_empty() {
        return None;
    }
    let canon_cwd = realpath_best_effort(Path::new(raw));
    let rel = canon_cwd.strip_prefix(working_dir).ok()?;
    let first = rel.components().next()?;
    let seg = first.as_os_str().to_str()?.trim();
    if seg.is_empty() || seg.starts_with('.') {
        return None;
    }
    Some(seg.to_owned())
}

fn normalize_explicit_repo_dir(raw: &str) -> String {
    let trimmed = raw.trim().trim_start_matches("./").trim_end_matches('/');
    trimmed.to_owned()
}

fn post_json_upstream_once(
    inner: &ServerInner,
    agent_token: &str,
    url: &str,
    payload_bytes: &[u8],
    as_json_err: bool,
) -> Result<(u16, Value), BridgeResponse> {
    let mut builder = inner
        .http
        .post(url)
        .header(CONTENT_TYPE, "application/json")
        .body(payload_bytes.to_vec());
    if !agent_token.trim().is_empty() {
        builder = builder.header(AUTHORIZATION, format!("Bearer {}", agent_token.trim()));
    }
    let resp = builder.send().map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "upstream_unavailable",
            format!("Upstream request failed: {e}"),
            as_json_err,
        )
    })?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "upstream_error",
            format!("Failed reading upstream body: {e}"),
            as_json_err,
        )
    })?;
    if !(200..300).contains(&status) {
        return Err(upstream_error_response(status, &bytes, as_json_err));
    }
    let val = serde_json::from_slice::<Value>(&bytes).map_err(|e| {
        BridgeResponse::err_json_or_text(
            502,
            "invalid_response",
            format!("Invalid JSON response from upstream: {e}"),
            as_json_err,
        )
    })?;
    Ok((status, val))
}

fn handle_git_list_repos(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    query: &HashMap<String, String>,
) -> BridgeResponse {
    let as_json = want_json(query);
    let url = format!("{}/agent/v1/git/repos", inner.server_url);
    let val = match fetch_json_upstream(inner, &active.agent_token, &url, as_json) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(200, &val);
    }
    let mut lines = vec!["<git_repositories>".to_owned()];
    if let Some(arr) = val.get("repositories").and_then(Value::as_array) {
        for r in arr {
            let dir = r.get("dir").and_then(Value::as_str).unwrap_or("");
            let repo_url = r.get("repoUrl").and_then(Value::as_str).unwrap_or("");
            let status = r
                .get("cloneStatus")
                .and_then(Value::as_str)
                .unwrap_or("registered");
            let access = r
                .get("accessMode")
                .and_then(Value::as_str)
                .unwrap_or("readOnly");
            let force = r
                .get("allowForcePush")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let branch = r
                .get("resolvedRef")
                .or_else(|| r.get("baseRef"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let commit = r.get("headCommit").and_then(Value::as_str).unwrap_or("");
            lines.push(format!(
                "  <repo dir=\"{}\" url=\"{}\" status=\"{}\" branch=\"{}\" commit=\"{}\" access=\"{}\" allow_force_push=\"{force}\" />",
                xml_escape_attr(dir),
                xml_escape_attr(repo_url),
                xml_escape_attr(status),
                xml_escape_attr(branch),
                xml_escape_attr(commit),
                xml_escape_attr(access),
            ));
        }
    }
    lines.push("</git_repositories>".to_owned());
    BridgeResponse::xml(200, lines.join("\n"))
}

fn handle_git_clone(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    let val: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return BridgeResponse::err(400, "Invalid JSON body"),
    };
    let as_json = val
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Git clone is disabled on read-only or side-query turns",
            as_json,
        );
    }
    let mut forward = Map::new();
    let mut target_is_url = false;
    if let Some(t) = val.get("target").and_then(Value::as_str) {
        let trimmed = t.trim();
        if trimmed.contains("://") || trimmed.contains(':') {
            target_is_url = true;
            forward.insert("url".into(), Value::String(trimmed.to_owned()));
        } else {
            forward.insert("dir".into(), Value::String(normalize_explicit_repo_dir(trimmed)));
        }
    }
    if let Some(d) = val.get("dir").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !target_is_url && forward.contains_key("dir") {
            return BridgeResponse::err_json_or_text(
                400,
                "invalid_arguments",
                "Extra [DIR] argument is only valid when cloning a remote URL",
                as_json,
            );
        }
        forward.insert("dir".into(), Value::String(normalize_explicit_repo_dir(d)));
    }
    if let Some(b) = val.get("branch").and_then(Value::as_str) {
        forward.insert("branch".into(), Value::String(b.trim().to_owned()));
    }
    if let Some(sh) = val.get("shallow").and_then(Value::as_bool) {
        forward.insert("shallow".into(), Value::Bool(sh));
    }
    let payload_bytes = serde_json::to_vec(&Value::Object(forward)).unwrap_or_default();
    let url = format!("{}/agent/v1/git/clone", inner.server_url);
    let (_status, resp_val) = match post_json_upstream_once(
        inner,
        &active.agent_token,
        &url,
        &payload_bytes,
        as_json,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(200, &resp_val);
    }
    let dir = resp_val.get("dir").and_then(Value::as_str).unwrap_or("");
    let branch = resp_val
        .get("resolvedRef")
        .and_then(Value::as_str)
        .unwrap_or("HEAD");
    let commit = resp_val
        .get("headCommit")
        .and_then(Value::as_str)
        .unwrap_or("");
    BridgeResponse::xml(
        200,
        format!(
            "<git_clone dir=\"{}\" branch=\"{}\" commit=\"{}\" />",
            xml_escape_attr(dir),
            xml_escape_attr(branch),
            xml_escape_attr(commit),
        ),
    )
}

fn handle_git_fetch(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    let val: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return BridgeResponse::err(400, "Invalid JSON body"),
    };
    let as_json = val
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Git fetch is disabled on read-only or side-query turns",
            as_json,
        );
    }
    let dir_opt = val
        .get("dir")
        .and_then(Value::as_str)
        .map(normalize_explicit_repo_dir)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            infer_repo_dir_from_cwd(&active.working_dir, val.get("cwd").and_then(Value::as_str))
        });
    let mut forward = Map::new();
    if let Some(d) = dir_opt {
        forward.insert("dir".into(), Value::String(d));
    }
    if val.get("unshallow").and_then(Value::as_bool).unwrap_or(false) {
        forward.insert("unshallow".into(), Value::Bool(true));
    }
    let payload_bytes = serde_json::to_vec(&Value::Object(forward)).unwrap_or_default();
    let url = format!("{}/agent/v1/git/fetch", inner.server_url);
    let (_status, resp_val) = match post_json_upstream_once(
        inner,
        &active.agent_token,
        &url,
        &payload_bytes,
        as_json,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(200, &resp_val);
    }
    let dir = resp_val.get("dir").and_then(Value::as_str).unwrap_or("");
    let shallow = resp_val
        .get("shallow")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let count = resp_val
        .get("updatedRefs")
        .and_then(Value::as_array)
        .map_or(0, Vec::len);
    BridgeResponse::xml(
        200,
        format!(
            "<git_fetch dir=\"{}\" updated_refs=\"{count}\" shallow=\"{shallow}\" />",
            xml_escape_attr(dir),
        ),
    )
}

fn handle_git_push(
    inner: &ServerInner,
    active: &ActiveAgentTurn,
    body: &[u8],
) -> BridgeResponse {
    let val: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return BridgeResponse::err(400, "Invalid JSON body"),
    };
    let as_json = val
        .get("format")
        .and_then(Value::as_str)
        .is_some_and(|s| s.eq_ignore_ascii_case("json"));
    if active.read_only {
        return BridgeResponse::err_json_or_text(
            403,
            "read_only_turn",
            "Git push is disabled on read-only or side-query turns",
            as_json,
        );
    }
    let dir_opt = val
        .get("dir")
        .and_then(Value::as_str)
        .map(normalize_explicit_repo_dir)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            infer_repo_dir_from_cwd(&active.working_dir, val.get("cwd").and_then(Value::as_str))
        });
    let mut forward = Map::new();
    if let Some(d) = dir_opt {
        forward.insert("dir".into(), Value::String(d));
    }
    if let Some(b) = val.get("branch").and_then(Value::as_str) {
        forward.insert("branch".into(), Value::String(b.trim().to_owned()));
    }
    if let Some(r) = val.get("local_ref").and_then(Value::as_str) {
        forward.insert("localRef".into(), Value::String(r.trim().to_owned()));
    }
    if val.get("force").and_then(Value::as_bool).unwrap_or(false) {
        forward.insert("force".into(), Value::Bool(true));
    }
    let payload_bytes = serde_json::to_vec(&Value::Object(forward)).unwrap_or_default();
    let url = format!("{}/agent/v1/git/push", inner.server_url);
    let (_status, resp_val) = match post_json_upstream_once(
        inner,
        &active.agent_token,
        &url,
        &payload_bytes,
        as_json,
    ) {
        Ok(r) => r,
        Err(resp) => return resp,
    };
    if as_json {
        return BridgeResponse::json(200, &resp_val);
    }
    let dir = resp_val.get("dir").and_then(Value::as_str).unwrap_or("");
    let branch = resp_val
        .get("remoteBranch")
        .and_then(Value::as_str)
        .unwrap_or("");
    let commit = resp_val.get("commit").and_then(Value::as_str).unwrap_or("");
    let summary = resp_val
        .get("summary")
        .and_then(Value::as_str)
        .unwrap_or("pushed");
    BridgeResponse::xml(
        200,
        format!(
            "<git_push dir=\"{}\" branch=\"{}\" commit=\"{}\" summary=\"{}\" />",
            xml_escape_attr(dir),
            xml_escape_attr(branch),
            xml_escape_attr(commit),
            xml_escape_attr(summary),
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockUpstream {
        addr: String,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
        requests: Arc<Mutex<Vec<(String, String, HashMap<String, String>)>>>,
        bodies: Arc<Mutex<Vec<Vec<u8>>>>,
    }

    impl MockUpstream {
        fn start<F>(handler: F) -> Self
        where
            F: Fn(&str, &str, &HashMap<String, String>) -> (u16, &'static str, Vec<u8>)
                + Send
                + Sync
                + 'static,
        {
            Self::start_full(move |m, t, h, _b| {
                let (s, ct, body) = handler(m, t, h);
                (s, ct, Vec::new(), body)
            })
        }

        fn start_full<F>(handler: F) -> Self
        where
            F: Fn(
                    &str,
                    &str,
                    &HashMap<String, String>,
                    &[u8],
                ) -> (u16, &'static str, Vec<(String, String)>, Vec<u8>)
                + Send
                + Sync
                + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let addr = format!("http://127.0.0.1:{port}");
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let bodies = Arc::new(Mutex::new(Vec::new()));
            let stop_bg = Arc::clone(&stop);
            let req_bg = Arc::clone(&requests);
            let bodies_bg = Arc::clone(&bodies);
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
                            req.headers.clone(),
                        ));
                        bodies_bg.lock().unwrap().push(req.body.clone());
                        let (status, ct, extra_headers, body) =
                            handler(&req.method, &req.target, &req.headers, &req.body);
                        write_http_response(
                            &mut stream,
                            &BridgeResponse {
                                status,
                                reason: status_reason(status),
                                content_type: ct.to_owned(),
                                extra_headers,
                                body: BridgeBody::Bytes(body),
                            },
                        );
                    }
                }
            });

            Self {
                addr,
                stop,
                handle: Some(handle),
                requests,
                bodies,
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
    fn bridge_lifecycle_inactive_turn_and_retired_routes() {
        let bridge = AgentBridgeServer::bind("http://127.0.0.1:1").unwrap();
        let session = bridge.register_session();
        let client = Client::new();

        // No active turn -> URL file does not exist and env does not contain static CHOBITS_AGENT_URL
        let mut env = HashMap::new();
        env.insert(AGENT_BRIDGE_URL_ENV.to_owned(), "http://stale".to_owned());
        session.apply_env(&mut env);
        assert!(!env.contains_key(AGENT_BRIDGE_URL_ENV));
        assert_eq!(
            env.get(AGENT_BRIDGE_URL_FILE_ENV).map(String::as_str),
            Some(session.url_file_path().to_string_lossy().as_ref())
        );
        assert!(!session.url_file_path().exists());

        let dir = tempfile::tempdir().unwrap();
        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok-1".to_owned(),
            conversation_address: "coder@local~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("home", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![],
            redactor: Default::default(),
        });
        let url1 = guard.url();
        assert_eq!(fs::read_to_string(session.url_file_path()).unwrap().trim(), url1);

        // Retired mail routes return 404
        assert_eq!(client.post(format!("{url1}/send")).send().unwrap().status().as_u16(), 404);
        assert_eq!(client.get(format!("{url1}/mailbox")).send().unwrap().status().as_u16(), 404);
        assert_eq!(client.get(format!("{url1}/status/msg-1")).send().unwrap().status().as_u16(), 404);

        drop(guard);
        assert!(!session.url_file_path().exists());
        assert_eq!(client.get(format!("{url1}/thread")).send().unwrap().status().as_u16(), 401);

        // Next turn rotates to a brand new URL token
        let guard2 = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok-2".to_owned(),
            conversation_address: "coder@local~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("home", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![],
            redactor: Default::default(),
        });
        assert_ne!(guard2.url(), url1);
        assert_eq!(client.get(format!("{url1}/thread")).send().unwrap().status().as_u16(), 401);
        drop(guard2);
    }

    #[test]
    fn bridge_reply_idempotency_spawn_initial_post_seq_and_error_json() {
        let up = MockUpstream::start(|method, target, headers| {
            match (method, target) {
                ("POST", "/agent/v1/reply") => {
                    assert!(headers.get("idempotency-key").is_some_and(|s| !s.is_empty()));
                    (
                        200,
                        "application/json",
                        br#"{"post_seq":19,"operation_id":"op-1"}"#.to_vec(),
                    )
                }
                ("GET", "/agent/v1/workers") => (
                    200,
                    "application/json",
                    serde_json::to_vec(&json!([{
                        "address": "codex@site-b",
                        "site": "site-b",
                        "harness": "codex",
                        "status": "online",
                        "modelsLoading": false,
                        "permission": "workspace-write",
                        "allowedPermissions": ["read-only", "workspace-write"],
                        "resources": {"cpuUsagePct": 42, "diskAvailableBytes": 999},
                        "defaultModel": "rev-1",
                        "models": []
                    }]))
                    .unwrap(),
                ),
                ("POST", "/agent/v1/spawn") => (
                    201,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "id": "res-7",
                        "status": "reserved",
                        "agentId": "b4a50aba-f266-4397-8cb5-1ff366366405",
                        "address": "reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
                        "handle": "@reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
                        "workerAddress": "codex@site-b",
                        "harness": "codex",
                        "model": "rev-1",
                        "reasoningEffort": "high",
                        "sandboxMode": "read-only"
                    }))
                    .unwrap(),
                ),
                ("GET", "/agent/v1/thread/status") => (
                    200,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "homeSite": "site-a",
                        "threadId": "th-1",
                        "runs": [{
                            "runId": "run-1",
                            "status": "held",
                            "handle": "@reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
                            "executingSite": "site-b",
                            "triggeredBySeq": 18,
                            "summary": "Awaiting spawn approval"
                        }],
                        "reservations": [{
                            "id": "res-7",
                            "status": "pending_approval",
                            "handle": "@reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
                            "address": "reviewer@site-b~b4a50aba-f266-4397-8cb5-1ff366366405",
                            "workerAddress": "codex@site-b",
                            "harness": "codex",
                            "model": "rev-1",
                            "reasoningEffort": "high",
                            "sandboxMode": "read-only"
                        }]
                    }))
                    .unwrap(),
                ),
                ("GET", "/agent/v1/secrets/API_KEY%40home") => {
                    (200, "text/plain", b"remote-value".to_vec())
                }
                ("GET", "/agent/v1/secrets/API_KEY") => {
                    assert_eq!(headers.get("authorization").map(String::as_str), Some("Bearer tok"));
                    (200, "text/plain", b"super-secret".to_vec())
                }
                ("GET", "/agent/v1/posts/5?chain=true&replies=true") => (
                    200,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "chain": [{"seq": 1, "author": "alice@site-a", "body": "parent"}],
                        "post": {"seq": 5, "author": "bob@site-a", "inReplyTo": 1, "body": "focus"},
                        "replies": [{"seq": 6, "author": "carol@site-a", "inReplyTo": 5, "body": "child"}]
                    }))
                    .unwrap(),
                ),
                _ => (
                    409,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "error": "ambiguous harness",
                        "status": 409,
                        "details": {
                            "code": "ambiguous_worker",
                            "alternatives": ["codex@site-a", "codex@site-b"]
                        }
                    }))
                    .unwrap(),
                ),
            }
        });

        let bridge = AgentBridgeServer::bind(&up.addr).unwrap();
        let session = bridge.register_session();
        let dir = tempfile::tempdir().unwrap();
        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![],
            redactor: Default::default(),
        });

        let client = Client::new();
        // Reply assigns stable Idempotency-Key
        let reply = client
            .post(format!("{}/reply", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"to": 12, "text": "@deepseek go"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(reply.status().as_u16(), 200);
        let reply_xml = reply.text().unwrap();
        assert!(reply_xml.contains("post_seq=\"19\""));

        // A new grant can be redeemed after the turn has started. Always call /agent/v1/secrets/API_KEY
        let sec = client.get(format!("{}/secret/API_KEY", guard.url())).send().unwrap();
        assert_eq!(sec.status().as_u16(), 200);
        assert_eq!(sec.text().unwrap(), "super-secret");
        let remote = client.get(format!("{}/secret/API_KEY%40home", guard.url())).send().unwrap();
        assert_eq!(remote.text().unwrap(), "remote-value");
        let reply = client.post(format!("{}/reply", guard.url()))
            .body(serde_json::to_vec(&json!({"to": 12, "text": "super-secret remote-value"})).unwrap())
            .send().unwrap();
        assert!(reply.status().is_success());
        let bodies = up.bodies.lock().unwrap();
        let body: Value = serde_json::from_slice(bodies.last().unwrap()).unwrap();
        assert_eq!(body["text"], "[REDACTED] [REDACTED]");
        drop(bodies);

        // Post detail handles {chain, post, replies}
        let post_xml = client
            .get(format!("{}/post/5?chain=true&replies=true", guard.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(post_xml.contains("seq=\"1\"") && post_xml.contains("seq=\"5\"") && post_xml.contains("seq=\"6\""));

        // Harnesses XML includes allowed_permissions
        let h_xml = client.get(format!("{}/harnesses", guard.url())).send().unwrap().text().unwrap();
        assert!(h_xml.contains("allowed_permissions=\"read-only,workspace-write\""));

        assert!(h_xml.contains(r#"cpu_usage_pct="42""#));
        assert!(h_xml.contains(r#"disk_available_bytes="999""#));

        // Spawn returns 201 reservation XML immediately with handle
        let s_resp = client
            .post(format!("{}/spawn", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"worker_address": "codex@site-b"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(s_resp.status().as_u16(), 201);
        let s_xml = s_resp.text().unwrap();
        assert!(s_xml.contains("<agent_reservation ") && s_xml.contains("status=\"reserved\"") && s_xml.contains("handle=\"@reviewer@site-b~"));

        // Thread status returns runs & reservations XML
        let st_xml = client
            .get(format!("{}/status", guard.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(st_xml.contains("<thread_status>") && st_xml.contains("status=\"held\"") && st_xml.contains("status=\"pending_approval\""));

        // Retired /spawns and /spawn/{id} routes return 404
        assert_eq!(client.get(format!("{}/spawns", guard.url())).send().unwrap().status().as_u16(), 404);
        assert_eq!(client.get(format!("{}/spawn/sr-7", guard.url())).send().unwrap().status().as_u16(), 404);

        // Upstream JSON error envelope mapped to {code, message, ...}
        let err_resp = upstream_error_response(
            409,
            br#"{"error":"ambiguous","status":409,"details":{"code":"ambiguous_worker","alternatives":["codex@site-a","codex@site-b"]}}"#,
            true,
        );
        let err_val: Value = match err_resp.body {
            BridgeBody::Bytes(b) => serde_json::from_slice(&b).unwrap(),
            BridgeBody::File { .. } => panic!("expected bytes"),
        };
        assert_eq!(err_val["code"], "ambiguous_worker");
        assert_eq!(err_val["alternatives"][0], "codex@site-a");
        assert!(!up.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn bridge_enforces_blob_size_limit_and_zero_byte_exact_length() {
        let mut h = Sha256Hasher::new();
        h.update(b"hello world");
        let sha_big = h.finalize_hex();
        let sha_empty = Sha256Hasher::new().finalize_hex();
        let sha_big_resp = sha_big.clone();
        let sha_empty_resp = sha_empty.clone();

        let share = MockUpstream::start(move |method, target, headers| {
            assert_eq!(
                headers.get("authorization").map(String::as_str),
                Some("Bearer share-grant-dl"),
                "Share Server must receive ONLY the transfer grant"
            );
            if method == "GET" && target == format!("/api/v1/blobs/{sha_big_resp}") {
                (200, "text/plain", b"hello world".to_vec())
            } else if method == "GET" && target == format!("/api/v1/blobs/{sha_empty_resp}") {
                (200, "text/plain", b"abc".to_vec())
            } else {
                (404, "text/plain", b"not found".to_vec())
            }
        });
        let share_origin = share.addr.clone();

        let core = MockUpstream::start_full(move |method, target, headers, _body| {
            if method == "POST" && target == "/agent/v1/grants" {
                assert_eq!(
                    headers.get("authorization").map(String::as_str),
                    Some("Bearer tok")
                );
                (
                    200,
                    "application/json",
                    Vec::new(),
                    serde_json::to_vec(&json!({
                        "grant": "share-grant-dl",
                        "babylonOrigin": share_origin,
                        "expiresAt": "2026-12-29T12:00:00Z"
                    }))
                    .unwrap(),
                )
            } else {
                (404, "text/plain", Vec::new(), b"not found".to_vec())
            }
        });

        let bridge = AgentBridgeServer::bind_with_max_blob_bytes(&core.addr, 5).unwrap();
        let session = bridge.register_session();
        let dir = tempfile::tempdir().unwrap();
        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![
                AttachmentManifest {
                    name: "big.txt".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 11,
                    sha256: sha_big.clone(),
                    ..Default::default()
                },
                AttachmentManifest {
                    name: "empty.txt".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 0,
                    sha256: sha_empty.clone(),
                    ..Default::default()
                },
            ],
            redactor: Default::default(),
        });

        let client = Client::new();
        let resp_big = client.get(format!("{}/blob/{sha_big}", guard.url())).send().unwrap();
        assert_eq!(resp_big.status().as_u16(), 413);

        // Zero-byte attachment receiving non-empty payload from Share Server must fail mismatch check
        let resp_empty = client.get(format!("{}/blob/{sha_empty}", guard.url())).send().unwrap();
        assert_eq!(resp_empty.status().as_u16(), 502);

        // Core must never receive /api/v1/blobs traffic
        assert!(
            core.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, path, _)| !path.starts_with("/api/v1/blobs"))
        );
    }

    #[test]
    fn r10_format_post_xml_matches_json_fold_and_attachment_fields() {
        let participants = ParticipantDirectory::from_addresses([
            "alice@site-a~11111111-2222-4333-8444-555555555555",
        ]);
        let post = serde_json::json!({
            "seq": 5,
            "author": "alice@site-a~11111111-2222-4333-8444-555555555555",
            "in_reply_to": 2,
            "created_at": "2026-12-26T01:02:03Z",
            "is_agreement": true,
            "reviewer": "alice@site-a~11111111-2222-4333-8444-555555555555",
            "fused_into_seq": 9,
            "fused_source_seqs": [2, 3, 4],
            "body": "Fused summary",
            "attachments": [
                {
                    "name": "patch.tar.zst",
                    "sha256": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
                    "media_type": "application/zstd",
                    "size_bytes": 123,
                    "format": "tar.zst",
                    "file_count": 4,
                    "base_commit": "deadbeef"
                }
            ]
        });
        let xml = format_post_xml(&post, 0, &participants);
        assert!(xml.contains("created_at=\"2026-12-26T01:02:03Z\""), "{xml}");
        assert!(xml.contains("is_agreement=\"true\""), "{xml}");
        assert!(xml.contains("reviewer=\"alice@site-a~11111111-2222-4333-8444-555555555555\""), "{xml}");
        assert!(xml.contains("fused_into_seq=\"9\""), "{xml}");
        assert!(xml.contains("fused_source_seqs=\"2,3,4\""), "{xml}");
        assert!(xml.contains("<attachments>"), "{xml}");
        assert!(xml.contains("name=\"patch.tar.zst\""), "{xml}");
        assert!(xml.contains("format=\"tar.zst\""), "{xml}");
        assert!(xml.contains("file_count=\"4\""), "{xml}");
        assert!(xml.contains("base_commit=\"deadbeef\""), "{xml}");
    }

    #[test]
    fn bridge_attachment_resolution_reply_manifests_upload_and_blob_uri_retirement() {
        let sha_a = "a".repeat(64);
        let sha_dup1 = "b".repeat(64);
        let sha_dup2 = "c".repeat(64);
        let sha_unknown = "d".repeat(64);
        let file_bytes = b"diff --git a/x b/x\n";
        let mut h = Sha256Hasher::new();
        h.update(file_bytes);
        let uploaded_sha = h.finalize_hex();
        let uploaded_sha_resp = uploaded_sha.clone();
        let share = MockUpstream::start(move |method, target, headers| match (method, target) {
            ("POST", t) if t.starts_with("/api/v1/blobs?") => {
                assert_eq!(
                    headers.get("authorization").map(String::as_str),
                    Some("Bearer share-grant-upload"),
                    "Share Server must receive ONLY Bearer <grant>, never agent_token"
                );
                (
                    201,
                    "application/json",
                    serde_json::to_vec(&json!({
                        "name": "change.patch",
                        "media_type": "text/x-diff",
                        "size_bytes": file_bytes.len(),
                        "sha256": uploaded_sha_resp,
                    }))
                    .unwrap(),
                )
            }
            _ => (404, "text/plain", b"not found".to_vec()),
        });
        let share_origin = share.addr.clone();

        let up = MockUpstream::start_full(move |method, target, headers, _body| {
            match (method, target) {
                ("POST", "/agent/v1/grants") => {
                    assert_eq!(
                        headers.get("authorization").map(String::as_str),
                        Some("Bearer tok"),
                        "Core /agent/v1/grants must receive Bearer <agent_token>"
                    );
                    (
                        200,
                        "application/json",
                        Vec::new(),
                        serde_json::to_vec(&json!({
                            "grant": "share-grant-upload",
                            "babylonOrigin": share_origin,
                            "expiresAt": "2026-12-29T12:00:00Z"
                        }))
                        .unwrap(),
                    )
                }
                ("POST", "/agent/v1/reply") => (
                    200,
                    "application/json",
                    Vec::new(),
                    br#"{"post_seq":21,"operation_id":"op-attach"}"#.to_vec(),
                ),
                ("GET", "/agent/v1/posts/3") => (
                    200,
                    "application/json",
                    Vec::new(),
                    serde_json::to_vec(&json!({
                        "post": {
                            "seq": 3,
                            "author": "alice@site-a~11111111-2222-4333-8444-555555555555",
                            "body": format!(
                                "Old ref chobits-blob://sha256/{}/old.txt and http://host/api/v1/blobs/{} with chobits-secret://AbCdEfGhIjKlMnOpQrSt/API_TOKEN",
                                "a".repeat(64),
                                "a".repeat(64),
                            ),
                            "attachments": []
                        }
                    }))
                    .unwrap(),
                ),
                _ => (404, "text/plain", Vec::new(), b"not found".to_vec()),
            }
        });

        let bridge = AgentBridgeServer::bind(&up.addr).unwrap();
        let session = bridge.register_session();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("change.patch"), file_bytes).unwrap();

        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![
                AttachmentManifest {
                    name: "unique.txt".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 10,
                    sha256: sha_a.clone(),
                    ..Default::default()
                },
                AttachmentManifest {
                    name: "dup.log".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 20,
                    sha256: sha_dup1.clone(),
                    ..Default::default()
                },
                AttachmentManifest {
                    name: "dup.log".to_owned(),
                    media_type: "text/plain".to_owned(),
                    size_bytes: 30,
                    sha256: sha_dup2.clone(),
                    ..Default::default()
                },
            ],
            redactor: Default::default(),
        });

        let client = Client::new();

        // 1. Upload returns verified manifest fields without `ref` in JSON and XML
        let up_json_resp = client
            .post(format!("{}/upload", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "change.patch", "format": "json"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(up_json_resp.status().as_u16(), 201);
        let up_val: Value = serde_json::from_slice(&up_json_resp.bytes().unwrap()).unwrap();
        assert!(up_val.get("ref").is_none(), "upload JSON must not contain ref: {up_val}");
        assert_eq!(up_val["name"], "change.patch");
        assert_eq!(up_val["media_type"], "text/x-diff");
        assert_eq!(up_val["size_bytes"], file_bytes.len());
        assert_eq!(up_val["sha256"], uploaded_sha);

        let up_xml_resp = client
            .post(format!("{}/upload", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "change.patch"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(up_xml_resp.status().as_u16(), 201);
        let up_xml = up_xml_resp.text().unwrap();
        assert!(!up_xml.contains("ref="), "upload XML must not contain ref=: {up_xml}");
        assert!(!up_xml.contains("chobits-blob://"), "{up_xml}");
        assert!(up_xml.contains(&format!("sha256=\"{uploaded_sha}\"")), "{up_xml}");

        // 2. Reply resolves --attach refs (by name & exact 64-hex), deduplicates by sha256, sends structured `attachments` (no `attachRefs`)
        let reply_resp = client
            .post(format!("{}/reply", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "to": 5,
                    "text": "Attached patch and log",
                    "silent": true,
                    "attach": ["change.patch", uploaded_sha, sha_dup1],
                    "format": "json"
                }))
                .unwrap(),
            )
            .send()
            .unwrap();
        assert_eq!(reply_resp.status().as_u16(), 200);
        let sent_body: Value =
            serde_json::from_slice(up.bodies.lock().unwrap().last().unwrap()).unwrap();
        assert_eq!(sent_body["silent"], true);
        assert!(sent_body.get("attachRefs").is_none(), "{sent_body}");
        let sent_atts = sent_body["attachments"].as_array().unwrap();
        assert_eq!(sent_atts.len(), 2, "{sent_body}");
        assert_eq!(sent_atts[0]["name"], "change.patch");
        assert_eq!(sent_atts[0]["sha256"], uploaded_sha);
        assert_eq!(sent_atts[1]["name"], "dup.log");
        assert_eq!(sent_atts[1]["sha256"], sha_dup1);

        // 3. Reject chobits-blob:// URI, short hex prefix, and unauthorized 64-hex digest
        for (bad_ref, expected_status) in [
            (format!("chobits-blob://sha256/{sha_a}/unique.txt"), 400u16),
            (sha_a[..12].to_owned(), 404u16),
            (sha_unknown.clone(), 404u16),
        ] {
            let r = client
                .post(format!("{}/reply", guard.url()))
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&json!({"to": 5, "text": "x", "attach": [bad_ref]})).unwrap())
                .send()
                .unwrap();
            assert_eq!(r.status().as_u16(), expected_status, "bad_ref={bad_ref}");

            let b = client
                .get(format!("{}/blob?ref={}", guard.url(), bad_ref))
                .send()
                .unwrap();
            assert_eq!(b.status().as_u16(), expected_status, "blob bad_ref={bad_ref}");
        }

        // 4. Duplicate filename returns 409 Conflict listing full 64-hex digests
        let dup_resp = client
            .post(format!("{}/reply", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"to": 5, "text": "x", "attach": ["dup.log"]})).unwrap())
            .send()
            .unwrap();
        assert_eq!(dup_resp.status().as_u16(), 409);
        let dup_body = dup_resp.text().unwrap();
        assert!(dup_body.contains(&sha_dup1), "{dup_body}");
        assert!(dup_body.contains(&sha_dup2), "{dup_body}");

        // 5. Historical chobits-blob:// and /api/v1/blobs/<sha> prose stays intact & inert, while chobits-secret:// is scrubbed
        let post_xml = client
            .get(format!("{}/post/3", guard.url()))
            .send()
            .unwrap()
            .text()
            .unwrap();
        assert!(post_xml.contains(&format!("chobits-blob://sha256/{sha_a}/old.txt")), "{post_xml}");
        assert!(post_xml.contains(&format!("http://host/api/v1/blobs/{sha_a}")), "{post_xml}");
        assert!(post_xml.contains("$API_TOKEN"), "{post_xml}");
        assert!(!post_xml.contains("AbCdEfGhIjKlMnOpQrSt"), "{post_xml}");
        assert!(
            up.requests
                .lock()
                .unwrap()
                .iter()
                .all(|(_, path, _)| !path.starts_with("/api/v1/blobs")),
            "Core must never receive /api/v1/blobs bytes"
        );
        assert_eq!(share.requests.lock().unwrap().len(), 2);
    }

    #[test]
    fn bridge_direct_share_server_grant_flow_and_error_handling() {
        let agent_tok = "attempt-secret-tok-999";
        let upload_grant = "grant-upload-xyz";
        let download_grant = "grant-download-uvw";

        let file_bytes = b"diff --git a/src/lib.rs b/src/lib.rs\n+fixed\n";
        let mut h = Sha256Hasher::new();
        h.update(file_bytes);
        let file_sha = h.finalize_hex();

        let dl_bytes = b"downloaded immutable artifact payload\n";
        let mut dh = Sha256Hasher::new();
        dh.update(dl_bytes);
        let dl_sha = dh.finalize_hex();

        let stored_blobs: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::new(Mutex::new(HashMap::new()));
        stored_blobs
            .lock()
            .unwrap()
            .insert(dl_sha.clone(), dl_bytes.to_vec());

        // Share Server mock: accepts ONLY Bearer <grant>, rejects agent_token, verifies exact streamed bytes
        let stored_for_share = Arc::clone(&stored_blobs);
        let share = MockUpstream::start_full(move |method, target, headers, body| {
            let auth = headers.get("authorization").map(String::as_str).unwrap_or("");
            assert!(
                !auth.contains(agent_tok),
                "agent_token must NEVER be sent to Share Server!"
            );
            match (method, target) {
                ("POST", t) if t.starts_with("/api/v1/blobs?name=") => {
                    assert_eq!(auth, format!("Bearer {upload_grant}"));
                    let parsed = Url::parse(&format!("http://127.0.0.1{t}")).unwrap();
                    let name = parsed
                        .query_pairs()
                        .find(|(k, _)| k == "name")
                        .map(|(_, v)| v.into_owned())
                        .unwrap_or_else(|| "blob.bin".to_owned());
                    let mut hasher = Sha256Hasher::new();
                    hasher.update(body);
                    let actual_sha = hasher.finalize_hex();
                    stored_for_share
                        .lock()
                        .unwrap()
                        .insert(actual_sha.clone(), body.to_vec());
                    let media_type = headers
                        .get("content-type")
                        .cloned()
                        .unwrap_or_else(|| "application/octet-stream".to_owned());
                    let mut manifest = json!({
                        "name": name,
                        "media_type": media_type,
                        "size_bytes": body.len(),
                        "sha256": actual_sha,
                    });
                    if let Some(fmt) = headers.get("x-chobits-format") {
                        manifest["format"] = json!(fmt);
                    }
                    if let Some(fc) = headers
                        .get("x-chobits-file-count")
                        .and_then(|s| s.parse::<u64>().ok())
                    {
                        manifest["file_count"] = json!(fc);
                    }
                    (
                        201,
                        "application/json",
                        Vec::new(),
                        serde_json::to_vec(&manifest).unwrap(),
                    )
                }
                ("GET", t) if t.starts_with("/api/v1/blobs/") => {
                    assert_eq!(auth, format!("Bearer {download_grant}"));
                    let sha = t.trim_start_matches("/api/v1/blobs/");
                    if let Some(bytes) = stored_for_share.lock().unwrap().get(sha).cloned() {
                        (200, "text/plain", Vec::new(), bytes)
                    } else {
                        (404, "application/json", Vec::new(), br#"{"error":"not found"}"#.to_vec())
                    }
                }
                _ => (404, "text/plain", Vec::new(), b"not found".to_vec()),
            }
        });

        let share_origin = share.addr.clone();
        let use_origin_fallback = Arc::new(AtomicBool::new(false));
        let use_origin_fallback_core = Arc::clone(&use_origin_fallback);

        // Core mock: accepts ONLY Bearer <agent_token> on /agent/v1/grants; never accepts /api/v1/blobs
        let core = MockUpstream::start_full(move |method, target, headers, body| {
            assert!(
                !target.starts_with("/api/v1/blobs"),
                "Core must NEVER receive /api/v1/blobs traffic (got {method} {target})"
            );
            let auth = headers.get("authorization").map(String::as_str).unwrap_or("");
            assert_eq!(auth, format!("Bearer {agent_tok}"));
            if method == "POST" && target == "/agent/v1/grants" {
                let req: Value = serde_json::from_slice(body).unwrap();
                assert_eq!(req["service"], "babylon");
                assert!(
                    req.get("threadId").is_none(),
                    "Agent grant request must omit threadId: {req}"
                );
                let grant_val = match req["method"].as_str() {
                    Some("POST") => {
                        assert_eq!(req["path"], "/api/v1/blobs");
                        assert!(req["query"]["name"].is_string());
                        assert!(req["intent"]["size_bytes"].is_u64());
                        assert!(is_sha256_lower(req["intent"]["sha256"].as_str().unwrap()));
                        assert!(req["intent"]["media_type"].is_string());
                        upload_grant
                    }
                    Some("GET") => {
                        assert!(req["path"].as_str().unwrap().starts_with("/api/v1/blobs/"));
                        assert_eq!(req["query"], json!({}));
                        assert!(
                            req.get("intent").is_none(),
                            "GET grant request must omit intent: {req}"
                        );
                        download_grant
                    }
                    other => panic!("unexpected grant method: {other:?}"),
                };
                let resp_json = if use_origin_fallback_core.load(Ordering::Acquire) {
                    json!({
                        "grant": grant_val,
                        "origin": share_origin,
                        "expiresAt": "2026-12-29T12:00:00Z"
                    })
                } else {
                    json!({
                        "grant": grant_val,
                        "babylonOrigin": share_origin,
                        "expiresAt": "2026-12-29T12:00:00Z"
                    })
                };
                (
                    200,
                    "application/json",
                    Vec::new(),
                    serde_json::to_vec(&resp_json).unwrap(),
                )
            } else {
                (404, "text/plain", Vec::new(), b"not found".to_vec())
            }
        });

        let bridge = AgentBridgeServer::bind(&core.addr).unwrap();
        let session = bridge.register_session();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("fix.patch"), file_bytes).unwrap();
        fs::create_dir_all(dir.path().join("pkg")).unwrap();
        fs::write(dir.path().join("pkg/hello.txt"), b"inside dir\n").unwrap();

        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: agent_tok.to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![AttachmentManifest {
                name: "input.txt".to_owned(),
                media_type: "text/plain".to_owned(),
                size_bytes: dl_bytes.len() as u64,
                sha256: dl_sha.clone(),
                ..Default::default()
            }],
            redactor: Default::default(),
        });

        let client = Client::new();

        // 1. Single-file upload binds precomputed sha256 + size_bytes in grant intent and streams to Share Server
        let up_resp = client
            .post(format!("{}/upload", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "fix.patch", "format": "json"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(up_resp.status().as_u16(), 201);
        let up_val: Value = serde_json::from_slice(&up_resp.bytes().unwrap()).unwrap();
        assert_eq!(up_val["sha256"], file_sha);
        assert_eq!(up_val["size_bytes"], file_bytes.len());
        let first_grant_body: Value =
            serde_json::from_slice(&core.bodies.lock().unwrap()[0]).unwrap();
        assert_eq!(first_grant_body["intent"]["sha256"], file_sha);
        assert_eq!(first_grant_body["intent"]["size_bytes"], file_bytes.len());
        assert_eq!(first_grant_body["query"]["name"], "fix.patch");

        // 2. Directory archive upload precomputes tar.zst sha256 + size_bytes from temp file before grant
        let dir_up_resp = client
            .post(format!("{}/upload", guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "pkg", "format": "json"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(dir_up_resp.status().as_u16(), 201);
        let dir_up_val: Value = serde_json::from_slice(&dir_up_resp.bytes().unwrap()).unwrap();
        assert_eq!(dir_up_val["name"], "pkg.tar.zst");
        assert_eq!(dir_up_val["format"], "tar.zst");
        assert_eq!(dir_up_val["file_count"], 1);
        let second_grant_body: Value =
            serde_json::from_slice(&core.bodies.lock().unwrap()[1]).unwrap();
        assert_eq!(second_grant_body["query"]["name"], "pkg.tar.zst");
        assert_eq!(second_grant_body["intent"]["sha256"], dir_up_val["sha256"]);
        assert_eq!(
            second_grant_body["intent"]["size_bytes"],
            dir_up_val["size_bytes"]
        );
        assert_eq!(second_grant_body["intent"]["format"], "tar.zst");
        assert_eq!(second_grant_body["intent"]["file_count"], 1);

        // 3. Download & blob stream directly from Share Server using GET grant (also testing `origin` fallback)
        let dl_resp = client
            .get(format!("{}/download?ref=input.txt&format=json", guard.url()))
            .send()
            .unwrap();
        assert_eq!(dl_resp.status().as_u16(), 200);
        assert_eq!(fs::read(dir.path().join("input.txt")).unwrap(), dl_bytes);

        use_origin_fallback.store(true, Ordering::Release);
        let blob_resp = client
            .get(format!("{}/blob/input.txt", guard.url()))
            .send()
            .unwrap();
        assert_eq!(blob_resp.status().as_u16(), 200);
        assert_eq!(blob_resp.bytes().unwrap().as_ref(), dl_bytes);

        // 4. Redirect from Share Server is rejected (never followed)
        let redirect_share = MockUpstream::start_full(|_m, _t, _h, _b| {
            (
                302,
                "text/plain",
                vec![("Location".to_owned(), "http://127.0.0.1:1/steal".to_owned())],
                b"redirect".to_vec(),
            )
        });
        let redir_origin = redirect_share.addr.clone();
        let redir_core = MockUpstream::start_full(move |_m, _t, _h, _b| {
            (
                200,
                "application/json",
                Vec::new(),
                serde_json::to_vec(&json!({
                    "grant": "grant-redir",
                    "babylonOrigin": redir_origin,
                }))
                .unwrap(),
            )
        });
        let redir_bridge = AgentBridgeServer::bind(&redir_core.addr).unwrap();
        let redir_session = redir_bridge.register_session();
        let redir_guard = redir_session.activate_turn(ActiveAgentTurn {
            agent_token: agent_tok.to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![AttachmentManifest {
                name: "input.txt".to_owned(),
                media_type: "text/plain".to_owned(),
                size_bytes: dl_bytes.len() as u64,
                sha256: dl_sha.clone(),
                ..Default::default()
            }],
            redactor: Default::default(),
        });
        let redir_res = client
            .get(format!("{}/download?ref=input.txt&format=json", redir_guard.url()))
            .send()
            .unwrap();
        assert_eq!(redir_res.status().as_u16(), 502);
        let redir_err: Value = serde_json::from_slice(&redir_res.bytes().unwrap()).unwrap();
        assert_eq!(redir_err["code"], "redirect_rejected");

        // 5. Core error codes (`503 babylon_unavailable`, `403 attempt_fenced`, `409 stage_expired`) surface cleanly
        let err_core = MockUpstream::start_full(|method, target, _h, body| {
            if method == "POST" && target == "/agent/v1/grants" {
                let req: Value = serde_json::from_slice(body).unwrap();
                if req["method"] == "POST" {
                    (
                        503,
                        "application/json",
                        Vec::new(),
                        serde_json::to_vec(&json!({
                            "error": "Babylon is offline",
                            "status": 503,
                            "details": { "code": "babylon_unavailable" }
                        }))
                        .unwrap(),
                    )
                } else {
                    (
                        403,
                        "application/json",
                        Vec::new(),
                        serde_json::to_vec(&json!({
                            "error": "Attempt was fenced",
                            "status": 403,
                            "details": { "code": "attempt_fenced" }
                        }))
                        .unwrap(),
                    )
                }
            } else if method == "POST" && target == "/agent/v1/reply" {
                (
                    409,
                    "application/json",
                    Vec::new(),
                    serde_json::to_vec(&json!({
                        "error": "Staged blob expired; re-upload before replying",
                        "status": 409,
                        "details": { "code": "stage_expired" }
                    }))
                    .unwrap(),
                )
            } else {
                (404, "text/plain", Vec::new(), b"not found".to_vec())
            }
        });
        let err_bridge = AgentBridgeServer::bind(&err_core.addr).unwrap();
        let err_session = err_bridge.register_session();
        let err_guard = err_session.activate_turn(ActiveAgentTurn {
            agent_token: agent_tok.to_owned(),
            conversation_address: "coder@site-a~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("site-a", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: false,
            participants: vec![],
            attachments: vec![AttachmentManifest {
                name: "input.txt".to_owned(),
                media_type: "text/plain".to_owned(),
                size_bytes: dl_bytes.len() as u64,
                sha256: dl_sha.clone(),
                ..Default::default()
            }],
            redactor: Default::default(),
        });

        // 503 babylon_unavailable on upload (JSON + text)
        let r503_json = client
            .post(format!("{}/upload", err_guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "fix.patch", "format": "json"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(r503_json.status().as_u16(), 503);
        let v503: Value = serde_json::from_slice(&r503_json.bytes().unwrap()).unwrap();
        assert_eq!(v503["code"], "babylon_unavailable");

        let r503_text = client
            .post(format!("{}/upload", err_guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&json!({"path": "fix.patch"})).unwrap())
            .send()
            .unwrap();
        assert_eq!(r503_text.status().as_u16(), 503);
        assert!(r503_text.text().unwrap().contains("babylon_unavailable"));

        // 403 attempt_fenced on download grant rejection
        let r403 = client
            .get(format!("{}/download?ref=input.txt&format=json", err_guard.url()))
            .send()
            .unwrap();
        assert_eq!(r403.status().as_u16(), 403);
        let v403: Value = serde_json::from_slice(&r403.bytes().unwrap()).unwrap();
        assert_eq!(v403["code"], "attempt_fenced");

        // 409 stage_expired on reply
        let r409 = client
            .post(format!("{}/reply", err_guard.url()))
            .header(CONTENT_TYPE, "application/json")
            .body(
                serde_json::to_vec(&json!({
                    "to": 5,
                    "text": "attaching",
                    "attach": ["input.txt"],
                    "format": "json"
                }))
                .unwrap(),
            )
            .send()
            .unwrap();
        assert_eq!(r409.status().as_u16(), 409);
        let v409: Value = serde_json::from_slice(&r409.bytes().unwrap()).unwrap();
        assert_eq!(v409["code"], "stage_expired");
    }
}
