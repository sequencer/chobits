//! `chobits config`: schema-driven inspection, mutation, documentation, and validation
//! for canonical Chobits JSON configuration files.

use super::{load_raw_settings_for_edit, write_config_document};
use crate::config::resolve_configure_defaults;
use anyhow::{Context, Result, bail};
use chobits_config::{
    ConfigDocument, ConfigOp, apply_mutations, describe_keys, get_value, parse_document,
    parse_expr,
};
use clap::{Args, Subcommand};
use serde_json::Value;
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Subcommand)]
pub enum ConfigCommand {
    /// Read the full configuration or a single dotted key path.
    Get(ConfigGetArgs),
    /// Set one or more keys (`key=val`, `+list.key=item`, `-list.key=item`, or `<key> <val>`).
    Set(ConfigSetArgs),
    /// Unset one or more dotted key paths (pruning empty parent objects).
    Unset(ConfigUnsetArgs),
    /// Show supported configuration keys, types, nullability, and doc comments from the schema.
    Describe(ConfigDescribeArgs),
    /// Validate a configuration file against the typed schema and cross-field rules.
    Validate(ConfigValidateArgs),
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigGetArgs {
    /// Optional dotted key path to read (omit to print the full document).
    pub key: Option<String>,
    /// Target JSON config file path.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Use system paths (/etc/chobits/config.json).
    #[arg(long)]
    pub system: bool,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigSetArgs {
    /// Assignment expression(s): `key=val`, `+list.key=item`, `-list.key=item`, or `<key> <val>`.
    #[arg(required = true, allow_hyphen_values = true)]
    pub exprs: Vec<String>,
    /// Target JSON config file path.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Use system paths (/etc/chobits/config.json).
    #[arg(long)]
    pub system: bool,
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
    /// Target JSON config file path.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Use system paths (/etc/chobits/config.json).
    #[arg(long)]
    pub system: bool,
    /// Print the resulting config document to stdout.
    #[arg(long)]
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigDescribeArgs {
    /// Optional key prefix filter (e.g. `site.studio` or `worker.harnesses`).
    pub prefix: Option<String>,
    /// Format output as JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Args)]
pub struct ConfigValidateArgs {
    /// Target JSON config file path.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Use system paths (/etc/chobits/config.json).
    #[arg(long)]
    pub system: bool,
}

pub(crate) fn resolve_config_target(config: Option<&Path>, system: bool) -> Result<PathBuf> {
    Ok(resolve_configure_defaults(config, system).config_path)
}

pub(crate) fn load_document_for_edit(path: &Path) -> Result<Option<ConfigDocument>> {
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("Reading existing config {}", path.display()))?;
    let doc = parse_document(&raw)
        .with_context(|| format!("Parsing existing config {}", path.display()))?;
    Ok(Some(doc))
}

fn parse_set_ops(exprs: &[String]) -> Result<Vec<ConfigOp>> {
    if exprs.len() == 2 && !exprs[0].contains('=') && !exprs[1].contains('=') {
        let raw_key = exprs[0].trim();
        let value = exprs[1].clone();
        if let Some(rest) = raw_key.strip_prefix('+') {
            return Ok(vec![ConfigOp::ListAdd {
                key: rest.trim().to_owned(),
                value,
            }]);
        }
        if let Some(rest) = raw_key.strip_prefix('-') {
            return Ok(vec![ConfigOp::ListRemove {
                key: rest.trim().to_owned(),
                value,
            }]);
        }
        return Ok(vec![ConfigOp::Set {
            key: raw_key.to_owned(),
            value,
            raw_json: false,
        }]);
    }
    exprs.iter().map(|expr| parse_expr(expr)).collect()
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

pub fn run_config_command(cmd: ConfigCommand, writer: &mut dyn Write) -> Result<()> {
    match cmd {
        ConfigCommand::Get(args) => {
            let path = resolve_config_target(args.config.as_deref(), args.system)?;
            let Some(doc) = load_document_for_edit(&path)? else {
                bail!("Configuration file {} not found.", path.display());
            };
            let val = get_value(&doc, args.key.as_deref())?;
            writeln!(writer, "{}", format_scalar_or_json(&val, args.json)?)?;
            Ok(())
        }
        ConfigCommand::Set(args) => {
            let path = resolve_config_target(args.config.as_deref(), args.system)?;
            let doc = load_document_for_edit(&path)?.unwrap_or_default();
            let ops = parse_set_ops(&args.exprs)?;
            let updated = apply_mutations(&doc, &ops)?;
            let formatted = write_config_document(&path, &updated)?;
            if args.print || args.json {
                write!(writer, "{formatted}")?;
            } else {
                writeln!(writer, "Updated configuration in {}", path.display())?;
            }
            Ok(())
        }
        ConfigCommand::Unset(args) => {
            let path = resolve_config_target(args.config.as_deref(), args.system)?;
            let Some(doc) = load_document_for_edit(&path)? else {
                bail!("Configuration file {} not found.", path.display());
            };
            let ops: Vec<ConfigOp> = args
                .keys
                .into_iter()
                .map(|key| ConfigOp::Unset { key })
                .collect();
            let updated = apply_mutations(&doc, &ops)?;
            let formatted = write_config_document(&path, &updated)?;
            if args.print {
                write!(writer, "{formatted}")?;
            } else {
                writeln!(writer, "Updated configuration in {}", path.display())?;
            }
            Ok(())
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
        ConfigCommand::Validate(args) => {
            let path = resolve_config_target(args.config.as_deref(), args.system)?;
            if !path.is_file() {
                bail!("Configuration file {} not found.", path.display());
            }
            let _ = load_document_for_edit(&path)?;
            let _ = load_raw_settings_for_edit(&path)?;
            writeln!(writer, "Configuration {} is valid.", path.display())?;
            Ok(())
        }
    }
}
