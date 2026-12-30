//! Local in-process implementation of the Workspace Service boundary (`docs/server-spec.md` §§7.3–7.4).
//!
//! Owns the workspaces root directory, per-UUID workspace locks, staged checkout/scratch
//! preparation and atomic publication, repository probes, contained filesystem CRUD/streaming,
//! abandoned staging cleanup, and optional preview runtime supervision.
//! Never communicates with or depends on the Share Server.

use crate::preview::PreviewManager;
use crate::repositories;
use crate::workspace_fs::{self, WorkspaceFileDto, WorkspaceGitRepoDto, WorkspaceTreeDto};
use chobits_protocol::blobs::{
    BLOB_STREAM_CHUNK_BYTES, ByteRangeSlice, ParsedByteRange, resolve_http_byte_range,
};
use chobits_protocol::service_boundaries::{
    BoxFuture, DirIdentity, GitCredentials, PrepareCheckoutSpec, PrepareWorkspaceOutcome,
    ProbeRepositoryReq, ProbeRepositoryResp, ServiceReadyState, StagedWorkspaceCheckout,
    WorkspaceBinaryCreateResp, WorkspaceBinaryReadStream, WorkspaceGitCloneReq,
    WorkspaceGitCloneResp, WorkspaceGitFetchReq, WorkspaceGitFetchResp, WorkspaceGitPushReq,
    WorkspaceGitPushResp, WorkspaceService,
};
use chobits_protocol::types::{FedError, FedResult};

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const STAGE_PREFIX: &str = ".init-stage-";

/// Outcome of opening a raw workspace file stream with an optional RFC 9110 `Range` header.
pub enum WorkspaceBinaryRangeStream {
    Full(WorkspaceBinaryReadStream),
    Partial {
        stream: WorkspaceBinaryReadStream,
        slice: ByteRangeSlice,
    },
    Unsatisfiable {
        size_bytes: u64,
        etag: String,
    },
}

/// In-process Workspace Service backed by a local filesystem root (`<workspaces_dir>`).
#[derive(Clone)]
pub struct LocalWorkspaceService {
    workspaces_dir: PathBuf,
    locks: Arc<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    git_locks: Arc<Mutex<HashMap<(String, String), Arc<tokio::sync::Mutex<()>>>>>,
    in_flight_stages: Arc<Mutex<HashMap<(String, String), StagedWorkspaceCheckout>>>,
    previews: Option<Arc<PreviewManager>>,
}

impl LocalWorkspaceService {
    /// Construct a `LocalWorkspaceService` without creating `workspaces_dir`.
    /// Call [`Self::ensure_root_dir`] at workspace service startup (or use
    /// [`Self::new_with_auto_create`]) to provision the root directory.
    pub fn new(workspaces_dir: PathBuf) -> Self {
        Self {
            workspaces_dir,
            locks: Arc::new(Mutex::new(HashMap::new())),
            git_locks: Arc::new(Mutex::new(HashMap::new())),
            in_flight_stages: Arc::new(Mutex::new(HashMap::new())),
            previews: None,
        }
    }

    /// Construct a `LocalWorkspaceService` and optionally create `workspaces_dir` (`0700`)
    /// during workspace service startup (for single-process/test setups).
    pub fn new_with_auto_create(
        workspaces_dir: PathBuf,
        auto_create: bool,
    ) -> std::io::Result<Self> {
        let svc = Self::new(workspaces_dir);
        if auto_create {
            svc.ensure_root_dir()?;
        }
        Ok(svc)
    }

    /// Attach an optional preview runtime manager supervised by the Workspace Service.
    pub fn with_previews(mut self, previews: Option<Arc<PreviewManager>>) -> Self {
        self.previews = previews;
        self
    }

    pub fn previews(&self) -> Option<&Arc<PreviewManager>> {
        self.previews.as_ref()
    }

    pub fn workspaces_dir(&self) -> &Path {
        &self.workspaces_dir
    }

    /// Explicitly create `workspaces_dir` with mode `0700` on workspace service startup.
    pub fn ensure_root_dir(&self) -> std::io::Result<()> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&self.workspaces_dir)
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&self.workspaces_dir)
        }
    }

    /// Acquire or create the per-workspace-UUID serialization lock owned by the Workspace Service.
    pub fn workspace_lock(&self, workspace_id: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry(workspace_id.to_owned())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    /// Acquire or create a per-`(workspace_id, dir)` Git operation lock so slow network
    /// `clone`/`fetch`/`push` operations serialize per repo without head-of-line blocking
    /// workspace file reads or Monaco Editor access.
    pub fn repo_git_lock(&self, workspace_id: &str, dir: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.git_locks.lock().unwrap_or_else(|e| e.into_inner());
        map.entry((workspace_id.to_owned(), dir.trim().to_ascii_lowercase()))
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    }

    async fn require_root_available(&self) -> FedResult<()> {
        match tokio::fs::metadata(&self.workspaces_dir).await {
            Ok(meta) if meta.is_dir() => Ok(()),
            _ => Err(FedError::aigis_unavailable(
                "Workspace root directory is unavailable",
            )),
        }
    }
}

fn validate_dir_token(label: &str, token: &str) -> FedResult<()> {
    if token.is_empty()
        || matches!(token, "." | "..")
        || !token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(FedError::BadRequest(format!("Invalid {label}: '{token}'")));
    }
    Ok(())
}

fn final_dir_name(workspace_id: &str) -> FedResult<String> {
    validate_dir_token("workspace_id", workspace_id)?;
    Ok(workspace_id.to_owned())
}

fn stage_dir_name(workspace_id: &str, preparation_id: &str) -> FedResult<String> {
    validate_dir_token("workspace_id", workspace_id)?;
    validate_dir_token("preparation_id", preparation_id)?;
    Ok(format!("{STAGE_PREFIX}{workspace_id}-{preparation_id}"))
}

fn remove_path_if_present(path: &Path) -> FedResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                std::fs::remove_file(path).map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Removing leftover staging entry '{}': {e}",
                        path.display()
                    ))
                })
            } else {
                std::fs::remove_dir_all(path).map_err(|e| {
                    FedError::Internal(anyhow::anyhow!(
                        "Removing leftover staging directory '{}': {e}",
                        path.display()
                    ))
                })
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(FedError::Internal(anyhow::anyhow!(
            "Inspecting staging path '{}': {err}",
            path.display()
        ))),
    }
}

/// Match a directory against a persisted preparation identity on the current
/// `<workspaces_dir>` filesystem (`server-spec.md` §7.4).
///
/// Checking `actual.dev == current_root_dev` prevents cross-mount substitution,
/// while matching `actual.ino == recorded.ino` tolerates kernel `st_dev`
/// renumbering across host reboots or mount namespaces.
fn matches_recorded_dir_identity(
    actual: DirIdentity,
    recorded: DirIdentity,
    current_root_dev: u64,
) -> bool {
    actual.dev == current_root_dev && actual.ino == recorded.ino
}

fn cleanup_temp_uploads_in_workspace(ws_dir: &Path) {
    const MAX_DIRS: usize = 4096;
    let mut queue = VecDeque::new();
    queue.push_back(ws_dir.to_path_buf());
    let mut visited = 0usize;

    while let Some(dir) = queue.pop_front() {
        if visited >= MAX_DIRS {
            break;
        }
        visited += 1;
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry_res in rd {
            let Ok(entry) = entry_res else {
                continue;
            };
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                if name == ".git" {
                    continue;
                }
                if name.starts_with(repositories::CLONE_STAGE_PREFIX) {
                    let _ = std::fs::remove_dir_all(entry.path());
                    continue;
                }
                queue.push_back(entry.path());
            } else if ft.is_file() && workspace_fs::is_temp_upload_file(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

impl LocalWorkspaceService {
    pub async fn read_binary_file_range(
        &self,
        workspace_id: String,
        rel_path: String,
        range_header: Option<&str>,
        if_range_header: Option<&str>,
        include_body: bool,
    ) -> FedResult<WorkspaceBinaryRangeStream> {
        self.require_root_available().await?;
        // Hold per-workspace lock ONLY while opening the `openat2`-contained file handle;
        // release it before SHA-256 ETag hashing and range streaming so large media reads
        // cannot head-of-line block concurrent file listings, editor reads, or Git status.
        let (file, clean_rel) = {
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::open_contained_workspace_binary_handle(
                &self.workspaces_dir,
                &workspace_id,
                &rel_path,
            )
            .await?
        };
        let opened = workspace_fs::hash_and_rewind_opened_workspace_file(file, clean_rel).await?;

        let clean_rel = opened.clean_rel;
        let size_bytes = opened.size_bytes;
        let etag = opened.etag;
        let parsed = resolve_http_byte_range(range_header, if_range_header, Some(&etag), size_bytes);
        if matches!(parsed, ParsedByteRange::Unsatisfiable) {
            return Ok(WorkspaceBinaryRangeStream::Unsatisfiable { size_bytes, etag });
        }

        let (start_offset, read_len, partial_slice) = match parsed {
            ParsedByteRange::Full => (0, size_bytes, None),
            ParsedByteRange::Partial(slice) => (slice.start, slice.len(), Some(slice)),
            ParsedByteRange::Unsatisfiable => unreachable!(),
        };

        let rx = if !include_body {
            drop(opened.file);
            let (_tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(1);
            rx
        } else {
            let mut async_file = tokio::fs::File::from_std(opened.file);
            let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, std::io::Error>>(4);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncSeekExt};
                if start_offset > 0
                    && let Err(err) = async_file.seek(std::io::SeekFrom::Start(start_offset)).await
                {
                    let _ = tx.send(Err(err)).await;
                    return;
                }
                let mut remaining = read_len;
                let mut buf = vec![0u8; BLOB_STREAM_CHUNK_BYTES];
                while remaining > 0 {
                    let to_read = (remaining as usize).min(buf.len());
                    match async_file.read(&mut buf[..to_read]).await {
                        Ok(0) => break,
                        Ok(n) => {
                            remaining = remaining.saturating_sub(n as u64);
                            if tx
                                .send(Ok(Bytes::copy_from_slice(&buf[..n])))
                                .await
                                .is_err()
                            {
                                return;
                            }
                        }
                        Err(err) => {
                            let _ = tx.send(Err(err)).await;
                            return;
                        }
                    }
                }
            });
            rx
        };

        let stream = WorkspaceBinaryReadStream {
            clean_rel,
            size_bytes,
            etag,
            rx,
        };
        Ok(match partial_slice {
            Some(slice) => WorkspaceBinaryRangeStream::Partial { stream, slice },
            None => WorkspaceBinaryRangeStream::Full(stream),
        })
    }
}

impl WorkspaceService for LocalWorkspaceService {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async move {
            match tokio::fs::metadata(&self.workspaces_dir).await {
                Ok(meta) if meta.is_dir() => ServiceReadyState::Ok,
                _ => ServiceReadyState::Unavailable,
            }
        })
    }

    fn stage_or_reconcile_preparation(
        &self,
        spec: PrepareCheckoutSpec,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<PrepareWorkspaceOutcome>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let final_name = final_dir_name(&spec.workspace_id)?;
            let stage_name = stage_dir_name(&spec.workspace_id, &spec.preparation_id)?;
            let final_path = self.workspaces_dir.join(&final_name);
            let stage_path = self.workspaces_dir.join(&stage_name);

            let lock = self.workspace_lock(&spec.workspace_id);
            let _guard = lock.lock().await;

            // Inspect current root, final & stage directories without following symlinks.
            let root_path_check = self.workspaces_dir.clone();
            let final_path_check = final_path.clone();
            let stage_path_check = stage_path.clone();
            let (root_check, final_check, stage_check) = tokio::task::spawn_blocking(move || {
                (
                    workspace_fs::dir_identity(&root_path_check),
                    workspace_fs::dir_identity(&final_path_check),
                    workspace_fs::dir_identity(&stage_path_check),
                )
            })
            .await
            .map_err(|e| FedError::Internal(e.into()))?;

            let current_root_dev = match root_check? {
                Some(id) => id.dev,
                None => {
                    return Err(FedError::aigis_unavailable(
                        "Workspace root directory is unavailable",
                    ));
                }
            };

            let final_id = match final_check {
                Ok(id) => id,
                Err(FedError::Conflict { message, .. }) => {
                    return Ok(PrepareWorkspaceOutcome::Conflict { message });
                }
                Err(err) => return Err(err),
            };

            // Case 1: Previously initialized workspace MUST already exist; never recreate an empty tree.
            if spec.previously_initialized {
                return match final_id {
                    Some(identity) => Ok(PrepareWorkspaceOutcome::Published {
                        identity,
                        resolved_ref: spec.recorded_ref,
                        verified_commit: spec.recorded_commit,
                    }),
                    None => Ok(PrepareWorkspaceOutcome::Conflict {
                        message: format!(
                            "Previously initialized workspace '{}' is missing on disk; refusing to recreate an empty tree",
                            spec.workspace_id
                        ),
                    }),
                };
            }

            // Case 2: Recorded `staged` preparation with a persisted directory identity.
            if spec.recorded_state.as_deref() == Some("staged")
                && let Some(exp_id) = spec.recorded_staged_identity
            {
                if let Some(actual_final_id) = final_id {
                    if matches_recorded_dir_identity(actual_final_id, exp_id, current_root_dev) {
                        // Reply was lost after atomic publication; completes even if tree later changed or host rebooted.
                        return Ok(PrepareWorkspaceOutcome::Published {
                            identity: actual_final_id,
                            resolved_ref: spec.recorded_ref,
                            verified_commit: spec.recorded_commit,
                        });
                    }
                    return Ok(PrepareWorkspaceOutcome::Conflict {
                        message: format!(
                            "Workspace '{}' final directory identity ({}:{}) conflicts with recorded staged identity ({}:{}, root_dev={}); preserving existing files",
                            spec.workspace_id,
                            actual_final_id.dev,
                            actual_final_id.ino,
                            exp_id.dev,
                            exp_id.ino,
                            current_root_dev
                        ),
                    });
                }

                match stage_check {
                    Ok(Some(actual_stage_id))
                        if matches_recorded_dir_identity(
                            actual_stage_id,
                            exp_id,
                            current_root_dev,
                        ) =>
                    {
                        return Ok(PrepareWorkspaceOutcome::Staged(StagedWorkspaceCheckout {
                            workspace_id: spec.workspace_id,
                            preparation_id: spec.preparation_id,
                            staged_identity: actual_stage_id,
                            resolved_ref: spec.recorded_ref,
                            verified_commit: spec.recorded_commit,
                        }));
                    }
                    Ok(Some(actual_stage_id)) => {
                        return Ok(PrepareWorkspaceOutcome::Conflict {
                            message: format!(
                                "Workspace '{}' staged directory identity ({}:{}) conflicts with recorded staged identity ({}:{}, root_dev={}); preserving files",
                                spec.workspace_id,
                                actual_stage_id.dev,
                                actual_stage_id.ino,
                                exp_id.dev,
                                exp_id.ino,
                                current_root_dev
                            ),
                        });
                    }
                    Err(FedError::Conflict { message, .. }) => {
                        return Ok(PrepareWorkspaceOutcome::Conflict { message });
                    }
                    Err(err) => return Err(err),
                    Ok(None) => {
                        // Neither final nor staged directory exists on disk; fall through to fresh staging.
                    }
                }
            }

            // Case 3: Final directory already exists when never initialized and no matching `staged` record.
            if let Some(actual_final_id) = final_id {
                if spec.recorded_staged_identity.is_some_and(|exp| {
                    matches_recorded_dir_identity(actual_final_id, exp, current_root_dev)
                }) {
                    return Ok(PrepareWorkspaceOutcome::Published {
                        identity: actual_final_id,
                        resolved_ref: spec.recorded_ref,
                        verified_commit: spec.recorded_commit,
                    });
                }
                return Ok(PrepareWorkspaceOutcome::Conflict {
                    message: format!(
                        "Workspace '{}' directory already exists with unverified identity ({}:{}); preserving existing files",
                        spec.workspace_id, actual_final_id.dev, actual_final_id.ino
                    ),
                });
            }

            // Case 3b: Converge concurrent first-use callers that entered with a stale `preparing`
            // snapshot while an earlier caller for the exact same `(workspace_id, preparation_id)`
            // just finished staging and is recording/publishing it.
            let stage_key = (spec.workspace_id.clone(), spec.preparation_id.clone());
            let cached_stage = self
                .in_flight_stages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&stage_key)
                .cloned();
            if let Some(cached) = cached_stage
                && let Ok(Some(actual_stage_id)) = stage_check
                && matches_recorded_dir_identity(
                    actual_stage_id,
                    cached.staged_identity,
                    current_root_dev,
                )
            {
                return Ok(PrepareWorkspaceOutcome::Staged(cached));
            }

            // Case 4: Fresh staging. Discard ONLY this preparation's private staging directory if present.
            let stage_cleanup = stage_path.clone();
            tokio::task::spawn_blocking(move || remove_path_if_present(&stage_cleanup))
                .await
                .map_err(|e| FedError::Internal(e.into()))??;

            // Every thread workspace initializes as a clean empty `0700` scratchpad directory;
            // repositories are cloned into `<workspace_id>/<dir>` via `git_clone_repo`.
            let _ = credentials;
            let stage_for_create = stage_path.clone();
            let staged_identity =
                tokio::task::spawn_blocking(move || -> FedResult<DirIdentity> {
                    workspace_fs::create_dir_0700_single(&stage_for_create)?;
                    workspace_fs::dir_identity(&stage_for_create)?.ok_or_else(|| {
                        FedError::Internal(anyhow::anyhow!(
                            "Newly staged scratch directory '{}' disappeared",
                            stage_for_create.display()
                        ))
                    })
                })
                .await
                .map_err(|e| FedError::Internal(e.into()))??;

            let staged = StagedWorkspaceCheckout {
                workspace_id: spec.workspace_id,
                preparation_id: spec.preparation_id,
                staged_identity,
                resolved_ref: None,
                verified_commit: None,
            };
            self.in_flight_stages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(stage_key, staged.clone());
            Ok(PrepareWorkspaceOutcome::Staged(staged))
        })
    }

    fn publish_staged_preparation(
        &self,
        workspace_id: String,
        preparation_id: String,
        expected_identity: DirIdentity,
    ) -> BoxFuture<'_, FedResult<DirIdentity>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let final_name = final_dir_name(&workspace_id)?;
            let stage_name = stage_dir_name(&workspace_id, &preparation_id)?;
            let root = self.workspaces_dir.clone();
            let final_path = root.join(&final_name);
            let stage_path = root.join(&stage_name);

            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            let stage_key = (workspace_id.clone(), preparation_id.clone());

            let published = tokio::task::spawn_blocking(move || -> FedResult<DirIdentity> {
                let current_root_dev = workspace_fs::dir_identity(&root)?
                    .ok_or_else(|| {
                        FedError::aigis_unavailable("Workspace root directory is unavailable")
                    })?
                    .dev;

                // Idempotent completion if already atomically published with matching inode on current root device.
                if let Some(actual_final_id) = workspace_fs::dir_identity(&final_path)? {
                    if matches_recorded_dir_identity(actual_final_id, expected_identity, current_root_dev) {
                        return Ok(actual_final_id);
                    }
                    return Err(FedError::conflict(format!(
                        "Workspace '{workspace_id}' final directory already exists with different identity ({}:{}, expected {}:{}, root_dev={})",
                        actual_final_id.dev,
                        actual_final_id.ino,
                        expected_identity.dev,
                        expected_identity.ino,
                        current_root_dev
                    )));
                }

                // Verify staged directory exists on current root device and matches the persisted inode.
                let Some(actual_stage_id) = workspace_fs::dir_identity(&stage_path)? else {
                    return Err(FedError::conflict(format!(
                        "Staged directory for workspace '{workspace_id}' preparation '{preparation_id}' is missing"
                    )));
                };
                if !matches_recorded_dir_identity(actual_stage_id, expected_identity, current_root_dev) {
                    return Err(FedError::conflict(format!(
                        "Staged directory identity mismatch for workspace '{workspace_id}' preparation '{preparation_id}': found {}:{}, expected {}:{}, root_dev={}",
                        actual_stage_id.dev,
                        actual_stage_id.ino,
                        expected_identity.dev,
                        expected_identity.ino,
                        current_root_dev
                    )));
                }

                // Atomically publish without replacing any destination entry (`RENAME_NOREPLACE`).
                workspace_fs::rename_dir_noreplace(&root, &stage_name, &final_name)?;

                // Confirm post-publication identity matches the exact staged directory on current root device.
                let published_id = workspace_fs::dir_identity(&final_path)?.ok_or_else(|| {
                    FedError::Internal(anyhow::anyhow!(
                        "Published workspace '{workspace_id}' disappeared immediately after rename"
                    ))
                })?;
                if !matches_recorded_dir_identity(published_id, expected_identity, current_root_dev) {
                    return Err(FedError::conflict(format!(
                        "Post-publication identity mismatch for workspace '{workspace_id}': found {}:{}, expected {}:{}, root_dev={}",
                        published_id.dev,
                        published_id.ino,
                        expected_identity.dev,
                        expected_identity.ino,
                        current_root_dev
                    )));
                }
                Ok(published_id)
            })
            .await
            .map_err(|e| FedError::Internal(e.into()))??;

            self.in_flight_stages
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&stage_key);
            Ok(published)
        })
    }

    fn inspect_workspace_dir(
        &self,
        workspace_id: String,
    ) -> BoxFuture<'_, FedResult<Option<DirIdentity>>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let final_name = final_dir_name(&workspace_id)?;
            let final_path = self.workspaces_dir.join(final_name);
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            tokio::task::spawn_blocking(move || workspace_fs::dir_identity(&final_path))
                .await
                .map_err(|e| FedError::Internal(e.into()))?
        })
    }

    fn probe_repository(
        &self,
        req: ProbeRepositoryReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<ProbeRepositoryResp>> {
        Box::pin(async move {
            self.require_root_available().await?;
            repositories::probe_remote_with_credential(
                &req.repo_url,
                credentials.unwrap_or(GitCredentials::Anonymous),
            )
            .await
        })
    }

    fn list_tree(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceTreeDto>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::list_workspace_tree(&self.workspaces_dir, &workspace_id).await
        })
    }

    fn list_paths(&self, workspace_id: String) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::list_workspace_paths(&self.workspaces_dir, &workspace_id).await
        })
    }

    fn read_text_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceFileDto>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::read_workspace_file(&self.workspaces_dir, &workspace_id, &rel_path).await
        })
    }

    fn read_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryReadStream>> {
        Box::pin(async move {
            match self
                .read_binary_file_range(workspace_id, rel_path, None, None, true)
                .await?
            {
                WorkspaceBinaryRangeStream::Full(stream) => Ok(stream),
                WorkspaceBinaryRangeStream::Partial { stream, .. } => Ok(stream),
                WorkspaceBinaryRangeStream::Unsatisfiable { .. } => {
                    Err(FedError::Internal(anyhow::anyhow!(
                        "Unexpected Unsatisfiable result for full binary read"
                    )))
                }
            }
        })
    }

    fn create_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
        max_bytes: u64,
        declared_len: Option<u64>,
        declared_sha256: Option<String>,
        mut chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryCreateResp>> {
        Box::pin(async move {
            use tokio::io::AsyncWriteExt;

            self.require_root_available().await?;
            let clean_rel = workspace_fs::sanitize_rel_path(&rel_path)?;

            if let Some(len) = declared_len
                && len > max_bytes
            {
                return Err(FedError::PayloadTooLarge(format!(
                    "Workspace upload exceeds max_workspace_upload_bytes ({max_bytes})"
                )));
            }
            let declared_sha = declared_sha256
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());

            let ws_dir = self.workspaces_dir.clone();
            let ws_id_clone = workspace_id.clone();
            let clean_rel_clone = clean_rel.clone();
            let (stage, std_file) = tokio::task::spawn_blocking(move || {
                workspace_fs::begin_staged_workspace_upload(&ws_dir, &ws_id_clone, &clean_rel_clone)
            })
            .await
            .map_err(|e| FedError::Internal(e.into()))??;

            let mut async_file = tokio::fs::File::from_std(std_file);
            let mut hasher = Sha256::new();
            let mut detector = workspace_fs::Utf8BinaryDetector::new();
            let mut total_bytes: u64 = 0;

            while let Some(chunk_res) = chunks.recv().await {
                let chunk = chunk_res.map_err(|e| {
                    FedError::BadRequest(format!("Workspace upload stream error: {e}"))
                })?;
                total_bytes = total_bytes.checked_add(chunk.len() as u64).ok_or_else(|| {
                    FedError::PayloadTooLarge(
                        "Workspace upload exceeds max_workspace_upload_bytes".into(),
                    )
                })?;
                if total_bytes > max_bytes {
                    return Err(FedError::PayloadTooLarge(format!(
                        "Workspace upload exceeds max_workspace_upload_bytes ({max_bytes})"
                    )));
                }
                for slice in chunk.chunks(BLOB_STREAM_CHUNK_BYTES) {
                    hasher.update(slice);
                    detector.update(slice);
                    async_file.write_all(slice).await.map_err(|e| {
                        FedError::Internal(anyhow::anyhow!("Write workspace upload: {e}"))
                    })?;
                }
            }

            if let Some(exp_len) = declared_len
                && exp_len != total_bytes
            {
                return Err(FedError::conflict(format!(
                    "Workspace upload Content-Length mismatch: declared {exp_len}, received {total_bytes}"
                )));
            }
            let actual_sha = hex::encode(hasher.finalize());
            if let Some(ref exp_sha) = declared_sha
                && exp_sha != &actual_sha
            {
                return Err(FedError::conflict(format!(
                    "Workspace upload x-content-sha256 mismatch: declared {exp_sha}, received {actual_sha}"
                )));
            }

            async_file
                .flush()
                .await
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Flush workspace upload: {e}")))?;
            async_file
                .sync_all()
                .await
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Sync workspace upload: {e}")))?;
            let meta = async_file
                .metadata()
                .await
                .map_err(|e| FedError::Internal(anyhow::anyhow!("Stat workspace upload: {e}")))?;
            let updated_at = meta
                .modified()
                .ok()
                .map(DateTime::<Utc>::from)
                .unwrap_or_else(Utc::now)
                .to_rfc3339();
            drop(async_file);

            let is_binary = detector.finish();

            // Acquire per-UUID lock ONLY for the final atomic create-only `linkat`.
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            let sha_for_commit = actual_sha.clone();
            let dto = tokio::task::spawn_blocking(move || {
                stage.commit(
                    workspace_fs::BinaryWritePrecondition::IfNoneMatchAny,
                    total_bytes,
                    &sha_for_commit,
                    is_binary,
                    updated_at,
                )
            })
            .await
            .map_err(|e| FedError::Internal(e.into()))??;

            Ok(WorkspaceBinaryCreateResp {
                path: dto.path,
                size_bytes: dto.size_bytes,
                etag: dto.etag,
            })
        })
    }

    fn create_folder(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::create_workspace_folder(&self.workspaces_dir, &workspace_id, &rel_path)
                .await
        })
    }

    fn rename_entry(
        &self,
        workspace_id: String,
        from: String,
        to: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::rename_workspace_entry(&self.workspaces_dir, &workspace_id, &from, &to)
                .await
        })
    }

    fn delete_entries(
        &self,
        workspace_id: String,
        paths: Vec<String>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::delete_workspace_entries(&self.workspaces_dir, &workspace_id, &paths)
                .await
        })
    }

    fn git_status(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceGitRepoDto>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let lock = self.workspace_lock(&workspace_id);
            let _guard = lock.lock().await;
            workspace_fs::get_workspace_git_repo(&self.workspaces_dir, &workspace_id).await
        })
    }

    fn git_clone_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitCloneReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitCloneResp>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let git_lock = self.repo_git_lock(&workspace_id, &req.dir);
            let _git_guard = git_lock.lock().await;
            let ws_lock = self.workspace_lock(&workspace_id);
            repositories::clone_into_workspace_subdir(
                &self.workspaces_dir,
                &workspace_id,
                &ws_lock,
                req,
                credentials.unwrap_or(GitCredentials::Anonymous),
            )
            .await
        })
    }

    fn git_fetch_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitFetchReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitFetchResp>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let git_lock = self.repo_git_lock(&workspace_id, &req.dir);
            let _git_guard = git_lock.lock().await;
            let ws_lock = self.workspace_lock(&workspace_id);
            repositories::fetch_in_workspace_subdir(
                &self.workspaces_dir,
                &workspace_id,
                &ws_lock,
                req,
                credentials.unwrap_or(GitCredentials::Anonymous),
            )
            .await
        })
    }

    fn git_push_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitPushReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitPushResp>> {
        Box::pin(async move {
            self.require_root_available().await?;
            let git_lock = self.repo_git_lock(&workspace_id, &req.dir);
            let _git_guard = git_lock.lock().await;
            let ws_lock = self.workspace_lock(&workspace_id);
            repositories::push_from_workspace_subdir(
                &self.workspaces_dir,
                &workspace_id,
                &ws_lock,
                req,
                credentials.unwrap_or(GitCredentials::Anonymous),
            )
            .await
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let mut active_ws: HashSet<String> = {
                let map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
                map.iter()
                    .filter(|(_, lock)| lock.try_lock().is_err())
                    .map(|(ws_id, _)| ws_id.clone())
                    .collect()
            };
            {
                let map = self.git_locks.lock().unwrap_or_else(|e| e.into_inner());
                for ((ws_id, _), lock) in map.iter() {
                    if lock.try_lock().is_err() {
                        active_ws.insert(ws_id.clone());
                    }
                }
            }
            let root = self.workspaces_dir.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let Ok(rd) = std::fs::read_dir(&root) else {
                    return;
                };
                for entry_res in rd {
                    let Ok(entry) = entry_res else {
                        continue;
                    };
                    let Ok(ft) = entry.file_type() else {
                        continue;
                    };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with(STAGE_PREFIX) {
                        let is_locked = active_ws.iter().any(|ws| {
                            name.starts_with(&format!("{STAGE_PREFIX}{ws}-"))
                                || name == format!("{STAGE_PREFIX}{ws}")
                        });
                        if is_locked {
                            continue;
                        }
                        if ft.is_symlink() || !ft.is_dir() {
                            let _ = std::fs::remove_file(entry.path());
                        } else {
                            let _ = std::fs::remove_dir_all(entry.path());
                        }
                    } else if !ft.is_symlink() && ft.is_dir() {
                        if active_ws.contains(&name) {
                            continue;
                        }
                        cleanup_temp_uploads_in_workspace(&entry.path());
                    }
                }
            })
            .await;
        })
    }
}

// ---------------------------------------------------------------------------
// Standalone Workspace + Preview Unified Host Ingress & Runner
// ---------------------------------------------------------------------------

use crate::internal_rpc::{
    InternalCoreCallbackClient, StudioCorsConfig, WorkspaceInternalState, chunk_bytes_stream,
    extract_validated_authority, studio_cors_middleware, workspace_internal_routes,
};
use crate::preview::RemotePreviewAccessChecker;
use crate::spiffe::{
    SpiffeTransport,
    internal_pki::{configured_internal_mtls, load_or_provision_internal_mtls},
    serve_axum_with_internal_loopback_mtls_until,
};
use axum::{
    Form, Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Path as RoutePath, Query, Request, State},
    handler::Handler,
    http::{HeaderMap, Method, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use chobits_protocol::blobs::sanitize_attachment_name;
use chobits_protocol::grants::VerifyGrantRequest;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio_stream::wrappers::ReceiverStream;
use tower::ServiceExt;

/// State for the standalone Aigis client ingress (`site.aigis.listen_addr`).
#[derive(Clone)]
pub struct WorkspaceIngressState {
    pub workspace: Arc<LocalWorkspaceService>,
    pub core: InternalCoreCallbackClient,
    pub workspace_host: String,
    pub workspace_port: Option<u16>,
    pub max_upload_bytes: u64,
    pub cors: StudioCorsConfig,
}

fn extract_ws_bearer(headers: &HeaderMap) -> FedResult<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| FedError::Unauthorized("Missing Bearer grant token".into()))
}

fn ws_wants_binary(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("application/octet-stream") && !lower.contains("application/json")
}

fn ws_is_octet_stream(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|mt| mt.trim().eq_ignore_ascii_case("application/octet-stream"))
}

/// Build the grant-checked Workspace API router (never handles previews or preview cookies).
pub fn workspace_api_router(state: WorkspaceIngressState) -> Router {
    let cors_cfg = state.cors.clone();
    Router::new()
        .route(
            "/api/v1/threads/{thread_id}/files",
            get(ws_ingress_list_files).delete(ws_ingress_delete_batch),
        )
        .route(
            "/api/v1/threads/{thread_id}/files/{*path}",
            get(ws_ingress_read_file)
                .put(ws_ingress_put_file.layer(DefaultBodyLimit::disable()))
                .post(ws_ingress_download_file_form.layer(DefaultBodyLimit::max(4096)))
                .delete(ws_ingress_delete_single),
        )
        .route(
            "/api/v1/threads/{thread_id}/folders",
            post(ws_ingress_create_folder),
        )
        .route(
            "/api/v1/threads/{thread_id}/files-rename",
            post(ws_ingress_rename),
        )
        .route(
            "/api/v1/threads/{thread_id}/git/status",
            get(ws_ingress_git_status),
        )
        .route(
            "/{*rest}",
            any(|| async {
                FedError::NotFound("Unknown Workspace API endpoint".into()).into_response()
            }),
        )
        .with_state(state)
        .layer(middleware::from_fn_with_state(
            cors_cfg,
            studio_cors_middleware,
        ))
}

#[derive(Clone)]
struct UnifiedHostDispatcher {
    workspace_host: String,
    workspace_port: Option<u16>,
    preview_domain: Option<String>,
    workspace_router: Router,
    preview_router: Option<Router>,
}

/// Build the unified Workspace + Preview host ingress router (`docs/server-spec.md` §7.3):
///
/// Dispatches STRICTLY on validated `Host` / `:authority` BEFORE path matching:
/// - Missing, malformed, duplicate, or conflicting `Host`/`:authority` -> `400`.
/// - Ignores `X-Forwarded-Host` and `Forwarded`.
/// - Exact workspace authority -> grant-checked Workspace API router (never falls back to preview).
/// - `<32-hex>.<preview_domain>` -> Preview gateway (never falls back to workspace).
/// - Any other host -> `404`.
pub fn workspace_unified_ingress_router(
    state: WorkspaceIngressState,
    preview_router: Option<Router>,
    preview_domain: Option<String>,
) -> Router {
    let dispatcher = UnifiedHostDispatcher {
        workspace_host: state.workspace_host.to_ascii_lowercase(),
        workspace_port: state.workspace_port,
        preview_domain: preview_domain.map(|d| d.to_ascii_lowercase()),
        workspace_router: workspace_api_router(state),
        preview_router,
    };
    Router::new()
        .fallback(unified_host_dispatch)
        .with_state(dispatcher)
}

async fn unified_host_dispatch(
    State(disp): State<UnifiedHostDispatcher>,
    req: Request,
) -> Response {
    let (host, port) = match extract_validated_authority(&req) {
        Ok(auth) => auth,
        Err(err) => return err.into_response(),
    };

    // 1. Check `<32-hex>.<preview_domain>` strictly first (workspace host must be outside suffix).
    if let (Some(preview_domain), Some(preview_router)) =
        (&disp.preview_domain, &disp.preview_router)
        && let Some(label) = host
            .strip_suffix(preview_domain.as_str())
            .and_then(|s| s.strip_suffix('.'))
        && label.len() == 32
        && label.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return preview_router
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| match e {});
    }

    // 2. Check exact workspace authority.
    let port_matches = match disp.workspace_port {
        Some(expected_port) => {
            port == Some(expected_port) || (port.is_none() && matches!(expected_port, 80 | 443))
        }
        None => true,
    };
    if host == disp.workspace_host && port_matches {
        return disp
            .workspace_router
            .clone()
            .oneshot(req)
            .await
            .unwrap_or_else(|e| match e {});
    }

    // 3. Unknown host -> 404.
    FedError::NotFound("Unknown host".into()).into_response()
}

fn grant_workspace_id(grant: &chobits_protocol::grants::VerifiedGrant) -> FedResult<String> {
    grant
        .workspace_id
        .clone()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::Forbidden("Grant missing bound workspace_id".into()))
}

async fn ws_ingress_list_files(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath(thread_id): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "GET".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files"),
            query,
            if_none_match: None,
            content_type: None,
            consume: false,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    Ok(Json(serde_json::to_value(
        state.workspace.list_tree(ws_id).await?,
    )?))
}

async fn ws_ingress_read_file(
    State(state): State<WorkspaceIngressState>,
    method: Method,
    headers: HeaderMap,
    RoutePath((thread_id, rel)): RoutePath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
) -> FedResult<Response> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "GET".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files/{rel}"),
            query,
            if_none_match: None,
            content_type: None,
            consume: false,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    if ws_wants_binary(&headers) {
        let range_hdr = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
        let if_range_hdr = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok());
        return match state
            .workspace
            .read_binary_file_range(ws_id, rel, range_hdr, if_range_hdr, method != Method::HEAD)
            .await?
        {
            WorkspaceBinaryRangeStream::Unsatisfiable { size_bytes, etag } => Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::ACCEPT_RANGES, "bytes")
                .header(header::CONTENT_RANGE, format!("bytes */{size_bytes}"))
                .header(header::CONTENT_LENGTH, "0")
                .header(header::ETAG, etag)
                .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                .header(header::CONTENT_SECURITY_POLICY, "sandbox")
                .body(Body::empty())
                .map_err(|e| FedError::Internal(e.into())),
            WorkspaceBinaryRangeStream::Partial { stream, slice } => {
                let safe_name = sanitize_attachment_name(&stream.clean_rel);
                Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(
                        header::CONTENT_RANGE,
                        slice.content_range_header(stream.size_bytes),
                    )
                    .header(header::CONTENT_LENGTH, slice.len().to_string())
                    .header(header::ETAG, stream.etag)
                    .header(
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{safe_name}\""),
                    )
                    .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                    .header(header::CONTENT_SECURITY_POLICY, "sandbox")
                    .body(Body::from_stream(ReceiverStream::new(stream.rx)))
                    .map_err(|e| FedError::Internal(e.into()))
            }
            WorkspaceBinaryRangeStream::Full(stream) => {
                let safe_name = sanitize_attachment_name(&stream.clean_rel);
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "application/octet-stream")
                    .header(header::ACCEPT_RANGES, "bytes")
                    .header(header::CONTENT_LENGTH, stream.size_bytes.to_string())
                    .header(header::ETAG, stream.etag)
                    .header(
                        header::CONTENT_DISPOSITION,
                        format!("attachment; filename=\"{safe_name}\""),
                    )
                    .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
                    .header(header::CONTENT_SECURITY_POLICY, "sandbox")
                    .body(Body::from_stream(ReceiverStream::new(stream.rx)))
                    .map_err(|e| FedError::Internal(e.into()))
            }
        };
    }
    let dto = state.workspace.read_text_file(ws_id, rel).await?;
    let etag = dto.etag.clone();
    Ok((
        StatusCode::OK,
        [(header::ETAG, etag)],
        Json(serde_json::to_value(dto)?),
    )
        .into_response())
}

#[derive(Deserialize)]
struct WsDownloadForm {
    grant: String,
}

async fn ws_ingress_download_file_form(
    State(state): State<WorkspaceIngressState>,
    RoutePath((thread_id, rel_with_suffix)): RoutePath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
    Form(form): Form<WsDownloadForm>,
) -> FedResult<Response> {
    let Some(rel) = rel_with_suffix.strip_suffix("/download") else {
        return Err(FedError::NotFound("Unknown Workspace POST endpoint".into()));
    };
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token: form.grant,
            service: "aigis".to_owned(),
            method: "POST".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files/{rel}/download"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    let stream = state
        .workspace
        .read_binary_file(ws_id, rel.to_owned())
        .await?;
    let safe_name = sanitize_attachment_name(&stream.clean_rel);
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, stream.size_bytes.to_string())
        .header(header::ETAG, stream.etag)
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{safe_name}\""),
        )
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::CONTENT_SECURITY_POLICY, "sandbox")
        .body(Body::from_stream(ReceiverStream::new(stream.rx)))
        .map_err(|e| FedError::Internal(e.into()))
}

async fn ws_ingress_put_file(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath((thread_id, rel)): RoutePath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
    body: Body,
) -> FedResult<Response> {
    if !ws_is_octet_stream(&headers) {
        return Ok((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(chobits_protocol::types::HttpErrorEnvelope {
                error: "Workspace PUT only accepts application/octet-stream raw uploads".into(),
                status: 415,
                details: Some(json!({ "code": "unsupported_media_type" })),
            }),
        )
            .into_response());
    }
    if headers.contains_key(header::IF_MATCH) {
        return Err(FedError::BadRequest(
            "Workspace PUT is create-only and does not accept If-Match; use If-None-Match: *"
                .into(),
        ));
    }
    let inm_vals: Vec<_> = headers.get_all(header::IF_NONE_MATCH).iter().collect();
    if inm_vals.len() != 1 || inm_vals[0].to_str().ok().map(str::trim) != Some("*") {
        return Err(FedError::BadRequest(
            "Workspace PUT is create-only and requires If-None-Match: *".into(),
        ));
    }
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "PUT".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files/{rel}"),
            query,
            if_none_match: Some("*".to_owned()),
            content_type: Some("application/octet-stream".to_owned()),
            consume: true,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    let max_bytes = grant.max_bytes.min(state.max_upload_bytes);
    let expected_len = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("size_bytes"))
        .and_then(Value::as_u64);
    let expected_sha = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("sha256"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let (pump, rx) = chunk_bytes_stream(body);
    let created = state
        .workspace
        .create_binary_file(ws_id, rel, max_bytes, expected_len, expected_sha, rx)
        .await;
    pump.abort();
    let created = created?;
    let etag = created.etag.clone();
    Ok((
        StatusCode::CREATED,
        [(header::ETAG, etag.clone())],
        Json(json!({
            "path": created.path,
            "size_bytes": created.size_bytes,
            "etag": etag,
        })),
    )
        .into_response())
}

#[derive(Deserialize)]
struct WsFolderReq {
    path: String,
}

async fn ws_ingress_create_folder(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath(thread_id): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
    Json(body): Json<WsFolderReq>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "POST".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/folders"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    if grant
        .intent
        .as_ref()
        .and_then(|v| v.get("path"))
        .and_then(Value::as_str)
        != Some(body.path.trim())
    {
        return Err(FedError::Forbidden(
            "Request path does not match grant intent".into(),
        ));
    }
    let ws_id = grant_workspace_id(&grant)?;
    state.workspace.create_folder(ws_id, body.path).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct WsRenameReq {
    from: String,
    to: String,
}

async fn ws_ingress_rename(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath(thread_id): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
    Json(body): Json<WsRenameReq>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "POST".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files-rename"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    if grant
        .intent
        .as_ref()
        .and_then(|v| v.get("from"))
        .and_then(Value::as_str)
        != Some(body.from.trim())
        || grant
            .intent
            .as_ref()
            .and_then(|v| v.get("to"))
            .and_then(Value::as_str)
            != Some(body.to.trim())
    {
        return Err(FedError::Forbidden(
            "Rename parameters do not match grant intent".into(),
        ));
    }
    let ws_id = grant_workspace_id(&grant)?;
    state
        .workspace
        .rename_entry(ws_id, body.from, body.to)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn ws_ingress_delete_single(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath((thread_id, rel)): RoutePath<(String, String)>,
    Query(query): Query<BTreeMap<String, String>>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "DELETE".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files/{rel}"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    state.workspace.delete_entries(ws_id, vec![rel]).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
struct WsDeleteBatchReq {
    paths: Vec<String>,
}

async fn ws_ingress_delete_batch(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath(thread_id): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
    Json(body): Json<WsDeleteBatchReq>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "DELETE".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/files"),
            query,
            if_none_match: None,
            content_type: None,
            consume: true,
        })
        .await?;
    let intent_paths: Vec<String> = grant
        .intent
        .as_ref()
        .and_then(|v| v.get("paths"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    if intent_paths != body.paths {
        return Err(FedError::Forbidden(
            "Batch delete paths do not match grant intent".into(),
        ));
    }
    let ws_id = grant_workspace_id(&grant)?;
    state.workspace.delete_entries(ws_id, body.paths).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn ws_ingress_git_status(
    State(state): State<WorkspaceIngressState>,
    headers: HeaderMap,
    RoutePath(thread_id): RoutePath<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> FedResult<Json<Value>> {
    let token = extract_ws_bearer(&headers)?;
    let grant = state
        .core
        .verify_grant(VerifyGrantRequest {
            token,
            service: "aigis".to_owned(),
            method: "GET".to_owned(),
            path: format!("/api/v1/threads/{thread_id}/git/status"),
            query,
            if_none_match: None,
            content_type: None,
            consume: false,
        })
        .await?;
    let ws_id = grant_workspace_id(&grant)?;
    Ok(Json(serde_json::to_value(
        state.workspace.git_status(ws_id).await?,
    )?))
}

/// CLI options for `aigis`.
#[derive(Debug, Clone, PartialEq, Eq, Default, clap::Args)]
pub struct ServeWorkspaceArgs {
    /// Validate configuration and exit without binding listeners or creating directories.
    #[arg(long)]
    pub check: bool,
    /// Path to JSON config file.
    #[arg(long)]
    pub config: Option<PathBuf>,
    /// Unified Aigis + Preview client ingress IP:port (overrides `site.aigis.listen_addr`).
    #[arg(long)]
    pub listen: Option<String>,
    /// Loopback internal mTLS IP:port (overrides `site.aigis.internal_listen_addr`).
    #[arg(long)]
    pub internal_listen: Option<String>,
    /// State directory override.
    #[arg(long)]
    pub state_dir: Option<PathBuf>,
    /// Workspaces root directory override.
    #[arg(long)]
    pub workspaces_dir: Option<PathBuf>,
    /// Site ID override.
    #[arg(long)]
    pub site_id: Option<String>,
}

async fn wait_ws_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }
}

fn derive_workspace_authority(
    public_origin: Option<&str>,
    listen_addr: SocketAddr,
) -> (String, Option<u16>) {
    if let Some(origin) = public_origin
        && let Ok(uri) = origin.parse::<axum::http::Uri>()
        && let Some(host) = uri.host()
    {
        return (host.to_ascii_lowercase(), uri.port_u16());
    }
    (listen_addr.ip().to_string(), Some(listen_addr.port()))
}

/// Run the standalone Workspace + Preview service (`aigis`).
pub async fn run_workspace_server(args: ServeWorkspaceArgs) -> anyhow::Result<()> {
    let mut settings = crate::config::Settings::load_from_path(args.config.as_deref())?;
    settings.apply_cli_serve_overrides(
        None,
        None,
        false,
        args.state_dir.as_deref(),
        None,
        args.site_id.as_deref(),
    );
    settings.apply_aigis_overrides(args.listen, args.internal_listen, args.workspaces_dir);
    crate::init_logging(settings.log_filter())?;
    let site = settings.aigis_site()?;
    anyhow::ensure!(
        site.aigis.enabled,
        "Aigis service is disabled in configuration (`site.aigis` is null or enabled=false)"
    );
    let transport = SpiffeTransport::initialize(&settings).await?;

    // Validate preview configuration before binding listeners.
    let previews = if let Some(ref prev_cfg) = site.aigis.preview {
        PreviewManager::from_workspace_config(
            prev_cfg,
            Some(&site.state_dir),
            site.aigis.workspaces_dir.clone(),
        )?
    } else {
        PreviewManager::load_with_workspaces_dir(
            &site.state_dir,
            site.aigis.workspaces_dir.clone(),
        )?
    };
    if args.check {
        configured_internal_mtls(&site.internal, &site.site_id, "aigis", &transport)?;
        println!("Aigis workspace for site {} configuration OK", site.site_id);
        return Ok(());
    }

    let mtls = load_or_provision_internal_mtls(
        &site.internal,
        &site.site_id,
        "aigis",
        &transport,
        &site.state_dir,
    )?;

    let mut local_ws =
        LocalWorkspaceService::new_with_auto_create(site.aigis.workspaces_dir.clone(), true)?;
    local_ws.cleanup_abandoned_staging().await;
    if let Some(ref pm) = previews {
        local_ws = local_ws.with_previews(Some(pm.clone()));
    }
    let workspace = Arc::new(local_ws);

    let core_cb =
        InternalCoreCallbackClient::new(site.internal.core_listen_addr, &site.site_id, &mtls)?;

    let shutting_down = Arc::new(AtomicBool::new(false));
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let sd_flag = shutting_down.clone();
    tokio::spawn(async move {
        wait_ws_shutdown_signal().await;
        sd_flag.store(true, Ordering::SeqCst);
        let _ = shutdown_tx.send(true);
    });

    let (preview_router, preview_domain) = match previews {
        Some(pm) => {
            let domain = pm.domain().to_owned();
            let checker = Arc::new(RemotePreviewAccessChecker::new(
                core_cb.clone(),
                shutting_down.clone(),
            ));
            let gw = PreviewManager::gateway_router_with_checker(pm, checker);
            (Some(gw), Some(domain))
        }
        None => (None, None),
    };

    let (workspace_host, workspace_port) = derive_workspace_authority(
        site.aigis.public_origin.as_deref(),
        site.aigis.listen_addr,
    );
    let cors = StudioCorsConfig {
        studio_origin: site.aigis.studio_origin.clone(),
        self_origin: site
            .aigis
            .public_origin
            .clone()
            .or_else(|| Some(format!("http://{}", site.aigis.listen_addr))),
        preview_domain: preview_domain.clone(),
    };

    let ingress_app = workspace_unified_ingress_router(
        WorkspaceIngressState {
            workspace: workspace.clone(),
            core: core_cb,
            workspace_host,
            workspace_port,
            max_upload_bytes: site.aigis.max_upload_bytes,
            cors,
        },
        preview_router,
        preview_domain,
    );
    let internal_app = workspace_internal_routes(
        WorkspaceInternalState {
            workspace,
            site_id: site.site_id.clone(),
            max_upload_bytes: site.aigis.max_upload_bytes,
        },
        vec![mtls.trust_domain.clone()],
    );

    let ingress_listener = tokio::net::TcpListener::bind(site.aigis.listen_addr).await?;
    let internal_listener =
        tokio::net::TcpListener::bind(site.aigis.internal_listen_addr).await?;

    let mut ingress_rx = shutdown_rx.clone();
    let ingress_fut = async move {
        axum::serve(
            ingress_listener,
            ingress_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            if !*ingress_rx.borrow() {
                while ingress_rx.changed().await.is_ok() {
                    if *ingress_rx.borrow() {
                        break;
                    }
                }
            }
        })
        .await
        .map_err(anyhow::Error::from)
    };

    let internal_fut = serve_axum_with_internal_loopback_mtls_until(
        internal_listener,
        internal_app,
        mtls.svid.clone(),
        vec![mtls.trust_domain.clone()],
        shutdown_rx,
    );

    tracing::info!(
        site = %site.site_id,
        ingress = %site.aigis.listen_addr,
        internal = %site.aigis.internal_listen_addr,
        "Aigis service ready"
    );
    tokio::try_join!(ingress_fut, internal_fut)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[tokio::test]
    async fn readiness_and_root_unavailability_do_not_auto_create_root() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspaces");
        let svc = LocalWorkspaceService::new(root.clone());

        assert_eq!(svc.check_ready().await, ServiceReadyState::Unavailable);
        assert!(!root.exists());

        let err = svc
            .inspect_workspace_dir("11111111-2222-4333-8444-555555555555".into())
            .await
            .unwrap_err();
        assert!(err.is_aigis_unavailable());
        assert!(!root.exists());

        svc.ensure_root_dir().unwrap();
        assert_eq!(svc.check_ready().await, ServiceReadyState::Ok);

        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(svc.check_ready().await, ServiceReadyState::Unavailable);
    }

    #[tokio::test]
    async fn preparation_recovery_covers_lost_replies_and_conflicts() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspaces");
        let svc = LocalWorkspaceService::new_with_auto_create(root.clone(), true).unwrap();
        let ws_id = "11111111-2222-4333-8444-555555555555".to_owned();
        let prep_id = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee".to_owned();

        // 1. Stage scratch workspace
        let staged = match svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: true,
                    previously_initialized: false,
                    recorded_state: Some("preparing".into()),
                    recorded_staged_identity: None,
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap()
        {
            PrepareWorkspaceOutcome::Staged(s) => s,
            other => panic!("expected Staged, got {other:?}"),
        };
        assert!(!root.join(&ws_id).exists());

        // 2. Reconcile matching staged directory before publication -> Staged
        let reconciled_staged = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: true,
                    previously_initialized: false,
                    recorded_state: Some("staged".into()),
                    recorded_staged_identity: Some(staged.staged_identity),
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            reconciled_staged,
            PrepareWorkspaceOutcome::Staged(ref s) if s.staged_identity == staged.staged_identity
        ));

        // 3. Atomically publish and verify idempotency
        let pub_id = svc
            .publish_staged_preparation(ws_id.clone(), prep_id.clone(), staged.staged_identity)
            .await
            .unwrap();
        assert_eq!(pub_id, staged.staged_identity);
        let pub_id_again = svc
            .publish_staged_preparation(ws_id.clone(), prep_id.clone(), staged.staged_identity)
            .await
            .unwrap();
        assert_eq!(pub_id_again, staged.staged_identity);

        // 4. Lost-reply reconciliation after publication (even after tree contents change)
        std::fs::write(root.join(&ws_id).join("hello.txt"), "mutated").unwrap();
        let lost_reply = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: true,
                    previously_initialized: false,
                    recorded_state: Some("staged".into()),
                    recorded_staged_identity: Some(staged.staged_identity),
                    recorded_ref: Some("main".into()),
                    recorded_commit: Some("abc123".into()),
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            lost_reply,
            PrepareWorkspaceOutcome::Published {
                identity,
                resolved_ref: Some(ref r),
                verified_commit: Some(ref c),
            } if identity == staged.staged_identity && r == "main" && c == "abc123"
        ));

        // 5. Previously initialized workspace missing on disk -> Conflict, NEVER recreates!
        let missing_ws = "22222222-3333-4444-8555-666666666666".to_owned();
        let missing_out = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: missing_ws.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: true,
                    previously_initialized: true,
                    recorded_state: Some("published".into()),
                    recorded_staged_identity: None,
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            missing_out,
            PrepareWorkspaceOutcome::Conflict { .. }
        ));
        assert!(!root.join(&missing_ws).exists());

        // 6. Unverified pre-existing final directory -> Conflict, preserves files!
        let preexist_ws = "33333333-4444-4555-8666-777777777777".to_owned();
        std::fs::create_dir(root.join(&preexist_ws)).unwrap();
        std::fs::write(root.join(&preexist_ws).join("keep.txt"), "precious").unwrap();
        let conflict_out = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: preexist_ws.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: true,
                    previously_initialized: false,
                    recorded_state: Some("preparing".into()),
                    recorded_staged_identity: None,
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            conflict_out,
            PrepareWorkspaceOutcome::Conflict { .. }
        ));
        assert_eq!(
            std::fs::read_to_string(root.join(&preexist_ws).join("keep.txt")).unwrap(),
            "precious"
        );
    }

    #[tokio::test]
    async fn preparation_recovery_tolerates_reboot_dev_renumbering_and_rejects_wrong_ino() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspaces");
        let svc = LocalWorkspaceService::new_with_auto_create(root.clone(), true).unwrap();
        let ws_id = "44444444-5555-4666-8777-888888888888".to_owned();
        let prep_id = "prep-reboot-1".to_owned();

        // 1. Stage scratch directory and capture its real `(dev, ino)`.
        let staged = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: false,
                    previously_initialized: false,
                    recorded_state: None,
                    recorded_staged_identity: None,
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        let real_id = match staged {
            PrepareWorkspaceOutcome::Staged(s) => s.staged_identity,
            other => panic!("expected Staged, got {other:?}"),
        };

        // 2. Simulate host reboot renumbering `st_dev` while preserving `st_ino` on current root device.
        let rebooted_recorded = DirIdentity {
            dev: real_id.dev ^ 0xFFFF,
            ino: real_id.ino,
        };
        let recovered_stage = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: false,
                    previously_initialized: false,
                    recorded_state: Some("staged".into()),
                    recorded_staged_identity: Some(rebooted_recorded),
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            recovered_stage,
            PrepareWorkspaceOutcome::Staged(_)
        ));

        // 3. Publishing with the pre-reboot recorded `dev` succeeds and returns current `(dev, ino)`.
        let published = svc
            .publish_staged_preparation(ws_id.clone(), prep_id.clone(), rebooted_recorded)
            .await
            .unwrap();
        assert_eq!(published, real_id);

        // 4. Lost-reply reconciliation after publication also succeeds across `st_dev` renumbering.
        let reconciled = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: false,
                    previously_initialized: false,
                    recorded_state: Some("staged".into()),
                    recorded_staged_identity: Some(rebooted_recorded),
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(
            matches!(reconciled, PrepareWorkspaceOutcome::Published { identity, .. } if identity == real_id)
        );

        // 5. Mismatched `ino` MUST fail closed as Conflict and preserve files.
        let wrong_ino = DirIdentity {
            dev: real_id.dev,
            ino: real_id.ino.wrapping_add(1),
        };
        let conflict = svc
            .stage_or_reconcile_preparation(
                PrepareCheckoutSpec {
                    workspace_id: ws_id.clone(),
                    preparation_id: prep_id.clone(),
                    repo_url: None,
                    requested_ref: None,
                    shallow: false,
                    previously_initialized: false,
                    recorded_state: Some("staged".into()),
                    recorded_staged_identity: Some(wrong_ino),
                    recorded_ref: None,
                    recorded_commit: None,
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(conflict, PrepareWorkspaceOutcome::Conflict { .. }));

        // 6. Cross-device helper check fails closed when `actual.dev != current_root_dev`.
        assert!(!matches_recorded_dir_identity(
            DirIdentity {
                dev: real_id.dev ^ 1,
                ino: real_id.ino
            },
            real_id,
            real_id.dev,
        ));
    }

    #[tokio::test]
    async fn cleanup_abandoned_staging_removes_only_unlocked_staging_and_upload_parts() {
        let tmp = tempdir().unwrap();
        let root = tmp.path().join("workspaces");
        let svc = LocalWorkspaceService::new_with_auto_create(root.clone(), true).unwrap();
        let ws_id = "55555555-6666-4777-8888-999999999999".to_owned();
        let locked_ws = "66666666-7777-4888-8999-aaaaaaaaaaaa".to_owned();

        std::fs::create_dir(root.join(&ws_id)).unwrap();
        std::fs::write(root.join(&ws_id).join("keep.txt"), "ok").unwrap();
        std::fs::write(root.join(&ws_id).join(".chobits-upload-old.part"), "stale").unwrap();
        std::fs::create_dir(root.join(format!("{STAGE_PREFIX}{ws_id}-abandoned"))).unwrap();
        std::fs::create_dir(root.join(format!("{STAGE_PREFIX}{locked_ws}-inflight"))).unwrap();

        let lock = svc.workspace_lock(&locked_ws);
        let _guard = lock.lock().await;

        svc.cleanup_abandoned_staging().await;

        assert!(root.join(&ws_id).join("keep.txt").is_file());
        assert!(!root.join(&ws_id).join(".chobits-upload-old.part").exists());
        assert!(
            !root
                .join(format!("{STAGE_PREFIX}{ws_id}-abandoned"))
                .exists()
        );
        assert!(
            root.join(format!("{STAGE_PREFIX}{locked_ws}-inflight"))
                .exists()
        );
    }
}
