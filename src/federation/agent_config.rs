//! Per-agent options. No raw argv, arbitrary settings, environment or credentials.
use super::types::{FedError, FedResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AgentHarnessConfig {
    Codex {
        web_search: Option<String>,
        verbosity: Option<String>,
        summary: Option<String>,
        #[serde(default)]
        cold_start: bool,
    },
    Claude {
        #[serde(default)]
        disabled_tools: Vec<String>,
        #[serde(default)]
        disable_skills: bool,
        #[serde(default)]
        cold_start: bool,
    },
    Agy {
        agent: Option<String>,
        mode: Option<String>,
        timeout_seconds: Option<u32>,
        #[serde(default)]
        sandbox: bool,
    },
    Meka {
        profile: Option<String>,
        project: Option<String>,
        timeout_seconds: Option<u32>,
    },
}

/// Safe subset of worker settings for the agent editor. Never include credential aliases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDefaults {
    pub kind: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub permission_cap: Option<String>,
    pub agy_agent: Option<String>,
    pub profile: Option<String>,
    pub profiles: Vec<String>,
    pub projects: Vec<String>,
}

pub(super) fn adapter<'a>(harness: &'a str, defaults: Option<&'a AgentDefaults>) -> &'a str {
    if let Some(d) = defaults {
        return &d.kind;
    }
    match harness {
        "claude-code" => "claude",
        "antigravity" => "agy",
        other => other,
    }
}

fn invalid(field: &str) -> FedError {
    FedError::BadRequest(format!("Unsupported agent setting: {field}"))
}

fn choice(field: &str, value: Option<&str>, allowed: &[&str]) -> FedResult<()> {
    if let Some(v) = value
        && !allowed.contains(&v)
    {
        return Err(invalid(field));
    }
    Ok(())
}

pub(super) type WorkerDefaults = BTreeMap<String, AgentDefaults>;

pub(super) fn effort_levels(kind: &str) -> &'static [&'static str] {
    match kind {
        "codex" => &[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ],
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "agy" | "meka" => &["none", "low", "medium", "high", "xhigh", "max"],
        _ => &[],
    }
}

pub(super) fn validate(
    harness: &str,
    defaults: Option<&AgentDefaults>,
    model: Option<&str>,
    effort: Option<&str>,
    config: Option<&AgentHarnessConfig>,
) -> FedResult<()> {
    use AgentHarnessConfig::*;
    let kind = adapter(harness, defaults);
    if let Some(s) = model.map(str::trim)
        && (s.len() > 256 || s.starts_with('-') || s.chars().any(char::is_control))
    {
        return Err(invalid("model"));
    }
    if let Some(s) = effort.map(str::trim).filter(|s| !s.is_empty()) {
        if s.len() > 32
            || !s
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            || s.starts_with('-')
        {
            return Err(invalid("reasoningEffort"));
        }
        let levels = effort_levels(kind);
        if !levels.is_empty() {
            choice("reasoningEffort", Some(s), levels)?;
        }
    }
    match (kind, config) {
        (_, None) => (),
        (
            "codex",
            Some(Codex {
                web_search,
                verbosity,
                summary,
                ..
            }),
        ) => {
            choice(
                "webSearch",
                web_search.as_deref(),
                &["disabled", "cached", "live"],
            )?;
            choice(
                "verbosity",
                verbosity.as_deref(),
                &["low", "medium", "high"],
            )?;
            choice(
                "summary",
                summary.as_deref(),
                &["auto", "concise", "detailed", "none"],
            )?;
        }
        ("claude", Some(Claude { disabled_tools, .. })) => {
            let tools = [
                "Read",
                "Glob",
                "Grep",
                "Edit",
                "Write",
                "NotebookEdit",
                "Bash",
            ];
            if disabled_tools.len() > tools.len() {
                return Err(invalid("disabledTools"));
            }
            for t in disabled_tools {
                choice("disabledTools", Some(t), &tools)?;
            }
        }
        (
            "agy",
            Some(Agy {
                agent,
                mode,
                timeout_seconds,
                ..
            }),
        ) => {
            if agent.as_deref().is_some_and(|s| !valid_selector(s)) {
                return Err(invalid("agent"));
            }
            choice("mode", mode.as_deref(), &["plan", "accept-edits"])?;
            if timeout_seconds.is_some_and(|t| !(1..=86400).contains(&t)) {
                return Err(invalid("timeoutSeconds"));
            }
        }
        (
            "meka",
            Some(Meka {
                profile,
                project,
                timeout_seconds,
            }),
        ) => {
            if profile
                .as_ref()
                .is_some_and(|v| !defaults.is_some_and(|d| d.profiles.contains(v)))
            {
                return Err(invalid("profile"));
            }
            if project
                .as_ref()
                .is_some_and(|v| !defaults.is_some_and(|d| d.projects.contains(v)))
            {
                return Err(invalid("project"));
            }
            if timeout_seconds.is_some_and(|t| !(1..=86400).contains(&t)) {
                return Err(invalid("timeoutSeconds"));
            }
        }
        _ => return Err(invalid("harnessConfig.kind")),
    }
    Ok(())
}

pub(super) fn valid_selector(s: &str) -> bool {
    (1..=128).contains(&s.len())
        && !s.starts_with(['-', '.'])
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn adapter_scoping_and_bounds() {
        for bad in [
            json!({"kind":"agy", "env":{"A":"B"}}),
            json!({"kind":"codex", "disabledTools":["Bash"]}),
            json!({"kind":"claude", "token":"secret"}),
            json!({"kind":"agy","timeoutSeconds":1.25}),
        ] {
            assert!(serde_json::from_value::<AgentHarnessConfig>(bad).is_err());
        }
        for (kind, bad) in [
            ("codex", json!({"kind":"agy"})),
            ("codex", json!({"kind":"codex","webSearch":"always"})),
            ("agy", json!({"kind":"agy","mode":"auto"})),
            ("agy", json!({"kind":"agy","agent":"../elsewhere"})),
            ("agy", json!({"kind":"agy","timeoutSeconds":86401})),
            (
                "claude-code",
                json!({"kind":"claude","disabledTools":["MCP"]}),
            ),
            ("meka", json!({"kind":"meka","profile":"unknown"})),
        ] {
            let cfg = serde_json::from_value(bad).unwrap();
            assert!(validate(kind, None, None, None, Some(&cfg)).is_err());
        }
        assert!(validate("claude-code", None, None, Some("minimal"), None).is_err());
        assert!(validate("agy", None, None, Some("max"), None).is_ok());
        assert!(validate("codex", None, Some("--unsafe"), None, None).is_err());
    }
}
