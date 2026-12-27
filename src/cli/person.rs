//! Console client for local human identities and site administrators.
use super::{ConsoleArgs, non_empty, prompt_bool, prompt_value};
use crate::admin_tui::{TuiOutcome, run_interactive_tty_selector};
use crate::config::Settings;
use crate::federation::people::{
    self, Login, PersonChange, PersonList, PersonUpdate, RegisteredAdminCandidate,
    sanitize_local_name, validate_identity_field,
};
use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct PersonCommonArgs {
    #[command(flatten)]
    pub console: ConsoleArgs,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct PersonListArgs {
    /// Include archived and deleted accounts.
    #[arg(long)]
    pub all: bool,
    #[command(flatten)]
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct PersonLoginArgs {
    /// OIDC issuer URL.
    #[arg(long)]
    pub issuer: Option<String>,
    /// OIDC subject identifier.
    #[arg(long)]
    pub subject: Option<String>,
    /// Short local account handle.
    #[arg(long)]
    pub name: Option<String>,
    /// Display name shown in Studio.
    #[arg(long)]
    pub display_name: Option<String>,
    /// Grant site administrator privileges.
    #[arg(long)]
    pub admin: bool,
    /// Run without interactive prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[command(flatten)]
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct PersonAdminArgs {
    /// Explicit full list of administrator handles/addresses (conflicts with --grant/--revoke/--clear).
    #[arg(value_delimiter = ',', conflicts_with_all = ["grant", "revoke", "clear"])]
    pub users: Vec<String>,
    /// Grant administrator privileges to user(s) (repeatable/comma-separated).
    #[arg(long, value_delimiter = ',', conflicts_with = "clear")]
    pub grant: Vec<String>,
    /// Revoke administrator privileges from user(s) (repeatable/comma-separated).
    #[arg(long, value_delimiter = ',', conflicts_with = "clear")]
    pub revoke: Vec<String>,
    /// Clear all site administrators.
    #[arg(long)]
    pub clear: bool,
    /// Run without interactive prompts.
    #[arg(long)]
    pub non_interactive: bool,
    #[command(flatten)]
    pub common: PersonCommonArgs,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum PersonCommand {
    /// List registered human login identities.
    List(PersonListArgs),
    /// Create or update a local human login identity.
    Login(PersonLoginArgs),
    /// Provision the first site administrator offline using the configured database.
    Bootstrap {
        #[arg(long)]
        issuer: String,
        #[arg(long)]
        subject: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        display_name: Option<String>,
        #[arg(long)]
        config: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Manage site administrators.
    Admin(PersonAdminArgs),
    /// Archive a human identity (hides from active list and revokes admin).
    Archive {
        /// Account handle or address to archive.
        user: String,
        #[command(flatten)]
        common: PersonCommonArgs,
    },
    /// Restore an archived human identity (admin stays false).
    Unarchive {
        /// Account handle or address to unarchive.
        user: String,
        #[command(flatten)]
        common: PersonCommonArgs,
    },
    /// Permanently retire a human identity.
    Delete {
        /// Account handle or address to delete.
        user: String,
        #[command(flatten)]
        common: PersonCommonArgs,
    },
}

pub async fn run_person_command(
    cmd: PersonCommand,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    let (common, action) = match cmd {
        PersonCommand::Bootstrap {
            issuer,
            subject,
            name,
            display_name,
            config,
            json,
        } => {
            let (site_id, database) =
                Settings::load_from_path(config.as_deref())?.site_database()?;
            let input = Login {
                issuer,
                subject,
                display_name: display_name.unwrap_or_else(|| name.clone()),
                name,
                admin: true,
            };
            let result = people::bootstrap(&database, &site_id, input).await?;
            return print_change(writer, json, &result);
        }
        PersonCommand::List(args) => return run_list(args, writer).await,
        PersonCommand::Admin(args) => return run_admin(args, writer).await,
        PersonCommand::Login(args) => {
            let input = login_input(&args, reader, writer)?;
            (args.common, PersonUpdate::Login(input))
        }
        PersonCommand::Archive { user, common } => (common, PersonUpdate::Archive { user }),
        PersonCommand::Unarchive { user, common } => (common, PersonUpdate::Unarchive { user }),
        PersonCommand::Delete { user, common } => (common, PersonUpdate::Delete { user }),
    };
    let result = common
        .console
        .connect()?
        .request("persons", Some(serde_json::to_value(action)?))
        .await?;
    print_change(writer, common.json, &result)
}

fn print_change(writer: &mut dyn Write, json: bool, result: &PersonChange) -> Result<()> {
    if json {
        writeln!(writer, "{}", serde_json::to_string_pretty(result)?)?;
        return Ok(());
    }
    match result {
        PersonChange::Login {
            created, account, ..
        } => {
            let action = if *created { "Created" } else { "Updated" };
            writeln!(
                writer,
                "{action} user '{}' <{}> (admin={})",
                account.display_name, account.address, account.is_admin
            )?;
        }
        PersonChange::Admin { site_id, admins } => {
            writeln!(
                writer,
                "Updated site administrators for '{site_id}' ({} active)",
                admins.len()
            )?;
            for addr in admins {
                writeln!(writer, "  - {addr}")?;
            }
        }
        PersonChange::Archive {
            address,
            archived: true,
            ..
        } => {
            writeln!(writer, "Archived user '{address}' (admin revoked).")?;
        }
        PersonChange::Archive {
            address,
            archived: false,
            ..
        } => {
            writeln!(
                writer,
                "Restored user '{address}' without granting site admin access."
            )?;
        }
        PersonChange::Delete { address, .. } => {
            writeln!(writer, "Deleted (retired) user '{address}'.")?;
        }
    }
    Ok(())
}

async fn run_list(args: PersonListArgs, writer: &mut dyn Write) -> Result<()> {
    let PersonList { site_id, users } = args
        .common
        .console
        .connect()?
        .request(&format!("persons?all={}", args.all), None)
        .await?;
    if args.common.json {
        writeln!(writer, "{}", serde_json::to_string_pretty(&users)?)?;
        return Ok(());
    }
    if users.is_empty() {
        writeln!(writer, "No users found for site '{site_id}'.")?;
    }
    for user in users {
        let name = user.name;
        let RegisteredAdminCandidate {
            display_name: display,
            address,
            issuer,
            subject,
            is_admin,
            ..
        } = user.account;
        let state = if user.retired {
            "deleted"
        } else if user.archived {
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

fn login_input(
    args: &PersonLoginArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<Login> {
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

    Ok(Login {
        issuer,
        subject,
        name: local_name,
        display_name,
        admin: grant_admin,
    })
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
    let console = args.common.console.connect()?;
    let PersonList { site_id, users } = console.request("persons", None).await?;
    let candidates: Vec<_> = users.into_iter().map(|user| user.account).collect();
    if candidates.is_empty() {
        bail!(
            "No registered users found for site '{site_id}'. Provision a user with `chobits person login` or log into Studio once."
        );
    }
    let has_delta = !args.grant.is_empty() || !args.revoke.is_empty();
    if args.non_interactive && !has_delta && !args.clear && args.users.is_empty() {
        bail!("Specify accounts, --grant, --revoke or --clear in non-interactive mode");
    }
    let previous: HashSet<_> = candidates
        .iter()
        .filter(|c| c.is_admin)
        .map(|c| c.id.clone())
        .collect();
    let selected_ids: HashSet<String> = if has_delta {
        let mut chosen = previous.clone();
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
    } else if !args.users.is_empty() {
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

    let action = PersonUpdate::Admin {
        previous,
        selected: selected_ids,
    };
    let result = console
        .request("persons", Some(serde_json::to_value(action)?))
        .await?;
    print_change(writer, args.common.json, &result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::io::Cursor;

    #[test]
    fn person_parser_supports_all_subcommands() {
        use crate::cli::{CliCommand, parse_args};
        use std::ffi::OsString;
        let parse = |args: &[&str]| {
            let mut full = vec![OsString::from("chobits"), OsString::from("person")];
            full.extend(args.iter().map(OsString::from));
            parse_args(full)
        };
        assert!(matches!(
            parse(&["list", "--all", "--json"]).unwrap(),
            CliCommand::Person(PersonCommand::List(PersonListArgs { all: true, .. }))
        ));
        assert!(matches!(
            parse(&[
                "login",
                "--issuer=https://id.example.org",
                "--subject=sub-1",
                "--name=alice",
                "--admin",
                "--non-interactive",
            ])
            .unwrap(),
            CliCommand::Person(PersonCommand::Login(PersonLoginArgs {
                admin: true,
                non_interactive: true,
                ..
            }))
        ));
        assert!(matches!(
            parse(&["admin", "--grant", "alice", "--revoke=bob"]).unwrap(),
            CliCommand::Person(PersonCommand::Admin(PersonAdminArgs { .. }))
        ));
        assert!(parse(&["admin", "alice", "--grant", "bob"]).is_err());
        assert!(parse(&["admin", "--clear", "--grant", "bob"]).is_err());
        assert!(matches!(
            parse(&["archive", "alice"]).unwrap(),
            CliCommand::Person(PersonCommand::Archive { .. })
        ));
        assert!(matches!(
            parse(&["unarchive", "alice"]).unwrap(),
            CliCommand::Person(PersonCommand::Unarchive { .. })
        ));
        assert!(matches!(
            parse(&["delete", "alice"]).unwrap(),
            CliCommand::Person(PersonCommand::Delete { .. })
        ));
    }

    #[tokio::test]
    async fn bootstrap_is_explicit_and_refuses_a_second_admin() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config.json");
        std::fs::write(
            &config,
            serde_json::json!({
                "paths": {"state_dir": dir.path(), "runtime_dir": dir.path()},
                "site": {"id": "team.example.org", "worker_api": {"token_file": dir.path().join("unavailable-token")}}
            })
            .to_string(),
        )
        .unwrap();
        let mut input = Cursor::new(Vec::new());
        let mut output = Vec::new();
        let database = dir.path().join("site.db");
        let command = PersonCommand::List(PersonListArgs {
            all: false,
            common: PersonCommonArgs {
                console: ConsoleArgs {
                    config: Some(config.clone()),
                    admin_socket: Some(dir.path().join("missing.sock")),
                },
                json: true,
            },
        });
        assert!(
            run_person_command(command, &mut input, &mut output)
                .await
                .is_err()
        );
        assert!(!database.exists());
        let bootstrap = |name: &str| PersonCommand::Bootstrap {
            config: Some(config.clone()),
            issuer: "https://id.example.org".into(),
            subject: name.into(),
            name: name.into(),
            display_name: None,
            json: true,
        };
        run_person_command(bootstrap("alice"), &mut input, &mut output)
            .await
            .unwrap();
        let result: Value = serde_json::from_slice(&output).unwrap();
        assert_eq!(result["is_admin"], true);
        let err = run_person_command(bootstrap("bob"), &mut input, &mut output)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already has an administrator"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn person_login_list_admin_archive_unarchive_delete_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        use crate::federation::{FederationEngine, SiteConfig, http::admin_console_routes};
        let path = dir.path().join("admin.sock");
        let listener = tokio::net::UnixListener::bind(&path).unwrap();
        let engine = FederationEngine::open(
            SiteConfig::builder()
                .site_id("team.example.org")
                .endpoint("https://team.example.org")
                .database_url(":memory:")
                .worker_token(Some("test-worker-token".into()))
                .build(),
        )
        .await
        .unwrap();
        tokio::spawn(async move {
            axum::serve(listener, admin_console_routes(engine))
                .await
                .unwrap()
        });
        let common = PersonCommonArgs {
            console: ConsoleArgs {
                admin_socket: Some(path),
                config: None,
            },
            json: true,
        };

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
