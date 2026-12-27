//! Inspect and edit canonical configuration without requiring a ready-to-run site.

mod init;

use crate::config::resolve_config_defaults;
use anyhow::{Context, Result, bail};
use chobits_config::{
    ConfigDocument, ConfigOp, apply_mutations, describe_keys, get_value, parse_for_edit,
};
use clap::{Args, Subcommand};
pub use init::ConfigInitArgs;
use serde_json::Value;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Args)]
pub struct ConfigArgs {
    /// Target JSON file. Overrides CHOBITS_CONFIG_FILE and the default path.
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[command(subcommand)]
    pub command: ConfigCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigCommand {
    /// Create or update the site's settings interactively.
    Init(ConfigInitArgs),
    /// Read the full configuration or a single dotted key path.
    Get(ConfigGetArgs),
    /// Set KEY VALUE or one or more KEY=VALUE assignments.
    Set(ConfigSetArgs),
    /// Append a value to a list if absent.
    Append(ConfigListArgs),
    /// Remove a value from a list.
    Remove(ConfigListArgs),
    /// Unset one or more dotted key paths (pruning empty parent objects).
    Unset(ConfigUnsetArgs),
    /// Show supported configuration keys, types, nullability, and doc comments from the schema.
    Describe(ConfigDescribeArgs),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigGetArgs {
    /// Optional dotted key path to read (omit to print the full document).
    pub key: Option<String>,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigSetArgs {
    /// KEY VALUE or KEY=VALUE [KEY=VALUE ...].
    #[arg(required = true, value_name = "ASSIGNMENT")]
    pub exprs: Vec<String>,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
    /// Print the resulting config document to stdout.
    #[arg(long)]
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigUnsetArgs {
    /// Dotted key path(s) to remove.
    #[arg(required = true)]
    pub keys: Vec<String>,
    /// Print the resulting config document to stdout.
    #[arg(long)]
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigDescribeArgs {
    /// Optional key prefix filter (e.g. `site.auth_gateway` or `worker.harnesses`).
    pub prefix: Option<String>,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigListArgs {
    /// Dotted key path of a list.
    pub key: String,
    /// One list item (JSON for objects).
    pub value: String,
    /// Print the resulting config document to stdout.
    #[arg(long, alias = "json")]
    pub print: bool,
}

fn load_document_for_edit(path: &Path) -> Result<Option<ConfigDocument>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Reading existing config {}", path.display()))?;
    let doc = parse_for_edit(&raw)
        .with_context(|| format!("Parsing existing config {}", path.display()))?;
    Ok(Some(doc))
}

/// Persist a structurally checked document atomically, including partial configurations.
fn write_config_document(path: &Path, document: &ConfigDocument) -> Result<String> {
    let formatted = serde_json::to_string_pretty(document)? + "\n";
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating directory {}", parent.display()))?;
    }
    anyhow::ensure!(
        !path.is_symlink(),
        "Refusing to replace configuration symlink {}. Edit its source instead.",
        path.display()
    );
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(formatted.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(path)
        .with_context(|| format!("Writing configuration to {}", path.display()))?;
    Ok(formatted)
}

fn parse_set_ops(exprs: &[String]) -> Result<Vec<ConfigOp>> {
    if let [key, value] = exprs
        && !key.contains('=')
    {
        return Ok(vec![ConfigOp::Set {
            key: key.clone(),
            value: value.clone(),
        }]);
    }
    exprs
        .iter()
        .map(|expr| {
            let (key, value) = expr
                .split_once('=')
                .context("Expected KEY VALUE or KEY=VALUE [KEY=VALUE ...]")?;
            Ok(ConfigOp::Set {
                key: key.to_owned(),
                value: value.to_owned(),
            })
        })
        .collect()
}

fn edit_document(path: &Path, ops: &[ConfigOp], print: bool, writer: &mut dyn Write) -> Result<()> {
    let doc = match load_document_for_edit(path)? {
        Some(doc) => doc,
        None if matches!(
            ops.first(),
            Some(ConfigOp::Set { .. } | ConfigOp::ListAdd { .. })
        ) =>
        {
            ConfigDocument::default()
        }
        None => bail!("Configuration file {} not found.", path.display()),
    };
    let updated = apply_mutations(&doc, ops)?;
    let formatted = write_config_document(path, &updated)?;
    if print {
        write!(writer, "{formatted}")?;
    } else {
        writeln!(writer, "Updated configuration in {}", path.display())?;
    }
    Ok(())
}

fn format_scalar_or_json(val: &Value, force_json: bool) -> Result<String> {
    if force_json {
        return Ok(serde_json::to_string_pretty(val)?);
    }
    match val {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Null => Ok("null".to_owned()),
        other => Ok(serde_json::to_string_pretty(other)?),
    }
}

pub fn run_config_command(
    args: ConfigArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    let defaults = resolve_config_defaults(args.config.as_deref());
    let path = &defaults.config_path;
    match args.command {
        ConfigCommand::Init(args) => init::run_init(args, defaults, reader, writer),
        ConfigCommand::Get(args) => {
            let Some(doc) = load_document_for_edit(path)? else {
                bail!("Configuration file {} not found.", path.display());
            };
            let val = get_value(&doc, args.key.as_deref())?;
            writeln!(writer, "{}", format_scalar_or_json(&val, args.json)?)?;
            Ok(())
        }
        ConfigCommand::Set(args) => edit_document(
            path,
            &parse_set_ops(&args.exprs)?,
            args.print || args.json,
            writer,
        ),
        ConfigCommand::Append(args) => edit_document(
            path,
            &[ConfigOp::ListAdd {
                key: args.key,
                value: args.value,
            }],
            args.print,
            writer,
        ),
        ConfigCommand::Remove(args) => edit_document(
            path,
            &[ConfigOp::ListRemove {
                key: args.key,
                value: args.value,
            }],
            args.print,
            writer,
        ),
        ConfigCommand::Unset(args) => {
            let ops: Vec<_> = args
                .keys
                .into_iter()
                .map(|key| ConfigOp::Unset { key })
                .collect();
            edit_document(path, &ops, args.print, writer)
        }
        ConfigCommand::Describe(args) => {
            let docs = describe_keys(args.prefix.as_deref());
            if args.json {
                writeln!(writer, "{}", serde_json::to_string_pretty(&docs)?)?;
                return Ok(());
            }
            if docs.is_empty() {
                writeln!(writer, "No configuration keys matched.")?;
                return Ok(());
            }
            for entry in docs {
                let null_note = if entry.nullable { ", nullable" } else { "" };
                writeln!(
                    writer,
                    "{} ({}{})\n  {}",
                    entry.key, entry.kind, null_note, entry.description
                )?;
            }
            Ok(())
        }
    }
}
