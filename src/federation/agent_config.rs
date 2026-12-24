//! Per-agent harness options. No raw argv, arbitrary settings, environment or credentials.

use super::types::{FedError, FedResult};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, sync::LazyLock};

pub type AdvancedHarnessMap = BTreeMap<String, Value>;

// Studio renders this same closed set of fields. A name in the read-only
// vendor index never grants permission to send a setting to a worker.
#[derive(Deserialize)]
struct Field {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    choices: Vec<String>,
    #[serde(default)]
    min: u64,
    #[serde(default)]
    max: u64,
    #[serde(default)]
    limit: usize,
}

static FIELDS: LazyLock<BTreeMap<String, BTreeMap<String, Field>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../studio/src/lib/harnessFields.json"))
        .expect("Invalid harness field catalog")
});

fn clean_text(s: &str) -> bool {
    !s.trim().is_empty()
        && s.chars()
            .all(|c| !c.is_control() || matches!(c, '\n' | '\r' | '\t'))
}

fn hostname(s: &str) -> bool {
    s.len() <= 253
        && s.split('.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

impl Field {
    fn accepts(&self, v: &Value) -> bool {
        let s = v.as_str().unwrap_or_default();
        match self.kind.as_str() {
            "bool" => v.is_boolean(),
            "enable" => v.as_bool() == Some(true),
            "disable" => v.as_bool() == Some(false),
            "enum" => self.choices.iter().any(|x| x == s),
            "int" => v
                .as_u64()
                .is_some_and(|n| (self.min..=self.max).contains(&n)),
            "text" => {
                clean_text(s) && !s.chars().any(char::is_control) && s.chars().count() <= self.limit
            }
            "prompt" => clean_text(s) && s.chars().count() <= self.limit,
            "schema" => {
                s.chars().count() <= self.limit
                    && serde_json::from_str::<Value>(s).is_ok_and(|schema| schema.is_object())
            }
            "list" | "domains" | "filenames" => {
                let items: Vec<_> = s.lines().map(str::trim).filter(|x| !x.is_empty()).collect();
                clean_text(s)
                    && !items.is_empty()
                    && items.len() <= self.limit
                    && items.into_iter().all(|x| {
                        !x.chars().any(char::is_control)
                            && match self.kind.as_str() {
                                "domains" => hostname(x),
                                "filenames" => valid_selector(x),
                                _ => x.len() <= 512,
                            }
                    })
            }
            _ => false,
        }
    }
}

fn validate_advanced(kind: &str, advanced: &AdvancedHarnessMap) -> FedResult<()> {
    if advanced.is_empty() {
        return Ok(());
    }
    if serde_json::to_vec(advanced).map_or(true, |s| s.len() > 96 * 1024) {
        return Err(invalid("advanced (96 KiB)"));
    }
    for (name, value) in advanced {
        let field = FIELDS
            .get(kind)
            .and_then(|m| m.get(name))
            .ok_or_else(|| invalid("advanced"))?;
        if !field.accepts(value) {
            return Err(invalid(name));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum AgentHarnessConfig {
    Codex {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        advanced: AdvancedHarnessMap,
        #[serde(default)]
        web_search: Option<String>,
        #[serde(default)]
        verbosity: Option<String>,
        #[serde(default)]
        summary: Option<String>,
        #[serde(default)]
        cold_start: bool,
    },
    Claude {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        advanced: AdvancedHarnessMap,
        #[serde(default)]
        disabled_tools: Vec<String>,
        #[serde(default)]
        disable_skills: bool,
        #[serde(default)]
        cold_start: bool,
    },
    Agy {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        advanced: AdvancedHarnessMap,
        #[serde(default)]
        agent: Option<String>,
        #[serde(default)]
        mode: Option<String>,
        #[serde(default)]
        timeout_seconds: Option<u32>,
        #[serde(default)]
        sandbox: bool,
    },
    Omp {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        advanced: AdvancedHarnessMap,
        #[serde(default)]
        disabled_tools: Vec<String>,
        #[serde(default)]
        cold_start: bool,
    },
    Meka {
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        advanced: AdvancedHarnessMap,
        #[serde(default)]
        profile: Option<String>,
        #[serde(default)]
        project: Option<String>,
        #[serde(default)]
        timeout_seconds: Option<u32>,
    },
}

/// Normalize harness names to canonical adapter kinds (`codex`, `claude`, `agy`, `omp`, `meka`).
pub fn adapter_kind(harness: &str) -> &str {
    let h = harness.trim();
    if h.eq_ignore_ascii_case("claude-code") || h.eq_ignore_ascii_case("claude") {
        "claude"
    } else if h.eq_ignore_ascii_case("antigravity") || h.eq_ignore_ascii_case("agy") {
        "agy"
    } else if h.eq_ignore_ascii_case("oh-my-pi") || h.eq_ignore_ascii_case("omp") {
        "omp"
    } else if h.eq_ignore_ascii_case("codex") {
        "codex"
    } else if h.eq_ignore_ascii_case("meka") {
        "meka"
    } else {
        h
    }
}

/// Parse stored `studio_agents.harness_config` JSON safely without failing bootstrap on legacy rows.
pub fn parse_stored_harness_config(raw: Option<&str>) -> Option<AgentHarnessConfig> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed == "{}" || trimmed == "null" {
        return None;
    }
    if let Ok(cfg) = serde_json::from_str::<AgentHarnessConfig>(trimmed) {
        return Some(cfg);
    }
    // Gracefully normalize legacy `{"kind":"claude-code", ...}` rows if present.
    if let Ok(mut val) = serde_json::from_str::<Value>(trimmed)
        && let Some(obj) = val.as_object_mut()
        && obj.get("kind").and_then(Value::as_str) == Some("claude-code")
    {
        obj.insert("kind".to_owned(), Value::String("claude".to_owned()));
        if let Ok(cfg) = serde_json::from_value::<AgentHarnessConfig>(val) {
            return Some(cfg);
        }
    }
    None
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

pub fn effort_levels(kind: &str) -> &'static [&'static str] {
    match kind {
        "codex" => &[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ],
        "claude" => &["low", "medium", "high", "xhigh", "max"],
        "agy" | "meka" => &["none", "low", "medium", "high", "xhigh", "max"],
        "omp" => &[
            "off", "none", "minimal", "low", "medium", "high", "xhigh", "max", "auto",
        ],
        _ => &[],
    }
}

pub fn validate(
    harness: &str,
    model: Option<&str>,
    effort: Option<&str>,
    config: Option<&AgentHarnessConfig>,
) -> FedResult<()> {
    use AgentHarnessConfig::*;
    let kind = adapter_kind(harness);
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
    if let Some(
        Codex { advanced, .. }
        | Claude { advanced, .. }
        | Agy { advanced, .. }
        | Omp { advanced, .. }
        | Meka { advanced, .. },
    ) = config
    {
        validate_advanced(kind, advanced)?;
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
        ("omp", Some(Omp { disabled_tools, .. })) => {
            let tools = ["read", "bash", "edit", "write", "grep", "find", "ls"];
            if disabled_tools.len() > tools.len() {
                return Err(invalid("disabledTools"));
            }
            for t in disabled_tools {
                choice("disabledTools", Some(t), &tools)?;
            }
        }
        (
            "meka",
            Some(Meka {
                project,
                timeout_seconds,
                advanced,
                ..
            }),
        ) => {
            if project.is_some() && advanced.contains_key("clearProject") {
                return Err(invalid("project and clearProject"));
            }
            if timeout_seconds.is_some_and(|t| !(1..=86400).contains(&t)) {
                return Err(invalid("timeoutSeconds"));
            }
        }
        _ => return Err(invalid("harnessConfig.kind")),
    }
    Ok(())
}

pub fn valid_selector(s: &str) -> bool {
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
    fn native_settings_are_validated_before_storage() {
        for (kind, fields) in FIELDS.iter() {
            for (name, field) in fields {
                let valid = match field.kind.as_str() {
                    "disable" => json!(false),
                    "bool" | "enable" => json!(true),
                    "enum" => json!(field.choices[0]),
                    "int" => json!(field.min),
                    "schema" => json!(r#"{"type":"object"}"#),
                    "domains" => json!("docs.example.com"),
                    "filenames" => json!("RULES.md"),
                    "text" if field.limit == 2 => json!("CN"),
                    _ => json!("example"),
                };
                let value = json!({"kind":kind,"advanced":{name:valid}});
                let cfg = serde_json::from_value(value.clone()).unwrap();
                validate(kind, None, None, Some(&cfg)).unwrap();
                assert_eq!(json!(cfg)["advanced"], value["advanced"]);
            }
        }
        for (kind, bad) in [
            ("codex", json!({"baseInstructions":true})),
            (
                "codex",
                json!({"shell_environment_policy.set":{"PATH":"dir"}}),
            ),
            ("codex", json!({"features.shell_tool":true})),
            ("codex", json!({"model_context_window":0})),
            ("codex", json!({"project_doc_fallback_filenames":"../path"})),
            (
                "codex",
                json!({"tools.web_search.allowed_domains":"user@foo.bar"}),
            ),
            ("claude", json!({"systemPrompt":"a\u{0}b"})),
            ("claude", json!({"permissions.allow":"Bash"})),
            ("agy", json!({"jsonSchema":"./file.json"})),
            ("agy", json!({"systemPrompt":"unsupported"})),
            ("omp", json!({"disableSkills":false})),
            ("omp", json!({"timeoutSeconds":0})),
        ] {
            let cfg = serde_json::from_value(json!({"kind":kind,"advanced":bad})).unwrap();
            assert!(
                validate(kind, None, None, Some(&cfg)).is_err(),
                "{kind}: {bad}"
            );
        }
    }

    #[test]
    fn adapter_scoping_bounds_and_stored_compatibility() {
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
                "claude",
                json!({"kind":"claude","disabledTools":["MCP"]}),
            ),
            (
                "omp",
                json!({"kind":"omp","disabledTools":["exec"]}),
            ),
        ] {
            let cfg = serde_json::from_value(bad).unwrap();
            assert!(validate(kind, None, None, Some(&cfg)).is_err());
        }
        assert!(validate("claude", None, Some("minimal"), None).is_err());
        assert!(validate("agy", None, Some("max"), None).is_ok());
        assert!(validate("omp", None, Some("auto"), None).is_ok());
        assert!(validate("codex", Some("--unsafe"), None, None).is_err());

        // Existing site.db rows round-trip seamlessly.
        let existing_codex = r#"{"kind":"codex","advanced":{"promptSuffix":"记得总结当前轮的工作"},"webSearch":null,"verbosity":null,"summary":null,"coldStart":false}"#;
        let parsed = parse_stored_harness_config(Some(existing_codex)).unwrap();
        validate("codex", None, None, Some(&parsed)).unwrap();

        let existing_agy = r#"{"kind":"agy","agent":null,"mode":null,"timeoutSeconds":null,"sandbox":false}"#;
        let parsed_agy = parse_stored_harness_config(Some(existing_agy)).unwrap();
        validate("agy", None, None, Some(&parsed_agy)).unwrap();
    }
}
