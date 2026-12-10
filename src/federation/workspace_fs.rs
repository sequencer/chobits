//! Thread workspace filesystem browser, editor CRUD, and Git status/HEAD baseline service.
//!
//! Each thread's workspace lives under `<workspaces_dir>/<conversation_workspace_slug(thread_id)>`.
//! All relative paths are strictly sanitized and canonical-checked to prevent traversal outside
//! the thread workspace or mutation of `.git` internals.

use crate::federation::blobs::conversation_workspace_slug;
use crate::federation::types::{FedError, FedResult};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Component, Path, PathBuf};
use tokio::fs;
use tokio::process::Command;

/// Maximum number of files and empty folders returned by [`list_workspace_tree`].
pub const MAX_WORKSPACE_TREE_ENTRIES: usize = 500;
/// Maximum UTF-8 text file size (512 KiB) read into memory for workspace browsing, reading, and saving.
pub const MAX_WORKSPACE_FILE_BYTES: u64 = 512 * 1024;
/// Directory names skipped during workspace tree traversal.
const SKIPPED_DIR_NAMES: [&str; 3] = [".git", "node_modules", "target"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceFileDto {
    pub path: String,
    pub content: String,
    pub saved_content: String,
    pub updated_at: String,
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
pub struct WorkspaceGitRepoDto {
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
    pub ignored_paths: Vec<String>,
    #[serde(default)]
    pub staged_added: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHeadFileDto {
    pub path: String,
    pub exists: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Strictly validate and normalize a workspace-relative path.
///
/// Rejects empty paths, leading `/`, `\`, NUL bytes, `.` or `..` segments, and `.git`
/// internals (`".git"` or `".git/..."`), and collapses redundant `/` separators.
pub fn sanitize_rel_path(raw: &str) -> FedResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace path must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(FedError::BadRequest(
            "Workspace path must not contain NUL bytes".to_string(),
        ));
    }
    if trimmed.starts_with('/') {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must be relative"
        )));
    }
    if trimmed.contains('\\') {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{trimmed}' must not contain '\\'"
        )));
    }

    let mut parts = Vec::new();
    for segment in trimmed.split('/') {
        if segment.is_empty() {
            continue;
        }
        if segment == "." || segment == ".." {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{trimmed}' must not contain '.' or '..' components"
            )));
        }
        parts.push(segment);
    }

    if parts.is_empty() {
        return Err(FedError::BadRequest(
            "Workspace path must not be empty".to_string(),
        ));
    }

    let normalized = parts.join("/");
    if normalized == ".git" || normalized.starts_with(".git/") {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{normalized}' cannot target '.git' internals"
        )));
    }

    Ok(normalized)
}

/// Resolve `<workspaces_dir>/<conversation_workspace_slug(thread_id)>` without creating it.
pub fn thread_workspace_dir(workspaces_dir: &Path, thread_id: &str) -> FedResult<PathBuf> {
    let trimmed = thread_id.trim();
    if trimmed.is_empty() {
        return Err(FedError::BadRequest(
            "thread_id must not be empty".to_string(),
        ));
    }
    Ok(workspaces_dir.join(conversation_workspace_slug(trimmed)))
}

async fn canonicalize_existing_root(ws_dir: &Path) -> FedResult<Option<PathBuf>> {
    match fs::symlink_metadata(ws_dir).await {
        Ok(meta) => {
            if !meta.is_dir() {
                return Err(FedError::BadRequest(format!(
                    "Thread workspace '{}' is not a directory",
                    ws_dir.display()
                )));
            }
            let canon = fs::canonicalize(ws_dir).await.map_err(|e| {
                FedError::Internal(anyhow::anyhow!(
                    "Failed to canonicalize workspace '{}': {e}",
                    ws_dir.display()
                ))
            })?;
            Ok(Some(canon))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(FedError::Internal(err.into())),
    }
}

async fn require_canonical_root(workspaces_dir: &Path, thread_id: &str) -> FedResult<PathBuf> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    canonicalize_existing_root(&ws_dir).await?.ok_or_else(|| {
        FedError::NotFound(format!(
            "Thread workspace '{}' does not exist",
            ws_dir.display()
        ))
    })
}

async fn ensure_canonical_root(workspaces_dir: &Path, thread_id: &str) -> FedResult<PathBuf> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    fs::create_dir_all(&ws_dir).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to create thread workspace '{}': {e}",
            ws_dir.display()
        ))
    })?;
    fs::canonicalize(&ws_dir).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to canonicalize thread workspace '{}': {e}",
            ws_dir.display()
        ))
    })
}

/// Ensure every existing component along `rel_path` stays inside `canon_root`, creating missing
/// parent directories if `create_parents` is true. Returns the resolved path under `canon_root`.
async fn resolve_parent_dir_inside_root(
    canon_root: &Path,
    rel_parent: &Path,
    create_parents: bool,
    display_rel: &str,
) -> FedResult<PathBuf> {
    let mut cur = canon_root.to_path_buf();
    for comp in rel_parent.components() {
        let Component::Normal(part) = comp else {
            return Err(FedError::BadRequest(format!(
                "Workspace path '{display_rel}' escapes workspace"
            )));
        };
        cur.push(part);
        match fs::symlink_metadata(&cur).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    let resolved = fs::canonicalize(&cur).await.map_err(|_| {
                        FedError::BadRequest(format!(
                            "Workspace path '{display_rel}' traverses a dangling symlink"
                        ))
                    })?;
                    if !resolved.starts_with(canon_root) {
                        return Err(FedError::BadRequest(format!(
                            "Workspace path '{display_rel}' escapes workspace"
                        )));
                    }
                    if !resolved.is_dir() {
                        return Err(FedError::BadRequest(format!(
                            "Workspace parent for '{display_rel}' is not a directory"
                        )));
                    }
                    cur = resolved;
                } else if !meta.is_dir() {
                    return Err(FedError::Conflict {
                        message: format!(
                            "Parent component for '{display_rel}' is an existing file"
                        ),
                        details: None,
                    });
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                if !create_parents {
                    return Err(FedError::NotFound(format!(
                        "Workspace path '{display_rel}' not found"
                    )));
                }
                fs::create_dir(&cur).await.map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Failed to create workspace directory '{}': {e}",
                        cur.display()
                    ))
                })?;
            }
            Err(err) => return Err(FedError::Internal(err.into())),
        }
    }

    let canon_parent = fs::canonicalize(&cur).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to canonicalize workspace parent '{}': {e}",
            cur.display()
        ))
    })?;
    if !canon_parent.starts_with(canon_root) {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{display_rel}' escapes workspace"
        )));
    }
    Ok(canon_parent)
}

async fn resolve_existing_inside_root(canon_root: &Path, clean_rel: &str) -> FedResult<PathBuf> {
    let candidate = canon_root.join(clean_rel);
    match fs::symlink_metadata(&candidate).await {
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Err(FedError::NotFound(format!(
                "Workspace path '{clean_rel}' not found"
            )));
        }
        Err(err) => return Err(FedError::Internal(err.into())),
    }

    let canon_target = fs::canonicalize(&candidate).await.map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            FedError::NotFound(format!("Workspace path '{clean_rel}' not found"))
        } else {
            FedError::BadRequest(format!(
                "Workspace path '{clean_rel}' cannot be resolved: {err}"
            ))
        }
    })?;
    if !canon_target.starts_with(canon_root) || canon_target == canon_root {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{clean_rel}' escapes workspace"
        )));
    }
    Ok(canon_target)
}

fn mtime_to_rfc3339(meta: &std::fs::Metadata) -> String {
    meta.modified()
        .ok()
        .map(DateTime::<Utc>::from)
        .unwrap_or_else(Utc::now)
        .to_rfc3339()
}

fn is_binary_bytes(bytes: &[u8]) -> bool {
    bytes.contains(&0) || std::str::from_utf8(bytes).is_err()
}

/// Ensure `<workspaces_dir>/<conversation_workspace_slug(thread_id)>` exists, seeding
/// `NOTES.md` and `.misakas/thread.json` if the directory is currently empty.
pub async fn ensure_thread_workspace_dir(
    workspaces_dir: &Path,
    thread_id: &str,
    starter: Option<&str>,
    title: Option<&str>,
) -> FedResult<PathBuf> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    fs::create_dir_all(&ws_dir).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to create workspace directory '{}': {e}",
            ws_dir.display()
        ))
    })?;

    let mut entries = fs::read_dir(&ws_dir).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to read workspace directory '{}': {e}",
            ws_dir.display()
        ))
    })?;
    let is_empty = entries
        .next_entry()
        .await
        .map_err(|e| FedError::Internal(e.into()))?
        .is_none();

    if is_empty {
        let heading = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| thread_id.trim());
        let notes_body = match starter.map(str::trim).filter(|s| !s.is_empty()) {
            Some(starter_text) => format!("# {heading}\n\n{starter_text}\n"),
            None => format!("# {heading}\n"),
        };
        fs::write(ws_dir.join("NOTES.md"), notes_body.as_bytes())
            .await
            .map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Failed to seed NOTES.md: {e}"))
            })?;

        let meta_dir = ws_dir.join(".misakas");
        fs::create_dir_all(&meta_dir).await.map_err(|e| {
            FedError::Internal(anyhow::anyhow!("Failed to create .misakas directory: {e}"))
        })?;
        let thread_meta = serde_json::json!({
            "thread_id": thread_id,
            "title": title,
            "starter": starter,
            "created_at": Utc::now().to_rfc3339(),
        });
        let meta_json = serde_json::to_string_pretty(&thread_meta).map_err(|e| {
            FedError::Internal(anyhow::anyhow!("Failed to serialize thread.json: {e}"))
        })?;
        fs::write(meta_dir.join("thread.json"), meta_json.as_bytes())
            .await
            .map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Failed to seed .misakas/thread.json: {e}"))
            })?;
    }

    Ok(ws_dir)
}

/// Walk the thread workspace directory, returning UTF-8 text files and empty folders.
///
/// Skips `.git/`, `node_modules/`, `target/`, symlinks, binary files, files exceeding
/// [`MAX_WORKSPACE_FILE_BYTES`], and stops after [`MAX_WORKSPACE_TREE_ENTRIES`].
pub async fn list_workspace_tree(
    workspaces_dir: &Path,
    thread_id: &str,
) -> FedResult<WorkspaceTreeDto> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Some(canon_root) = canonicalize_existing_root(&ws_dir).await? else {
        return Ok(WorkspaceTreeDto {
            workspace_root: ws_dir.to_string_lossy().into_owned(),
            files: Vec::new(),
            folders: Vec::new(),
        });
    };

    let mut files = Vec::new();
    let mut folders = Vec::new();
    let mut queue: VecDeque<(PathBuf, String)> = VecDeque::new();
    queue.push_back((canon_root.clone(), String::new()));

    while let Some((dir_abs, dir_rel)) = queue.pop_front() {
        if files.len() + folders.len() >= MAX_WORKSPACE_TREE_ENTRIES {
            break;
        }

        let mut dir_reader = fs::read_dir(&dir_abs).await.map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to read directory '{}': {e}",
                dir_abs.display()
            ))
        })?;

        let mut children: Vec<(String, PathBuf, std::fs::FileType)> = Vec::new();
        while let Some(entry) = dir_reader
            .next_entry()
            .await
            .map_err(|e| FedError::Internal(e.into()))?
        {
            let name = entry.file_name().to_string_lossy().into_owned();
            let ft = entry
                .file_type()
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            children.push((name, entry.path(), ft));
        }

        children.sort_by(|a, b| a.0.cmp(&b.0));

        let mut has_visible_child = false;
        for (name, child_abs, ft) in children {
            if files.len() + folders.len() >= MAX_WORKSPACE_TREE_ENTRIES {
                break;
            }
            if ft.is_symlink() {
                continue;
            }
            let child_rel = if dir_rel.is_empty() {
                name.clone()
            } else {
                format!("{dir_rel}/{name}")
            };

            if ft.is_dir() {
                if SKIPPED_DIR_NAMES.contains(&name.as_str()) {
                    continue;
                }
                has_visible_child = true;
                queue.push_back((child_abs, child_rel));
            } else if ft.is_file() {
                has_visible_child = true;
                let meta = match fs::metadata(&child_abs).await {
                    Ok(m) => m,
                    Err(_) => continue,
                };
                if meta.len() > MAX_WORKSPACE_FILE_BYTES {
                    continue;
                }
                let bytes = match fs::read(&child_abs).await {
                    Ok(b) => b,
                    Err(_) => continue,
                };
                if is_binary_bytes(&bytes) {
                    continue;
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                files.push(WorkspaceFileDto {
                    path: child_rel,
                    content: text.clone(),
                    saved_content: text,
                    updated_at: mtime_to_rfc3339(&meta),
                });
            }
        }

        if !dir_rel.is_empty()
            && !has_visible_child
            && files.len() + folders.len() < MAX_WORKSPACE_TREE_ENTRIES
        {
            folders.push(dir_rel);
        }
    }

    files.sort_by(|a, b| a.path.cmp(&b.path));
    folders.sort();

    Ok(WorkspaceTreeDto {
        workspace_root: canon_root.to_string_lossy().into_owned(),
        files,
        folders,
    })
}

/// Read a single UTF-8 text file inside the thread workspace.
pub async fn read_workspace_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<WorkspaceFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let canon_root = require_canonical_root(workspaces_dir, thread_id).await?;
    let canon_file = resolve_existing_inside_root(&canon_root, &clean_rel).await?;

    let meta = fs::metadata(&canon_file).await.map_err(|e| {
        FedError::BadRequest(format!(
            "Cannot inspect workspace file '{clean_rel}': {e}"
        ))
    })?;
    if !meta.is_file() {
        return Err(FedError::BadRequest(format!(
            "Workspace path '{clean_rel}' is not a regular file"
        )));
    }
    if meta.len() > MAX_WORKSPACE_FILE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "Workspace file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
        )));
    }

    let bytes = fs::read(&canon_file).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to read workspace file '{clean_rel}': {e}"
        ))
    })?;
    if is_binary_bytes(&bytes) {
        return Err(FedError::BadRequest(format!(
            "Workspace file '{clean_rel}' is binary or not valid UTF-8"
        )));
    }
    let text = String::from_utf8(bytes).map_err(|_| {
        FedError::BadRequest(format!(
            "Workspace file '{clean_rel}' is not valid UTF-8"
        ))
    })?;

    Ok(WorkspaceFileDto {
        path: clean_rel,
        content: text.clone(),
        saved_content: text,
        updated_at: mtime_to_rfc3339(&meta),
    })
}

/// Create or overwrite a UTF-8 text file inside the thread workspace.
pub async fn write_workspace_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
    content: &str,
) -> FedResult<WorkspaceFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    if content.len() as u64 > MAX_WORKSPACE_FILE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "Workspace file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
        )));
    }

    let canon_root = ensure_canonical_root(workspaces_dir, thread_id).await?;
    let rel_path_buf = Path::new(&clean_rel);
    let rel_parent = rel_path_buf.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel_path_buf
        .file_name()
        .ok_or_else(|| FedError::BadRequest("Workspace file path must include a filename".into()))?;

    let canon_parent =
        resolve_parent_dir_inside_root(&canon_root, rel_parent, true, &clean_rel).await?;
    let dest = canon_parent.join(file_name);

    if let Ok(meta) = fs::symlink_metadata(&dest).await {
        if meta.file_type().is_symlink() {
            return Err(FedError::BadRequest(format!(
                "Refusing to overwrite symlink '{clean_rel}'"
            )));
        }
        if meta.is_dir() {
            return Err(FedError::Conflict {
                message: format!("Destination '{clean_rel}' is a directory"),
                details: None,
            });
        }
    }

    fs::write(&dest, content.as_bytes()).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to write workspace file '{clean_rel}': {e}"
        ))
    })?;
    let meta = fs::metadata(&dest).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to inspect written file '{clean_rel}': {e}"
        ))
    })?;

    Ok(WorkspaceFileDto {
        path: clean_rel,
        content: content.to_string(),
        saved_content: content.to_string(),
        updated_at: mtime_to_rfc3339(&meta),
    })
}

/// Create a folder (and any missing ancestors) inside the thread workspace.
pub async fn create_workspace_folder(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<()> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let canon_root = ensure_canonical_root(workspaces_dir, thread_id).await?;
    let _ = resolve_parent_dir_inside_root(&canon_root, Path::new(&clean_rel), true, &clean_rel)
        .await?;
    Ok(())
}

/// Rename or move a file or folder within the thread workspace.
pub async fn rename_workspace_entry(
    workspaces_dir: &Path,
    thread_id: &str,
    from_path: &str,
    to_path: &str,
) -> FedResult<()> {
    let clean_from = sanitize_rel_path(from_path)?;
    let clean_to = sanitize_rel_path(to_path)?;
    if clean_to.starts_with(&format!("{clean_from}/")) {
        return Err(FedError::BadRequest(format!(
            "Cannot move directory '{clean_from}' into its own subdirectory '{clean_to}'"
        )));
    }

    let canon_root = require_canonical_root(workspaces_dir, thread_id).await?;
    let from_abs = resolve_existing_inside_root(&canon_root, &clean_from).await?;

    if clean_from == clean_to {
        return Ok(());
    }

    let to_rel_path = Path::new(&clean_to);
    let to_parent_rel = to_rel_path.parent().unwrap_or_else(|| Path::new(""));
    let to_name = to_rel_path
        .file_name()
        .ok_or_else(|| FedError::BadRequest("Destination path must include a name".into()))?;
    let canon_to_parent =
        resolve_parent_dir_inside_root(&canon_root, to_parent_rel, true, &clean_to).await?;
    let to_abs = canon_to_parent.join(to_name);

    match fs::symlink_metadata(&to_abs).await {
        Ok(_) => {
            return Err(FedError::Conflict {
                message: format!("Destination '{clean_to}' already exists"),
                details: None,
            });
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(FedError::Internal(err.into())),
    }

    fs::rename(&from_abs, &to_abs).await.map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to rename '{clean_from}' to '{clean_to}': {e}"
        ))
    })?;

    Ok(())
}

/// Delete one or more files or folders inside the thread workspace.
///
/// All paths are validated before any deletion occurs. Missing targets (for example a child
/// whose parent folder was earlier in the batch) are ignored.
pub async fn delete_workspace_entries(
    workspaces_dir: &Path,
    thread_id: &str,
    paths: &[String],
) -> FedResult<()> {
    let mut clean_paths = Vec::with_capacity(paths.len());
    for raw in paths {
        clean_paths.push(sanitize_rel_path(raw)?);
    }
    if clean_paths.is_empty() {
        return Ok(());
    }

    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Some(canon_root) = canonicalize_existing_root(&ws_dir).await? else {
        return Ok(());
    };

    for clean_rel in clean_paths {
        let rel_path = Path::new(&clean_rel);
        let rel_parent = rel_path.parent().unwrap_or_else(|| Path::new(""));
        let entry_name = rel_path
            .file_name()
            .ok_or_else(|| FedError::BadRequest("Delete path must include a name".into()))?;

        let canon_parent =
            match resolve_parent_dir_inside_root(&canon_root, rel_parent, false, &clean_rel).await
            {
                Ok(p) => p,
                Err(FedError::NotFound(_)) => continue,
                Err(e) => return Err(e),
            };

        let target = canon_parent.join(entry_name);
        if target == canon_root {
            return Err(FedError::BadRequest(
                "Cannot delete workspace root directory".into(),
            ));
        }

        match fs::symlink_metadata(&target).await {
            Ok(meta) => {
                if meta.file_type().is_symlink() || !meta.is_dir() {
                    fs::remove_file(&target).await.map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Failed to delete '{clean_rel}': {e}"
                        ))
                    })?;
                } else {
                    fs::remove_dir_all(&target).await.map_err(|e| {
                        FedError::Internal(anyhow::anyhow!(
                            "Failed to delete directory '{clean_rel}': {e}"
                        ))
                    })?;
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => return Err(FedError::Internal(err.into())),
        }
    }

    Ok(())
}

fn fallback_git_repo() -> WorkspaceGitRepoDto {
    WorkspaceGitRepoDto {
        branch: "main".to_string(),
        commit: "untracked".to_string(),
        upstream: None,
        ahead: None,
        behind: None,
        head_files: BTreeMap::new(),
        renamed_from: BTreeMap::new(),
        ignored_paths: Vec::new(),
        staged_added: Vec::new(),
    }
}

async fn run_git(root: &Path, args: &[&str]) -> Option<std::process::Output> {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .await
        .ok()
}

async fn is_inside_git_work_tree(root: &Path) -> bool {
    let Some(out) = run_git(root, &["rev-parse", "--is-inside-work-tree"]).await else {
        return false;
    };
    out.status.success() && String::from_utf8_lossy(&out.stdout).trim() == "true"
}

async fn git_show_head_text(root: &Path, rel_path: &str) -> Option<String> {
    let spec = format!("HEAD:{rel_path}");
    let out = run_git(root, &["show", &spec]).await?;
    if !out.status.success() {
        return None;
    }
    if out.stdout.len() as u64 > MAX_WORKSPACE_FILE_BYTES || is_binary_bytes(&out.stdout) {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

/// Inspect Git repository status, branch/commit metadata, renames, ignored paths, and `HEAD`
/// file contents for a thread workspace.
///
/// Falls back gracefully to `{ branch: "main", commit: "untracked", ... }` when the workspace
/// does not exist, is not a Git repository, or `git` execution fails.
pub async fn get_workspace_git_repo(
    workspaces_dir: &Path,
    thread_id: &str,
) -> FedResult<WorkspaceGitRepoDto> {
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Some(canon_root) = canonicalize_existing_root(&ws_dir).await? else {
        return Ok(fallback_git_repo());
    };
    if !is_inside_git_work_tree(&canon_root).await {
        return Ok(fallback_git_repo());
    }

    let Some(status_out) =
        run_git(&canon_root, &["status", "--porcelain=v2", "-b", "-uall", "-z"]).await
    else {
        return Ok(fallback_git_repo());
    };
    if !status_out.status.success() {
        return Ok(fallback_git_repo());
    }

    let mut branch = "main".to_string();
    let mut commit = "untracked".to_string();
    let mut has_head = false;
    let mut upstream: Option<String> = None;
    let mut ahead: Option<u32> = None;
    let mut behind: Option<u32> = None;
    let mut renamed_from: BTreeMap<String, String> = BTreeMap::new();
    let mut staged_added: Vec<String> = Vec::new();
    let mut head_candidate_paths: Vec<String> = Vec::new();

    let status_text = String::from_utf8_lossy(&status_out.stdout);
    let mut tokens = status_text.split('\0').filter(|s| !s.is_empty());
    while let Some(token) = tokens.next() {
        if let Some(oid) = token.strip_prefix("# branch.oid ") {
            if oid == "(initial)" {
                has_head = false;
                commit = "unborn".to_string();
            } else {
                has_head = true;
                commit = oid.to_string();
            }
        } else if let Some(head_name) = token.strip_prefix("# branch.head ") {
            branch = if head_name == "(detached)" {
                "HEAD".to_string()
            } else {
                head_name.to_string()
            };
        } else if let Some(up) = token.strip_prefix("# branch.upstream ") {
            upstream = Some(up.to_string());
        } else if let Some(ab) = token.strip_prefix("# branch.ab ") {
            for part in ab.split_whitespace() {
                if let Some(val) = part.strip_prefix('+') {
                    ahead = val.parse::<u32>().ok();
                } else if let Some(val) = part.strip_prefix('-') {
                    behind = val.parse::<u32>().ok();
                }
            }
        } else if token.starts_with("1 ") {
            let parts: Vec<&str> = token.splitn(9, ' ').collect();
            if parts.len() == 9 {
                let xy = parts[1];
                let path = parts[8];
                if xy.starts_with('A') {
                    staged_added.push(path.to_string());
                } else {
                    head_candidate_paths.push(path.to_string());
                }
            }
        } else if token.starts_with("2 ") {
            let parts: Vec<&str> = token.splitn(10, ' ').collect();
            if parts.len() == 10 {
                let xy = parts[1];
                let new_path = parts[9];
                if let Some(orig_path) = tokens.next() {
                    if xy.contains('R') {
                        renamed_from.insert(new_path.to_string(), orig_path.to_string());
                        head_candidate_paths.push(orig_path.to_string());
                    } else if xy.starts_with('C') {
                        staged_added.push(new_path.to_string());
                        head_candidate_paths.push(orig_path.to_string());
                    }
                }
            }
        } else if token.starts_with("u ") {
            let parts: Vec<&str> = token.splitn(11, ' ').collect();
            if parts.len() == 11 {
                head_candidate_paths.push(parts[10].to_string());
            }
        }
    }

    let mut ignored_paths = Vec::new();
    if let Some(ignored_out) =
        run_git(&canon_root, &["status", "--ignored", "--porcelain", "-z"]).await
        && ignored_out.status.success()
    {
        let ignored_text = String::from_utf8_lossy(&ignored_out.stdout);
        for token in ignored_text.split('\0').filter(|s| !s.is_empty()) {
            if let Some(path) = token.strip_prefix("!! ") {
                ignored_paths.push(path.to_string());
            }
        }
    }

    let mut head_files = BTreeMap::new();
    if has_head {
        if let Some(ls_out) = run_git(&canon_root, &["ls-tree", "-r", "--name-only", "-z", "HEAD"]).await
            && ls_out.status.success()
        {
            let ls_text = String::from_utf8_lossy(&ls_out.stdout);
            for path in ls_text.split('\0').filter(|s| !s.is_empty()) {
                if !head_candidate_paths.iter().any(|p| p == path) {
                    head_candidate_paths.push(path.to_string());
                }
            }
        }

        head_candidate_paths.sort();
        head_candidate_paths.dedup();
        for rel_path in head_candidate_paths
            .into_iter()
            .take(MAX_WORKSPACE_TREE_ENTRIES)
        {
            if let Some(text) = git_show_head_text(&canon_root, &rel_path).await {
                head_files.insert(rel_path, text);
            }
        }
    }

    staged_added.sort();
    staged_added.dedup();
    ignored_paths.sort();
    ignored_paths.dedup();

    Ok(WorkspaceGitRepoDto {
        branch,
        commit,
        upstream,
        ahead,
        behind,
        head_files,
        renamed_from,
        ignored_paths,
        staged_added,
    })
}

/// Read the `HEAD` committed content of a single workspace-relative file via `git show HEAD:<path>`.
pub async fn read_workspace_git_head_file(
    workspaces_dir: &Path,
    thread_id: &str,
    rel_path: &str,
) -> FedResult<GitHeadFileDto> {
    let clean_rel = sanitize_rel_path(rel_path)?;
    let ws_dir = thread_workspace_dir(workspaces_dir, thread_id)?;
    let Some(canon_root) = canonicalize_existing_root(&ws_dir).await? else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };

    if !is_inside_git_work_tree(&canon_root).await {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }

    let Some(head_ok) = run_git(&canon_root, &["rev-parse", "--verify", "HEAD"]).await else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };
    if !head_ok.status.success() {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }

    let spec = format!("HEAD:{clean_rel}");
    let Some(out) = run_git(&canon_root, &["show", &spec]).await else {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    };
    if !out.status.success() {
        return Ok(GitHeadFileDto {
            path: clean_rel,
            exists: false,
            content: None,
        });
    }
    if out.stdout.len() as u64 > MAX_WORKSPACE_FILE_BYTES {
        return Err(FedError::PayloadTooLarge(format!(
            "HEAD file '{clean_rel}' exceeds maximum size of {MAX_WORKSPACE_FILE_BYTES} bytes"
        )));
    }
    if is_binary_bytes(&out.stdout) {
        return Err(FedError::BadRequest(format!(
            "HEAD file '{clean_rel}' is binary or not valid UTF-8"
        )));
    }
    let text = String::from_utf8(out.stdout).map_err(|_| {
        FedError::BadRequest(format!(
            "HEAD file '{clean_rel}' is not valid UTF-8"
        ))
    })?;

    Ok(GitHeadFileDto {
        path: clean_rel,
        exists: true,
        content: Some(text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as StdCommand;
    use tempfile::tempdir;

    fn git_sync(dir: &Path, args: &[&str]) {
        let out = StdCommand::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: stdout={} stderr={}",
            args,
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn sanitize_rel_path_rejects_traversal_and_git_internals() {
        for bad in [
            "",
            "   ",
            "../etc/passwd",
            "a/../../etc/passwd",
            "/abs/path.txt",
            "/",
            "foo\\bar.txt",
            "foo\0bar.txt",
            ".",
            "./NOTES.md",
            "src/./main.rs",
            "..",
            ".git",
            ".git/config",
            ".git/hooks/pre-commit",
        ] {
            assert!(
                sanitize_rel_path(bad).is_err(),
                "expected sanitize_rel_path({bad:?}) to fail"
            );
        }

        assert_eq!(sanitize_rel_path("NOTES.md").unwrap(), "NOTES.md");
        assert_eq!(
            sanitize_rel_path("rtl//cache_ctrl.sv/").unwrap(),
            "rtl/cache_ctrl.sv"
        );
        assert_eq!(
            sanitize_rel_path(" .misakas/thread.json ").unwrap(),
            ".misakas/thread.json"
        );
    }

    #[test]
    fn dtos_serialize_as_camel_case() {
        let file = WorkspaceFileDto {
            path: "NOTES.md".into(),
            content: "hi".into(),
            saved_content: "hi".into(),
            updated_at: "2026-01-01T00:00:00Z".into(),
        };
        let v = serde_json::to_value(&file).unwrap();
        assert!(v.get("savedContent").is_some());
        assert!(v.get("updatedAt").is_some());
        assert!(v.get("saved_content").is_none());

        let repo = fallback_git_repo();
        let rv = serde_json::to_value(&repo).unwrap();
        assert!(rv.get("headFiles").is_some());
        assert!(rv.get("renamedFrom").is_some());
        assert!(rv.get("ignoredPaths").is_some());
        assert!(rv.get("stagedAdded").is_some());
    }

    #[tokio::test]
    async fn workspace_crud_tree_rename_and_batch_delete() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let tid = "thread@site-a";

        let ws = ensure_thread_workspace_dir(root, tid, Some("Investigate AXI bug"), Some("AXI4"))
            .await
            .unwrap();
        assert!(ws.ends_with("thread_at_site-a"));
        assert!(ws.join("NOTES.md").is_file());
        assert!(ws.join(".misakas/thread.json").is_file());

        // Calling ensure again on non-empty workspace does not clobber existing NOTES.md.
        write_workspace_file(root, tid, "NOTES.md", "edited notes")
            .await
            .unwrap();
        ensure_thread_workspace_dir(root, tid, Some("Overwrite"), Some("Other"))
            .await
            .unwrap();
        let notes = read_workspace_file(root, tid, "NOTES.md").await.unwrap();
        assert_eq!(notes.content, "edited notes");
        assert_eq!(notes.saved_content, "edited notes");

        // Folder & file CRUD, plus skipped dirs and binary files.
        create_workspace_folder(root, tid, "empty/nested").await.unwrap();
        write_workspace_file(root, tid, "src/lib.rs", "pub fn hi() {}\n")
            .await
            .unwrap();
        tokio::fs::create_dir_all(ws.join("node_modules/pkg"))
            .await
            .unwrap();
        tokio::fs::write(ws.join("node_modules/pkg/index.js"), b"module.exports = 1;")
            .await
            .unwrap();
        tokio::fs::write(ws.join("blob.bin"), b"\x00\x01\x02\xff")
            .await
            .unwrap();

        let tree = list_workspace_tree(root, tid).await.unwrap();
        let file_paths: Vec<&str> = tree.files.iter().map(|f| f.path.as_str()).collect();
        assert!(file_paths.contains(&"NOTES.md"));
        assert!(file_paths.contains(&".misakas/thread.json"));
        assert!(file_paths.contains(&"src/lib.rs"));
        assert!(!file_paths.iter().any(|p| p.contains("node_modules")));
        assert!(!file_paths.contains(&"blob.bin"));
        assert_eq!(tree.folders, vec!["empty/nested".to_string()]);

        // Rename file and folder, rejecting conflicts and moving into self.
        rename_workspace_entry(root, tid, "src/lib.rs", "src/mod.rs")
            .await
            .unwrap();
        assert!(read_workspace_file(root, tid, "src/lib.rs").await.is_err());
        assert_eq!(
            read_workspace_file(root, tid, "src/mod.rs")
                .await
                .unwrap()
                .content,
            "pub fn hi() {}\n"
        );
        assert!(matches!(
            rename_workspace_entry(root, tid, "src/mod.rs", "NOTES.md").await,
            Err(FedError::Conflict { .. })
        ));
        assert!(rename_workspace_entry(root, tid, "src", "src/sub").await.is_err());

        // Invalid path in batch delete aborts before mutating anything.
        assert!(
            delete_workspace_entries(root, tid, &["NOTES.md".into(), "../escape".into()])
                .await
                .is_err()
        );
        assert!(read_workspace_file(root, tid, "NOTES.md").await.is_ok());

        // Valid batch delete removes files and directories (including overlapping child).
        delete_workspace_entries(
            root,
            tid,
            &[
                "src".into(),
                "src/mod.rs".into(),
                "empty".into(),
                "blob.bin".into(),
            ],
        )
        .await
        .unwrap();
        let tree_after = list_workspace_tree(root, tid).await.unwrap();
        let after_paths: Vec<&str> = tree_after.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(after_paths, vec![".misakas/thread.json", "NOTES.md"]);
        assert!(tree_after.folders.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escape_is_rejected() {
        let tmp = tempdir().unwrap();
        let outside = tmp.path().join("outside.txt");
        tokio::fs::write(&outside, "secret").await.unwrap();

        let workspaces_dir = tmp.path().join("workspaces");
        let ws = ensure_thread_workspace_dir(&workspaces_dir, "th-sym", None, None)
            .await
            .unwrap();
        std::os::unix::fs::symlink(&outside, ws.join("leak.txt")).unwrap();

        assert!(read_workspace_file(&workspaces_dir, "th-sym", "leak.txt").await.is_err());
        assert!(
            write_workspace_file(&workspaces_dir, "th-sym", "leak.txt", "overwrite")
                .await
                .is_err()
        );
        let tree = list_workspace_tree(&workspaces_dir, "th-sym").await.unwrap();
        assert!(!tree.files.iter().any(|f| f.path == "leak.txt"));
    }

    #[tokio::test]
    async fn non_git_workspace_returns_graceful_fallback() {
        let tmp = tempdir().unwrap();
        ensure_thread_workspace_dir(tmp.path(), "th-nogit", None, None)
            .await
            .unwrap();

        let repo = get_workspace_git_repo(tmp.path(), "th-nogit").await.unwrap();
        assert_eq!(repo.branch, "main");
        assert_eq!(repo.commit, "untracked");
        assert!(repo.head_files.is_empty());
        assert!(repo.renamed_from.is_empty());
        assert!(repo.ignored_paths.is_empty());
        assert!(repo.staged_added.is_empty());

        let head = read_workspace_git_head_file(tmp.path(), "th-nogit", "NOTES.md")
            .await
            .unwrap();
        assert!(!head.exists);
        assert!(head.content.is_none());
    }

    #[tokio::test]
    async fn git_repo_status_renames_ignored_and_head_files() {
        let tmp = tempdir().unwrap();
        let root = tmp.path();
        let tid = "th-git";
        let ws = ensure_thread_workspace_dir(root, tid, Some("Initial"), Some("Git Test"))
            .await
            .unwrap();

        git_sync(&ws, &["init", "-b", "main"]);
        git_sync(&ws, &["config", "user.email", "test@misakas.local"]);
        git_sync(&ws, &["config", "user.name", "Misaka Test"]);

        tokio::fs::write(ws.join(".gitignore"), ".misakas/\n*.log\n")
            .await
            .unwrap();
        tokio::fs::write(ws.join("keep.txt"), "v1 keep\n").await.unwrap();
        tokio::fs::write(ws.join("old_name.txt"), "rename me\n")
            .await
            .unwrap();
        tokio::fs::write(ws.join("remove_me.txt"), "gone soon\n")
            .await
            .unwrap();
        git_sync(
            &ws,
            &["add", ".gitignore", "NOTES.md", "keep.txt", "old_name.txt", "remove_me.txt"],
        );
        git_sync(&ws, &["commit", "-m", "initial commit"]);

        // Modify, rename (staged), stage-add, delete, and create ignored log.
        tokio::fs::write(ws.join("keep.txt"), "v2 modified\n")
            .await
            .unwrap();
        git_sync(&ws, &["mv", "old_name.txt", "new_name.txt"]);
        tokio::fs::write(ws.join("added.txt"), "staged new file\n")
            .await
            .unwrap();
        git_sync(&ws, &["add", "added.txt"]);
        tokio::fs::remove_file(ws.join("remove_me.txt"))
            .await
            .unwrap();
        tokio::fs::write(ws.join("run.log"), "ignored output\n")
            .await
            .unwrap();

        let repo = get_workspace_git_repo(root, tid).await.unwrap();
        assert_eq!(repo.branch, "main");
        assert_ne!(repo.commit, "untracked");
        assert_ne!(repo.commit, "unborn");
        assert_eq!(repo.head_files.get("keep.txt").map(String::as_str), Some("v1 keep\n"));
        assert_eq!(
            repo.head_files.get("old_name.txt").map(String::as_str),
            Some("rename me\n")
        );
        assert_eq!(
            repo.head_files.get("remove_me.txt").map(String::as_str),
            Some("gone soon\n")
        );
        assert_eq!(
            repo.renamed_from.get("new_name.txt").map(String::as_str),
            Some("old_name.txt")
        );
        assert_eq!(repo.staged_added, vec!["added.txt".to_string()]);
        assert!(repo.ignored_paths.contains(&".misakas/".to_string()));
        assert!(repo.ignored_paths.contains(&"run.log".to_string()));

        let head_keep = read_workspace_git_head_file(root, tid, "keep.txt")
            .await
            .unwrap();
        assert!(head_keep.exists);
        assert_eq!(head_keep.content.as_deref(), Some("v1 keep\n"));

        let head_added = read_workspace_git_head_file(root, tid, "added.txt")
            .await
            .unwrap();
        assert!(!head_added.exists);
        assert!(head_added.content.is_none());

        assert!(read_workspace_git_head_file(root, tid, ".git/config").await.is_err());
    }
}
