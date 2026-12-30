//! RPC contracts between Core, Workspace and Share.

use crate::types::{FedError, FedResult, ThreadRef};
use crate::workspace::{WorkspaceFileDto, WorkspaceGitRepoDto, WorkspaceTreeDto};
use axum::body::Bytes;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use tokio::sync::mpsc;
use uuid::Uuid;
use zeroize::Zeroizing;

/// Operation-scoped Git credential passed from Core to Workspace for one checkout or probe.
/// Redacts secrets in `Debug`.
#[derive(Clone)]
pub enum GitCredentials {
    Anonymous,
    Https {
        username: String,
        password: Zeroizing<Vec<u8>>,
    },
    Ssh {
        private_key: Zeroizing<Vec<u8>>,
    },
}

impl std::fmt::Debug for GitCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Anonymous => write!(f, "GitCredentials::Anonymous"),
            Self::Https { username, .. } => {
                write!(
                    f,
                    "GitCredentials::Https {{ username: {username:?}, password: <redacted> }}"
                )
            }
            Self::Ssh { .. } => write!(f, "GitCredentials::Ssh {{ private_key: <redacted> }}"),
        }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Coarse readiness state for a dependent site service (`docs/server-spec.md` §8.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServiceReadyState {
    Ok,
    Unavailable,
    Disabled,
}

impl ServiceReadyState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unavailable => "unavailable",
            Self::Disabled => "disabled",
        }
    }
}

/// Filesystem identity `(dev, ino)` recorded before atomic workspace directory publication
/// so lost replies and restarts can verify the exact staged/published directory (`server-spec.md` §7.4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirIdentity {
    pub dev: u64,
    pub ino: u64,
}

/// Source specification passed from Core to Workspace when preparing a thread working tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrepareCheckoutSpec {
    pub workspace_id: String,
    pub preparation_id: String,
    pub repo_url: Option<String>,
    pub requested_ref: Option<String>,
    pub shallow: bool,
    pub previously_initialized: bool,
    pub recorded_state: Option<String>,
    pub recorded_staged_identity: Option<DirIdentity>,
    pub recorded_ref: Option<String>,
    pub recorded_commit: Option<String>,
}

/// Result of staging a workspace directory (before atomic publication).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StagedWorkspaceCheckout {
    pub workspace_id: String,
    pub preparation_id: String,
    pub staged_identity: DirIdentity,
    pub resolved_ref: Option<String>,
    pub verified_commit: Option<String>,
}

/// Result of reconciling or completing a workspace preparation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PrepareWorkspaceOutcome {
    /// Directory is published and its identity matches the recorded preparation.
    Published {
        identity: DirIdentity,
        resolved_ref: Option<String>,
        verified_commit: Option<String>,
    },
    /// Directory was staged; caller must persist the staged identity before calling `publish_staged`.
    Staged(StagedWorkspaceCheckout),
    /// Ambiguous evidence, identity mismatch, or missing initialized tree (blocks claims, never recreates).
    Conflict { message: String },
}

/// Repository `git ls-remote --symref` probe request.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRepositoryReq {
    pub repo_url: String,
}

/// Repository `git ls-remote --symref` probe result.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProbeRepositoryResp {
    pub branches: Vec<String>,
    pub default_ref: Option<String>,
}

/// Clone a repository into `<workspace_id>/<dir>` using an operation-scoped credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitCloneReq {
    pub dir: String,
    pub repo_url: String,
    #[serde(default)]
    pub requested_ref: Option<String>,
    #[serde(default = "default_true")]
    pub shallow: bool,
}

fn default_true() -> bool {
    true
}

/// Result of cloning a repository into `<workspace_id>/<dir>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitCloneResp {
    pub dir: String,
    pub resolved_ref: Option<String>,
    pub head_commit: String,
}

/// Fetch remote refs into `<workspace_id>/<dir>` without reading `<dir>/.git/config`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitFetchReq {
    pub dir: String,
    pub repo_url: String,
    #[serde(default)]
    pub unshallow: bool,
}

/// Result of fetching remote refs into `<workspace_id>/<dir>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitFetchResp {
    pub dir: String,
    pub updated_refs: Vec<String>,
    pub head_commit: Option<String>,
    pub shallow: bool,
}

/// Push a verified local commit from `<workspace_id>/<dir>` to a Core-pinned remote URL.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitPushReq {
    pub dir: String,
    pub repo_url: String,
    #[serde(default)]
    pub local_ref: Option<String>,
    #[serde(default)]
    pub remote_branch: Option<String>,
    #[serde(default)]
    pub force: bool,
}

/// Result of pushing a commit from `<workspace_id>/<dir>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGitPushResp {
    pub dir: String,
    pub commit: String,
    pub remote_branch: String,
    pub summary: String,
}

/// Result of creating a workspace file by raw binary upload (`201 Created`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceBinaryCreateResp {
    pub path: String,
    pub size_bytes: u64,
    pub etag: String,
}

/// Streamed raw file read from workspace (`GET /files/{*path}` with `Accept: application/octet-stream`).
pub struct WorkspaceBinaryReadStream {
    pub clean_rel: String,
    pub size_bytes: u64,
    pub etag: String,
    pub rx: mpsc::Receiver<std::result::Result<Bytes, std::io::Error>>,
}

/// Result of storing verified bytes in the Share Server.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredBlobResult {
    pub sha256: String,
    pub size_bytes: u64,
}

/// Request for the Share Server to ingest a raw byte stream (`POST /fed/v1/blobs` or internal import).
pub struct ShareIngestStreamReq {
    pub max_bytes: u64,
    pub expected_sha256: Option<String>,
    pub expected_size: Option<u64>,
    pub chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
}

/// Request for the Share Server to fetch missing artifact bytes from a paired peer.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SharePeerFetchReq {
    pub source_site: String,
    pub peer_babylon_origin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_trust_domain: Option<String>,
    pub thread: ThreadRef,
    pub operation_id: Option<Uuid>,
    pub sha256: String,
    pub expected_size: u64,
    pub max_bytes: u64,
}

/// Streamed verified object read from the Share Server.
pub struct ShareObjectStream {
    pub sha256: String,
    pub size_bytes: u64,
    pub rx: mpsc::Receiver<std::result::Result<Bytes, std::io::Error>>,
}

/// Boundary trait for the Workspace Service (`docs/server-spec.md` §7.3–§7.4).
pub trait WorkspaceService: Send + Sync {
    /// Returns `true` when workspace is explicitly disabled (skips probes; reports `"disabled"`).
    fn is_disabled(&self) -> bool {
        false
    }

    /// Check workspace root availability (`GET /internal/v1/ready`).
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState>;

    /// Acquire/reconcile/stage a workspace preparation under its per-UUID lock.
    fn stage_or_reconcile_preparation(
        &self,
        spec: PrepareCheckoutSpec,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<PrepareWorkspaceOutcome>>;

    /// Atomically publish an already-staged directory (without replacing any existing destination)
    /// and verify its post-publication `(dev, ino)` identity.
    fn publish_staged_preparation(
        &self,
        workspace_id: String,
        preparation_id: String,
        expected_identity: DirIdentity,
    ) -> BoxFuture<'_, FedResult<DirIdentity>>;

    /// Inspect an already-initialized workspace directory identity without modifying it.
    fn inspect_workspace_dir(
        &self,
        workspace_id: String,
    ) -> BoxFuture<'_, FedResult<Option<DirIdentity>>>;

    /// Probe a Git remote (`git ls-remote --symref`) outside SQLite transactions.
    fn probe_repository(
        &self,
        req: ProbeRepositoryReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<ProbeRepositoryResp>>;

    /// List directory metadata (`content: None`) including binary and oversized regular files.
    fn list_tree(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceTreeDto>>;

    /// List relative paths for preview input pickers (no byte reads).
    fn list_paths(&self, workspace_id: String) -> BoxFuture<'_, FedResult<Vec<String>>>;

    /// Read a UTF-8 text file (`<= 512 KiB`) for read-only Monaco.
    fn read_text_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceFileDto>>;

    /// Stream raw bytes of any regular contained file (including binary / `>512 KiB`).
    fn read_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryReadStream>>;

    /// Create-only raw binary upload (`If-None-Match: *`, never replaces an existing entry).
    fn create_binary_file(
        &self,
        workspace_id: String,
        rel_path: String,
        max_bytes: u64,
        declared_len: Option<u64>,
        declared_sha256: Option<String>,
        chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryCreateResp>>;

    /// Create a contained folder (`POST /folders`).
    fn create_folder(&self, workspace_id: String, rel_path: String)
    -> BoxFuture<'_, FedResult<()>>;

    /// Rename or move an entry without replacing an existing destination (`POST /files-rename`).
    fn rename_entry(
        &self,
        workspace_id: String,
        from: String,
        to: String,
    ) -> BoxFuture<'_, FedResult<()>>;

    /// Delete one or more contained paths (`DELETE /files` / `DELETE /files/{*path}`).
    fn delete_entries(
        &self,
        workspace_id: String,
        paths: Vec<String>,
    ) -> BoxFuture<'_, FedResult<()>>;

    /// Non-executing Git status & HEAD snapshots (`GET /git/status`).
    fn git_status(&self, workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceGitRepoDto>>;

    /// Clone a Git repository into `<workspace_id>/<dir>` using an operation-scoped credential.
    fn git_clone_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitCloneReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitCloneResp>>;

    /// Fetch from a Core-pinned remote into `<workspace_id>/<dir>` using config-isolated `RemoteGit`.
    fn git_fetch_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitFetchReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitFetchResp>>;

    /// Push a local commit from `<workspace_id>/<dir>` to a Core-pinned remote using config-isolated `RemoteGit`.
    fn git_push_repo(
        &self,
        workspace_id: String,
        req: WorkspaceGitPushReq,
        credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitPushResp>>;

    /// Discard abandoned private staging temp files on workspace service startup.
    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()>;
}

/// Boundary trait for the Share Server (`docs/server-spec.md` §7.3 & §7.5).
pub trait ShareService: Send + Sync {
    /// Check storage backend readiness (`GET /internal/v1/ready`).
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState>;

    /// Stream bytes through the single verified ingest pipeline into content-addressed storage.
    fn ingest_stream(
        &self,
        req: ShareIngestStreamReq,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>>;

    /// Store an already-assembled in-memory buffer with SHA-256 verification (tests/helpers).
    fn put_verified_bytes(
        &self,
        expected_sha256: String,
        bytes: Vec<u8>,
    ) -> BoxFuture<'_, FedResult<()>>;

    /// Check whether a complete object exists in the storage backend (`HEAD`).
    fn exists(&self, sha256: String) -> BoxFuture<'_, FedResult<bool>>;

    /// Stream verified bytes out of storage in bounded 64 KiB chunks.
    fn open_stream(
        &self,
        sha256: String,
        expected_size: Option<u64>,
    ) -> BoxFuture<'_, FedResult<ShareObjectStream>>;

    /// Fetch missing artifact bytes from a paired peer's Share Server and store verified bytes.
    fn fetch_from_peer(
        &self,
        req: SharePeerFetchReq,
        local_site_id: String,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>>;

    /// Inventory all complete stored SHA-256 digests (for offline GC maintenance sweeps).
    fn list_complete_digests(&self) -> BoxFuture<'_, FedResult<Vec<String>>>;

    /// Delete an unreachable SHA-256 digest during offline GC maintenance.
    fn delete_object(&self, sha256: String) -> BoxFuture<'_, FedResult<()>>;

    /// Discard abandoned private partial staging files when no writers are active.
    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()>;

    /// Number of currently active streaming upload/fetch writers (used by offline GC exclusion).
    fn active_writers(&self) -> usize {
        0
    }
}

/// Injected unavailable Workspace implementation for outage testing.
#[derive(Debug, Default, Clone)]
pub struct UnavailableWorkspaceService;

impl WorkspaceService for UnavailableWorkspaceService {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async { ServiceReadyState::Unavailable })
    }

    fn stage_or_reconcile_preparation(
        &self,
        _spec: PrepareCheckoutSpec,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<PrepareWorkspaceOutcome>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn publish_staged_preparation(
        &self,
        _workspace_id: String,
        _preparation_id: String,
        _expected_identity: DirIdentity,
    ) -> BoxFuture<'_, FedResult<DirIdentity>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn inspect_workspace_dir(
        &self,
        _workspace_id: String,
    ) -> BoxFuture<'_, FedResult<Option<DirIdentity>>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn probe_repository(
        &self,
        _req: ProbeRepositoryReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<ProbeRepositoryResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn list_tree(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceTreeDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn list_paths(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn read_text_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceFileDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn read_binary_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryReadStream>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn create_binary_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
        _max_bytes: u64,
        _declared_len: Option<u64>,
        _declared_sha256: Option<String>,
        _chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryCreateResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn create_folder(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn rename_entry(
        &self,
        _workspace_id: String,
        _from: String,
        _to: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn delete_entries(
        &self,
        _workspace_id: String,
        _paths: Vec<String>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn git_status(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceGitRepoDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn git_clone_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitCloneReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitCloneResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn git_fetch_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitFetchReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitFetchResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn git_push_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitPushReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitPushResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is unavailable",
            ))
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Explicitly disabled Workspace service (`workspace: "disabled"`, skips probes, blocks tree claims).
#[derive(Debug, Default, Clone)]
pub struct DisabledWorkspaceService;

impl WorkspaceService for DisabledWorkspaceService {
    fn is_disabled(&self) -> bool {
        true
    }

    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async { ServiceReadyState::Disabled })
    }

    fn stage_or_reconcile_preparation(
        &self,
        _spec: PrepareCheckoutSpec,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<PrepareWorkspaceOutcome>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn publish_staged_preparation(
        &self,
        _workspace_id: String,
        _preparation_id: String,
        _expected_identity: DirIdentity,
    ) -> BoxFuture<'_, FedResult<DirIdentity>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn inspect_workspace_dir(
        &self,
        _workspace_id: String,
    ) -> BoxFuture<'_, FedResult<Option<DirIdentity>>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn probe_repository(
        &self,
        _req: ProbeRepositoryReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<ProbeRepositoryResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn list_tree(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceTreeDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn list_paths(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn read_text_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceFileDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn read_binary_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryReadStream>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn create_binary_file(
        &self,
        _workspace_id: String,
        _rel_path: String,
        _max_bytes: u64,
        _declared_len: Option<u64>,
        _declared_sha256: Option<String>,
        _chunks: mpsc::Receiver<std::result::Result<Bytes, String>>,
    ) -> BoxFuture<'_, FedResult<WorkspaceBinaryCreateResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn create_folder(
        &self,
        _workspace_id: String,
        _rel_path: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn rename_entry(
        &self,
        _workspace_id: String,
        _from: String,
        _to: String,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn delete_entries(
        &self,
        _workspace_id: String,
        _paths: Vec<String>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn git_status(&self, _workspace_id: String) -> BoxFuture<'_, FedResult<WorkspaceGitRepoDto>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn git_clone_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitCloneReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitCloneResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn git_fetch_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitFetchReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitFetchResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn git_push_repo(
        &self,
        _workspace_id: String,
        _req: WorkspaceGitPushReq,
        _credentials: Option<GitCredentials>,
    ) -> BoxFuture<'_, FedResult<WorkspaceGitPushResp>> {
        Box::pin(async {
            Err(FedError::aigis_unavailable(
                "Workspace service is disabled on this site",
            ))
        })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

/// Injected unavailable Share Server implementation for outage testing.
#[derive(Debug, Default, Clone)]
pub struct UnavailableShareService;

impl ShareService for UnavailableShareService {
    fn check_ready(&self) -> BoxFuture<'_, ServiceReadyState> {
        Box::pin(async { ServiceReadyState::Unavailable })
    }

    fn ingest_stream(
        &self,
        _req: ShareIngestStreamReq,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn put_verified_bytes(
        &self,
        _expected_sha256: String,
        _bytes: Vec<u8>,
    ) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn exists(&self, _sha256: String) -> BoxFuture<'_, FedResult<bool>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn open_stream(
        &self,
        _sha256: String,
        _expected_size: Option<u64>,
    ) -> BoxFuture<'_, FedResult<ShareObjectStream>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn fetch_from_peer(
        &self,
        _req: SharePeerFetchReq,
        _local_site_id: String,
    ) -> BoxFuture<'_, FedResult<StoredBlobResult>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn list_complete_digests(&self) -> BoxFuture<'_, FedResult<Vec<String>>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn delete_object(&self, _sha256: String) -> BoxFuture<'_, FedResult<()>> {
        Box::pin(async { Err(FedError::babylon_unavailable("Share Server is unavailable")) })
    }

    fn cleanup_abandoned_staging(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}
