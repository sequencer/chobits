//! Thread grant discovery, site consent, and local settlement of federated posts.
//! No grant ID or value is part of post replication.
use super::FederationEngine;
use super::db::{dt_to_ms, to_json};
use super::secrets::{MAX_SECRET_LEASE_BATCH, MAX_SECRET_VALUE_BYTES, validate_secret_name};
use super::types::{
    Actor, FedError, FedResult, PROTOCOL_VERSION, ThreadOpPayload, ThreadRef, new_uuid_v4,
};
use super::worker_api::AttemptTokenContext;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Connection, Row, SqliteConnection};
use uuid::Uuid;
use zeroize::Zeroizing;

impl FederationEngine {
    pub(crate) async fn list_thread_secret_grants(
        &self,
        actor: &Actor,
        route_id: &str,
    ) -> FedResult<Vec<Value>> {
        let mut tx = self.db.pool().begin().await?;
        let (_, thread) = self.resolve_thread_ref_tx(&mut tx, route_id).await?;
        if !actor.is_human
            || self
                .get_actor_thread_role_tx(&mut tx, &thread, actor)
                .await?
                .is_none()
        {
            return Err(FedError::Forbidden("Thread access required".into()));
        }
        let grants = self
            .active_thread_grants_tx(&mut tx, &thread, dt_to_ms(Utc::now()))
            .await?;
        let viewer = actor.address.as_canonical();
        let eligible = self.eligible_secret_sites_tx(&mut tx, &thread).await?;
        let mut result = Vec::with_capacity(grants.len());
        for grant in grants {
            let owned = grant.owner_address.eq_ignore_ascii_case(&viewer);
            let mut item = serde_json::to_value(&grant)?;
            if owned {
                item["leaseId"] = json!(grant.id);
                item["eligibleSites"] = json!(eligible);
            }
            result.push(item);
        }
        Ok(result)
    }

    async fn eligible_secret_sites_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
    ) -> FedResult<Vec<String>> {
        if thread.home_site != self.site_id() || self.config.spiffe_svid.is_none() {
            return Ok(vec![]);
        }
        Ok(sqlx::query_scalar(
            "SELECT DISTINCT m.member_site FROM thread_memberships m
             JOIN site_pins p ON p.site_id=m.site_id AND p.remote_site_id=m.member_site
             JOIN peer_sites s ON s.site_id=p.site_id AND s.remote_site_id=p.remote_site_id
             WHERE m.site_id=$1 AND m.home_site=$1 AND m.thread_id=$2 AND m.active=1
               AND m.member_site<>$1 AND s.blocked=0 AND length(p.trust_domain)>0
             ORDER BY m.member_site",
        )
        .bind(self.site_id())
        .bind(&thread.thread_id)
        .fetch_all(tx)
        .await?)
    }

    pub(crate) async fn set_secret_sites(
        &self,
        actor: &Actor,
        id: &str,
        mut sites: Vec<String>,
        mut expected: Vec<String>,
        expected_version: i64,
    ) -> FedResult<()> {
        let mut tx = self.db.begin_write().await?;
        let owner = actor.address.as_canonical();
        let tid: Option<String> = sqlx::query_scalar(
            "SELECT thread_id FROM secret_leases WHERE site_id=$1 AND home_site=$1 AND id=$2
             AND owner_address=$3 AND granted_at IS NOT NULL AND revoked=0",
        )
        .bind(self.site_id())
        .bind(id)
        .bind(&owner)
        .fetch_optional(&mut *tx)
        .await?;
        let thread = ThreadRef {
            home_site: self.site_id().into(),
            thread_id: tid
                .ok_or_else(|| FedError::NotFound("No such owned thread grant".into()))?,
        };
        let grants = self
            .active_thread_grants_tx(&mut tx, &thread, dt_to_ms(Utc::now()))
            .await?;
        let Some(current) = grants.iter().find(|g| actor.is_human && g.id == id) else {
            return Err(FedError::Forbidden("Active grant owner required".into()));
        };
        expected.sort();
        if current.secret_version != expected_version || current.allowed_sites != expected {
            return Err(FedError::conflict(
                "Secret version or site approvals changed. Reload thread grants and try again.",
            ));
        }
        let eligible = self.eligible_secret_sites_tx(&mut tx, &thread).await?;
        sites.sort();
        sites.dedup();
        // Removing one site must remain possible even if another has gone offline.
        if !sites
            .iter()
            .all(|s| expected.contains(s) || eligible.contains(s))
        {
            return Err(FedError::Forbidden(
                "Only participating sites with pinned SPIFFE identities are eligible".into(),
            ));
        }
        sqlx::query("UPDATE secret_leases SET allowed_sites_json=$1 WHERE id=$2 AND site_id=$3")
            .bind(to_json(&sites)?)
            .bind(id)
            .bind(self.site_id())
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        tracing::info!(%owner, thread=?thread, grant=%id, ?sites, "Updated secret grant site consent");
        Ok(())
    }

    pub(crate) async fn stage_remote_grants_tx(
        &self,
        tx: &mut SqliteConnection,
        thread: &ThreadRef,
        owner: &str,
        op: Uuid,
        ids: &[String],
    ) -> FedResult<()> {
        if ids.len() > MAX_SECRET_LEASE_BATCH {
            return Err(FedError::BadRequest("Too many thread grants".into()));
        }
        // Reserve the name locally before forwarding. Otherwise a post could
        // commit at home and accidentally point to another owner's credential.
        let now = dt_to_ms(Utc::now());
        for id in ids {
            let staged = sqlx::query(
                "UPDATE secret_leases AS d SET pending_operation_id=$1, home_site=$2, thread_id=$3
                 WHERE d.site_id=$4 AND d.id=$5 AND d.owner_address=$6 AND d.revoked=0
                   AND d.expires_at_ms>$7 AND d.granted_at IS NULL
                   AND d.pending_operation_id IS NULL AND d.post_seq IS NULL
                   AND ((d.home_site IS NULL AND d.thread_id IS NULL)
                        OR (d.home_site=$2 AND d.thread_id=$3))
                   AND NOT EXISTS (
                       SELECT 1 FROM secret_leases g
                       WHERE g.site_id=$4 AND g.home_site=$2 AND g.thread_id=$3
                         AND g.secret_name=d.secret_name COLLATE NOCASE
                         AND g.revoked=0 AND g.expires_at_ms>$7 AND g.used_count<g.max_uses
                         AND (g.pending_operation_id IS NOT NULL
                              OR (g.granted_at IS NOT NULL AND g.secret_id<>d.secret_id)))",
            )
            .bind(op.to_string())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .bind(self.site_id())
            .bind(id)
            .bind(owner)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if staged.rows_affected() != 1 {
                return Err(FedError::conflict(
                    "Secret draft is unavailable for this thread",
                ));
            }
        }
        Ok(())
    }

    pub(crate) async fn reject_pending_grants_tx(
        &self,
        tx: &mut SqliteConnection,
        op: Uuid,
    ) -> FedResult<()> {
        sqlx::query("UPDATE secret_leases SET revoked=1, pending_operation_id=NULL WHERE site_id=$1 AND pending_operation_id=$2")
            .bind(self.site_id()).bind(op.to_string()).execute(tx).await?;
        Ok(())
    }

    // A signed home receipt is final even if the local owner revoked the draft
    // in flight. Never block post settlement on a conflicting or expired grant.
    pub(crate) async fn settle_remote_grants_tx(
        &self,
        tx: &mut SqliteConnection,
        op: &ThreadOpPayload,
        seq: Option<i64>,
    ) -> FedResult<()> {
        let (Some(seq), Some(author)) = (seq.filter(|s| *s > 0), op.actor.as_ref()) else {
            return self.reject_pending_grants_tx(tx, op.operation_id).await;
        };
        let owner = author.as_canonical();
        let mut savepoint = tx.begin().await?;
        let ids: Vec<String> = sqlx::query_scalar(
            "UPDATE secret_leases AS d SET pending_operation_id=NULL
             WHERE d.site_id=$1 AND d.pending_operation_id=$2 AND d.owner_address=$3 AND d.revoked=0
               AND d.home_site=$4 AND d.thread_id=$5 AND d.expires_at_ms>$6
               AND NOT EXISTS (SELECT 1 FROM secret_leases g WHERE g.site_id=d.site_id
                  AND g.home_site=d.home_site AND g.thread_id=d.thread_id AND g.secret_id=d.secret_id
                  AND g.post_seq>=$7 AND g.granted_at IS NOT NULL)
             RETURNING id")
            .bind(self.site_id()).bind(op.operation_id.to_string()).bind(&owner)
            .bind(&op.thread.home_site).bind(&op.thread.thread_id).bind(dt_to_ms(Utc::now())).bind(seq)
            .fetch_all(&mut *savepoint).await?;
        if ids.is_empty() {
            savepoint.commit().await?;
            return self.reject_pending_grants_tx(tx, op.operation_id).await;
        }
        let result = self
            .bind_secret_leases_tx(&mut savepoint, &owner, &op.thread, seq, &ids)
            .await;
        match result {
            Ok(()) => savepoint.commit().await?,
            Err(e @ FedError::Internal(_)) => return Err(e),
            Err(_) => {
                savepoint.rollback().await?;
                tracing::warn!(operation_id=%op.operation_id, "Post committed without its unavailable local secret grants");
            }
        }
        self.reject_pending_grants_tx(tx, op.operation_id).await
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteRedemption {
    name: String,
    wake_id: Uuid,
    turn_id: Uuid,
    attempt_id: Uuid,
    expires: DateTime<Utc>,
    harness: String,
    worker_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    steering_participants: Vec<String>,
}

impl FederationEngine {
    /// Unqualified names are always local. No probing other sites on a miss.
    pub(crate) async fn resolve_agent_secret(
        &self,
        reference: &str,
        ctx: &AttemptTokenContext,
        ua: &str,
    ) -> FedResult<Zeroizing<String>> {
        let (name, site) = reference
            .split_once('@')
            .unwrap_or((reference, self.site_id()));
        if site == self.site_id() {
            return self
                .redeem_bound_secret_by_name(name, ctx, "127.0.0.1", ua)
                .await;
        }
        let name = validate_secret_name(name)
            .map_err(|_| FedError::BadRequest("Invalid secret name".into()))?;
        if site != ctx.thread.home_site || self.config.spiffe_svid.is_none() {
            return Err(FedError::Forbidden(
                "Remote grants require a mutually authenticated thread home".into(),
            ));
        }
        self.local_secret_requester(ctx).await?;
        let peer = self
            .resolve_pinned_peer(site)
            .await?
            .ok_or_else(|| FedError::Forbidden("Unpinned secret home".into()))?;
        if peer.blocked
            || !peer.endpoint.starts_with("https://")
            || peer.trust_domain.as_deref().is_none_or(str::is_empty)
        {
            return Err(FedError::Forbidden("Trusted SPIFFE peer required".into()));
        }
        let steering_participants = {
            let mut conn = self.db.pool().acquire().await?;
            self.secret_steering_participants_tx(&mut conn, ctx).await?
        };
        let op = self.identity.sign_thread_op(ThreadOpPayload {
            version: PROTOCOL_VERSION,
            operation_id: new_uuid_v4(),
            origin_site: self.site_id().into(),
            destination_site: site.into(),
            thread: ctx.thread.clone(),
            actor: Some(ctx.conversation_address.clone()),
            membership_id: Some(
                ctx.membership_id
                    .parse()
                    .map_err(|_| FedError::Forbidden("Invalid membership".into()))?,
            ),
            issued_at: Utc::now(),
            kind: "secret_redeem".into(),
            body: serde_json::to_value(RemoteRedemption {
                name,
                wake_id: ctx.wake_id,
                turn_id: ctx.turn_id,
                attempt_id: ctx.attempt_id,
                expires: ctx.lease_expires_at,
                harness: ctx.harness.clone(),
                worker_id: ctx.worker_id.clone(),
                steering_participants,
            })?,
        })?;
        // Never put the value in the signed receipt cache, peer outbox, logs or errors.
        let client = self.http_client_for_pinned_peer(site).await?;
        let mut response = client
            .post(format!(
                "{}/fed/v1/peer/threads/secret",
                peer.endpoint.trim_end_matches('/')
            ))
            .json(&op)
            .send()
            .await
            .map_err(|_| FedError::Unavailable("Secret home unavailable".into()))?;
        if !response.status().is_success() {
            return Err(FedError::Forbidden(
                "Remote thread grant unavailable".into(),
            ));
        }
        let mut data = Zeroizing::new(Vec::new());
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| FedError::Unavailable("Secret transfer interrupted".into()))?
        {
            if data.len() + chunk.len() > MAX_SECRET_VALUE_BYTES {
                return Err(FedError::PayloadTooLarge("Invalid secret response".into()));
            }
            data.extend_from_slice(&chunk);
        }
        self.local_secret_requester(ctx).await?;
        let text = std::str::from_utf8(&data)
            .map_err(|_| FedError::Unavailable("Invalid secret response".into()))?;
        Ok(Zeroizing::new(text.to_owned()))
    }

    /// The approved site attests to the live attempt. Check membership and wake
    /// against home state and derive requester attribution locally.
    pub(crate) async fn redeem_peer_secret(
        &self,
        op: ThreadOpPayload,
        hash: &str,
        trust_domain: &str,
    ) -> FedResult<Zeroizing<String>> {
        let now = Utc::now();
        let denied = || FedError::Forbidden("Remote secret access denied".into());
        let request: RemoteRedemption = serde_json::from_value(op.body).map_err(|_| denied())?;
        let agent = op.actor.ok_or_else(denied)?;
        let membership = op.membership_id.ok_or_else(denied)?.to_string();
        if op.kind != "secret_redeem"
            || op.thread.home_site != self.site_id()
            || op.origin_site == self.site_id()
            || agent.site != op.origin_site
            || (now - op.issued_at).num_seconds().unsigned_abs() > 30
            || request.expires <= now
            || trust_domain.is_empty()
            || self.config.spiffe_svid.is_none()
        {
            return Err(denied());
        }
        let mut tx = self.db.begin_write().await?;
        let peer = self
            .resolve_pinned_peer_tx(&mut tx, &op.origin_site)
            .await?
            .ok_or_else(denied)?;
        if peer.blocked || peer.trust_domain.as_deref() != Some(trust_domain) {
            return Err(denied());
        }
        let row = sqlx::query(
            "SELECT requester_address, trigger_post_seq FROM thread_wakes
             WHERE site_id=$1 AND home_site=$1 AND thread_id=$2 AND wake_id=$3 AND executing_site=$4
               AND target_membership_id=$5 AND lower(target_address)=lower($6)
               AND wake_mode='thread_wake' AND status IN ('waiting','admitted')",
        )
        .bind(self.site_id())
        .bind(&op.thread.thread_id)
        .bind(request.wake_id.to_string())
        .bind(&op.origin_site)
        .bind(&membership)
        .bind(agent.as_canonical())
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(denied)?;
        if self
            .check_peer_idempotency_tx(&mut tx, &op.origin_site, op.operation_id, hash)
            .await?
            .is_some()
        {
            return Err(denied());
        }
        // Spend the nonce even on denial. A retry needs a new live attestation.
        self.commit_and_sign_receipt_tx(
            &mut tx,
            &op.origin_site,
            op.operation_id,
            hash,
            "committed",
            None,
            json!({ "consumed": true }),
            true,
        )
        .await?;
        tx.commit().await?;
        let ctx = AttemptTokenContext {
            attempt_id: request.attempt_id,
            turn_id: request.turn_id,
            conversation_address: agent,
            membership_id: membership,
            thread: op.thread,
            wake_id: request.wake_id,
            worker_id: request.worker_id,
            harness: request.harness,
            lease_expires_at: request.expires,
            read_only: true,
            post_seq: row.try_get("trigger_post_seq")?,
            hop_depth: 0,
        };
        self.redeem_thread_secret(
            &request.name,
            &ctx,
            row.try_get("requester_address")?,
            &request.steering_participants,
            &op.origin_site,
            "peer-mtls",
        )
        .await
    }
}
