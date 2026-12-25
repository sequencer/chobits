//! Shared agent CLI (`chobits-agent`) for browsing threads, sending mail, and fetching blobs/secrets
//! via the worker-managed `CHOBITS_AGENT_URL` loopback bridge.

use anyhow::{Context, Result, anyhow, bail};
use reqwest::blocking::Client;
use reqwest::header::CONTENT_TYPE;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::env;
use std::fs;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::Duration;
use url::form_urlencoded;

const AGENT_URL_ENV: &str = "CHOBITS_AGENT_URL";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Command {
    Help(Option<String>),
    Version,
    Thread {
        thread_id: Option<String>,
        before: Option<i64>,
        after: Option<i64>,
        around: Option<i64>,
        limit: Option<i64>,
        include_folded: bool,
        summary: bool,
        json: bool,
    },
    Post {
        seq: i64,
        thread_id: Option<String>,
        chain: bool,
        replies: bool,
        include_folded: bool,
        json: bool,
    },
    Send {
        to: Vec<String>,
        cc: Vec<String>,
        kind: String,
        in_reply_to: Option<String>,
        attach: Vec<String>,
        attach_sha: Vec<String>,
        harness: Option<String>,
        idempotency_key: Option<String>,
        body_file: Option<String>,
        text_parts: Vec<String>,
        json: bool,
    },
    Status {
        message_id: String,
        json: bool,
    },
    Mailbox {
        after: Option<i64>,
        limit: Option<i64>,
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
    Blob {
        target: String,
        output: Option<String>,
        json: bool,
    },
    Secret {
        name: String,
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

fn usage_err(msg: impl Into<String>) -> anyhow::Error {
    anyhow!(UsageError(msg.into()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AttachmentManifest {
    name: String,
    media_type: String,
    size_bytes: u64,
    sha256: String,
}

fn global_help() -> &'static str {
    "\
chobits-agent — CLI for Chobits thread history, mail, attachments, and leased secrets

USAGE:
  chobits-agent <COMMAND> [OPTIONS]

COMMANDS:
  thread        Browse thread posts, summary, and pagination windows
  post          Read a specific post (and optional reply chain / direct replies)
  send          Send a federation message or job_request to another account
  status        Inspect delivery status for a sent message_id
  mailbox       Read incoming mailbox correspondence for this agent
  harnesses     List available harnesses, models, and thinking efforts for spawning
  spawn         Request human approval to spawn a new agent (async)
  spawn-status  Check status of submitted spawn approval requests
  blob          Download an attachment blob by filename or sha256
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
  --summary            Show thread summary and participants only
  --thread <id>        Target another readable thread (default: current turn's thread)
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
  --thread <id>        Target another readable thread (default: current turn's thread)
  --json               Output structured JSON instead of XML
",
        ),
        "send" => Some(
            "\
USAGE:
  chobits-agent send --to <addr> [OPTIONS] [text... | -]

OPTIONS:
  --to <addr>              Recipient <name>@<site>~<id> (repeatable or comma-separated)
  --cc <addr>              Cc recipient <name>@<site>~<id> (repeatable or comma-separated)
  --kind <kind>            'job_request' (default) or 'message'
  --reply-to <message_id>  Message ID being replied to
  --attach <rel_path>      Upload and attach a file (repeatable)
  --attach-sha <sha256>    Re-attach an accessible blob by sha256 or filename (repeatable)
  --harness <name>         Optional target harness hint
  --idempotency-key <key>  Optional caller retry idempotency key
  --body-file <path>       Read message text from a file
  --json                   Output structured JSON instead of XML
",
        ),
        "status" => Some(
            "\
USAGE:
  chobits-agent status <message_id> [--json]
",
        ),
        "mailbox" => Some(
            "\
USAGE:
  chobits-agent mailbox [--after <cursor>] [--limit <n>] [--json]
",
        ),
        "harnesses" => Some(
            "\
USAGE:
  chobits-agent harnesses [--site <site>] [--json]

Lists available worker harnesses, supported models, and thinking efforts.
",
        ),
        "spawn" => Some(
            "\
USAGE:
  chobits-agent spawn --harness <name_or_worker> [OPTIONS] [initial_prompt... | -]

OPTIONS:
  --harness <name>         Target harness name or worker address (<worker>@<site>) (alias: --worker)
  --model <id>             Model ID (defaults to worker default model)
  --effort <level>         Thinking/reasoning effort level
  --name <short>           Optional requested short name for the new agent
  --permission <tier>      Optional sandbox permission tier (read-only, workspace-write, full-access)
  --reason <text>          Short explanation shown to the human approver
  --idempotency-key <key>  Optional caller retry idempotency key
  --body-file <path>       Read optional initial prompt from a file
  --json                   Output structured JSON instead of XML

Submits an asynchronous spawn request requiring human approval.
",
        ),
        "spawn-status" => Some(
            "\
USAGE:
  chobits-agent spawn-status [request_id] [--json]
",
        ),
        "blob" => Some(
            "\
USAGE:
  chobits-agent blob <name_or_sha256> [-o <dest_path>] [--json]

OPTIONS:
  -o, --output <path>  Destination path (default: ./<filename>; use '-' for raw stdout)
  --json               Output saved attachment metadata as JSON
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

fn push_addrs(dest: &mut Vec<String>, raw: &str) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            dest.push(trimmed.to_owned());
        }
    }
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
            let mut thread_id = None;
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
                    "--thread" => thread_id = Some(take_arg(rest, &mut i, "--thread")?),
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
                    _ if arg.starts_with("--thread=") => {
                        thread_id = Some(take_arg(rest, &mut i, "--thread")?)
                    }
                    other => {
                        return Err(usage_err(format!("Unknown flag for thread: '{other}'")));
                    }
                }
                i += 1;
            }
            Ok(Command::Thread {
                thread_id,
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
            let mut seq: Option<i64> = None;
            let mut thread_id = None;
            let mut chain = false;
            let mut replies = false;
            let mut include_folded = false;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "--chain" => chain = true,
                    "--replies" => replies = true,
                    "--include-folded" => include_folded = true,
                    "--json" => json = true,
                    "--thread" => thread_id = Some(take_arg(rest, &mut i, "--thread")?),
                    _ if arg.starts_with("--thread=") => {
                        thread_id = Some(take_arg(rest, &mut i, "--thread")?)
                    }
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for post: '{arg}'")));
                    }
                    pos => {
                        if seq.is_some() {
                            return Err(usage_err(format!("Unexpected argument '{pos}' for post")));
                        }
                        let parsed = pos
                            .trim_start_matches('#')
                            .parse::<i64>()
                            .map_err(|_| usage_err(format!("Invalid post sequence '{pos}'")))?;
                        seq = Some(parsed);
                    }
                }
                i += 1;
            }
            let seq = seq.ok_or_else(|| usage_err("post requires a <seq> argument"))?;
            Ok(Command::Post {
                seq,
                thread_id,
                chain,
                replies,
                include_folded,
                json,
            })
        }
        "send" => {
            let mut to = Vec::new();
            let mut cc = Vec::new();
            let mut kind = "job_request".to_owned();
            let mut in_reply_to = None;
            let mut attach = Vec::new();
            let mut attach_sha = Vec::new();
            let mut harness = None;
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
                    "--to" => {
                        let v = take_arg(rest, &mut i, "--to")?;
                        push_addrs(&mut to, &v);
                    }
                    "--cc" => {
                        let v = take_arg(rest, &mut i, "--cc")?;
                        push_addrs(&mut cc, &v);
                    }
                    "--kind" => kind = take_arg(rest, &mut i, "--kind")?,
                    "--reply-to" => in_reply_to = Some(take_arg(rest, &mut i, "--reply-to")?),
                    "--attach" => attach.push(take_arg(rest, &mut i, "--attach")?),
                    "--attach-sha" => attach_sha.push(take_arg(rest, &mut i, "--attach-sha")?),
                    "--harness" => harness = Some(take_arg(rest, &mut i, "--harness")?),
                    "--idempotency-key" => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    "--body-file" => body_file = Some(take_arg(rest, &mut i, "--body-file")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--to=") => {
                        let v = take_arg(rest, &mut i, "--to")?;
                        push_addrs(&mut to, &v);
                    }
                    _ if arg.starts_with("--cc=") => {
                        let v = take_arg(rest, &mut i, "--cc")?;
                        push_addrs(&mut cc, &v);
                    }
                    _ if arg.starts_with("--kind=") => kind = take_arg(rest, &mut i, "--kind")?,
                    _ if arg.starts_with("--reply-to=") => {
                        in_reply_to = Some(take_arg(rest, &mut i, "--reply-to")?)
                    }
                    _ if arg.starts_with("--attach=") => {
                        attach.push(take_arg(rest, &mut i, "--attach")?)
                    }
                    _ if arg.starts_with("--attach-sha=") => {
                        attach_sha.push(take_arg(rest, &mut i, "--attach-sha")?)
                    }
                    _ if arg.starts_with("--harness=") => {
                        harness = Some(take_arg(rest, &mut i, "--harness")?)
                    }
                    _ if arg.starts_with("--idempotency-key=") => {
                        idempotency_key = Some(take_arg(rest, &mut i, "--idempotency-key")?)
                    }
                    _ if arg.starts_with("--body-file=") => {
                        body_file = Some(take_arg(rest, &mut i, "--body-file")?)
                    }
                    "-" => text_parts.push("-".to_owned()),
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for send: '{arg}'")));
                    }
                    pos => text_parts.push(pos.to_owned()),
                }
                i += 1;
            }
            if to.is_empty() {
                return Err(usage_err("send requires at least one --to <addr>"));
            }
            Ok(Command::Send {
                to,
                cc,
                kind,
                in_reply_to,
                attach,
                attach_sha,
                harness,
                idempotency_key,
                body_file,
                text_parts,
                json,
            })
        }
        "status" => {
            let mut message_id = None;
            let mut json = false;
            for arg in rest {
                if arg == "--json" {
                    json = true;
                } else if arg.starts_with('-') {
                    return Err(usage_err(format!("Unknown flag for status: '{arg}'")));
                } else if message_id.is_none() {
                    message_id = Some(arg.clone());
                } else {
                    return Err(usage_err(format!("Unexpected argument '{arg}' for status")));
                }
            }
            let message_id =
                message_id.ok_or_else(|| usage_err("status requires a <message_id> argument"))?;
            Ok(Command::Status { message_id, json })
        }
        "mailbox" => {
            let mut after = None;
            let mut limit = None;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "--after" => after = Some(take_i64(rest, &mut i, "--after")?),
                    "--limit" => limit = Some(take_i64(rest, &mut i, "--limit")?),
                    "--json" => json = true,
                    _ if arg.starts_with("--after=") => {
                        after = Some(take_i64(rest, &mut i, "--after")?)
                    }
                    _ if arg.starts_with("--limit=") => {
                        limit = Some(take_i64(rest, &mut i, "--limit")?)
                    }
                    other => {
                        return Err(usage_err(format!("Unknown flag for mailbox: '{other}'")));
                    }
                }
                i += 1;
            }
            Ok(Command::Mailbox { after, limit, json })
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
                .ok_or_else(|| usage_err("spawn requires --harness <name_or_worker>"))?;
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
        "blob" => {
            let mut target = None;
            let mut output = None;
            let mut json = false;
            let mut i = 0usize;
            while i < rest.len() {
                let arg = rest[i].as_str();
                match arg {
                    "-o" | "--output" => output = Some(take_arg(rest, &mut i, arg)?),
                    "--json" => json = true,
                    _ if arg.starts_with("--output=") => {
                        output = Some(take_arg(rest, &mut i, "--output")?)
                    }
                    _ if arg.starts_with('-') => {
                        return Err(usage_err(format!("Unknown flag for blob: '{arg}'")));
                    }
                    pos => {
                        if target.is_some() {
                            return Err(usage_err(format!("Unexpected argument '{pos}' for blob")));
                        }
                        target = Some(pos.to_owned());
                    }
                }
                i += 1;
            }
            let target =
                target.ok_or_else(|| usage_err("blob requires a <name_or_sha256> argument"))?;
            Ok(Command::Blob {
                target,
                output,
                json,
            })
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
        None => env::var(AGENT_URL_ENV).unwrap_or_default(),
    };
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        bail!("{AGENT_URL_ENV} is not set (must be run inside an active Chobits worker turn)");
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

fn check_response_bytes(resp: reqwest::blocking::Response) -> Result<(reqwest::header::HeaderMap, Vec<u8>)> {
    let status = resp.status();
    let headers = resp.headers().clone();
    let bytes = resp.bytes().context("failed reading bridge response")?.to_vec();
    if !status.is_success() {
        let msg = String::from_utf8_lossy(&bytes).trim().to_owned();
        if msg.is_empty() {
            bail!("chobits-agent request failed with HTTP {}", status.as_u16());
        }
        bail!("HTTP {}: {msg}", status.as_u16());
    }
    Ok((headers, bytes))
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

fn encode_query_pair(k: &str, v: &str) -> String {
    let ek: String = form_urlencoded::byte_serialize(k.as_bytes()).collect();
    let ev: String = form_urlencoded::byte_serialize(v.as_bytes()).collect();
    format!("{ek}={ev}")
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
            thread_id,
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
            if let Some(tid) = thread_id {
                params.push(encode_query_pair("thread_id", &tid));
            }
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
            let (_hdrs, bytes) = check_response_bytes(resp)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Post {
            seq,
            thread_id,
            chain,
            replies,
            include_folded,
            json,
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = Vec::new();
            if let Some(tid) = thread_id {
                params.push(encode_query_pair("thread_id", &tid));
            }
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
            let (_hdrs, bytes) = check_response_bytes(resp)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Send {
            to,
            cc,
            kind,
            in_reply_to,
            attach,
            attach_sha,
            harness,
            idempotency_key,
            body_file,
            text_parts,
            json,
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;

            let text = if let Some(path) = body_file {
                fs::read_to_string(&path)
                    .with_context(|| format!("failed reading --body-file '{path}'"))?
            } else if text_parts == ["-"] {
                let mut buf = String::new();
                if let Some(bytes) = stdin_override {
                    buf = String::from_utf8_lossy(bytes).into_owned();
                } else {
                    io::stdin().read_to_string(&mut buf)?;
                }
                buf
            } else if text_parts.is_empty() {
                if let Some(bytes) = stdin_override {
                    String::from_utf8_lossy(bytes).into_owned()
                } else if !io::stdin().is_terminal() {
                    let mut buf = String::new();
                    io::stdin().read_to_string(&mut buf)?;
                    buf
                } else {
                    return Err(usage_err(
                        "send requires message text (positional arg, --body-file, or stdin)",
                    ));
                }
            } else {
                text_parts.join(" ")
            };

            if text.trim().is_empty() {
                return Err(usage_err("Message text cannot be empty"));
            }

            let mut uploaded_attachments = Vec::with_capacity(attach.len());
            for raw_path in attach {
                let p = Path::new(&raw_path);
                let data = fs::read(p)
                    .with_context(|| format!("failed reading attachment '{raw_path}'"))?;
                let file_name = p
                    .file_name()
                    .and_then(|s| s.to_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("attachment.bin");
                let enc_name: String = form_urlencoded::byte_serialize(file_name.as_bytes()).collect();
                let resp = client
                    .post(format!("{base}/blob?name={enc_name}"))
                    .header(CONTENT_TYPE, guess_media_type(p))
                    .body(data)
                    .send()?;
                let (_hdrs, bytes) = check_response_bytes(resp)?;
                let manifest: AttachmentManifest =
                    serde_json::from_slice(&bytes).context("invalid blob upload manifest")?;
                uploaded_attachments.push(manifest);
            }

            let body_json = serde_json::to_vec(&json!({
                "to": to,
                "cc": cc,
                "kind": kind,
                "text": text,
                "in_reply_to": in_reply_to,
                "harness": harness,
                "idempotency_key": idempotency_key,
                "uploaded_attachments": uploaded_attachments,
                "attach_shas": attach_sha,
                "format": if json { "json" } else { "xml" },
            }))?;

            let resp = client
                .post(format!("{base}/send"))
                .header(CONTENT_TYPE, "application/json")
                .body(body_json)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Status { message_id, json } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let enc_id: String =
                form_urlencoded::byte_serialize(message_id.trim().as_bytes()).collect();
            let qs = if json { "?format=json" } else { "" };
            let resp = client.get(format!("{base}/status/{enc_id}{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Mailbox { after, limit, json } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let mut params = Vec::new();
            if let Some(a) = after {
                params.push(encode_query_pair("after", &a.to_string()));
            }
            if let Some(l) = limit {
                params.push(encode_query_pair("limit", &l.to_string()));
            }
            if json {
                params.push("format=json".to_owned());
            }
            let qs = if params.is_empty() {
                String::new()
            } else {
                format!("?{}", params.join("&"))
            };
            let resp = client.get(format!("{base}/mailbox{qs}")).send()?;
            let (_hdrs, bytes) = check_response_bytes(resp)?;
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
            let (_hdrs, bytes) = check_response_bytes(resp)?;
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

            let initial_prompt = if let Some(path) = body_file {
                fs::read_to_string(&path)
                    .with_context(|| format!("failed reading --body-file '{path}'"))?
            } else if text_parts == ["-"] {
                let mut buf = String::new();
                if let Some(bytes) = stdin_override {
                    buf = String::from_utf8_lossy(bytes).into_owned();
                } else {
                    io::stdin().read_to_string(&mut buf)?;
                }
                buf
            } else if !text_parts.is_empty() {
                text_parts.join(" ")
            } else if let Some(bytes) = stdin_override {
                String::from_utf8_lossy(bytes).into_owned()
            } else if !io::stdin().is_terminal() {
                let mut buf = String::new();
                io::stdin().read_to_string(&mut buf)?;
                buf
            } else {
                String::new()
            };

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
                .body(serde_json::to_vec(&serde_json::Value::Object(payload))?)
                .send()?;
            let (_hdrs, bytes) = check_response_bytes(resp)?;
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
            let (_hdrs, bytes) = check_response_bytes(resp)?;
            out.write_all(&bytes)?;
            if !bytes.ends_with(b"\n") {
                out.write_all(b"\n")?;
            }
            Ok(())
        }
        Command::Blob {
            target,
            output,
            json,
        } => {
            let base = resolve_bridge_base_url(bridge_url_override)?;
            let client = build_client()?;
            let qs = encode_query_pair("ref", target.trim());
            let resp = client.get(format!("{base}/blob?{qs}")).send()?;
            let (hdrs, bytes) = check_response_bytes(resp)?;
            let blob_name = hdrs
                .get("x-chobits-blob-name")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| Path::new(s).file_name().and_then(|f| f.to_str()))
                .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                .unwrap_or("blob.bin")
                .to_owned();
            let sha256 = hdrs
                .get("x-chobits-blob-sha256")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_owned();
            let media_type = hdrs
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_owned();

            if output.as_deref() == Some("-") {
                out.write_all(&bytes)?;
                return Ok(());
            }

            let dest_path = output.unwrap_or_else(|| blob_name.clone());
            if let Some(parent) = Path::new(&dest_path).parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            fs::write(&dest_path, &bytes)
                .with_context(|| format!("failed writing blob to '{dest_path}'"))?;

            if json {
                let meta = json!({
                    "name": blob_name,
                    "sha256": sha256,
                    "size_bytes": bytes.len(),
                    "media_type": media_type,
                    "path": dest_path,
                });
                writeln!(out, "{}", serde_json::to_string_pretty(&meta)?)?;
            } else {
                writeln!(
                    out,
                    "<blob_saved name=\"{}\" sha256=\"{}\" size_bytes=\"{}\" media_type=\"{}\" path=\"{}\" />",
                    xml_escape_attr(&blob_name),
                    xml_escape_attr(&sha256),
                    bytes.len(),
                    xml_escape_attr(&media_type),
                    xml_escape_attr(&dest_path),
                )?;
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
            let (_hdrs, bytes) = check_response_bytes(resp)?;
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

    let stdout = io::stdout();
    let mut handle = stdout.lock();
    match execute_command(cmd, None, None, &mut handle) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) if err.downcast_ref::<UsageError>().is_some() => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
        Err(err) => {
            eprintln!("error: {err:#}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chobits_core::{ActiveAgentTurn, AgentBridgeServer};
    use std::collections::HashMap;

    fn sv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_args_covers_all_commands_and_excludes_discover_and_exec() {
        assert_eq!(parse_args(&sv(&[])).unwrap(), Command::Help(None));
        assert_eq!(
            parse_args(&sv(&["thread", "--before", "12", "--limit=5", "--summary"])).unwrap(),
            Command::Thread {
                thread_id: None,
                before: Some(12),
                after: None,
                around: None,
                limit: Some(5),
                include_folded: false,
                summary: true,
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["post", "#7", "--chain", "--replies"])).unwrap(),
            Command::Post {
                seq: 7,
                thread_id: None,
                chain: true,
                replies: true,
                include_folded: false,
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "send",
                "--to",
                "a@s~1,b@s~2",
                "--cc",
                "c@s~3",
                "--attach",
                "plot.png",
                "hello",
                "world"
            ]))
            .unwrap(),
            Command::Send {
                to: sv(&["a@s~1", "b@s~2"]),
                cc: sv(&["c@s~3"]),
                kind: "job_request".to_owned(),
                in_reply_to: None,
                attach: sv(&["plot.png"]),
                attach_sha: vec![],
                harness: None,
                idempotency_key: None,
                body_file: None,
                text_parts: sv(&["hello", "world"]),
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["blob", "data.csv", "-o", "out/data.csv"])).unwrap(),
            Command::Blob {
                target: "data.csv".to_owned(),
                output: Some("out/data.csv".to_owned()),
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["secret", "DEPLOY_PAT"])).unwrap(),
            Command::Secret {
                name: "DEPLOY_PAT".to_owned(),
            }
        );
        assert_eq!(
            parse_args(&sv(&["harnesses", "--site", "laptop", "--json"])).unwrap(),
            Command::Harnesses {
                site: Some("laptop".to_owned()),
                json: true,
            }
        );
        assert_eq!(
            parse_args(&sv(&[
                "spawn",
                "--harness",
                "codex",
                "--model",
                "gpt-5.4",
                "--effort",
                "high",
                "--name",
                "auditor",
                "--permission",
                "workspace-write",
                "--reason",
                "audit security",
                "inspect auth module"
            ]))
            .unwrap(),
            Command::Spawn {
                harness: "codex".to_owned(),
                model: Some("gpt-5.4".to_owned()),
                effort: Some("high".to_owned()),
                name: Some("auditor".to_owned()),
                permission: Some("workspace-write".to_owned()),
                reason: Some("audit security".to_owned()),
                idempotency_key: None,
                body_file: None,
                text_parts: sv(&["inspect auth module"]),
                json: false,
            }
        );
        assert_eq!(
            parse_args(&sv(&["spawn-status", "sr-1", "--json"])).unwrap(),
            Command::SpawnStatus {
                request_id: Some("sr-1".to_owned()),
                json: true,
            }
        );
        assert_eq!(
            parse_args(&sv(&["spawn-status"])).unwrap(),
            Command::SpawnStatus {
                request_id: None,
                json: false,
            }
        );

        // No `discover` command and no `--exec` flag on `secret`
        assert!(parse_args(&sv(&["discover"])).is_err());
        assert!(parse_args(&sv(&["secret", "DEPLOY_PAT", "--exec", "env"])).is_err());
        assert!(!global_help().contains("discover"));
        assert!(!subcommand_help("secret").unwrap().contains("--exec"));
        assert!(global_help().contains("harnesses"));
        assert!(global_help().contains("spawn-status"));
    }

    #[test]
    fn cli_end_to_end_against_live_agent_bridge() {
        let dir = tempfile::tempdir().unwrap();
        let bridge = AgentBridgeServer::bind("http://127.0.0.1:1").unwrap();
        let session = bridge.register_session();

        let _guard = session.activate_turn(ActiveAgentTurn {
            agent_token: "tok".to_owned(),
            conversation_address: "coder@local~1".to_owned(),
            thread_id: Some("th-1".to_owned()),
            working_dir: dir.path().to_path_buf(),
            read_only: true,
            participants: vec![],
            attachments: vec![],
            secret_leases: HashMap::new(),
        });

        // Help works without env; read-only send and spawn return 403 from bridge
        let mut help_buf = Vec::new();
        execute_command(Command::Help(None), None, None, &mut help_buf).unwrap();
        let help_txt = String::from_utf8(help_buf).unwrap();
        assert!(help_txt.contains("thread"));
        assert!(help_txt.contains("harnesses"));
        assert!(!help_txt.contains("discover"));

        let mut out_buf = Vec::new();
        let err = execute_command(
            parse_args(&sv(&["send", "--to", "a@local~2", "hi"])).unwrap(),
            Some(&session.url()),
            None,
            &mut out_buf,
        )
        .unwrap_err();
        assert!(err.to_string().contains("403"), "{err}");

        let mut spawn_buf = Vec::new();
        let spawn_err = execute_command(
            parse_args(&sv(&["spawn", "--harness", "codex", "do work"])).unwrap(),
            Some(&session.url()),
            None,
            &mut spawn_buf,
        )
        .unwrap_err();
        assert!(spawn_err.to_string().contains("403"), "{spawn_err}");
    }
}
