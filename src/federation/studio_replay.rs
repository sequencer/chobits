//! Boot-local SSE history. The same short lock orders sequence allocation, publication
//! and subscription. Connections hold a cursor, never a snapshot pinning expired entries.

use super::FederationEngine;
use super::studio_store::StudioLiveEvent;
use super::types::ThreadRef;
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use uuid::Uuid;

const MAX_AGE: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 32 * 1024 * 1024;

/// Explicit authorization audience for an SSE event. Never serialized to the wire.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EventAudience {
    /// Non-private site-wide signal (e.g. worker catalog availability, gate policy flags).
    PublicSite,
    /// Scoped to current authorized readers of the canonical ThreadRef.
    Thread(ThreadRef),
    /// Scoped to current authorized readers of the canonical ThreadRef OR specific canonical user addresses (plus optional site admins).
    ThreadOrUsers {
        thread: ThreadRef,
        addresses: Vec<String>,
        include_site_admins: bool,
    },
    /// Scoped to current authorized readers of the home project.
    Project(String),
    /// Scoped to specific canonical user addresses (plus optional site admins).
    Users {
        addresses: Vec<String>,
        include_site_admins: bool,
    },
    /// Scoped exclusively to local site administrators.
    SiteAdmins,
    /// Scoped to members of a local team (plus site admins).
    Team(String),
    /// Scoped to users allowed to view a worker account slot (plus site admins).
    WorkerAccount {
        owner: String,
        custodian: Option<String>,
        local_policy: String,
        team_ids: Vec<String>,
    },
}

impl EventAudience {
    pub fn user(addr: impl Into<String>) -> Self {
        Self::Users {
            addresses: vec![addr.into()],
            include_site_admins: false,
        }
    }

    pub fn users_or_admin(addrs: Vec<String>) -> Self {
        Self::Users {
            addresses: addrs,
            include_site_admins: true,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Resume {
    Fresh,
    Replay(i64),
    Resync(&'static str),
}

#[derive(Clone, Debug)]
pub(crate) struct ReplayRecord {
    pub(super) event: StudioLiveEvent,
    pub(super) audience: EventAudience,
}

#[derive(Default)]
pub(super) struct StudioReplay {
    pub(super) head: i64,
    // Store event + audience + encoded wire byte length to keep retention bounded at 32 MiB / 60s.
    events: VecDeque<(Instant, ReplayRecord, usize)>,
    bytes: usize,
}

impl StudioReplay {
    pub(super) fn append(
        &mut self,
        event: &mut StudioLiveEvent,
        audience: EventAudience,
    ) -> ReplayRecord {
        self.head += 1;
        event.seq = self.head;
        let encoded_len = serde_json::to_string(event)
            .map(|s| s.len())
            .unwrap_or(128);
        let record = ReplayRecord {
            event: event.clone(),
            audience,
        };
        self.bytes += encoded_len;
        let now = Instant::now();
        self.events.push_back((now, record.clone(), encoded_len));
        self.prune(now, MAX_BYTES);
        record
    }

    fn prune(&mut self, now: Instant, limit: usize) {
        while let Some((at, _, len)) = self.events.front() {
            if self.bytes <= limit && now.duration_since(*at) < MAX_AGE {
                break;
            }
            self.bytes -= *len;
            self.events.pop_front();
        }
    }

    pub(super) fn resume(&mut self, boot: Uuid, cursor: Option<&str>) -> Resume {
        self.prune(Instant::now(), MAX_BYTES);
        let Some(cursor) = cursor else {
            return Resume::Fresh;
        };
        let Some((id, seq)) = cursor.split_once(':') else {
            return Resume::Resync("invalid_cursor");
        };
        if id.parse::<Uuid>().ok() != Some(boot) {
            return Resume::Resync("boot_changed");
        }
        match seq.parse::<i64>() {
            Ok(n) if (0..=self.head).contains(&n) => {
                if n < self.head - self.events.len() as i64 {
                    Resume::Resync("expired")
                } else {
                    Resume::Replay(n)
                }
            }
            _ => Resume::Resync("invalid_cursor"),
        }
    }

    pub(super) fn get(&mut self, seq: i64) -> Option<ReplayRecord> {
        self.prune(Instant::now(), MAX_BYTES);
        let oldest = self.head - self.events.len() as i64 + 1;
        let index = usize::try_from(seq - oldest).ok()?;
        self.events.get(index).map(|(_, rec, _)| rec.clone())
    }
}

pub(super) struct StudioSubscription {
    pub head: i64,
    pub resume: Resume,
    rx: broadcast::Receiver<ReplayRecord>,
}

pub(super) enum Delivery {
    Event(StudioLiveEvent, EventAudience),
    Resync(&'static str),
}

impl StudioSubscription {
    pub fn open(engine: &FederationEngine, cursor: Option<&str>) -> Self {
        let mut history = engine.studio_replay.lock().unwrap();
        Self {
            head: history.head,
            resume: history.resume(engine.boot_id, cursor),
            rx: engine.subscribe_studio_events(),
        }
    }

    pub async fn next(&mut self, engine: &FederationEngine) -> Option<Delivery> {
        match self.resume {
            Resume::Resync(reason) => {
                self.resume = Resume::Fresh;
                return Some(Delivery::Resync(reason));
            }
            Resume::Replay(seq) if seq < self.head => {
                let rec_opt = engine.studio_replay.lock().unwrap().get(seq + 1);
                if let Some(rec) = rec_opt {
                    self.resume = Resume::Replay(seq + 1);
                    return Some(Delivery::Event(rec.event, rec.audience));
                }
                // The replay window advanced past this slow reader.
            }
            _ => match self.rx.recv().await {
                Ok(rec) => return Some(Delivery::Event(rec.event, rec.audience)),
                Err(broadcast::error::RecvError::Closed) => return None,
                Err(broadcast::error::RecvError::Lagged(_)) => {}
            },
        }
        // Discard the partial tail. Resume live strictly after the resync cursor.
        *self = Self::open(engine, None);
        Some(Delivery::Resync("lagged"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;

    #[test]
    fn cursors_require_the_same_boot_and_a_complete_unexpired_suffix() {
        let boot = Uuid::new_v4();
        let mut history = StudioReplay::default();
        let mut event = StudioLiveEvent {
            seq: 0,
            kind: "run_frames".to_owned(),
            thread_id: Some("thread".to_owned()),
            project_id: None,
            payload: serde_json::json!({}),
            emitted_at: Utc::now(),
        };
        history.append(&mut event, EventAudience::PublicSite);
        history.append(&mut event, EventAudience::PublicSite);
        let cursor = |n| format!("{boot}:{n}");
        assert_eq!(history.resume(boot, None), Resume::Fresh);
        assert_eq!(history.resume(boot, Some(&cursor(0))), Resume::Replay(0));
        assert_eq!(history.resume(boot, Some(&cursor(2))), Resume::Replay(2));
        for invalid in ["2", &cursor(-1), &cursor(3), ""] {
            assert_eq!(
                history.resume(boot, Some(invalid)),
                Resume::Resync("invalid_cursor")
            );
        }
        assert_eq!(
            history.resume(Uuid::new_v4(), Some(&cursor(1))),
            Resume::Resync("boot_changed")
        );

        let len = serde_json::to_string(&history.get(2).unwrap().event)
            .unwrap()
            .len();
        history.prune(Instant::now(), len);
        assert_eq!(history.bytes, len);
        assert_eq!(
            history.resume(boot, Some(&cursor(0))),
            Resume::Resync("expired")
        );
        assert_eq!(history.resume(boot, Some(&cursor(1))), Resume::Replay(1));
        assert!(history.get(1).is_none());
        assert!(history.get(2).is_some());

        history.prune(Instant::now() + MAX_AGE, MAX_BYTES);
        assert_eq!(
            history.resume(boot, Some(&cursor(1))),
            Resume::Resync("expired")
        );
        assert_eq!(history.resume(boot, Some(&cursor(2))), Resume::Replay(2));
        assert_eq!(history.bytes, 0);
    }
}
