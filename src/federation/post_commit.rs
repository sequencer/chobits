//! Transaction-local Studio notifications. Collect only rows changed by this
//! transaction. Consuming the batch on commit also discards it on rollback.
use super::{
    EventAudience, FederationEngine,
    types::{FedResult, ThreadRef},
};
use serde_json::{Value, json};
use sqlx::{Row, Sqlite, SqliteConnection, Transaction, sqlite::SqliteRow};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) struct HoldEventNotice {
    pub kind: &'static str,
    pub hold_id: String,
    pub thread: ThreadRef,
    pub status: String,
    pub approvers: Vec<String>,
    pub requester: String,
    borrow_resource: Option<String>,
    pub released_hold_ids: Option<Vec<Uuid>>,
}

impl HoldEventNotice {
    pub(crate) fn updated(
        hold_id: impl Into<String>,
        thread: ThreadRef,
        status: impl Into<String>,
        approvers: Vec<String>,
        requester: impl Into<String>,
    ) -> Self {
        Self {
            kind: "hold_updated",
            hold_id: hold_id.into(),
            thread,
            status: status.into(),
            approvers,
            requester: requester.into(),
            borrow_resource: None,
            released_hold_ids: None,
        }
    }

    pub(crate) fn from_row(row: &sqlx::sqlite::SqliteRow) -> FedResult<Self> {
        let mut notice = Self::updated(
            row.try_get::<String, _>("id")?,
            ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            },
            row.try_get::<String, _>("status")?,
            serde_json::from_str(&row.try_get::<String, _>("approvers_json")?)?,
            row.try_get::<String, _>("requester_address")?,
        );
        if notice.status == "pending" {
            notice.kind = "hold_created";
            if notice.thread.thread_id == "_slot_borrow" {
                notice.borrow_resource = Some(row.try_get("target_address")?);
            }
        }
        Ok(notice)
    }

    fn audience(&self) -> EventAudience {
        EventAudience::Hold {
            thread: self.thread.clone(),
            approvers: self.approvers.clone(),
            requester: self.requester.clone(),
        }
    }
}

macro_rules! hold_change {
    ($sql:literal $(,)?) => {
        sqlx::query(concat!($sql, " RETURNING id, home_site, thread_id, approvers_json, requester_address, status, target_address, wake_id"))
    };
}
pub(crate) use hold_change;

#[derive(Default)]
pub(crate) struct PostCommitEffects {
    pub holds: Vec<HoldEventNotice>,
    pub runs: Vec<(ThreadRef, String, &'static str)>,
    invitations: Vec<(String, Value)>,
}

impl PostCommitEffects {
    pub fn hold(&mut self, row: &SqliteRow) -> FedResult<()> {
        self.holds.push(HoldEventNotice::from_row(row)?);
        Ok(())
    }

    pub fn run(&mut self, row: &SqliteRow, status: &'static str) -> FedResult<()> {
        self.runs.push((
            ThreadRef {
                home_site: row.try_get("home_site")?,
                thread_id: row.try_get("thread_id")?,
            },
            row.try_get("run_id")?,
            status,
        ));
        Ok(())
    }

    pub async fn invalidate_wake(
        &mut self,
        tx: &mut SqliteConnection,
        site: &str,
        thread: &ThreadRef,
        wake: &str,
        now: i64,
    ) -> FedResult<()> {
        for row in hold_change!(
            "UPDATE execution_holds SET status = 'invalidated', decided_at = $5
             WHERE site_id = $1 AND home_site = $2 AND thread_id = $3 AND wake_id = $4 AND status = 'pending'"
        ).bind(site).bind(&thread.home_site).bind(&thread.thread_id).bind(wake).bind(now).fetch_all(tx).await? {
            self.hold(&row)?;
        }
        Ok(())
    }

    pub fn invitation(&mut self, row: SqliteRow) -> FedResult<()> {
        let invitee: String = row.try_get("invitee_address")?;
        let payload = json!({
            "invitationId": row.try_get::<String,_>("invitation_id")?,
            "homeSite": row.try_get::<String,_>("home_site")?,
            "threadId": row.try_get::<String,_>("thread_id")?,
            "threadTitle": row.try_get::<String,_>("thread_title")?,
            "inviter": row.try_get::<String,_>("inviter_address")?,
            "invitee": invitee,
            "role": row.try_get::<String,_>("role")?,
            "status": row.try_get::<String,_>("status")?,
            "expiresAt": row.try_get::<Option<String>,_>("expires_at")?,
            "createdAt": row.try_get::<String,_>("created_at")?,
            "updatedAt": row.try_get::<String,_>("updated_at")?,
        });
        self.invitations.push((invitee, payload));
        Ok(())
    }

    pub async fn commit(
        self,
        engine: &FederationEngine,
        mut tx: Transaction<'_, Sqlite>,
    ) -> FedResult<()> {
        // Resolve each local ID once, in the same snapshot as the mutation.
        // No fallible reads or suspension points remain after commit.
        let mut local_ids = HashMap::new();
        for thread in self
            .holds
            .iter()
            .map(|h| &h.thread)
            .chain(self.runs.iter().map(|r| &r.0))
        {
            if thread.thread_id == "_slot_borrow" || local_ids.contains_key(thread) {
                continue;
            }
            if let Some(id) = sqlx::query_scalar::<_, String>(
                "SELECT local_id FROM threads WHERE site_id = $1 AND home_site = $2 AND thread_id = $3",
            )
            .bind(engine.site_id())
            .bind(&thread.home_site)
            .bind(&thread.thread_id)
            .fetch_optional(&mut *tx)
            .await?
            {
                local_ids.insert(thread, id);
            }
        }
        tx.commit().await?;
        for notice in &self.holds {
            let local_tid = local_ids.get(&notice.thread);
            let mut payload = json!({
                "holdId": notice.hold_id,
                "status": notice.status,
                "homeSite": notice.thread.home_site,
                "threadId": notice.thread.thread_id,
            });
            if let Some(ltid) = local_tid {
                payload["localThreadId"] = json!(ltid);
            }
            if let Some(resource) = &notice.borrow_resource {
                payload["scope"] = json!("account-borrow");
                payload["resourceAddress"] = json!(resource);
            }
            if let Some(ref rids) = notice.released_hold_ids {
                payload["releasedHoldIds"] = json!(rids);
            }
            engine.publish_studio_event_with_audience(
                notice.kind,
                local_tid.map(String::as_str),
                None,
                &payload,
                notice.audience(),
            );
        }
        for (thread, run_id, status) in &self.runs {
            if thread.thread_id == "_slot_borrow" {
                continue;
            }
            let ltid = local_ids.get(thread);
            engine.publish_studio_event_with_audience(
                "run_updated",
                ltid.map(String::as_str),
                None,
                &json!({
                    "runId": run_id,
                    "homeSite": thread.home_site,
                    "threadId": thread.thread_id,
                    "localThreadId": ltid,
                    "status": status,
                }),
                EventAudience::Thread(thread.clone()),
            );
        }
        for (invitee, payload) in self.invitations {
            let kind = if payload["status"] == "pending" {
                "invitation_created"
            } else {
                "invitation_updated"
            };
            engine.publish_studio_event_with_audience(
                kind,
                None,
                None,
                &payload,
                EventAudience::user(invitee),
            );
        }
        Ok(())
    }
}
