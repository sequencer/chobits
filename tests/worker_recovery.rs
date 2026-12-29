//! Independent adapters may outlive a site process. Exercise persisted deadlines
//! without background tasks, network timing, or sleeps.
mod common;

use chobits::federation::studio_store::{CreateThreadReq, SpawnAgentDirectReq, SubmitPostReq};
use chobits::federation::types::{CheckpointRequest, ClaimTurnRequest};
use chobits::federation::{FederationEngine, SiteConfig};
use common::poll_idle_worker;
use uuid::Uuid;

#[tokio::test]
async fn startup_expires_only_due_attempts_and_reconciles_removed_limits() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = SiteConfig::builder()
        .site_id("recovery")
        .endpoint("http://127.0.0.1:8787")
        .database_url(dir.path().join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(dir.path().to_path_buf()))
        .workspaces_dir(Some(dir.path().join("workspaces")))
        .key_path(Some(dir.path().join("site.key")))
        .worker_token(Some("test-token".into()))
        .build();
    config
        .harness_permission_limits
        .insert("codex".into(), "read-only".into());
    let engine = common::services::open(config.clone()).await.unwrap();
    assert!(engine.check_readiness().await.ready);
    assert!(
        engine
            .build_local_worker_catalog(None)
            .await
            .unwrap()
            .is_empty()
    );

    let actor = engine
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let thread = engine
        .create_studio_thread(
            &actor,
            CreateThreadReq {
                title: "Restart test".into(),
                body: Some("Prepare two agents".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["threadId"].as_str().unwrap();
    let mut attempts = Vec::new();
    for harness in ["codex", "agy"] {
        poll_idle_worker(&engine, harness).await;
        let agent = engine
            .spawn_direct_agent(
                &actor,
                SpawnAgentDirectReq {
                    thread_id: tid.into(),
                    harness: Some(harness.into()),
                    name: Some(format!("{harness}-agent")),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        engine
            .submit_studio_post(
                &actor,
                tid,
                SubmitPostReq {
                    text: Some(format!(
                        "@{} check this",
                        agent["address"].as_str().unwrap()
                    )),
                    ..Default::default()
                },
                None,
                0,
            )
            .await
            .unwrap();
        let claimed = engine
            .claim_turn(ClaimTurnRequest {
                worker_id: format!("{harness}-worker"),
                worker_instance_id: Uuid::new_v4(),
                harness: harness.into(),
                supports_steer: false,
                lease_seconds: 60,
                wait_ms: 0,
            })
            .await
            .unwrap()
            .unwrap();
        if harness == "agy" {
            engine
                .process_checkpoint(
                    claimed.attempt_id,
                    CheckpointRequest::Running {
                        checkpoint_seq: 0,
                        lease_seconds: 60,
                        acked_steer_seq: 0,
                        session_id: String::new(),
                        raw_frames: vec![],
                        status_events: vec![],
                        usage: None,
                    },
                )
                .await
                .unwrap();
        } else {
            assert_eq!(claimed.harness_binding.permission, "read-only");
        }
        attempts.push(claimed.attempt_id);
    }
    let policy_version = |engine: &FederationEngine| {
        let pool = engine.db.pool().clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT permission_policy_version FROM worker_policy_states WHERE worker_address = 'codex@recovery'"
            ).fetch_one(&pool).await.unwrap()
        }
    };
    let before = policy_version(&engine).await;
    // Simulate the end of both leases while the server is offline.
    sqlx::query("UPDATE turn_attempts SET lease_expires_at = 1")
        .execute(engine.db.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE harness_worker_leases SET lease_expires_at = 1")
        .execute(engine.db.pool())
        .await
        .unwrap();
    drop(engine);
    config.harness_permission_limits.clear();
    let engine = common::services::open(config).await.unwrap();
    engine.recover_on_startup().await.unwrap(); // recovery is idempotent
    assert_eq!(policy_version(&engine).await, before + 1);
    assert!(
        engine
            .build_local_worker_catalog(None)
            .await
            .unwrap()
            .is_empty()
    );
    for (id, expected_attempt, expected_turn, requeues) in [
        (attempts[0], "expired_requeued", "queued", 1),
        (attempts[1], "expired_reconciling", "reconciling", 0),
    ] {
        let state: (String, String, i64) = sqlx::query_as(
            "SELECT a.status, t.status, t.unstarted_requeue_count
             FROM turn_attempts a JOIN turns t ON a.turn_id = t.id WHERE a.id = $1",
        )
        .bind(id.to_string())
        .fetch_one(engine.db.pool())
        .await
        .unwrap();
        assert_eq!(
            state,
            (expected_attempt.into(), expected_turn.into(), requeues)
        );
    }
}

#[tokio::test]
async fn core_starts_without_workspace_or_blob_dirs_and_queues_uninitialized_turns_while_claiming_initialized()
{
    use chobits::federation::service_boundaries::{
        UnavailableShareService, UnavailableWorkspaceService,
    };
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let ws_dir = dir.path().join("never-created-workspaces");
    let blobs_dir = dir.path().join("state").join("blobs");
    let config = SiteConfig::builder()
        .site_id("core-only")
        .endpoint("http://127.0.0.1:8787")
        .database_url(dir.path().join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(dir.path().join("state")))
        .workspaces_dir(Some(ws_dir.clone()))
        .key_path(Some(dir.path().join("state").join("site.key")))
        .worker_token(Some("test-token".into()))
        .build();

    let engine = FederationEngine::open_with_services(
        config,
        Arc::new(UnavailableWorkspaceService),
        Arc::new(UnavailableShareService),
    )
    .await
    .unwrap();

    // Core startup MUST NOT create <workspaces_dir> or <state_dir>/blobs on disk (`docs/server-spec.md` §8.2).
    assert!(!ws_dir.exists(), "core must not create workspaces_dir");
    assert!(!blobs_dir.exists(), "core must not create blobs dir");

    let alice = engine
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let thread_uninit = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Uninitialized tree".into(),
                body: Some("Initial post".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid_uninit = thread_uninit["threadId"].as_str().unwrap().to_owned();

    // Text and workspace-link posts commit cleanly even while Workspace & Share are unavailable.
    let post_res = engine
        .submit_studio_post(
            &alice,
            &tid_uninit,
            SubmitPostReq {
                text: Some("See file:///src/main.rs for details".into()),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    assert_eq!(post_res["seq"].as_i64(), Some(2));
    let detail = engine
        .get_studio_thread_detail(&alice, &tid_uninit, false)
        .await
        .unwrap();
    assert_eq!(detail["posts"].as_array().unwrap().len(), 2);

    // Spawn agents on two threads: one uninitialized, one already initialized.
    poll_idle_worker(&engine, "codex").await;
    let thread_init = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "Already initialized tree".into(),
                body: Some("Ready".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid_init = thread_init["threadId"].as_str().unwrap().to_owned();
    sqlx::query(
        "UPDATE thread_workspaces SET initialized = 1 WHERE site_id = 'core-only' AND thread_id = $1",
    )
    .bind(&tid_init)
    .execute(engine.db.pool())
    .await
    .unwrap();

    // Concurrent spawn decisions serialize via `spawn_locks` without workspace locks.
    let ag_uninit = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid_uninit.clone(),
                harness: Some("codex".into()),
                name: Some("agent-a".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let ag_init = engine
        .spawn_direct_agent(
            &alice,
            SpawnAgentDirectReq {
                thread_id: tid_init.clone(),
                harness: Some("codex".into()),
                name: Some("agent-b".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    // Queue a turn on the uninitialized thread first, then on the initialized thread.
    engine
        .submit_studio_post(
            &alice,
            &tid_uninit,
            SubmitPostReq {
                text: Some(format!("@{} blocked", ag_uninit["address"].as_str().unwrap())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();
    engine
        .submit_studio_post(
            &alice,
            &tid_init,
            SubmitPostReq {
                text: Some(format!("@{} ready", ag_init["address"].as_str().unwrap())),
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .unwrap();

    // Worker claim skips the blocked uninitialized thread and claims the ready initialized turn!
    let worker_inst = Uuid::new_v4();
    let claimed = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: "codex-w".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap()
        .expect("initialized thread turn must be claimable while workspace service is down");
    assert_eq!(claimed.thread.thread_id, tid_init);

    // Subsequent claim with only the uninitialized turn remaining returns None (`204`), keeping turn queued.
    let second_claim = engine
        .claim_turn(ClaimTurnRequest {
            worker_id: "codex-w".into(),
            worker_instance_id: worker_inst,
            harness: "codex".into(),
            supports_steer: false,
            lease_seconds: 60,
            wait_ms: 0,
        })
        .await
        .unwrap();
    assert!(second_claim.is_none());
    let uninit_status: String = sqlx::query_scalar(
        "SELECT status FROM turns WHERE site_id = 'core-only' AND thread_id = $1 LIMIT 1",
    )
    .bind(&tid_uninit)
    .fetch_one(engine.db.pool())
    .await
    .unwrap();
    assert_eq!(uninit_status, "queued");
}

#[tokio::test]
async fn blob_stage_24h_expiry_and_interrupted_offline_gc_sweep() {
    use chobits::federation::crypto::sha256_hex;
    use chobits::federation::studio_store::AttachmentInput;
    use chobits::federation::types::AttachmentManifest;

    let dir = tempfile::tempdir().unwrap();
    let config = SiteConfig::builder()
        .site_id("gc-site")
        .endpoint("http://127.0.0.1:8787")
        .database_url(dir.path().join("site.db").to_string_lossy().into_owned())
        .state_dir(Some(dir.path().join("state")))
        .workspaces_dir(Some(dir.path().join("workspaces")))
        .key_path(Some(dir.path().join("state").join("site.key")))
        .worker_token(Some("test-token".into()))
        .build();
    let engine = common::services::open(config.clone()).await.unwrap();
    let alice = engine
        .ensure_human_user("iss", "alice", "alice", "Alice")
        .await
        .unwrap();
    let thread = engine
        .create_studio_thread(
            &alice,
            CreateThreadReq {
                title: "GC test".into(),
                body: Some("Root".into()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let tid = thread["threadId"].as_str().unwrap().to_owned();

    // Seed 5 distinct objects:
    // 1. committed/folded post ref (must survive GC)
    // 2. expired stage (>24h old) -> rejected with 409 stage_expired on new submission, deleted by GC
    // 3. live stage (<24h old) -> survives GC
    // 4. pending hold (>24h old) -> survives GC
    // 5. orphan object -> deleted by GC
    let mk_blob = |label: &[u8]| (sha256_hex(label), label.to_vec());
    let (sha_post, bytes_post) = mk_blob(b"committed-folded-post-bytes");
    let (sha_exp, bytes_exp) = mk_blob(b"expired-stage-bytes");
    let (sha_live, bytes_live) = mk_blob(b"live-stage-bytes");
    let (sha_hold, bytes_hold) = mk_blob(b"pending-hold-bytes");
    let (sha_orphan, bytes_orphan) = mk_blob(b"orphan-garbage-bytes");

    let now_ms = chrono::Utc::now().timestamp_millis();
    let old_ms = now_ms - (25 * 3600 * 1000);

    for (sha, bytes) in [
        (&sha_post, &bytes_post),
        (&sha_exp, &bytes_exp),
        (&sha_live, &bytes_live),
        (&sha_hold, &bytes_hold),
        (&sha_orphan, &bytes_orphan),
    ] {
        engine
            .share
            .put_verified_bytes(sha.clone(), bytes.clone())
            .await
            .unwrap();
        sqlx::query(
            "INSERT OR IGNORE INTO blobs (site_id, sha256, media_type, size_bytes)
             VALUES ('gc-site', $1, 'text/plain', $2)",
        )
        .bind(sha)
        .bind(bytes.len() as i64)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }

    // Stage & commit post #2 with idempotency key, then mark post #2 folded (still reachable!).
    for (idx, (sha, name, sz, staged_at)) in [
        (&sha_post, "post.txt", bytes_post.len() as i64, now_ms),
        (&sha_exp, "expired.txt", bytes_exp.len() as i64, old_ms),
        (&sha_live, "live.txt", bytes_live.len() as i64, now_ms),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO blob_stages
             (id, site_id, home_site, thread_id, actor_address, sha256, name, media_type, size_bytes, format, created_at, staged_at)
             VALUES ($1, 'gc-site', 'gc-site', $2, $3, $4, $5, 'text/plain', $6, NULL, $7, $7)",
        )
        .bind(format!("gc-stage-{idx}"))
        .bind(&tid)
        .bind(alice.address.as_canonical())
        .bind(sha)
        .bind(name)
        .bind(sz)
        .bind(staged_at)
        .execute(engine.db.pool())
        .await
        .unwrap();
    }

    let post_att = AttachmentManifest {
        name: "post.txt".into(),
        media_type: "text/plain".into(),
        size_bytes: bytes_post.len() as u64,
        sha256: sha_post.clone(),
        format: None,
        file_count: None,
        base_commit: None,
    };
    let committed = engine
        .submit_studio_post_idempotent(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Committed with file".into()),
                attachments: vec![AttachmentInput::Manifest(post_att.clone())],
                ..Default::default()
            },
            None,
            0,
            Some("gc-idem-1"),
        )
        .await
        .unwrap();
    assert_eq!(committed["seq"].as_i64(), Some(2));
    // Idempotent replay succeeds even after stage was consumed/expired.
    let replayed = engine
        .submit_studio_post_idempotent(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Committed with file".into()),
                attachments: vec![AttachmentInput::Manifest(post_att)],
                ..Default::default()
            },
            None,
            0,
            Some("gc-idem-1"),
        )
        .await
        .unwrap();
    assert_eq!(replayed["seq"].as_i64(), Some(2));
    // Mark post #2 folded to ensure folded references stay reachable.
    sqlx::query(
        "UPDATE thread_posts SET fused_into_seq = 1 WHERE site_id = 'gc-site' AND thread_id = $1 AND seq = 2",
    )
    .bind(&tid)
    .execute(engine.db.pool())
    .await
    .unwrap();

    // New submission referencing expired (>24h) stage returns 409 `stage_expired`.
    let exp_err = engine
        .submit_studio_post(
            &alice,
            &tid,
            SubmitPostReq {
                text: Some("Using expired stage".into()),
                attachments: vec![AttachmentInput::Manifest(AttachmentManifest {
                    name: "expired.txt".into(),
                    media_type: "text/plain".into(),
                    size_bytes: bytes_exp.len() as u64,
                    sha256: sha_exp.clone(),
                    format: None,
                    file_count: None,
                    base_commit: None,
                })],
                ..Default::default()
            },
            None,
            0,
        )
        .await
        .expect_err("expired stage must fail with 409 stage_expired");
    assert_eq!(exp_err.error_code(), Some("stage_expired"));

    // Add a >24h pending hold (must survive GC despite age).
    sqlx::query(
        "INSERT INTO blob_pending_holds (site_id, operation_id, home_site, thread_id, sha256, created_at)
         VALUES ('gc-site', 'op-hold-1', 'gc-site', $1, $2, $3)",
    )
    .bind(&tid)
    .bind(&sha_hold)
    .bind(old_ms)
    .execute(engine.db.pool())
    .await
    .unwrap();

    // Simulate interrupted GC sweep: persist `site_maintenance.gc_active = 1`, reopen engine,
    // verify `is_site_gc_active` stays 1 across restart, then finish sweep cleanly.
    sqlx::query(
        "INSERT INTO site_maintenance (site_id, gc_active, started_at, updated_at)
         VALUES ('gc-site', 1, $1, $1)
         ON CONFLICT(site_id) DO UPDATE SET gc_active = 1, updated_at = excluded.updated_at",
    )
    .bind(now_ms)
    .execute(engine.db.pool())
    .await
    .unwrap();
    drop(engine);

    let engine = common::services::open(config).await.unwrap();
    assert!(
        chobits::federation::gc::is_site_gc_active(engine.db.pool(), "gc-site")
            .await
            .unwrap(),
        "gc_active must persist across restart until sweep finishes"
    );

    let report = engine.run_offline_gc().await.unwrap();
    assert!(!chobits::federation::gc::is_site_gc_active(
        engine.db.pool(),
        "gc-site"
    )
    .await
    .unwrap());
    assert!(report.deleted_digests.len() >= 2, "expected expired + orphan deleted: {report:?}");

    assert!(engine.share.exists(sha_post).await.unwrap(), "folded post blob must survive");
    assert!(engine.share.exists(sha_live).await.unwrap(), "live stage blob must survive");
    assert!(engine.share.exists(sha_hold).await.unwrap(), "pending hold blob must survive");
    assert!(!engine.share.exists(sha_exp).await.unwrap(), "expired stage blob must be deleted");
    assert!(!engine.share.exists(sha_orphan).await.unwrap(), "orphan blob must be deleted");
}
