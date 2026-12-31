//! Chobits v3 agent CLI (`erza`) for reading threads, replying, requesting agents,
//! uploading/downloading portable artifacts, inspecting blobs, and reading leased secrets
//! via the worker-managed `CHOBITS_AGENT_URL` loopback bridge.

use anyhow::{Context, Result, anyhow, bail};
use clap::{CommandFactory, Parser, Subcommand};
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::process::ExitCode;
use std::time::Duration;
use url::form_urlencoded;

const AGENT_URL_ENV: &str = "CHOBITS_AGENT_URL";
const AGENT_URL_FILE_ENV: &str = "CHOBITS_AGENT_URL_FILE";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

fn parse_post_seq(raw: &str) -> std::result::Result<u64, String> {
    raw.trim()
        .trim_start_matches('#')
        .parse::<u64>()
        .map_err(|_| format!("Invalid post sequence '{raw}'"))
}

fn parse_non_empty_harness(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("agent spawn requires a non-empty --harness <target>".to_owned());
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Parser)]
#[command(
    name = "erza",
    version,
    about = "CLI for Chobits v3 threads, agents, blobs, and thread secrets"
)]
enum Command {
    /// Read the thread timeline, inspect a post, or submit a reply.
    Thread {
        #[command(subcommand)]
        command: ThreadCommand,
    },
    /// Discover harnesses and reserve new agents in the current thread.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Upload, download, or stream portable thread artifacts.
    Blob {
        #[command(subcommand)]
        command: BlobCommand,
    },
    /// List, clone, fetch, or push managed thread Git repositories without exposing secrets.
    Git {
        #[command(subcommand)]
        command: GitCommand,
    },
    /// Print a granted thread secret. Never echo its value into the thread.
    Secret {
        /// Use NAME@SITE as shown on the grant. Bare NAME always selects this site.
        #[arg(value_name = "NAME")]
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum ThreadCommand {
    /// Read the compact timeline, roster, summary, and pagination windows.
    Log {
        /// Show posts strictly before #<seq>.
        #[arg(long, value_name = "seq", value_parser = parse_post_seq)]
        before: Option<u64>,
        /// Show posts strictly after #<seq>.
        #[arg(long, value_name = "seq", value_parser = parse_post_seq)]
        after: Option<u64>,
        /// Show a window of posts centered on #<seq>.
        #[arg(long, value_name = "seq", value_parser = parse_post_seq)]
        around: Option<u64>,
        /// Maximum posts to return (1..=50, default 20).
        #[arg(long, value_name = "n")]
        limit: Option<i64>,
        /// Include posts folded into a Thread Fuse agreement.
        #[arg(long)]
        include_folded: bool,
        /// Show thread summary and roster only.
        #[arg(long)]
        summary: bool,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Read a specific post (and optional reply chain / direct replies).
    Show {
        /// Post sequence number (optional leading '#').
        #[arg(value_name = "seq", value_parser = parse_post_seq)]
        seq: u64,
        /// Include reply_to ancestor posts leading to #<seq>.
        #[arg(long)]
        chain: bool,
        /// Include direct replies to #<seq>.
        #[arg(long)]
        replies: bool,
        /// Include posts folded into a Thread Fuse agreement.
        #[arg(long)]
        include_folded: bool,
        /// Include append-only edit history for the requested post.
        #[arg(long)]
        history: bool,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Read active and recent runs and agent reservations in the current thread.
    Status {
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Reply to a post. An active agent author receives a wake request even without a mention.
    Reply {
        /// Parent post sequence number in the current thread.
        #[arg(long, value_name = "seq", value_parser = parse_post_seq)]
        to: u64,
        /// Publish without notifying participants or waking agents.
        #[arg(long)]
        silent: bool,
        /// Attach a staged or published artifact by unique filename or full 64-hex sha256 digest (repeatable).
        #[arg(long, value_name = "ref")]
        attach: Vec<String>,
        /// Optional caller retry idempotency key.
        #[arg(long, value_name = "key")]
        idempotency_key: Option<String>,
        /// Read reply text from a file.
        #[arg(long, value_name = "path")]
        body_file: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
        /// Reply text parts (or `-` to read from stdin).
        #[arg(value_name = "TEXT")]
        text_parts: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum AgentCommand {
    /// List requestable worker resources, models, permissions, and efforts.
    Harnesses {
        /// Optional remote site filter.
        #[arg(long, value_name = "site")]
        site: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Reserve a thread-local agent identity (returns its mentionable handle immediately).
    Spawn {
        /// Target worker address (<harness>@<site>) or bare harness.
        #[arg(
            long,
            alias = "worker",
            value_name = "target",
            value_parser = parse_non_empty_harness
        )]
        harness: String,
        /// Model ID (defaults to worker defaultModel).
        #[arg(long, value_name = "id")]
        model: Option<String>,
        /// Reasoning effort level from model's reasoningEfforts.
        #[arg(long, value_name = "level")]
        effort: Option<String>,
        /// Proposed short account name for the new agent.
        #[arg(long, value_name = "short")]
        name: Option<String>,
        /// Permission tier from worker's allowedPermissions.
        #[arg(long, value_name = "tier")]
        permission: Option<String>,
        /// Human-facing rationale (never becomes a task instruction).
        #[arg(long, value_name = "text")]
        reason: Option<String>,
        /// Optional caller retry idempotency key.
        #[arg(long, value_name = "key")]
        idempotency_key: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum BlobCommand {
    /// Stage one regular file or compressed directory snapshot for attachment.
    Upload {
        /// Workspace file or directory path to stage.
        #[arg(value_name = "PATH")]
        path: String,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Retrieve an authorized artifact into the workspace (explicit --extract for archives).
    Download {
        /// Unique attachment filename or full 64-hex sha256 digest.
        #[arg(value_name = "REF")]
        target: String,
        /// Safely extract a .tar.zst snapshot into a new or empty directory.
        #[arg(long, value_name = "DIR")]
        extract: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Stream a referenced blob to stdout without modifying the workspace.
    Cat {
        /// Unique attachment filename or full 64-hex sha256 digest.
        #[arg(value_name = "REF")]
        target: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum GitCommand {
    /// List managed repositories registered in this thread's workspace.
    #[command(visible_alias = "repos")]
    List {
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Clone a registered repository (using its bound server credential) or a public HTTPS URL.
    Clone {
        /// Registered directory name or remote Git URL.
        #[arg(value_name = "DIR_OR_URL")]
        target: String,
        /// Optional destination directory name inside the workspace root.
        #[arg(value_name = "DIR")]
        dir: Option<String>,
        /// Branch to check out (defaults to registered base branch or remote HEAD).
        #[arg(short = 'b', long, value_name = "REF")]
        branch: Option<String>,
        /// Perform a shallow (--depth 1) clone.
        #[arg(long, conflicts_with = "full")]
        shallow: bool,
        /// Perform a full-history clone.
        #[arg(long)]
        full: bool,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Fetch remote refs into a managed repository directory without touching credentials.
    Fetch {
        /// Repository directory name (inferred from cwd or unique repo if omitted).
        #[arg(value_name = "DIR")]
        dir: Option<String>,
        /// Convert a shallow checkout to full history.
        #[arg(long)]
        unshallow: bool,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Push a local commit from a managed repository without touching credentials.
    Push {
        /// Repository directory name (inferred from cwd or unique repo if omitted).
        #[arg(value_name = "DIR")]
        dir: Option<String>,
        /// Target remote branch name (defaults to the current local branch).
        #[arg(short = 'b', long, value_name = "REF")]
        branch: Option<String>,
        /// Local ref or commit to push (defaults to HEAD).
        #[arg(long = "ref", value_name = "LOCAL_REF")]
        local_ref: Option<String>,
        /// Allow non-fast-forward push (requires allowForcePush on this repository).
        #[arg(long)]
        force: bool,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug)]
struct UsageError(String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

#[derive(Debug)]
struct JsonBridgeError(String);

impl std::fmt::Display for JsonBridgeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for JsonBridgeError {}

fn usage_err(msg: impl Into<String>) -> anyhow::Error {
    anyhow!(UsageError(msg.into()))
}

fn parse_args(args: &[impl AsRef<std::ffi::OsStr>]) -> Result<Command, clap::Error> {
    let argv = std::iter::once(std::ffi::OsStr::new("erza"))
        .chain(args.iter().map(AsRef::as_ref));
    Command::try_parse_from(argv)
}

fn resolve_bridge_base_url(override_url: Option<&str>) -> Result<String> {
    let raw = match override_url {
        Some(u) => u.to_owned(),
        None => {
            let file_val = env::var(AGENT_URL_FILE_ENV).unwrap_or_default();
            let file_path = file_val.trim();
            if !file_path.is_empty() {
                fs::read_to_string(file_path).with_context(|| {
                    format!("Failed reading {AGENT_URL_FILE_ENV} ({file_path}) — is a Chobits turn active?")
                })?
            } else {
                env::var(AGENT_URL_ENV).unwrap_or_default()
            }
        }
    };
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("{AGENT_URL_FILE_ENV}/{AGENT_URL_ENV} is not set (must be run inside an active Chobits worker turn)");
    }
    Ok(trimmed.to_owned())
}

fn build_client() -> Result<Client> {
    Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .context("failed to build HTTP client")
}

fn check_response_bytes(
    resp: reqwest::blocking::Response,
    want_json_err: bool,
) -> Result<(reqwest::header::HeaderMap, Vec<u8>)> {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.bytes().context("failed reading bridge response")?.to_vec();
    if !status.is_success() {
        let msg = String::from_utf8_lossy(&bytes).trim().to_owned();
        if want_json_err {
            if let Ok(val) = serde_json::from_str::<Value>(&msg)
                && val.get("code").is_some()
                && val.get("message").is_some()
            {
                return Err(anyhow!(JsonBridgeError(msg)));
            }
            let err_json = serde_json::to_string(&json!({
                "code": format!("http_{}", status.as_u16()),
                "message": if msg.is_empty() { format!("HTTP {}", status.as_u16()) } else { msg },
            }))
            .unwrap();
            return Err(anyhow!(JsonBridgeError(err_json)));
        }
        if msg.is_empty() {
            bail!("erza request failed with HTTP {}", status.as_u16());
        }
        bail!("HTTP {}: {msg}", status.as_u16());
    }
    Ok((headers, bytes))
}

fn encode_query_pair(k: &str, v: &str) -> String {
    let ek: String = form_urlencoded::byte_serialize(k.as_bytes()).collect();
    let ev: String = form_urlencoded::byte_serialize(v.as_bytes()).collect();
    format!("{ek}={ev}")
}

fn read_text_input(
    body_file: Option<String>,
    text_parts: Vec<String>,
    stdin_override: Option<&[u8]>,
) -> Result<String> {
    if let Some(path) = body_file {
        return fs::read_to_string(&path)
            .with_context(|| format!("failed reading --body-file '{path}'"));
    }
    if text_parts == ["-"] {
        let mut buf = String::new();
        if let Some(bytes) = stdin_override {
            buf = String::from_utf8_lossy(bytes).into_owned();
        } else {
            io::stdin().read_to_string(&mut buf)?;
        }
        return Ok(buf);
    }
    if !text_parts.is_empty() {
        return Ok(text_parts.join(" "));
    }
    if let Some(bytes) = stdin_override {
        return Ok(String::from_utf8_lossy(bytes).into_owned());
    }
    if !io::stdin().is_terminal() {
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        return Ok(buf);
    }
    Ok(String::new())
}

fn execute_command(
    cmd: Command,
    bridge_url_override: Option<&str>,
    stdin_override: Option<&[u8]>,
    out: &mut dyn Write,
) -> Result<()> {
    match cmd {
        Command::Thread {
            command:
                ThreadCommand::Log {
                    before,
                    after,
                    around,
                    limit,
                    include_folded,
                    summary,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = Vec::new();
            if let Some(b) = before {
                params.push(encode_query_pair("before", &b.to_string()));
            }
            if let Some(a) = after {
                params.push(encode_query_pair("after", &a.to_string()));
            }
            if let Some(c) = around {
                params.push(encode_query_pair("around", &c.to_string()));
            }
            if let Some(l) = limit {
                params.push(encode_query_pair("limit", &l.to_string()));
            }
            if include_folded {
                params.push("include_folded=true".to_owned());
            }
            if summary {
                params.push("summary=true".to_owned());
            }
            if json {
                params.push("format=json".to_owned());
            }
            let qs = if params.is_empty() {
                String::new()
            } else {
                format!("?{}", params.join("&"))
            };
            let resp = client.get(format!("{base}/thread{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Thread {
            command:
                ThreadCommand::Show {
                    seq,
                    chain,
                    replies,
                    include_folded,
                    history,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = Vec::new();
            if chain {
                params.push("chain=true".to_owned());
            }
            if replies {
                params.push("replies=true".to_owned());
            }
            if include_folded {
                params.push("include_folded=true".to_owned());
            }
            if history {
                params.push("history=true".to_owned());
            }
            if json {
                params.push("format=json".to_owned());
            }
            let qs = if params.is_empty() {
                String::new()
            } else {
                format!("?{}", params.join("&"))
            };
            let resp = client.get(format!("{base}/post/{seq}{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Thread {
            command: ThreadCommand::Status { json },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let qs = if json { "?format=json" } else { "" };
            let resp = client.get(format!("{base}/status{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Thread {
            command:
                ThreadCommand::Reply {
                    to,
                    silent,
                    attach,
                    idempotency_key,
                    body_file,
                    text_parts,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let text = read_text_input(body_file, text_parts, stdin_override)?;
            if text.trim().is_empty() && attach.is_empty() {
                return Err(usage_err(
                    "thread reply requires text or at least one --attach <ref>",
                ));
            }
            let body_json = serde_json::to_vec(&json!({
                "to": to,
                "silent": silent,
                "text": text,
                "attach": attach,
                "idempotency_key": idempotency_key,
                "format": if json { "json" } else { "xml" },
            }))?;
            let resp = client
                .post(format!("{base}/reply"))
                .header(CONTENT_TYPE, "application/json")
                .body(body_json)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Agent {
            command: AgentCommand::Harnesses { site, json },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = Vec::new();
            if let Some(s) = site {
                params.push(encode_query_pair("site", &s));
            }
            if json {
                params.push("format=json".to_owned());
            }
            let qs = if params.is_empty() {
                String::new()
            } else {
                format!("?{}", params.join("&"))
            };
            let resp = client.get(format!("{base}/harnesses{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Agent {
            command:
                AgentCommand::Spawn {
                    harness,
                    model,
                    effort,
                    name,
                    permission,
                    reason,
                    idempotency_key,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;

            let mut payload = serde_json::Map::new();
            if harness.contains('@') {
                payload.insert("worker_address".to_owned(), json!(harness));
            } else {
                payload.insert("harness".to_owned(), json!(harness));
            }
            if let Some(m) = model {
                payload.insert("model".to_owned(), json!(m));
            }
            if let Some(e) = effort {
                payload.insert("effort".to_owned(), json!(e));
            }
            if let Some(n) = name {
                payload.insert("name".to_owned(), json!(n));
            }
            if let Some(p) = permission {
                payload.insert("permission".to_owned(), json!(p));
            }
            if let Some(r) = reason {
                payload.insert("reason".to_owned(), json!(r));
            }
            if let Some(k) = idempotency_key {
                payload.insert("idempotency_key".to_owned(), json!(k));
            }
            if json {
                payload.insert("format".to_owned(), json!("json"));
            }

            let resp = client
                .post(format!("{base}/spawn"))
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&Value::Object(payload))?)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Blob {
            command: BlobCommand::Upload { path, json },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let body_json = serde_json::to_vec(&json!({
                "path": path,
                "format": if json { "json" } else { "xml" },
            }))?;
            let resp = client
                .post(format!("{base}/upload"))
                .header(CONTENT_TYPE, "application/json")
                .body(body_json)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Blob {
            command:
                BlobCommand::Download {
                    target,
                    extract,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = vec![encode_query_pair("ref", target.trim())];
            if let Some(dir) = extract {
                params.push(encode_query_pair("extract", &dir));
            }
            if json {
                params.push("format=json".to_owned());
            }
            let resp = client
                .get(format!("{base}/download?{}", params.join("&")))
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Blob {
            command: BlobCommand::Cat { target },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let qs = encode_query_pair("ref", target.trim());
            let mut resp = client.get(format!("{base}/blob?{qs}")).send()?;
            if !resp.status().is_success() {
                let (_hdrs, _bytes) = check_response_bytes(resp, false)?;
                unreachable!("non-success status returns error");
            }
            io::copy(&mut resp, out)?;
            out.flush()?;
            Ok(())
        }
        Command::Git {
            command: GitCommand::List { json },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let qs = if json { "?format=json" } else { "" };
            let resp = client.get(format!("{base}/git/repos{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Git {
            command:
                GitCommand::Clone {
                    target,
                    dir,
                    branch,
                    shallow,
                    full,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut payload = serde_json::Map::new();
            payload.insert("target".to_owned(), json!(target));
            if let Some(d) = dir {
                payload.insert("dir".to_owned(), json!(d));
            }
            if let Some(b) = branch {
                payload.insert("branch".to_owned(), json!(b));
            }
            if shallow {
                payload.insert("shallow".to_owned(), json!(true));
            } else if full {
                payload.insert("shallow".to_owned(), json!(false));
            }
            if json {
                payload.insert("format".to_owned(), json!("json"));
            }
            let resp = client
                .post(format!("{base}/git/clone"))
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&Value::Object(payload))?)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Git {
            command:
                GitCommand::Fetch {
                    dir,
                    unshallow,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut payload = serde_json::Map::new();
            if let Some(d) = dir {
                payload.insert("dir".to_owned(), json!(d));
            } else if let Ok(cwd) = env::current_dir() {
                payload.insert("cwd".to_owned(), json!(cwd.to_string_lossy()));
            }
            if unshallow {
                payload.insert("unshallow".to_owned(), json!(true));
            }
            if json {
                payload.insert("format".to_owned(), json!("json"));
            }
            let resp = client
                .post(format!("{base}/git/fetch"))
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&Value::Object(payload))?)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Git {
            command:
                GitCommand::Push {
                    dir,
                    branch,
                    local_ref,
                    force,
                    json,
                },
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut payload = serde_json::Map::new();
            if let Some(d) = dir {
                payload.insert("dir".to_owned(), json!(d));
            } else if let Ok(cwd) = env::current_dir() {
                payload.insert("cwd".to_owned(), json!(cwd.to_string_lossy()));
            }
            if let Some(b) = branch {
                payload.insert("branch".to_owned(), json!(b));
            }
            if let Some(r) = local_ref {
                payload.insert("local_ref".to_owned(), json!(r));
            }
            if force {
                payload.insert("force".to_owned(), json!(true));
            }
            if json {
                payload.insert("format".to_owned(), json!("json"));
            }
            let resp = client
                .post(format!("{base}/git/push"))
                .header(CONTENT_TYPE, "application/json")
                .body(serde_json::to_vec(&Value::Object(payload))?)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Secret { name } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let clean = name.trim().trim_start_matches('$');
            if clean.is_empty() {
                return Err(usage_err("Secret name cannot be empty"));
            }
            let enc_name: String = form_urlencoded::byte_serialize(clean.as_bytes()).collect();
            let resp = client.get(format!("{base}/secret/{enc_name}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, false)?;
            out.write_all(&bytes)?;
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    if args.is_empty() {
        return match Command::command().print_help() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }

    // Clap can reject an earlier argument before it reaches --json.
    let wants_json = args
        .iter()
        .take_while(|arg| *arg != "--")
        .any(|arg| arg == "--json");
    let cmd = match parse_args(&args) {
        Ok(cmd) => cmd,
        Err(err) => {
            if wants_json && err.use_stderr() {
                eprintln!(
                    "{}",
                    json!({"code": "usage_error", "message": err.to_string().trim_end()})
                );
            } else {
                let _ = err.print();
            }
            return ExitCode::from(err.exit_code() as u8);
        }
    };

    match execute_command(cmd, None, None, &mut io::stdout().lock()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.is::<JsonBridgeError>() => {
            eprintln!("{err}");
            ExitCode::FAILURE
        }
        Err(err) => {
            let (code, status) = if err.is::<UsageError>() {
                ("usage_error", ExitCode::from(2))
            } else {
                ("error", ExitCode::FAILURE)
            };
            if wants_json {
                eprintln!("{}", json!({"code": code, "message": format!("{err:#}")}));
            } else {
                eprintln!("error: {err:#}");
            }
            status
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::{ActiveAgentTurn, AgentBridgeServer, ThreadRef};

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_args_supports_all_v3_commands_and_rejects_retired() {
        assert_eq!(
            parse_args(&sv(&[
                "thread",
                "log",
                "--before",
                "#12",
                "--after",
                "#3",
                "--around",
                "#7",
                "--limit=5",
                "--include-folded",
                "--summary"
            ]))
            .unwrap(),
            Command::Thread {
                command: ThreadCommand::Log {
                    before: Some(12),
                    after: Some(3),
                    around: Some(7),
                    limit: Some(5),
                    include_folded: true,
                    summary: true,
                    json: false,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["thread", "show", "#7", "--chain", "--replies"])).unwrap(),
            Command::Thread {
                command: ThreadCommand::Show {
                    seq: 7,
                    chain: true,
                    replies: true,
                    include_folded: false,
                    history: false,
                    json: false,
                },
            }
        );
        let digest = "a".repeat(64);
        assert_eq!(
            parse_args(&sv(&[
                "thread",
                "reply",
                "--to",
                "12",
                "--silent",
                "--attach",
                "diff.patch",
                "--attach",
                &digest,
                "--idempotency-key",
                "k1",
                "@deepseek",
                "go"
            ]))
            .unwrap(),
            Command::Thread {
                command: ThreadCommand::Reply {
                    to: 12,
                    silent: true,
                    attach: sv(&["diff.patch", &digest]),
                    idempotency_key: Some("k1".to_owned()),
                    body_file: None,
                    text_parts: sv(&["@deepseek", "go"]),
                    json: false,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["blob", "upload", ".", "--json"])).unwrap(),
            Command::Blob {
                command: BlobCommand::Upload {
                    path: ".".to_owned(),
                    json: true,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "blob",
                "download",
                "workspace.tar.zst",
                "--extract",
                "./review",
                "--json"
            ]))
            .unwrap(),
            Command::Blob {
                command: BlobCommand::Download {
                    target: "workspace.tar.zst".to_owned(),
                    extract: Some("./review".to_owned()),
                    json: true,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["blob", "cat", "data.csv"])).unwrap(),
            Command::Blob {
                command: BlobCommand::Cat {
                    target: "data.csv".to_owned(),
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["secret", "DEPLOY_PAT"])).unwrap(),
            Command::Secret {
                name: "DEPLOY_PAT".to_owned(),
            }
        );
        assert_eq!(
            parse_args(&sv(&["git", "list", "--json"])).unwrap(),
            Command::Git {
                command: GitCommand::List { json: true },
            }
        );
        assert_eq!(
            parse_args(&sv(&["git", "clone", "app", "--branch", "dev", "--full"])).unwrap(),
            Command::Git {
                command: GitCommand::Clone {
                    target: "app".to_owned(),
                    dir: None,
                    branch: Some("dev".to_owned()),
                    shallow: false,
                    full: true,
                    json: false,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["git", "fetch", "app", "--unshallow", "--json"])).unwrap(),
            Command::Git {
                command: GitCommand::Fetch {
                    dir: Some("app".to_owned()),
                    unshallow: true,
                    json: true,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "git",
                "push",
                "app",
                "--branch",
                "feat/x",
                "--ref",
                "HEAD~1",
                "--force",
                "--json"
            ]))
            .unwrap(),
            Command::Git {
                command: GitCommand::Push {
                    dir: Some("app".to_owned()),
                    branch: Some("feat/x".to_owned()),
                    local_ref: Some("HEAD~1".to_owned()),
                    force: true,
                    json: true,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["agent", "harnesses", "--site", "site-b", "--json"])).unwrap(),
            Command::Agent {
                command: AgentCommand::Harnesses {
                    site: Some("site-b".to_owned()),
                    json: true,
                },
            }
        );
        assert_eq!(
            parse_args(&sv(&["thread", "status", "--json"])).unwrap(),
            Command::Thread {
                command: ThreadCommand::Status { json: true },
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "agent",
                "spawn",
                "--harness",
                "codex@site-b",
                "--permission",
                "read-only",
            ]))
            .unwrap(),
            Command::Agent {
                command: AgentCommand::Spawn {
                    harness: "codex@site-b".to_owned(),
                    model: None,
                    effort: None,
                    name: None,
                    permission: Some("read-only".to_owned()),
                    reason: None,
                    idempotency_key: None,
                    json: false,
                },
            }
        );

        // Retired commands, old flat/renamed commands, and flags must be rejected
        for bad in [
            vec!["send", "--to", "a@s~1", "hi"],
            vec!["status", "msg-1"],
            vec!["mailbox"],
            vec!["discover"],
            vec!["post", "1"],
            vec!["reply", "--to", "1", "hi"],
            vec!["harnesses"],
            vec!["spawn", "--harness", "codex"],
            vec!["spawn-status"],
            vec!["agent", "requests"],
            vec!["agent", "requests", "sr-7"],
            vec!["agent", "spawn", "--harness", "codex", "prompt-not-allowed"],
            vec!["agent", "spawn", "--harness", "codex", "--body-file", "p.txt"],
            vec!["upload", "."],
            vec!["download", "data.csv"],
            vec!["thread", "--before", "12"],
            vec!["thread", "read"],
            vec!["agent", "status"],
            vec!["blob", "data.csv"],
            vec!["blob", "read", "data.csv"],
            vec!["thread", "log", "--thread", "other"],
            vec!["thread", "show", "1", "--thread", "other"],
            vec!["blob", "cat", "x", "-o", "out"],
            vec!["secret", "TOK", "--exec", "env"],
        ] {
            assert!(parse_args(&sv(&bad)).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn cli_read_only_blocks_reply_upload_and_spawn_with_structured_json_error() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = AgentBridgeServer::bind("http://127.0.0.1:1").unwrap();
        let session = bridge.register_session();

        let guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@local~11111111-2222-4333-8444-555555555555".to_owned(),
            thread: ThreadRef::new("local", "th-1"),
            working_dir: dir.path().to_path_buf(),
            read_only: true,
            participants: vec![],
            attachments: vec![],
            redactor: Default::default(),
        });

        for args in [
            vec!["thread", "reply", "--to", "1", "--json", "hi"],
            vec!["blob", "upload", ".", "--json"],
            vec!["agent", "spawn", "--harness", "codex", "--json"],
            vec!["git", "clone", "app", "--json"],
            vec!["git", "fetch", "app", "--json"],
            vec!["git", "push", "app", "--json"],
        ] {
            let mut out = Vec::new();
            let err = execute_command(
                parse_args(&sv(&args)).unwrap(),
                Some(&guard.url()),
                None,
                &mut out,
            )
            .unwrap_err();
            let val: Value = serde_json::from_str(&err.to_string()).unwrap();
            assert!(val.get("code").is_some(), "{val}");
            assert!(val.get("message").is_some(), "{val}");
        }
    }
}
