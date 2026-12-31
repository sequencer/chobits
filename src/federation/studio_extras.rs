//! Additional Chobits v3 §8.1 Studio & Agent Bridge handlers on `FederationEngine`:
//! Fuse drafts, summaries, participants, agent/user lifecycle, projects/wikis,
//! personal state, activity views, run controls, and agent bridge operations.

use super::post_commit::PostCommitEffects;
use crate::federation::FederationEngine;
use crate::federation::db::{dt_to_ms, to_json};
use crate::federation::studio_store::{
    CommitFuseDraftReq, CreateFuseDraftReq, ReviseFuseDraftReq, SetSummaryAgentReq,
    SpawnAgentDirectReq, UpdateFuseDraftReq, UpdateParticipantReq,
    UpdatePreferencesReq, UpdateProjectReq, UpdateSummaryReq, UpsertDraftReq, UpsertMemberReq,
    UpsertWikiPageReq,
};
use crate::federation::types::{
    Actor, Address, FedError, FedResult, PROTOCOL_VERSION,
    RevisionEffect, ThreadOpPayload, ThreadRef, ThreadRole, new_uuid_v4, same_account_id,
};
use crate::federation::worker_api::{ReconcileTurnRequest, SteerTurnRequest};
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use sqlx::Row;
use std::str::FromStr;
use uuid::Uuid;

pub(crate) struct PreparedDirectSpawn {
    pub agent_id: Uuid,
    pub name: String,
    pub display_name: String,
    pub worker_addr: String,
    pub harness: String,
    pub model: String,
    pub reasoning_effort: String,
    pub sandbox: String,
    pub account_slot_id: Option<String>,
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Micros, true)
}

impl FederationEngine {
    // -----------------------------------------------------------------------
    // Fuse Drafts (`server-spec.md` §5.3)
    // -----------------------------------------------------------------------

    pub(crate) async fn load_active_fuse_drafts(
        &self,
        local_id: &str,
        tref: &ThreadRef,
    ) -> FedResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT id, source_seqs_json, in_reply_to, version, status, round,
                    agent_address, draft_markdown, comments_json, error_message,
                    committed_post_seq, created_by, created_at, updated_at
             FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('drafting', 'reviewing')
             ORDER BY updated_at DESC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in rows {
            let source_seqs: Vec<i64> =
                serde_json::from_str(&r.try_get::<String, _>("source_seqs_json")?)
                    .unwrap_or_default();
            let comments: Value =
                serde_json::from_str(&r.try_get::<String, _>("comments_json")?)
                    .unwrap_or_else(|_| json!([]));
            out.push(json!({
                "id": r.try_get::<String, _>("id")?,
                "threadId": local_id,
                "homeSite": tref.home_site,
                "canonicalThreadId": tref.thread_id,
                "sourceSeqs": source_seqs,
                "inReplyTo": r.try_get::<Option<i64>, _>("in_reply_to")?,
                "version": r.try_get::<i64, _>("version")?,
                "status": r.try_get::<String, _>("status")?,
                "round": r.try_get::<i64, _>("round")?,
                "agentAddress": r.try_get::<Option<String>, _>("agent_address")?,
                "draftMarkdown": r.try_get::<String, _>("draft_markdown")?,
                "comments": comments,
                "errorMessage": r.try_get::<Option<String>, _>("error_message")?,
                "committedPostSeq": r.try_get::<Option<i64>, _>("committed_post_seq")?,
                "createdBy": r.try_get::<String, _>("created_by")?,
                "createdAt": r.try_get::<String, _>("created_at")?,
                "updatedAt": r.try_get::<String, _>("updated_at")?,
            }));
        }
        Ok(out)
    }

    pub async fn list_fuse_drafts(&self, actor: &Actor, route_id: &str) -> FedResult<Vec<Value>> {
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        if self.get_actor_thread_role_pool(&tref, actor).await?.is_none() {
            return Err(FedError::Forbidden("Not a member of this thread".into()));
        }
        self.load_active_fuse_drafts(&local_id, &tref).await
    }

    async fn load_single_fuse_draft_dto_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        local_id: &str,
        tref: &ThreadRef,
        draft_id: &str,
    ) -> FedResult<Value> {
        let r = sqlx::query(
            "SELECT id, source_seqs_json, in_reply_to, version, status, round,
                    agent_address, draft_markdown, comments_json, error_message,
                    committed_post_seq, created_by, created_at, updated_at
             FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .fetch_one(&mut *tx)
        .await?;
        let source_seqs: Vec<i64> =
            serde_json::from_str(&r.try_get::<String, _>("source_seqs_json")?).unwrap_or_default();
        let comments: Value =
            serde_json::from_str(&r.try_get::<String, _>("comments_json")?)
                .unwrap_or_else(|_| json!([]));
        Ok(json!({
            "id": r.try_get::<String, _>("id")?,
            "threadId": local_id,
            "homeSite": tref.home_site,
            "canonicalThreadId": tref.thread_id,
            "sourceSeqs": source_seqs,
            "inReplyTo": r.try_get::<Option<i64>, _>("in_reply_to")?,
            "version": r.try_get::<i64, _>("version")?,
            "status": r.try_get::<String, _>("status")?,
            "round": r.try_get::<i64, _>("round")?,
            "agentAddress": r.try_get::<Option<String>, _>("agent_address")?,
            "draftMarkdown": r.try_get::<String, _>("draft_markdown")?,
            "comments": comments,
            "errorMessage": r.try_get::<Option<String>, _>("error_message")?,
            "committedPostSeq": r.try_get::<Option<i64>, _>("committed_post_seq")?,
            "createdBy": r.try_get::<String, _>("created_by")?,
            "createdAt": r.try_get::<String, _>("created_at")?,
            "updatedAt": r.try_get::<String, _>("updated_at")?,
        }))
    }

    pub async fn create_fuse_draft(
        &self,
        actor: &Actor,
        route_id: &str,
        req: CreateFuseDraftReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may create Fuse drafts".into()));
        }
        if req.source_seqs.len() < 2 {
            return Err(FedError::BadRequest(
                "Fuse requires at least two active source posts".into(),
            ));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let role = self
            .get_actor_thread_role_tx(&mut *tx, &tref, actor)
            .await?
            .map(|(_, r)| r)
            .ok_or_else(|| FedError::Forbidden("Not a thread member".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required for Fuse".into()));
        }

        let (seqs, first_parent, _retained) = self
            .validate_fuse_reply_chain_tx(&mut *tx, &tref, &req.source_seqs)
            .await?;

        let draft_id = format!("fd-{}", &new_uuid_v4().simple().to_string()[..10]);
        let now = now_iso();
        let md = req.draft_markdown.unwrap_or_default();
        if !md.is_empty() {
            Self::reject_raw_secret_uris(&md)?;
        }
        // If no manual draft Markdown was supplied and a valid agent is chosen/assigned, enqueue a read-only fuse_draft side query (Finding 22).
        let mut status = "reviewing";
        let mut wake_id_opt: Option<String> = None;
        let mut notify_remote_wake = false;
        if md.trim().is_empty()
            && let Some(agent_addr) = req.agent_address.as_deref().map(str::trim).filter(|s| !s.is_empty())
        {
            if let Some((mid, exec_site, resolved_addr)) = self
                .resolve_or_materialize_thread_agent_tx(&mut *tx, &tref, agent_addr)
                .await?
            {
                let wid = new_uuid_v4().hyphenated().to_string();
                let instruction = req.instruction.as_deref().map(str::trim).filter(|s| !s.is_empty());
                let payload = json!({
                    "draft_id": draft_id,
                    "draft_version": 1,
                    "source_seqs": seqs,
                    "draft_markdown": md,
                    "comments": [],
                    "instruction": instruction,
                    "text": instruction
                        .map(|i| format!("Draft a concise Fuse agreement summarizing posts {:?}.\n\n{i}", seqs))
                        .unwrap_or_else(|| format!("Draft a concise Fuse agreement summarizing posts {:?}.", seqs)),
                });
                let now_ms = dt_to_ms(Utc::now());
                sqlx::query(
                    "INSERT INTO thread_wakes (
                        wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                        executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
                        hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
                        status, created_at, updated_at
                     ) VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 0, 'fuse_draft', $8, 0, $9, '', '{}', 'waiting', $10, $10)",
                )
                .bind(&wid)
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(&mid)
                .bind(&resolved_addr)
                .bind(&exec_site)
                .bind(actor.address.as_canonical())
                .bind(to_json(&payload)?)
                .bind(now_ms)
                .execute(&mut *tx)
                .await?;
                if exec_site != self.site_id() {
                    let op = ThreadOpPayload {
                        version: PROTOCOL_VERSION,
                        operation_id: new_uuid_v4(),
                        origin_site: self.site_id().to_owned(),
                        destination_site: exec_site.clone(),
                        thread: tref.clone(),
                        actor: Some(actor.address.clone()),
                        membership_id: Uuid::parse_str(&mid).ok(),
                        kind: "wake".into(),
                        issued_at: Utc::now(),
                        body: json!({
                            "wake_id": wid,
                            "target_membership_id": mid,
                            "target_address": agent_addr,
                            "wake_mode": "fuse_draft",
                            "requester_address": actor.address.as_canonical(),
                            "payload": payload,
                        }),
                    };
                    let _ = self.enqueue_peer_op_tx(&mut *tx, "/threads/wake", op).await?;
                    notify_remote_wake = true;
                }
                wake_id_opt = Some(wid);
                status = "drafting";
            }
        }

        sqlx::query(
            "INSERT INTO thread_fuse_drafts (
                id, site_id, home_site, thread_id, source_seqs_json, in_reply_to,
                version, status, round, agent_address, wake_id, draft_markdown, comments_json,
                created_by, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, 1, $7, 1, $8, $9, $10, '[]', $11, $12, $12)",
        )
        .bind(&draft_id)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(to_json(&seqs)?)
        .bind(first_parent)
        .bind(status)
        .bind(req.agent_address.as_deref())
        .bind(wake_id_opt.as_deref())
        .bind(&md)
        .bind(actor.address.as_canonical())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let dto = self
            .load_single_fuse_draft_dto_tx(&mut *tx, &local_id, &tref, &draft_id)
            .await?;
        tx.commit().await?;
        if notify_remote_wake {
            self.notify_outbox();
        }
        if wake_id_opt.is_some() {
            let _ = self.admit_waiting_wakes_for_thread(&tref).await;
            self.notify_wake_admission();
        }

        self.publish_studio_event_with_audience(
            "thread_fuse_updated",
            Some(&local_id),
            None,
            &dto,
            crate::federation::EventAudience::Thread(tref.clone()),
        );
        Ok(dto)
    }

    async fn resolve_active_thread_agent_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        tref: &ThreadRef,
        agent_addr: &str,
    ) -> FedResult<Option<(String, String)>> {
        let row = sqlx::query(
            "SELECT membership_id, member_site FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(member_address) = lower($4) AND member_kind = 'agent' AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(agent_addr)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(r) = row {
            return Ok(Some((r.get(0), r.get(1))));
        }
        let rrow = sqlx::query(
            "SELECT id, target_site FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(address) = lower($4)
               AND status IN ('reserved', 'pending_approval', 'provisioning')
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(agent_addr)
        .fetch_optional(&mut *tx)
        .await?;
        Ok(rrow.map(|r| (r.get(0), r.get(1))))
    }

    async fn resolve_or_materialize_thread_agent_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        tref: &ThreadRef,
        agent_addr: &str,
    ) -> FedResult<Option<(String, String, String)>> {
        if let Some(r) = sqlx::query(
            "SELECT membership_id, member_site, member_address FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(member_address) = lower($4) AND member_kind = 'agent' AND active = 1
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(agent_addr)
        .fetch_optional(&mut *tx)
        .await?
        {
            return Ok(Some((r.get(0), r.get(1), r.get(2))));
        }

        let Some(rr) = sqlx::query(
            "SELECT id, agent_id, address, name, display_name, worker_address, target_site,
                    harness, model, reasoning_effort, sandbox_mode, account_slot_id,
                    trigger_policy, reason, requester_address, requester_is_human, status
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND lower(address) = lower($4)
               AND status = 'reserved' AND requester_is_human = 1
               AND lower(target_site) = lower($1)
             LIMIT 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(agent_addr)
        .fetch_optional(&mut *tx)
        .await?
        else {
            return Ok(None);
        };
        let res_row = crate::federation::studio_store::ActiveReservationRow {
            id: rr.try_get("id")?,
            agent_id: rr.try_get("agent_id")?,
            address: Address::from_str(&rr.try_get::<String, _>("address")?)?,
            name: rr.try_get("name")?,
            display_name: rr.try_get("display_name")?,
            worker_address: rr.try_get("worker_address")?,
            target_site: rr.try_get("target_site")?,
            harness: rr.try_get("harness")?,
            model: rr.try_get("model")?,
            reasoning_effort: rr.try_get("reasoning_effort")?,
            sandbox_mode: rr.try_get("sandbox_mode")?,
            account_slot_id: rr.try_get("account_slot_id")?,
            trigger_policy: rr.try_get("trigger_policy")?,
            reason: rr.try_get("reason")?,
            requester_address: rr.try_get("requester_address")?,
            requester_is_human: rr.try_get::<i64, _>("requester_is_human")? != 0,
            status: rr.try_get("status")?,
        };
        let (mid, mat_addr, mat_effects) = self
            .materialize_local_reservation_tx(&mut *tx, tref, &res_row, None)
            .await?;
        self.append_home_revision_tx(&mut *tx, tref, mat_effects, &[])
            .await?;
        Ok(Some((mid, self.site_id().to_owned(), mat_addr.as_canonical())))
    }

    async fn cancel_fuse_wake_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        tref: &ThreadRef,
        wake_id: &str,
        reason: &str,
    ) -> FedResult<()> {
        let now_ms = dt_to_ms(Utc::now());
        sqlx::query(
            "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
               AND status IN ('held', 'waiting', 'admitted')",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(wake_id)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE turns SET cancel_requested_at = COALESCE(cancel_requested_at, $5),
                 cancel_reason = $6,
                 status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                 finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $5 ELSE finished_at END,
                 updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
               AND status IN ('queued', 'claimed', 'running', 'reconciling')",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(wake_id)
        .bind(now_ms)
        .bind(reason)
        .execute(&mut *tx)
        .await?;
        Ok(())
    }

    pub async fn update_fuse_draft(
        &self,
        actor: &Actor,
        route_id: &str,
        draft_id: &str,
        req: UpdateFuseDraftReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may edit Fuse drafts".into()));
        }
        Self::reject_raw_secret_uris(&req.draft_markdown)?;
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let role = self
            .get_actor_thread_role_tx(&mut *tx, &tref, actor)
            .await?
            .map(|(_, r)| r)
            .ok_or_else(|| FedError::Forbidden("Not a thread member".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to edit Fuse drafts".into()));
        }
        let row = sqlx::query(
            "SELECT version, status, wake_id FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Fuse draft not found".into()))?;
        let ver: i64 = row.try_get("version")?;
        let status: String = row.try_get("status")?;
        if !matches!(status.as_str(), "drafting" | "reviewing") {
            return Err(FedError::conflict(format!("Fuse draft already '{status}'")));
        }
        let Some(exp) = req.expected_version else {
            return Err(FedError::BadRequest(
                "expectedVersion is required when updating a Fuse draft".into(),
            ));
        };
        if exp != ver {
            return Err(FedError::conflict(format!(
                "Fuse draft version mismatch: expected {exp}, current {ver}"
            )));
        }
        if let Some(wid) = row.try_get::<Option<String>, _>("wake_id")? {
            self.cancel_fuse_wake_tx(&mut *tx, &tref, &wid, "Fuse draft edited")
                .await?;
        }
        let next_ver = ver + 1;
        let now = now_iso();
        if let Some(ref next_comments) = req.comments {
            sqlx::query(
                "UPDATE thread_fuse_drafts SET draft_markdown = $5, comments_json = $6, version = $7, status = 'reviewing', wake_id = NULL, updated_at = $8
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(draft_id)
            .bind(&req.draft_markdown)
            .bind(to_json(next_comments)?)
            .bind(next_ver)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        } else {
            sqlx::query(
                "UPDATE thread_fuse_drafts SET draft_markdown = $5, version = $6, status = 'reviewing', wake_id = NULL, updated_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(draft_id)
            .bind(&req.draft_markdown)
            .bind(next_ver)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
        }
        let dto = self
            .load_single_fuse_draft_dto_tx(&mut *tx, &local_id, &tref, draft_id)
            .await?;
        tx.commit().await?;

        self.publish_studio_event_with_audience(
            "thread_fuse_updated",
            Some(&local_id),
            None,
            &dto,
            crate::federation::EventAudience::Thread(tref.clone()),
        );
        Ok(dto)
    }

    pub async fn revise_fuse_draft(
        &self,
        actor: &Actor,
        route_id: &str,
        draft_id: &str,
        req: ReviseFuseDraftReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may revise Fuse drafts".into()));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let role = self
            .get_actor_thread_role_tx(&mut *tx, &tref, actor)
            .await?
            .map(|(_, r)| r)
            .ok_or_else(|| FedError::Forbidden("Not a thread member".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to revise Fuse drafts".into()));
        }
        let row = sqlx::query(
            "SELECT version, round, status, source_seqs_json, draft_markdown, comments_json, agent_address, wake_id
             FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Fuse draft not found".into()))?;
        let status: String = row.try_get("status")?;
        let ver: i64 = row.try_get("version")?;
        if !matches!(status.as_str(), "drafting" | "reviewing") {
            return Err(FedError::conflict(format!("Fuse draft already '{status}'")));
        }
        let Some(exp) = req.expected_version else {
            return Err(FedError::BadRequest(
                "expectedVersion is required when revising a Fuse draft".into(),
            ));
        };
        if exp != ver {
            return Err(FedError::conflict(format!(
                "Fuse draft version mismatch: expected {exp}, current {ver}"
            )));
        }
        if let Some(old_wid) = row.try_get::<Option<String>, _>("wake_id")? {
            self.cancel_fuse_wake_tx(&mut *tx, &tref, &old_wid, "Superseded by newer Fuse revision")
                .await?;
        }
        let next_ver = ver + 1;
        let next_round = row.try_get::<i64, _>("round")? + 1;
        let mut comments: Vec<Value> =
            serde_json::from_str(&row.try_get::<String, _>("comments_json")?).unwrap_or_default();
        if let Some(c) = req.comment.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            comments.push(json!({ "author": actor.address.as_canonical(), "text": c, "at": now_iso() }));
        }
        comments.extend(req.comments);
        let source_seqs: Vec<i64> =
            serde_json::from_str(&row.try_get::<String, _>("source_seqs_json")?).unwrap_or_default();
        let current_md: String = req
            .draft_markdown
            .clone()
            .unwrap_or(row.try_get::<String, _>("draft_markdown")?);
        let agent_addr = req
            .agent_address
            .as_deref()
            .or_else(|| row.get::<Option<&str>, _>("agent_address"))
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let instruction = req.instruction.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let mut new_wake_id: Option<String> = None;
        let mut notify_remote_wake = false;
        if let Some(ref addr) = agent_addr
            && let Some((mid, exec_site, resolved_addr)) = self
                .resolve_or_materialize_thread_agent_tx(&mut *tx, &tref, addr)
                .await?
        {
            let wid = new_uuid_v4().hyphenated().to_string();
            let payload = json!({
                "draft_id": draft_id,
                "draft_version": next_ver,
                "source_seqs": source_seqs,
                "draft_markdown": current_md,
                "comments": comments,
                "instruction": instruction,
                "text": instruction
                    .map(|i| format!("Revise the Fuse draft for posts {:?} addressing the reviewer comments.\n\n{i}", source_seqs))
                    .unwrap_or_else(|| format!("Revise the Fuse draft for posts {:?} addressing the reviewer comments.", source_seqs)),
            });
            let now_ms = dt_to_ms(Utc::now());
            sqlx::query(
                "INSERT INTO thread_wakes (
                    wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                    executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
                    hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
                    status, created_at, updated_at
                 ) VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, 0, 'fuse_draft', $8, 0, $9, '', '{}', 'waiting', $10, $10)",
            )
            .bind(&wid)
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&mid)
            .bind(&resolved_addr)
            .bind(&exec_site)
            .bind(actor.address.as_canonical())
            .bind(to_json(&payload)?)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            if exec_site != self.site_id() {
                let op = ThreadOpPayload {
                    version: PROTOCOL_VERSION,
                    operation_id: new_uuid_v4(),
                    origin_site: self.site_id().to_owned(),
                    destination_site: exec_site.clone(),
                    thread: tref.clone(),
                    actor: Some(actor.address.clone()),
                    membership_id: Uuid::parse_str(&mid).ok(),
                    kind: "wake".into(),
                    issued_at: Utc::now(),
                    body: json!({
                        "wake_id": wid,
                        "target_membership_id": mid,
                        "target_address": addr,
                        "wake_mode": "fuse_draft",
                        "requester_address": actor.address.as_canonical(),
                        "payload": payload,
                    }),
                };
                let _ = self.enqueue_peer_op_tx(&mut *tx, "/threads/wake", op).await?;
                notify_remote_wake = true;
            }
            new_wake_id = Some(wid);
        }

        let next_status = if new_wake_id.is_some() {
            "drafting"
        } else {
            "reviewing"
        };
        let now = now_iso();
        sqlx::query(
            "UPDATE thread_fuse_drafts
             SET version = $5, round = $6, draft_markdown = $7, comments_json = $8, agent_address = $9,
                 wake_id = $10, status = $11, updated_at = $12
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .bind(next_ver)
        .bind(next_round)
        .bind(&current_md)
        .bind(to_json(&comments)?)
        .bind(agent_addr.as_deref())
        .bind(new_wake_id.as_deref())
        .bind(next_status)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        let dto = self
            .load_single_fuse_draft_dto_tx(&mut *tx, &local_id, &tref, draft_id)
            .await?;
        tx.commit().await?;
        if notify_remote_wake {
            self.notify_outbox();
        }
        if new_wake_id.is_some() {
            let _ = self.admit_waiting_wakes_for_thread(&tref).await;
            self.notify_wake_admission();
        }

        self.publish_studio_event_with_audience(
            "thread_fuse_updated",
            Some(&local_id),
            None,
            &dto,
            crate::federation::EventAudience::Thread(tref.clone()),
        );
        Ok(dto)
    }

    pub async fn commit_fuse_draft(
        &self,
        actor: &Actor,
        route_id: &str,
        draft_id: &str,
        req: CommitFuseDraftReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may commit agreements".into()));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let mut pending = PostCommitEffects::default();
        let role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let (mid, role) = role_opt.ok_or_else(|| FedError::Forbidden("Not a thread member".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to commit agreement".into()));
        }

        let row = sqlx::query(
            "SELECT source_seqs_json, version, status, draft_markdown FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Fuse draft not found".into()))?;
        let status: String = row.try_get("status")?;
        let ver: i64 = row.try_get("version")?;
        if !matches!(status.as_str(), "drafting" | "reviewing") {
            return Err(FedError::conflict(format!("Fuse draft already '{status}'")));
        }
        let Some(exp) = req.expected_version else {
            return Err(FedError::BadRequest(
                "expectedVersion is required when committing a Fuse draft".into(),
            ));
        };
        if exp != ver {
            return Err(FedError::conflict(format!(
                "Fuse draft version mismatch: expected {exp}, current {ver}"
            )));
        }
        let source_seqs: Vec<i64> =
            serde_json::from_str(&row.try_get::<String, _>("source_seqs_json")?)
                .unwrap_or_default();
        let md = req
            .draft_markdown
            .unwrap_or_else(|| row.try_get::<String, _>("draft_markdown").unwrap_or_default());

        if tref.home_site == self.site_id() {
            let (seq, rev) = self
                .commit_fuse_agreement_home_tx(&mut *tx, &mut pending, &tref, &actor.address, &source_seqs, &md)
                .await?;
            sqlx::query(
                "UPDATE thread_fuse_drafts SET status = 'committed', committed_post_seq = $5, draft_markdown = $6, wake_id = NULL, updated_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(draft_id)
            .bind(seq)
            .bind(&md)
            .bind(now_iso())
            .execute(&mut *tx)
            .await?;
            pending.commit(self, tx).await?;
            self.notify_outbox();
            let dto = json!({
                "id": draft_id,
                "threadId": local_id,
                "status": "committed",
                "committedPostSeq": seq,
                "revision": rev,
            });
            self.publish_studio_event_with_audience(
                "thread_fuse_updated",
                Some(&local_id),
                None,
                &dto,
                crate::federation::EventAudience::Thread(tref.clone()),
            );
            return Ok(dto);
        }

        // Non-home site: forward fuse_commit to home.
        let mid_uuid = Uuid::parse_str(&mid)
            .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: self.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref.clone(),
            actor: Some(actor.address.clone()),
            membership_id: Some(mid_uuid),
            kind: "fuse_commit".into(),
            issued_at: Utc::now(),
            body: json!({
                "source_seqs": source_seqs,
                "markdown": md,
            }),
        };
        let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
        pending.commit(self, tx).await?;
        match self.send_signed_peer_op("/threads/submit", &signed).await {
            Ok(receipt) if receipt.payload.status == "committed" => {
                let seq = receipt.payload.result.get("seq").and_then(Value::as_i64);
                sqlx::query(
                    "UPDATE thread_fuse_drafts SET status = 'committed', committed_post_seq = $5, draft_markdown = $6, wake_id = NULL, updated_at = $7
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(draft_id)
                .bind(seq)
                .bind(&md)
                .bind(now_iso())
                .execute(self.db.pool())
                .await?;
                let _ = self.sync_remote_thread(&tref).await;
                let dto = json!({
                    "id": draft_id,
                    "threadId": local_id,
                    "status": "committed",
                    "committedPostSeq": seq,
                    "revision": receipt.payload.revision,
                });
                self.publish_studio_event_with_audience(
                    "thread_fuse_updated",
                    Some(&local_id),
                    None,
                    &dto,
                    crate::federation::EventAudience::Thread(tref.clone()),
                );
                Ok(dto)
            }
            Ok(receipt) if receipt.payload.status == "rejected" => {
                let err_msg = receipt.payload.result.to_string();
                sqlx::query(
                    "UPDATE thread_fuse_drafts SET status = 'reviewing', error_message = $5, updated_at = $6
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(draft_id)
                .bind(&err_msg)
                .bind(now_iso())
                .execute(self.db.pool())
                .await?;
                Ok(json!({
                    "id": draft_id,
                    "threadId": local_id,
                    "status": "rejected",
                    "error": err_msg,
                }))
            }
            _ => {
                self.notify_outbox();
                Ok(json!({
                    "id": draft_id,
                    "threadId": local_id,
                    "status": "pending",
                    "operationId": signed.payload.operation_id,
                }))
            }
        }
    }

    pub async fn discard_fuse_draft(
        &self,
        actor: &Actor,
        route_id: &str,
        draft_id: &str,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may discard Fuse drafts".into()));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let role = self
            .get_actor_thread_role_tx(&mut *tx, &tref, actor)
            .await?
            .map(|(_, r)| r)
            .ok_or_else(|| FedError::Forbidden("Not a thread member".into()))?;
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to discard Fuse draft".into()));
        }
        let row = sqlx::query(
            "SELECT status, wake_id FROM thread_fuse_drafts
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Fuse draft not found".into()))?;
        let status: String = row.try_get("status")?;
        if !matches!(status.as_str(), "drafting" | "reviewing") {
            return Err(FedError::conflict(format!("Fuse draft already '{status}'")));
        }
        if let Some(wid) = row.try_get::<Option<String>, _>("wake_id")? {
            self.cancel_fuse_wake_tx(&mut *tx, &tref, &wid, "Fuse draft discarded")
                .await?;
        }
        sqlx::query(
            "UPDATE thread_fuse_drafts SET status = 'discarded', wake_id = NULL, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(draft_id)
        .bind(now_iso())
        .execute(&mut *tx)
        .await?;
        let dto = self
            .load_single_fuse_draft_dto_tx(&mut *tx, &local_id, &tref, draft_id)
            .await?;
        tx.commit().await?;
        self.publish_studio_event_with_audience(
            "thread_fuse_updated",
            Some(&local_id),
            None,
            &dto,
            crate::federation::EventAudience::Thread(tref.clone()),
        );
        Ok(dto)
    }

    // -----------------------------------------------------------------------
    // Summary & Participants
    // -----------------------------------------------------------------------

    pub async fn update_thread_summary(
        &self,
        actor: &Actor,
        route_id: &str,
        req: UpdateSummaryReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only humans may edit thread summary".into()));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let trimmed = req.summary.trim();
        Self::reject_raw_secret_uris(trimmed)?;
        let mut tx = self.db.begin_write().await?;
        let Some((mid_str, role)) = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await? else {
            return Err(FedError::Forbidden("Not a thread member".into()));
        };
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to update summary".into()));
        }
        if tref.home_site != self.site_id() {
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "summary_update".into(),
                issued_at: Utc::now(),
                body: json!({ "summary": trimmed }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "committed" {
                let _ = self.sync_remote_thread(&tref).await;
            }
            return Ok(json!({ "threadId": local_id, "summary": trimmed, "status": receipt.payload.status }));
        }

        let now = now_iso();
        let next_rev: i64 = sqlx::query_scalar(
            "SELECT current_revision + 1 FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut *tx)
        .await?;
        let cur_seq: i64 = sqlx::query_scalar(
            "SELECT current_seq FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE threads SET summary = $4, summary_author = $8, summary_updated_at = $5,
                 summary_revision = $6, summary_post_seq = $7, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(trimmed)
        .bind(&now)
        .bind(next_rev)
        .bind(cur_seq)
        .bind(actor.address.as_canonical())
        .execute(&mut *tx)
        .await?;
        // Emit complete thread/meta replacement so replicas never drop summary state (R11).
        let meta_val = self
            .build_thread_meta_effect_value_tx(&mut *tx, &tref)
            .await?;
        self.append_home_revision_tx(
            &mut *tx,
            &tref,
            vec![RevisionEffect {
                collection: "thread".into(),
                key: "meta".into(),
                value: meta_val,
            }],
            &[],
        )
        .await?;
        tx.commit().await?;
        self.notify_outbox();
        Ok(json!({ "threadId": local_id, "summary": trimmed, "updatedAt": now }))
    }

    pub async fn set_thread_summary_agent(
        &self,
        actor: &Actor,
        route_id: &str,
        req: SetSummaryAgentReq,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only humans may assign summary agent".into(),
            ));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let Some((mid_str, role)) = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await? else {
            return Err(FedError::Forbidden(
                "Admin role required to assign summary agent".into(),
            ));
        };
        if !role.can_admin() {
            return Err(FedError::Forbidden(
                "Admin role required to assign summary agent".into(),
            ));
        }
        // Validate non-null target is an active participant agent in this thread (Finding 2).
        if let Some(ref sa) = req.summary_agent.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            let exists = self.resolve_active_thread_agent_tx(&mut *tx, &tref, sa).await?;
            if exists.is_none() {
                return Err(FedError::BadRequest(format!(
                    "Summary agent '{sa}' must be an active participant agent in this thread"
                )));
            }
        }
        if tref.home_site != self.site_id() {
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "summary_agent".into(),
                issued_at: Utc::now(),
                body: json!({ "summary_agent": req.summary_agent }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "committed" {
                let _ = self.sync_remote_thread(&tref).await;
            }
            return Ok(json!({ "threadId": local_id, "summaryAgent": req.summary_agent }));
        }

        let now = now_iso();
        sqlx::query(
            "UPDATE threads SET summary_agent = $4, updated_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(req.summary_agent.as_deref())
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        // Emit complete thread/meta replacement so replicas preserve summary metadata (R11).
        let meta_val = self
            .build_thread_meta_effect_value_tx(&mut *tx, &tref)
            .await?;
        self.append_home_revision_tx(
            &mut *tx,
            &tref,
            vec![RevisionEffect {
                collection: "thread".into(),
                key: "meta".into(),
                value: meta_val,
            }],
            &[],
        )
        .await?;
        tx.commit().await?;
        self.notify_outbox();
        Ok(json!({ "threadId": local_id, "summaryAgent": req.summary_agent }))
    }

    pub async fn refresh_thread_summary(&self, actor: &Actor, route_id: &str) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only humans may trigger summary refresh".into(),
            ));
        }
        let (local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let Some((mid_str, role)) = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await? else {
            return Err(FedError::Forbidden("Not a thread member".into()));
        };
        if !role.can_talk() {
            return Err(FedError::Forbidden("Talk role required to refresh summary".into()));
        }
        if tref.home_site != self.site_id() {
            let mid_uuid = Uuid::parse_str(&mid_str)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "summary_refresh".into(),
                issued_at: Utc::now(),
                body: json!({}),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            self.require_peer_supports_v3(&tref.home_site).await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            return Ok(receipt.payload.result);
        }

        let mut result = self.queue_summary_refresh_tx(&mut *tx, &tref, &actor.address).await?;
        tx.commit().await?;
        let _ = self.admit_waiting_wakes_for_thread(&tref).await;
        self.notify_wake_admission();
        self.notify_outbox();
        result["threadId"] = json!(local_id);
        result["status"] = json!("queued");
        Ok(result)
    }

    pub(super) fn strip_outer_markdown_fence(text: &str) -> &str {
        let trimmed = text.trim();
        let Some(rest) = trimmed.strip_prefix("```") else {
            return trimmed;
        };
        let Some((lang, after_open)) = rest.split_once('\n') else {
            return trimmed;
        };
        if !lang
            .trim()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
        {
            return trimmed;
        }
        let after_open = after_open.trim_end();
        let Some(inner) = after_open.strip_suffix("```") else {
            return trimmed;
        };
        if inner.contains("\n```") {
            return trimmed;
        }
        inner.trim()
    }

    pub(super) async fn apply_summary_refresh_tx<'a>(
        &self,
        tx: &mut sqlx::SqliteConnection,
        thread: &ThreadRef,
        wake_id: Option<&str>,
        author: &str,
        text: &'a str,
        base_ts: Option<&str>,
    ) -> FedResult<(sqlx::sqlite::SqliteQueryResult, &'a str)> {
        let text = Self::strip_outer_markdown_fence(text);
        // Use the home-issued request for title eligibility and coverage. Posts
        // arriving while the worker runs must remain eligible for the next refresh.
        let payload: Option<String> = sqlx::query_scalar(
            "SELECT request_payload_json FROM thread_wakes WHERE site_id = $1 AND home_site = $2
               AND thread_id = $3 AND wake_id = $4 AND target_address = $5
               AND wake_mode = 'summary_refresh'",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(wake_id)
        .bind(author)
        .fetch_optional(&mut *tx)
        .await?;
        let request = payload.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_default();
        let (title, summary) = if request["auto_title"] == true
            && let Some((heading, body)) = text.split_once('\n')
            && let Some(title) = heading.strip_prefix("# ").map(str::trim)
            && !title.is_empty()
            && title.chars().count() <= 80
            && !body.trim().is_empty()
        {
            (Some(title), body.trim())
        } else {
            (None, text)
        };
        let updated = sqlx::query(
            "UPDATE threads SET title = CASE WHEN auto_title THEN COALESCE($8, title) ELSE title END,
                 auto_title = CASE WHEN $8 IS NULL THEN auto_title ELSE 0 END,
                 summary = $4, summary_author = $7, summary_updated_at = $5, updated_at = $5,
                 summary_revision = COALESCE($9, current_revision), summary_post_seq = COALESCE($10, current_seq)
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND summary_updated_at IS $6",
        )
        .bind(self.site_id())
        .bind(&thread.home_site)
        .bind(&thread.thread_id)
        .bind(summary)
        .bind(now_iso())
        .bind(base_ts)
        .bind(author)
        .bind(title)
        .bind(request["covered_revision"].as_i64())
        .bind(request["covered_seq"].as_i64())
        .execute(&mut *tx)
        .await?;
        Ok((updated, summary))
    }

    pub(super) async fn queue_summary_refresh_tx(
        &self,
        tx: &mut sqlx::SqliteConnection,
        tref: &ThreadRef,
        actor: &Address,
    ) -> FedResult<Value> {
        let trow = sqlx::query(
            "SELECT auto_title, summary_agent, summary, summary_updated_at, current_revision, current_seq
             FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_one(&mut *tx)
        .await?;
        let pinned: Option<String> = trow.try_get("summary_agent")?;
        let address = match pinned.filter(|s| !s.trim().is_empty()) {
            Some(address) => address,
            None => {
                // Use resolved mention order, including edits. Membership order and
                // completion order can both differ from the author's choice.
                sqlx::query_scalar::<_, String>(
                    "SELECT m.member_address FROM thread_posts p
                     JOIN json_each(COALESCE((
                         SELECT e.mentions_json FROM thread_post_edits e
                         WHERE e.site_id = p.site_id AND e.home_site = p.home_site
                           AND e.thread_id = p.thread_id AND e.post_seq = p.seq
                         ORDER BY e.edit_seq DESC LIMIT 1
                     ), p.mentions_json)) mention
                     JOIN thread_memberships m ON m.site_id = p.site_id AND m.home_site = p.home_site
                       AND m.thread_id = p.thread_id AND m.active = 1 AND m.member_kind = 'agent'
                       AND m.member_address = mention.value COLLATE NOCASE
                     LEFT JOIN agents a ON a.site_id = m.site_id AND m.member_site = m.site_id
                       AND a.address = m.member_address COLLATE NOCASE
                     WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3
                       AND COALESCE(a.archived, 0) = 0 AND COALESCE(a.retired, 0) = 0
                     ORDER BY p.seq, mention.key LIMIT 1",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .fetch_optional(&mut *tx)
                .await?
                .ok_or_else(|| FedError::BadRequest("Mention an agent or assign a summary agent first".into()))?
            }
        };
        let (target_mid, exec_site, agent_addr) = self
            .resolve_or_materialize_thread_agent_tx(&mut *tx, tref, &address)
            .await?
            .ok_or_else(|| FedError::conflict("Summary agent is no longer active"))?;
        let covered_rev: i64 = trow.try_get("current_revision")?;
        let covered_seq: i64 = trow.try_get("current_seq")?;
        let wid = new_uuid_v4().hyphenated().to_string();
        let rid = new_uuid_v4().hyphenated().to_string();
        let now_ms = dt_to_ms(Utc::now());
        let now = now_iso();
        let payload = json!({
            "auto_title": trow.try_get::<bool, _>("auto_title")?,
            "covered_revision": covered_rev,
            "covered_seq": covered_seq,
            "base_summary_updated_at": trow.try_get::<Option<String>, _>("summary_updated_at")?,
            "current_summary": trow.try_get::<String, _>("summary")?,
        });
        let exp_ms = dt_to_ms(Utc::now() + chrono::Duration::hours(1));
        sqlx::query(
            "INSERT INTO thread_wakes (
                wake_id, site_id, home_site, thread_id, target_membership_id, target_address,
                executing_site, trigger_post_seq, min_revision, wake_mode, requester_address,
                hop_depth, request_payload_json, authorized_input_hash, permission_auth_json,
                status, expires_at, created_at, updated_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8, 'summary_refresh', $9, 0, $10, '', '{}', 'waiting', $11, $12, $12)",
        )
        .bind(&wid)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&target_mid)
        .bind(&agent_addr)
        .bind(&exec_site)
        .bind(covered_rev)
        .bind(actor.as_canonical())
        .bind(to_json(&payload)?)
        .bind(exp_ms)
        .bind(now_ms)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO thread_runs (
                id, run_id, site_id, home_site, thread_id, wake_id, membership_id,
                kind, agent, executing_site, hop_depth, status, started_at
             ) VALUES ($1, $2, $3, $4, $5, $6, $7, 'summary_refresh', $8, $9, 0, 'waiting', $10)",
        )
        .bind(&rid)
        .bind(&rid)
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&wid)
        .bind(&target_mid)
        .bind(&agent_addr)
        .bind(&exec_site)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        if exec_site != self.site_id() {
            let wake_op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: exec_site.clone(),
                thread: tref.clone(),
                actor: None,
                membership_id: None,
                kind: "wake".into(),
                issued_at: Utc::now(),
                body: json!({
                    "wake_id": wid,
                    "target_membership_id": target_mid,
                    "target_address": &agent_addr,
                    "trigger_post_seq": null,
                    "min_revision": covered_rev,
                    "wake_mode": "summary_refresh",
                    "requester_address": actor.as_canonical(),
                    "hop_depth": 0,
                    "expires_at": exp_ms,
                    "payload": payload,
                }),
            };
            self.enqueue_peer_op_tx(&mut *tx, "/threads/wake", wake_op).await?;
        }
        Ok(json!({ "wakeId": wid, "runId": rid, "status": "waiting" }))
    }

    pub async fn upsert_thread_participant(
        &self,
        actor: &Actor,
        route_id: &str,
        raw_addr: &str,
        req: UpdateParticipantReq,
    ) -> FedResult<Value> {
        let (_local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let target = Address::from_str(raw_addr)
            .map_err(|e| FedError::BadRequest(format!("Invalid participant address: {e}")))?;

        let mut tx = self.db.begin_write().await?;
        let Some((actor_mid, actor_role)) =
            self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?
        else {
            return Err(FedError::Forbidden("Not a member of this thread".into()));
        };

        // Personal subscription toggle requires membership (no admin rights needed).
        if let Some(sub) = req.subscribed {
            sqlx::query(
                "INSERT INTO user_thread_subscriptions (site_id, home_site, thread_id, viewer_address, subscribed, updated_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (site_id, home_site, thread_id, viewer_address) DO UPDATE SET
                    subscribed = excluded.subscribed, updated_at = excluded.updated_at",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(actor.address.as_canonical())
            .bind(if sub { 1 } else { 0 })
            .bind(dt_to_ms(Utc::now()))
            .execute(&mut *tx)
            .await?;
        }

        if req.role.is_some() || req.trigger_policy.is_some() {
            if !actor.is_human || !actor_role.can_admin() {
                return Err(FedError::Forbidden(
                    "Human thread admin authority required to change roles or trigger policy".into(),
                ));
            }
            if let Some(ref role_str) = req.role {
                let role = ThreadRole::from_str(role_str)
                    .map_err(|e| FedError::BadRequest(e.to_string()))?;
                if role == ThreadRole::Creator {
                    return Err(FedError::Forbidden(
                        "Cannot assign creator role via participant update".into(),
                    ));
                }
            }
            if let Some(ref tpol) = req.trigger_policy
                && !matches!(tpol.as_str(), "mention" | "auto")
            {
                return Err(FedError::BadRequest(
                    "triggerPolicy must be 'mention' or 'auto'".into(),
                ));
            }

            if tref.home_site != self.site_id() {
                let mid_uuid = Uuid::parse_str(&actor_mid)
                    .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
                let op = ThreadOpPayload {
                    version: PROTOCOL_VERSION,
                    operation_id: new_uuid_v4(),
                    origin_site: self.site_id().to_owned(),
                    destination_site: tref.home_site.clone(),
                    thread: tref.clone(),
                    actor: Some(actor.address.clone()),
                    membership_id: Some(mid_uuid),
                    kind: "membership_update".into(),
                    issued_at: Utc::now(),
                    body: json!({
                        "target": target.as_canonical(),
                        "role": req.role,
                        "trigger_policy": req.trigger_policy,
                    }),
                };
                let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
                tx.commit().await?;
                self.require_peer_supports_v3(&tref.home_site).await?;
                let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
                if receipt.payload.status == "rejected" {
                    return Err(FedError::conflict(format!(
                        "Home rejected membership update: {}",
                        receipt.payload.result
                    )));
                }
                if receipt.payload.status == "committed" {
                    let _ = self.sync_remote_thread(&tref).await;
                }
                return Ok(json!({ "ok": true, "address": target.as_canonical() }));
            }

            let target_id = target.discriminator_id().unwrap_or("");
            let mrow_opt = sqlx::query(
                "SELECT membership_id, member_address, member_site, member_account_id, member_kind, role, trigger_policy, admitted_revision, created_at
                 FROM thread_memberships
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND member_site = $4 AND member_account_id = $5 AND active = 1",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&target.site)
            .bind(target_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(mrow) = mrow_opt else {
                // Allow updating trigger_policy on an unmaterialized reservation.
                if req.role.is_some() {
                    return Err(FedError::NotFound("Active membership not found".into()));
                }
                let res_id_opt: Option<String> = sqlx::query_scalar(
                    "SELECT id FROM thread_agent_reservations
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                       AND lower(address) = lower($4)
                       AND status IN ('reserved', 'pending_approval', 'provisioning')",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(target.as_canonical())
                .fetch_optional(&mut *tx)
                .await?;
                let Some(res_id) = res_id_opt else {
                    return Err(FedError::NotFound("Active membership not found".into()));
                };
                if let Some(ref new_tpol) = req.trigger_policy {
                    let now = now_iso();
                    sqlx::query(
                        "UPDATE thread_agent_reservations SET trigger_policy = $5, updated_at = $6
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&tref.home_site)
                    .bind(&tref.thread_id)
                    .bind(&res_id)
                    .bind(new_tpol)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    if let Some(eff) = self
                        .build_reservation_effect_tx(&mut *tx, &tref, &res_id)
                        .await?
                    {
                        self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[])
                            .await?;
                    }
                }
                tx.commit().await?;
                self.notify_outbox();
                return Ok(json!({ "ok": true, "address": target.as_canonical() }));
            };
            let target_mid: String = mrow.try_get("membership_id")?;
            let cur_role: String = mrow.try_get("role")?;
            let cur_tpol: String = mrow.try_get("trigger_policy")?;
            let new_role = match req.role {
                Some(ref r) => {
                    if cur_role == "creator" {
                        return Err(FedError::Forbidden(
                            "Cannot demote the thread creator".into(),
                        ));
                    }
                    ThreadRole::from_str(r)
                        .map_err(|e| FedError::BadRequest(e.to_string()))?
                        .as_str()
                        .to_owned()
                }
                None => cur_role,
            };
            let new_tpol = req.trigger_policy.unwrap_or(cur_tpol);
            let now = now_iso();
            sqlx::query(
                "UPDATE thread_memberships SET role = $5, trigger_policy = $6, updated_at = $7
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&target_mid)
            .bind(&new_role)
            .bind(&new_tpol)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            self.append_home_revision_tx(
                &mut *tx,
                &tref,
                vec![RevisionEffect {
                    collection: "memberships".into(),
                    key: target_mid.clone(),
                    value: json!({
                        "membership_id": target_mid,
                        "member_address": mrow.try_get::<String, _>("member_address")?,
                        "member_site": mrow.try_get::<String, _>("member_site")?,
                        "member_account_id": mrow.try_get::<String, _>("member_account_id")?,
                        "member_kind": mrow.try_get::<String, _>("member_kind")?,
                        "role": new_role,
                        "trigger_policy": new_tpol,
                        "active": true,
                        "admitted_revision": mrow.try_get::<i64, _>("admitted_revision")?,
                        "revoked_revision": null,
                        "created_at": mrow.try_get::<String, _>("created_at")?,
                        "updated_at": now,
                    }),
                }],
                &[],
            )
            .await?;
        }
        tx.commit().await?;
        self.notify_outbox();
        Ok(json!({ "ok": true, "address": target.as_canonical() }))
    }

    pub async fn remove_thread_participant(
        &self,
        actor: &Actor,
        route_id: &str,
        raw_addr: &str,
    ) -> FedResult<Value> {
        let (_local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let target = Address::from_str(raw_addr)
            .map_err(|e| FedError::BadRequest(format!("Invalid participant address: {e}")))?;
        let target_id = target.discriminator_id().unwrap_or("");
        let is_self = same_account_id(&actor.address, &target);

        let mut tx = self.db.begin_write().await?;
        let mut pending = PostCommitEffects::default();
        let actor_role_opt = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        if !is_self && (!actor.is_human || !actor_role_opt.as_ref().is_some_and(|(_, r)| r.can_admin())) {
            return Err(FedError::Forbidden(
                "Admin role required to remove another participant".into(),
            ));
        }

        let mrow = sqlx::query(
            "SELECT membership_id, role FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND member_site = $4 AND member_account_id = $5 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(&target.site)
        .bind(target_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound("Active membership not found".into()))?;
        let mid_s: String = mrow.try_get("membership_id")?;
        let target_role: String = mrow.try_get("role")?;
        if target_role == "creator" {
            return Err(FedError::Forbidden(
                "Thread creator cannot be removed without transferring ownership".into(),
            ));
        }
        let mid_uuid = Uuid::parse_str(&mid_s)
            .map_err(|e| FedError::Internal(anyhow::anyhow!(e)))?;

        if tref.home_site == self.site_id() {
            let rev = self
                .remove_membership_home_tx(&mut *tx, &mut pending, &tref, mid_uuid, &actor.address)
                .await?;
            pending.commit(self, tx).await?;
            self.notify_outbox();
            return Ok(json!({ "removed": target.as_canonical(), "membershipId": mid_s, "revision": rev }));
        }

        // Non-home site: persist durable outbox operation before sending (Finding 27).
        let (op_kind, op_mid, op_body) = if is_self {
            ("leave", mid_uuid, json!({}))
        } else {
            let Some((actor_mid_s, _)) = actor_role_opt else {
                return Err(FedError::Forbidden("Admin role required".into()));
            };
            let actor_mid = Uuid::parse_str(&actor_mid_s)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            (
                "remove_member",
                actor_mid,
                json!({ "target_membership_id": mid_s, "target_address": target.as_canonical() }),
            )
        };
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: self.site_id().to_owned(),
            destination_site: tref.home_site.clone(),
            thread: tref.clone(),
            actor: Some(actor.address.clone()),
            membership_id: Some(op_mid),
            kind: op_kind.into(),
            issued_at: Utc::now(),
            body: op_body,
        };
        let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
        pending.commit(self, tx).await?;
        self.require_peer_supports_v3(&tref.home_site).await?;
        let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
        if receipt.payload.status == "rejected" {
            return Err(FedError::conflict(format!(
                "Home rejected removal: {}",
                receipt.payload.result
            )));
        }
        if receipt.payload.status == "committed" {
            let _ = self.sync_remote_thread(&tref).await;
        }
        Ok(json!({ "removed": target.as_canonical(), "revision": receipt.payload.revision, "status": receipt.payload.status }))
    }

    // -----------------------------------------------------------------------
    // Direct Thread-Bound Agent Spawn & Lifecycle (never deletes shared workspace)
    // -----------------------------------------------------------------------

    pub(crate) async fn resolve_and_validate_direct_spawn(
        &self,
        actor: &Actor,
        req: &SpawnAgentDirectReq,
    ) -> FedResult<PreparedDirectSpawn> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human administrators may spawn agents directly".into(),
            ));
        }
        // A selected address identifies one worker. A bare harness is shorthand
        // for its local address only when the caller supplied no address.
        let (worker_short, selected_site) = if let Some(raw) = req
            .worker_address
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let Some((name, site)) = raw.split_once('@') else {
                return Err(FedError::BadRequest(format!(
                    "Invalid workerAddress '{raw}', expected <harness>@<site>"
                )));
            };
            (name.trim(), site.trim())
        } else {
            let name = req
                .harness
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| FedError::BadRequest("harness or workerAddress required".into()))?;
            (name, self.site_id())
        };
        if !selected_site.eq_ignore_ascii_case(self.site_id()) {
            return Err(FedError::BadRequest(format!(
                "Direct spawn targets local site '{}' only; cannot silently substitute '{worker_short}@{selected_site}'",
                self.site_id()
            )));
        }
        let worker_addr = format!("{worker_short}@{}", self.site_id());
        let parsed_worker_addr = Address::from_str(&worker_addr)?;

        // Always evaluate requester ACL policy for the selected worker (fail closed).
        {
            let mut conn = self.db.pool().acquire().await?;
            let (decision, _) = self
                .evaluate_single_resource_policy_tx(&mut conn, &parsed_worker_addr, &actor.address, true)
                .await?;
            if matches!(
                decision,
                crate::federation::types::AgentAccessDecision::Reject { .. }
            ) {
                return Err(FedError::Forbidden(format!(
                    "Worker '{worker_addr}' is forbidden for caller"
                )));
            }
        }

        let catalog = self
            .build_local_worker_catalog_for_requester(Some(&actor.address), Some(self.site_id()))
            .await?;
        let chosen = catalog
            .iter()
            .find(|w| w.address.eq_ignore_ascii_case(&worker_addr))
            .ok_or_else(|| {
                FedError::Forbidden(format!(
                    "Worker '{worker_addr}' is unavailable or forbidden for caller"
                ))
            })?;
        if !chosen.status.eq_ignore_ascii_case("online") {
            return Err(FedError::BadRequest(format!("Worker '{worker_addr}' is offline")));
        }
        let resolved_harness = chosen.harness.clone();
        let models = &chosen.models;

        let sandbox = req
            .sandbox_mode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(chosen.permission.as_str())
            .to_owned();
        if !chosen.allowed_permissions.iter().any(|p| p == &sandbox) {
            return Err(FedError::BadRequest(format!(
                "Permission '{sandbox}' is not allowed for '{worker_addr}'"
            )));
        }

        let resolved_model = req
            .model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| chosen.default_model.clone())
            .unwrap_or_default();
        let resolved_effort = req
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                models
                    .iter()
                    .find(|m| m.id == resolved_model)
                    .and_then(|m| m.default_reasoning_effort.clone())
            })
            .unwrap_or_default();

        if !chosen.models_loading {
            // Strict validation once the worker has reported its model inventory (R14).
            let opt_eff = (!resolved_effort.is_empty()).then_some(resolved_effort.as_str());
            if let Some(err_msg) = crate::federation::studio_store::validate_worker_selection_against_catalog(
                &catalog,
                &resolved_harness,
                &resolved_model,
                opt_eff,
                &sandbox,
            ) {
                return Err(FedError::BadRequest(err_msg));
            }
        }

        let agent_id = new_uuid_v4();
        let name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{resolved_harness}-{}", &agent_id.simple().to_string()[..6]));
        let display_name = req
            .display_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| name.clone());

        Ok(PreparedDirectSpawn {
            agent_id,
            name,
            display_name,
            worker_addr,
            harness: resolved_harness,
            model: resolved_model,
            reasoning_effort: resolved_effort,
            sandbox,
            account_slot_id: req.account_slot_id.clone(),
        })
    }

    pub async fn spawn_direct_agent(
        &self,
        actor: &Actor,
        req: SpawnAgentDirectReq,
    ) -> FedResult<Value> {
        let (_local_id, tref) = self.resolve_thread_ref(&req.thread_id).await?;
        if tref.home_site != self.site_id() {
            return Err(FedError::Forbidden(
                "Direct agent spawn must use the reservation workflow through the thread home".into(),
            ));
        }
        let prepared = self.resolve_and_validate_direct_spawn(actor, &req).await?;
        let mut tx = self.db.begin_write().await?;
        let role = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?;
        let Some((_, role)) = role.filter(|(_, r)| r.can_talk()) else {
            return Err(FedError::Forbidden(
                "Thread talk permission required to spawn an agent".into(),
            ));
        };
        let tstatus: Option<String> = sqlx::query_scalar(
            "SELECT status FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(&mut *tx)
        .await?;
        if tstatus.as_deref() != Some("open") {
            return Err(FedError::conflict("Cannot spawn an agent into a closed thread"));
        }
        let out = self
            .insert_human_reservation_tx(&mut tx, &tref, actor, &prepared, role)
            .await?;
        tx.commit().await?;
        self.notify_outbox();
        let address = out["address"].as_str().unwrap_or_default();
        self.publish_studio_event_with_audience(
            "agent_reserved", Some(&tref.thread_id), None,
            &json!({ "homeSite": tref.home_site, "address": address }),
            crate::federation::studio_replay::EventAudience::Thread(tref.clone()),
        );
        Ok(out)
    }

    pub async fn update_studio_agent(&self, actor: &Actor, raw_addr: &str, body: Value) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden("Only human administrators may edit an agent".into()));
        }
        let fields = body.as_object().ok_or_else(|| FedError::BadRequest("Expected agent settings object".into()))?;
        for (key, value) in fields {
            if !matches!(key.as_str(), "name" | "displayName" | "display_name" | "model" |
                "reasoningEffort" | "reasoning_effort" | "sandboxMode" | "sandbox_mode")
                || !value.is_string()
            {
                return Err(FedError::BadRequest(format!("Unsupported or invalid agent setting '{key}'")));
            }
        }
        let field = |camel: &str, snake: &str| fields.get(camel).or_else(|| fields.get(snake))
            .and_then(Value::as_str).map(str::trim);

        let catalog = self.build_local_worker_catalog_for_requester(Some(&actor.address), None).await?;
        let mut tx = self.db.begin_write().await?;
        let row_opt = sqlx::query(
            "SELECT * FROM agents WHERE site_id = $1 AND lower(address) = lower($2) AND retired = 0",
        )
        .bind(self.site_id())
        .bind(raw_addr)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row_opt else {
            // Fall back to editing an unmaterialized reservation (free to edit model/effort/permission/name before first mention).
            let res_row = sqlx::query(
                "SELECT * FROM thread_agent_reservations
                 WHERE site_id = $1 AND lower(address) = lower($2)
                   AND status IN ('reserved', 'pending_approval')",
            )
            .bind(self.site_id())
            .bind(raw_addr)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Agent '{raw_addr}' not found")))?;
            let res_id: String = res_row.get("id");
            let creator: String = res_row.get("requester_address");
            let tref = ThreadRef { home_site: res_row.get("home_site"), thread_id: res_row.get("thread_id") };
            let is_creator = Address::from_str(&creator).ok().is_some_and(|a| same_account_id(&a, &actor.address))
                || creator.eq_ignore_ascii_case(&actor.address.as_canonical());
            if !is_creator && !self.is_site_admin_tx(&mut *tx, actor).await?
                && !self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?.is_some_and(|(_, role)| role.can_admin())
            {
                return Err(FedError::Forbidden("Agent creator or administrator authority required".into()));
            }
            let old_name: String = res_row.get("name");
            let old_display: String = res_row.get("display_name");
            let old_model: String = res_row.get("model");
            let old_effort: String = res_row.get::<Option<String>, _>("reasoning_effort").unwrap_or_default();
            let old_sandbox: String = res_row.get("sandbox_mode");
            let harness: String = res_row.get("harness");
            let worker: String = res_row.get("worker_address");
            let target_site: String = res_row.get("target_site");
            let agent_id_s: String = res_row.get("agent_id");
            let name = field("name", "name").map(crate::federation::studio_store::validate_agent_name).transpose()?
                .unwrap_or_else(|| old_name.clone());
            let display_name = field("displayName", "display_name").map(str::to_owned).unwrap_or_else(|| {
                if old_display == old_name { name.clone() } else { old_display }
            });
            let model = field("model", "model").unwrap_or(&old_model);
            let entry = catalog.iter().find(|w| w.address.eq_ignore_ascii_case(&worker));
            let effort = field("reasoningEffort", "reasoning_effort").map(str::to_owned).unwrap_or_else(|| {
                if model == old_model { old_effort.clone() } else {
                    entry.and_then(|w| w.models.iter().find(|m| m.id == model))
                        .and_then(|m| m.default_reasoning_effort.clone()).unwrap_or_default()
                }
            });
            let (default_permission, allowed_permissions) = self.catalog_permissions(&harness);
            let sandbox = field("sandboxMode", "sandbox_mode").map(|v| if v.is_empty() { default_permission.as_str() } else { v })
                .unwrap_or(&old_sandbox);
            if model != old_model || effort != old_effort {
                if let Some(error) = crate::federation::studio_store::validate_worker_selection_against_catalog(
                    &catalog, &harness, model, (!effort.is_empty()).then_some(effort.as_str()), sandbox,
                ) {
                    return Err(FedError::BadRequest(error));
                }
            }
            if sandbox != old_sandbox && !allowed_permissions.iter().any(|p| p == sandbox) {
                return Err(FedError::BadRequest(format!("Permission '{sandbox}' is not allowed for '{worker}'")));
            }
            if name != old_name {
                self.ensure_reservation_name_available_tx(
                    &mut *tx,
                    &tref,
                    &name,
                    target_site.eq_ignore_ascii_case(self.site_id()),
                    Some(&res_id),
                )
                .await?;
            }
            let agent_uuid = Uuid::parse_str(&agent_id_s)
                .map_err(|_| FedError::BadRequest("Invalid reservation agent_id".into()))?;
            let new_addr = Address::with_id(&name, &agent_uuid, &target_site)?.as_canonical();
            let now = now_iso();
            sqlx::query(
                "UPDATE thread_agent_reservations
                 SET name = $5, display_name = $6, address = $7, model = $8,
                     reasoning_effort = NULLIF($9, ''), sandbox_mode = $10, updated_at = $11
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&res_id)
            .bind(&name)
            .bind(&display_name)
            .bind(&new_addr)
            .bind(model)
            .bind(&effort)
            .bind(sandbox)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, &tref, &res_id).await? {
                self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[]).await?;
            }
            tx.commit().await?;
            self.notify_outbox();
            return self.studio_agent_identity(actor, &new_addr).await;
        };
        let old_address: String = row.get("address");
        let creator: String = row.get("creator_address");
        let tref = ThreadRef { home_site: row.get("home_site"), thread_id: row.get("thread_id") };
        let is_creator = Address::from_str(&creator).ok().is_some_and(|a| same_account_id(&a, &actor.address))
            || creator.eq_ignore_ascii_case(&actor.address.as_canonical());
        if !is_creator && !self.is_site_admin_tx(&mut *tx, actor).await?
            && !self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await?.is_some_and(|(_, role)| role.can_admin())
        {
            return Err(FedError::Forbidden("Agent creator or administrator authority required".into()));
        }
        if row.get::<i64, _>("archived") != 0 {
            return Err(FedError::conflict("Restore this agent before editing it"));
        }

        let old_name: String = row.get("name");
        let old_model: String = row.get("model");
        let old_effort: String = row.get("reasoning_effort");
        let old_sandbox: String = row.get("sandbox_mode");
        let harness: String = row.get("harness");
        let worker: String = row.get("worker_address");
        let old_display: String = row.get("display_name");
        let name = field("name", "name").map(crate::federation::studio_store::validate_agent_name).transpose()?
            .unwrap_or_else(|| old_name.clone());
        let display_name = field("displayName", "display_name").map(str::to_owned).unwrap_or_else(|| {
            if old_display == old_name { name.clone() } else { old_display }
        });
        let model = field("model", "model").unwrap_or(&old_model);
        let entry = catalog.iter().find(|w| w.address.eq_ignore_ascii_case(&worker));
        let effort = field("reasoningEffort", "reasoning_effort").map(str::to_owned).unwrap_or_else(|| {
            if model == old_model { old_effort.clone() } else {
                entry.and_then(|w| w.models.iter().find(|m| m.id == model))
                    .and_then(|m| m.default_reasoning_effort.clone()).unwrap_or_default()
            }
        });
        let (default_permission, allowed_permissions) = self.catalog_permissions(&harness);
        let sandbox = field("sandboxMode", "sandbox_mode").map(|v| if v.is_empty() { default_permission.as_str() } else { v })
            .unwrap_or(&old_sandbox);
        let changes_config = model != old_model || effort != old_effort || sandbox != old_sandbox;
        if model != old_model || effort != old_effort {
            if let Some(error) = crate::federation::studio_store::validate_worker_selection_against_catalog(
                &catalog, &harness, model, (!effort.is_empty()).then_some(effort.as_str()), sandbox,
            ) {
                return Err(FedError::BadRequest(error));
            }
        }
        if sandbox != old_sandbox && !allowed_permissions.iter().any(|p| p == sandbox) {
            return Err(FedError::BadRequest(format!("Permission '{sandbox}' is not allowed for '{worker}'")));
        }

        let renamed = name != old_name;
        if renamed || changes_config {
            let active: i64 = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM turns WHERE site_id = $1 AND conversation_address = $2
                         AND status IN ('queued','claimed','running','reconciling'))
                    OR EXISTS(SELECT 1 FROM thread_wakes WHERE site_id = $1 AND target_address = $2
                         AND status IN ('held','waiting','admitted'))
                    OR EXISTS(SELECT 1 FROM thread_agent_reservations WHERE site_id = $1 AND requester_address = $2
                         AND status IN ('reserved','pending_approval','provisioning'))",
            ).bind(self.site_id()).bind(&old_address).fetch_one(&mut *tx).await?;
            if active != 0 {
                return Err(FedError::conflict("Wait for the agent's outstanding work before changing its configuration"));
            }
        }
        let mut address = old_address.clone();
        let now = now_iso();
        if renamed {
            if tref.home_site != self.site_id() {
                return Err(FedError::conflict("Account names can be changed at the thread home when the agent is local"));
            }
            self.ensure_local_name_unique_tx(&mut tx, &name, Some(&old_address)).await?;
            let agent_id: String = row.get("agent_id");
            address = Address::with_id(&name, &Uuid::parse_str(&agent_id)
                .map_err(|_| FedError::BadRequest("Invalid agent account ID".into()))?, self.site_id())?.as_canonical();
            // Change mutable references while preserving signed revisions, posts,
            // completed work and all immutable account and membership IDs.
            let membership = sqlx::query(
                "SELECT * FROM thread_memberships WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                 AND member_site = $1 AND member_account_id = $4 AND active = 1",
            ).bind(self.site_id()).bind(&tref.home_site).bind(&tref.thread_id).bind(&agent_id)
                .fetch_optional(&mut *tx).await?
                .ok_or_else(|| FedError::conflict("Agent must be an active member to rename it"))?;
            let mid: String = membership.get("membership_id");
            sqlx::query("UPDATE thread_memberships SET member_address = $3, updated_at = $4 WHERE site_id = $1 AND membership_id = $2")
                .bind(self.site_id()).bind(&mid).bind(&address).bind(&now).execute(&mut *tx).await?;
            for statement in [
                "UPDATE threads SET summary_agent = $3 WHERE site_id = $1 AND summary_agent = $2",
                "UPDATE agent_policies SET agent_address = $3 WHERE site_id = $1 AND agent_address = $2",
                "UPDATE resource_shares SET resource_address = $3 WHERE site_id = $1 AND resource_address = $2",
                "UPDATE resource_shares SET grantor_address = $3 WHERE site_id = $1 AND grantor_address = $2",
                "UPDATE resource_shares SET grantee_address = $3 WHERE site_id = $1 AND grantee_address = $2",
                "UPDATE cronjobs SET agent_address = $3 WHERE site_id = $1 AND agent_address = $2",
            ] {
                sqlx::query(statement).bind(self.site_id()).bind(&old_address).bind(&address).execute(&mut *tx).await?;
            }
            // A renamed agent is rediscovered through its active membership and
            // its old resource entry is removed locally.
            self.unpublish_site_resources_tx(&mut *tx, &old_address).await?;
            let meta = self.build_thread_meta_effect_value_tx(&mut *tx, &tref).await?;
            self.append_home_revision_tx(&mut *tx, &tref, vec![
                RevisionEffect { collection: "memberships".into(), key: mid.clone(), value: json!({
                    "membership_id": mid, "member_address": address, "member_site": self.site_id(),
                    "member_account_id": agent_id, "member_kind": "agent",
                    "role": membership.get::<String, _>("role"),
                    "trigger_policy": membership.get::<String, _>("trigger_policy"),
                    "active": true, "admitted_revision": membership.get::<i64, _>("admitted_revision"),
                    "revoked_revision": null, "created_at": membership.get::<String, _>("created_at"),
                    "updated_at": now,
                }) },
                RevisionEffect { collection: "thread".into(), key: "meta".into(), value: meta },
            ], &[]).await?;
        }
        sqlx::query(
            "UPDATE agents SET address = $3, name = $4, display_name = $5, model = $6,
              reasoning_effort = $7, sandbox_mode = $8, updated_at = $9,
              permission_policy_version = permission_policy_version + $10,
              permission_updated_at = CASE WHEN $10 != 0 THEN $11 ELSE permission_updated_at END
             WHERE site_id = $1 AND address = $2",
        ).bind(self.site_id()).bind(&old_address).bind(&address).bind(&name).bind(&display_name)
            .bind(model).bind(&effort).bind(sandbox).bind(&now).bind(i64::from(changes_config))
            .bind(dt_to_ms(Utc::now())).execute(&mut *tx).await?;
        tx.commit().await?;
        if renamed {
            self.notify_outbox();
        }
        self.publish_studio_event_with_audience(
            "agent_updated", Some(&tref.thread_id), None,
            &json!({ "homeSite": tref.home_site, "address": address }),
            crate::federation::studio_replay::EventAudience::Thread(tref.clone()),
        );
        self.studio_agent_identity(actor, &address).await
    }

    pub async fn archive_or_delete_agent(
        &self,
        actor: &Actor,
        raw_addr: &str,
        archive: bool,
        retire: bool,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human administrators may archive or delete agents".into(),
            ));
        }
        let now = now_iso();
        let now_ms = dt_to_ms(Utc::now());
        let mut tx = self.db.begin_write().await?;
        let mut pending = PostCommitEffects::default();
        let arow_opt = sqlx::query(
            "SELECT address, agent_id, home_site, thread_id, creator_address, archived, retired
             FROM agents WHERE site_id = $1 AND lower(address) = lower($2)",
        )
        .bind(self.site_id())
        .bind(raw_addr)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(arow) = arow_opt else {
            let res_row = sqlx::query(
                "SELECT id, address, home_site, thread_id, requester_address, status
                 FROM thread_agent_reservations
                 WHERE site_id = $1 AND lower(address) = lower($2)
                   AND status IN ('reserved', 'pending_approval')",
            )
            .bind(self.site_id())
            .bind(raw_addr)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Agent '{raw_addr}' not found")))?;
            let res_id: String = res_row.try_get("id")?;
            let canon_addr: String = res_row.try_get("address")?;
            let tref = ThreadRef {
                home_site: res_row.try_get("home_site")?,
                thread_id: res_row.try_get("thread_id")?,
            };
            let creator_addr: String = res_row.try_get("requester_address")?;
            let is_site_admin = self.is_site_admin_tx(&mut *tx, actor).await.unwrap_or(false);
            let is_creator = !creator_addr.is_empty()
                && (creator_addr.eq_ignore_ascii_case(&actor.address.as_canonical())
                    || Address::from_str(&creator_addr)
                        .ok()
                        .is_some_and(|c| c.same_account_id(&actor.address)));
            let is_thread_admin = self
                .get_actor_thread_role_tx(&mut *tx, &tref, actor)
                .await?
                .is_some_and(|(_, r)| r.can_admin());
            if !is_site_admin && !is_creator && !is_thread_admin {
                return Err(FedError::Forbidden(
                    "Admin or agent creator authority required".into(),
                ));
            }
            if !retire {
                return Err(FedError::conflict(
                    "Cannot archive or restore an unmaterialized agent reservation; delete it instead",
                ));
            }
            sqlx::query(
                "UPDATE thread_agent_reservations
                 SET status = 'cancelled', decision_note = 'Deleted before materialization',
                     decided_by = $5, decided_at = $6, updated_at = $6
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND id = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&res_id)
            .bind(actor.address.as_canonical())
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            for row in super::post_commit::hold_change!(
                "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND reservation_id = $4 AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&res_id)
            .bind(now_ms)
            .fetch_all(&mut *tx)
            .await?
            {
                pending.hold(&row)?;
            }
            sqlx::query(
                "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND reservation_id = $4 AND status IN ('held', 'waiting')",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&res_id)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE thread_runs SET status = 'cancelled', summary = 'Reservation deleted', finished_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND wake_id IN (
                       SELECT wake_id FROM thread_wakes
                       WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND reservation_id = $4
                   ) AND status IN ('held', 'waiting')",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(&res_id)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            if let Some(eff) = self.build_reservation_effect_tx(&mut *tx, &tref, &res_id).await? {
                self.append_home_revision_tx(&mut *tx, &tref, vec![eff], &[]).await?;
            }
            pending.commit(self, tx).await?;
            self.notify_outbox();
            return Ok(json!({
                "address": canon_addr,
                "status": "cancelled",
                "deleted": true,
            }));
        };

        let canon_addr: String = arow.try_get("address")?;
        let agent_id_s: String = arow.try_get("agent_id")?;
        let home_site: String = arow.try_get("home_site")?;
        let thread_id: String = arow.try_get("thread_id")?;
        let creator_addr: String = arow.try_get("creator_address")?;
        let cur_retired: i64 = arow.try_get("retired")?;
        let tref = ThreadRef { home_site, thread_id };

        let is_site_admin = self.is_site_admin_tx(&mut *tx, actor).await.unwrap_or(false);
        let is_creator = !creator_addr.is_empty()
            && (creator_addr.eq_ignore_ascii_case(&actor.address.as_canonical())
                || Address::from_str(&creator_addr)
                    .ok()
                    .is_some_and(|c| c.same_account_id(&actor.address)));
        let is_thread_admin = self
            .get_actor_thread_role_tx(&mut *tx, &tref, actor)
            .await?
            .is_some_and(|(_, r)| r.can_admin());
        if !is_site_admin && !is_creator && !is_thread_admin {
            return Err(FedError::Forbidden(
                "Admin or agent creator authority required".into(),
            ));
        }

        // Retired agent IDs can NEVER be restored (Finding 2).
        if !archive && !retire && cur_retired != 0 {
            return Err(FedError::conflict(
                "Cannot restore a permanently retired/deleted agent ID",
            ));
        }

        if !archive && !retire {
            let membership: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM thread_memberships WHERE site_id = $1
                 AND home_site = $2 AND thread_id = $3 AND member_site = $1 AND member_account_id = $4 AND active = 1)",
            ).bind(self.site_id()).bind(&tref.home_site).bind(&tref.thread_id).bind(&agent_id_s)
                .fetch_one(&mut *tx).await?;
            if !membership {
                return Err(FedError::conflict("Agent no longer has an active thread membership"));
            }
        }

        let new_archived = if archive || retire { 1 } else { 0 };
        let new_retired = if retire || cur_retired != 0 { 1 } else { 0 };
        sqlx::query(
            "UPDATE agents SET archived = $3, retired = $4,
                 archived_at = CASE WHEN $3 = 1 THEN COALESCE(archived_at, $5) ELSE NULL END,
                 archived_by = CASE WHEN $3 = 1 THEN COALESCE(archived_by, $6) ELSE NULL END,
                 updated_at = $5
             WHERE site_id = $1 AND address = $2",
        )
        .bind(self.site_id())
        .bind(&canon_addr)
        .bind(new_archived)
        .bind(new_retired)
        .bind(&now)
        .bind(actor.address.as_canonical())
        .execute(&mut *tx)
        .await?;

        if archive || retire {
            sqlx::query(
                "UPDATE thread_wakes SET status = 'cancelled', updated_at = $3
                 WHERE site_id = $1 AND lower(target_address) = lower($2)
                   AND status IN ('held', 'waiting', 'admitted')",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .bind(now_ms)
            .execute(&mut *tx)
            .await?;
            for row in super::post_commit::hold_change!(
                "UPDATE execution_holds SET status = 'invalidated', decided_at = $3
                 WHERE site_id = $1 AND lower(target_address) = lower($2) AND status = 'pending'",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .bind(now_ms)
            .fetch_all(&mut *tx)
            .await?
            {
                pending.hold(&row)?;
            }
            sqlx::query(
                "UPDATE turns SET cancel_requested_at = COALESCE(cancel_requested_at, $3),
                     cancel_reason = $4,
                     status = CASE WHEN status IN ('queued', 'reconciling') THEN 'cancelled' ELSE status END,
                     finished_at = CASE WHEN status IN ('queued', 'reconciling') THEN $3 ELSE finished_at END,
                     updated_at = $3
                 WHERE site_id = $1 AND lower(conversation_address) = lower($2)
                   AND status IN ('queued', 'claimed', 'running', 'reconciling')",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .bind(now_ms)
            .bind(if retire { "Agent deleted" } else { "Agent archived" })
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "UPDATE threads SET summary_agent = NULL, updated_at = $3
                 WHERE site_id = $1 AND lower(COALESCE(summary_agent, '')) = lower($2)",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .bind(&now)
            .execute(&mut *tx)
            .await?;
            // Invalidate active attempt tokens immediately so archived/retired agents cannot use bridge routes.
            sqlx::query(
                "UPDATE turn_attempts SET agent_token_hash = NULL
                 WHERE site_id = $1 AND turn_id IN (
                     SELECT id FROM turns WHERE site_id = $1 AND lower(conversation_address) = lower($2)
                 )",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .execute(&mut *tx)
            .await?;
        }
        if archive && !retire && arow.get::<i64, _>("archived") == 0 && tref.home_site == self.site_id() {
            let run_ids: Vec<String> = sqlx::query_scalar(
                "UPDATE thread_runs SET status = 'cancelled', summary = 'Agent archived', finished_at = $3
                 WHERE site_id = $1 AND lower(agent) = lower($2)
                   AND status IN ('held', 'waiting', 'running', 'reconciling') RETURNING run_id",
            ).bind(self.site_id()).bind(&canon_addr).bind(&now).fetch_all(&mut *tx).await?;
            let spawn_ids: Vec<String> = sqlx::query_scalar(
                "UPDATE thread_agent_reservations SET status = 'cancelled', decision_note = 'Requester archived',
                   decided_at = $3, updated_at = $3
                 WHERE site_id = $1 AND lower(requester_address) = lower($2)
                   AND status IN ('reserved', 'pending_approval', 'provisioning') RETURNING id",
            ).bind(self.site_id()).bind(&canon_addr).bind(&now).fetch_all(&mut *tx).await?;
            let mut effects = Vec::new();
            for id in run_ids {
                if let Some(effect) = self.build_run_effect_tx(&mut *tx, &tref, &id).await? {
                    effects.push(effect);
                }
            }
            for id in spawn_ids {
                if let Some(effect) = self.build_reservation_effect_tx(&mut *tx, &tref, &id).await? {
                    effects.push(effect);
                }
            }
            effects.push(RevisionEffect {
                collection: "thread".into(), key: "meta".into(),
                value: self.build_thread_meta_effect_value_tx(&mut *tx, &tref).await?,
            });
            self.append_home_revision_tx(&mut *tx, &tref, effects, &[]).await?;
        }
        if retire {
            // Remove standing resource grants for retired agent (Finding 2).
            sqlx::query(
                "DELETE FROM resource_shares
                 WHERE site_id = $1 AND (
                     lower(resource_address) = lower($2)
                     OR lower(grantor_address) = lower($2)
                     OR lower(grantee_address) = lower($2)
                 )",
            )
            .bind(self.site_id())
            .bind(&canon_addr)
            .execute(&mut *tx)
            .await?;
            // Revoke active memberships (appending home revision if hosted here).
            let mrows = sqlx::query(
                "SELECT membership_id, home_site, thread_id FROM thread_memberships
                 WHERE site_id = $1 AND member_site = $1 AND member_account_id = $2 AND active = 1",
            )
            .bind(self.site_id())
            .bind(&agent_id_s)
            .fetch_all(&mut *tx)
            .await?;
            for mr in mrows {
                let mid_s: String = mr.get(0);
                let mtref = ThreadRef {
                    home_site: mr.get(1),
                    thread_id: mr.get(2),
                };
                if mtref.home_site == self.site_id()
                    && let Ok(mid_uuid) = Uuid::parse_str(&mid_s)
                {
                    self.remove_membership_home_tx(&mut *tx, &mut pending, &mtref, mid_uuid, &actor.address).await?;
                } else {
                    let now_ms = dt_to_ms(Utc::now());
                    sqlx::query(
                        "UPDATE thread_memberships SET active = 0, updated_at = $5
                         WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND membership_id = $4",
                    )
                    .bind(self.site_id())
                    .bind(&mtref.home_site)
                    .bind(&mtref.thread_id)
                    .bind(&mid_s)
                    .bind(&now)
                    .execute(&mut *tx)
                    .await?;
                    let _ = self
                        .retire_membership_work_tx(&mut *tx, &mut pending, &mtref, &mid_s, &now, now_ms)
                        .await?;
                }
            }
        }
        pending.commit(self, tx).await?;
        self.notify_outbox();
        self.publish_studio_event_with_audience(
            "agent_updated", Some(&tref.thread_id), None,
            &json!({ "homeSite": tref.home_site, "address": canon_addr }),
            crate::federation::studio_replay::EventAudience::Thread(tref.clone()),
        );
        if new_retired == 0 {
            self.studio_agent_identity(actor, &canon_addr).await
        } else {
            Ok(json!({ "ok": true, "address": canon_addr, "archived": true, "retired": true }))
        }
    }

    // -----------------------------------------------------------------------
    // Projects & Wikis (with viewer/role authorization — Finding 3)
    // -----------------------------------------------------------------------

    pub async fn get_project(&self, actor: &Actor, project_id: &str) -> FedResult<Value> {
        let perm = self.get_project_permission_pool(project_id, actor).await?;
        if perm.is_none() {
            return Err(FedError::Forbidden("Not authorized to view this project".into()));
        }
        let r = sqlx::query(
            "SELECT id, name, description, icon, color, status, creator, created_at
             FROM projects WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound("Project not found".into()))?;
        let members = self.list_project_members_unchecked(project_id).await?;
        Ok(json!({
            "id": r.get::<String, _>(0),
            "name": r.get::<String, _>(1),
            "description": r.get::<String, _>(2),
            "icon": r.get::<Option<String>, _>(3),
            "color": r.get::<Option<String>, _>(4),
            "status": r.get::<String, _>(5),
            "creator": r.get::<String, _>(6),
            "createdAt": r.get::<String, _>(7),
            "members": members,
        }))
    }

    pub async fn update_project(
        &self,
        actor: &Actor,
        project_id: &str,
        req: UpdateProjectReq,
    ) -> FedResult<Value> {
        let mut tx = self.db.begin_write().await?;
        let perm = self.get_project_permission_tx(&mut *tx, project_id, actor).await?;
        if !perm.is_some_and(|r| r.can_admin()) {
            return Err(FedError::Forbidden("Project admin permission required".into()));
        }
        sqlx::query(
            "UPDATE projects SET
                name = COALESCE($3, name),
                description = COALESCE($4, description),
                icon = COALESCE($5, icon),
                color = CASE WHEN $9 THEN $6 ELSE color END,
                status = COALESCE($7, status),
                updated_at = $8
             WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .bind(req.name.as_deref())
        .bind(req.description.as_deref())
        .bind(req.icon.as_deref())
        .bind(req.color.as_ref().and_then(|color| color.as_deref()))
        .bind(req.status.as_deref())
        .bind(dt_to_ms(Utc::now()))
        .bind(req.color.is_some())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.get_project(actor, project_id).await
    }

    async fn list_project_members_unchecked(&self, project_id: &str) -> FedResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT address, permission, added_at FROM project_members WHERE project_id = $1 ORDER BY added_at ASC",
        )
        .bind(project_id)
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "address": r.get::<String, _>(0),
                    "permission": r.get::<String, _>(1),
                    "addedAt": r.get::<String, _>(2),
                })
            })
            .collect())
    }

    pub async fn list_project_members(
        &self,
        actor: &Actor,
        project_id: &str,
    ) -> FedResult<Vec<Value>> {
        if self.get_project_permission_pool(project_id, actor).await?.is_none() {
            return Err(FedError::Forbidden("Not authorized to view project members".into()));
        }
        self.list_project_members_unchecked(project_id).await
    }

    pub async fn upsert_project_member(
        &self,
        actor: &Actor,
        project_id: &str,
        req: UpsertMemberReq,
    ) -> FedResult<Value> {
        let mut tx = self.db.begin_write().await?;
        let perm = self.get_project_permission_tx(&mut *tx, project_id, actor).await?;
        if !perm.is_some_and(|r| r.can_admin()) {
            return Err(FedError::Forbidden("Project admin permission required".into()));
        }
        let creator: String = sqlx::query_scalar(
            "SELECT creator FROM projects WHERE site_id = $1 AND id = $2",
        )
        .bind(self.site_id())
        .bind(project_id)
        .fetch_one(&mut *tx)
        .await?;
        let member = Self::write_project_member_tx(&mut tx, project_id, &creator, &req).await?;
        tx.commit().await?;
        Ok(member)
    }

    pub(super) async fn write_project_member_tx(
        tx: &mut sqlx::SqliteConnection,
        project_id: &str,
        creator: &str,
        req: &UpsertMemberReq,
    ) -> FedResult<Value> {
        if !matches!(req.permission.as_str(), "read" | "talk" | "admin") {
            return Err(FedError::BadRequest(
                "permission must be 'read', 'talk', or 'admin'".into(),
            ));
        }
        let target_addr = Address::from_str(req.address.trim())
            .map_err(|e| FedError::BadRequest(format!("Invalid member address: {e}")))?;
        if creator.eq_ignore_ascii_case(&target_addr.as_canonical()) && req.permission != "admin" {
            return Err(FedError::Forbidden("Cannot demote project creator".into()));
        }
        let now = now_iso();
        sqlx::query(
            "INSERT INTO project_members (project_id, address, permission, added_at)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (project_id, address) DO UPDATE SET permission = excluded.permission",
        )
        .bind(project_id)
        .bind(target_addr.as_canonical())
        .bind(&req.permission)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        Ok(json!({ "projectId": project_id, "address": target_addr.as_canonical(), "permission": req.permission }))
    }

    pub async fn list_project_wiki(
        &self,
        actor: &Actor,
        project_id: Option<&str>,
    ) -> FedResult<Vec<Value>> {
        let rows = if let Some(pid) = project_id {
            if self.get_project_permission_pool(pid, actor).await?.is_none() {
                return Err(FedError::Forbidden(
                    "Not authorized to view this project's wiki".into(),
                ));
            }
            sqlx::query(
                "SELECT w.project_id, w.slug, w.group_name, w.title, w.body, w.updated_at, w.updated_by
                 FROM project_wiki w
                 JOIN projects p ON p.id = w.project_id
                 WHERE p.site_id = $1 AND w.project_id = $2
                 ORDER BY w.group_name, w.title",
            )
            .bind(self.site_id())
            .bind(pid)
            .fetch_all(self.db.pool())
            .await?
        } else {
            let is_admin = self.is_site_admin_async(actor).await.unwrap_or(false);
            let me = actor.address.as_canonical();
            if is_admin && actor.is_human {
                sqlx::query(
                    "SELECT w.project_id, w.slug, w.group_name, w.title, w.body, w.updated_at, w.updated_by
                     FROM project_wiki w JOIN projects p ON p.id = w.project_id
                     WHERE p.site_id = $1 ORDER BY w.project_id, w.group_name, w.title",
                )
                .bind(self.site_id())
                .fetch_all(self.db.pool())
                .await?
            } else {
                sqlx::query(
                    "SELECT DISTINCT w.project_id, w.slug, w.group_name, w.title, w.body, w.updated_at, w.updated_by
                     FROM project_wiki w
                     JOIN projects p ON p.id = w.project_id
                     LEFT JOIN project_members pm ON pm.project_id = p.id
                     WHERE p.site_id = $1
                       AND (lower(p.creator) = lower($2) OR lower(pm.address) = lower($2))
                     ORDER BY w.project_id, w.group_name, w.title",
                )
                .bind(self.site_id())
                .bind(&me)
                .fetch_all(self.db.pool())
                .await?
            }
        };
        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "projectId": r.get::<String, _>(0),
                    "slug": r.get::<String, _>(1),
                    "groupName": r.get::<String, _>(2),
                    "title": r.get::<String, _>(3),
                    "body": r.get::<String, _>(4),
                    "updatedAt": r.get::<String, _>(5),
                    "updatedBy": r.get::<String, _>(6),
                })
            })
            .collect())
    }

    pub async fn upsert_wiki_page(
        &self,
        actor: &Actor,
        project_id: &str,
        slug: &str,
        req: UpsertWikiPageReq,
    ) -> FedResult<Value> {
        let mut tx = self.db.begin_write().await?;
        let perm = self.get_project_permission_tx(&mut *tx, project_id, actor).await?;
        if !perm.is_some_and(|r| r.can_talk()) {
            return Err(FedError::Forbidden(
                "Project talk or admin permission required to edit wiki".into(),
            ));
        }
        let now = now_iso();
        let group = req.group_name.as_deref().unwrap_or("General");
        sqlx::query(
            "INSERT INTO project_wiki (project_id, slug, group_name, title, body, updated_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (project_id, slug) DO UPDATE SET
                group_name = excluded.group_name, title = excluded.title, body = excluded.body,
                updated_at = excluded.updated_at, updated_by = excluded.updated_by",
        )
        .bind(project_id)
        .bind(slug)
        .bind(group)
        .bind(&req.title)
        .bind(&req.body)
        .bind(&now)
        .bind(actor.address.as_canonical())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({
            "projectId": project_id,
            "slug": slug,
            "groupName": group,
            "group": group,
            "title": req.title,
            "body": req.body,
            "updatedAt": now,
            "updatedBy": actor.address.as_canonical(),
        }))
    }

    // -----------------------------------------------------------------------
    // Personal Preferences, Activity Dashboard & Read Receipts
    // -----------------------------------------------------------------------

    pub async fn update_preferences(&self, actor: &Actor, req: UpdatePreferencesReq) -> FedResult<Value> {
        let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
        let mut tx = self.db.begin_write().await?;
        let existing = sqlx::query(
            "SELECT theme, locale, editor_word_wrap, compare_side_by_side
             FROM user_preferences
             WHERE site_id = $1 AND LOWER(user_address) = $2",
        )
        .bind(self.site_id())
        .bind(&viewer_lc)
        .fetch_optional(&mut *tx)
        .await?;
        let (cur_theme, cur_locale, cur_wrap, cur_sbs) = match existing {
            Some(r) => (
                r.get::<String, _>(0),
                r.get::<String, _>(1),
                r.get::<i64, _>(2) != 0,
                r.get::<i64, _>(3) != 0,
            ),
            None => ("auto".to_owned(), "auto".to_owned(), false, true),
        };
        let theme = req.theme.as_deref().unwrap_or(&cur_theme);
        let locale = req.locale.as_deref().unwrap_or(&cur_locale);
        let wrap = if req.editor_word_wrap.unwrap_or(cur_wrap) { 1 } else { 0 };
        let sbs = if req.compare_side_by_side.unwrap_or(cur_sbs) { 1 } else { 0 };
        sqlx::query(
            "INSERT INTO user_preferences (site_id, user_address, theme, locale, editor_word_wrap, compare_side_by_side, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (site_id, user_address) DO UPDATE SET
                theme = excluded.theme, locale = excluded.locale,
                editor_word_wrap = excluded.editor_word_wrap,
                compare_side_by_side = excluded.compare_side_by_side,
                updated_at = excluded.updated_at",
        )
        .bind(self.site_id())
        .bind(&viewer_lc)
        .bind(theme)
        .bind(locale)
        .bind(wrap)
        .bind(sbs)
        .bind(dt_to_ms(Utc::now()))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(json!({
            "theme": theme,
            "locale": locale,
            "editorWordWrap": wrap != 0,
            "compareSideBySide": sbs != 0,
        }))
    }

    pub async fn get_activity_dashboard(&self, actor: &Actor) -> FedResult<Value> {
        let threads = self.list_studio_threads(actor).await?;
        let holds = self.list_execution_holds(actor, Some("pending")).await?;
        let invitations = self.list_invitations_for_actor(actor).await?;
        Ok(json!({
            "threads": threads,
            "pendingInvitations": invitations.into_iter().filter(|i| i.get("status").and_then(Value::as_str) == Some("pending")).collect::<Vec<_>>(),
            "executionHolds": holds,
        }))
    }

    pub async fn list_approval_history(&self, actor: &Actor) -> FedResult<Vec<Value>> {
        let rows = sqlx::query(
            "SELECT id, hold_id, home_site, thread_id, resource_address, requester_address,
                    approver_address, decision, policy_applied, reason, created_at, grant_expires_at
             FROM approval_history
             WHERE site_id = $1 AND approver_address = $2
             ORDER BY created_at DESC LIMIT 100",
        )
        .bind(self.site_id())
        .bind(actor.address.as_canonical())
        .fetch_all(self.db.pool())
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| {
                json!({
                    "id": r.get::<String, _>(0),
                    "holdId": r.get::<String, _>(1),
                    "homeSite": r.get::<Option<String>, _>(2),
                    "threadId": r.get::<Option<String>, _>(3),
                    "resourceAddress": r.get::<String, _>(4),
                    "requesterAddress": r.get::<String, _>(5),
                    "approverAddress": r.get::<String, _>(6),
                    "decision": r.get::<String, _>(7),
                    "policyApplied": r.get::<Option<String>, _>(8),
                    "expiresAt": r.get::<Option<String>, _>(11),
                    "reason": r.get::<Option<String>, _>(9),
                    "createdAt": r.get::<String, _>(10),
                })
            })
            .collect())
    }

    pub async fn upsert_thread_draft(
        &self,
        actor: &Actor,
        id: Option<&str>,
        req: UpsertDraftReq,
    ) -> FedResult<Value> {
        let did = id
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("dr-{}", new_uuid_v4().simple()));
        let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
        let now = now_iso();
        let mut tx = self.db.begin_write().await?;
        // BEGIN IMMEDIATE serializes the comparison and write, including first saves.
        let current: Option<(String, i64)> = sqlx::query_as(
            "SELECT id, version FROM user_thread_drafts
             WHERE site_id = $1 AND lower(viewer_address) = $2 AND archived = 0",
        )
        .bind(self.site_id())
        .bind(&viewer_lc)
        .fetch_optional(&mut *tx)
        .await?;
        let version = match (current, id, req.version) {
            (None, None, None) => 1,
            (Some((active, version)), Some(expected), Some(v))
                if active == expected && version == v => version + 1,
            _ => return Err(FedError::conflict("Draft changed in another editor")),
        };
        let attachments = self
            .validate_and_resolve_attachments_tx(
                &mut tx,
                &ThreadRef { home_site: self.site_id().to_owned(), thread_id: String::new() },
                &actor.address,
                &[],
                &req.attachments,
            )
            .await?;
        let repos_json = to_json(&req.repositories)?;
        let saved = sqlx::query(
            "INSERT INTO user_thread_drafts (id, site_id, viewer_address, title, prompt, project_id, summary_agent, updated_at, spawn_agent_json, repositories_json, attachments_json, version)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             ON CONFLICT (id) DO UPDATE SET
                version = excluded.version, title = excluded.title, prompt = excluded.prompt,
                project_id = excluded.project_id, summary_agent = excluded.summary_agent,
                updated_at = excluded.updated_at, spawn_agent_json = excluded.spawn_agent_json,
                repositories_json = excluded.repositories_json, attachments_json = excluded.attachments_json
             WHERE user_thread_drafts.site_id = excluded.site_id
               AND LOWER(user_thread_drafts.viewer_address) = LOWER(excluded.viewer_address)
               AND user_thread_drafts.archived = 0 AND user_thread_drafts.version = excluded.version - 1",
        )
        .bind(&did)
        .bind(self.site_id())
        .bind(&viewer_lc)
        .bind(&req.title)
        .bind(&req.prompt)
        .bind(req.project_id.as_deref())
        .bind(req.summary_agent.as_deref())
        .bind(&now)
        .bind(req.spawn_agent.as_ref().map(to_json).transpose()?)
        .bind(&repos_json)
        .bind(to_json(&attachments)?)
        .bind(version)
        .execute(&mut *tx)
        .await?;
        if saved.rows_affected() != 1 {
            return Err(FedError::conflict("Draft changed in another editor"));
        }
        tx.commit().await?;
        Ok(json!({
            "id": did,
            "version": version,
            "title": req.title,
            "prompt": req.prompt,
            "projectId": req.project_id,
            "summaryAgent": req.summary_agent,
            "repositories": req.repositories,
            "attachments": attachments,
            "spawnAgent": req.spawn_agent,
            "updatedAt": now,
        }))
    }

    // -----------------------------------------------------------------------
    // Agent Bridge Helpers (`worker-spec.md` §4.4)
    // -----------------------------------------------------------------------

    /// Non-blocking thread-scoped operational snapshot of runs and agent reservations.
    pub async fn get_agent_thread_status(&self, tref: &ThreadRef) -> FedResult<Value> {
        let active_runs = sqlx::query(
            "SELECT run_id, wake_id, agent, executing_site, triggered_by_seq, status,
                    produced_post_seq, summary, started_at, finished_at
             FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('held', 'waiting', 'queued', 'claimed', 'running', 'reconciling')
             ORDER BY started_at DESC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let recent_terminal_runs = sqlx::query(
            "SELECT run_id, wake_id, agent, executing_site, triggered_by_seq, status,
                    produced_post_seq, summary, started_at, finished_at
             FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status NOT IN ('held', 'waiting', 'queued', 'claimed', 'running', 'reconciling')
             ORDER BY COALESCE(finished_at, started_at) DESC
             LIMIT 20",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let mut runs = Vec::with_capacity(active_runs.len() + recent_terminal_runs.len());
        for r in active_runs.into_iter().chain(recent_terminal_runs.into_iter()) {
            let agent: String = r.get(2);
            let handle = Address::from_str(&agent)
                .map(|a| format!("@{}", a.as_canonical()))
                .unwrap_or_else(|_| format!("@{agent}"));
            runs.push(json!({
                "runId": r.get::<String, _>(0),
                "wakeId": r.get::<Option<String>, _>(1),
                "agent": agent,
                "handle": handle,
                "executingSite": r.get::<String, _>(3),
                "triggeredBySeq": r.get::<Option<i64>, _>(4),
                "status": r.get::<String, _>(5),
                "producedPostSeq": r.get::<Option<i64>, _>(6),
                "summary": r.get::<String, _>(7),
                "startedAt": r.get::<String, _>(8),
                "finishedAt": r.get::<Option<String>, _>(9),
            }));
        }

        let active_res = sqlx::query(
            "SELECT id, address, name, worker_address, target_site, harness, model,
                    reasoning_effort, sandbox_mode, status, decision_note
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('reserved', 'pending_approval', 'provisioning')
             ORDER BY created_at DESC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let recent_res = sqlx::query(
            "SELECT id, address, name, worker_address, target_site, harness, model,
                    reasoning_effort, sandbox_mode, status, decision_note
             FROM thread_agent_reservations
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
               AND status IN ('rejected', 'cancelled', 'failed')
             ORDER BY updated_at DESC
             LIMIT 10",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let mut reservations = Vec::with_capacity(active_res.len() + recent_res.len());
        for rr in active_res.into_iter().chain(recent_res.into_iter()) {
            let addr: String = rr.get(1);
            reservations.push(json!({
                "id": rr.get::<String, _>(0),
                "handle": format!("@{addr}"),
                "address": addr,
                "name": rr.get::<String, _>(2),
                "workerAddress": rr.get::<String, _>(3),
                "site": rr.get::<String, _>(4),
                "harness": rr.get::<String, _>(5),
                "model": rr.get::<String, _>(6),
                "reasoningEffort": rr.get::<Option<String>, _>(7),
                "sandboxMode": rr.get::<String, _>(8),
                "status": rr.get::<String, _>(9),
                "decisionNote": rr.get::<Option<String>, _>(10),
            }));
        }

        Ok(json!({
            "homeSite": tref.home_site,
            "threadId": tref.thread_id,
            "runs": runs,
            "reservations": reservations,
        }))
    }

    pub async fn get_agent_thread_view(
        &self,
        tref: &ThreadRef,
        before: Option<i64>,
        limit: i64,
        include_folded: bool,
    ) -> FedResult<Value> {
        let trow = sqlx::query(
            "SELECT local_id, iid, title, status, current_seq, current_revision,
                    summary, summary_revision, summary_post_seq
             FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_optional(self.db.pool())
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Thread {tref} not found")))?;

        let mrows = sqlx::query(
            "SELECT member_address, member_kind, role, trigger_policy
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1
             ORDER BY created_at ASC",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;

        let raw_members: Vec<(String, String, String, String)> = mrows
            .into_iter()
            .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
            .collect();
        // Precompute O(M) roster name and (site, name) counts instead of O(M^2) scans (R19).
        let mut name_counts: std::collections::HashMap<String, usize> =
            std::collections::HashMap::with_capacity(raw_members.len());
        let mut site_name_counts: std::collections::HashMap<(String, String), usize> =
            std::collections::HashMap::with_capacity(raw_members.len());
        for (addr_s, _, _, _) in &raw_members {
            if let Ok(p) = Address::from_str(addr_s) {
                let name_lc = p.short_name().to_ascii_lowercase();
                *name_counts.entry(name_lc.clone()).or_insert(0) += 1;
                *site_name_counts.entry((p.site.clone(), name_lc)).or_insert(0) += 1;
            }
        }
        let participants: Vec<Value> = raw_members
            .iter()
            .map(|(addr_s, kind, role, tpol)| {
                let parsed = Address::from_str(addr_s).ok();
                let handle = parsed
                    .as_ref()
                    .map(|p| {
                        let name_lc = p.short_name().to_ascii_lowercase();
                        let same_name = name_counts.get(&name_lc).copied().unwrap_or(0);
                        if same_name == 1 {
                            format!("@{}", p.short_name())
                        } else {
                            let same_site = site_name_counts
                                .get(&(p.site.clone(), name_lc))
                                .copied()
                                .unwrap_or(0);
                            if same_site == 1 {
                                format!("@{}@{}", p.short_name(), p.site)
                            } else {
                                format!("@{addr_s}")
                            }
                        }
                    })
                    .unwrap_or_else(|| format!("@{addr_s}"));
                json!({
                    "address": addr_s,
                    "kind": kind,
                    "role": role,
                    "triggerPolicy": tpol,
                    "mentionHandle": handle,
                })
            })
            .collect();

        let posts = self
            .list_thread_posts_internal(tref, before, limit, include_folded)
            .await?;

        Ok(json!({
            "homeSite": tref.home_site,
            "threadId": tref.thread_id,
            "iid": trow.try_get::<i64, _>("iid")?,
            "title": trow.try_get::<String, _>("title")?,
            "status": trow.try_get::<String, _>("status")?,
            "currentSeq": trow.try_get::<i64, _>("current_seq")?,
            "revision": trow.try_get::<i64, _>("current_revision")?,
            "summary": trow.try_get::<String, _>("summary")?,
            "summaryRevision": trow.try_get::<i64, _>("summary_revision")?,
            "summaryPostSeq": trow.try_get::<i64, _>("summary_post_seq")?,
            "participants": participants,
            "posts": posts,
        }))
    }

    pub async fn get_agent_post_view(
        &self,
        tref: &ThreadRef,
        seq: i64,
        chain: bool,
        replies: bool,
        include_folded: bool,
    ) -> FedResult<Value> {
        // Direct indexed lookup by (site_id, home_site, thread_id, seq) — no 50-post cap (Finding 20).
        let fetch_one_post = |target_seq: i64| async move {
            let r = sqlx::query(
                "SELECT seq, author, in_reply_to, body, mentions_json, attachments_json, silent, skipped_targets_json,
                        source_wake_id, hop_depth, is_agreement, reviewer, fused_into_seq,
                        fused_source_seqs_json, created_at
                 FROM thread_posts
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(target_seq)
            .fetch_optional(self.db.pool())
            .await?;
            Ok::<Option<crate::federation::studio_store::ThreadTimelineItemDto>, FedError>(
                match r {
                    Some(r) => Some(crate::federation::studio_store::ThreadTimelineItemDto {
                        seq: r.try_get("seq")?,
                        author: r.try_get("author")?,
                        in_reply_to: r.try_get("in_reply_to")?,
                        body: r.try_get("body")?,
                        mentions: serde_json::from_str(&r.try_get::<String, _>("mentions_json")?)
                            .unwrap_or_default(),
                        silent: r.try_get("silent")?,
                        skipped_targets: serde_json::from_str(&r.try_get::<String, _>("skipped_targets_json")?)
                            .unwrap_or_default(),
                        attachments: serde_json::from_str(&r.try_get::<String, _>("attachments_json")?)
                            .unwrap_or_default(),
                        source_wake_id: r.try_get("source_wake_id")?,
                        hop_depth: r.try_get::<i64, _>("hop_depth")? as u32,
                        is_agreement: r.try_get::<i64, _>("is_agreement")? != 0,
                        reviewer: r.try_get("reviewer")?,
                        fused_into_seq: r.try_get("fused_into_seq")?,
                        fused_source_seqs: serde_json::from_str(
                            &r.try_get::<String, _>("fused_source_seqs_json")?,
                        )
                        .unwrap_or_default(),
                        created_at: r.try_get("created_at")?,
                        edit_seq: 0,
                        edited_at: None,
                        original_body: None,
                        original_attachments: None,
                        edits: Vec::new(),
                        unread_for: Vec::new(),
                        unhandled_mention_for: Vec::new(),
                    }),
                    None => None,
                },
            )
        };

        let mut target = fetch_one_post(seq)
            .await?
            .ok_or_else(|| FedError::NotFound(format!("Post #{seq} not found")))?;
        self.attach_post_edits_to_dtos(tref, std::slice::from_mut(&mut target))
            .await?;

        // Fetch ancestor chain in a single WITH RECURSIVE CTE instead of N+1 queries (R19).
        let mut chain_posts = Vec::new();
        if chain && let Some(parent_seq) = target.in_reply_to {
            let crows = sqlx::query(
                "WITH RECURSIVE anc(seq, in_reply_to, depth) AS (
                    SELECT seq, in_reply_to, 1 FROM thread_posts
                    WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4
                    UNION ALL
                    SELECT p.seq, p.in_reply_to, a.depth + 1
                    FROM thread_posts p
                    JOIN anc a ON p.seq = a.in_reply_to
                    WHERE p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3 AND a.depth < 256
                 )
                 SELECT p.seq, p.author, p.in_reply_to, p.body, p.mentions_json, p.attachments_json, p.silent, p.skipped_targets_json,
                        p.source_wake_id, p.hop_depth, p.is_agreement, p.reviewer, p.fused_into_seq,
                        p.fused_source_seqs_json, p.created_at
                 FROM anc a
                 JOIN thread_posts p
                   ON p.site_id = $1 AND p.home_site = $2 AND p.thread_id = $3 AND p.seq = a.seq
                 ORDER BY a.depth DESC",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(parent_seq)
            .fetch_all(self.db.pool())
            .await?;
            for r in crows {
                chain_posts.push(crate::federation::studio_store::ThreadTimelineItemDto {
                    seq: r.try_get("seq")?,
                    author: r.try_get("author")?,
                    in_reply_to: r.try_get("in_reply_to")?,
                    body: r.try_get("body")?,
                    mentions: serde_json::from_str(&r.try_get::<String, _>("mentions_json")?)
                        .unwrap_or_default(),
                    silent: r.try_get("silent")?,
                    skipped_targets: serde_json::from_str(&r.try_get::<String, _>("skipped_targets_json")?)
                        .unwrap_or_default(),
                    attachments: serde_json::from_str(&r.try_get::<String, _>("attachments_json")?)
                        .unwrap_or_default(),
                    source_wake_id: r.try_get("source_wake_id")?,
                    hop_depth: r.try_get::<i64, _>("hop_depth")? as u32,
                    is_agreement: r.try_get::<i64, _>("is_agreement")? != 0,
                    reviewer: r.try_get("reviewer")?,
                    fused_into_seq: r.try_get("fused_into_seq")?,
                    fused_source_seqs: serde_json::from_str(
                        &r.try_get::<String, _>("fused_source_seqs_json")?,
                    )
                    .unwrap_or_default(),
                    created_at: r.try_get("created_at")?,
                    edit_seq: 0,
                    edited_at: None,
                    original_body: None,
                    original_attachments: None,
                    edits: Vec::new(),
                    unread_for: Vec::new(),
                    unhandled_mention_for: Vec::new(),
                });
            }
            self.attach_post_edits_to_dtos(tref, &mut chain_posts).await?;
        }

        // Paginate direct replies to avoid unbounded fan-out loads (R19).
        const MAX_DIRECT_REPLIES_PAGE: usize = 50;
        let mut has_more_replies = false;
        let direct_replies = if replies {
            let rrows = sqlx::query(
                "SELECT seq, author, in_reply_to, body, mentions_json, attachments_json, silent, skipped_targets_json,
                        source_wake_id, hop_depth, is_agreement, reviewer, fused_into_seq,
                        fused_source_seqs_json, created_at
                 FROM thread_posts
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3
                   AND in_reply_to = $4
                   AND ($5 = 1 OR fused_into_seq IS NULL)
                 ORDER BY seq ASC
                 LIMIT $6",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(seq)
            .bind(if include_folded { 1 } else { 0 })
            .bind((MAX_DIRECT_REPLIES_PAGE + 1) as i64)
            .fetch_all(self.db.pool())
            .await?;
            let mut out = Vec::with_capacity(rrows.len().min(MAX_DIRECT_REPLIES_PAGE));
            for (idx, r) in rrows.into_iter().enumerate() {
                if idx >= MAX_DIRECT_REPLIES_PAGE {
                    has_more_replies = true;
                    break;
                }
                out.push(crate::federation::studio_store::ThreadTimelineItemDto {
                    seq: r.try_get("seq")?,
                    author: r.try_get("author")?,
                    in_reply_to: r.try_get("in_reply_to")?,
                    body: r.try_get("body")?,
                    mentions: serde_json::from_str(&r.try_get::<String, _>("mentions_json")?)
                        .unwrap_or_default(),
                    silent: r.try_get("silent")?,
                    skipped_targets: serde_json::from_str(&r.try_get::<String, _>("skipped_targets_json")?)
                        .unwrap_or_default(),
                    attachments: serde_json::from_str(&r.try_get::<String, _>("attachments_json")?)
                        .unwrap_or_default(),
                    source_wake_id: r.try_get("source_wake_id")?,
                    hop_depth: r.try_get::<i64, _>("hop_depth")? as u32,
                    is_agreement: r.try_get::<i64, _>("is_agreement")? != 0,
                    reviewer: r.try_get("reviewer")?,
                    fused_into_seq: r.try_get("fused_into_seq")?,
                    fused_source_seqs: serde_json::from_str(
                        &r.try_get::<String, _>("fused_source_seqs_json")?,
                    )
                    .unwrap_or_default(),
                    created_at: r.try_get("created_at")?,
                    edit_seq: 0,
                    edited_at: None,
                    original_body: None,
                    original_attachments: None,
                    edits: Vec::new(),
                    unread_for: Vec::new(),
                    unhandled_mention_for: Vec::new(),
                });
            }
            self.attach_post_edits_to_dtos(tref, &mut out).await?;
            out
        } else {
            Vec::new()
        };

        Ok(json!({
            "post": target,
            "chain": chain_posts,
            "replies": direct_replies,
            "hasMoreReplies": has_more_replies,
        }))
    }

    /// Run control on a thread run (authorizes caller, funnels through home — Findings 2, 16, 27).
    pub async fn control_thread_run(
        &self,
        actor: &Actor,
        route_id: &str,
        run_id: &str,
        action: &str,
        post_seq: Option<u64>,
        reason: Option<&str>,
    ) -> FedResult<Value> {
        self.control_thread_run_with_outcome(actor, route_id, run_id, action, post_seq, reason, None)
            .await
    }

    pub async fn control_thread_run_with_outcome(
        &self,
        actor: &Actor,
        route_id: &str,
        run_id: &str,
        action: &str,
        post_seq: Option<u64>,
        reason: Option<&str>,
        outcome: Option<crate::federation::types::TurnOutcome>,
    ) -> FedResult<Value> {
        if !actor.is_human {
            return Err(FedError::Forbidden(
                "Only human participants may issue run controls".into(),
            ));
        }
        let (_local_id, tref) = self.resolve_thread_ref(route_id).await?;
        let mut tx = self.db.begin_write().await?;
        let Some((actor_mid, role)) = self.get_actor_thread_role_tx(&mut *tx, &tref, actor).await? else {
            return Err(FedError::Forbidden("Not a member of this thread".into()));
        };
        match action {
            "steer" | "cancel" if !role.can_talk() => {
                return Err(FedError::Forbidden("Talk role required for run control".into()));
            }
            "reconcile" if !role.can_admin() => {
                return Err(FedError::Forbidden("Admin role required to reconcile runs".into()));
            }
            "steer" | "cancel" | "reconcile" => {}
            _ => return Err(FedError::BadRequest(format!("Unknown action '{action}'"))),
        }

        let r = sqlx::query(
            "SELECT wake_id, turn_id, executing_site FROM thread_runs
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND run_id = $4",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| FedError::NotFound(format!("Run '{run_id}' not found")))?;

        let wake_id: Option<String> = r.try_get("wake_id")?;
        let turn_id: Option<String> = r.try_get("turn_id")?;
        let exec_site: String = r.try_get("executing_site")?;

        // Non-home site MUST funnel run controls through home (Finding 16).
        if tref.home_site != self.site_id() {
            let mid_uuid = Uuid::parse_str(&actor_mid)
                .map_err(|_| FedError::Forbidden("Invalid remote membership_id".into()))?;
            let op = ThreadOpPayload {
                version: PROTOCOL_VERSION,
                operation_id: new_uuid_v4(),
                origin_site: self.site_id().to_owned(),
                destination_site: tref.home_site.clone(),
                thread: tref.clone(),
                actor: Some(actor.address.clone()),
                membership_id: Some(mid_uuid),
                kind: "run_control".into(),
                issued_at: Utc::now(),
                body: json!({
                    "run_id": run_id,
                    "wake_id": wake_id,
                    "action": action,
                    "post_seq": post_seq,
                    "reason": reason,
                    "summary": reason,
                    "outcome": outcome,
                }),
            };
            let signed = self.enqueue_peer_op_tx(&mut *tx, "/threads/submit", op).await?;
            tx.commit().await?;
            self.require_peer_supports_v3(&tref.home_site).await?;
            let receipt = self.send_signed_peer_op("/threads/submit", &signed).await?;
            if receipt.payload.status == "rejected" {
                return Err(FedError::conflict(format!(
                    "Home rejected run control: {}",
                    receipt.payload.result
                )));
            }
            return Ok(receipt.payload.result);
        }
        // Between claim rejection and readmission, turn_id can still point to
        // a cancelled turn. Cancel the waiting wake under the admission lock.
        if exec_site == self.site_id() && action == "cancel"
            && let Some(wid) = wake_id.as_deref()
        {
            let cancelled = sqlx::query(
                "UPDATE thread_wakes SET status = 'cancelled', updated_at = $5
                 WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4
                   AND status = 'waiting' AND admitted_turn_id IS NULL
                   AND NOT EXISTS (SELECT 1 FROM turn_steers WHERE site_id = $1 AND wake_id = $4
                                   AND delivered_at IS NULL)",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(wid)
            .bind(dt_to_ms(Utc::now()))
            .execute(&mut *tx)
            .await?;
            if cancelled.rows_affected() == 1 {
                sqlx::query(
                    "UPDATE thread_runs SET status = 'cancelled', finished_at = $5
                     WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND run_id = $4",
                )
                .bind(self.site_id())
                .bind(&tref.home_site)
                .bind(&tref.thread_id)
                .bind(run_id)
                .bind(now_iso())
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                return Ok(json!({"status": "cancelled", "wakeId": wid}));
            }
        }
        tx.commit().await?;

        if exec_site == self.site_id()
            && let Some(tid_s) = turn_id
            && let Ok(tid) = Uuid::parse_str(&tid_s)
        {
            return match action {
                "cancel" => Ok(serde_json::to_value(
                    self.cancel_turn(tid, &actor.address.as_canonical(), reason)
                        .await?,
                )?),
                "steer" => {
                    let pseq = post_seq.ok_or_else(|| {
                        FedError::BadRequest("Steer requires a committed post_seq".into())
                    })?;
                    Ok(serde_json::to_value(
                        self.steer_turn(
                            tid,
                            &actor.address.as_canonical(),
                            SteerTurnRequest {
                                post_seq: pseq,
                                instruction: None,
                            },
                        )
                        .await?,
                    )?)
                }
                "reconcile" => Ok(serde_json::to_value(
                    self.reconcile_turn(
                        tid,
                        ReconcileTurnRequest {
                            outcome: outcome.unwrap_or(crate::federation::types::TurnOutcome::Uncertain),
                            summary: reason.map(ToOwned::to_owned),
                        },
                    )
                    .await?,
                )?),
                _ => Err(FedError::BadRequest(format!("Unknown action '{action}'"))),
            };
        }

        // Home forwarding control directive to remote executing site via durable outbox (Finding 27).
        let wid = wake_id.ok_or_else(|| FedError::conflict("Run has no wake_id"))?;
        let mut body = json!({
            "wake_id": wid,
            "action": action,
            "reason": reason,
            "summary": reason,
            "outcome": outcome.unwrap_or(crate::federation::types::TurnOutcome::Uncertain),
        });
        if action == "steer" {
            let pseq = post_seq.ok_or_else(|| {
                FedError::BadRequest("Steer requires a committed post_seq".into())
            })?;
            let exists: Option<i64> = sqlx::query_scalar(
                "SELECT 1 FROM thread_posts WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND seq = $4",
            )
            .bind(self.site_id())
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(pseq as i64)
            .fetch_optional(self.db.pool())
            .await?;
            if exists.is_none() {
                return Err(FedError::BadRequest(format!("Post #{pseq} not found")));
            }
            body["post_seq"] = json!(pseq);
            body["requested_by"] = json!(actor.address.as_canonical());
        }
        let op = ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: self.site_id().to_owned(),
            destination_site: exec_site,
            thread: tref,
            actor: None,
            membership_id: None,
            kind: "control".into(),
            issued_at: Utc::now(),
            body,
        };
        let mut wtx = self.db.begin_write().await?;
        let signed = self.enqueue_peer_op_tx(&mut *wtx, "/threads/control", op).await?;
        wtx.commit().await?;
        match self.send_signed_peer_op("/threads/control", &signed).await {
            Ok(receipt) if receipt.payload.status == "committed" => Ok(receipt.payload.result),
            Ok(receipt) if receipt.payload.status == "pending" => {
                self.notify_outbox();
                Ok(json!({ "status": "pending", "operationId": signed.payload.operation_id }))
            }
            Ok(receipt) => Err(FedError::conflict(format!(
                "Executor rejected run control: {}",
                receipt.payload.result
            ))),
            Err(_) => {
                self.notify_outbox();
                Ok(json!({ "status": "pending", "operationId": signed.payload.operation_id }))
            }
        }
    }

    /// Agent-scoped directory search restricted strictly to local cache of active thread participants (`server-spec.md` §2.3).
    pub async fn discover_participants_for_agent(
        &self,
        tref: &ThreadRef,
        query: &str,
    ) -> FedResult<Vec<Value>> {
        let q = query.trim().to_ascii_lowercase();
        let rows = sqlx::query(
            "SELECT member_address, member_site, member_kind, role
             FROM thread_memberships
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND active = 1",
        )
        .bind(self.site_id())
        .bind(&tref.home_site)
        .bind(&tref.thread_id)
        .fetch_all(self.db.pool())
        .await?;
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let mut out = Vec::new();
        for r in rows {
            let addr: String = r.get(0);
            let site: String = r.get(1);
            let kind: String = r.get(2);
            let role: String = r.get(3);
            let hay = format!("{addr} {site} {kind} {role}").to_ascii_lowercase();
            if tokens.is_empty() || tokens.iter().all(|t| hay.contains(t)) {
                out.push(json!({
                    "address": addr,
                    "site_id": site,
                    "kind": kind,
                    "role": role,
                }));
            }
        }
        Ok(out)
    }

    pub async fn delete_thread_draft(&self, actor: &Actor, draft_id: &str, version: i64) -> FedResult<Value> {
        let result = sqlx::query(
            "DELETE FROM user_thread_drafts WHERE site_id = $1 AND lower(viewer_address) = lower($2) AND id = $3 AND version = $4 AND archived = 0",
        )
        .bind(self.site_id())
        .bind(actor.address.as_canonical())
        .bind(draft_id)
        .bind(version)
        .execute(self.db.pool())
        .await?;
        Ok(json!({ "deleted": result.rows_affected() == 1 }))
    }

    pub async fn set_user_thread_pin(&self, actor: &Actor, route_id: &str, pinned: bool) -> FedResult<Value> {
        let (_local_id, tref) = self.resolve_thread_ref(route_id).await?;
        if self.get_actor_thread_role_pool(&tref, actor).await?.is_none() {
            return Err(FedError::Forbidden("Not a member of this thread".into()));
        }
        let viewer_lc = actor.address.as_canonical().to_ascii_lowercase();
        if pinned {
            sqlx::query(
                "INSERT OR REPLACE INTO user_pins (site_id, viewer_address, home_site, thread_id, pinned_at)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(self.site_id())
            .bind(&viewer_lc)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .bind(dt_to_ms(Utc::now()))
            .execute(self.db.pool())
            .await?;
        } else {
            sqlx::query(
                "DELETE FROM user_pins WHERE site_id = $1 AND LOWER(viewer_address) = $2 AND home_site = $3 AND thread_id = $4",
            )
            .bind(self.site_id())
            .bind(&viewer_lc)
            .bind(&tref.home_site)
            .bind(&tref.thread_id)
            .execute(self.db.pool())
            .await?;
        }
        Ok(json!({ "pinned": pinned }))
    }
}
