//! Chobits v3 agent CLI (`chobits-agent`) for reading threads, replying, requesting agents,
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
        return Err("spawn requires a non-empty --harness <target>".to_owned());
    }
    Ok(trimmed.to_owned())
}

#[derive(Debug, Parser)]
#[command(
    name = "chobits-agent",
    version,
    about = "CLI for Chobits v3 threads, replies, agents, artifacts, and leased secrets"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
enum Command {
    /// Read the compact timeline, roster, summary, and pagination windows.
    Thread {
        /// Show posts strictly before #<seq>.
        #[arg(long, value_name = "seq")]
        before: Option<i64>,
        /// Show posts strictly after #<seq>.
        #[arg(long, value_name = "seq")]
        after: Option<i64>,
        /// Show a window of posts centered on #<seq>.
        #[arg(long, value_name = "seq")]
        around: Option<i64>,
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
    Post {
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
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Submit an explicit reply to a post in the current thread.
    Reply {
        /// Parent post sequence number in the current thread.
        #[arg(long, value_name = "seq", value_parser = parse_post_seq)]
        to: u64,
        /// Attach a staged or published artifact reference (repeatable).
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
    /// List requestable worker resources, models, permissions, and efforts.
    Harnesses {
        /// Optional remote site filter.
        #[arg(long, value_name = "site")]
        site: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
    /// Request human approval to add a new agent to the current thread.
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
        /// Read optional initial prompt from a file.
        #[arg(long, value_name = "path")]
        body_file: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
        /// Optional initial prompt text (or `-` to read from stdin).
        #[arg(value_name = "PROMPT")]
        text_parts: Vec<String>,
    },
    /// Inspect one spawn request or list requests in the current thread.
    SpawnStatus {
        /// Optional spawn request ID.
        request_id: Option<String>,
        /// Output structured JSON instead of XML.
        #[arg(long)]
        json: bool,
    },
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
        /// Artifact reference, unique filename, or digest.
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
    Blob {
        /// Blob reference, unique filename, or digest.
        #[arg(value_name = "REF")]
        target: String,
    },
    /// Print the raw value of a leased secret.
    Secret {
        /// Leased secret name.
        #[arg(value_name = "NAME")]
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ParsedAction {
    Help(Option<String>),
    Run(Command),
}

impl Command {
    fn wants_json(&self) -> bool {
        match self {
            Command::Thread { json, .. }
            | Command::Post { json, .. }
            | Command::Reply { json, .. }
            | Command::Harnesses { json, .. }
            | Command::Spawn { json, .. }
            | Command::SpawnStatus { json, .. }
            | Command::Upload { json, .. }
            | Command::Download { json, .. } => *json,
            Command::Blob { .. } | Command::Secret { .. } => false,
        }
    }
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

fn render_help(topic: Option<&str>) -> Result<String> {
    let mut cmd = Cli::command();
    let Some(sub_name) = topic else {
        return Ok(cmd.render_help().to_string());
    };
    let Some(sub) = cmd.find_subcommand_mut(sub_name) else {
        return Err(usage_err(format!("Unknown help topic '{sub_name}'")));
    };
    Ok(sub.render_help().to_string())
}

fn parse_args(args: &[String]) -> Result<Command> {
    let argv = std::iter::once("chobits-agent".to_owned()).chain(args.iter().cloned());
    let cli = Cli::try_parse_from(argv).map_err(|e| usage_err(e.to_string()))?;
    cli.command
        .ok_or_else(|| usage_err("Missing subcommand. Run `chobits-agent --help`."))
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
            bail!("chobits-agent request failed with HTTP {}", status.as_u16());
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
            before,
            after,
            around,
            limit,
            include_folded,
            summary,
            json,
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
        Command::Post {
            seq,
            chain,
            replies,
            include_folded,
            json,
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
        Command::Reply {
            to,
            attach,
            idempotency_key,
            body_file,
            text_parts,
            json,
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let text = read_text_input(body_file, text_parts, stdin_override)?;
            if text.trim().is_empty() && attach.is_empty() {
                return Err(usage_err(
                    "reply requires text or at least one --attach <ref>",
                ));
            }
            let body_json = serde_json::to_vec(&json!({
                "to": to,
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
        Command::Harnesses { site, json } => {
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
        Command::Spawn {
            harness,
            model,
            effort,
            name,
            permission,
            reason,
            idempotency_key,
            body_file,
            text_parts,
            json,
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let initial_prompt = read_text_input(body_file, text_parts, stdin_override)?;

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
            if !initial_prompt.trim().is_empty() {
                payload.insert("initial_prompt".to_owned(), json!(initial_prompt));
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
        Command::SpawnStatus { request_id, json } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let qs = if json { "?format=json" } else { "" };
            let url = match request_id {
                Some(id) => {
                    let enc: String =
                        form_urlencoded::byte_serialize(id.trim().as_bytes()).collect();
                    format!("{base}/spawn/{enc}{qs}")
                }
                None => format!("{base}/spawns{qs}"),
            };
            let resp = client.get(url).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp, json)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Upload { path, json } => {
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
        Command::Download {
            target,
            extract,
            json,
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
        Command::Blob { target } => {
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

fn parse_cli_action(args: &[String]) -> Result<ParsedAction> {
    if args.is_empty() {
        return Ok(ParsedAction::Help(None));
    }
    let argv = std::iter::once("chobits-agent".to_owned()).chain(args.iter().cloned());
    match Cli::try_parse_from(argv) {
        Ok(cli) => Ok(match cli.command {
            Some(cmd) => ParsedAction::Run(cmd),
            None => ParsedAction::Help(None),
        }),
        Err(err) => {
            use clap::error::ErrorKind;
            match err.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = err.print();
                    Ok(ParsedAction::Help(Some("__already_printed__".to_owned())))
                }
                _ => Err(usage_err(err.to_string())),
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = match parse_cli_action(&args) {
        Ok(ParsedAction::Help(Some(s))) if s == "__already_printed__" => return ExitCode::SUCCESS,
        Ok(ParsedAction::Help(topic)) => {
            match render_help(topic.as_deref()) {
                Ok(text) => {
                    print!("{text}");
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    eprintln!("error: {err}");
                    return ExitCode::from(2);
                }
            }
        }
        Ok(ParsedAction::Run(c)) => c,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    let wants_json = cmd.wants_json();
    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match execute_command(cmd, None, None, &mut handle) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.downcast_ref::<JsonBridgeError>().is_some() => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
        Err(err) if err.downcast_ref::<UsageError>().is_some() => {
            if wants_json {
                eprintln!(
                    "{}",
                    serde_json::to_string(&json!({ "code": "usage_error", "message": err.to_string() })).unwrap()
                );
            } else {
                eprintln!("error: {err}");
            }
            ExitCode::from(2)
        }
        Err(err) => {
            if wants_json {
                eprintln!(
                    "{}",
                    serde_json::to_string(&json!({ "code": "error", "message": format!("{err:#}") })).unwrap()
                );
            } else {
                eprintln!("error: {err:#}");
            }
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::{ActiveAgentTurn, AgentBridgeServer, ThreadRef};
    use std::collections::HashMap;

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_args_supports_all_v3_commands_and_rejects_retired() {
        assert_eq!(parse_cli_action(&sv(&[])).unwrap(), ParsedAction::Help(None));
        assert_eq!(
            parse_args(&sv(&["thread", "--before", "12", "--limit=5", "--include-folded", "--summary"])).unwrap(),
            Command::Thread {
                before: Some(12),
                after: None,
                around: None,
                limit: Some(5),
                include_folded: true,
                summary: true,
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["post", "#7", "--chain", "--replies"])).unwrap(),
            Command::Post {
                seq: 7,
                chain: true,
                replies: true,
                include_folded: false,
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "reply",
                "--to",
                "12",
                "--attach",
                "chobits-blob://sha256/abc/diff.patch",
                "--idempotency-key",
                "k1",
                "@deepseek",
                "go"
            ]))
            .unwrap(),
            Command::Reply {
                to: 12,
                attach: sv(&["chobits-blob://sha256/abc/diff.patch"]),
                idempotency_key: Some("k1".to_owned()),
                body_file: None,
                text_parts: sv(&["@deepseek", "go"]),
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["upload", ".", "--json"])).unwrap(),
            Command::Upload {
                path: ".".to_owned(),
                json: true,
            }
        );
        assert_eq!(
            parse_args(&sv(&["download", "workspace.tar.zst", "--extract", "./review", "--json"])).unwrap(),
            Command::Download {
                target: "workspace.tar.zst".to_owned(),
                extract: Some("./review".to_owned()),
                json: true,
            }
        );
        assert_eq!(
            parse_args(&sv(&["blob", "data.csv"])).unwrap(),
            Command::Blob {
                target: "data.csv".to_owned(),
            }
        );
        assert_eq!(
            parse_args(&sv(&["secret", "DEPLOY_PAT"])).unwrap(),
            Command::Secret {
                name: "DEPLOY_PAT".to_owned(),
            }
        );
        assert_eq!(
            parse_args(&sv(&["harnesses", "--site", "site-b", "--json"])).unwrap(),
            Command::Harnesses {
                site: Some("site-b".to_owned()),
                json: true,
            }
        );
        assert_eq!(
            parse_args(&sv(&["spawn", "--harness", "codex@site-b", "--permission", "read-only", "review"])).unwrap(),
            Command::Spawn {
                harness: "codex@site-b".to_owned(),
                model: None,
                effort: None,
                name: None,
                permission: Some("read-only".to_owned()),
                reason: None,
                idempotency_key: None,
                body_file: None,
                text_parts: sv(&["review"]),
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["spawn-status", "sr-7", "--json"])).unwrap(),
            Command::SpawnStatus {
                request_id: Some("sr-7".to_owned()),
                json: true,
            }
        );

        // Retired commands and flags must be rejected
        for bad in [
            vec!["send", "--to", "a@s~1", "hi"],
            vec!["status", "msg-1"],
            vec!["mailbox"],
            vec!["discover"],
            vec!["thread", "--thread", "other"],
            vec!["post", "1", "--thread", "other"],
            vec!["blob", "x", "-o", "out"],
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
            secret_leases: HashMap::new(),
        });

        for args in [
            vec!["reply", "--to", "1", "--json", "hi"],
            vec!["upload", ".", "--json"],
            vec!["spawn", "--harness", "codex", "--json", "do work"],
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
