//! `chobits person`: manage local human login identities and site administrators in SQLite.

use super::{
    CliCommand, flag_matches, non_empty, prompt_bool, prompt_value, push_csv_values,
    take_flag_value,
};
use crate::admin_tui::{
    RegisteredAdminCandidate, TuiOutcome, apply_selected_admins, load_registered_candidates,
    run_interactive_tty_selector,
};
use crate::config::{Settings, resolve_configure_defaults};
use crate::federation::db::FedDb;
use crate::federation::types::{Address, new_uuid_v4};
use anyhow::{Context, Result, bail};
use chrono::Utc;
use serde_json::{Value, json};
use sqlx::Row;
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonCommonArgs {
    pub config: Option<PathBuf>,
    pub system: bool,
    pub site_id: Option<String>,
    pub state_dir: Option<PathBuf>,
    pub database_url: Option<String>,
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonListArgs {
    pub all: bool,
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonLoginArgs {
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub name: Option<String>,
    pub display_name: Option<String>,
    pub admin: bool,
    pub non_interactive: bool,
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonAdminArgs {
    pub users: Vec<String>,
    pub grant: Vec<String>,
    pub revoke: Vec<String>,
    pub clear: bool,
    pub non_interactive: bool,
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PersonCommand {
    List(PersonListArgs),
    Login(PersonLoginArgs),
    Admin(PersonAdminArgs),
    Archive {
        user: String,
        common: PersonCommonArgs,
    },
    Unarchive {
        user: String,
        common: PersonCommonArgs,
    },
    Delete {
        user: String,
        common: PersonCommonArgs,
    },
}

fn parse_common_flag(
    flag: &str,
    val: String,
    common: &mut PersonCommonArgs,
) -> Result<bool> {
    match flag {
        "--config" => common.config = Some(PathBuf::from(val)),
        "--domain" | "--site-id" => common.site_id = Some(val),
        "--state-dir" => common.state_dir = Some(PathBuf::from(val)),
        "--database-url" => common.database_url = Some(val),
        _ => return Ok(false),
    }
    Ok(true)
}

pub(crate) fn parse_person(items: &[String]) -> Result<CliCommand> {
    let Some(sub) = items.first() else {
        bail!(
            "Missing `chobits person` subcommand (expected `list`, `login`, `admin`, `archive`, `unarchive`, or `delete`)."
        );
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }

    match sub.as_str() {
        "list" => {
            let mut args = PersonListArgs::default();
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--all" => args.all = true,
                    "--system" => args.common.system = true,
                    "--json" => args.common.json = true,
                    _ if flag_matches(arg, "--config")
                        || flag_matches(arg, "--domain")
                        || flag_matches(arg, "--site-id")
                        || flag_matches(arg, "--state-dir")
                        || flag_matches(arg, "--database-url") =>
                    {
                        let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        parse_common_flag(&flag, val, &mut args.common)?;
                    }
                    other => bail!("Unknown option '{other}' for `chobits person list`."),
                }
                idx += 1;
            }
            Ok(CliCommand::Person(PersonCommand::List(args)))
        }
        "login" => {
            let mut args = PersonLoginArgs::default();
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--admin" => args.admin = true,
                    "--non-interactive" => args.non_interactive = true,
                    "--system" => args.common.system = true,
                    "--json" => args.common.json = true,
                    _ if arg.starts_with("--") => {
                        let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        if !parse_common_flag(&flag, val.clone(), &mut args.common)? {
                            match flag.as_str() {
                                "--issuer" => args.issuer = Some(val),
                                "--subject" => args.subject = Some(val),
                                "--name" => args.name = Some(val),
                                "--display-name" => args.display_name = Some(val),
                                other => {
                                    bail!("Unknown option '{other}' for `chobits person login`.")
                                }
                            }
                        }
                    }
                    other => bail!("Unexpected argument '{other}' for `chobits person login`."),
                }
                idx += 1;
            }
            Ok(CliCommand::Person(PersonCommand::Login(args)))
        }
        "admin" => {
            let mut args = PersonAdminArgs::default();
            let mut grant_opt: Option<Vec<String>> = None;
            let mut revoke_opt: Option<Vec<String>> = None;
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--clear" => args.clear = true,
                    "--non-interactive" => args.non_interactive = true,
                    "--system" => args.common.system = true,
                    "--json" => args.common.json = true,
                    _ if arg.starts_with("--") => {
                        let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        if !parse_common_flag(&flag, val.clone(), &mut args.common)? {
                            match flag.as_str() {
                                "--grant" => push_csv_values(&mut grant_opt, &val),
                                "--revoke" => push_csv_values(&mut revoke_opt, &val),
                                other => {
                                    bail!("Unknown option '{other}' for `chobits person admin`.")
                                }
                            }
                        }
                    }
                    pos => {
                        for part in pos.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                            args.users.push(part.to_owned());
                        }
                    }
                }
                idx += 1;
            }
            args.grant = grant_opt.unwrap_or_default();
            args.revoke = revoke_opt.unwrap_or_default();
            if !args.users.is_empty()
                && (!args.grant.is_empty() || !args.revoke.is_empty() || args.clear)
            {
                bail!(
                    "Do not mix positional <USER> arguments with --grant, --revoke, or --clear."
                );
            }
            if args.clear && (!args.grant.is_empty() || !args.revoke.is_empty()) {
                bail!("Do not mix --clear with --grant or --revoke.");
            }
            Ok(CliCommand::Person(PersonCommand::Admin(args)))
        }
        "archive" | "unarchive" | "delete" => {
            let mut common = PersonCommonArgs::default();
            let mut positionals = Vec::new();
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--system" => common.system = true,
                    "--json" => common.json = true,
                    _ if arg.starts_with("--") => {
                        let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        if !parse_common_flag(&flag, val, &mut common)? {
                            bail!("Unknown option '{flag}' for `chobits person {sub}`.");
                        }
                    }
                    pos => positionals.push(pos.to_owned()),
                }
                idx += 1;
            }
            if positionals.len() != 1 {
                bail!("Usage: chobits person {sub} <USER> [OPTIONS]");
            }
            let user = positionals.remove(0);
            Ok(CliCommand::Person(match sub.as_str() {
                "archive" => PersonCommand::Archive { user, common },
                "unarchive" => PersonCommand::Unarchive { user, common },
                "delete" => PersonCommand::Delete { user, common },
                _ => unreachable!(),
            }))
        }
        other => bail!(
            "Unknown `chobits person` subcommand '{other}'. Expected `list`, `login`, `admin`, `archive`, `unarchive`, or `delete`."
        ),
    }
}

fn ensure_db_parent_dir(db_url: &str) -> Result<()> {
    let trimmed = db_url.trim();
    if trimmed == ":memory:" || trimmed == "sqlite::memory:" {
        return Ok(());
    }
    let raw_path = trimmed
        .strip_prefix("sqlite://")
        .or_else(|| trimmed.strip_prefix("sqlite:"))
        .unwrap_or(trimmed);
    let path = Path::new(raw_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating database directory {}", parent.display()))?;
    }
    Ok(())
}

async fn open_person_db(
    common: &PersonCommonArgs,
    create_dir: bool,
) -> Result<(FedDb, String, String)> {
    let explicit_cfg = if common.config.is_some() {
        common.config.clone()
    } else if common.system {
        Some(resolve_configure_defaults(None, true).config_path)
    } else {
        None
    };

    let mut settings = Settings::load_from_path(explicit_cfg.as_deref())?;
    settings.apply_cli_serve_overrides(
        None,
        None,
        None,
        None,
        false,
        None,
        false,
        common.state_dir.as_deref(),
        None,
        common.site_id.as_deref(),
    );
    if let Some(ref db_url) = common.database_url {
        settings.site.database_url = Some(db_url.clone());
    }
    let site = settings.site()?;
    if create_dir {
        ensure_db_parent_dir(&site.database_url)?;
    }
    let db = FedDb::open(&site.database_url).await?;
    let other_site: Option<String> =
        sqlx::query_scalar("SELECT site_id FROM site_config WHERE site_id != $1 LIMIT 1")
            .bind(&site.site_id)
            .fetch_optional(db.pool())
            .await?;
    if let Some(other) = other_site {
        bail!(
            "Database is initialized for site domain '{other}', which does not match configured '{}'",
            site.site_id
        );
    }
    Ok((db, site.site_id, site.database_url))
}

fn sanitize_local_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    let local: String = trimmed
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned();
    if local.is_empty() || local.len() > 128 {
        bail!("Invalid handle '{raw}'; expected 1..=128 ASCII [A-Za-z0-9._-].");
    }
    if local.eq_ignore_ascii_case("deleted") {
        bail!("Handle 'deleted' is reserved.");
    }
    Ok(local)
}

fn validate_identity_field(label: &str, raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("{label} must not be empty");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("{label} must not contain control characters");
    }
    Ok(trimmed.to_owned())
}

fn matches_user_query(
    address: &str,
    name: &str,
    display_name: &str,
    issuer: &str,
    subject: &str,
    query: &str,
) -> bool {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(spec) = trimmed.strip_prefix("oidc:") {
        return spec
            .split_once('|')
            .is_some_and(|(i, s)| i.trim() == issuer && s.trim() == subject);
    }
    if address.eq_ignore_ascii_case(trimmed)
        || subject == trimmed
        || name.eq_ignore_ascii_case(trimmed)
        || display_name.eq_ignore_ascii_case(trimmed)
    {
        return true;
    }
    if let Ok(addr) = Address::from_str(address) {
        return addr.matches_acl_pattern(trimmed)
            || addr.short_name().eq_ignore_ascii_case(trimmed)
            || format!("{}@{}", addr.short_name(), addr.site).eq_ignore_ascii_case(trimmed);
    }
    false
}

async fn bump_policy_version_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    site_id: &str,
) -> Result<()> {
    let now_ms = Utc::now().timestamp_millis();
    sqlx::query(
        "UPDATE worker_policy_states
         SET permission_policy_version = permission_policy_version + 1,
             permission_updated_at = $2
         WHERE site_id = $1",
    )
    .bind(site_id)
    .bind(now_ms)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn run_person_command(
    cmd: PersonCommand,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    match cmd {
        PersonCommand::List(args) => run_list(args, writer).await,
        PersonCommand::Login(args) => run_login(args, reader, writer).await,
        PersonCommand::Admin(args) => run_admin(args, writer).await,
        PersonCommand::Archive { user, common } => run_archive(user, common, writer).await,
        PersonCommand::Unarchive { user, common } => run_unarchive(user, common, writer).await,
        PersonCommand::Delete { user, common } => run_delete(user, common, writer).await,
    }
}

async fn run_list(args: PersonListArgs, writer: &mut dyn Write) -> Result<()> {
    let (db, site_id, _db_url) = open_person_db(&args.common, false).await?;
    let sql = if args.all {
        "SELECT id, name, display_name, address, issuer, subject, is_admin, archived, retired, last_seen_at, created_at
         FROM users WHERE site_id = $1 ORDER BY created_at ASC"
    } else {
        "SELECT id, name, display_name, address, issuer, subject, is_admin, archived, retired, last_seen_at, created_at
         FROM users WHERE site_id = $1 AND archived = 0 AND retired = 0 ORDER BY created_at ASC"
    };
    let rows = sqlx::query(sql).bind(&site_id).fetch_all(db.pool()).await?;

    if args.common.json {
        let items: Vec<Value> = rows
            .iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>(0),
                    "name": r.get::<String, _>(1),
                    "display_name": r.get::<String, _>(2),
                    "address": r.get::<String, _>(3),
                    "issuer": r.get::<String, _>(4),
                    "subject": r.get::<String, _>(5),
                    "is_admin": r.get::<i64, _>(6) != 0,
                    "archived": r.get::<i64, _>(7) != 0,
                    "retired": r.get::<i64, _>(8) != 0,
                    "last_seen_at": r.get::<Option<i64>, _>(9),
                    "created_at": r.get::<i64, _>(10),
                })
            })
            .collect();
        writeln!(writer, "{}", serde_json::to_string_pretty(&items)?)?;
        return Ok(());
    }

    if rows.is_empty() {
        writeln!(writer, "No users found for site '{site_id}'.")?;
        return Ok(());
    }
    for r in rows {
        let name: String = r.get(1);
        let display: String = r.get(2);
        let address: String = r.get(3);
        let issuer: String = r.get(4);
        let subject: String = r.get(5);
        let is_admin = r.get::<i64, _>(6) != 0;
        let archived = r.get::<i64, _>(7) != 0;
        let retired = r.get::<i64, _>(8) != 0;
        let state = if retired {
            "deleted"
        } else if archived {
            "archived"
        } else {
            "active"
        };
        let role = if is_admin { "admin" } else { "user" };
        writeln!(
            writer,
            "{name}\t[{state}, {role}]\t{display}\t<{address}>\toidc:{issuer}|{subject}"
        )?;
    }
    Ok(())
}

async fn run_login(
    args: PersonLoginArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    let (db, site_id, _db_url) = open_person_db(&args.common, true).await?;

    let issuer_raw = match non_empty(args.issuer.clone()) {
        Some(v) => v,
        None if args.non_interactive => {
            bail!("--issuer is required in --non-interactive mode")
        }
        None => prompt_value(reader, writer, "OIDC issuer URL", "")?,
    };
    let issuer = validate_identity_field("issuer", &issuer_raw)?;

    let subject_raw = match non_empty(args.subject.clone()) {
        Some(v) => v,
        None if args.non_interactive => {
            bail!("--subject is required in --non-interactive mode")
        }
        None => prompt_value(reader, writer, "OIDC subject", "")?,
    };
    let subject = validate_identity_field("subject", &subject_raw)?;

    let default_name = sanitize_local_name(&subject).unwrap_or_else(|_| "user".into());
    let name_raw = match non_empty(args.name.clone()) {
        Some(v) => v,
        None if args.non_interactive => default_name,
        None => prompt_value(reader, writer, "Local handle (name)", &default_name)?,
    };
    let local_name = sanitize_local_name(&name_raw)?;

    let display_name = match non_empty(args.display_name.clone()) {
        Some(v) => v,
        None if args.non_interactive => local_name.clone(),
        None => prompt_value(reader, writer, "Display name", &local_name)?,
    };

    let grant_admin = if args.admin || args.non_interactive {
        args.admin
    } else {
        prompt_bool(reader, writer, "Grant site administrator access?", false)?
    };

    let mut tx = db.begin_write().await?;
    let existing = sqlx::query(
        "SELECT id, address, archived, retired, is_admin
         FROM users WHERE site_id = $1 AND issuer = $2 AND subject = $3",
    )
    .bind(&site_id)
    .bind(&issuer)
    .bind(&subject)
    .fetch_optional(&mut *tx)
    .await?;

    let (user_id, address, is_admin, created) = if let Some(row) = existing {
        let id: String = row.get(0);
        let addr: String = row.get(1);
        let archived = row.get::<i64, _>(2) != 0;
        let retired = row.get::<i64, _>(3) != 0;
        let prev_admin = row.get::<i64, _>(4) != 0;
        if retired {
            bail!("Account '{addr}' is permanently deleted/retired.");
        }
        if archived {
            bail!("Account '{addr}' is archived; run `chobits person unarchive` first.");
        }
        let next_admin = prev_admin || grant_admin;
        sqlx::query(
            "UPDATE users SET display_name = $4, is_admin = $5
             WHERE site_id = $1 AND issuer = $2 AND subject = $3",
        )
        .bind(&site_id)
        .bind(&issuer)
        .bind(&subject)
        .bind(&display_name)
        .bind(if next_admin { 1i64 } else { 0i64 })
        .execute(&mut *tx)
        .await?;
        if next_admin != prev_admin {
            bump_policy_version_tx(&mut tx, &site_id).await?;
        }
        (id, addr, next_admin, false)
    } else {
        // Case-insensitive uniqueness across users and agents on this site.
        let taken_user: Option<String> = sqlx::query_scalar(
            "SELECT address FROM users WHERE site_id = $1 AND lower(name) = lower($2) LIMIT 1",
        )
        .bind(&site_id)
        .bind(&local_name)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(addr) = taken_user {
            bail!("Handle '{local_name}' is already taken by user '{addr}' on site '{site_id}'");
        }
        let taken_agent: Option<String> = sqlx::query_scalar(
            "SELECT address FROM agents WHERE site_id = $1 AND lower(name) = lower($2) LIMIT 1",
        )
        .bind(&site_id)
        .bind(&local_name)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(addr) = taken_agent {
            bail!("Handle '{local_name}' is already taken by agent '{addr}' on site '{site_id}'");
        }

        let uid = new_uuid_v4();
        let addr = Address::with_id(&local_name, &uid, &site_id)
            .map_err(|e| anyhow::anyhow!("Invalid address: {e}"))?;
        let id_str = uid.hyphenated().to_string();
        let canonical = addr.as_canonical();
        sqlx::query(
            "INSERT INTO users (id, site_id, issuer, subject, name, address, display_name, is_admin)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(&id_str)
        .bind(&site_id)
        .bind(&issuer)
        .bind(&subject)
        .bind(addr.short_name())
        .bind(&canonical)
        .bind(&display_name)
        .bind(if grant_admin { 1i64 } else { 0i64 })
        .execute(&mut *tx)
        .await?;
        if grant_admin {
            bump_policy_version_tx(&mut tx, &site_id).await?;
        }
        (id_str, canonical, grant_admin, true)
    };
    tx.commit().await?;

    if args.common.json {
        writeln!(
            writer,
            "{}",
            serde_json::to_string_pretty(&json!({
                "id": user_id,
                "site_id": site_id,
                "address": address,
                "name": local_name,
                "display_name": display_name,
                "issuer": issuer,
                "subject": subject,
                "is_admin": is_admin,
                "created": created,
            }))?
        )?;
    } else {
        writeln!(
            writer,
            "{} user '{}' <{}> (admin={is_admin})",
            if created { "Created" } else { "Updated" },
            display_name,
            address
        )?;
    }
    Ok(())
}

fn resolve_candidate_matches<'a>(
    candidates: &'a [RegisteredAdminCandidate],
    query: &str,
    site_id: &str,
) -> Result<Vec<&'a RegisteredAdminCandidate>> {
    let matches: Vec<&RegisteredAdminCandidate> = candidates
        .iter()
        .filter(|c| c.matches_principal(query))
        .collect();
    if matches.is_empty() {
        bail!("No registered active user matches '{query}' on site '{site_id}'");
    }
    Ok(matches)
}

async fn run_admin(args: PersonAdminArgs, writer: &mut dyn Write) -> Result<()> {
    let (db, site_id, db_url) = open_person_db(&args.common, true).await?;
    let candidates = load_registered_candidates(&db, &site_id).await?;

    let has_delta = !args.grant.is_empty() || !args.revoke.is_empty();
    let has_explicit = !args.users.is_empty() || args.clear || has_delta;

    if candidates.is_empty() {
        if has_explicit || args.non_interactive {
            bail!(
                "No registered users found for site '{site_id}' in {db_url}. Provision a user with `chobits person login` or log into Studio once, then re-run `chobits person admin`."
            );
        }
        writeln!(
            writer,
            "No registered users found for site '{site_id}' in {db_url}."
        )?;
        writeln!(
            writer,
            "Provision a user with `chobits person login` or log into Studio once, then re-run `chobits person admin`."
        )?;
        return Ok(());
    }

    let selected_ids: HashSet<String> = if has_delta {
        let mut chosen: HashSet<String> = candidates
            .iter()
            .filter(|c| c.is_admin)
            .map(|c| c.id.clone())
            .collect();
        for q in &args.grant {
            for m in resolve_candidate_matches(&candidates, q, &site_id)? {
                chosen.insert(m.id.clone());
            }
        }
        for q in &args.revoke {
            for m in resolve_candidate_matches(&candidates, q, &site_id)? {
                chosen.remove(&m.id);
            }
        }
        chosen
    } else if args.clear {
        HashSet::new()
    } else if !args.users.is_empty() || args.non_interactive {
        let mut chosen = HashSet::new();
        for q in &args.users {
            for m in resolve_candidate_matches(&candidates, q, &site_id)? {
                chosen.insert(m.id.clone());
            }
        }
        chosen
    } else {
        match run_interactive_tty_selector(&candidates)? {
            TuiOutcome::Confirmed(ids) => ids,
            TuiOutcome::Cancelled => {
                writeln!(writer, "Cancelled; site administrator list unchanged.")?;
                return Ok(());
            }
        }
    };

    let active_admins = apply_selected_admins(&db, &site_id, &selected_ids).await?;
    if args.common.json {
        writeln!(
            writer,
            "{}",
            serde_json::to_string_pretty(&json!({
                "site_id": site_id,
                "admins": active_admins,
            }))?
        )?;
    } else if active_admins.is_empty() {
        writeln!(
            writer,
            "Updated site administrators for '{site_id}': (none — nobody has site admin access)"
        )?;
    } else {
        writeln!(
            writer,
            "Updated site administrators for '{site_id}' ({} active):",
            active_admins.len()
        )?;
        for addr in active_admins {
            writeln!(writer, "  - {addr}")?;
        }
    }
    Ok(())
}

async fn find_unique_user_tx(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    site_id: &str,
    query: &str,
    filter_sql: &str,
    state_desc: &str,
) -> Result<(String, String)> {
    let sql = format!(
        "SELECT id, address, name, display_name, issuer, subject
         FROM users WHERE site_id = $1 AND {filter_sql}"
    );
    let rows = sqlx::query(&sql)
        .bind(site_id)
        .fetch_all(&mut **tx)
        .await?;
    let matches: Vec<(String, String)> = rows
        .into_iter()
        .filter(|r| {
            matches_user_query(
                r.get::<&str, _>(1),
                r.get::<&str, _>(2),
                r.get::<&str, _>(3),
                r.get::<&str, _>(4),
                r.get::<&str, _>(5),
                query,
            )
        })
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    match matches.len() {
        0 => bail!("No {state_desc} user matches '{query}' on site '{site_id}'"),
        1 => Ok(matches.into_iter().next().unwrap()),
        n => bail!("Query '{query}' is ambiguous ({n} {state_desc} users matched); use full address or oidc:<issuer>|<subject>"),
    }
}

async fn run_archive(user: String, common: PersonCommonArgs, writer: &mut dyn Write) -> Result<()> {
    let (db, site_id, _db_url) = open_person_db(&common, false).await?;
    let mut tx = db.begin_write().await?;
    let (id, address) =
        find_unique_user_tx(&mut tx, &site_id, &user, "archived = 0 AND retired = 0", "active")
            .await?;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE users SET archived = 1, archived_at = $3, archived_by = 'console', is_admin = 0
         WHERE site_id = $1 AND id = $2",
    )
    .bind(&site_id)
    .bind(&id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    bump_policy_version_tx(&mut tx, &site_id).await?;
    tx.commit().await?;

    if common.json {
        writeln!(
            writer,
            "{}",
            serde_json::to_string_pretty(&json!({ "id": id, "address": address, "archived": true }))?
        )?;
    } else {
        writeln!(writer, "Archived user '{address}' (admin revoked).")?;
    }
    Ok(())
}

async fn run_unarchive(
    user: String,
    common: PersonCommonArgs,
    writer: &mut dyn Write,
) -> Result<()> {
    let (db, site_id, _db_url) = open_person_db(&common, false).await?;
    let mut tx = db.begin_write().await?;
    let (id, address) = find_unique_user_tx(
        &mut tx,
        &site_id,
        &user,
        "archived = 1 AND retired = 0",
        "archived (non-deleted)",
    )
    .await?;
    sqlx::query(
        "UPDATE users SET archived = 0, archived_at = NULL, archived_by = NULL
         WHERE site_id = $1 AND id = $2",
    )
    .bind(&site_id)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    if common.json {
        writeln!(
            writer,
            "{}",
            serde_json::to_string_pretty(&json!({ "id": id, "address": address, "archived": false }))?
        )?;
    } else {
        writeln!(
            writer,
            "Restored user '{address}' (site admin was not automatically re-granted)."
        )?;
    }
    Ok(())
}

async fn run_delete(user: String, common: PersonCommonArgs, writer: &mut dyn Write) -> Result<()> {
    let (db, site_id, _db_url) = open_person_db(&common, false).await?;
    let mut tx = db.begin_write().await?;
    let (id, address) =
        find_unique_user_tx(&mut tx, &site_id, &user, "retired = 0", "non-deleted").await?;
    let now = Utc::now().to_rfc3339();
    sqlx::query(
        "UPDATE users
         SET archived = 1,
             retired = 1,
             is_admin = 0,
             archived_at = COALESCE(archived_at, $3),
             archived_by = COALESCE(archived_by, 'console')
         WHERE site_id = $1 AND id = $2",
    )
    .bind(&site_id)
    .bind(&id)
    .bind(&now)
    .execute(&mut *tx)
    .await?;
    bump_policy_version_tx(&mut tx, &site_id).await?;
    tx.commit().await?;

    if common.json {
        writeln!(
            writer,
            "{}",
            serde_json::to_string_pretty(&json!({ "id": id, "address": address, "deleted": true }))?
        )?;
    } else {
        writeln!(writer, "Deleted (retired) user '{address}'.")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn make_common(dir: &tempfile::TempDir) -> PersonCommonArgs {
        PersonCommonArgs {
            site_id: Some("team.example.org".into()),
            state_dir: Some(dir.path().to_path_buf()),
            json: true,
            ..PersonCommonArgs::default()
        }
    }

    #[test]
    fn person_parser_supports_all_subcommands() {
        assert!(matches!(
            parse_person(&["list".into(), "--all".into(), "--json".into()]).unwrap(),
            CliCommand::Person(PersonCommand::List(PersonListArgs { all: true, .. }))
        ));
        assert!(matches!(
            parse_person(&[
                "login".into(),
                "--issuer=https://id.example.org".into(),
                "--subject=sub-1".into(),
                "--name=alice".into(),
                "--admin".into(),
                "--non-interactive".into(),
            ])
            .unwrap(),
            CliCommand::Person(PersonCommand::Login(PersonLoginArgs { admin: true, non_interactive: true, .. }))
        ));
        assert!(matches!(
            parse_person(&["admin".into(), "--grant".into(), "alice".into(), "--revoke=bob".into()]).unwrap(),
            CliCommand::Person(PersonCommand::Admin(PersonAdminArgs { .. }))
        ));
        assert!(parse_person(&["admin".into(), "alice".into(), "--grant".into(), "bob".into()]).is_err());
        assert!(parse_person(&["admin".into(), "--clear".into(), "--grant".into(), "bob".into()]).is_err());
        assert!(matches!(
            parse_person(&["archive".into(), "alice".into()]).unwrap(),
            CliCommand::Person(PersonCommand::Archive { .. })
        ));
        assert!(matches!(
            parse_person(&["unarchive".into(), "alice".into()]).unwrap(),
            CliCommand::Person(PersonCommand::Unarchive { .. })
        ));
        assert!(matches!(
            parse_person(&["delete".into(), "alice".into()]).unwrap(),
            CliCommand::Person(PersonCommand::Delete { .. })
        ));
    }

    #[tokio::test]
    async fn person_login_list_admin_archive_unarchive_delete_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let common = make_common(&dir);

        // Login Alice as admin and Bob as regular user.
        let mut out = Vec::new();
        run_person_command(
            PersonCommand::Login(PersonLoginArgs {
                issuer: Some("https://id.example.org".into()),
                subject: Some("sub-alice".into()),
                name: Some("alice".into()),
                display_name: Some("Alice".into()),
                admin: true,
                non_interactive: true,
                common: common.clone(),
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .await
        .unwrap();
        let alice: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(alice["is_admin"], true);

        let mut out = Vec::new();
        run_person_command(
            PersonCommand::Login(PersonLoginArgs {
                issuer: Some("https://id.example.org".into()),
                subject: Some("sub-bob".into()),
                name: Some("bob".into()),
                display_name: Some("Bob".into()),
                admin: false,
                non_interactive: true,
                common: common.clone(),
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .await
        .unwrap();

        // Duplicate handle rejected
        let dup_err = run_person_command(
            PersonCommand::Login(PersonLoginArgs {
                issuer: Some("https://id.example.org".into()),
                subject: Some("sub-other".into()),
                name: Some("ALICE".into()),
                non_interactive: true,
                common: common.clone(),
                ..PersonLoginArgs::default()
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .await;
        assert!(dup_err.is_err());

        // Grant Bob admin, revoke Alice
        let mut out = Vec::new();
        run_person_command(
            PersonCommand::Admin(PersonAdminArgs {
                grant: vec!["bob".into()],
                revoke: vec!["alice".into()],
                common: common.clone(),
                ..PersonAdminArgs::default()
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .await
        .unwrap();
        let admins: Value = serde_json::from_slice(&out).unwrap();
        assert_eq!(admins["admins"].as_array().unwrap().len(), 1);
        assert!(admins["admins"][0].as_str().unwrap().starts_with("bob@"));

        // Archive Bob -> hidden from active list and admin revoked
        run_person_command(
            PersonCommand::Archive {
                user: "bob".into(),
                common: common.clone(),
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .await
        .unwrap();

        let mut out = Vec::new();
        run_person_command(
            PersonCommand::List(PersonListArgs {
                all: false,
                common: common.clone(),
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .await
        .unwrap();
        let active: Vec<Value> = serde_json::from_slice(&out).unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0]["name"], "alice");

        // Unarchive Bob -> active again, admin stays false
        run_person_command(
            PersonCommand::Unarchive {
                user: "bob".into(),
                common: common.clone(),
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .await
        .unwrap();

        let mut out = Vec::new();
        run_person_command(
            PersonCommand::List(PersonListArgs {
                all: false,
                common: common.clone(),
            }),
            &mut Cursor::new(Vec::<u8>::new()),
            &mut out,
        )
        .await
        .unwrap();
        let active: Vec<Value> = serde_json::from_slice(&out).unwrap();
        assert_eq!(active.len(), 2);
        let bob_row = active.iter().find(|u| u["name"] == "bob").unwrap();
        assert_eq!(bob_row["is_admin"], false);

        // Delete Bob -> retired permanently; unarchive and login must fail
        run_person_command(
            PersonCommand::Delete {
                user: "bob".into(),
                common: common.clone(),
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .await
        .unwrap();

        assert!(
            run_person_command(
                PersonCommand::Unarchive {
                    user: "bob".into(),
                    common: common.clone(),
                },
                &mut Cursor::new(Vec::<u8>::new()),
                &mut Vec::new(),
            )
            .await
            .is_err()
        );
        assert!(
            run_person_command(
                PersonCommand::Login(PersonLoginArgs {
                    issuer: Some("https://id.example.org".into()),
                    subject: Some("sub-bob".into()),
                    non_interactive: true,
                    common: common.clone(),
                    ..PersonLoginArgs::default()
                }),
                &mut Cursor::new(Vec::<u8>::new()),
                &mut Vec::new(),
            )
            .await
            .is_err()
        );
    }
}
