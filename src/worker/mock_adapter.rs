//! Deterministic programmable harness adapter for testing the v2 Chobits worker contract
//! (`docs/worker-spec.md`).

use crate::federation::types::HarnessBinding;
use crate::worker::{
    ExecutionControl, HarnessAdapter, TurnExecutionContext, TurnExecutionOutput,
};
use anyhow::Result;
use serde_json::json;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct RecordedExecution {
    pub turn_id: Uuid,
    pub attempt_id: Uuid,
    pub harness: String,
    pub session_id: String,
    pub conversation_address: String,
    pub prompt: String,
    pub effective_permission: String,
    pub received_steers: Vec<String>,
    pub cancel_requested: bool,
    pub aborted: bool,
    pub session_lost: bool,
}

type ResponseFn =
    Arc<dyn Fn(&TurnExecutionContext, &[String]) -> String + Send + Sync>;

/// Configurable harness adapter that speaks the real Chobits v2 HTTP worker contract.
#[derive(Clone)]
pub struct ProgrammableAdapter {
    pub name: String,
    pub steer_capable: bool,
    pub delay: Duration,
    pub records: Arc<Mutex<Vec<RecordedExecution>>>,
    pub aborted_attempts: Arc<Mutex<HashSet<Uuid>>>,
    pub lost_sessions: Arc<Mutex<HashSet<String>>>,
    response_fn: ResponseFn,
}

impl ProgrammableAdapter {
    pub fn new(name: impl Into<String>, steer_capable: bool) -> Self {
        let name_str = name.into();
        let label = name_str.clone();
        Self {
            name: name_str,
            steer_capable,
            delay: Duration::from_millis(10),
            records: Arc::new(Mutex::new(Vec::new())),
            aborted_attempts: Arc::new(Mutex::new(HashSet::new())),
            lost_sessions: Arc::new(Mutex::new(HashSet::new())),
            response_fn: Arc::new(move |ctx, steers| {
                let prompt = ctx.build_turn_prompt();
                let mut answer = format!("[{label}] answered: {prompt}");
                if !steers.is_empty() {
                    answer.push_str(&format!(" | steered: {}", steers.join("; ")));
                }
                answer
            }),
        }
    }

    pub fn with_delay(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    pub fn with_responder<F>(mut self, f: F) -> Self
    where
        F: Fn(&TurnExecutionContext, &[String]) -> String + Send + Sync + 'static,
    {
        self.response_fn = Arc::new(f);
        self
    }

    pub fn mark_session_lost(&self, session_id: impl Into<String>) {
        self.lost_sessions.lock().unwrap().insert(session_id.into());
    }

    pub fn recorded(&self) -> Vec<RecordedExecution> {
        self.records.lock().unwrap().clone()
    }
}

impl HarnessAdapter for ProgrammableAdapter {
    fn harness_name(&self) -> &str {
        &self.name
    }

    fn supports_steer(&self) -> bool {
        self.steer_capable
    }

    fn abort_execution(&self, attempt_id: Uuid) {
        self.aborted_attempts.lock().unwrap().insert(attempt_id);
    }

    async fn execute_turn(&self, mut ctx: TurnExecutionContext) -> Result<TurnExecutionOutput> {
        let existing_sid = ctx.turn.harness_binding.session_id.trim().to_owned();
        if !existing_sid.is_empty() && self.lost_sessions.lock().unwrap().contains(&existing_sid) {
            let summary = format!("Simulated missing native session `{existing_sid}`");
            self.records.lock().unwrap().push(RecordedExecution {
                turn_id: ctx.turn.turn_id,
                attempt_id: ctx.turn.attempt_id,
                harness: self.name.clone(),
                session_id: existing_sid.clone(),
                conversation_address: ctx.turn.conversation_address.as_canonical(),
                prompt: String::new(),
                effective_permission: ctx.effective_permission().to_owned(),
                received_steers: vec![],
                cancel_requested: false,
                aborted: false,
                session_lost: true,
            });
            return Ok(TurnExecutionOutput::SessionLost {
                lost_session_id: existing_sid,
                summary,
            });
        }

        // Critical invariant (worker-spec.md §3.2): enter_running() barrier BEFORE prompt delivery.
        if !ctx.enter_running().await? {
            let aborted = self
                .aborted_attempts
                .lock()
                .unwrap()
                .contains(&ctx.turn.attempt_id);
            return Ok(TurnExecutionOutput::Cancelled {
                harness_binding: ctx.checkpointer.current_binding(),
                final_text: String::new(),
                summary: if aborted {
                    "Aborted before running".into()
                } else {
                    "Cancelled before running".into()
                },
            });
        }

        let session_id = if existing_sid.is_empty() {
            format!("{}-{}", self.name, Uuid::new_v4())
        } else {
            existing_sid
        };
        ctx.bind_session(&session_id);
        let full_prompt = ctx.build_turn_prompt();
        ctx.emit_frames(vec![
            json!({
                "type": "turn.started",
                "harness": self.name,
                "session_id": session_id,
            })
            .to_string(),
        ])
        .await;

        let mut steers = Vec::new();
        let mut cancel_requested = false;
        let mut aborted = false;
        let deadline = tokio::time::Instant::now() + self.delay;
        let mut abort_rx = ctx.abort_rx.clone();

        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => break,
                changed = abort_rx.changed() => {
                    if changed.is_ok() && *abort_rx.borrow() {
                        aborted = true;
                        break;
                    }
                }
                ctrl = ctx.controls.recv() => {
                    match ctrl {
                        Some(ExecutionControl::Steer(s)) => {
                            ctx.ack_steer(s.steer_seq);
                            steers.push(s.instruction.clone());
                            ctx.emit_frames(vec![
                                json!({
                                    "type": "turn.steered",
                                    "steer_seq": s.steer_seq,
                                    "instruction": s.instruction,
                                })
                                .to_string(),
                            ])
                            .await;
                        }
                        Some(ExecutionControl::Cancel(reason)) => {
                            cancel_requested = true;
                            ctx.emit_frames(vec![
                                json!({
                                    "type": "turn.cancelled",
                                    "reason": reason,
                                })
                                .to_string(),
                            ])
                            .await;
                            break;
                        }
                        None => break,
                    }
                }
            }
        }

        let final_text = if cancel_requested || aborted {
            String::new()
        } else {
            (self.response_fn)(&ctx, &steers)
        };
        let binding = HarnessBinding {
            session_id: session_id.clone(),
            harness: self.name.clone(),
            worker_id: ctx.worker_id.clone(),
            permission: ctx.effective_permission().to_owned(),
        };
        let aborted_recorded = aborted
            || self
                .aborted_attempts
                .lock()
                .unwrap()
                .contains(&ctx.turn.attempt_id);

        self.records.lock().unwrap().push(RecordedExecution {
            turn_id: ctx.turn.turn_id,
            attempt_id: ctx.turn.attempt_id,
            harness: self.name.clone(),
            session_id,
            conversation_address: ctx.turn.conversation_address.as_canonical(),
            prompt: full_prompt,
            effective_permission: ctx.effective_permission().to_owned(),
            received_steers: steers,
            cancel_requested,
            aborted: aborted_recorded,
            session_lost: false,
        });

        if cancel_requested || aborted_recorded {
            Ok(TurnExecutionOutput::Cancelled {
                harness_binding: binding,
                final_text: String::new(),
                summary: "Cancelled by server".into(),
            })
        } else {
            Ok(TurnExecutionOutput::Completed {
                harness_binding: binding,
                final_text,
                summary: "Completed".into(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::federation::types::{
        Address, CheckpointRequest, CheckpointResponse, ClaimTurnRequest, ClaimedTurn,
        InputSnapshot, Payload, PermissionAuthorization, TurnSteerDirective,
    };
    use crate::worker::{WorkerClient, WorkerRunner};
    use axum::extract::{Path, State};
    use axum::http::StatusCode;
    use axum::routing::post;
    use axum::{Json, Router};
    use chrono::Utc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[derive(Clone)]
    struct MockServerState {
        claimed_once: Arc<AtomicBool>,
        inject_transient_503: Arc<AtomicBool>,
        fail_503_once_done: Arc<AtomicBool>,
        seen_checkpoints: Arc<Mutex<Vec<CheckpointRequest>>>,
        claimed_turn: ClaimedTurn,
    }

    async fn handle_claim(
        State(st): State<MockServerState>,
        Json(_req): Json<ClaimTurnRequest>,
    ) -> Result<Json<ClaimedTurn>, StatusCode> {
        if st.claimed_once.swap(true, Ordering::SeqCst) {
            return Err(StatusCode::NO_CONTENT);
        }
        Ok(Json(st.claimed_turn.clone()))
    }

    async fn handle_checkpoint(
        State(st): State<MockServerState>,
        Path(_attempt_id): Path<Uuid>,
        Json(req): Json<CheckpointRequest>,
    ) -> Result<Json<CheckpointResponse>, StatusCode> {
        let cp_seq = match &req {
            CheckpointRequest::Running { checkpoint_seq, .. }
            | CheckpointRequest::Completed { checkpoint_seq, .. }
            | CheckpointRequest::Failed { checkpoint_seq, .. }
            | CheckpointRequest::Cancelled { checkpoint_seq, .. }
            | CheckpointRequest::SessionLost { checkpoint_seq, .. } => *checkpoint_seq,
        };
        if cp_seq == 1
            && st.inject_transient_503.load(Ordering::SeqCst)
            && !st.fail_503_once_done.swap(true, Ordering::SeqCst)
        {
            return Err(StatusCode::SERVICE_UNAVAILABLE);
        }
        st.seen_checkpoints.lock().unwrap().push(req.clone());
        let state_str = match &req {
            CheckpointRequest::Running { .. } => "running",
            CheckpointRequest::Completed { .. } => "completed",
            CheckpointRequest::Failed { .. } => "failed",
            CheckpointRequest::Cancelled { .. } => "cancelled",
            CheckpointRequest::SessionLost { .. } => "session_lost",
        };
        let steers = if cp_seq == 0 {
            vec![TurnSteerDirective {
                steer_seq: 1,
                id: Uuid::new_v4(),
                instruction: "check edge case".into(),
                requested_by: "alice".into(),
                created_at: Utc::now(),
            }]
        } else {
            vec![]
        };
        Ok(Json(CheckpointResponse {
            attempt_id: st.claimed_turn.attempt_id,
            turn_id: st.claimed_turn.turn_id,
            state: state_str.into(),
            last_checkpoint_seq: cp_seq,
            lease_expires_at: Utc::now() + chrono::Duration::seconds(30),
            cancel_requested: false,
            cancel_reason: None,
            steers,
        }))
    }

    fn build_turn(session_id: &str) -> ClaimedTurn {
        let now = Utc::now();
        let alice: Address = "alice@site-a~11111111-2222-4333-8444-555555555555"
            .parse()
            .unwrap();
        let bot: Address = "bot@site-a~7c9e6679-7425-40de-944b-e07fc1f90ae7"
            .parse()
            .unwrap();
        ClaimedTurn {
            turn_id: Uuid::new_v4(),
            attempt_id: Uuid::new_v4(),
            conversation_address: bot.clone(),
            workspace_id: Uuid::parse_str("7c9e6679-7425-40de-944b-e07fc1f90ae7").unwrap(),
            origin_site: "site-a".into(),
            origin_message_id: "msg-1".into(),
            input_snapshot: InputSnapshot {
                request_id: Some(Uuid::new_v4()),
                origin_site: "site-a".into(),
                origin_message_id: "msg-1".into(),
                from: alice.clone(),
                target_address: bot.clone(),
                conversation_address: bot,
                revision: 1,
                content_hash: "c".repeat(64),
                payload: Payload {
                    text: "Run check".into(),
                    model: None,
                    harness: Some("mock".into()),
                    outcome: None,
                    turn_id: None,
                    request_message_id: None,
                    metadata: json!({}),
                },
                attachments: vec![],
                correspondence: vec![],
                thread_context: vec![],
                omitted_thread_context_count: 0,
                studio_collaboration_note: false,
                permission_auth: PermissionAuthorization {
                    requested_override: None,
                    authorized_perm: "workspace-write".into(),
                    gate_approved: false,
                    escalation_authorized: false,
                    requester: alice,
                    authorized_at: now,
                    agent_policy_version: 1,
                    worker_policy_version: 1,
                },
                included_delivery_seqs: vec![],
                mailbox_cursor_after: 0,
                session_recovery_count: 0,
            },
            harness_config: None,
            harness_binding: HarnessBinding {
                session_id: session_id.into(),
                harness: "mock".into(),
                worker_id: "chobits-mock".into(),
                permission: "workspace-write".into(),
            },
            agent_token: String::new(),
            lease_expires_at: now,
            account_slot_id: None,
        }
    }

    #[tokio::test]
    async fn worker_runner_enforces_seq0_barrier_steers_and_completed_checkpoint() {
        let state = MockServerState {
            claimed_once: Arc::new(AtomicBool::new(false)),
            inject_transient_503: Arc::new(AtomicBool::new(true)),
            fail_503_once_done: Arc::new(AtomicBool::new(false)),
            seen_checkpoints: Arc::new(Mutex::new(Vec::new())),
            claimed_turn: build_turn(""),
        };
        let app = Router::new()
            .route("/fed/v1/worker/claim", post(handle_claim))
            .route(
                "/fed/v1/worker/attempts/{attempt_id}/checkpoint",
                post(handle_checkpoint),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = WorkerClient::new(format!("http://{addr}"), None).unwrap();
        let adapter = ProgrammableAdapter::new("mock", true).with_delay(Duration::from_millis(60));
        let runner = WorkerRunner::new("chobits-mock", client, adapter.clone());
        let resp = runner.run_once().await.unwrap().unwrap();
        assert_eq!(resp.state, "completed");

        let recs = adapter.recorded();
        assert_eq!(recs.len(), 1);
        assert_eq!(recs[0].received_steers, vec!["check edge case".to_owned()]);
        assert!(!recs[0].session_lost);

        let cps = state.seen_checkpoints.lock().unwrap();
        assert!(matches!(
            cps.first(),
            Some(CheckpointRequest::Running {
                checkpoint_seq: 0,
                ..
            })
        ));
        assert!(matches!(
            cps.last(),
            Some(CheckpointRequest::Completed {
                acked_steer_seq: 1,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn worker_runner_commits_session_lost_at_seq1_before_entering_running() {
        let state = MockServerState {
            claimed_once: Arc::new(AtomicBool::new(false)),
            inject_transient_503: Arc::new(AtomicBool::new(false)),
            fail_503_once_done: Arc::new(AtomicBool::new(false)),
            seen_checkpoints: Arc::new(Mutex::new(Vec::new())),
            claimed_turn: build_turn("missing-sess-42"),
        };
        let app = Router::new()
            .route("/fed/v1/worker/claim", post(handle_claim))
            .route(
                "/fed/v1/worker/attempts/{attempt_id}/checkpoint",
                post(handle_checkpoint),
            )
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = WorkerClient::new(format!("http://{addr}"), None).unwrap();
        let adapter = ProgrammableAdapter::new("mock", false);
        adapter.mark_session_lost("missing-sess-42");
        let runner = WorkerRunner::new("chobits-mock", client, adapter);
        let resp = runner.run_once().await.unwrap().unwrap();
        assert_eq!(resp.state, "session_lost");

        let cps = state.seen_checkpoints.lock().unwrap();
        assert_eq!(cps.len(), 1);
        assert!(matches!(
            &cps[0],
            CheckpointRequest::SessionLost {
                checkpoint_seq: 1,
                lost_session_id,
                ..
            } if lost_session_id == "missing-sess-42"
        ));
    }
}
