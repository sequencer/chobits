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
    let engine = FederationEngine::open(config.clone()).await.unwrap();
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
    let engine = FederationEngine::open(config).await.unwrap();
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
