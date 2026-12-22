//! Boot-local SSE history. The same short lock orders sequence allocation, publication
//! and subscription. Connections hold a cursor, never a snapshot pinning expired entries.

use super::FederationEngine;
use super::studio_store::StudioLiveEvent;
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::broadcast;
use uuid::Uuid;

const MAX_AGE: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Resume {
    Fresh,
    Replay(i64),
    Resync(&'static str),
}

#[derive(Default)]
pub(super) struct StudioReplay {
    pub(super) head: i64,
    // Store wire JSON to account for retained bytes without traversing the payload tree
    // on every connection. Its sequence is implicit in the contiguous suffix of head.
    events: VecDeque<(Instant, Arc<str>)>,
    bytes: usize,
}

impl StudioReplay {
    pub(super) fn append(&mut self, event: &mut StudioLiveEvent) {
        self.head += 1;
        event.seq = self.head;
        let encoded = serde_json::to_string(event).expect("Studio event is JSON");
        self.bytes += encoded.len();
        let now = Instant::now();
        self.events.push_back((now, encoded.into()));
        self.prune(now, MAX_BYTES);
    }

    fn prune(&mut self, now: Instant, limit: usize) {
        while let Some((at, data)) = self.events.front() {
            if self.bytes <= limit && now.duration_since(*at) < MAX_AGE {
                break;
            }
            self.bytes -= data.len();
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

    pub(super) fn get(&mut self, seq: i64) -> Option<Arc<str>> {
        self.prune(Instant::now(), MAX_BYTES);
        let oldest = self.head - self.events.len() as i64 + 1;
        let index = usize::try_from(seq - oldest).ok()?;
        self.events.get(index).map(|(_, data)| data.clone())
    }
}

pub(super) struct StudioSubscription {
    pub head: i64,
    pub resume: Resume,
    rx: broadcast::Receiver<StudioLiveEvent>,
}

pub(super) enum Delivery {
    Event(StudioLiveEvent),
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
                let data = engine.studio_replay.lock().unwrap().get(seq + 1);
                if let Some(ev) = data.and_then(|data| serde_json::from_str(&data).ok()) {
                    self.resume = Resume::Replay(seq + 1);
                    return Some(Delivery::Event(ev));
                }
                // The replay window advanced past this slow reader.
            }
            _ => match self.rx.recv().await {
                Ok(ev) => return Some(Delivery::Event(ev)),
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
        history.append(&mut event);
        history.append(&mut event);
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

        let len = history.get(2).unwrap().len();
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
