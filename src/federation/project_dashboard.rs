//! Project planning stays at the home site. Activity previews are a read-only
//! projection, never a second copy of the thread timeline.
use super::{
    EventAudience, FederationEngine,
    types::{Actor, FedError, FedResult},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ThreadPlan {
    stage: String,
    priority: String,
    owner: Option<String>,
}

impl FederationEngine {
    pub(super) async fn update_thread_plan(
        &self,
        actor: &Actor,
        project_id: &str,
        local_id: &str,
        plan: ThreadPlan,
    ) -> FedResult<Value> {
        let mut tx = self.db.begin_write().await?;
        if !self
            .get_project_permission_tx(&mut tx, project_id, actor)
            .await?
            .is_some_and(|role| role.can_admin())
        {
            return Err(FedError::Forbidden(
                "Project admin permission required".into(),
            ));
        }
        let status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM threads WHERE site_id = $1 AND home_site = $1
             AND project_id = $2 AND local_id = $3 AND sync_state != 'revoked'",
        )
        .bind(self.site_id())
        .bind(project_id)
        .bind(local_id)
        .fetch_optional(&mut *tx)
        .await?;
        match status.as_deref() {
            Some("open") => {}
            Some(_) => return Err(FedError::conflict("Thread is closed")),
            None => return Err(FedError::NotFound("Project thread not found".into())),
        }
        if !matches!(
            plan.stage.as_str(),
            "backlog" | "planned" | "in_progress" | "in_review"
        ) || !matches!(plan.priority.as_str(), "none" | "low" | "medium" | "high")
        {
            return Err(FedError::BadRequest("Invalid stage or priority".into()));
        }
        if let Some(owner) = &plan.owner {
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM project_members pm
                 JOIN users u ON u.address = pm.address AND u.site_id = $1
                 WHERE pm.project_id = $2 AND pm.address = $3 AND u.archived = 0 AND u.retired = 0)",
            ).bind(self.site_id()).bind(project_id).bind(owner).fetch_one(&mut *tx).await?;
            if !valid {
                return Err(FedError::BadRequest(
                    "Owner must be an active human project member".into(),
                ));
            }
        }
        sqlx::query(
            "INSERT INTO project_thread_plans (local_id, project_id, stage, priority, owner)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (local_id) DO UPDATE SET project_id = excluded.project_id,
             stage = excluded.stage, priority = excluded.priority, owner = excluded.owner",
        )
        .bind(local_id)
        .bind(project_id)
        .bind(&plan.stage)
        .bind(&plan.priority)
        .bind(&plan.owner)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        self.publish_studio_event_with_audience(
            "project_updated",
            None,
            Some(project_id),
            &json!({}),
            EventAudience::Project(project_id.to_owned()),
        );
        Ok(json!(plan))
    }

    pub(super) async fn project_activity(
        &self,
        actor: &Actor,
        project_id: Option<&str>,
    ) -> FedResult<Value> {
        let mut tx = self.db.pool().begin().await?;
        if let Some(pid) = project_id
            && self
                .get_project_permission_tx(&mut tx, pid, actor)
                .await?
                .is_none()
        {
            return Err(FedError::Forbidden("Project access required".into()));
        }
        let admin = actor.is_human && self.is_site_admin_tx(&mut tx, actor).await?;
        // Use the same snapshot for authorization and projection. A project
        // grant covers only hosted threads. Remote threads require membership.
        // Drive the indexed lookups from the visible threads. CROSS JOIN keeps
        // SQLite from walking every post on the site before filtering by scope.
        let rows = sqlx::query(
            "WITH visible AS MATERIALIZED (
                SELECT t.local_id, t.site_id, t.home_site, t.thread_id FROM threads t
                WHERE t.site_id = $1 AND t.project_id IS $2 AND t.status = 'open'
                  AND t.sync_state != 'revoked' AND (
                    (t.home_site = $1 AND ($2 IS NOT NULL OR $3))
                    OR ($2 IS NULL AND EXISTS (
                        SELECT 1 FROM thread_memberships m
                        WHERE m.site_id = t.site_id AND m.home_site = t.home_site
                          AND m.thread_id = t.thread_id AND m.active = 1
                          AND m.member_site = $4 AND m.member_account_id = $5
                    ))
                  )
             )
             SELECT v.local_id, 'post' AS kind, json_object(
                'seq', p.seq, 'author', p.author, 'createdAt', p.created_at, 'inReplyTo', p.in_reply_to,
                'body', CASE WHEN length(COALESCE(le.body, p.body)) > 600
                             THEN substr(COALESCE(le.body, p.body), 1, 600) || '…'
                             ELSE COALESCE(le.body, p.body) END,
                'fusedIntoSeq', p.fused_into_seq, 'fusedSourceSeqs', json(p.fused_source_seqs_json),
                'attachments', json(COALESCE(le.attachments_json, p.attachments_json)),
                'mentions', json(COALESCE(le.mentions_json, p.mentions_json)),
                'editSeq', COALESCE(le.edit_seq, 0),
                'editedAt', le.created_at
             ) AS item FROM visible v
             CROSS JOIN thread_posts p USING(site_id, home_site, thread_id)
             LEFT JOIN thread_post_edits le
               ON le.site_id = p.site_id AND le.home_site = p.home_site
              AND le.thread_id = p.thread_id AND le.post_seq = p.seq
              AND le.edit_seq = (
                  SELECT MAX(e2.edit_seq) FROM thread_post_edits e2
                  WHERE e2.site_id = p.site_id AND e2.home_site = p.home_site
                    AND e2.thread_id = p.thread_id AND e2.post_seq = p.seq
              )
             WHERE p.seq IN (
                SELECT seq FROM thread_posts r WHERE r.site_id = v.site_id
                AND r.home_site = v.home_site AND r.thread_id = v.thread_id
                AND r.fused_into_seq IS NULL AND (trim(r.body) != '' OR r.attachments_json != '[]')
                ORDER BY seq DESC LIMIT 6
             )
             UNION ALL
             SELECT v.local_id, 'run', json_object('runId', r.run_id, 'agent', r.agent,
                'startedAt', r.started_at, 'status', r.status, 'triggeredBySeq', r.triggered_by_seq)
             FROM visible v CROSS JOIN thread_runs r USING(site_id, home_site, thread_id)
             WHERE r.status = 'running'",
        ).bind(self.site_id()).bind(project_id).bind(admin)
            .bind(&actor.address.site).bind(actor.address.discriminator_id()).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        let mut result = serde_json::Map::new();
        for row in rows {
            let local_id: String = row.try_get("local_id")?;
            let mut item = super::db::parse_json(row.try_get("item")?)?;
            item["type"] = Value::String(row.try_get("kind")?);
            result
                .entry(local_id)
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .unwrap()
                .push(item);
        }
        Ok(Value::Object(result))
    }
}
