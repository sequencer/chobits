//! Chobits v3 agent CLI (`chobits-agent`) for reading threads, replying, requesting agents,
//! uploading/downloading portable artifacts, inspecting blobs, and reading leased secrets
//! via the worker-managed `CHOBITS_AGENT_URL` loopback bridge.

use anyhow::{Context, Result, anyhow, bail};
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

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help(Option<String>),
    Version,
    Thread {
        before: Option<i64>,
        after: Option<i64>,
        around: Option<i64>,
        limit: Option<i64>,
        include_folded: bool,
        summary: bool,
        json: bool,
    },
    Post {
        seq: u64,
        chain: bool,
        replies: bool,
        include_folded: bool,
        json: bool,
    },
    Reply {
        to: u64,
        attach: Vec<String>,
        idempotency_key: Option<String>,
        body_file: Option<String>,
        text_parts: Vec<String>,
        json: bool,
    },
    Harnesses {
        site: Option<String>,
        json: bool,
    },
    Spawn {
        harness: String,
        model: Option<String>,
        effort: Option<String>,
        name: Option<String>,
        permission: Option<String>,
        reason: Option<String>,
        idempotency_key: Option<String>,
        body_file: Option<String>,
        text_parts: Vec<String>,
        json: bool,
    },
    SpawnStatus {
        request_id: Option<String>,
        json: bool,
    },
    Upload {
        path: String,
        json: bool,
    },
    Download {
        target: String,
        extract: Option<String>,
        json: bool,
    },
    Blob {
        target: String,
    },
    Secret {
        name: String,
    },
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
            Command::Help(_) | Command::Version | Command::Blob { .. } | Command::Secret { .. } => {
                false
            }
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

fn global_help() -> &'static str {
    "\
chobits-agent — CLI for Chobits v3 threads, replies, agents, artifacts, and leased secrets

USAGE:
  chobits-agent <COMMAND> [OPTIONS]

COMMANDS:
  thread        Read the compact timeline, roster, summary, and pagination windows
  post          Read a specific post (and optional reply chain / direct replies)
  reply         Submit an explicit reply to a post in the current thread
  harnesses     List requestable worker resources, models, permissions, and efforts
  spawn         Request human approval to add a new agent to the current thread
  spawn-status  Inspect one spawn request or list requests in the current thread
  upload        Stage one regular file or compressed directory snapshot for attachment
  download      Retrieve an authorized artifact into the workspace (explicit --extract for archives)
  blob          Stream a referenced blob to stdout without modifying the workspace
  secret        Print the raw value of a leased secret

Run `chobits-agent <COMMAND> --help` for subcommand flags.
"
}

fn subcommand_help(cmd: &str) -> Option<&'static str> {
    match cmd {
        "thread" => Some(
            "\
USAGE:
  chobits-agent thread [OPTIONS]

OPTIONS:
  --before <seq>       Show posts strictly before #<seq>
  --after <seq>        Show posts strictly after #<seq>
  --around <seq>       Show a window of posts centered on #<seq>
  --limit <n>          Maximum posts to return (1..=50, default 20)
  --include-folded     Include posts folded into a Thread Fuse agreement
  --summary            Show thread summary and roster only
  --json               Output structured JSON instead of XML
",
        ),
        "post" => Some(
            "\
USAGE:
  chobits-agent post <seq> [OPTIONS]

OPTIONS:
  --chain              Include reply_to ancestor posts leading to #<seq>
  --replies            Include direct replies to #<seq>
  --include-folded     Include posts folded into a Thread Fuse agreement
  --json               Output structured JSON instead of XML
",
        ),
        "reply" => Some(
            "\
USAGE:
  chobits-agent reply --to <seq> [OPTIONS] [TEXT | - | --body-file PATH]

OPTIONS:
  --to <seq>               Parent post sequence number in the current thread
  --attach <ref>           Attach a staged or published artifact reference (repeatable)
  --idempotency-key <key>  Optional caller retry idempotency key
  --body-file <path>       Read reply text from a file
  --json                   Output structured JSON instead of XML
",
        ),
        "harnesses" => Some(
            "\
USAGE:
  chobits-agent harnesses [--site <site>] [--json]

Lists available worker resources, allowedPermissions, models, and reasoning efforts.
",
        ),
        "spawn" => Some(
            "\
USAGE:
  chobits-agent spawn --harness <target> [OPTIONS] [PROMPT | - | --body-file PATH]

OPTIONS:
  --harness <target>       Target worker address (<harness>@<site>) or bare harness (alias: --worker)
  --model <id>             Model ID (defaults to worker defaultModel)
  --effort <level>         Reasoning effort level from model's reasoningEfforts
  --name <short>           Proposed short account name for the new agent
  --permission <tier>      Permission tier from worker's allowedPermissions
  --reason <text>          Human-facing rationale (never becomes a task instruction)
  --idempotency-key <key>  Optional caller retry idempotency key
  --body-file <path>       Read optional initial prompt from a file
  --json                   Output structured JSON instead of XML
",
        ),
        "spawn-status" => Some(
            "\
USAGE:
  chobits-agent spawn-status [request_id] [--json]
",
        ),
        "upload" => Some(
            "\
USAGE:
  chobits-agent upload <PATH> [--json]

Stages a regular workspace file or directory snapshot (`.` -> workspace.tar.zst, `<dir>` -> <basename>.tar.zst).
",
        ),
        "download" => Some(
            "\
USAGE:
  chobits-agent download <REF> [--extract <DIR>] [--json]

Retrieves an authorized artifact by unique filename, digest, or chobits-blob:// ref.
Refuses to overwrite existing workspace paths. With --extract DIR, safely extracts a .tar.zst snapshot into a new or empty directory.
",
        ),
        "blob" => Some(
            "\
USAGE:
  chobits-agent blob <REF>

Streams the referenced blob to stdout without modifying the workspace.
",
        ),
        "secret" => Some(
            "\
USAGE:
  chobits-agent secret <NAME>

Prints the raw leased secret value to stdout.
",
        ),
        _ => None,
    }
}

fn take_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String> {
    let cur = &args[*idx];
    if let Some((_k, v)) = cur.split_once('=') {
        return Ok(v.to_owned());
    }
    if *idx + 1 >= args.len() {
        return Err(usage_err(format!("Missing value for {flag}")));
    }
    *idx += 1;
    Ok(args[*idx].clone())
}

fn take_i64(args: &[String], idx: &mut usize, flag: &str) -> Result<i64> {
    let raw = take_arg(args, idx, flag)?;
    raw.trim()
        .parse::<i64>()
        .map_err(|_| usage_err(format!("Invalid integer for {flag}: '{raw}'")))
}

fn take_u64(args: &[String], idx: &mut usize, flag: &str) -> Result<u64> {
    let raw = take_arg(args, idx, flag)?;
    raw.trim()
        .trim_start_matches('#')
        .parse::<u64>()
        .map_err(|_| usage_err(format!("Invalid post sequence for {flag}: '{raw}'")))
}

fn parse_args(args: &[String]) -> Result<Command> {
    if args.is_empty() {
        return Ok(Command::Help(None));
    }
    let first = args[0].as_str();
    match first {
        "-h" | "--help" | "help" => {
            let topic = args.get(1).cloned();
            return Ok(Command::Help(topic));
        }
        "-V" | "--version" => return Ok(Command::Version),
        _ => {}
    }

    let rest = &args[1..];
    if rest.iter().any(|a| a == "-h" || a == "--help") {
        if subcommand_help(first).is_some() {
            return Ok(Command::Help(Some(first.to_owned())));
        }
        return Err(usage_err(format!("Unknown command '{first}'")));
    }

    match first {
        "thread" => {
            let mut before = None;
            let mut after = None;
            let mut around = None;
            let mut limit = None;
            let mut include_folded = false;
            let mut summary = false;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "--before" => before = Some(take_i64(rest, &mut i, "--before")?),
                    "--after" => after = Some(take_i64(rest, &mut i, "--after")?),
                    "--around" => around = Some(take_i64(rest, &mut i, "--around")?),
                    "--limit" => limit = Some(take_i64(rest, &mut i, "--limit")?),
                    "--include-folded" => include_folded = true,
                    "--summary" => summary = true,
                    "--json" => json = true,
                    _ if arg.starts_with("--before=") => {
                        before = Some(take_i64(rest, &mut i, "--before")?)
                    }
                    _ if arg.starts_with("--after=") => {
                        after = Some(take_i64(rest, &mut i, "--after")?)
                    }
                    _ if arg.starts_with("--around=") => {
                        around = Some(take_i64(rest, &mut i, "--around")?)
                    }
                    _ if arg.starts_with("--limit=") => {
                        limit = Some(take_i64(rest, &mut i, "--limit")?)
                    }
                    other => {
                        return Err(usage_err(format!("Unknown flag for thread: '{other}'")));
                    }
                }
                i += 1;
            }
            Ok(Command::Thread {
                before,
                after,
                around,
                limit,
                include_folded,
                summary,
                json,
            })
        }
        "post" => {
            let mut seq: Option<u64> = None;
            let mut chain = false;
            let mut replies = false;
            let mut include_folded = false;
            let mut json = false;
            for arg in rest {
                match arg.as_str() {
                    "--chain" => chain = true,
                    "--replies" => replies = true,
                    "--include-folded" => include_folded = true,
                    "--json" => json = true,
                    s if s.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for post: '{s}'")));
                    }
                    pos => {
                        if seq.is_some() {
                            return Err(usage_err(format!("Unexpected argument '{pos}' for post")));
                        }
                        let parsed = pos
                            .trim_start_matches('#')
                            .parse::<u64>()
                            .map_err(|_| usage_err(format!("Invalid post sequence '{pos}'")))?;
                        seq = Some(parsed);
                    }
                }
            }
            let seq = seq.ok_or_else(|| usage_err("post requires a <seq> argument"))?;
            Ok(Command::Post {
                seq,
                chain,
                replies,
                include_folded,
                json,
            })
        }
        "reply" => {
            let mut to: Option<u64> = None;
            let mut attach = Vec::new();
            let mut idempotency_key = None;
            let mut body_file = None;
            let mut text_parts = Vec::new();
            let mut json = false;
            let mut after_double_dash = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if after_double_dash {
                    text_parts.push(arg.to_owned());
                    i += 1;
                    continue;
                }
                match arg {
                    "--" => after_double_dash = true,
                    "--to" => to = Some(take_u64(rest, &mut i, "--to")?),
                    "--attach" => attach.push(take_arg(rest, &mut i, "--attach")?),
                    "--idempotency-key" => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    "--body-file" => body_file = Some(take_arg(rest, &mut i, "--body-file")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--to=") => to = Some(take_u64(rest, &mut i, "--to")?),
                    _ if arg.starts_with("--attach=") => {
                        attach.push(take_arg(rest, &mut i, "--attach")?)
                    }
                    _ if arg.starts_with("--idempotency-key=") => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    _ if arg.starts_with("--body-file=") => {
                        body_file = Some(take_arg(rest, &mut i, "--body-file")?)
                    }
                    "-" => text_parts.push("-".to_owned()),
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for reply: '{arg}'")));
                    }
                    pos => text_parts.push(pos.to_owned()),
                }
                i += 1;
            }
            let to = to.ok_or_else(|| usage_err("reply requires --to <seq>"))?;
            Ok(Command::Reply {
                to,
                attach,
                idempotency_key,
                body_file,
                text_parts,
                json,
            })
        }
        "harnesses" => {
            let mut site = None;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "--site" => site = Some(take_arg(rest, &mut i, "--site")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--site=") => {
                        site = Some(take_arg(rest, &mut i, "--site")?)
                    }
                    other => {
                        return Err(usage_err(format!("Unknown flag for harnesses: '{other}'")));
                    }
                }
                i += 1;
            }
            Ok(Command::Harnesses { site, json })
        }
        "spawn" => {
            let mut harness = None;
            let mut model = None;
            let mut effort = None;
            let mut name = None;
            let mut permission = None;
            let mut reason = None;
            let mut idempotency_key = None;
            let mut body_file = None;
            let mut text_parts = Vec::new();
            let mut json = false;
            let mut after_double_dash = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                if after_double_dash {
                    text_parts.push(arg.to_owned());
                    i += 1;
                    continue;
                }
                match arg {
                    "--" => after_double_dash = true,
                    "--harness" | "--worker" => harness = Some(take_arg(rest, &mut i, arg)?),
                    "--model" => model = Some(take_arg(rest, &mut i, "--model")?),
                    "--effort" => effort = Some(take_arg(rest, &mut i, "--effort")?),
                    "--name" => name = Some(take_arg(rest, &mut i, "--name")?),
                    "--permission" => permission = Some(take_arg(rest, &mut i, "--permission")?),
                    "--reason" => reason = Some(take_arg(rest, &mut i, "--reason")?),
                    "--idempotency-key" => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    "--body-file" => body_file = Some(take_arg(rest, &mut i, "--body-file")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--harness=") => {
                        harness = Some(take_arg(rest, &mut i, "--harness")?)
                    }
                    _ if arg.starts_with("--worker=") => {
                        harness = Some(take_arg(rest, &mut i, "--worker")?)
                    }
                    _ if arg.starts_with("--model=") => {
                        model = Some(take_arg(rest, &mut i, "--model")?)
                    }
                    _ if arg.starts_with("--effort=") => {
                        effort = Some(take_arg(rest, &mut i, "--effort")?)
                    }
                    _ if arg.starts_with("--name=") => {
                        name = Some(take_arg(rest, &mut i, "--name")?)
                    }
                    _ if arg.starts_with("--permission=") => {
                        permission = Some(take_arg(rest, &mut i, "--permission")?)
                    }
                    _ if arg.starts_with("--reason=") => {
                        reason = Some(take_arg(rest, &mut i, "--reason")?)
                    }
                    _ if arg.starts_with("--idempotency-key=") => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    _ if arg.starts_with("--body-file=") => {
                        body_file = Some(take_arg(rest, &mut i, "--body-file")?)
                    }
                    "-" => text_parts.push("-".to_owned()),
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for spawn: '{arg}'")));
                    }
                    pos => text_parts.push(pos.to_owned()),
                }
                i += 1;
            }
            let harness = harness
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .ok_or_else(|| usage_err("spawn requires --harness <target>"))?;
            Ok(Command::Spawn {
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
            })
        }
        "spawn-status" => {
            let mut request_id = None;
            let mut json = false;
            for arg in rest {
                if arg == "--json" {
                    json = true;
                } else if arg.starts_with('-') {
                    return Err(usage_err(format!("Unknown flag for spawn-status: '{arg}'")));
                } else if request_id.is_none() {
                    request_id = Some(arg.clone());
                } else {
                    return Err(usage_err(format!(
                        "Unexpected argument '{arg}' for spawn-status"
                    )));
                }
            }
            Ok(Command::SpawnStatus { request_id, json })
        }
        "upload" => {
            let mut path = None;
            let mut json = false;
            for arg in rest {
                if arg == "--json" {
                    json = true;
                } else if arg.starts_with('-') {
                    return Err(usage_err(format!("Unknown flag for upload: '{arg}'")));
                } else if path.is_none() {
                    path = Some(arg.clone());
                } else {
                    return Err(usage_err(format!("Unexpected argument '{arg}' for upload")));
                }
            }
            let path = path.ok_or_else(|| usage_err("upload requires a <PATH> argument"))?;
            Ok(Command::Upload { path, json })
        }
        "download" => {
            let mut target = None;
            let mut extract = None;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "--extract" => extract = Some(take_arg(rest, &mut i, "--extract")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--extract=") => {
                        extract = Some(take_arg(rest, &mut i, "--extract")?)
                    }
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for download: '{arg}'")));
                    }
                    pos => {
                        if target.is_some() {
                            return Err(usage_err(format!(
                                "Unexpected argument '{pos}' for download"
                            )));
                        }
                        target = Some(pos.to_owned());
                    }
                }
                i += 1;
            }
            let target = target.ok_or_else(|| usage_err("download requires a <REF> argument"))?;
            Ok(Command::Download {
                target,
                extract,
                json,
            })
        }
        "blob" => {
            let mut target = None;
            for arg in rest {
                if arg.starts_with('-') {
                    return Err(usage_err(format!("Unknown flag for blob: '{arg}'")));
                } else if target.is_none() {
                    target = Some(arg.clone());
                } else {
                    return Err(usage_err(format!("Unexpected argument '{arg}' for blob")));
                }
            }
            let target = target.ok_or_else(|| usage_err("blob requires a <REF> argument"))?;
            Ok(Command::Blob { target })
        }
        "secret" => {
            let mut name = None;
            for arg in rest {
                if arg.starts_with('-') {
                    return Err(usage_err(format!("Unknown flag for secret: '{arg}'")));
                } else if name.is_none() {
                    name = Some(arg.clone());
                } else {
                    return Err(usage_err(format!("Unexpected argument '{arg}' for secret")));
                }
            }
            let name = name.ok_or_else(|| usage_err("secret requires a <NAME> argument"))?;
            Ok(Command::Secret { name })
        }
        other => Err(usage_err(format!(
            "Unknown command '{other}'. Run `chobits-agent --help`."
        ))),
    }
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
        Command::Help(topic) => {
            if let Some(ref sub) = topic {
                if let Some(help) = subcommand_help(sub) {
                    out.write_all(help.as_bytes())?;
                    return Ok(());
                }
                return Err(usage_err(format!("Unknown help topic '{sub}'")));
            }
            out.write_all(global_help().as_bytes())?;
            Ok(())
        }
        Command::Version => {
            writeln!(out, "chobits-agent {}", env!("CARGO_PKG_VERSION"))?;
            Ok(())
        }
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

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let cmd = match parse_args(&args) {
        Ok(c) => c,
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
        assert_eq!(parse_args(&sv(&[])).unwrap(), Command::Help(None));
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
