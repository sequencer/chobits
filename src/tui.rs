//! Interactive terminal dashboard (`misakas tui`) over stdin/stdout.
//!
//! Communicates exclusively with the local Misakas HTTP control-plane endpoints:
//! `/fed/v1/studio/bootstrap`, `/fed/v1/local/workers`, `/fed/v1/peers/requests*`,
//! `/fed/v1/gate/holds*`, and `/fed/v1/resources/shares*`.

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::io::Write;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TuiTab {
    #[default]
    Overview,
    Workers,
    Peers,
    Holds,
    Shares,
}

impl TuiTab {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Overview => "Overview",
            Self::Workers => "Workers",
            Self::Peers => "Peers",
            Self::Holds => "Holds",
            Self::Shares => "Shares",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TuiAction {
    Refresh,
    SwitchTab(TuiTab),
    PairPeer { endpoint: String },
    ApprovePeer { id: String },
    RejectPeer { id: String },
    ApproveHold { id: String },
    RejectHold { id: String },
    GrantShare { resource: String, grantee: String },
    RevokeShare { id: String },
    Help,
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct TuiSnapshot {
    pub server_url: String,
    pub site_id: String,
    pub mode: String,
    pub endpoint: String,
    pub actor: String,
    pub workers_managed: bool,
    pub workers: Vec<Value>,
    pub peer_requests: Vec<Value>,
    pub holds: Vec<Value>,
    pub shares: Vec<Value>,
    pub threads_count: usize,
    pub agents_count: usize,
    pub status_message: Option<String>,
    pub last_error: Option<String>,
}

fn normalize_server_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return "http://127.0.0.1:8787".to_owned();
    }
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_owned()
    } else {
        format!("http://{trimmed}")
    }
}

fn extract_array(val: &Value, fallback_keys: &[&str]) -> Vec<Value> {
    if let Some(arr) = val.as_array() {
        return arr.clone();
    }
    for key in fallback_keys {
        if let Some(arr) = val.get(*key).and_then(Value::as_array) {
            return arr.clone();
        }
    }
    Vec::new()
}

fn str_field<'a>(val: &'a Value, keys: &[&str]) -> &'a str {
    for key in keys {
        if let Some(s) = val.get(*key).and_then(Value::as_str) {
            return s;
        }
    }
    "-"
}

fn truncate_cell(s: &str, max_len: usize) -> String {
    let count = s.chars().count();
    if count <= max_len {
        s.to_owned()
    } else if max_len <= 3 {
        s.chars().take(max_len).collect()
    } else {
        let mut out: String = s.chars().take(max_len - 1).collect();
        out.push('…');
        out
    }
}

/// Parse an interactive command line entered at the `misakas>` prompt.
pub fn parse_tui_command(line: &str) -> Result<TuiAction> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(TuiAction::Refresh);
    }
    let parts: Vec<&str> = trimmed.split_whitespace().collect();
    match parts[0].to_ascii_lowercase().as_str() {
        "r" | "refresh" => Ok(TuiAction::Refresh),
        "1" | "overview" | "home" => Ok(TuiAction::SwitchTab(TuiTab::Overview)),
        "2" | "workers" => Ok(TuiAction::SwitchTab(TuiTab::Workers)),
        "3" | "peers" => Ok(TuiAction::SwitchTab(TuiTab::Peers)),
        "4" | "holds" => Ok(TuiAction::SwitchTab(TuiTab::Holds)),
        "5" | "shares" => Ok(TuiAction::SwitchTab(TuiTab::Shares)),
        "pair" => {
            if parts.len() != 2 {
                bail!("Usage: pair <ENDPOINT>");
            }
            Ok(TuiAction::PairPeer {
                endpoint: parts[1].to_owned(),
            })
        }
        "approve-peer" => {
            if parts.len() != 2 {
                bail!("Usage: approve-peer <REQUEST_ID>");
            }
            Ok(TuiAction::ApprovePeer {
                id: parts[1].to_owned(),
            })
        }
        "reject-peer" => {
            if parts.len() != 2 {
                bail!("Usage: reject-peer <REQUEST_ID>");
            }
            Ok(TuiAction::RejectPeer {
                id: parts[1].to_owned(),
            })
        }
        "approve-hold" => {
            if parts.len() != 2 {
                bail!("Usage: approve-hold <HOLD_ID>");
            }
            Ok(TuiAction::ApproveHold {
                id: parts[1].to_owned(),
            })
        }
        "reject-hold" => {
            if parts.len() != 2 {
                bail!("Usage: reject-hold <HOLD_ID>");
            }
            Ok(TuiAction::RejectHold {
                id: parts[1].to_owned(),
            })
        }
        "share" => {
            if parts.len() != 3 {
                bail!("Usage: share <RESOURCE_ADDRESS> <GRANTEE_ADDRESS>");
            }
            Ok(TuiAction::GrantShare {
                resource: parts[1].to_owned(),
                grantee: parts[2].to_owned(),
            })
        }
        "unshare" => {
            if parts.len() != 2 {
                bail!("Usage: unshare <SHARE_ID>");
            }
            Ok(TuiAction::RevokeShare {
                id: parts[1].to_owned(),
            })
        }
        "h" | "help" | "?" => Ok(TuiAction::Help),
        "q" | "quit" | "exit" => Ok(TuiAction::Quit),
        other => bail!("Unknown command '{other}'. Type 'help' for commands."),
    }
}

pub fn format_help_banner() -> &'static str {
    "\
Commands:
  [1] overview | [2] workers | [3] peers | [4] holds | [5] shares
  r / refresh                  Reload all status panels
  pair <endpoint>              Initiate peer pairing
  approve-peer <id>            Approve pending peer pairing request
  reject-peer <id>             Reject pending peer pairing request
  approve-hold <id>            Release pending gate hold
  reject-hold <id>             Reject pending gate hold
  share <resource> <grantee>   Grant same-site resource share
  unshare <share_id>           Revoke resource share
  help | q / quit              Show commands or exit"
}

pub fn format_workers_table(workers: &[Value]) -> String {
    if workers.is_empty() {
        return "  (no local workers reported)".to_owned();
    }
    let mut lines = vec![format!(
        "  {:<18} {:<14} {:<12} {:<8} {:<8}",
        "NAME", "HARNESS", "STATE", "PID", "RESTARTS"
    )];
    for w in workers {
        let name = truncate_cell(str_field(w, &["name"]), 18);
        let harness = truncate_cell(str_field(w, &["harness"]), 14);
        let state = truncate_cell(str_field(w, &["state"]), 12);
        let pid = w
            .get("pid")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "-".into());
        let restarts = w
            .get("restarts")
            .and_then(Value::as_u64)
            .map(|n| n.to_string())
            .unwrap_or_else(|| "0".into());
        lines.push(format!(
            "  {name:<18} {harness:<14} {state:<12} {pid:<8} {restarts:<8}"
        ));
    }
    lines.join("\n")
}

pub fn format_peers_table(peers: &[Value]) -> String {
    if peers.is_empty() {
        return "  (no peer pairing requests)".to_owned();
    }
    let mut lines = vec![format!(
        "  {:<14} {:<18} {:<10} {:<10} {:<28}",
        "ID", "PEER_SITE", "DIR", "STATUS", "ENDPOINT"
    )];
    for p in peers {
        let id = truncate_cell(str_field(p, &["id"]), 14);
        let site = truncate_cell(str_field(p, &["peerSiteId", "peer_site_id", "site_id"]), 18);
        let dir = truncate_cell(str_field(p, &["direction"]), 10);
        let status = truncate_cell(str_field(p, &["status"]), 10);
        let endpoint = truncate_cell(str_field(p, &["peerEndpoint", "peer_endpoint", "endpoint"]), 28);
        lines.push(format!(
            "  {id:<14} {site:<18} {dir:<10} {status:<10} {endpoint:<28}"
        ));
    }
    lines.join("\n")
}

pub fn format_holds_table(holds: &[Value]) -> String {
    if holds.is_empty() {
        return "  (no pending gate holds)".to_owned();
    }
    let mut lines = vec![format!(
        "  {:<14} {:<10} {:<24} {:<10} {:<26}",
        "HOLD_ID", "DIR", "TARGET", "STATUS", "REASON"
    )];
    for h in holds {
        let id = truncate_cell(str_field(h, &["id"]), 14);
        let dir = truncate_cell(str_field(h, &["direction"]), 10);
        let target = truncate_cell(str_field(h, &["target_address"]), 24);
        let status = truncate_cell(str_field(h, &["status"]), 10);
        let reason = truncate_cell(str_field(h, &["reason"]), 26);
        lines.push(format!(
            "  {id:<14} {dir:<10} {target:<24} {status:<10} {reason:<26}"
        ));
    }
    lines.join("\n")
}

pub fn format_shares_table(shares: &[Value]) -> String {
    if shares.is_empty() {
        return "  (no resource shares)".to_owned();
    }
    let mut lines = vec![format!(
        "  {:<14} {:<24} {:<22} {:<22}",
        "SHARE_ID", "RESOURCE", "GRANTOR", "GRANTEE"
    )];
    for s in shares {
        let id = truncate_cell(str_field(s, &["id"]), 14);
        let res = truncate_cell(str_field(s, &["resourceAddress", "resource_address"]), 24);
        let grantor = truncate_cell(str_field(s, &["grantorAddress", "grantor_address"]), 22);
        let grantee = truncate_cell(str_field(s, &["granteeAddress", "grantee_address"]), 22);
        lines.push(format!(
            "  {id:<14} {res:<24} {grantor:<22} {grantee:<22}"
        ));
    }
    lines.join("\n")
}

pub fn format_dashboard(snapshot: &TuiSnapshot, tab: TuiTab) -> String {
    let mut out = String::new();
    let site_label = if snapshot.site_id.is_empty() {
        "-"
    } else {
        &snapshot.site_id
    };
    let mode_label = if snapshot.mode.is_empty() {
        "-"
    } else {
        &snapshot.mode
    };
    let actor_label = if snapshot.actor.is_empty() {
        "(auto)"
    } else {
        &snapshot.actor
    };
    out.push_str(&format!(
        "=== Misakas TUI === Site: {site_label} | Mode: {mode_label} | Actor: {actor_label} | Server: {}\n",
        snapshot.server_url
    ));
    out.push_str(&format!(
        "Tabs: [1] Overview  [2] Workers ({})  [3] Peers ({})  [4] Holds ({})  [5] Shares ({})  | Active: {}\n",
        snapshot.workers.len(),
        snapshot.peer_requests.len(),
        snapshot.holds.len(),
        snapshot.shares.len(),
        tab.label(),
    ));
    if let Some(msg) = &snapshot.status_message {
        out.push_str(&format!("Status: {msg}\n"));
    }
    if let Some(err) = &snapshot.last_error {
        out.push_str(&format!("Error:  {err}\n"));
    }
    out.push_str("--------------------------------------------------------------------------------\n");

    match tab {
        TuiTab::Overview => {
            out.push_str(&format!(
                "Site Endpoint: {} | Threads: {} | Agents: {} | Managed Workers: {}\n\n",
                if snapshot.endpoint.is_empty() {
                    "-"
                } else {
                    &snapshot.endpoint
                },
                snapshot.threads_count,
                snapshot.agents_count,
                snapshot.workers_managed
            ));
            out.push_str("[Workers]\n");
            out.push_str(&format_workers_table(&snapshot.workers));
            out.push_str("\n\n[Peer Requests]\n");
            out.push_str(&format_peers_table(&snapshot.peer_requests));
            out.push_str("\n\n[Pending Holds]\n");
            out.push_str(&format_holds_table(&snapshot.holds));
            out.push_str("\n\n[Resource Shares]\n");
            out.push_str(&format_shares_table(&snapshot.shares));
            out.push('\n');
        }
        TuiTab::Workers => {
            out.push_str("[Local Workers]\n");
            out.push_str(&format_workers_table(&snapshot.workers));
            out.push('\n');
        }
        TuiTab::Peers => {
            out.push_str("[Peer Pairing Requests]\n");
            out.push_str(&format_peers_table(&snapshot.peer_requests));
            out.push('\n');
        }
        TuiTab::Holds => {
            out.push_str("[Gate Holds]\n");
            out.push_str(&format_holds_table(&snapshot.holds));
            out.push('\n');
        }
        TuiTab::Shares => {
            out.push_str("[Same-Site Resource Shares]\n");
            out.push_str(&format_shares_table(&snapshot.shares));
            out.push('\n');
        }
    }
    out
}

fn attach_actor(req: reqwest::RequestBuilder, actor: &str) -> reqwest::RequestBuilder {
    let trimmed = actor.trim();
    if trimmed.is_empty() {
        req
    } else {
        req.header("x-misakas-actor", trimmed)
    }
}

async fn fetch_json_opt(
    client: &reqwest::Client,
    url: &str,
    actor: &str,
) -> std::result::Result<Value, String> {
    let resp = attach_actor(client.get(url), actor)
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    let status = resp.status();
    if !status.is_success() {
        return Err(format!("{url}: HTTP {status}"));
    }
    resp.json::<Value>()
        .await
        .map_err(|e| format!("{url}: invalid JSON: {e}"))
}

async fn fetch_snapshot(
    client: &reqwest::Client,
    base_url: &str,
    actor_override: &str,
) -> TuiSnapshot {
    let mut snap = TuiSnapshot {
        server_url: base_url.to_owned(),
        actor: actor_override.to_owned(),
        ..TuiSnapshot::default()
    };
    let mut errors = Vec::new();

    match fetch_json_opt(client, &format!("{base_url}/fed/v1/studio/bootstrap"), &snap.actor).await {
        Ok(boot) => {
            if let Some(s) = boot
                .get("site_id")
                .or_else(|| boot.get("siteId"))
                .and_then(Value::as_str)
            {
                snap.site_id = s.to_owned();
            } else if let Some(s) = boot
                .get("sites")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("id"))
                .and_then(Value::as_str)
            {
                snap.site_id = s.to_owned();
            }
            if let Some(m) = boot
                .get("deploymentMode")
                .or_else(|| boot.get("mode"))
                .and_then(Value::as_str)
            {
                snap.mode = m.to_owned();
            }
            if let Some(ep) = boot.get("endpoint").and_then(Value::as_str) {
                snap.endpoint = ep.to_owned();
            } else if let Some(ep) = boot
                .get("sites")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|item| item.get("subnet"))
                .and_then(Value::as_str)
            {
                snap.endpoint = ep.to_owned();
            }
            if snap.actor.is_empty() {
                for key in ["viewer", "current_actor", "actor", "local_owner"] {
                    if let Some(a) = boot.get(key).and_then(Value::as_str)
                        && !a.trim().is_empty()
                    {
                        snap.actor = a.trim().to_owned();
                        break;
                    }
                }
            }
            snap.threads_count = extract_array(&boot, &["threads"]).len();
            let agents = extract_array(&boot, &["agents", "correspondents"]);
            snap.agents_count = if agents.is_empty() {
                extract_array(&boot, &["identities"])
                    .into_iter()
                    .filter(|id| id.get("kind").and_then(Value::as_str) == Some("agent"))
                    .count()
            } else {
                agents.len()
            };
        }
        Err(err) => errors.push(err),
    }

    match fetch_json_opt(client, &format!("{base_url}/fed/v1/local/workers"), &snap.actor).await {
        Ok(w) => {
            snap.workers_managed = w.get("managed").and_then(Value::as_bool).unwrap_or(false);
            snap.workers = extract_array(&w, &["workers"]);
        }
        Err(err) => errors.push(err),
    }

    match fetch_json_opt(client, &format!("{base_url}/fed/v1/peers/requests"), &snap.actor).await {
        Ok(p) => {
            snap.peer_requests = extract_array(&p, &["requests", "peers"]);
        }
        Err(err) => errors.push(err),
    }

    match fetch_json_opt(
        client,
        &format!("{base_url}/fed/v1/gate/holds?status=pending"),
        &snap.actor,
    )
    .await
    {
        Ok(h) => {
            snap.holds = extract_array(&h, &["holds"]);
        }
        Err(err) => errors.push(err),
    }

    match fetch_json_opt(client, &format!("{base_url}/fed/v1/resources/shares"), &snap.actor).await {
        Ok(s) => {
            snap.shares = extract_array(&s, &["shares"]);
        }
        Err(err) => errors.push(err),
    }

    if !errors.is_empty() {
        snap.last_error = Some(errors.join("; "));
    }
    snap
}

fn find_by_id_or_prefix<'a>(items: &'a [Value], needle: &str) -> Result<&'a Value> {
    if let Some(exact) = items.iter().find(|v| str_field(v, &["id"]) == needle) {
        return Ok(exact);
    }
    let matches: Vec<&Value> = items
        .iter()
        .filter(|v| str_field(v, &["id"]).starts_with(needle))
        .collect();
    match matches.len() {
        1 => Ok(matches[0]),
        0 => bail!("No matching record with id '{needle}'"),
        n => bail!("Ambiguous id prefix '{needle}' matched {n} records"),
    }
}

async fn execute_action(
    client: &reqwest::Client,
    snapshot: &TuiSnapshot,
    action: &TuiAction,
) -> Result<Option<String>> {
    let base = &snapshot.server_url;
    let actor = &snapshot.actor;
    match action {
        TuiAction::PairPeer { endpoint } => {
            let url = format!("{base}/fed/v1/peers/requests");
            let resp = attach_actor(client.post(&url), actor)
                .json(&json!({ "endpoint": endpoint }))
                .send()
                .await
                .with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer pair failed ({status}): {body}");
            }
            Ok(Some(format!("Initiated pairing with {endpoint}")))
        }
        TuiAction::ApprovePeer { id } | TuiAction::RejectPeer { id } => {
            let approved = matches!(action, TuiAction::ApprovePeer { .. });
            let full_id = find_by_id_or_prefix(&snapshot.peer_requests, id)
                .map(|v| str_field(v, &["id"]).to_owned())
                .unwrap_or_else(|_| id.clone());
            let url = format!("{base}/fed/v1/peers/requests/{full_id}/decision");
            let resp = attach_actor(client.post(&url), actor)
                .json(&json!({ "approved": approved }))
                .send()
                .await
                .with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Peer decision failed ({status}): {body}");
            }
            Ok(Some(format!(
                "{} peer request {full_id}",
                if approved { "Approved" } else { "Rejected" }
            )))
        }
        TuiAction::ApproveHold { id } | TuiAction::RejectHold { id } => {
            let hold = find_by_id_or_prefix(&snapshot.holds, id)?;
            let full_id = str_field(hold, &["id"]);
            let action_str = if matches!(action, TuiAction::ApproveHold { .. }) {
                "release"
            } else {
                "reject"
            };
            let url = format!("{base}/fed/v1/gate/holds/{full_id}/decision");
            let body_payload = json!({
                "action": action_str,
                "revision": hold.get("revision").and_then(Value::as_i64).unwrap_or(1),
                "content_hash": str_field(hold, &["content_hash"]),
                "recipients_hash": str_field(hold, &["recipients_hash"]),
                "attachments_hash": str_field(hold, &["attachments_hash"]),
            });
            let resp = attach_actor(client.post(&url), actor)
                .json(&body_payload)
                .send()
                .await
                .with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Hold decision failed ({status}): {body}");
            }
            Ok(Some(format!("Hold {full_id} -> {action_str}")))
        }
        TuiAction::GrantShare { resource, grantee } => {
            let url = format!("{base}/fed/v1/resources/shares");
            let resp = attach_actor(client.post(&url), actor)
                .json(&json!({
                    "resource_address": resource,
                    "grantee_address": grantee,
                }))
                .send()
                .await
                .with_context(|| format!("POST {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share grant failed ({status}): {body}");
            }
            Ok(Some(format!("Shared {resource} with {grantee}")))
        }
        TuiAction::RevokeShare { id } => {
            let full_id = find_by_id_or_prefix(&snapshot.shares, id)
                .map(|v| str_field(v, &["id"]).to_owned())
                .unwrap_or_else(|_| id.clone());
            let url = format!("{base}/fed/v1/resources/shares/{full_id}");
            let resp = attach_actor(client.delete(&url), actor)
                .send()
                .await
                .with_context(|| format!("DELETE {url}"))?;
            let status = resp.status();
            let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
            if !status.is_success() {
                bail!("Share revoke failed ({status}): {body}");
            }
            Ok(Some(format!("Revoked share {full_id}")))
        }
        TuiAction::Refresh | TuiAction::SwitchTab(_) | TuiAction::Help | TuiAction::Quit => Ok(None),
    }
}

/// Run the interactive terminal dashboard against `server_url`.
pub async fn run_tui(server_url: &str, actor: Option<&str>) -> Result<()> {
    let base_url = normalize_server_url(server_url);
    let actor_str = actor.map(str::trim).unwrap_or("").to_owned();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()?;

    let mut stdin = BufReader::new(tokio::io::stdin());
    let mut stdout = std::io::stdout();
    let mut tab = TuiTab::Overview;
    let mut status_msg: Option<String> = Some("Type 'help' for commands, 'q' to quit.".into());
    let mut action_err: Option<String> = None;

    loop {
        let mut snapshot = fetch_snapshot(&client, &base_url, &actor_str).await;
        if status_msg.is_some() {
            snapshot.status_message = status_msg.take();
        }
        if let Some(err) = action_err.take() {
            snapshot.last_error = Some(match snapshot.last_error {
                Some(prev) => format!("{err}; {prev}"),
                None => err,
            });
        }

        write!(stdout, "\x1b[2J\x1b[H")?;
        write!(stdout, "{}", format_dashboard(&snapshot, tab))?;
        write!(stdout, "\n{}\nmisakas> ", format_help_banner())?;
        stdout.flush()?;

        let mut line = String::new();
        let read = stdin.read_line(&mut line).await?;
        if read == 0 {
            break;
        }
        match parse_tui_command(&line) {
            Ok(TuiAction::Quit) => break,
            Ok(TuiAction::Refresh) => {
                status_msg = Some("Refreshed.".into());
            }
            Ok(TuiAction::SwitchTab(next)) => {
                tab = next;
                status_msg = Some(format!("Switched to {} view.", next.label()));
            }
            Ok(TuiAction::Help) => {
                status_msg = Some(format_help_banner().to_owned());
            }
            Ok(action) => match execute_action(&client, &snapshot, &action).await {
                Ok(msg) => status_msg = msg,
                Err(err) => action_err = Some(err.to_string()),
            },
            Err(err) => action_err = Some(err.to_string()),
        }
    }

    writeln!(stdout)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tui_command_parser_covers_tabs_actions_and_errors() {
        assert_eq!(parse_tui_command("").unwrap(), TuiAction::Refresh);
        assert_eq!(
            parse_tui_command("3").unwrap(),
            TuiAction::SwitchTab(TuiTab::Peers)
        );
        assert_eq!(
            parse_tui_command("pair https://peer:8788").unwrap(),
            TuiAction::PairPeer {
                endpoint: "https://peer:8788".into(),
            }
        );
        assert_eq!(
            parse_tui_command("approve-peer req-1").unwrap(),
            TuiAction::ApprovePeer { id: "req-1".into() }
        );
        assert_eq!(
            parse_tui_command("reject-hold hold-2").unwrap(),
            TuiAction::RejectHold {
                id: "hold-2".into(),
            }
        );
        assert_eq!(
            parse_tui_command("share claude@site-a bob@site-b").unwrap(),
            TuiAction::GrantShare {
                resource: "claude@site-a".into(),
                grantee: "bob@site-b".into(),
            }
        );
        assert_eq!(
            parse_tui_command("unshare sh-9").unwrap(),
            TuiAction::RevokeShare { id: "sh-9".into() }
        );
        assert_eq!(parse_tui_command("quit").unwrap(), TuiAction::Quit);
        assert!(parse_tui_command("unknown-cmd").is_err());
        assert!(parse_tui_command("share only-one-arg").is_err());
    }

    #[test]
    fn tui_formatters_render_workers_peers_holds_shares_and_dashboard() {
        let snap = TuiSnapshot {
            server_url: "http://127.0.0.1:8787".into(),
            site_id: "us-site-01".into(),
            mode: "federation".into(),
            endpoint: "https://us-site-01.example:8788".into(),
            actor: "alice@us-site-01".into(),
            workers_managed: true,
            workers: vec![json!({
                "name": "codex",
                "harness": "codex",
                "state": "running",
                "pid": 12345,
                "restarts": 0,
            })],
            peer_requests: vec![json!({
                "id": "peer-req-1",
                "peer_site_id": "us-site-02",
                "direction": "inbound",
                "status": "pending",
                "peer_endpoint": "https://us-site-02.example:8788",
            })],
            holds: vec![json!({
                "id": "hold-1",
                "direction": "inbound",
                "target_address": "claude@us-site-01",
                "status": "pending",
                "reason": "Requires approval",
            })],
            shares: vec![json!({
                "id": "share-1",
                "resource_address": "claude@us-site-01",
                "grantor_address": "bob@us-site-03",
                "grantee_address": "tim@us-site-03",
            })],
            threads_count: 3,
            agents_count: 2,
            status_message: Some("Ready".into()),
            last_error: None,
        };

        let overview = format_dashboard(&snap, TuiTab::Overview);
        assert!(overview.contains("Site: us-site-01"));
        assert!(overview.contains("Mode: federation"));
        assert!(overview.contains("codex"));
        assert!(overview.contains("us-site-02"));
        assert!(overview.contains("hold-1"));
        assert!(overview.contains("bob@us-site-03"));

        let peers_only = format_dashboard(&snap, TuiTab::Peers);
        assert!(peers_only.contains("[Peer Pairing Requests]"));
        assert!(!peers_only.contains("[Local Workers]"));

        assert!(format_workers_table(&[]).contains("no local workers"));
        assert!(format_peers_table(&[]).contains("no peer pairing requests"));
        assert!(format_holds_table(&[]).contains("no pending gate holds"));
        assert!(format_shares_table(&[]).contains("no resource shares"));
    }
}
