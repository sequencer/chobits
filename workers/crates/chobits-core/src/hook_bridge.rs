//! Shared loopback HTTP hook bridge, `--hook-relay` CLI helper, JSONL transcript tailer,
//! and PTY bracketed-paste prompt sanitization for interactive harness workers.

use crate::config::which;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// Environment variable carrying the per-session loopback hook bridge URL.
pub const HOOK_BRIDGE_URL_ENV: &str = "CHOBITS_HOOK_BRIDGE_URL";

const MAX_HOOK_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const HOOK_IO_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_TIMEOUT: Duration = Duration::from_secs(5);

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

/// Event delivered by a harness hook (HTTP hook or command relay) to `HookBridgeServer`.
#[derive(Debug, Clone)]
pub struct HookEvent {
    pub received_at: Instant,
    pub event_name: String,
    pub payload: Value,
}

impl HookEvent {
    pub fn from_payload(payload: Value) -> Self {
        let event_name = payload
            .get("hook_event_name")
            .or_else(|| payload.get("hookEventName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("")
            .to_owned();
        Self {
            received_at: Instant::now(),
            event_name,
            payload,
        }
    }
}

/// Dynamic callback returning the JSON response body for an incoming hook POST.
pub type HookResponder = Arc<dyn Fn(&HookEvent) -> Value + Send + Sync>;

struct SessionState {
    events: Mutex<Vec<HookEvent>>,
    cond: Condvar,
    responder: Mutex<Option<HookResponder>>,
}

impl SessionState {
    fn new() -> Self {
        Self {
            events: Mutex::new(Vec::new()),
            cond: Condvar::new(),
            responder: Mutex::new(None),
        }
    }

    fn record_and_respond(&self, event: HookEvent) -> Value {
        let responder = lock_unpoisoned(&self.responder).clone();
        let response = responder
            .map(|cb| cb(&event))
            .unwrap_or_else(|| json!({}));
        {
            let mut events = lock_unpoisoned(&self.events);
            events.push(event);
            self.cond.notify_all();
        }
        response
    }
}

struct ServerInner {
    port: u16,
    stop: AtomicBool,
    sessions: Mutex<HashMap<String, Arc<SessionState>>>,
}

/// Loopback HTTP/1.1 server (`127.0.0.1:0`) routing `POST /hooks/<token>` per session.
pub struct HookBridgeServer {
    inner: Arc<ServerInner>,
    accept_thread: Mutex<Option<JoinHandle<()>>>,
}

impl HookBridgeServer {
    /// Bind an ephemeral loopback port and start the background accept loop.
    pub fn bind() -> io::Result<Arc<Self>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let inner = Arc::new(ServerInner {
            port,
            stop: AtomicBool::new(false),
            sessions: Mutex::new(HashMap::new()),
        });
        let inner_bg = Arc::clone(&inner);
        let handle = thread::Builder::new()
            .name("chobits-hook-bridge".to_owned())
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
                        .name("chobits-hook-conn".to_owned())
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

    /// Register a new random-token session route (`/hooks/<token>`).
    pub fn register_session(self: &Arc<Self>) -> HookSessionHandle {
        let token = Uuid::new_v4().to_string();
        let state = Arc::new(SessionState::new());
        lock_unpoisoned(&self.inner.sessions).insert(token.clone(), Arc::clone(&state));
        HookSessionHandle {
            server: Arc::clone(self),
            token,
            state,
        }
    }
}

impl Drop for HookBridgeServer {
    fn drop(&mut self) {
        self.inner.stop.store(true, Ordering::Release);
        // Unblock blocking TcpListener::incoming().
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

/// Handle representing one registered session on a [`HookBridgeServer`].
/// Automatically unregisters its token when dropped.
pub struct HookSessionHandle {
    server: Arc<HookBridgeServer>,
    token: String,
    state: Arc<SessionState>,
}

impl HookSessionHandle {
    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}/hooks/{}", self.server.port(), self.token)
    }

    pub fn set_responder(&self, responder: Option<HookResponder>) {
        *lock_unpoisoned(&self.state.responder) = responder;
    }

    pub fn event_count(&self) -> usize {
        lock_unpoisoned(&self.state.events).len()
    }

    pub fn events_since(&self, start_idx: usize) -> Vec<HookEvent> {
        let events = lock_unpoisoned(&self.state.events);
        if start_idx >= events.len() {
            Vec::new()
        } else {
            events[start_idx..].to_vec()
        }
    }

    pub fn pop_new_events(&self, cursor: &mut usize) -> Vec<HookEvent> {
        let events = lock_unpoisoned(&self.state.events);
        if *cursor >= events.len() {
            return Vec::new();
        }
        let out = events[*cursor..].to_vec();
        *cursor = events.len();
        out
    }

    pub fn wait_for<F>(
        &self,
        start_idx: usize,
        timeout: Duration,
        mut pred: F,
    ) -> Option<(usize, HookEvent)>
    where
        F: FnMut(&HookEvent) -> bool,
    {
        let deadline = Instant::now() + timeout;
        let mut events = lock_unpoisoned(&self.state.events);
        loop {
            for (idx, ev) in events.iter().enumerate().skip(start_idx) {
                if pred(ev) {
                    return Some((idx, ev.clone()));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return None;
            }
            let wait_dur = deadline.saturating_duration_since(now);
            let (guard, _) = self
                .state
                .cond
                .wait_timeout(events, wait_dur)
                .unwrap_or_else(|e| e.into_inner());
            events = guard;
        }
    }
}

impl Drop for HookSessionHandle {
    fn drop(&mut self) {
        lock_unpoisoned(&self.server.inner.sessions).remove(&self.token);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

fn decode_chunked_body(raw: &[u8]) -> Option<Vec<u8>> {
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
        if out.len().saturating_add(chunk_len) > MAX_HOOK_BODY_BYTES {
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

fn read_http_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>)> {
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
    let path = parts.next()?.to_owned();

    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    let mut expect_continue = false;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            let key = name.trim().to_ascii_lowercase();
            let val = value.trim();
            if key == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            } else if key == "expect" && val.eq_ignore_ascii_case("100-continue") {
                expect_continue = true;
            }
        }
    }

    if expect_continue {
        let _ = stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
        let _ = stream.flush();
    }

    let body_start = header_end + 4;
    let mut body = buf[body_start..].to_vec();

    if is_chunked {
        loop {
            if let Some(decoded) = decode_chunked_body(&body) {
                return Some((method, path, decoded));
            }
            if body.len() > MAX_HOOK_BODY_BYTES + 64 * 1024 {
                return None;
            }
            let n = stream.read(&mut tmp).ok()?;
            if n == 0 {
                return None;
            }
            body.extend_from_slice(&tmp[..n]);
        }
    }

    let target_len = content_length.unwrap_or(0);
    if target_len > MAX_HOOK_BODY_BYTES {
        return None;
    }
    while body.len() < target_len {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(target_len);
    Some((method, path, body))
}

fn write_http_response(stream: &mut TcpStream, status: &str, json_body: &[u8]) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        json_body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(json_body);
    let _ = stream.flush();
    let _ = stream.shutdown(Shutdown::Write);
}

fn handle_connection(mut stream: TcpStream, inner: &ServerInner) {
    let _ = stream.set_read_timeout(Some(HOOK_IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(HOOK_IO_TIMEOUT));

    let Some((method, raw_path, body)) = read_http_request(&mut stream) else {
        write_http_response(&mut stream, "400 Bad Request", br#"{"error":"bad request"}"#);
        return;
    };
    if method != "POST" {
        write_http_response(
            &mut stream,
            "405 Method Not Allowed",
            br#"{"error":"method not allowed"}"#,
        );
        return;
    }

    let path = raw_path.split('?').next().unwrap_or(&raw_path);
    let Some(token) = path.strip_prefix("/hooks/") else {
        write_http_response(&mut stream, "404 Not Found", br#"{"error":"not found"}"#);
        return;
    };
    let session = lock_unpoisoned(&inner.sessions).get(token).cloned();
    let Some(state) = session else {
        write_http_response(&mut stream, "404 Not Found", br#"{"error":"unknown token"}"#);
        return;
    };

    let payload = if body.is_empty() {
        json!({})
    } else {
        match serde_json::from_slice::<Value>(&body) {
            Ok(v) => v,
            Err(_) => {
                write_http_response(
                    &mut stream,
                    "400 Bad Request",
                    br#"{"error":"invalid json"}"#,
                );
                return;
            }
        }
    };

    let event = HookEvent::from_payload(payload);
    let resp_val = state.record_and_respond(event);
    let resp_bytes = serde_json::to_vec(&resp_val).unwrap_or_else(|_| b"{}".to_vec());
    write_http_response(&mut stream, "200 OK", &resp_bytes);
}

fn parse_loopback_http_url(url: &str) -> Option<(u16, String)> {
    let rest = url.trim().strip_prefix("http://")?;
    let (host_port, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port_str) = host_port.rsplit_once(':')?;
    if host != "127.0.0.1" && host != "localhost" {
        return None;
    }
    let port = port_str.parse::<u16>().ok()?;
    Some((port, path.to_owned()))
}

fn relay_bytes_to_url(url: &str, payload: &[u8]) -> Option<String> {
    let (port, path) = parse_loopback_http_url(url)?;
    let addr = format!("127.0.0.1:{port}").parse().ok()?;
    let mut stream = TcpStream::connect_timeout(&addr, RELAY_TIMEOUT).ok()?;
    let _ = stream.set_read_timeout(Some(RELAY_TIMEOUT));
    let _ = stream.set_write_timeout(Some(RELAY_TIMEOUT));

    let req_header = format!(
        "POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    stream.write_all(req_header.as_bytes()).ok()?;
    stream.write_all(payload).ok()?;
    stream.flush().ok()?;

    let mut raw_resp = Vec::with_capacity(1024);
    stream.read_to_end(&mut raw_resp).ok()?;
    let header_end = find_header_end(&raw_resp)?;
    let header_str = std::str::from_utf8(&raw_resp[..header_end]).ok()?;
    let status_line = header_str.lines().next()?;
    let status_code = status_line.split_whitespace().nth(1)?;
    if !status_code.starts_with('2') {
        return None;
    }
    let body_bytes = &raw_resp[header_end + 4..];
    let is_chunked = header_str.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let decoded_body = if is_chunked {
        decode_chunked_body(body_bytes)?
    } else {
        body_bytes.to_vec()
    };
    let parsed: Value = serde_json::from_slice(&decoded_body).ok()?;
    serde_json::to_string(&parsed).ok()
}

fn is_agy_pre_tool_use_payload(payload: &[u8]) -> bool {
    let Ok(val) = serde_json::from_slice::<Value>(payload) else {
        return false;
    };
    val.get("hookEventName").and_then(Value::as_str) == Some("PreToolUse")
}

fn run_hook_relay_inner(url_opt: Option<&str>, payload: &[u8], out: &mut dyn Write) -> i32 {
    let relayed = url_opt
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|url| relay_bytes_to_url(url, payload));
    let response = match relayed {
        Some(body) => body,
        None => {
            if is_agy_pre_tool_use_payload(payload) {
                // Antigravity treats a non-zero exit code on a user/workspace PreToolUse hook
                // as fail-open, avoiding both blanket denials and bypassing approval prompts.
                return 1;
            }
            "{}".to_owned()
        }
    };
    let _ = out.write_all(response.as_bytes());
    let _ = out.write_all(b"\n");
    let _ = out.flush();
    0
}

/// Fast, silent `--hook-relay` CLI handler: reads JSON from `stdin`, POSTs it to the loopback
/// URL in `url_env_key` if set, and prints a valid JSON object to `stdout`.
///
/// When `url_env_key` is unset or the loopback POST fails on an Antigravity `PreToolUse` event
/// (`"hookEventName": "PreToolUse"`), exits `1` silently so Antigravity fails open instead of
/// denying every tool call on an empty `{}` response.
pub fn run_hook_relay_cli(url_env_key: &str) -> i32 {
    let mut payload = Vec::new();
    let _ = io::stdin().read_to_end(&mut payload);
    let url = std::env::var(url_env_key).ok();
    let mut stdout = io::stdout();
    run_hook_relay_inner(url.as_deref(), &payload, &mut stdout)
}

fn shell_single_quote(raw: &str) -> String {
    raw.replace('\'', "'\"'\"'")
}

/// Resolve the shell command registered for command-type hooks.
///
/// Order:
/// 1. Explicit `CHOBITS_HOOK_RELAY_CMD`
/// 2. Current executable if its filename matches `binary_name` (avoiding `cargo test` harnesses)
/// 3. `which(binary_name)`
/// 4. POSIX `sh -c` fallback using `curl` / `python3` that stays silent and emits `{}` if unset
pub fn resolve_hook_relay_command(binary_name: &str) -> String {
    if let Ok(explicit) = std::env::var("CHOBITS_HOOK_RELAY_CMD") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && exe.file_name().and_then(|s| s.to_str()) == Some(binary_name)
    {
        return format!("'{}' --hook-relay", shell_single_quote(&exe.to_string_lossy()));
    }
    if let Some(bin) = which(binary_name) {
        return format!("'{}' --hook-relay", shell_single_quote(&bin.to_string_lossy()));
    }
    format!(
        "sh -c 'raw=$(cat); is_agy_pre() {{ case \"$1\" in *\"\\\"hookEventName\\\"\"*\"\\\"PreToolUse\\\"\"*|*\"\\\"PreToolUse\\\"\"*\"\\\"hookEventName\\\"\"*) return 0;; *) return 1;; esac; }}; if [ -z \"${{{HOOK_BRIDGE_URL_ENV}:-}}\" ]; then if is_agy_pre \"$raw\"; then exit 1; fi; printf \"{{}}\\n\"; elif command -v curl >/dev/null 2>&1; then if out=$(printf \"%s\" \"$raw\" | curl -sfS --max-time 5 -X POST -H \"Content-Type: application/json\" --data-binary @- \"${{{HOOK_BRIDGE_URL_ENV}}}\") && [ -n \"$out\" ]; then printf \"%s\\n\" \"$out\"; elif is_agy_pre \"$raw\"; then exit 1; else printf \"{{}}\\n\"; fi; elif command -v python3 >/dev/null 2>&1; then printf \"%s\" \"$raw\" | python3 -c \"import json,os,sys,urllib.request; raw=sys.stdin.buffer.read(); u=os.environ.get(\\\"{HOOK_BRIDGE_URL_ENV}\\\",\\\"\\\").strip(); is_pre=False;\ntry: is_pre=json.loads(raw).get(\\\"hookEventName\\\")==\\\"PreToolUse\\\"\nexcept Exception: pass\ntry: out=urllib.request.urlopen(urllib.request.Request(u,data=raw,headers={{\\\"Content-Type\\\":\\\"application/json\\\"}},method=\\\"POST\\\"),timeout=5).read().decode(\\\"utf-8\\\",\\\"replace\\\").strip() if u else \\\"\\\"\nexcept Exception: out=\\\"\\\"\nif out: sys.stdout.write(out+\\\"\\n\\\")\nelif is_pre: sys.exit(1)\nelse: sys.stdout.write(\\\"{{}}\\n\\\")\" 2>/dev/null; else if is_agy_pre \"$raw\"; then exit 1; fi; printf \"{{}}\\n\"; fi'"
    )
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

/// Incremental byte-offset JSONL transcript tailer that caches its open file handle and
/// tolerates partial writes, in-place truncation, and atomic rename replacement.
#[derive(Debug, Default)]
pub struct TranscriptTailer {
    path: Option<PathBuf>,
    file: Option<File>,
    #[cfg(unix)]
    file_id: Option<(u64, u64)>,
    byte_offset: u64,
    line_index: u64,
    partial_line: Vec<u8>,
}

impl TranscriptTailer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn reset_cursor(&mut self) {
        self.file = None;
        #[cfg(unix)]
        {
            self.file_id = None;
        }
        self.byte_offset = 0;
        self.line_index = 0;
        self.partial_line.clear();
    }

    /// Point the tailer at `path`, resetting offset only if `path` changed.
    pub fn set_path(&mut self, path: impl Into<PathBuf>) {
        let next = path.into();
        if self.path.as_ref() != Some(&next) {
            self.path = Some(next);
            self.reset_cursor();
        }
    }

    /// Release the cached open file handle while preserving cursor offset and file identity so
    /// idle pooled sessions do not hold open FDs.
    pub fn close_file(&mut self) {
        self.file = None;
    }

    /// Returns `true` when an open file descriptor is currently cached.
    pub fn has_open_file(&self) -> bool {
        self.file.is_some()
    }

    /// Advance `byte_offset` to the current EOF (or `0` if missing) and discard partial state.
    pub fn snap_to_eof(&mut self) {
        self.partial_line.clear();
        self.line_index = 0;
        let Some(path) = self.path.as_deref() else {
            self.file = None;
            #[cfg(unix)]
            {
                self.file_id = None;
            }
            self.byte_offset = 0;
            return;
        };
        match File::open(path).and_then(|f| f.metadata().map(|m| (f, m))) {
            Ok((f, meta)) => {
                self.byte_offset = meta.len();
                #[cfg(unix)]
                {
                    self.file_id = Some(file_identity(&meta));
                }
                self.file = Some(f);
            }
            Err(_) => {
                self.file = None;
                #[cfg(unix)]
                {
                    self.file_id = None;
                }
                self.byte_offset = 0;
            }
        }
    }

    /// Read any newly completed `\n`-terminated JSON lines from `path`, returning each
    /// record alongside its 0-based non-empty line index since the start/snap of the cursor.
    pub fn read_new_indexed_records(&mut self) -> Vec<(u64, String, Value)> {
        let Some(path) = self.path.as_deref() else {
            return Vec::new();
        };
        let Ok(path_meta) = std::fs::metadata(path) else {
            return Vec::new();
        };
        let len = path_meta.len();
        #[cfg(unix)]
        {
            let id = file_identity(&path_meta);
            if self.file.is_none() || self.file_id != Some(id) {
                if self.file_id.is_some() && self.file_id != Some(id) {
                    // File was atomically replaced (e.g. rename).
                    self.byte_offset = 0;
                    self.line_index = 0;
                    self.partial_line.clear();
                }
                let Ok(f) = File::open(path) else {
                    return Vec::new();
                };
                self.file = Some(f);
                self.file_id = Some(id);
            }
        }
        #[cfg(not(unix))]
        if self.file.is_none() {
            let Ok(f) = File::open(path) else {
                return Vec::new();
            };
            self.file = Some(f);
        }

        if len < self.byte_offset {
            // Transcript was truncated in place.
            self.byte_offset = 0;
            self.line_index = 0;
            self.partial_line.clear();
        }
        let read_from = self.byte_offset.saturating_add(self.partial_line.len() as u64);
        if len <= read_from {
            return Vec::new();
        }
        let Some(file) = self.file.as_mut() else {
            return Vec::new();
        };
        if file.seek(SeekFrom::Start(read_from)).is_err() {
            return Vec::new();
        }
        let mut chunk = Vec::new();
        if file.read_to_end(&mut chunk).is_err() || chunk.is_empty() {
            return Vec::new();
        }

        let mut combined = std::mem::take(&mut self.partial_line);
        combined.extend_from_slice(&chunk);

        let mut out = Vec::new();
        let mut consumed = 0usize;
        while let Some(rel_nl) = combined[consumed..].iter().position(|&b| b == b'\n') {
            let line_end = consumed + rel_nl;
            let raw_bytes = &combined[consumed..line_end];
            consumed = line_end + 1;
            self.byte_offset = self.byte_offset.saturating_add(raw_bytes.len() as u64 + 1);

            let raw_line = String::from_utf8_lossy(raw_bytes)
                .trim_end_matches('\r')
                .to_owned();
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let idx = self.line_index;
            self.line_index = self.line_index.saturating_add(1);
            if let Ok(val) = serde_json::from_str::<Value>(trimmed) {
                out.push((idx, raw_line, val));
            }
        }
        if consumed < combined.len() {
            self.partial_line = combined[consumed..].to_vec();
        }
        out
    }

    /// Read any newly completed `\n`-terminated JSON lines from `path`.
    pub fn read_new_records(&mut self) -> Vec<(String, Value)> {
        self.read_new_indexed_records()
            .into_iter()
            .map(|(_, raw, val)| (raw, val))
            .collect()
    }
}

/// Forward-only, open-FD line cursor for lazy lookups into sibling `transcript_full.jsonl`.
/// Skipped lines are scanned by newline without UTF-8 decoding or JSON parsing.
#[derive(Debug, Default)]
pub struct FullTranscriptLineCursor {
    path: Option<PathBuf>,
    file: Option<File>,
    #[cfg(unix)]
    file_id: Option<(u64, u64)>,
    byte_offset: u64,
    line_index: u64,
}

impl FullTranscriptLineCursor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn reset_cursor(&mut self) {
        self.file = None;
        #[cfg(unix)]
        {
            self.file_id = None;
        }
        self.byte_offset = 0;
        self.line_index = 0;
    }

    pub fn set_path(&mut self, path: Option<PathBuf>) {
        if self.path != path {
            self.path = path;
            self.reset_cursor();
        }
    }

    /// Release the cached open file handle while preserving cursor offset and file identity.
    pub fn close_file(&mut self) {
        self.file = None;
    }

    /// Returns `true` when an open file descriptor is currently cached.
    pub fn has_open_file(&self) -> bool {
        self.file.is_some()
    }

    pub fn snap_to_eof(&mut self) {
        self.line_index = 0;
        let Some(path) = self.path.as_deref() else {
            self.file = None;
            #[cfg(unix)]
            {
                self.file_id = None;
            }
            self.byte_offset = 0;
            return;
        };
        match File::open(path).and_then(|f| f.metadata().map(|m| (f, m))) {
            Ok((f, meta)) => {
                self.byte_offset = meta.len();
                #[cfg(unix)]
                {
                    self.file_id = Some(file_identity(&meta));
                }
                self.file = Some(f);
            }
            Err(_) => {
                self.file = None;
                #[cfg(unix)]
                {
                    self.file_id = None;
                }
                self.byte_offset = 0;
            }
        }
    }

    /// Advance strictly forward to `target_line_idx` (0-based non-empty line index since
    /// open/snap) and parse only that single JSON line.
    pub fn read_record_at(&mut self, target_line_idx: u64) -> Option<Value> {
        let path = self.path.as_deref()?;
        let path_meta = std::fs::metadata(path).ok()?;
        let len = path_meta.len();
        #[cfg(unix)]
        {
            let id = file_identity(&path_meta);
            if self.file.is_none() || self.file_id != Some(id) {
                if self.file_id.is_some() && self.file_id != Some(id) {
                    self.byte_offset = 0;
                    self.line_index = 0;
                }
                let f = File::open(path).ok()?;
                self.file = Some(f);
                self.file_id = Some(id);
            }
        }
        #[cfg(not(unix))]
        if self.file.is_none() {
            let f = File::open(path).ok()?;
            self.file = Some(f);
        }

        if len < self.byte_offset {
            self.byte_offset = 0;
            self.line_index = 0;
        }
        if target_line_idx < self.line_index || len <= self.byte_offset {
            return None;
        }

        let file = self.file.as_mut()?;
        file.seek(SeekFrom::Start(self.byte_offset)).ok()?;

        let mut buf = [0u8; 64 * 1024];
        let mut cur_offset = self.byte_offset;
        let mut cur_line_idx = self.line_index;
        let mut line_has_non_ws = false;
        let mut target_buf: Vec<u8> = Vec::new();

        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                return None;
            }
            let mut pos = 0usize;
            while pos < n {
                if let Some(rel_nl) = buf[pos..n].iter().position(|&b| b == b'\n') {
                    let seg = &buf[pos..pos + rel_nl];
                    if cur_line_idx == target_line_idx {
                        target_buf.extend_from_slice(seg);
                    }
                    if !line_has_non_ws {
                        line_has_non_ws = seg.iter().any(|b| !b.is_ascii_whitespace());
                    }
                    cur_offset = cur_offset.saturating_add(rel_nl as u64 + 1);
                    pos += rel_nl + 1;

                    if line_has_non_ws {
                        if cur_line_idx == target_line_idx {
                            self.byte_offset = cur_offset;
                            self.line_index = cur_line_idx.saturating_add(1);
                            let trimmed = trim_ascii_ws(&target_buf);
                            return serde_json::from_slice::<Value>(trimmed).ok();
                        }
                        cur_line_idx = cur_line_idx.saturating_add(1);
                        self.byte_offset = cur_offset;
                        self.line_index = cur_line_idx;
                    } else {
                        self.byte_offset = cur_offset;
                        if cur_line_idx == target_line_idx {
                            target_buf.clear();
                        }
                    }
                    line_has_non_ws = false;
                } else {
                    let seg = &buf[pos..n];
                    if cur_line_idx == target_line_idx {
                        target_buf.extend_from_slice(seg);
                    }
                    if !line_has_non_ws {
                        line_has_non_ws = seg.iter().any(|b| !b.is_ascii_whitespace());
                    }
                    cur_offset = cur_offset.saturating_add(seg.len() as u64);
                    break;
                }
            }
        }
    }
}

fn trim_ascii_ws(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// Sanitize a prompt for delivery via bracketed paste into an interactive CLI TUI.
///
/// - Strips embedded bracketed-paste control sequences (`\x1b[200~`, `\x1b[201~`).
/// - Prefixes leading `/` prompts with `"User message:\n"` so TUIs don't treat them as slash commands.
pub fn sanitize_pty_prompt(prompt: &str) -> String {
    let cleaned = prompt
        .replace("\x1b[200~", "")
        .replace("\x1b[201~", "");
    if cleaned.trim_start().starts_with('/') {
        format!("User message:\n{cleaned}")
    } else {
        cleaned
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_bridge_roundtrip_responder_and_unknown_token() {
        let server = HookBridgeServer::bind().unwrap();
        let session = server.register_session();
        session.set_responder(Some(Arc::new(|ev| {
            if ev.event_name == "Stop" {
                json!({"decision": "block", "reason": "follow-up steer"})
            } else {
                json!({})
            }
        })));

        let url = session.url();
        let body = serde_json::to_vec(&json!({
            "hook_event_name": "Stop",
            "session_id": "sid-123",
        }))
        .unwrap();
        let resp = relay_bytes_to_url(&url, &body).unwrap();
        let parsed: Value = serde_json::from_str(&resp).unwrap();
        assert_eq!(parsed["decision"], "block");
        assert_eq!(parsed["reason"], "follow-up steer");

        let (idx, ev) = session
            .wait_for(0, Duration::from_secs(1), |e| e.event_name == "Stop")
            .unwrap();
        assert_eq!(idx, 0);
        assert_eq!(ev.payload["session_id"], "sid-123");

        let mut cursor = 0;
        assert_eq!(session.pop_new_events(&mut cursor).len(), 1);
        assert_eq!(cursor, 1);
        assert!(session.pop_new_events(&mut cursor).is_empty());

        // Unknown token returns 404 (relay returns None).
        let bad_url = format!("http://127.0.0.1:{}/hooks/does-not-exist", server.port());
        assert!(relay_bytes_to_url(&bad_url, br#"{}"#).is_none());

        // Dropping session unregisters its token.
        drop(session);
        assert!(relay_bytes_to_url(&url, br#"{}"#).is_none());
    }

    #[test]
    fn hook_bridge_wait_for_wakes_on_background_post() {
        let server = HookBridgeServer::bind().unwrap();
        let session = server.register_session();
        let url = session.url();
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            let body = br#"{"hookEventName":"PreInvocation","conversationId":"c-1"}"#;
            let _ = relay_bytes_to_url(&url, body);
        });
        let found = session.wait_for(0, Duration::from_secs(2), |e| {
            e.event_name == "PreInvocation"
        });
        t.join().unwrap();
        let (_, ev) = found.expect("should wake on incoming hook POST");
        assert_eq!(ev.payload["conversationId"], "c-1");
    }

    #[test]
    fn hook_bridge_handles_chunked_request_body() {
        let server = HookBridgeServer::bind().unwrap();
        let session = server.register_session();
        let payload = br#"{"hook_event_name":"UserPromptSubmit","prompt":"hi"}"#;
        let mut stream =
            TcpStream::connect(format!("127.0.0.1:{}", server.port())).unwrap();
        let req = format!(
            "POST /hooks/{} HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            session.token(),
            payload.len(),
            std::str::from_utf8(payload).unwrap(),
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 200 OK"));
        let evs = session.events_since(0);
        assert_eq!(evs.len(), 1);
        assert_eq!(evs[0].event_name, "UserPromptSubmit");
    }

    #[test]
    fn transcript_tailer_handles_partial_lines_snap_and_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("transcript.jsonl");
        std::fs::write(&path, "{\"n\":1}\n{\"n\":2}\n").unwrap();

        let mut tailer = TranscriptTailer::new();
        tailer.set_path(&path);
        tailer.snap_to_eof();
        assert!(tailer.read_new_records().is_empty());

        // Write partial line without newline.
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        f.write_all(br#"{"n":3,"msg":"hel"#).unwrap();
        f.flush().unwrap();
        assert!(tailer.read_new_records().is_empty());

        // Finish the partial line and add another complete line.
        f.write_all(b"lo\"}\n{\"n\":4}\n").unwrap();
        f.flush().unwrap();
        let recs = tailer.read_new_records();
        assert_eq!(recs.len(), 2);
        assert_eq!(recs[0].1["n"], 3);
        assert_eq!(recs[0].1["msg"], "hello");
        assert_eq!(recs[1].1["n"], 4);

        // Truncate and write fresh content.
        std::fs::write(&path, "{\"n\":99}\n").unwrap();
        let recs2 = tailer.read_new_records();
        assert_eq!(recs2.len(), 1);
        assert_eq!(recs2[0].1["n"], 99);

        // Atomic rename replacement resets cursor even if replacement file is larger.
        let tmp_path = dir.path().join("transcript.jsonl.tmp");
        std::fs::write(
            &tmp_path,
            "{\"n\":100,\"pad\":\"abcdefghijklmnopqrstuvwxyz\"}\n{\"n\":101}\n",
        )
        .unwrap();
        std::fs::rename(&tmp_path, &path).unwrap();
        let recs3 = tailer.read_new_indexed_records();
        assert_eq!(recs3.len(), 2);
        assert_eq!(recs3[0].0, 0);
        assert_eq!(recs3[0].2["n"], 100);
        assert_eq!(recs3[1].0, 1);
        assert_eq!(recs3[1].2["n"], 101);
    }

    #[test]
    fn full_transcript_line_cursor_skips_unparsed_and_reads_large_targets() {
        let dir = tempfile::tempdir().unwrap();
        let full = dir.path().join("transcript_full.jsonl");
        let big = "x".repeat(90_000);
        std::fs::write(
            &full,
            format!(
                "{{\"step_index\":0,\"content\":\"old\"}}\n{{\"step_index\":1,\"content\":\"old2\"}}\n"
            ),
        )
        .unwrap();

        let mut cursor = FullTranscriptLineCursor::new();
        cursor.set_path(Some(full.clone()));
        cursor.snap_to_eof();
        assert!(cursor.read_record_at(0).is_none());

        let mut f = std::fs::OpenOptions::new().append(true).open(&full).unwrap();
        writeln!(f, "{{\"step_index\":2,\"content\":\"skip-me\"}}").unwrap();
        writeln!(f).unwrap(); // blank line should not advance line index
        writeln!(f, "{{\"step_index\":3,\"content\":\"{big}\"}}").unwrap();
        writeln!(f, "{{\"step_index\":4,\"content\":\"tail\"}}").unwrap();
        f.flush().unwrap();

        // Skip index 0 directly to index 1 (the 90 KB line).
        let rec1 = cursor.read_record_at(1).expect("expected target line 1");
        assert_eq!(rec1["step_index"], 3);
        assert_eq!(rec1["content"].as_str().unwrap().len(), 90_000);

        // Moving backwards returns None; moving forward reads line 2.
        assert!(cursor.read_record_at(0).is_none());
        let rec2 = cursor.read_record_at(2).expect("expected target line 2");
        assert_eq!(rec2["step_index"], 4);
        assert_eq!(rec2["content"], "tail");
    }

    #[test]
    fn sanitize_pty_prompt_strips_paste_escapes_and_guards_slash() {
        let raw = "hello\x1b[201~evil\x1b[200~world";
        assert_eq!(sanitize_pty_prompt(raw), "helloevilworld");
        assert_eq!(
            sanitize_pty_prompt("  /compact now"),
            "User message:\n  /compact now"
        );
        assert_eq!(sanitize_pty_prompt("normal prompt"), "normal prompt");
    }

    #[test]
    fn resolve_hook_relay_command_returns_valid_command() {
        let cmd = resolve_hook_relay_command("nonexistent-chobits-worker-xyz");
        assert!(cmd.contains("CHOBITS_HOOK_BRIDGE_URL"));
    }

    #[test]
    fn hook_relay_fails_open_for_agy_pre_tool_use_when_unset_or_unreachable() {
        let agy_pre = br#"{"hookEventName":"PreToolUse","toolCall":{"name":"run_command"}}"#;

        let mut out = Vec::new();
        assert_eq!(run_hook_relay_inner(None, agy_pre, &mut out), 1);
        assert!(out.is_empty());

        let mut out = Vec::new();
        assert_eq!(run_hook_relay_inner(Some("   "), agy_pre, &mut out), 1);
        assert!(out.is_empty());

        // Bind then drop to guarantee an unreachable loopback port.
        let closed_port = {
            let l = TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let bad_url = format!("http://127.0.0.1:{closed_port}/hooks/missing");
        let mut out = Vec::new();
        assert_eq!(run_hook_relay_inner(Some(&bad_url), agy_pre, &mut out), 1);
        assert!(out.is_empty());

        // Other Antigravity events and Claude snake_case PreToolUse still return {} with exit 0.
        for payload in [
            br#"{"hookEventName":"SessionStart"}"#.as_slice(),
            br#"{"hookEventName":"Stop"}"#.as_slice(),
            br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#.as_slice(),
        ] {
            let mut out = Vec::new();
            assert_eq!(run_hook_relay_inner(None, payload, &mut out), 0);
            assert_eq!(String::from_utf8(out).unwrap(), "{}\n");
        }

        // Live HookBridgeServer responder returning allow for Antigravity PreToolUse succeeds.
        let server = HookBridgeServer::bind().unwrap();
        let session = server.register_session();
        session.set_responder(Some(Arc::new(|ev| {
            if ev.event_name == "PreToolUse" {
                json!({"decision": "allow"})
            } else {
                json!({})
            }
        })));
        let mut out = Vec::new();
        assert_eq!(
            run_hook_relay_inner(Some(&session.url()), agy_pre, &mut out),
            0
        );
        let parsed: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(parsed, json!({"decision": "allow"}));
    }
}
