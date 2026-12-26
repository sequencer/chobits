//! Pure checkpoint state machine (`server-spec.md` §6.3, `worker-spec.md` §3.2).
//!
//! Separated from SQLite persistence, blob staging, and post publication so legal
//! state transitions, owner fencing, start barrier enforcement, heartbeat renewal,
//! and replay semantics can be exhaustively table-tested (R03, R04, R20.2).

use crate::federation::types::{FedError, FedResult};

#[derive(Debug, Clone)]
pub struct AttemptSnapshot {
    pub is_current_attempt: bool,
    pub turn_status: String,
    pub attempt_status: String,
    pub worker_instance_id: String,
    pub harness: String,
    pub last_seq: u64,
    pub last_hash: String,
    pub claimed_session_id: String,
    pub session_id: String,
    pub lease_expires_at_ms: i64,
    pub cancel_requested: bool,
    pub is_ephemeral: bool,
    pub session_recovery_count: u64,
}

#[derive(Debug, Clone)]
pub struct OwnerSnapshot {
    /// Worker instance holding an unexpired `harness_worker_leases` row, if any.
    pub live_owner_instance_id: Option<String>,
    /// Worker instance recorded in `harness_worker_leases` regardless of expiry, if any.
    pub recorded_owner_instance_id: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CheckpointInput<'a> {
    pub state: &'a str,
    pub checkpoint_seq: u64,
    pub req_hash: &'a str,
    pub session_id: &'a str,
    pub harness: &'a str,
    pub lost_session_id: &'a str,
    pub frames_empty: bool,
    pub status_events_empty: bool,
    pub usage_none: bool,
    pub now_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointDecision {
    /// Exact duplicate of an already-committed checkpoint (including terminal retries after expiry/takeover).
    /// Returns committed state without renewing leases or replaying side effects.
    ReplayCommitted,
    /// Frame-free `seq=0` start barrier transitioning `claimed -> running`.
    StartBarrier,
    /// Empty running heartbeat at `last_seq` (including `seq=0`) that extends both live leases monotonically.
    HeartbeatRenew { reacquire_lease: bool },
    /// Positive-sequence running progress (`seq == last_seq + 1`).
    Progress {
        bound_session_id: String,
        reacquire_lease: bool,
    },
    /// Bounded `session_lost` recovery at `seq=1` (or `cancelled` if cancel won the race).
    SessionLost { final_state: &'static str },
    /// Terminal transition (`completed`, `failed`, or `cancelled`).
    Terminal {
        final_state: &'static str,
        bound_session_id: String,
        reacquire_lease: bool,
    },
}

pub fn is_terminal_attempt_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "session_lost" | "uncertain" | "expired_requeued"
    )
}

fn is_empty_running_heartbeat(attempt: &AttemptSnapshot, req: &CheckpointInput<'_>) -> bool {
    let req_sid = req.session_id.trim();
    req.state == "running"
        && req.checkpoint_seq == attempt.last_seq
        && req.frames_empty
        && req.status_events_empty
        && req.usage_none
        && (if req_sid.is_empty() {
            attempt.session_id.trim().is_empty()
        } else {
            req_sid == attempt.session_id.trim()
        })
}

/// Evaluate a checkpoint request against persisted attempt and harness-owner state.
pub fn evaluate_checkpoint(
    attempt: &AttemptSnapshot,
    owner: &OwnerSnapshot,
    req: &CheckpointInput<'_>,
) -> FedResult<CheckpointDecision> {
    let is_terminal = is_terminal_attempt_status(&attempt.attempt_status);
    let exact_hash_match = req.checkpoint_seq == attempt.last_seq
        && !attempt.last_hash.is_empty()
        && req.req_hash == attempt.last_hash;

    // 1. Live empty heartbeat renewal MUST run BEFORE generic exact-replay early return
    //    so a repeated empty `seq=0` running heartbeat renews both leases monotonically (R04).
    if attempt.is_current_attempt
        && attempt.attempt_status == "running"
        && owner.live_owner_instance_id.as_deref() == Some(attempt.worker_instance_id.as_str())
        && is_empty_running_heartbeat(attempt, req)
    {
        return Ok(CheckpointDecision::HeartbeatRenew {
            reacquire_lease: false,
        });
    }

    // 2. Exact replay of already-committed checkpoints (including terminal retries after expiry/takeover).
    if exact_hash_match {
        if !attempt.is_current_attempt && !is_terminal {
            return Err(FedError::conflict("Attempt has been superseded"));
        }
        return Ok(CheckpointDecision::ReplayCommitted);
    }

    // 3. Reject any new writes to already-terminal attempts.
    if is_terminal {
        return Err(FedError::conflict(format!(
            "Attempt is already terminal ('{}')",
            attempt.attempt_status
        )));
    }

    // 4. Non-terminal writes strictly require the attempt to remain the turn's current attempt.
    if !attempt.is_current_attempt {
        return Err(FedError::conflict("Attempt has been superseded"));
    }

    // 5. Harness ownership & takeover fencing (R03):
    //    - `claimed` / `running`: require live lease owned by this exact `worker_instance_id`.
    //    - `expired_reconciling`: ONLY allow recovery at `seq >= 1` while turn is still `'reconciling'`
    //      AND no competing `worker_instance_id` owns or has taken over the harness.
    let live_same_owner =
        owner.live_owner_instance_id.as_deref() == Some(attempt.worker_instance_id.as_str());
    let live_other_owner = matches!(
        owner.live_owner_instance_id.as_deref(),
        Some(other) if other != attempt.worker_instance_id.as_str()
    );
    let recorded_other_owner = matches!(
        owner.recorded_owner_instance_id.as_deref(),
        Some(other) if other != attempt.worker_instance_id.as_str()
    );

    let reacquire_lease = if live_same_owner {
        false
    } else if attempt.attempt_status == "expired_reconciling"
        && attempt.turn_status == "reconciling"
        && req.checkpoint_seq >= 1
        && !live_other_owner
        && !recorded_other_owner
    {
        true
    } else {
        return Err(FedError::conflict(
            "Worker instance no longer owns harness lease",
        ));
    };

    // 6. Enforce immutable harness & session binding on terminal states.
    if matches!(req.state, "completed" | "failed" | "cancelled") {
        if !req.harness.is_empty() && !req.harness.eq_ignore_ascii_case(&attempt.harness) {
            return Err(FedError::conflict("Cannot change bound harness"));
        }
        let cur_sid = attempt.session_id.trim();
        let req_sid = req.session_id.trim();
        if !attempt.is_ephemeral && !cur_sid.is_empty() && req_sid != cur_sid {
            return Err(FedError::conflict(
                "Cannot omit or change already-bound native session_id",
            ));
        }
    }

    match req.state {
        "running" => {
            if attempt.attempt_status == "claimed" {
                if req.checkpoint_seq != 0 {
                    return Err(FedError::conflict(
                        "Cannot report running progress before seq=0 start barrier",
                    ));
                }
                if !req.frames_empty || !req.status_events_empty || !req.usage_none {
                    return Err(FedError::BadRequest(
                        "seq=0 start barrier must not contain frames, status events, or usage"
                            .into(),
                    ));
                }
                let claimed_sid = attempt.claimed_session_id.trim();
                let req_sid = req.session_id.trim();
                if req_sid != claimed_sid {
                    return Err(FedError::conflict(
                        "seq=0 start barrier must supply exact claimed session_id",
                    ));
                }
                return Ok(CheckpointDecision::StartBarrier);
            }

            if req.checkpoint_seq == attempt.last_seq {
                if is_empty_running_heartbeat(attempt, req) {
                    return Ok(CheckpointDecision::HeartbeatRenew { reacquire_lease });
                }
                return Err(FedError::conflict(
                    "Conflicting checkpoint payload at current sequence",
                ));
            }

            if req.checkpoint_seq == attempt.last_seq + 1 {
                let cur_sid = attempt.session_id.trim();
                let req_sid = req.session_id.trim();
                let bound_session_id = if !attempt.is_ephemeral {
                    if !cur_sid.is_empty() {
                        if !req_sid.is_empty() && req_sid != cur_sid {
                            return Err(FedError::conflict(
                                "Cannot change already-bound native session_id",
                            ));
                        }
                        cur_sid.to_owned()
                    } else {
                        req_sid.to_owned()
                    }
                } else {
                    cur_sid.to_owned()
                };
                return Ok(CheckpointDecision::Progress {
                    bound_session_id,
                    reacquire_lease,
                });
            }

            if req.checkpoint_seq < attempt.last_seq {
                return Err(FedError::conflict(format!(
                    "Stale checkpoint sequence: got {}, current {}",
                    req.checkpoint_seq, attempt.last_seq
                )));
            }

            Err(FedError::BadRequest(format!(
                "Checkpoint sequence gap: got {}, expected {}",
                req.checkpoint_seq,
                attempt.last_seq + 1
            )))
        }
        "session_lost" => {
            if attempt.attempt_status != "running"
                || req.checkpoint_seq != 1
                || attempt.last_seq != 0
                || attempt.claimed_session_id.trim().is_empty()
                || req.lost_session_id.trim() != attempt.claimed_session_id.trim()
                || attempt.session_recovery_count >= 1
                || attempt.is_ephemeral
                || attempt.lease_expires_at_ms <= req.now_ms
            {
                return Err(FedError::conflict(
                    "session_lost not eligible for this attempt",
                ));
            }
            let final_state = if attempt.cancel_requested {
                "cancelled"
            } else {
                "session_lost"
            };
            Ok(CheckpointDecision::SessionLost { final_state })
        }
        "completed" | "failed" | "cancelled" => {
            if req.checkpoint_seq != attempt.last_seq + 1 {
                return Err(FedError::BadRequest(format!(
                    "Terminal checkpoint sequence mismatch: got {}, expected {}",
                    req.checkpoint_seq,
                    attempt.last_seq + 1
                )));
            }
            if req.state == "completed" && attempt.attempt_status == "claimed" {
                return Err(FedError::conflict(
                    "Cannot complete attempt before seq=0 start barrier",
                ));
            }
            let final_state = if attempt.cancel_requested {
                "cancelled"
            } else {
                match req.state {
                    "completed" => "completed",
                    "failed" => "failed",
                    _ => "cancelled",
                }
            };
            let cur_sid = attempt.session_id.trim();
            let req_sid = req.session_id.trim();
            let bound_session_id = if !attempt.is_ephemeral && !req_sid.is_empty() {
                req_sid.to_owned()
            } else {
                cur_sid.to_owned()
            };
            Ok(CheckpointDecision::Terminal {
                final_state,
                bound_session_id,
                reacquire_lease,
            })
        }
        other => Err(FedError::BadRequest(format!(
            "Unsupported checkpoint state '{other}'"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_attempt() -> AttemptSnapshot {
        AttemptSnapshot {
            is_current_attempt: true,
            turn_status: "running".into(),
            attempt_status: "running".into(),
            worker_instance_id: "inst-a".into(),
            harness: "codex".into(),
            last_seq: 0,
            last_hash: "h0".into(),
            claimed_session_id: "sid-1".into(),
            session_id: "sid-1".into(),
            lease_expires_at_ms: 10_000,
            cancel_requested: false,
            is_ephemeral: false,
            session_recovery_count: 0,
        }
    }

    fn owner_a_live() -> OwnerSnapshot {
        OwnerSnapshot {
            live_owner_instance_id: Some("inst-a".into()),
            recorded_owner_instance_id: Some("inst-a".into()),
        }
    }

    fn owner_b_live() -> OwnerSnapshot {
        OwnerSnapshot {
            live_owner_instance_id: Some("inst-b".into()),
            recorded_owner_instance_id: Some("inst-b".into()),
        }
    }

    fn owner_none() -> OwnerSnapshot {
        OwnerSnapshot {
            live_owner_instance_id: None,
            recorded_owner_instance_id: None,
        }
    }

    fn req<'a>(state: &'a str, seq: u64, hash: &'a str, sid: &'a str) -> CheckpointInput<'a> {
        CheckpointInput {
            state,
            checkpoint_seq: seq,
            req_hash: hash,
            session_id: sid,
            harness: "codex",
            lost_session_id: "",
            frames_empty: true,
            status_events_empty: true,
            usage_none: true,
            now_ms: 1_000,
        }
    }

    #[test]
    fn start_barrier_requires_exact_claimed_session_and_empty_frames() {
        let mut att = base_attempt();
        att.attempt_status = "claimed".into();
        att.turn_status = "claimed".into();
        att.last_hash = String::new();

        // Missing claimed session rejected.
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("running", 0, "h0", "")).is_err());
        // Mismatched session rejected.
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("running", 0, "h0", "sid-2")).is_err());
        // Running seq=1 before start rejected.
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("running", 1, "h1", "sid-1")).is_err());
        // Completed before start rejected.
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("completed", 1, "h1", "sid-1")).is_err());
        // Preflight failure allowed.
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &req("failed", 1, "h1", "sid-1")).unwrap(),
            CheckpointDecision::Terminal {
                final_state: "failed",
                bound_session_id: "sid-1".into(),
                reacquire_lease: false,
            }
        );
        // Non-empty frames on seq=0 rejected.
        let mut bad_frames = req("running", 0, "h0", "sid-1");
        bad_frames.frames_empty = false;
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &bad_frames).is_err());
        // Exact match succeeds.
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &req("running", 0, "h0", "sid-1")).unwrap(),
            CheckpointDecision::StartBarrier
        );
    }

    #[test]
    fn idle_heartbeat_renews_even_when_hash_matches_seq0() {
        let att = base_attempt();
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &req("running", 0, "h0", "sid-1")).unwrap(),
            CheckpointDecision::HeartbeatRenew {
                reacquire_lease: false
            }
        );
        // Empty claimed_session_id + empty heartbeat also renews.
        let mut att_empty = base_attempt();
        att_empty.claimed_session_id = String::new();
        att_empty.session_id = String::new();
        assert_eq!(
            evaluate_checkpoint(&att_empty, &owner_a_live(), &req("running", 0, "h0", "")).unwrap(),
            CheckpointDecision::HeartbeatRenew {
                reacquire_lease: false
            }
        );
    }

    #[test]
    fn expired_reconciling_allows_uncontested_same_owner_and_fences_takeover() {
        let mut att = base_attempt();
        att.attempt_status = "expired_reconciling".into();
        att.turn_status = "reconciling".into();
        att.lease_expires_at_ms = 500;

        // Uncontested same owner can recover at seq >= 1.
        assert_eq!(
            evaluate_checkpoint(&att, &owner_none(), &req("completed", 1, "h1", "sid-1")).unwrap(),
            CheckpointDecision::Terminal {
                final_state: "completed",
                bound_session_id: "sid-1".into(),
                reacquire_lease: true,
            }
        );
        // Same owner with live lease can recover without reacquiring.
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &req("running", 1, "h1", "sid-1")).unwrap(),
            CheckpointDecision::Progress {
                bound_session_id: "sid-1".into(),
                reacquire_lease: false,
            }
        );
        // Competing takeover strictly fences old owner.
        assert!(evaluate_checkpoint(&att, &owner_b_live(), &req("completed", 1, "h1", "sid-1")).is_err());
        assert!(evaluate_checkpoint(&att, &owner_b_live(), &req("running", 1, "h1", "sid-1")).is_err());
        // Recorded competing owner (even expired) also fences old owner.
        let recorded_b = OwnerSnapshot {
            live_owner_instance_id: None,
            recorded_owner_instance_id: Some("inst-b".into()),
        };
        assert!(evaluate_checkpoint(&att, &recorded_b, &req("completed", 1, "h1", "sid-1")).is_err());
    }

    #[test]
    fn terminal_exact_replay_succeeds_even_after_takeover_or_supersede() {
        let mut att = base_attempt();
        att.is_current_attempt = false;
        att.attempt_status = "completed".into();
        att.turn_status = "completed".into();
        att.last_seq = 2;
        att.last_hash = "h2-final".into();

        assert_eq!(
            evaluate_checkpoint(&att, &owner_b_live(), &req("completed", 2, "h2-final", "sid-1")).unwrap(),
            CheckpointDecision::ReplayCommitted
        );
        assert!(evaluate_checkpoint(&att, &owner_b_live(), &req("completed", 2, "different", "sid-1")).is_err());
        assert!(evaluate_checkpoint(&att, &owner_b_live(), &req("completed", 3, "h3", "sid-1")).is_err());
    }

    #[test]
    fn cancel_wins_over_completed_and_session_lost() {
        let mut att = base_attempt();
        att.cancel_requested = true;
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &req("completed", 1, "h1", "sid-1")).unwrap(),
            CheckpointDecision::Terminal {
                final_state: "cancelled",
                bound_session_id: "sid-1".into(),
                reacquire_lease: false,
            }
        );
        let mut sl = req("session_lost", 1, "h1", "");
        sl.lost_session_id = "sid-1";
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &sl).unwrap(),
            CheckpointDecision::SessionLost {
                final_state: "cancelled"
            }
        );
    }

    #[test]
    fn session_lost_requires_running_state_and_exact_claimed_session() {
        let mut att = base_attempt();
        att.attempt_status = "claimed".into();
        let mut sl = req("session_lost", 1, "h1", "");
        sl.lost_session_id = "sid-1";
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &sl).is_err());

        att.attempt_status = "running".into();
        assert_eq!(
            evaluate_checkpoint(&att, &owner_a_live(), &sl).unwrap(),
            CheckpointDecision::SessionLost {
                final_state: "session_lost"
            }
        );
    }

    #[test]
    fn terminal_cannot_omit_bound_session_id() {
        let att = base_attempt();
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("completed", 1, "h1", "")).is_err());
    }

    #[test]
    fn sequence_gap_and_stale_seq_rejected() {
        let mut att = base_attempt();
        att.last_seq = 2;
        att.last_hash = "h2".into();
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("running", 4, "h4", "sid-1")).is_err());
        assert!(evaluate_checkpoint(&att, &owner_a_live(), &req("running", 1, "h1", "sid-1")).is_err());
    }
}
