//! Workspace wire DTOs and Git input validation.
use crate::types::{FedError, FedResult};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileDto {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_content: Option<String>,
    pub size_bytes: u64,
    pub is_binary: bool,
    pub too_large: bool,
    pub updated_at: String,
    pub etag: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceTreeDto {
    pub workspace_root: String,
    pub files: Vec<WorkspaceFileDto>,
    pub folders: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitLineStatsDto {
    pub added: u32,
    pub removed: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitRepoEntryDto {
    /// Relative path from workspace root (`""` for the workspace root repository itself).
    pub root: String,
    pub branch: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
    #[serde(default)]
    pub too_many: bool,
    pub head_files: BTreeMap<String, String>,
    #[serde(default)]
    pub renamed_from: BTreeMap<String, String>,
    #[serde(default)]
    pub status_by_path: BTreeMap<String, String>,
    #[serde(default)]
    pub line_stats_by_path: BTreeMap<String, WorkspaceGitLineStatsDto>,
    #[serde(default)]
    pub ignored_paths: Vec<String>,
    #[serde(default)]
    pub staged_added: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitRepoDto {
    pub is_git_repo: bool,
    pub branch: String,
    pub commit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ahead: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behind: Option<u32>,
    pub head_files: BTreeMap<String, String>,
    #[serde(default)]
    pub renamed_from: BTreeMap<String, String>,
    #[serde(default)]
    pub status_by_path: BTreeMap<String, String>,
    #[serde(default)]
    pub line_stats_by_path: BTreeMap<String, WorkspaceGitLineStatsDto>,
    #[serde(default)]
    pub ignored_paths: Vec<String>,
    #[serde(default)]
    pub staged_added: Vec<String>,
    #[serde(default)]
    pub repos: Vec<WorkspaceGitRepoEntryDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHeadFileDto {
    pub path: String,
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Validate a remote Git repository URL for thread workspace checkout (`server-spec.md` §7.1).
/// Allows HTTPS, SSH, and SCP-style Git addresses only; rejects local paths, option injection,
/// embedded credentials, and executable URL helpers.
pub fn validate_git_repo_url(raw: &str) -> FedResult<String> {
    let url = raw.trim();
    let invalid = || {
        FedError::BadRequest(
            "Use an HTTPS or SSH Git URL without embedded credentials, queries or fragments".into(),
        )
    };
    if url.starts_with('-')
        || url.contains(['\\', '?', '#'])
        || url.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid());
    }
    let valid_name = |s: &str| {
        !s.is_empty()
            && !s.starts_with(['-', '.'])
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    };
    if url.starts_with("https://") || url.starts_with("ssh://") {
        let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
        let authority = url
            .split_once("://")
            .unwrap()
            .1
            .split('/')
            .next()
            .unwrap_or("");
        if parsed.host_str().is_none_or(|h| h.starts_with('-'))
            || parsed.password().is_some()
            || parsed.path().len() <= 1
            || authority.is_empty()
            || (authority.contains('@')
                && (parsed.scheme() != "ssh" || !valid_name(parsed.username())))
        {
            return Err(invalid());
        }
    } else {
        let (host, path) = url.split_once(':').ok_or_else(invalid)?;
        let host = if let Some((user, host)) = host.split_once('@') {
            if !valid_name(user) {
                return Err(invalid());
            }
            host
        } else {
            host
        };
        if !valid_name(host)
            || path.is_empty()
            || path.starts_with(['/', ':', '-'])
            || url.contains("://")
        {
            return Err(invalid());
        }
    }
    Ok(url.to_owned())
}

pub fn validate_git_ref(name: &str) -> FedResult<()> {
    if name.is_empty()
        || name.starts_with('-')
        || name.ends_with('.')
        || name.contains("..")
        || name.contains("@{")
        || name.contains(['~', '^', ':', '?', '*', '[', '\\'])
        || name.chars().any(|c| c.is_whitespace() || c.is_control())
        || name
            .split('/')
            .any(|s| s.is_empty() || s.starts_with('.') || s.ends_with(".lock"))
    {
        return Err(FedError::BadRequest("Invalid Git branch".into()));
    }
    Ok(())
}

/// Validate a single-segment top-level repository directory name inside a thread workspace (`server-spec.md` §7.1).
/// Must be 1..=128 ASCII `[A-Za-z0-9._-]`, must not start with `.` or `-`, and must not contain separators.
pub fn validate_repo_dir_name(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || trimmed.starts_with(['.', '-'])
        || trimmed.contains(['/', '\\', '\0'])
        || !trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(FedError::BadRequest(format!(
            "Invalid repository directory name '{trimmed}'. Use a single folder name matching [A-Za-z0-9][A-Za-z0-9._-]*"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Derive a default top-level repository directory name from a validated remote Git URL.
pub fn derive_repo_dir_name(repo_url: &str) -> FedResult<String> {
    let clean = validate_git_repo_url(repo_url)?;
    let path_part = if let Some((_, rest)) = clean.split_once("://") {
        rest.split_once('/').map(|(_, p)| p).unwrap_or("")
    } else {
        clean.split_once(':').map(|(_, p)| p).unwrap_or("")
    };
    let last = path_part
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let stripped = last
        .strip_suffix(".git")
        .or_else(|| last.strip_suffix(".GIT"))
        .unwrap_or(last);
    let mut sanitized: String = stripped
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') {
                b as char
            } else {
                '-'
            }
        })
        .collect();
    while sanitized.starts_with(['.', '-']) {
        sanitized.remove(0);
    }
    if sanitized.len() > 128 {
        sanitized.truncate(128);
    }
    if sanitized.is_empty() {
        sanitized = "repo".to_owned();
    }
    validate_repo_dir_name(&sanitized)
}
