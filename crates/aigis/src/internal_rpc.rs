use crate::workspace_service::LocalWorkspaceService;
use axum::{
    Json, Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, Path, Query, State},
    handler::Handler,
    http::{HeaderMap, StatusCode, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
pub use chobits_protocol::internal_rpc::*;
use chobits_protocol::service_boundaries::*;
use chobits_protocol::types::{FedError, FedResult};
use chobits_protocol::workspace::{WorkspaceFileDto, WorkspaceGitRepoDto, WorkspaceTreeDto};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::ReceiverStream;
// ---------------------------------------------------------------------------
// 3. Workspace Internal Router (`/internal/v1/*`)
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct WorkspaceInternalState {
    pub workspace: Arc<LocalWorkspaceService>,
    pub site_id: String,
    pub max_upload_bytes: u64,
}

pub fn workspace_internal_routes(
    state: WorkspaceInternalState,
    allowed_domains: Vec<String>,
) -> Router {
    let auth_cfg = InternalAuthConfig {
        site_id: state.site_id.clone(),
        allowed_domains,
        allowed_services: vec!["core"],
    };
    Router::new()
        .route("/internal/v1/ready", get(ws_int_ready))
        .route("/internal/v1/workspaces/prepare", post(ws_int_prepare))
        .route("/internal/v1/workspaces/publish", post(ws_int_publish))
        .route("/internal/v1/workspaces/inspect", post(ws_int_inspect))
        .route(
            "/internal/v1/workspaces/cleanup-staging",
            post(ws_int_cleanup_staging),
        )
        .route("/internal/v1/repositories/probe", post(ws_int_probe_repo))
        .route(
            "/internal/v1/workspaces/{ws_id}/tree",
            get(ws_int_list_tree),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/paths",
            get(ws_int_list_paths),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/text",
            get(ws_int_read_text),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/binary",
            get(ws_int_read_binary).put(ws_int_create_binary.layer(DefaultBodyLimit::disable())),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/folders",
            post(ws_int_create_folder),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/rename",
            post(ws_int_rename),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/delete",
            post(ws_int_delete),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/git-status",
            get(ws_int_git_status),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/git-clone",
            post(ws_int_git_clone),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/git-fetch",
            post(ws_int_git_fetch),
        )
        .route(
            "/internal/v1/workspaces/{ws_id}/git-push",
            post(ws_int_git_push),
        )
        // Preview supervision endpoints (Core -> Workspace)
        .route("/internal/v1/previews/catalog", get(ws_int_preview_catalog))
        .route("/internal/v1/previews/files", post(ws_int_preview_files))
        .route(
            "/internal/v1/previews/instances",
            post(ws_int_preview_instances),
        )
        .route("/internal/v1/previews/start", post(ws_int_preview_start))
        .route("/internal/v1/previews/stop", post(ws_int_preview_stop))
        .route("/internal/v1/previews/revoke", post(ws_int_preview_revoke))
        .route("/internal/v1/previews/ticket", post(ws_int_preview_ticket))
        .route_layer(middleware::from_fn_with_state(
            auth_cfg,
            verify_internal_mtls_caller,
        ))
        .with_state(state)
}

async fn ws_int_ready(State(state): State<WorkspaceInternalState>) -> Response {
    match state.workspace.check_ready().await {
        ServiceReadyState::Ok => (StatusCode::OK, Json(json!({ "status": "ok" }))).into_response(),
        _ => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "unavailable" })),
        )
            .into_response(),
    }
}

async fn ws_int_prepare(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPrepareReq>,
) -> FedResult<Json<PrepareWorkspaceOutcome>> {
    let creds = req.credentials.map(GitCredentials::try_from).transpose()?;
    let out = state
        .workspace
        .stage_or_reconcile_preparation(req.spec, creds)
        .await?;
    Ok(Json(out))
}

async fn ws_int_publish(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPublishReq>,
) -> FedResult<Json<DirIdentity>> {
    let id = state
        .workspace
        .publish_staged_preparation(req.workspace_id, req.preparation_id, req.expected_identity)
        .await?;
    Ok(Json(id))
}

async fn ws_int_inspect(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalInspectReq>,
) -> FedResult<Json<InternalInspectResp>> {
    let identity = state
        .workspace
        .inspect_workspace_dir(req.workspace_id)
        .await?;
    Ok(Json(InternalInspectResp { identity }))
}

async fn ws_int_cleanup_staging(State(state): State<WorkspaceInternalState>) -> Json<Value> {
    state.workspace.cleanup_abandoned_staging().await;
    Json(json!({ "ok": true }))
}

async fn ws_int_probe_repo(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalProbeRepoReq>,
) -> FedResult<Json<ProbeRepositoryResp>> {
    let creds = req.credentials.map(GitCredentials::try_from).transpose()?;
    let res = state.workspace.probe_repository(req.req, creds).await?;
    Ok(Json(res))
}

async fn ws_int_list_tree(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
) -> FedResult<Json<WorkspaceTreeDto>> {
    Ok(Json(state.workspace.list_tree(ws_id).await?))
}

async fn ws_int_list_paths(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
) -> FedResult<Json<Vec<String>>> {
    Ok(Json(state.workspace.list_paths(ws_id).await?))
}

async fn ws_int_read_text(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Query(q): Query<InternalPathQuery>,
) -> FedResult<Json<WorkspaceFileDto>> {
    Ok(Json(state.workspace.read_text_file(ws_id, q.path).await?))
}

async fn ws_int_read_binary(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Query(q): Query<InternalPathQuery>,
) -> FedResult<Response> {
    let stream = state.workspace.read_binary_file(ws_id, q.path).await?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::CONTENT_LENGTH, stream.size_bytes.to_string())
        .header(header::ETAG, stream.etag)
        .header("x-chobits-clean-rel", stream.clean_rel)
        .body(Body::from_stream(ReceiverStream::new(stream.rx)))
        .map_err(|e| FedError::Internal(e.into()))
}

async fn ws_int_create_binary(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Query(q): Query<InternalPathQuery>,
    headers: HeaderMap,
    body: Body,
) -> FedResult<Json<WorkspaceBinaryCreateResp>> {
    let max_bytes = headers
        .get("x-chobits-max-bytes")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .unwrap_or(state.max_upload_bytes)
        .min(state.max_upload_bytes);
    let declared_len = headers
        .get("x-chobits-declared-len")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok());
    let declared_sha = headers
        .get("x-chobits-declared-sha256")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(4);
    let pump = tokio::spawn(async move {
        let mut stream = body.into_data_stream();
        while let Some(chunk_res) = stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx
                        .send(Err(format!("Internal upload stream error: {err}")))
                        .await;
                    break;
                }
            }
        }
    });
    let res = state
        .workspace
        .create_binary_file(ws_id, q.path, max_bytes, declared_len, declared_sha, rx)
        .await;
    pump.abort();
    Ok(Json(res?))
}

async fn ws_int_create_folder(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalFolderReq>,
) -> FedResult<Json<Value>> {
    state.workspace.create_folder(ws_id, req.path).await?;
    Ok(Json(json!({ "ok": true })))
}

async fn ws_int_rename(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalRenameReq>,
) -> FedResult<Json<Value>> {
    state
        .workspace
        .rename_entry(ws_id, req.from, req.to)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn ws_int_delete(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalDeleteReq>,
) -> FedResult<Json<Value>> {
    state.workspace.delete_entries(ws_id, req.paths).await?;
    Ok(Json(json!({ "deleted": true })))
}

async fn ws_int_git_status(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
) -> FedResult<Json<WorkspaceGitRepoDto>> {
    Ok(Json(state.workspace.git_status(ws_id).await?))
}

async fn ws_int_git_clone(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalGitCloneReq>,
) -> FedResult<Json<WorkspaceGitCloneResp>> {
    let creds = req.credentials.map(GitCredentials::try_from).transpose()?;
    Ok(Json(state.workspace.git_clone_repo(ws_id, req.req, creds).await?))
}

async fn ws_int_git_fetch(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalGitFetchReq>,
) -> FedResult<Json<WorkspaceGitFetchResp>> {
    let creds = req.credentials.map(GitCredentials::try_from).transpose()?;
    Ok(Json(state.workspace.git_fetch_repo(ws_id, req.req, creds).await?))
}

async fn ws_int_git_push(
    State(state): State<WorkspaceInternalState>,
    Path(ws_id): Path<String>,
    Json(req): Json<InternalGitPushReq>,
) -> FedResult<Json<WorkspaceGitPushResp>> {
    let creds = req.credentials.map(GitCredentials::try_from).transpose()?;
    Ok(Json(state.workspace.git_push_repo(ws_id, req.req, creds).await?))
}

// Preview internal endpoints on Workspace
async fn ws_int_preview_catalog(State(state): State<WorkspaceInternalState>) -> Json<Value> {
    let Some(manager) = state.workspace.previews() else {
        return Json(json!({ "installed": false, "manifests": [] }));
    };
    Json(json!({
        "installed": true,
        "manifests": manager.installed_manifests_json(),
    }))
}

async fn ws_int_preview_files(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalInspectReq>,
) -> FedResult<Json<Vec<String>>> {
    let paths = state.workspace.list_paths(req.workspace_id).await?;
    Ok(Json(paths))
}

async fn ws_int_preview_instances(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPreviewListReq>,
) -> FedResult<Json<Value>> {
    let Some(manager) = state.workspace.previews() else {
        return Err(FedError::NotFound("Preview service disabled".into()));
    };
    let active = manager.list_active_for_owner(req.workspace_id, req.user_id);
    Ok(Json(json!({ "active": active })))
}

async fn ws_int_preview_start(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPreviewStartReq>,
) -> FedResult<Json<Value>> {
    let Some(manager) = state.workspace.previews() else {
        return Err(FedError::NotFound("Preview service disabled".into()));
    };
    let id = manager
        .launch_instance_unchecked(
            req.actor_address,
            req.user_id,
            req.thread,
            req.workspace_id,
            req.plugin,
            req.name,
            req.inputs,
        )
        .await?;
    Ok(Json(json!({ "id": id })))
}

async fn ws_int_preview_stop(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPreviewInstanceOpReq>,
) -> FedResult<Json<Value>> {
    let Some(manager) = state.workspace.previews() else {
        return Err(FedError::NotFound("Preview service disabled".into()));
    };
    manager.stop_instance_for_owner(&req.instance_id, req.user_id, &req.thread)?;
    Ok(Json(json!({ "stopped": true })))
}

async fn ws_int_preview_revoke(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPreviewRevokeReq>,
) -> Json<Value> {
    if let Some(manager) = state.workspace.previews() {
        manager.revoke_matching(req.plugin_id.as_deref(), req.thread.as_ref(), req.user_id);
    }
    Json(json!({ "ok": true }))
}

async fn ws_int_preview_ticket(
    State(state): State<WorkspaceInternalState>,
    Json(req): Json<InternalPreviewInstanceOpReq>,
) -> FedResult<Json<Value>> {
    let Some(manager) = state.workspace.previews() else {
        return Err(FedError::NotFound("Preview service disabled".into()));
    };
    let (origin, ticket) =
        manager.mint_ticket_for_owner(&req.instance_id, req.user_id, &req.thread)?;
    Ok(Json(json!({ "origin": origin, "ticket": ticket })))
}
