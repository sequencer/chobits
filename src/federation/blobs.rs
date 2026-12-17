//! Content-addressed blob storage, private checkpoint staging, Markdown-aware
//! `misaka-file://` scanning, and peer blob scoping (`docs/server-spec.md` §5.2, §6).

use crate::federation::crypto::sha256_hex;
use crate::federation::types::{AttachmentManifest, FedError, FedResult};
use crate::federation::workspace_fs::{
    open_contained_file_in_root_read, open_contained_workspace_file_read, sanitize_rel_path,
};
use anyhow::{Context, Result};
use axum::body::Bytes;
use opendal::{ErrorKind, Operator, layers::RetryLayer, services};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqlitePool};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_stream::wrappers::ReceiverStream;
use uuid::Uuid;

/// Attachments up to 256 KiB stay inline over JSON; larger ones transfer via `/fed/v1/peer/blobs/{sha256}`.
pub const INLINE_ATTACHMENT_THRESHOLD_BYTES: u64 = 256 * 1024;
/// Default maximum single-blob size (512 MiB) enforced on streaming uploads and fetches.
pub const DEFAULT_MAX_BLOB_BYTES: u64 = 512 * 1024 * 1024;
/// Chunk size (64 KiB) used for streaming blob hashing, OpenDAL transfers, and HTTP responses.
pub const BLOB_STREAM_CHUNK_BYTES: usize = 64 * 1024;
pub const MISAKA_FILE_PREFIX: &str = "misaka-file://";
pub const MISAKA_BLOB_PREFIX: &str = "misaka-blob://sha256/";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MisakaFileRef {
    pub start: usize,
    pub end: usize,
    pub rel_path: String,
}

/// Deterministic workspace directory slug matching `server-spec.md` §6 and `worker-spec.md` §4.1:
/// keeps ASCII `[A-Za-z0-9._-]`, maps `'@'` -> `"_at_"`, maps all other characters -> `'_'`,
/// and rejects `""`, `"."`, `".."`.
pub fn slugify_workspace_key(key: &str) -> FedResult<String> {
    let mut out = String::with_capacity(key.len() + 8);
    for ch in key.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if ch == '@' {
            out.push_str("_at_");
        } else {
            out.push('_');
        }
    }
    if matches!(out.as_str(), "" | "." | "..") {
        return Err(FedError::BadRequest(format!(
            "Invalid workspace key: '{key}'"
        )));
    }
    Ok(out)
}

/// Compatibility helper wrapping [`slugify_workspace_key`].
pub fn conversation_workspace_slug(address: &str) -> String {
    slugify_workspace_key(address).unwrap_or_else(|_| "conversation".to_string())
}

/// Sanitize an arbitrary attachment filename into a safe single basename segment.
pub fn sanitize_attachment_name(raw: &str) -> String {
    let basename = raw
        .rsplit(['/', '\\'])
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let mut clean = String::with_capacity(basename.len());
    for ch in basename.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            clean.push(ch);
        } else {
            clean.push('_');
        }
    }
    let clean = clean.trim_start_matches('.').trim_matches('_');
    let clean = if clean.is_empty() || clean == "." || clean == ".." {
        "attachment.bin"
    } else {
        clean
    };
    if clean.len() <= 120 {
        clean.to_string()
    } else {
        clean.chars().take(120).collect()
    }
}

pub fn format_blob_uri(sha256: &str, name: &str) -> String {
    format!(
        "{MISAKA_BLOB_PREFIX}{}/{}",
        sha256.to_ascii_lowercase(),
        sanitize_attachment_name(name)
    )
}

pub fn guess_media_type(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    match ext.as_deref() {
        Some("txt" | "log") => "text/plain; charset=utf-8",
        Some("md" | "markdown") => "text/markdown; charset=utf-8",
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs") => "application/javascript",
        Some("py") => "text/x-python",
        Some("rs") => "text/x-rust",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("pdf") => "application/pdf",
        Some("tar") => "application/x-tar",
        Some("gz" | "tgz") => "application/gzip",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

/// Compute byte ranges of Markdown fenced code blocks (```` ``` ```` / `~~~`) and inline code spans (`` `...` ``).
pub fn markdown_code_ranges(text: &str) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let bytes = text.as_bytes();
    let mut pos = 0usize;
    let mut fence_char: Option<u8> = None;
    let mut fence_len: usize = 0;
    let mut fence_start: usize = 0;

    // First pass: fenced code blocks line by line.
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map(|rel| pos + rel + 1)
            .unwrap_or(bytes.len());
        let line = &text[line_start..line_end];
        let line_no_nl = line.trim_end_matches(['\r', '\n']);

        let mut spaces = 0usize;
        while spaces < 3 && line_no_nl.as_bytes().get(spaces) == Some(&b' ') {
            spaces += 1;
        }
        let after_indent = &line_no_nl.as_bytes()[spaces..];

        if let Some(fc) = fence_char {
            // Check for closing fence: >= fence_len of fc followed only by spaces/tabs.
            let count = after_indent.iter().take_while(|&&b| b == fc).count();
            if count >= fence_len
                && after_indent[count..]
                    .iter()
                    .all(|&b| matches!(b, b' ' | b'\t'))
            {
                ranges.push((fence_start, line_end));
                fence_char = None;
                fence_len = 0;
            }
        } else if let Some(&first) = after_indent.first()
            && matches!(first, b'`' | b'~')
        {
            let count = after_indent.iter().take_while(|&&b| b == first).count();
            if count >= 3 {
                let info = &after_indent[count..];
                let valid_info = first != b'`' || !info.contains(&b'`');
                if valid_info {
                    fence_char = Some(first);
                    fence_len = count;
                    fence_start = line_start;
                }
            }
        }
        pos = line_end;
    }
    if fence_char.is_some() {
        ranges.push((fence_start, bytes.len()));
    }

    // Second pass: inline code spans outside fenced code blocks.
    let mut idx = 0usize;
    let mut fence_idx = 0usize;
    while idx < bytes.len() {
        while fence_idx < ranges.len() && idx >= ranges[fence_idx].1 {
            fence_idx += 1;
        }
        if fence_idx < ranges.len() && idx >= ranges[fence_idx].0 {
            idx = ranges[fence_idx].1;
            continue;
        }
        if bytes[idx] == b'`' {
            let run_start = idx;
            while idx < bytes.len() && bytes[idx] == b'`' {
                idx += 1;
            }
            let open_len = idx - run_start;
            let limit = if fence_idx < ranges.len() {
                ranges[fence_idx].0
            } else {
                bytes.len()
            };
            let mut search = idx;
            let mut closed_end = None;
            while search < limit {
                if bytes[search] == b'`' {
                    let close_start = search;
                    while search < limit && bytes[search] == b'`' {
                        search += 1;
                    }
                    if search - close_start == open_len {
                        closed_end = Some(search);
                        break;
                    }
                } else {
                    search += 1;
                }
            }
            if let Some(end_pos) = closed_end {
                ranges.push((run_start, end_pos));
                idx = end_pos;
            }
        } else {
            idx += 1;
        }
    }

    ranges.sort_by_key(|r| r.0);
    ranges
}

fn offset_in_ranges(offset: usize, ranges: &[(usize, usize)]) -> bool {
    ranges.iter().any(|&(s, e)| offset >= s && offset < e)
}

/// Extract `misaka-file://<rel_path>` occurrences outside Markdown fenced code blocks and inline code spans.
pub fn extract_misaka_file_refs(text: &str) -> Vec<MisakaFileRef> {
    let code_ranges = markdown_code_ranges(text);
    let mut refs = Vec::new();
    let mut cursor = 0;
    while let Some(offset) = text[cursor..].find(MISAKA_FILE_PREFIX) {
        let start = cursor + offset;
        if offset_in_ranges(start, &code_ranges) {
            cursor = start + MISAKA_FILE_PREFIX.len();
            continue;
        }
        let path_start = start + MISAKA_FILE_PREFIX.len();
        let rest = &text[path_start..];
        let mut rel_end_rel = rest
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '}' | '>' | '"' | '\'' | '`' | ',' | ';')
            })
            .unwrap_or(rest.len());
        while rel_end_rel > 0
            && matches!(
                rest[..rel_end_rel].chars().last(),
                Some('.' | ':' | '?' | '!')
            )
        {
            rel_end_rel -= 1;
        }
        let end = path_start + rel_end_rel;
        refs.push(MisakaFileRef {
            start,
            end,
            rel_path: text[path_start..end].to_string(),
        });
        cursor = end.max(start + MISAKA_FILE_PREFIX.len());
    }
    refs
}

fn validate_relative_workspace_components(raw_rel: &str) -> FedResult<PathBuf> {
    let clean = sanitize_rel_path(raw_rel.strip_prefix(MISAKA_FILE_PREFIX).unwrap_or(raw_rel))?;
    let mut clean_rel = PathBuf::new();
    for comp in Path::new(&clean).components() {
        if let Component::Normal(part) = comp {
            clean_rel.push(part);
        }
    }
    Ok(clean_rel)
}

/// Resolve an existing regular file strictly inside `workspace_root` using `openat2` containment.
pub fn resolve_workspace_file(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    let _file = open_contained_file_in_root_read(workspace_root, &rel.to_string_lossy())?;
    let canon_root = std::fs::canonicalize(workspace_root).map_err(|_| {
        FedError::BadRequest(format!(
            "Workspace file '{}' cannot be resolved because conversation workspace does not exist",
            rel.display()
        ))
    })?;
    let canon_file = std::fs::canonicalize(canon_root.join(&rel)).map_err(|e| {
        FedError::BadRequest(format!("Workspace file '{}' is unreadable: {e}", rel.display()))
    })?;
    Ok(canon_file)
}

/// Resolve and prepare a destination file path strictly inside `workspace_root` for attachment fetch.
pub fn resolve_workspace_dest(workspace_root: &Path, raw_rel: &str) -> FedResult<PathBuf> {
    let rel = validate_relative_workspace_components(raw_rel)?;
    std::fs::create_dir_all(workspace_root).map_err(|e| {
        FedError::Internal(anyhow::anyhow!(
            "Failed to create conversation workspace '{}': {e}",
            workspace_root.display()
        ))
    })?;
    let canon_root = std::fs::canonicalize(workspace_root)
        .map_err(|e| FedError::Internal(anyhow::anyhow!("Failed to canonicalize workspace: {e}")))?;

    let parent_rel = rel.parent().unwrap_or_else(|| Path::new(""));
    let file_name = rel
        .file_name()
        .ok_or_else(|| FedError::BadRequest("Destination path must include a filename".into()))?;
    let mut cur = canon_root.clone();
    for comp in parent_rel.components() {
        if let Component::Normal(part) = comp {
            cur.push(part);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() {
                        return Err(FedError::BadRequest(format!(
                            "Destination path '{}' traverses a symlink",
                            rel.display()
                        )));
                    }
                    if !meta.is_dir() {
                        return Err(FedError::BadRequest(format!(
                            "Destination parent '{}' is not a directory",
                            cur.display()
                        )));
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    std::fs::create_dir(&cur).map_err(|e| FedError::Internal(e.into()))?;
                }
                Err(err) => return Err(FedError::Internal(err.into())),
            }
        }
    }
    let dest = cur.join(file_name);
    if let Ok(meta) = std::fs::symlink_metadata(&dest) {
        if meta.file_type().is_symlink() {
            return Err(FedError::BadRequest(format!(
                "Refusing to overwrite symlink destination '{}'",
                rel.display()
            )));
        }
        if meta.is_dir() {
            return Err(FedError::BadRequest(format!(
                "Destination '{}' is a directory",
                rel.display()
            )));
        }
    }
    Ok(dest)
}

// ---------------------------------------------------------------------------
// Private Blob Staging & Scoped Peer Blob Reads (§5.2, §6)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct StagedWorkspaceFile {
    pub stage_path: PathBuf,
    pub sha256: String,
    pub size_bytes: u64,
    pub media_type: String,
    pub name: String,
    pub rel_path: String,
}

/// Private RAII blob staging directory under `<state_dir>/staging/<attempt_id>/<stage_uuid>`
/// outside `CommittedBlobs` and `sha256/`. Automatically cleaned on drop unless promoted.
#[derive(Debug)]
pub struct PrivateBlobStage {
    stage_dir: PathBuf,
    files: Vec<StagedWorkspaceFile>,
    promoted: bool,
}

impl PrivateBlobStage {
    pub fn new(state_dir: &Path, attempt_id: Uuid) -> FedResult<Self> {
        let stage_dir = state_dir
            .join("staging")
            .join(attempt_id.hyphenated().to_string())
            .join(Uuid::new_v4().hyphenated().to_string());
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&stage_dir)
                .map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Failed to create private staging dir '{}': {e}",
                        stage_dir.display()
                    ))
                })?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(&stage_dir).map_err(|e| {
            FedError::Internal(anyhow::anyhow!(
                "Failed to create private staging dir '{}': {e}",
                stage_dir.display()
            ))
        })?;
        Ok(Self {
            stage_dir,
            files: Vec::new(),
            promoted: false,
        })
    }

    pub fn stage_dir(&self) -> &Path {
        &self.stage_dir
    }

    pub fn files(&self) -> &[StagedWorkspaceFile] {
        &self.files
    }

    pub fn cleanup(&mut self) {
        if self.stage_dir.exists() {
            let _ = std::fs::remove_dir_all(&self.stage_dir);
        }
        self.promoted = true;
    }

    pub fn mark_promoted(&mut self) {
        self.cleanup();
    }
}

impl Drop for PrivateBlobStage {
    fn drop(&mut self) {
        if !self.promoted {
            let _ = std::fs::remove_dir_all(&self.stage_dir);
        }
    }
}

/// Purge interrupted private blob staging artifacts under `<state_dir>/staging` on startup (§8).
pub fn purge_staging_dir(state_dir: &Path) -> Result<()> {
    let staging_root = state_dir.join("staging");
    if staging_root.exists() {
        std::fs::remove_dir_all(&staging_root).with_context(|| {
            format!("Purging staging directory {}", staging_root.display())
        })?;
    }
    Ok(())
}

#[derive(Debug)]
pub struct StagedCheckpointArtifacts {
    pub rewritten_text: String,
    pub stage: PrivateBlobStage,
    pub warnings: Vec<String>,
}

/// Stage valid `misaka-file://` references from a `"completed"` checkpoint privately outside
/// `CommittedBlobs`. Invalid, escaping, missing, symlinked, non-regular, or oversized LLM tokens
/// are skipped non-fatally with warnings and left unrewritten (§5.2, §6).
pub async fn stage_workspace_files_privately(
    state_dir: &Path,
    workspaces_dir: &Path,
    workspace_key: &str,
    attempt_id: Uuid,
    final_text: &str,
    max_blob_bytes: u64,
) -> FedResult<StagedCheckpointArtifacts> {
    let state_dir_owned = state_dir.to_path_buf();
    let workspaces_dir_owned = workspaces_dir.to_path_buf();
    let ws_key_owned = workspace_key.to_owned();
    let text_owned = final_text.to_owned();

    tokio::task::spawn_blocking(move || -> FedResult<StagedCheckpointArtifacts> {
        let mut stage = PrivateBlobStage::new(&state_dir_owned, attempt_id)?;
        let refs = extract_misaka_file_refs(&text_owned);
        if refs.is_empty() {
            return Ok(StagedCheckpointArtifacts {
                rewritten_text: text_owned,
                stage,
                warnings: Vec::new(),
            });
        }

        let mut warnings = Vec::new();
        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        let mut staged_by_rel: BTreeMap<String, StagedWorkspaceFile> = BTreeMap::new();

        for (idx, r) in refs.into_iter().enumerate() {
            if let Some(existing) = staged_by_rel.get(&r.rel_path) {
                replacements.push((
                    r.start,
                    r.end,
                    format_blob_uri(&existing.sha256, &existing.name),
                ));
                continue;
            }

            let mut src_file = match open_contained_workspace_file_read(
                &workspaces_dir_owned,
                &ws_key_owned,
                &r.rel_path,
            ) {
                Ok(f) => f,
                Err(err) => {
                    warnings.push(format!(
                        "Skipped misaka-file://{} ({err})",
                        r.rel_path
                    ));
                    continue;
                }
            };
            let meta = match src_file.metadata() {
                Ok(m) => m,
                Err(err) => {
                    warnings.push(format!(
                        "Skipped misaka-file://{} (metadata error: {err})",
                        r.rel_path
                    ));
                    continue;
                }
            };
            if meta.len() > max_blob_bytes {
                warnings.push(format!(
                    "Skipped misaka-file://{} (exceeds max blob size {} bytes)",
                    r.rel_path, max_blob_bytes
                ));
                continue;
            }

            let stage_path = stage.stage_dir.join(format!("part-{idx}"));
            let mut dst_file = std::fs::File::create(&stage_path).map_err(|e| {
                FedError::Internal(anyhow::anyhow!("Create staging file: {e}"))
            })?;
            let mut hasher = Sha256::new();
            let mut total_bytes = 0u64;
            let mut buf = vec![0u8; BLOB_STREAM_CHUNK_BYTES];
            let mut oversized = false;
            loop {
                let n = src_file.read(&mut buf).map_err(|e| {
                    FedError::Internal(anyhow::anyhow!("Read workspace file '{}': {e}", r.rel_path))
                })?;
                if n == 0 {
                    break;
                }
                total_bytes = total_bytes.saturating_add(n as u64);
                if total_bytes > max_blob_bytes {
                    oversized = true;
                    break;
                }
                hasher.update(&buf[..n]);
                dst_file.write_all(&buf[..n]).map_err(|e| {
                    FedError::Internal(anyhow::anyhow!("Write staging file: {e}"))
                })?;
            }
            drop(dst_file);

            if oversized {
                let _ = std::fs::remove_file(&stage_path);
                warnings.push(format!(
                    "Skipped misaka-file://{} (exceeds max blob size {} bytes)",
                    r.rel_path, max_blob_bytes
                ));
                continue;
            }

            let sha256 = hex::encode(hasher.finalize());
            let name = sanitize_attachment_name(&r.rel_path);
            let media_type = guess_media_type(&name).to_string();
            let staged = StagedWorkspaceFile {
                stage_path,
                sha256: sha256.clone(),
                size_bytes: total_bytes,
                media_type,
                name: name.clone(),
                rel_path: r.rel_path.clone(),
            };
            replacements.push((r.start, r.end, format_blob_uri(&sha256, &name)));
            stage.files.push(staged.clone());
            staged_by_rel.insert(r.rel_path, staged);
        }

        let mut rewritten = text_owned;
        for (start, end, replacement) in replacements.into_iter().rev() {
            rewritten.replace_range(start..end, &replacement);
        }

        Ok(StagedCheckpointArtifacts {
            rewritten_text: rewritten,
            stage,
            warnings,
        })
    })
    .await
    .map_err(|e| FedError::Internal(e.into()))?
}

/// Promote privately staged blobs into `BlobStore` (`sha256/...`) and clean up the staging dir.
pub async fn publish_staged_blobs(
    store: &BlobStore,
    stage: &mut PrivateBlobStage,
    max_blob_bytes: u64,
) -> FedResult<Vec<AttachmentManifest>> {
    let mut manifests = Vec::with_capacity(stage.files.len());
    for file in &stage.files {
        let (sha, size) = store
            .put_file_streaming(&file.stage_path, Some(&file.sha256), max_blob_bytes)
            .await?;
        manifests.push(AttachmentManifest {
            name: file.name.clone(),
            media_type: file.media_type.clone(),
            size_bytes: size,
            sha256: sha,
        });
    }
    stage.mark_promoted();
    Ok(manifests)
}

/// Verify that `sha256` exists in `CommittedBlobs` (`fed_attachments`) AND is referenced by an
/// active or queued outbound attachment manifest addressed to `peer_site` (`GET /fed/v1/peer/blobs/{sha256}`, §6).
pub async fn is_blob_authorized_for_peer(
    pool: &SqlitePool,
    site_id: &str,
    peer_site: &str,
    sha256: &str,
) -> FedResult<bool> {
    let normalized = sha256.trim().to_ascii_lowercase();
    let _ = BlobStore::blob_key(&normalized)?;

    let committed: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM fed_attachments WHERE site_id = $1 AND sha256 = $2",
    )
    .bind(site_id)
    .bind(&normalized)
    .fetch_one(pool)
    .await?;
    if committed == 0 {
        return Ok(false);
    }

    // 1. Check queued/pending outbound items in `fed_outbox` for `peer_site`
    let outbox_rows = sqlx::query(
        "SELECT payload_json FROM fed_outbox
         WHERE site_id = $1 AND target_site = $2 AND status = 'pending'
           AND kind IN ('envelope', 'control')",
    )
    .bind(site_id)
    .bind(peer_site)
    .fetch_all(pool)
    .await?;

    for row in outbox_rows {
        let payload_str: String = row.get(0);
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&payload_str) {
            if json_contains_attachment_sha256(&val, &normalized) {
                return Ok(true);
            }
        }
    }

    // 2. Check active outbound deliveries (`fed_origin_deliveries` + `fed_envelopes`) for `peer_site`
    let env_rows = sqlx::query(
        "SELECT e.envelope_json
         FROM fed_origin_deliveries d
         JOIN fed_envelopes e
           ON e.site_id = d.site_id AND e.origin_site = d.site_id AND e.message_id = d.message_id
         WHERE d.site_id = $1
           AND d.recipient_site = $2
           AND d.status NOT IN ('withdrawn', 'expired', 'rejected')",
    )
    .bind(site_id)
    .bind(peer_site)
    .fetch_all(pool)
    .await?;

    for row in env_rows {
        let env_str: String = row.get(0);
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&env_str) {
            if json_contains_attachment_sha256(&val, &normalized) {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

fn json_contains_attachment_sha256(val: &serde_json::Value, target_sha: &str) -> bool {
    let check_arr = |arr: &Vec<serde_json::Value>| {
        arr.iter().any(|item| {
            item.get("sha256")
                .and_then(|s| s.as_str())
                .is_some_and(|s| s.eq_ignore_ascii_case(target_sha))
        })
    };
    if let Some(arr) = val.get("attachments").and_then(|v| v.as_array())
        && check_arr(arr)
    {
        return true;
    }
    if let Some(arr) = val
        .pointer("/signed_envelope/envelope/attachments")
        .and_then(|v| v.as_array())
        && check_arr(arr)
    {
        return true;
    }
    if let Some(arr) = val
        .pointer("/control/attachments")
        .and_then(|v| v.as_array())
        && check_arr(arr)
    {
        return true;
    }
    false
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "backend", rename_all = "snake_case")]
pub enum BlobStorageConfig {
    Fs {
        root: PathBuf,
    },
    S3 {
        bucket: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        root: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        region: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        access_key_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        secret_access_key: Option<String>,
        #[serde(default)]
        disable_config_load: bool,
    },
    Memory,
}

#[derive(Clone)]
pub struct BlobStore {
    op: Operator,
    backend_name: &'static str,
}

impl BlobStore {
    pub fn from_config(cfg: &BlobStorageConfig) -> Result<Self> {
        let (op, backend_name) = match cfg {
            BlobStorageConfig::Fs { root } => {
                std::fs::create_dir_all(root).with_context(|| {
                    format!("Creating OpenDAL filesystem blob root {}", root.display())
                })?;
                let builder = services::Fs::default().root(&root.to_string_lossy());
                let op = Operator::new(builder)
                    .context("Initializing OpenDAL Fs operator")?;
                (op, "fs")
            }
            BlobStorageConfig::S3 {
                bucket,
                root,
                region,
                endpoint,
                access_key_id,
                secret_access_key,
                disable_config_load,
            } => {
                let _ = rustls::crypto::ring::default_provider().install_default();
                let mut builder = services::S3::default().bucket(bucket);
                if let Some(r) = root.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.root(r);
                }
                if let Some(reg) = region.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.region(reg);
                }
                if let Some(ep) = endpoint.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                    builder = builder.endpoint(ep);
                }
                if let Some(ak) = access_key_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    builder = builder.access_key_id(ak);
                }
                if let Some(sk) = secret_access_key
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    builder = builder.secret_access_key(sk);
                }
                if *disable_config_load {
                    builder = builder.disable_config_load();
                }
                let op = Operator::new(builder)
                    .context("Initializing OpenDAL S3 operator")?
                    .layer(RetryLayer::new());
                (op, "s3")
            }
            BlobStorageConfig::Memory => {
                let op = Operator::new(services::Memory::default())
                    .context("Initializing OpenDAL Memory operator")?;
                (op, "memory")
            }
        };
        Ok(Self { op, backend_name })
    }

    pub fn backend_name(&self) -> &'static str {
        self.backend_name
    }

    /// Validate a SHA-256 hex digest and map it to its immutable CAS path (`sha256/<aa>/<bb>/<hash>`).
    pub fn blob_key(sha256: &str) -> FedResult<String> {
        let lower = sha256.trim().to_ascii_lowercase();
        if lower.len() != 64 || !lower.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(FedError::BadRequest(format!(
                "Invalid SHA-256 digest: '{sha256}'"
            )));
        }
        Ok(format!("sha256/{}/{}/{}", &lower[0..2], &lower[2..4], lower))
    }

    pub async fn exists(&self, sha256: &str) -> FedResult<bool> {
        let key = Self::blob_key(sha256)?;
        self.op
            .exists(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))
    }

    /// Store `bytes` after verifying its SHA-256 matches `sha256` (no-op if already present).
    pub async fn put_verified(&self, sha256: &str, bytes: &[u8]) -> FedResult<()> {
        let expected = sha256.trim().to_ascii_lowercase();
        let actual = sha256_hex(bytes);
        if actual != expected {
            return Err(FedError::BadRequest(format!(
                "Blob SHA-256 mismatch: expected {expected}, got {actual}"
            )));
        }
        let key = Self::blob_key(&expected)?;
        if self
            .op
            .exists(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?
        {
            return Ok(());
        }
        self.op
            .write(&key, bytes.to_vec())
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        Ok(())
    }

    /// Read and integrity-verify a blob by SHA-256, returning `Ok(None)` when absent.
    pub async fn get_verified(&self, sha256: &str) -> FedResult<Option<Vec<u8>>> {
        let expected = sha256.trim().to_ascii_lowercase();
        let key = Self::blob_key(&expected)?;
        match self.op.read(&key).await {
            Ok(buf) => {
                let bytes = buf.to_vec();
                let actual = sha256_hex(&bytes);
                if actual != expected {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Stored blob {key} failed integrity check (expected {expected}, got {actual})"
                    )));
                }
                Ok(Some(bytes))
            }
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(FedError::Internal(err.into())),
        }
    }

    pub async fn delete(&self, sha256: &str) -> FedResult<()> {
        let key = Self::blob_key(sha256)?;
        self.op
            .delete(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))
    }

    /// Return the stored blob length without reading the payload bytes, or `None` if missing.
    pub async fn stat_size(&self, sha256: &str) -> FedResult<Option<u64>> {
        let key = Self::blob_key(sha256)?;
        match self.op.stat(&key).await {
            Ok(meta) => Ok(Some(meta.content_length())),
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
            Err(err) => Err(FedError::Internal(err.into())),
        }
    }

    /// Hash, size-check, deduplicate, and stream a local file into content-addressed storage.
    pub async fn put_file_streaming(
        &self,
        path: &Path,
        expected_sha256: Option<&str>,
        max_bytes: u64,
    ) -> FedResult<(String, u64)> {
        if let Some(exp) = expected_sha256 {
            let _ = Self::blob_key(exp)?;
        }

        let mut file = tokio::fs::File::open(path)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        let mut hasher = Sha256::new();
        let mut total_bytes = 0u64;
        let mut buf = vec![0u8; BLOB_STREAM_CHUNK_BYTES];
        loop {
            let n = file
                .read(&mut buf)
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            if n == 0 {
                break;
            }
            total_bytes = total_bytes
                .checked_add(n as u64)
                .ok_or_else(|| FedError::PayloadTooLarge("Blob size overflow".into()))?;
            if total_bytes > max_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Blob exceeds maximum allowed size of {max_bytes} bytes"
                )));
            }
            hasher.update(&buf[..n]);
        }

        let actual_sha256 = hex::encode(hasher.finalize());
        if let Some(exp) = expected_sha256
            && actual_sha256 != exp
        {
            return Err(FedError::BadRequest(format!(
                "Blob SHA-256 mismatch: expected {exp}, got {actual_sha256}"
            )));
        }

        let key = Self::blob_key(&actual_sha256)?;
        if self.exists(&actual_sha256).await? {
            return Ok((actual_sha256, total_bytes));
        }

        drop(file);
        let mut reader_file = tokio::fs::File::open(path)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        let mut writer = self
            .op
            .writer(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        loop {
            let n = match reader_file.read(&mut buf).await {
                Ok(n) => n,
                Err(e) => {
                    let _ = writer.abort().await;
                    return Err(FedError::Internal(e.into()));
                }
            };
            if n == 0 {
                break;
            }
            if let Err(e) = writer.write(buf[..n].to_vec()).await {
                let _ = writer.abort().await;
                return Err(FedError::Internal(e.into()));
            }
        }
        writer
            .close()
            .await
            .map_err(|e| FedError::Internal(e.into()))?;
        Ok((actual_sha256, total_bytes))
    }

    /// Stream and SHA-256-verify a stored blob directly to `dest_path` using constant memory.
    pub async fn read_to_file_streaming(&self, sha256: &str, dest_path: &Path) -> FedResult<u64> {
        let key = Self::blob_key(sha256)?;
        let Some(total_bytes) = self.stat_size(sha256).await? else {
            return Err(FedError::NotFound(format!("Blob '{sha256}' not found")));
        };
        let reader = self
            .op
            .reader(&key)
            .await
            .map_err(|e| FedError::Internal(e.into()))?;

        let parent = dest_path
            .parent()
            .ok_or_else(|| FedError::BadRequest("Destination path has no parent directory".into()))?;
        let temp = tempfile::NamedTempFile::new_in(parent)
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Create temp output file: {e}")))?;
        let (std_file, temp_path) = temp.into_parts();
        let mut out = tokio::fs::File::from_std(std_file);
        let mut hasher = Sha256::new();
        let mut offset = 0u64;

        let stream_res: FedResult<()> = async {
            while offset < total_bytes {
                let end = (offset + BLOB_STREAM_CHUNK_BYTES as u64).min(total_bytes);
                let chunk = reader
                    .read(offset..end)
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
                let bytes = chunk.to_bytes();
                if bytes.is_empty() {
                    return Err(FedError::Internal(anyhow::anyhow!(
                        "Unexpected EOF streaming blob '{sha256}' at offset {offset}/{total_bytes}"
                    )));
                }
                hasher.update(&bytes);
                out.write_all(&bytes)
                    .await
                    .map_err(|e| FedError::Internal(e.into()))?;
                offset += bytes.len() as u64;
            }
            out.flush()
                .await
                .map_err(|e| FedError::Internal(e.into()))?;
            let actual = hex::encode(hasher.finalize());
            if actual != sha256 {
                return Err(FedError::Internal(anyhow::anyhow!(
                    "Stored blob '{sha256}' failed integrity check on stream (got {actual})"
                )));
            }
            Ok(())
        }
        .await;

        drop(out);
        if let Err(err) = stream_res {
            let _ = temp_path.close();
            return Err(err);
        }

        let dest = dest_path.to_path_buf();
        tokio::task::spawn_blocking(move || temp_path.persist(&dest))
            .await
            .map_err(|e| FedError::Internal(e.into()))?
            .map_err(|e| FedError::Internal(anyhow::anyhow!("Persist materialized file: {e}")))?;

        Ok(total_bytes)
    }

    /// Open a 64 KiB chunk stream for HTTP responses without buffering the blob in memory.
    pub async fn open_chunk_stream(
        &self,
        sha256: &str,
    ) -> FedResult<Option<(u64, ReceiverStream<std::result::Result<Bytes, std::io::Error>>)>> {
        let key = Self::blob_key(sha256)?;
        let Some(total_bytes) = self.stat_size(sha256).await? else {
            return Ok(None);
        };
        let op = self.op.clone();
        let expected = sha256.to_string();
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let reader = match op.reader(&key).await {
                Ok(r) => r,
                Err(err) => {
                    let _ = tx
                        .send(Err(std::io::Error::other(format!(
                            "OpenDAL reader failed for {expected}: {err}"
                        ))))
                        .await;
                    return;
                }
            };
            let mut hasher = Sha256::new();
            let mut offset = 0u64;
            while offset < total_bytes {
                let end = (offset + BLOB_STREAM_CHUNK_BYTES as u64).min(total_bytes);
                match reader.read(offset..end).await {
                    Ok(chunk) => {
                        let bytes = chunk.to_bytes();
                        if bytes.is_empty() {
                            let _ = tx
                                .send(Err(std::io::Error::new(
                                    std::io::ErrorKind::UnexpectedEof,
                                    format!("Unexpected EOF reading blob {expected}"),
                                )))
                                .await;
                            return;
                        }
                        hasher.update(&bytes);
                        offset += bytes.len() as u64;
                        if tx.send(Ok(bytes)).await.is_err() {
                            return;
                        }
                    }
                    Err(err) => {
                        let _ = tx
                            .send(Err(std::io::Error::other(format!(
                                "OpenDAL read failed for {expected}: {err}"
                            ))))
                            .await;
                        return;
                    }
                }
            }
            let actual = hex::encode(hasher.finalize());
            if actual != expected {
                let _ = tx
                    .send(Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!("Stored blob {expected} integrity mismatch (got {actual})"),
                    )))
                    .await;
            }
        });

        Ok(Some((total_bytes, ReceiverStream::new(rx))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::db::FedDb;

    async fn exercise_store(store: &BlobStore) {
        let data = b"misakas opendal payload".to_vec();
        let hash = sha256_hex(&data);
        assert!(!store.exists(&hash).await.unwrap());
        assert!(store.get_verified(&hash).await.unwrap().is_none());
        assert_eq!(store.stat_size(&hash).await.unwrap(), None);

        store.put_verified(&hash, &data).await.unwrap();
        store.put_verified(&hash, &data).await.unwrap();
        assert!(store.exists(&hash).await.unwrap());
        assert_eq!(store.stat_size(&hash).await.unwrap(), Some(data.len() as u64));
        assert_eq!(store.get_verified(&hash).await.unwrap().as_deref(), Some(data.as_slice()));

        let temp_src_dir = tempfile::tempdir().unwrap();
        let big_src = temp_src_dir.path().join("big.bin");
        let big_payload: Vec<u8> = (0..(200 * 1024 + 17)).map(|i| (i % 251) as u8).collect();
        std::fs::write(&big_src, &big_payload).unwrap();
        let (big_hash, big_len) = store
            .put_file_streaming(&big_src, None, 1024 * 1024)
            .await
            .unwrap();
        assert_eq!(big_len, big_payload.len() as u64);
        assert_eq!(big_hash, sha256_hex(&big_payload));

        let big_dest = temp_src_dir.path().join("downloaded.bin");
        let copied = store.read_to_file_streaming(&big_hash, &big_dest).await.unwrap();
        assert_eq!(copied, big_payload.len() as u64);
        assert_eq!(std::fs::read(&big_dest).unwrap(), big_payload);

        assert!(matches!(
            store.put_file_streaming(&big_src, None, 1024).await,
            Err(FedError::PayloadTooLarge(_))
        ));

        let wrong_hash = "0".repeat(64);
        assert!(matches!(
            store.put_verified(&wrong_hash, &data).await,
            Err(FedError::BadRequest(_))
        ));

        assert!(matches!(
            BlobStore::blob_key("../etc/passwd"),
            Err(FedError::BadRequest(_))
        ));
        assert!(matches!(
            BlobStore::blob_key(&"z".repeat(64)),
            Err(FedError::BadRequest(_))
        ));

        store.delete(&hash).await.unwrap();
        store.delete(&big_hash).await.unwrap();
        assert!(!store.exists(&hash).await.unwrap());
    }

    #[test]
    fn slugify_and_markdown_aware_scanner() {
        assert_eq!(slugify_workspace_key("coder@site-a").unwrap(), "coder_at_site-a");
        assert!(slugify_workspace_key("").is_err());
        assert!(slugify_workspace_key(".").is_err());
        assert!(slugify_workspace_key("..").is_err());

        let md = concat!(
            "Real ref: misaka-file://out/a.txt and [b](misaka-file://sub/b.md).\n",
            "Inline `misaka-file://ignored/inline.txt` and ``misaka-file://ignored/double.txt``.\n",
            "```rust\n",
            "let s = \"misaka-file://ignored/fenced.txt\";\n",
            "```\n",
            "~~~\n",
            "misaka-file://ignored/tilde.txt\n",
            "~~~\n",
            "Trailing ref: misaka-file://c.log.\n"
        );
        let refs = extract_misaka_file_refs(md);
        let paths: Vec<&str> = refs.iter().map(|r| r.rel_path.as_str()).collect();
        assert_eq!(paths, vec!["out/a.txt", "sub/b.md", "c.log"]);
    }

    #[tokio::test]
    async fn private_staging_is_non_fatal_and_cleans_on_drop_and_startup() {
        let tmp = tempfile::tempdir().unwrap();
        let state_dir = tmp.path().join("state");
        let workspaces_dir = tmp.path().join("workspaces");
        let ws = workspaces_dir.join("th-1");
        std::fs::create_dir_all(ws.join("out")).unwrap();
        std::fs::write(ws.join("out/ok.txt"), b"hello artifact").unwrap();

        let attempt_id = Uuid::new_v4();
        let staged = stage_workspace_files_privately(
            &state_dir,
            &workspaces_dir,
            "th-1",
            attempt_id,
            "Valid misaka-file://out/ok.txt, invalid misaka-file://../escape.txt, missing misaka-file://nope.txt, `misaka-file://out/ok.txt`.",
            DEFAULT_MAX_BLOB_BYTES,
        )
        .await
        .unwrap();

        assert_eq!(staged.stage.files().len(), 1);
        assert_eq!(staged.warnings.len(), 2);
        assert!(staged.rewritten_text.contains("misaka-blob://sha256/"));
        assert!(staged.rewritten_text.contains("misaka-file://../escape.txt"));
        assert!(staged.rewritten_text.contains("`misaka-file://out/ok.txt`"));
        let stage_dir = staged.stage.stage_dir().to_path_buf();
        assert!(stage_dir.exists());

        // Dropping unpromoted stage removes staging directory automatically
        drop(staged);
        assert!(!stage_dir.exists());

        // Now test promotion + startup purge
        let mut staged2 = stage_workspace_files_privately(
            &state_dir,
            &workspaces_dir,
            "th-1",
            Uuid::new_v4(),
            "Promote misaka-file://out/ok.txt",
            DEFAULT_MAX_BLOB_BYTES,
        )
        .await
        .unwrap();
        let store = BlobStore::from_config(&BlobStorageConfig::Fs {
            root: state_dir.join("blobs"),
        })
        .unwrap();
        let manifests = publish_staged_blobs(&store, &mut staged2.stage, DEFAULT_MAX_BLOB_BYTES)
            .await
            .unwrap();
        assert_eq!(manifests.len(), 1);
        assert!(store.exists(&manifests[0].sha256).await.unwrap());

        std::fs::create_dir_all(state_dir.join("staging/leftover")).unwrap();
        purge_staging_dir(&state_dir).unwrap();
        assert!(!state_dir.join("staging").exists());
    }

    #[tokio::test]
    async fn peer_blob_scoping_checks_committed_and_target_peer() {
        let tmp = tempfile::tempdir().unwrap();
        let db = FedDb::open(tmp.path().join("s.db").to_str().unwrap())
            .await
            .unwrap();
        let sha_a = sha256_hex(b"blob-a");
        let sha_b = sha256_hex(b"blob-b");

        sqlx::query(
            "INSERT INTO fed_attachments (site_id, sha256, media_type, size_bytes) VALUES ('site-a', $1, 'text/plain', 6), ('site-a', $2, 'text/plain', 6)",
        )
        .bind(&sha_a)
        .bind(&sha_b)
        .execute(db.pool())
        .await
        .unwrap();

        let outbox_payload = serde_json::json!({
            "signed_envelope": {
                "envelope": {
                    "attachments": [{ "name": "a.txt", "media_type": "text/plain", "size_bytes": 6, "sha256": sha_a }]
                }
            }
        });
        sqlx::query(
            "INSERT INTO fed_outbox (id, site_id, kind, target_site, target_recipient, message_id, payload_json, status)
             VALUES ('o1', 'site-a', 'envelope', 'site-b', 'r@site-b~11111111-1111-4111-8111-111111111111', 'm1', $1, 'pending')",
        )
        .bind(outbox_payload.to_string())
        .execute(db.pool())
        .await
        .unwrap();

        assert!(
            is_blob_authorized_for_peer(db.pool(), "site-a", "site-b", &sha_a)
                .await
                .unwrap()
        );
        // Cross-tenant site-c MUST NOT see site-b's blob
        assert!(
            !is_blob_authorized_for_peer(db.pool(), "site-a", "site-c", &sha_a)
                .await
                .unwrap()
        );
        // Unreferenced blob sha_b MUST NOT be served
        assert!(
            !is_blob_authorized_for_peer(db.pool(), "site-a", "site-b", &sha_b)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn memory_and_fs_stores_verify_and_dedup() {
        let mem = BlobStore::from_config(&BlobStorageConfig::Memory).unwrap();
        assert_eq!(mem.backend_name(), "memory");
        exercise_store(&mem).await;

        let dir = tempfile::tempdir().unwrap();
        let fs_store = BlobStore::from_config(&BlobStorageConfig::Fs {
            root: dir.path().join("blobs"),
        })
        .unwrap();
        assert_eq!(fs_store.backend_name(), "fs");
        exercise_store(&fs_store).await;
    }
}
