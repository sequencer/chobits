//! `chobits harness`: manage supervised harness entries and per-harness
//! defaults on the server (`worker.harnesses.<name>`).

use super::{
    CliCommand, flag_matches, load_raw_settings_for_edit, non_empty, prompt_bool, prompt_value,
    push_csv_values, runtime_wrapper_dirs, take_flag_value, write_validated_settings,
};
use crate::config::{
    DefaultAgentPolicySpec, ManagedWorkerSpec, Settings, resolve_configure_defaults,
};
use crate::federation::types::normalize_permission;
use crate::supervisor::find_executable;
use anyhow::{Result, bail};
use serde_json::json;
use std::io::{BufRead, Write};
use std::path::PathBuf;

const KNOWN_HARNESSES: &[(&str, &str, &str)] = &[
    ("codex", "codex-chan", "codex"),
    ("omp", "omp-chan", "omp"),
    ("agy", "agy-chan", "agy"),
    ("claude", "claude-chan", "claude"),
];

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HarnessSetupArgs {
    pub config: Option<PathBuf>,
    pub system: bool,
    pub non_interactive: bool,
    pub print: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HarnessUpsertArgs {
    pub harness: String,
    pub config: Option<PathBuf>,
    pub system: bool,
    pub print: bool,
    pub name: Option<String>,
    pub wrapper: Option<String>,
    pub bin: Option<String>,
    pub permission: Option<String>,
    pub enabled: Option<bool>,
    pub env_set: Vec<(String, String)>,
    pub env_unset: Vec<String>,
    pub policy_access_mode: Option<String>,
    pub policy_allow: Option<Vec<String>>,
    pub policy_hold: Option<Vec<String>>,
    pub policy_approvers: Option<Vec<String>>,
    pub policy_sharable: Option<bool>,
    pub policy_unmatched_action: Option<String>,
    // Per-harness defaults under worker.{codex,agy,omp,claude}.*
    pub default_bin: Option<String>,
    pub default_permission: Option<String>,
    pub codex_sandbox: Option<String>,
    pub codex_approval_policy: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HarnessCommand {
    List {
        config: Option<PathBuf>,
        system: bool,
        json: bool,
    },
    Setup(HarnessSetupArgs),
    Add(HarnessUpsertArgs),
    Set(HarnessUpsertArgs),
    Remove {
        harness: String,
        config: Option<PathBuf>,
        system: bool,
        print: bool,
    },
    Enable {
        harness: String,
        config: Option<PathBuf>,
        system: bool,
        print: bool,
    },
    Disable {
        harness: String,
        config: Option<PathBuf>,
        system: bool,
        print: bool,
    },
}

fn parse_env_pair(raw: &str) -> Result<(String, String)> {
    let Some((k, v)) = raw.split_once('=') else {
        bail!("Invalid --env value '{raw}'; expected KEY=VALUE");
    };
    let key = k.trim();
    if key.is_empty() {
        bail!("Invalid --env value '{raw}'; key must not be empty");
    }
    Ok((key.to_owned(), v.to_owned()))
}

fn parse_upsert(
    harness_opt: Option<String>,
    items: &[String],
    sub: &str,
) -> Result<HarnessUpsertArgs> {
    let mut args = HarnessUpsertArgs {
        harness: harness_opt.unwrap_or_default(),
        ..HarnessUpsertArgs::default()
    };
    let mut positionals = Vec::new();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "--system" => args.system = true,
            "--print" => args.print = true,
            "--enabled" => args.enabled = Some(true),
            "--disabled" => args.enabled = Some(false),
            "--policy-sharable" => args.policy_sharable = Some(true),
            "--no-policy-sharable" => args.policy_sharable = Some(false),
            _ if arg.starts_with("--") => {
                let Some((flag, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                match flag.as_str() {
                    "--config" => args.config = Some(PathBuf::from(val)),
                    "--name" => args.name = Some(val),
                    "--adapter-binary" | "--wrapper" => args.wrapper = Some(val),
                    "--cli-binary" | "--bin" => args.bin = Some(val),
                    "--permission" => args.permission = Some(val),
                    "--env" => args.env_set.push(parse_env_pair(&val)?),
                    "--unset-env" => args.env_unset.push(val),
                    "--policy-access-mode" => args.policy_access_mode = Some(val),
                    "--policy-allow" => push_csv_values(&mut args.policy_allow, &val),
                    "--policy-hold" => push_csv_values(&mut args.policy_hold, &val),
                    "--policy-approver" => push_csv_values(&mut args.policy_approvers, &val),
                    "--policy-unmatched-action" => args.policy_unmatched_action = Some(val),
                    "--default-bin" => args.default_bin = Some(val),
                    "--default-permission" => args.default_permission = Some(val),
                    "--codex-sandbox" => args.codex_sandbox = Some(val),
                    "--codex-approval-policy" => args.codex_approval_policy = Some(val),
                    other => bail!("Unknown option '{other}' for `chobits harness {sub}`."),
                }
            }
            pos => positionals.push(pos.to_owned()),
        }
        idx += 1;
    }
    if args.harness.is_empty() {
        if positionals.len() != 1 {
            bail!("Usage: chobits harness {sub} <HARNESS> [OPTIONS]");
        }
        args.harness = positionals.remove(0);
    } else if !positionals.is_empty() {
        bail!("Unexpected extra arguments for `chobits harness {sub}`: {positionals:?}");
    }
    let clean = args.harness.trim().to_ascii_lowercase();
    if clean.is_empty() {
        bail!("Harness name must not be empty");
    }
    args.harness = clean;
    Ok(args)
}

pub(crate) fn parse_harness(items: &[String]) -> Result<CliCommand> {
    let Some(first) = items.first() else {
        return Ok(CliCommand::Harness(HarnessCommand::Setup(
            HarnessSetupArgs::default(),
        )));
    };
    if matches!(first.as_str(), "-h" | "--help" | "help") {
        return Ok(CliCommand::Help);
    }
    if first.starts_with('-') {
        return parse_setup(items);
    }
    match first.as_str() {
        "list" => {
            let mut config = None;
            let mut system = false;
            let mut json = false;
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--system" => system = true,
                    "--json" => json = true,
                    _ if flag_matches(arg, "--config") => {
                        let Some((_, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        config = Some(PathBuf::from(val));
                    }
                    other => bail!("Unknown option '{other}' for `chobits harness list`."),
                }
                idx += 1;
            }
            Ok(CliCommand::Harness(HarnessCommand::List {
                config,
                system,
                json,
            }))
        }
        "setup" => parse_setup(&items[1..]),
        "add" => {
            if items[1..].iter().any(|a| a == "-h" || a == "--help") {
                return Ok(CliCommand::Help);
            }
            Ok(CliCommand::Harness(HarnessCommand::Add(parse_upsert(
                None,
                &items[1..],
                "add",
            )?)))
        }
        "set" => {
            if items[1..].iter().any(|a| a == "-h" || a == "--help") {
                return Ok(CliCommand::Help);
            }
            Ok(CliCommand::Harness(HarnessCommand::Set(parse_upsert(
                None,
                &items[1..],
                "set",
            )?)))
        }
        "remove" | "enable" | "disable" => {
            let sub = first.as_str();
            let mut config = None;
            let mut system = false;
            let mut print = false;
            let mut positionals = Vec::new();
            let mut idx = 1usize;
            while idx < items.len() {
                let arg = &items[idx];
                match arg.as_str() {
                    "-h" | "--help" => return Ok(CliCommand::Help),
                    "--system" => system = true,
                    "--print" => print = true,
                    _ if flag_matches(arg, "--config") => {
                        let Some((_, val)) = take_flag_value(arg, items, &mut idx)? else {
                            unreachable!();
                        };
                        config = Some(PathBuf::from(val));
                    }
                    other if other.starts_with('-') => {
                        bail!("Unknown option '{other}' for `chobits harness {sub}`.");
                    }
                    pos => positionals.push(pos.to_owned()),
                }
                idx += 1;
            }
            if positionals.len() != 1 {
                bail!(
                    "Usage: chobits harness {sub} <HARNESS> [--config <PATH>] [--system] [--print]"
                );
            }
            let harness = positionals.remove(0).trim().to_ascii_lowercase();
            Ok(CliCommand::Harness(match sub {
                "remove" => HarnessCommand::Remove {
                    harness,
                    config,
                    system,
                    print,
                },
                "enable" => HarnessCommand::Enable {
                    harness,
                    config,
                    system,
                    print,
                },
                "disable" => HarnessCommand::Disable {
                    harness,
                    config,
                    system,
                    print,
                },
                _ => unreachable!(),
            }))
        }
        other => bail!(
            "Unknown `chobits harness` subcommand '{other}'. Expected `list`, `setup`, `add`, `set`, `remove`, `enable`, or `disable`."
        ),
    }
}

fn parse_setup(items: &[String]) -> Result<CliCommand> {
    let mut args = HarnessSetupArgs::default();
    let mut idx = 0usize;
    while idx < items.len() {
        let arg = &items[idx];
        match arg.as_str() {
            "-h" | "--help" => return Ok(CliCommand::Help),
            "--system" => args.system = true,
            "--non-interactive" => args.non_interactive = true,
            "--print" => args.print = true,
            _ if flag_matches(arg, "--config") => {
                let Some((_, val)) = take_flag_value(arg, items, &mut idx)? else {
                    unreachable!();
                };
                args.config = Some(PathBuf::from(val));
            }
            other => bail!("Unknown option '{other}' for `chobits harness setup`."),
        }
        idx += 1;
    }
    Ok(CliCommand::Harness(HarnessCommand::Setup(args)))
}

fn effective_harness(entry: &ManagedWorkerSpec) -> String {
    entry
        .harness
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| entry.name.trim())
        .to_ascii_lowercase()
}

fn load_config_for_mutation(
    config: Option<&std::path::Path>,
    system: bool,
) -> Result<(PathBuf, Settings)> {
    let defaults = resolve_configure_defaults(config, system);
    let path = defaults.config_path;
    let Some(settings) = load_raw_settings_for_edit(&path)? else {
        bail!(
            "Configuration file {} not found. Run `chobits configure --site-id <DOMAIN>` first.",
            path.display()
        );
    };
    if settings
        .site
        .id
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .is_empty()
    {
        bail!(
            "Configuration file {} is missing `site.id`. Run `chobits configure --site-id <DOMAIN>` first.",
            path.display()
        );
    }
    Ok((path, settings))
}

fn validate_opt_permission(flag: &str, raw: &str) -> Result<Option<String>> {
    match non_empty(Some(raw.to_owned())) {
        Some(p) => Ok(normalize_permission(&p)
            .map_err(|e| anyhow::anyhow!("Invalid {flag}: {e}"))?
            .map(str::to_owned)),
        None => Ok(None),
    }
}

fn apply_per_harness_defaults(settings: &mut Settings, args: &HarnessUpsertArgs) -> Result<()> {
    let h = args.harness.as_str();
    let is_codex = h == "codex" || h.starts_with("codex-");
    let is_agy = h == "agy" || h.starts_with("agy-");
    let is_omp = h == "omp" || h.starts_with("omp-") || h == "oh-my-pi";
    let is_claude = h == "claude" || h.starts_with("claude-");

    let binary = match h {
        "codex" | "agy" | "omp" | "claude" => args.bin.as_ref().or(args.default_bin.as_ref()),
        _ => args.default_bin.as_ref(),
    };
    if let Some(b) = binary {
        let val = non_empty(Some(b.clone()));
        if is_codex {
            settings.worker.codex.binary = val;
        } else if is_agy {
            settings.worker.agy.binary = val;
        } else if is_omp {
            settings.worker.omp.binary = val;
        } else if is_claude {
            settings.worker.claude.binary = val;
        } else {
            bail!("--default-bin is only supported for codex, agy, omp, and claude harnesses");
        }
    }
    if let Some(ref p) = args.default_permission {
        let val = validate_opt_permission("--default-permission", p)?;
        if is_agy {
            settings.worker.agy.permission = val;
        } else if is_omp {
            settings.worker.omp.permission = val;
        } else if is_claude {
            settings.worker.claude.permission = val;
        } else {
            bail!("--default-permission is only supported for agy, omp, and claude harnesses");
        }
    }
    if let Some(ref s) = args.codex_sandbox {
        if !is_codex {
            bail!("--codex-sandbox is only valid for the codex harness");
        }
        settings.worker.codex.sandbox = non_empty(Some(s.clone()));
    }
    if let Some(ref a) = args.codex_approval_policy {
        if !is_codex {
            bail!("--codex-approval-policy is only valid for the codex harness");
        }
        settings.worker.codex.approval_policy = non_empty(Some(a.clone()));
    }
    Ok(())
}

fn apply_upsert(settings: &mut Settings, args: &HarnessUpsertArgs, is_add: bool) -> Result<()> {
    let entries = settings.site.workers.entries.get_or_insert_with(Vec::new);
    let existing_idx = entries
        .iter()
        .position(|e| effective_harness(e) == args.harness);

    if is_add && existing_idx.is_some() {
        bail!(
            "Harness '{}' is already configured. Use `chobits harness set {}` to update it.",
            args.harness,
            args.harness
        );
    }

    let mut entry = match existing_idx {
        Some(idx) => entries.remove(idx),
        None => ManagedWorkerSpec {
            name: args.harness.clone(),
            wrapper: Some(format!("{}-chan", args.harness)),
            harness: Some(args.harness.clone()),
            enabled: Some(true),
            ..ManagedWorkerSpec::default()
        },
    };

    if let Some(ref n) = args.name {
        let clean = n.trim();
        if clean.is_empty() {
            bail!("--name must not be empty");
        }
        entry.name = clean.to_owned();
    }
    if let Some(ref w) = args.wrapper {
        entry.wrapper = non_empty(Some(w.clone()));
    }
    if args.bin.is_some() && args.default_bin.is_some() && args.bin != args.default_bin {
        bail!("--bin and --default-bin refer to the same cli_binary");
    }
    if let Some(b) = args.bin.as_ref().or(args.default_bin.as_ref()) {
        entry.harness_bin = non_empty(Some(b.clone()));
    }
    if let Some(ref p) = args.permission {
        entry.permission = validate_opt_permission("--permission", p)?;
    }
    if let Some(en) = args.enabled {
        entry.enabled = Some(en);
    }
    for (k, v) in &args.env_set {
        entry.env.insert(k.clone(), v.clone());
    }
    for k in &args.env_unset {
        entry.env.remove(k);
    }

    let has_policy_change = args.policy_access_mode.is_some()
        || args.policy_allow.is_some()
        || args.policy_hold.is_some()
        || args.policy_approvers.is_some()
        || args.policy_sharable.is_some()
        || args.policy_unmatched_action.is_some();
    if has_policy_change {
        let mut policy = entry
            .default_agent_policy
            .take()
            .unwrap_or_else(DefaultAgentPolicySpec::default);
        if let Some(ref m) = args.policy_access_mode {
            policy.access_mode = non_empty(Some(m.clone()));
        }
        if let Some(ref list) = args.policy_allow {
            policy.allow = list.clone();
        }
        if let Some(ref list) = args.policy_hold {
            policy.hold = list.clone();
        }
        if let Some(ref list) = args.policy_approvers {
            policy.approvers = list.clone();
        }
        if let Some(s) = args.policy_sharable {
            policy.sharable = Some(s);
        }
        if let Some(ref act) = args.policy_unmatched_action {
            policy.unmatched_action = non_empty(Some(act.clone()));
        }
        entry.default_agent_policy = Some(policy);
    }

    let insert_at = existing_idx.unwrap_or(entries.len());
    entries.insert(insert_at, entry);

    apply_per_harness_defaults(settings, args)?;
    Ok(())
}

pub fn run_harness_command(
    cmd: HarnessCommand,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    match cmd {
        HarnessCommand::List {
            config,
            system,
            json,
        } => run_list(config.as_deref(), system, json, writer),
        HarnessCommand::Setup(args) => run_setup(args, reader, writer),
        HarnessCommand::Add(args) => {
            let (path, mut settings) =
                load_config_for_mutation(args.config.as_deref(), args.system)?;
            apply_upsert(&mut settings, &args, true)?;
            let formatted = write_validated_settings(&path, &settings, false)?;
            if args.print {
                write!(writer, "{formatted}")?;
            }
            writeln!(
                writer,
                "Added harness '{}' in {}",
                args.harness,
                path.display()
            )?;
            Ok(())
        }
        HarnessCommand::Set(args) => {
            let (path, mut settings) =
                load_config_for_mutation(args.config.as_deref(), args.system)?;
            apply_upsert(&mut settings, &args, false)?;
            let formatted = write_validated_settings(&path, &settings, false)?;
            if args.print {
                write!(writer, "{formatted}")?;
            }
            writeln!(
                writer,
                "Updated harness '{}' in {}",
                args.harness,
                path.display()
            )?;
            Ok(())
        }
        HarnessCommand::Remove {
            harness,
            config,
            system,
            print,
        } => {
            let (path, mut settings) = load_config_for_mutation(config.as_deref(), system)?;
            let entries = settings.site.workers.entries.get_or_insert_with(Vec::new);
            let before = entries.len();
            entries.retain(|e| effective_harness(e) != harness);
            if entries.len() == before {
                bail!(
                    "Harness '{harness}' is not configured in {}",
                    path.display()
                );
            }
            if entries.is_empty() {
                settings.site.workers.entries = None;
            }
            match harness.as_str() {
                "codex" => {
                    settings.worker.codex = Default::default();
                    settings.worker.mcp = Default::default();
                }
                "agy" => settings.worker.agy = Default::default(),
                "omp" => settings.worker.omp = Default::default(),
                "claude" => settings.worker.claude = Default::default(),
                _ => {}
            }
            let formatted = write_validated_settings(&path, &settings, false)?;
            if print {
                write!(writer, "{formatted}")?;
            }
            writeln!(
                writer,
                "Removed harness '{harness}' from {}",
                path.display()
            )?;
            Ok(())
        }
        HarnessCommand::Enable {
            harness,
            config,
            system,
            print,
        } => run_toggle(&harness, true, config.as_deref(), system, print, writer),
        HarnessCommand::Disable {
            harness,
            config,
            system,
            print,
        } => run_toggle(&harness, false, config.as_deref(), system, print, writer),
    }
}

fn run_toggle(
    harness: &str,
    enabled: bool,
    config: Option<&std::path::Path>,
    system: bool,
    print: bool,
    writer: &mut dyn Write,
) -> Result<()> {
    let (path, mut settings) = load_config_for_mutation(config, system)?;
    let entries = settings.site.workers.entries.get_or_insert_with(Vec::new);
    let Some(entry) = entries
        .iter_mut()
        .find(|e| effective_harness(e) == harness || e.name.eq_ignore_ascii_case(harness))
    else {
        bail!(
            "Harness '{harness}' is not configured in {}",
            path.display()
        );
    };
    entry.enabled = Some(enabled);
    let formatted = write_validated_settings(&path, &settings, false)?;
    if print {
        write!(writer, "{formatted}")?;
    }
    writeln!(
        writer,
        "{} harness '{harness}' in {}",
        if enabled { "Enabled" } else { "Disabled" },
        path.display()
    )?;
    Ok(())
}

fn run_list(
    config: Option<&std::path::Path>,
    system: bool,
    as_json: bool,
    writer: &mut dyn Write,
) -> Result<()> {
    let defaults = resolve_configure_defaults(config, system);
    let path = defaults.config_path;
    let settings = load_raw_settings_for_edit(&path)?.unwrap_or_default();
    let extra_dirs = runtime_wrapper_dirs();
    let entries = settings.site.workers.entries.as_deref().unwrap_or(&[]);

    let detected: Vec<serde_json::Value> = KNOWN_HARNESSES
        .iter()
        .map(|(h, wrapper, bin)| {
            let w_path = find_executable(wrapper, &extra_dirs);
            let b_path = find_executable(bin, &[]);
            json!({
                "harness": h,
                "wrapper": wrapper,
                "wrapper_path": w_path.map(|p| p.display().to_string()),
                "bin": bin,
                "bin_path": b_path.map(|p| p.display().to_string()),
            })
        })
        .collect();

    if as_json {
        let out = json!({
            "config_path": path.display().to_string(),
            "entries": entries.iter().map(|e| {
                let w = e.wrapper.as_deref().unwrap_or("");
                let w_found = (!w.is_empty()).then(|| find_executable(w, &extra_dirs)).flatten();
                let b_found = e.harness_bin.as_deref().and_then(|b| find_executable(b, &[]));
                json!({
                    "name": e.name,
                    "harness": effective_harness(e),
                    "wrapper": e.wrapper,
                    "wrapper_found": w_found.is_some(),
                    "harness_bin": e.harness_bin,
                    "bin_found": b_found.is_some(),
                    "permission": e.permission,
                    "enabled": e.enabled.unwrap_or(true),
                    "env": e.env,
                    "default_agent_policy": e.default_agent_policy,
                })
            }).collect::<Vec<_>>(),
            "defaults": {
                "codex": settings.worker.codex,
                "agy": settings.worker.agy,
                "omp": settings.worker.omp,
                "claude": settings.worker.claude,
            },
            "detected": detected,
        });
        writeln!(writer, "{}", serde_json::to_string_pretty(&out)?)?;
        return Ok(());
    }

    writeln!(writer, "Config: {}", path.display())?;
    if entries.is_empty() {
        writeln!(writer, "Configured harnesses: (none)")?;
    } else {
        writeln!(writer, "Configured harnesses:")?;
        for e in entries {
            let state = if e.enabled.unwrap_or(true) {
                "enabled"
            } else {
                "disabled"
            };
            writeln!(
                writer,
                "  - {} (harness={}, wrapper={}, bin={}, permission={}, {state})",
                e.name,
                effective_harness(e),
                e.wrapper.as_deref().unwrap_or("-"),
                e.harness_bin.as_deref().unwrap_or("auto"),
                e.permission.as_deref().unwrap_or("default"),
            )?;
        }
    }
    writeln!(writer, "Detected locally:")?;
    for d in detected {
        writeln!(
            writer,
            "  - {}: wrapper={}, bin={}",
            d["harness"].as_str().unwrap_or(""),
            d["wrapper_path"].as_str().unwrap_or("not found"),
            d["bin_path"].as_str().unwrap_or("not found"),
        )?;
    }
    Ok(())
}

fn run_setup(
    args: HarnessSetupArgs,
    reader: &mut dyn BufRead,
    writer: &mut dyn Write,
) -> Result<()> {
    let (path, mut settings) = load_config_for_mutation(args.config.as_deref(), args.system)?;
    let extra_dirs = runtime_wrapper_dirs();

    writeln!(writer, "Chobits harness setup wizard")?;
    writeln!(writer, "Target config: {}", path.display())?;

    if args.non_interactive {
        let mut added = Vec::new();
        for (h, default_wrapper, default_bin) in KNOWN_HARNESSES {
            let w_found = find_executable(default_wrapper, &extra_dirs);
            let b_found = find_executable(default_bin, &[]);
            let already = settings
                .site
                .workers
                .entries
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|e| effective_harness(e) == *h);
            if !already && w_found.is_some() && b_found.is_some() {
                let upsert = HarnessUpsertArgs {
                    harness: (*h).to_owned(),
                    wrapper: Some((*default_wrapper).to_owned()),
                    bin: b_found.map(|p| p.to_string_lossy().into_owned()),
                    enabled: Some(true),
                    ..HarnessUpsertArgs::default()
                };
                apply_upsert(&mut settings, &upsert, true)?;
                added.push(*h);
            }
        }
        let formatted = write_validated_settings(&path, &settings, false)?;
        if args.print {
            write!(writer, "{formatted}")?;
        }
        writeln!(
            writer,
            "Auto-detected harnesses added: {}",
            if added.is_empty() {
                "(none)".into()
            } else {
                added.join(", ")
            }
        )?;
        return Ok(());
    }

    for (h, default_wrapper, default_bin) in KNOWN_HARNESSES {
        let existing = settings
            .site
            .workers
            .entries
            .as_deref()
            .unwrap_or(&[])
            .iter()
            .find(|e| effective_harness(e) == *h)
            .cloned();
        let w_found = find_executable(default_wrapper, &extra_dirs);
        let b_found = find_executable(default_bin, &[]);
        let default_enable = existing
            .as_ref()
            .map(|e| e.enabled.unwrap_or(true))
            .unwrap_or(w_found.is_some() && b_found.is_some());

        writeln!(
            writer,
            "\n[{h}] detected: {default_wrapper}={}, {default_bin}={}",
            w_found
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".into()),
            b_found
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "not found".into()),
        )?;

        if !prompt_bool(
            reader,
            writer,
            &format!("Enable '{h}' harness?"),
            default_enable,
        )? {
            if let Some(entries) = settings.site.workers.entries.as_mut()
                && let Some(e) = entries.iter_mut().find(|e| effective_harness(e) == *h)
            {
                e.enabled = Some(false);
            }
            continue;
        }

        let w_def = existing
            .as_ref()
            .and_then(|e| e.wrapper.clone())
            .unwrap_or_else(|| (*default_wrapper).to_owned());
        let wrapper = prompt_value(
            reader,
            writer,
            &format!("{h} wrapper path or command"),
            &w_def,
        )?;

        let b_def = existing
            .as_ref()
            .and_then(|e| e.harness_bin.clone())
            .unwrap_or_default();
        let bin = prompt_value(
            reader,
            writer,
            &format!("{h} CLI binary (empty to auto-find `{default_bin}` in PATH)"),
            &b_def,
        )?;

        let p_def = existing
            .as_ref()
            .and_then(|e| e.permission.clone())
            .unwrap_or_default();
        let perm = loop {
            let raw = prompt_value(
                reader,
                writer,
                &format!(
                    "{h} permission (read-only|workspace-write|full-access, empty for default)"
                ),
                &p_def,
            )?;
            if raw.trim().is_empty() {
                break None;
            }
            match normalize_permission(&raw) {
                Ok(norm) => break norm.map(str::to_owned),
                Err(e) => writeln!(writer, "Invalid permission: {e}")?,
            }
        };

        let mut upsert = HarnessUpsertArgs {
            harness: (*h).to_owned(),
            wrapper: Some(wrapper),
            bin: Some(bin),
            permission: Some(perm.unwrap_or_default()),
            enabled: Some(true),
            ..HarnessUpsertArgs::default()
        };

        if *h == "codex" {
            let sb_def = settings.worker.codex.sandbox.clone().unwrap_or_default();
            upsert.codex_sandbox = Some(prompt_value(
                reader,
                writer,
                "Codex default sandbox (optional)",
                &sb_def,
            )?);
            let ap_def = settings
                .worker
                .codex
                .approval_policy
                .clone()
                .unwrap_or_default();
            upsert.codex_approval_policy = Some(prompt_value(
                reader,
                writer,
                "Codex default approval policy (optional)",
                &ap_def,
            )?);
        }

        apply_upsert(&mut settings, &upsert, false)?;
    }

    let formatted = write_validated_settings(&path, &settings, false)?;
    if args.print {
        write!(writer, "{formatted}")?;
    }
    writeln!(
        writer,
        "Updated harness configuration in {}",
        path.display()
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::configure::{ConfigureArgs, run_configure};
    use std::io::Cursor;

    fn init_server_cfg(dir: &tempfile::TempDir) -> PathBuf {
        let cfg = dir.path().join("config.json");
        run_configure(
            ConfigureArgs {
                config: Some(cfg.clone()),
                site_id: Some("h.example.org".into()),
                state_dir: Some(dir.path().join("state")),
                log_filter: Some("info,chobits=debug".into()),
                non_interactive: true,
                ..ConfigureArgs::default()
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .unwrap();
        cfg
    }

    #[test]
    fn harness_parser_supports_all_subcommands() {
        assert!(matches!(
            parse_harness(&[]).unwrap(),
            CliCommand::Harness(HarnessCommand::Setup(_))
        ));
        assert!(matches!(
            parse_harness(&["list".into(), "--json".into()]).unwrap(),
            CliCommand::Harness(HarnessCommand::List { json: true, .. })
        ));
        assert!(matches!(
            parse_harness(&[
                "add".into(),
                "codex".into(),
                "--bin=/opt/codex".into(),
                "--wrapper=/opt/codex-chan".into(),
                "--env=FOO=bar".into(),
                "--codex-sandbox=workspace-write".into(),
            ])
            .unwrap(),
            CliCommand::Harness(HarnessCommand::Add(_))
        ));
        assert!(matches!(
            parse_harness(&["set".into(), "omp".into(), "--permission=read-only".into()]).unwrap(),
            CliCommand::Harness(HarnessCommand::Set(_))
        ));
        assert!(matches!(
            parse_harness(&["enable".into(), "codex".into()]).unwrap(),
            CliCommand::Harness(HarnessCommand::Enable { .. })
        ));
        assert!(matches!(
            parse_harness(&["disable".into(), "codex".into()]).unwrap(),
            CliCommand::Harness(HarnessCommand::Disable { .. })
        ));
        assert!(matches!(
            parse_harness(&["remove".into(), "codex".into()]).unwrap(),
            CliCommand::Harness(HarnessCommand::Remove { .. })
        ));
    }

    #[test]
    fn harness_crud_updates_entries_and_preserves_server_settings() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = init_server_cfg(&dir);

        for (h, bin, wrapper) in [
            ("codex", "/opt/codex", "/opt/codex-chan"),
            ("agy", "/opt/agy", "/opt/agy-chan"),
            ("omp", "/opt/omp", "/opt/omp-chan"),
            ("claude", "/opt/claude", "/opt/claude-chan"),
        ] {
            run_harness_command(
                HarnessCommand::Add(HarnessUpsertArgs {
                    harness: h.into(),
                    config: Some(cfg.clone()),
                    bin: Some(bin.into()),
                    wrapper: Some(wrapper.into()),
                    permission: Some("workspace-write".into()),
                    env_set: vec![("TEST_VAR".into(), h.into())],
                    codex_sandbox: (h == "codex").then(|| "workspace-write".into()),
                    default_permission: (h == "agy").then(|| "read-only".into()),
                    ..HarnessUpsertArgs::default()
                }),
                &mut Cursor::new(Vec::<u8>::new()),
                &mut Vec::new(),
            )
            .unwrap();
        }

        // Duplicate add fails
        assert!(
            run_harness_command(
                HarnessCommand::Add(HarnessUpsertArgs {
                    harness: "codex".into(),
                    config: Some(cfg.clone()),
                    ..HarnessUpsertArgs::default()
                }),
                &mut Cursor::new(Vec::<u8>::new()),
                &mut Vec::new(),
            )
            .is_err()
        );

        let loaded = Settings::load_from_path(Some(&cfg)).unwrap();
        let site = loaded.site().unwrap();
        assert_eq!(site.worker_entries.len(), 4);
        assert_eq!(
            site.default_codex_sandbox.as_deref(),
            Some("workspace-write")
        );
        assert_eq!(site.default_agy_permission.as_deref(), Some("read-only"));
        assert_eq!(loaded.log_filter(), "info,chobits=debug");
        assert_eq!(
            site.features.harnesses,
            vec!["agy", "claude", "codex", "omp"]
        );

        // Disable, enable, remove
        run_harness_command(
            HarnessCommand::Disable {
                harness: "omp".into(),
                config: Some(cfg.clone()),
                system: false,
                print: false,
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .unwrap();
        let after_dis = Settings::load_from_path(Some(&cfg))
            .unwrap()
            .site()
            .unwrap();
        assert_eq!(after_dis.features.harnesses, vec!["agy", "claude", "codex"]);

        run_harness_command(
            HarnessCommand::Enable {
                harness: "omp".into(),
                config: Some(cfg.clone()),
                system: false,
                print: false,
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .unwrap();
        run_harness_command(
            HarnessCommand::Remove {
                harness: "omp".into(),
                config: Some(cfg.clone()),
                system: false,
                print: false,
            },
            &mut Cursor::new(Vec::<u8>::new()),
            &mut Vec::new(),
        )
        .unwrap();

        let after_rm = Settings::load_from_path(Some(&cfg))
            .unwrap()
            .site()
            .unwrap();
        assert_eq!(after_rm.worker_entries.len(), 3);
        assert_eq!(after_rm.features.harnesses, vec!["agy", "claude", "codex"]);
        assert_eq!(after_rm.site_id, "h.example.org");
    }
}
