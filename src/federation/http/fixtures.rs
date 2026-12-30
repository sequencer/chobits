//! Test-only composite router for in-process collaboration fixtures.
//! Production listeners expose grants and authorization callbacks only.
use super::*;
use crate::federation::blobs::{guess_media_type, sanitize_attachment_name, validate_digest};
use crate::federation::db::dt_to_ms;
use crate::federation::types::new_uuid_v4;
use axum::handler::Handler;
use chrono::Utc;

pub fn routes(engine: FederationEngine) -> Router {
    let authed =
        human_routes_inner()
            .merge(file_routes())
            .route_layer(middleware::from_fn_with_state(
                engine.clone(),
                authenticate_test_local_middleware,
            ));
    let worker = worker_routes_inner(engine.clone());
    let agent = agent_routes_inner(engine.clone());
    Router::new()
        .merge(prefixed_probe_routes("api", false))
        .merge(prefixed_probe_routes("worker", false))
        .route("/api/v1/users/map", post(map_human_user))
        .merge(authed)
        .merge(worker)
        .merge(agent)
        .with_state(engine.clone())
        .merge(peer_routes(engine))
}

pub fn peer_routes(engine: FederationEngine) -> Router {
    super::peer_routes(engine.clone()).merge(
        Router::new()
            .route("/peer/v1/blobs/{sha256}", get(peer_download_blob))
            .route_layer(middleware::from_fn_with_state(
                engine.clone(),
                verify_peer_spiffe_layer,
            ))
            .with_state(engine),
    )
}

fn file_routes() -> Router<FederationEngine> {
    Router::new()
        .route(
            "/api/v1/blobs",
            post(upload_blob_human).layer(DefaultBodyLimit::disable()),
        )
        .route("/api/v1/blobs/{sha256}", get(download_blob_human))
        .route(
            "/api/v1/threads/{thread_id}/files",
            get(list_thread_files).delete(delete_thread_files_batch),
        )
        .route(
            "/api/v1/threads/{thread_id}/files/{*path}",
            get(read_thread_file)
                .put(put_thread_file.layer(DefaultBodyLimit::disable()))
                .delete(delete_thread_file_path),
        )
        .route(
            "/api/v1/threads/{thread_id}/folders",
            post(create_thread_folder),
        )
        .route(
            "/api/v1/threads/{thread_id}/files-rename",
            post(rename_thread_file),
        )
        .route(
            "/api/v1/threads/{thread_id}/git/status",
            get(get_thread_git_status),
        )
}

async fn authenticate_test_local_middleware(
    State(engine): State<FederationEngine>,
    mut req: Request,
    next: Next,
) -> Response {
    if let Some(tok) = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(ctx) = engine.resolve_attempt_token(tok).await
    {
        req.extensions_mut().insert(Actor {
            address: ctx.conversation_address.clone(),
            is_human: false,
            user_id: None,
        });
        req.extensions_mut().insert(ctx);
        return next.run(req).await;
    }
    if let Some(raw_actor) = req
        .headers()
        .get("x-chobits-actor")
        .and_then(|v| v.to_str().ok())
    {
        if let Ok(addr) = Address::from_str(raw_actor.trim())
            && let Ok(actor) = engine.resolve_local_actor(&addr).await
        {
            req.extensions_mut().insert(actor);
            return next.run(req).await;
        }
    }
    authenticate_proxy_middleware(State(engine), req, next).await
}

// ---------------------------------------------------------------------------
// Blobs (human, agent, peer)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct BlobUploadQuery {
    name: Option<String>,
    thread_id: Option<String>,
}

async fn record_verified_blob_stage(
    engine: &FederationEngine,
    actor: &Actor,
    tref: &crate::federation::types::ThreadRef,
    sha: &str,
    name: &str,
    media_type: &str,
    size_bytes: u64,
    format: Option<&str>,
    file_count: Option<i64>,
    base_commit: Option<&str>,
) -> FedResult<()> {
    let now_ms = dt_to_ms(Utc::now());
    let actor_canon = actor.address.as_canonical();
    let mut tx = engine.db.begin_write().await?;
    sqlx::query(
        "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes)
         VALUES ($1, $2, $3, $4)",
    )
    .bind(engine.site_id())
    .bind(sha)
    .bind(media_type)
    .bind(size_bytes as i64)
    .execute(&mut *tx)
    .await?;

    // Refresh existing stage timestamp when the same manifest is re-uploaded in this scope
    // (`docs/server-spec.md` §7.5 "Stage").
    let updated = sqlx::query(
        "UPDATE blob_stages
         SET staged_at = $1, media_type = $7, size_bytes = $8, format = $9, file_count = $10, base_commit = $11
         WHERE site_id = $2 AND home_site = $3 AND thread_id = $4
           AND lower(actor_address) = lower($5) AND sha256 = $6 AND name = $12",
    )
    .bind(now_ms)
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(&actor_canon)
    .bind(sha)
    .bind(media_type)
    .bind(size_bytes as i64)
    .bind(format)
    .bind(file_count)
    .bind(base_commit)
    .bind(name)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        sqlx::query(
            "INSERT INTO blob_stages (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, file_count, base_commit, created_at, staged_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $13)",
        )
        .bind(new_uuid_v4().to_string())
        .bind(engine.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&actor_canon)
        .bind(sha)
        .bind(name)
        .bind(media_type)
        .bind(size_bytes as i64)
        .bind(format)
        .bind(file_count)
        .bind(base_commit)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn store_blob_and_stage_streaming(
    engine: &FederationEngine,
    actor: &Actor,
    tref: &crate::federation::types::ThreadRef,
    headers: &HeaderMap,
    q: &BlobUploadQuery,
    body: Body,
) -> FedResult<Value> {
    use tokio_stream::StreamExt;

    if crate::federation::gc::is_site_gc_active(engine.db.pool(), engine.site_id()).await? {
        return Err(FedError::babylon_unavailable(
            "Share Server writes are paused during offline garbage collection",
        ));
    }

    let max_bytes = engine.config.max_blob_bytes;
    let name = q
        .name
        .as_deref()
        .or_else(|| {
            headers
                .get("x-chobits-filename")
                .and_then(|v| v.to_str().ok())
        })
        .map(sanitize_attachment_name)
        .unwrap_or_else(|| "artifact.bin".into());
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| guess_media_type(&name))
        .to_owned();
    let format = headers
        .get("x-chobits-format")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let file_count = headers
        .get("x-chobits-file-count")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok());
    let base_commit = headers
        .get("x-chobits-base-commit")
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);

    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(4);
    let pump = tokio::spawn(async move {
        let mut data_stream = body.into_data_stream();
        while let Some(chunk_res) = data_stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx
                        .send(Err(format!("Blob upload stream error: {err}")))
                        .await;
                    break;
                }
            }
        }
    });

    let stored = engine
        .share
        .ingest_stream(
            crate::federation::service_boundaries::ShareIngestStreamReq {
                max_bytes,
                expected_sha256: None,
                expected_size: None,
                chunks: rx,
            },
        )
        .await;
    pump.abort();
    let stored = stored?;

    record_verified_blob_stage(
        engine,
        actor,
        tref,
        &stored.sha256,
        &name,
        &media_type,
        stored.size_bytes,
        format.as_deref(),
        file_count,
        base_commit.as_deref(),
    )
    .await?;

    Ok(json!({
        "sha256": stored.sha256,
        "name": name,
        "media_type": media_type,
        "size_bytes": stored.size_bytes,
        "format": format,
        "file_count": file_count,
        "base_commit": base_commit,
    }))
}

async fn upload_blob_agent(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    headers: HeaderMap,
    Query(q): Query<BlobUploadQuery>,
    body: Body,
) -> FedResult<Json<Value>> {
    if ctx.read_only {
        return Err(FedError::Forbidden(
            "Artifact upload disabled on read-only or side-query attempts".into(),
        ));
    }
    let actor = Actor {
        address: ctx.conversation_address.clone(),
        is_human: false,
        user_id: None,
    };
    Ok(Json(
        store_blob_and_stage_streaming(&engine, &actor, &ctx.thread, &headers, &q, body).await?,
    ))
}

async fn upload_blob_human(
    State(engine): State<FederationEngine>,
    agent_ctx: Option<Extension<AttemptTokenContext>>,
    Extension(actor): Extension<Actor>,
    headers: HeaderMap,
    Query(q): Query<BlobUploadQuery>,
    body: Body,
) -> FedResult<Json<Value>> {
    if let Some(ctx) = agent_ctx {
        return upload_blob_agent(State(engine), ctx, headers, Query(q), body).await;
    }
    let tref = match q
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw_tid) => {
            let (_, tref) = engine.resolve_thread_ref(raw_tid).await?;
            let role = engine
                .get_actor_thread_role_pool(&tref, &actor)
                .await?
                .map(|(_, r)| r);
            if !role.is_some_and(|r| r.can_talk()) {
                return Err(FedError::Forbidden(
                    "Talk permission on thread required to upload artifacts".into(),
                ));
            }
            tref
        }
        None => {
            if !actor.is_human {
                return Err(FedError::Forbidden(
                    "thread_id query parameter is required for non-human blob uploads".into(),
                ));
            }
            crate::federation::types::ThreadRef {
                home_site: engine.site_id().to_owned(),
                thread_id: String::new(),
            }
        }
    };
    Ok(Json(
        store_blob_and_stage_streaming(&engine, &actor, &tref, &headers, &q, body).await?,
    ))
}

async fn serve_blob_bytes(
    engine: &FederationEngine,
    sha: &str,
    download_name: Option<&str>,
    as_attachment: bool,
) -> FedResult<Response> {
    let _ = validate_digest(sha)?;
    let media_type: String =
        sqlx::query_scalar("SELECT media_type FROM blobs WHERE site_id = $1 AND sha256 = $2")
            .bind(engine.site_id())
            .bind(sha)
            .fetch_optional(engine.db.pool())
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Blob '{sha}' not found")))?;
    let stream_obj = engine.share.open_stream(sha.to_owned(), None).await?;
    let size = stream_obj.size_bytes;
    let stream = ReceiverStream::new(stream_obj.rx);
    let mut builder = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if as_attachment {
        let safe_name = sanitize_attachment_name(download_name.unwrap_or("artifact.bin"));
        let lower_mt = media_type.to_ascii_lowercase();
        let effective_mt = if lower_mt.contains("html")
            || lower_mt.contains("svg")
            || lower_mt.contains("javascript")
            || lower_mt.contains("xml")
        {
            "application/octet-stream"
        } else {
            media_type.as_str()
        };
        builder = builder
            .header(header::CONTENT_TYPE, effective_mt)
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{safe_name}\""),
            )
            .header("content-security-policy", "sandbox");
    } else {
        builder = builder.header(header::CONTENT_TYPE, "application/octet-stream");
    }
    Ok(builder.body(Body::from_stream(stream)).unwrap())
}

async fn find_manifest_in_thread(
    engine: &FederationEngine,
    tref: &crate::federation::types::ThreadRef,
    sha: &str,
) -> Option<crate::federation::types::AttachmentManifest> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT p.attachments_json
         FROM blob_post_refs r
         JOIN thread_posts p
           ON p.site_id = r.site_id AND p.home_site = r.home_site
          AND p.thread_id = r.thread_id AND p.seq = r.post_seq
         WHERE r.site_id = $1 AND r.home_site = $2 AND r.thread_id = $3 AND r.sha256 = $4
         ORDER BY r.post_seq DESC LIMIT 5",
    )
    .bind(engine.site_id())
    .bind(&tref.home_site)
    .bind(&tref.thread_id)
    .bind(sha)
    .fetch_all(engine.db.pool())
    .await
    .ok()?;
    for raw in rows {
        if let Ok(atts) =
            serde_json::from_str::<Vec<crate::federation::types::AttachmentManifest>>(&raw)
            && let Some(m) = atts
                .into_iter()
                .find(|a| a.sha256.eq_ignore_ascii_case(sha))
        {
            return Some(m);
        }
    }
    None
}

async fn ensure_blob_cached_from_home(
    engine: &FederationEngine,
    tref: &crate::federation::types::ThreadRef,
    sha: &str,
) -> FedResult<Option<String>> {
    let manifest = find_manifest_in_thread(engine, tref, sha).await;
    let name = manifest.as_ref().map(|m| m.name.clone());
    let local_db_row = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM blobs WHERE site_id = $1 AND sha256 = $2",
    )
    .bind(engine.site_id())
    .bind(sha)
    .fetch_one(engine.db.pool())
    .await?
        > 0;
    // Propagate backend/service outage (`?`): an unavailable Share Server never establishes a cache miss (`server-spec.md` §7.3).
    let has_local = if local_db_row {
        engine.share.exists(sha.to_owned()).await?
    } else {
        false
    };
    if !has_local && tref.home_site != engine.site_id() {
        let Some(m) = manifest else {
            return Err(FedError::NotFound(format!(
                "Blob manifest '{sha}' not found"
            )));
        };
        engine
            .fetch_blob_from_peer_for_thread(
                &tref.home_site,
                tref,
                None,
                sha,
                m.size_bytes,
                Some(&m.media_type),
            )
            .await?;
    }
    Ok(name)
}

async fn download_blob_agent(
    State(engine): State<FederationEngine>,
    Extension(ctx): Extension<AttemptTokenContext>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    let sha = sha256.trim().to_ascii_lowercase();
    let _ = validate_digest(&sha)?;
    let check_agent_allowed = || async {
        let allowed: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM blob_post_refs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND sha256 = $4
             UNION
             SELECT 1 FROM blob_stages
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(actor_address) = lower($5) AND sha256 = $4
             LIMIT 1",
        )
        .bind(engine.site_id())
        .bind(&ctx.thread.home_site)
        .bind(&ctx.thread.thread_id)
        .bind(&sha)
        .bind(ctx.conversation_address.as_canonical())
        .fetch_optional(engine.db.pool())
        .await?;
        Ok::<bool, FedError>(allowed.is_some())
    };
    if !check_agent_allowed().await? {
        return Err(FedError::Forbidden(
            "Blob is not attached to or staged in this agent's thread".into(),
        ));
    }
    let name = ensure_blob_cached_from_home(&engine, &ctx.thread, &sha).await?;
    // Recheck authorization after any network fetch from home (Finding 21).
    if !check_agent_allowed().await? {
        return Err(FedError::Forbidden("Blob authorization revoked".into()));
    }
    serve_blob_bytes(&engine, &sha, name.as_deref(), true).await
}

async fn download_blob_human(
    State(engine): State<FederationEngine>,
    agent_ctx: Option<Extension<AttemptTokenContext>>,
    Extension(actor): Extension<Actor>,
    Path(sha256): Path<String>,
) -> FedResult<Response> {
    if let Some(ctx) = agent_ctx {
        return download_blob_agent(State(engine), ctx, Path(sha256)).await;
    }
    let sha = sha256.trim().to_ascii_lowercase();
    let _ = validate_digest(&sha)?;
    let actor_addr = actor.address.as_canonical();

    let find_authorized_thread = || async {
        // 1. Check staged upload by this actor.
        if let Some(sr) = sqlx::query(
            "SELECT home_site, thread_id, name FROM blob_stages
             WHERE site_id = $1 AND sha256 = $2 AND lower(actor_address) = lower($3)
             LIMIT 1",
        )
        .bind(engine.site_id())
        .bind(&sha)
        .bind(&actor_addr)
        .fetch_optional(engine.db.pool())
        .await?
        {
            return Ok::<Option<(crate::federation::types::ThreadRef, Option<String>)>, FedError>(
                Some((
                    crate::federation::types::ThreadRef {
                        home_site: sr.get(0),
                        thread_id: sr.get(1),
                    },
                    Some(sr.get(2)),
                )),
            );
        }
        // 2. Check published references in any thread the viewer can currently read.
        let refs = sqlx::query(
            "SELECT DISTINCT home_site, thread_id FROM blob_post_refs
             WHERE site_id = $1 AND sha256 = $2",
        )
        .bind(engine.site_id())
        .bind(&sha)
        .fetch_all(engine.db.pool())
        .await?;
        for r in refs {
            let tref = crate::federation::types::ThreadRef {
                home_site: r.get(0),
                thread_id: r.get(1),
            };
            if engine
                .get_actor_thread_role_pool(&tref, &actor)
                .await?
                .is_some()
            {
                return Ok(Some((tref, None)));
            }
        }
        Ok(None)
    };

    let Some((tref, staged_name)) = find_authorized_thread().await? else {
        return Err(FedError::Forbidden(
            "Not authorized to download this blob".into(),
        ));
    };
    let fetched_name = ensure_blob_cached_from_home(&engine, &tref, &sha).await?;
    // Recheck authorization after any peer fetch (Finding 21).
    if find_authorized_thread().await?.is_none() {
        return Err(FedError::Forbidden("Blob authorization revoked".into()));
    }
    serve_blob_bytes(&engine, &sha, fetched_name.or(staged_name).as_deref(), true).await
}

#[derive(Deserialize)]
struct PeerBlobQuery {
    home_site: Option<String>,
    thread_id: Option<String>,
    operation_id: Option<String>,
}

async fn peer_download_blob(
    State(engine): State<FederationEngine>,
    peer: Option<Extension<VerifiedPeerInfo>>,
    Path(sha256): Path<String>,
    Query(q): Query<PeerBlobQuery>,
) -> FedResult<Response> {
    let peer_site = peer
        .map(|Extension(p)| p.site_id)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::Forbidden("Verified peer identity required".into()))?;
    let sha = sha256.trim().to_ascii_lowercase();
    let home_site = q
        .home_site
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("home_site query parameter required".into()))?;
    let thread_id = q
        .thread_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| FedError::BadRequest("thread_id query parameter required".into()))?;
    let op_id = q
        .operation_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !crate::federation::blobs::is_blob_authorized_for_peer_in_thread(
        engine.db.pool(),
        engine.site_id(),
        &peer_site,
        home_site,
        thread_id,
        op_id,
        &sha,
    )
    .await?
    {
        return Err(FedError::Forbidden(
            "Blob not authorized for peer site in this thread".into(),
        ));
    }
    serve_blob_bytes(&engine, &sha, None, false).await
}

async fn resolve_authorized_ws_key_with_tref(
    engine: &FederationEngine,
    actor: &Actor,
    route_id: &str,
    require_write: bool,
) -> FedResult<(crate::federation::types::ThreadRef, String)> {
    let (_lid, tref) = engine.resolve_thread_ref(route_id).await?;
    let role = engine
        .get_actor_thread_role_pool(&tref, actor)
        .await?
        .map(|(_, r)| r)
        .ok_or_else(|| {
            FedError::Forbidden("Not authorized to access this thread workspace".into())
        })?;
    if require_write && !role.can_talk() {
        return Err(FedError::Forbidden(
            "Write access (talk role or higher) required for workspace mutations".into(),
        ));
    }

    let ws_id = engine.ensure_workspace_initialized(&tref).await?;
    Ok((tref, ws_id.hyphenated().to_string()))
}

async fn resolve_authorized_ws_key(
    engine: &FederationEngine,
    actor: &Actor,
    route_id: &str,
    require_write: bool,
) -> FedResult<String> {
    Ok(
        resolve_authorized_ws_key_with_tref(engine, actor, route_id, require_write)
            .await?
            .1,
    )
}

async fn list_thread_files(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, false).await?;
    Ok(Json(serde_json::to_value(
        engine.workspace.list_tree(ws_key).await?,
    )?))
}

fn wants_binary_download(headers: &HeaderMap) -> bool {
    let Some(accept) = headers.get(header::ACCEPT).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let lower = accept.to_ascii_lowercase();
    lower.contains("application/octet-stream") && !lower.contains("application/json")
}

fn is_octet_stream_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next())
        .is_some_and(|mt| mt.trim().eq_ignore_ascii_case("application/octet-stream"))
}

async fn read_thread_file(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, rel)): Path<(String, String)>,
    headers: HeaderMap,
) -> FedResult<Response> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, false).await?;
    if wants_binary_download(&headers) {
        let stream = engine.workspace.read_binary_file(ws_key, rel).await?;
        let safe_name = sanitize_attachment_name(&stream.clean_rel);
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(header::CONTENT_LENGTH, stream.size_bytes.to_string())
            .header(header::ETAG, stream.etag)
            .header(
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{safe_name}\""),
            )
            .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
            .header(header::CONTENT_SECURITY_POLICY, "sandbox")
            .body(Body::from_stream(ReceiverStream::new(stream.rx)))
            .map_err(|e| FedError::Internal(e.into()));
    }

    let dto = engine.workspace.read_text_file(ws_key, rel).await?;
    let etag = dto.etag.clone();
    Ok((
        StatusCode::OK,
        [(header::ETAG, etag)],
        Json(serde_json::to_value(dto)?),
    )
        .into_response())
}

async fn put_thread_file_binary(
    engine: &FederationEngine,
    actor: &Actor,
    thread_id: &str,
    rel: &str,
    headers: &HeaderMap,
    body: Body,
) -> FedResult<Response> {
    use tokio_stream::StreamExt;

    let (tref, ws_key) =
        resolve_authorized_ws_key_with_tref(engine, actor, thread_id, true).await?;

    if headers.contains_key(header::IF_MATCH) {
        return Err(FedError::BadRequest(
            "Workspace PUT is create-only and does not accept If-Match; use If-None-Match: *"
                .into(),
        ));
    }
    let if_none_match_vals: Vec<&axum::http::HeaderValue> =
        headers.get_all(header::IF_NONE_MATCH).iter().collect();
    if if_none_match_vals.len() != 1
        || !if_none_match_vals[0]
            .to_str()
            .is_ok_and(|v| v.trim() == "*")
    {
        return Err(FedError::BadRequest(
            "Workspace PUT is create-only and requires If-None-Match: *".into(),
        ));
    }

    let max_bytes = engine.config.max_workspace_upload_bytes;
    let declared_len: Option<u64> = match headers.get(header::CONTENT_LENGTH) {
        Some(v) => {
            let s = v
                .to_str()
                .map_err(|_| FedError::BadRequest("Invalid Content-Length header".into()))?;
            let len = s
                .trim()
                .parse::<u64>()
                .map_err(|_| FedError::BadRequest("Invalid Content-Length header".into()))?;
            if len > max_bytes {
                return Err(FedError::PayloadTooLarge(format!(
                    "Workspace upload exceeds max_workspace_upload_bytes ({max_bytes})"
                )));
            }
            Some(len)
        }
        None => None,
    };
    let declared_sha256: Option<String> = headers
        .get("x-content-sha256")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let (tx, rx) = mpsc::channel::<std::result::Result<Bytes, String>>(4);
    let pump = tokio::spawn(async move {
        let mut data_stream = body.into_data_stream();
        while let Some(chunk_res) = data_stream.next().await {
            match chunk_res {
                Ok(chunk) => {
                    if tx.send(Ok(chunk)).await.is_err() {
                        break;
                    }
                }
                Err(err) => {
                    let _ = tx
                        .send(Err(format!("Workspace upload stream error: {err}")))
                        .await;
                    break;
                }
            }
        }
    });

    // Recheck live talk permission before dispatching create-only install (`server-spec.md` §7.1).
    let rechecked_role = engine
        .get_actor_thread_role_pool(&tref, actor)
        .await?
        .map(|(_, r)| r);
    if !rechecked_role.is_some_and(|r| r.can_talk()) {
        pump.abort();
        return Err(FedError::Forbidden(
            "Write access (talk role or higher) required for workspace mutations".into(),
        ));
    }

    let created = engine
        .workspace
        .create_binary_file(
            ws_key,
            rel.to_owned(),
            max_bytes,
            declared_len,
            declared_sha256,
            rx,
        )
        .await;
    pump.abort();
    let created = created?;

    let new_etag = created.etag.clone();
    let resp_body = json!({
        "path": created.path,
        "size_bytes": created.size_bytes,
        "etag": new_etag,
    });
    Ok((
        StatusCode::CREATED,
        [(header::ETAG, new_etag)],
        Json(resp_body),
    )
        .into_response())
}

async fn put_thread_file(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, rel)): Path<(String, String)>,
    headers: HeaderMap,
    body: Body,
) -> FedResult<Response> {
    if !is_octet_stream_content_type(&headers) {
        return Ok((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            Json(crate::federation::types::HttpErrorEnvelope {
                error: "Workspace PUT only accepts application/octet-stream raw uploads".into(),
                status: 415,
                details: Some(json!({ "code": "unsupported_media_type" })),
            }),
        )
            .into_response());
    }
    put_thread_file_binary(&engine, &actor, &thread_id, &rel, &headers, body).await
}

async fn delete_thread_file_path(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path((thread_id, rel)): Path<(String, String)>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, true).await?;
    engine.workspace.delete_entries(ws_key, vec![rel]).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
struct DeleteFilesBatchBody {
    paths: Vec<String>,
}

async fn delete_thread_files_batch(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<DeleteFilesBatchBody>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, true).await?;
    engine.workspace.delete_entries(ws_key, body.paths).await?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
struct FolderBody {
    path: String,
}

async fn create_thread_folder(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<FolderBody>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, true).await?;
    engine.workspace.create_folder(ws_key, body.path).await?;
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct RenameBody {
    from: String,
    to: String,
}

async fn rename_thread_file(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
    Json(body): Json<RenameBody>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, true).await?;
    engine
        .workspace
        .rename_entry(ws_key, body.from, body.to)
        .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn get_thread_git_status(
    State(engine): State<FederationEngine>,
    Extension(actor): Extension<Actor>,
    Path(thread_id): Path<String>,
) -> FedResult<Json<Value>> {
    let ws_key = resolve_authorized_ws_key(&engine, &actor, &thread_id, false).await?;
    Ok(Json(serde_json::to_value(
        engine.workspace.git_status(ws_key).await?,
    )?))
}
