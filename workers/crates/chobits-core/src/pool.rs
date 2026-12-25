//! Bounded LRU pool of warm-idle harness child processes with periodic TTL reaping.

use crate::config::realpath_best_effort;
use crate::types::{ParsedAddress, TurnState, WorkerError};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Minimal lifecycle contract for a reusable warm child process handle.
pub trait WarmChild: Send + Sync + 'static {
    fn is_alive(&self) -> bool;
    fn close(&self);
}

/// Pool lookup key: `((site, id), session_id, perm, canonical_working_dir, model_hint, effort_hint, account_slot_id)`.
pub type WarmPoolKey = (
    (String, String),
    String,
    String,
    String,
    String,
    String,
    String,
);

struct WarmSlot<C> {
    child: C,
    last_used_at: Instant,
}

struct PoolInner<C: WarmChild> {
    max_warm_sessions: usize,
    session_idle_ttl: Duration,
    reaper_interval: Duration,
    slots: Mutex<VecDeque<(WarmPoolKey, WarmSlot<C>)>>,
    stop_flag: AtomicBool,
    wake_mu: Mutex<bool>,
    wake_cond: Condvar,
}

fn lock_unpoisoned<T>(mu: &Mutex<T>) -> MutexGuard<'_, T> {
    mu.lock().unwrap_or_else(|e| e.into_inner())
}

impl<C: WarmChild> PoolInner<C> {
    fn wake_reaper(&self) {
        let mut notified = lock_unpoisoned(&self.wake_mu);
        *notified = true;
        self.wake_cond.notify_all();
    }

    fn wait_reaper(&self, timeout: Duration) {
        let mut notified = lock_unpoisoned(&self.wake_mu);
        if *notified || self.stop_flag.load(Ordering::Acquire) {
            *notified = false;
            return;
        }
        let (mut guard, _) = self
            .wake_cond
            .wait_timeout(notified, timeout)
            .unwrap_or_else(|e| e.into_inner());
        *guard = false;
    }

    fn reap_expired_at(&self, now: Instant) -> usize {
        let mut expired = Vec::new();
        {
            let mut slots = lock_unpoisoned(&self.slots);
            let mut kept = VecDeque::with_capacity(slots.len());
            while let Some((key, slot)) = slots.pop_front() {
                if now.saturating_duration_since(slot.last_used_at) > self.session_idle_ttl {
                    expired.push(slot.child);
                } else {
                    kept.push_back((key, slot));
                }
            }
            *slots = kept;
        }
        let count = expired.len();
        for child in expired {
            child.close();
        }
        count
    }

    fn reaper_loop(&self) {
        while !self.stop_flag.load(Ordering::Acquire) {
            let has_slots = !lock_unpoisoned(&self.slots).is_empty();
            if !has_slots {
                self.wait_reaper(Duration::from_secs(1));
                continue;
            }
            let _ = self.reap_expired_at(Instant::now());
            self.wait_reaper(self.reaper_interval);
        }
    }
}

/// Bounded LRU pool of warm-idle harness child processes with a background TTL reaper thread.
pub struct WarmSessionPool<C: WarmChild> {
    inner: Arc<PoolInner<C>>,
    reaper_thread: Mutex<Option<JoinHandle<()>>>,
}

impl<C: WarmChild> WarmSessionPool<C> {
    pub fn new(max_warm_sessions: usize, session_idle_ttl: Duration) -> Self {
        Self::new_with_options(max_warm_sessions, session_idle_ttl, None, true)
    }

    pub fn new_with_options(
        max_warm_sessions: usize,
        session_idle_ttl: Duration,
        reaper_interval: Option<Duration>,
        start_reaper: bool,
    ) -> Self {
        let interval = reaper_interval.unwrap_or_else(|| {
            Duration::from_secs_f64((session_idle_ttl.as_secs_f64() / 4.0).clamp(0.05, 1.0))
        });
        let inner = Arc::new(PoolInner {
            max_warm_sessions,
            session_idle_ttl,
            reaper_interval: interval,
            slots: Mutex::new(VecDeque::new()),
            stop_flag: AtomicBool::new(false),
            wake_mu: Mutex::new(false),
            wake_cond: Condvar::new(),
        });
        let reaper_thread = if start_reaper {
            let inner_ref = Arc::clone(&inner);
            let handle = thread::Builder::new()
                .name("chobits-warm-reaper".to_owned())
                .spawn(move || inner_ref.reaper_loop())
                .ok();
            handle
        } else {
            None
        };
        Self {
            inner,
            reaper_thread: Mutex::new(reaper_thread),
        }
    }

    pub fn make_key(
        addr: &ParsedAddress,
        session_id: &str,
        perm: &str,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
    ) -> WarmPoolKey {
        Self::make_key_for_slot(addr, session_id, perm, working_dir, model_hint, effort_hint, None)
    }

    pub fn make_key_for_slot(
        addr: &ParsedAddress,
        session_id: &str,
        perm: &str,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        account_slot_id: Option<&str>,
    ) -> WarmPoolKey {
        let canon_dir = realpath_best_effort(working_dir)
            .to_string_lossy()
            .into_owned();
        (
            addr.identity_owned(),
            session_id.to_owned(),
            perm.to_owned(),
            canon_dir,
            model_hint.unwrap_or("").to_owned(),
            effort_hint.unwrap_or("").to_owned(),
            account_slot_id.unwrap_or("").trim().to_owned(),
        )
    }

    /// Acquire a matching live warm child, or close stale children for the same identity and spawn a new one.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire<F>(
        &self,
        addr: &ParsedAddress,
        session_id: &str,
        perm: &str,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        spawn_fn: F,
    ) -> Result<C, WorkerError>
    where
        F: FnOnce(&str, &str, &Path, Option<&str>, Option<&str>) -> Result<C, WorkerError>,
    {
        self.acquire_for_slot(
            addr,
            session_id,
            perm,
            working_dir,
            model_hint,
            effort_hint,
            None,
            spawn_fn,
        )
    }

    /// Take a matching live warm child scoped to `account_slot_id` without spawning a new one.
    ///
    /// If no matching live child exists, evicts and closes any stale children for the same
    /// `(site, id)` identity (matching [`Self::acquire_for_slot`] semantics) and returns `None`.
    #[allow(clippy::too_many_arguments)]
    pub fn take_existing_for_slot(
        &self,
        addr: &ParsedAddress,
        session_id: &str,
        perm: &str,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        account_slot_id: Option<&str>,
    ) -> Option<C> {
        let key = Self::make_key_for_slot(
            addr,
            session_id,
            perm,
            working_dir,
            model_hint,
            effort_hint,
            account_slot_id,
        );
        let identity = addr.identity_owned();
        let mut hit: Option<C> = None;
        let mut stale_children: Vec<C> = Vec::new();

        {
            let mut slots = lock_unpoisoned(&self.inner.slots);
            if let Some(pos) = slots.iter().position(|(k, _)| k == &key)
                && let Some((_, slot)) = slots.remove(pos)
            {
                if slot.child.is_alive() {
                    hit = Some(slot.child);
                } else {
                    stale_children.push(slot.child);
                }
            }

            if hit.is_none() {
                // Close any stale warm child for the same `(site, id)` identity.
                let mut kept = VecDeque::with_capacity(slots.len());
                while let Some((existing_key, slot)) = slots.pop_front() {
                    if existing_key.0 == identity {
                        stale_children.push(slot.child);
                    } else {
                        kept.push_back((existing_key, slot));
                    }
                }
                *slots = kept;
            }
        }

        if hit.is_some() {
            return hit;
        }
        for stale in stale_children {
            stale.close();
        }
        None
    }

    /// Acquire a matching live warm child scoped to `account_slot_id`, or close stale children for the same identity and spawn a new one.
    #[allow(clippy::too_many_arguments)]
    pub fn acquire_for_slot<F>(
        &self,
        addr: &ParsedAddress,
        session_id: &str,
        perm: &str,
        working_dir: &Path,
        model_hint: Option<&str>,
        effort_hint: Option<&str>,
        account_slot_id: Option<&str>,
        spawn_fn: F,
    ) -> Result<C, WorkerError>
    where
        F: FnOnce(&str, &str, &Path, Option<&str>, Option<&str>) -> Result<C, WorkerError>,
    {
        if let Some(child) = self.take_existing_for_slot(
            addr,
            session_id,
            perm,
            working_dir,
            model_hint,
            effort_hint,
            account_slot_id,
        ) {
            return Ok(child);
        }

        let canon_dir = realpath_best_effort(working_dir);
        spawn_fn(session_id, perm, &canon_dir, model_hint, effort_hint)
    }

    /// Return a child to the warm pool on clean completion, or close it otherwise.
    pub fn release(
        &self,
        key: WarmPoolKey,
        child: C,
        outcome: TurnState,
        cancelled_or_aborted: bool,
    ) {
        let should_pool = outcome == TurnState::Completed
            && !cancelled_or_aborted
            && self.inner.max_warm_sessions > 0
            && !self.inner.stop_flag.load(Ordering::Acquire)
            && child.is_alive();
        if !should_pool {
            child.close();
            return;
        }

        let now = Instant::now();
        let mut evicted: Vec<C> = Vec::new();
        {
            let mut slots = lock_unpoisoned(&self.inner.slots);
            if self.inner.stop_flag.load(Ordering::Acquire) {
                evicted.push(child);
            } else {
                if let Some(pos) = slots.iter().position(|(k, _)| k == &key)
                    && let Some((_, old_slot)) = slots.remove(pos)
                {
                    evicted.push(old_slot.child);
                }
                while slots.len() >= self.inner.max_warm_sessions {
                    if let Some((_, lru_slot)) = slots.pop_front() {
                        evicted.push(lru_slot.child);
                    }
                }
                slots.push_back((
                    key,
                    WarmSlot {
                        child,
                        last_used_at: now,
                    },
                ));
                self.inner.wake_reaper();
            }
        }

        for old_child in evicted {
            old_child.close();
        }
    }

    pub fn reap_expired_idle(&self) -> usize {
        self.inner.reap_expired_at(Instant::now())
    }

    /// Immediately close and evict all pooled warm processes bound to `slot_id`.
    pub fn evict_slot(&self, slot_id: &str) -> usize {
        let target = slot_id.trim();
        if target.is_empty() {
            return 0;
        }
        let mut evicted = Vec::new();
        {
            let mut slots = lock_unpoisoned(&self.inner.slots);
            let mut kept = VecDeque::with_capacity(slots.len());
            while let Some((key, slot)) = slots.pop_front() {
                if key.6 == target {
                    evicted.push(slot.child);
                } else {
                    kept.push_back((key, slot));
                }
            }
            *slots = kept;
        }
        let count = evicted.len();
        for child in evicted {
            child.close();
        }
        count
    }

    pub fn terminate_all(&self) -> usize {
        self.inner.stop_flag.store(true, Ordering::Release);
        self.inner.wake_reaper();
        let children: Vec<C> = {
            let mut slots = lock_unpoisoned(&self.inner.slots);
            slots.drain(..).map(|(_, slot)| slot.child).collect()
        };
        let count = children.len();
        for child in children {
            child.close();
        }
        count
    }

    pub fn close(&self) {
        let _ = self.terminate_all();
        let handle = lock_unpoisoned(&self.reaper_thread).take();
        if let Some(h) = handle {
            let _ = h.join();
        }
    }

    pub fn len(&self) -> usize {
        lock_unpoisoned(&self.inner.slots).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<C: WarmChild> Drop for WarmSessionPool<C> {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::parse_address;
    use std::sync::atomic::AtomicUsize;

    #[derive(Clone)]
    struct FakeChild {
        id: usize,
        alive: Arc<AtomicBool>,
        closed: Arc<AtomicBool>,
    }

    impl FakeChild {
        fn new(id: usize) -> Self {
            Self {
                id,
                alive: Arc::new(AtomicBool::new(true)),
                closed: Arc::new(AtomicBool::new(false)),
            }
        }

        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::SeqCst)
        }
    }

    impl WarmChild for FakeChild {
        fn is_alive(&self) -> bool {
            self.alive.load(Ordering::SeqCst)
        }

        fn close(&self) {
            self.alive.store(false, Ordering::SeqCst);
            self.closed.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn keying_eviction_outcome_and_stale_identity_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let pool: WarmSessionPool<FakeChild> =
            WarmSessionPool::new_with_options(2, Duration::from_secs(60), None, false);

        let a1 = parse_address("alice@site~1").unwrap();
        let a2 = parse_address("bob@site~2").unwrap();
        let a3 = parse_address("carol@site~3").unwrap();
        let spawned = Arc::new(AtomicUsize::new(0));

        let c1 = pool
            .acquire(&a1, "s1", "workspace-write", dir.path(), Some("m1"), None, |_, _, _, _, _| {
                spawned.fetch_add(1, Ordering::SeqCst);
                Ok(FakeChild::new(1))
            })
            .unwrap();
        let k1 = WarmSessionPool::<FakeChild>::make_key(
            &a1,
            "s1",
            "workspace-write",
            dir.path(),
            Some("m1"),
            None,
        );
        pool.release(k1.clone(), c1.clone(), TurnState::Completed, false);
        assert_eq!(pool.len(), 1);

        // Exact key hit reuses the live warm child without spawning.
        let reused = pool
            .acquire(&a1, "s1", "workspace-write", dir.path(), Some("m1"), None, |_, _, _, _, _| {
                spawned.fetch_add(1, Ordering::SeqCst);
                Ok(FakeChild::new(99))
            })
            .unwrap();
        assert_eq!(reused.id, 1);
        assert_eq!(spawned.load(Ordering::SeqCst), 1);

        // Changing session_id for the same identity closes the stale warm child.
        pool.release(k1.clone(), reused, TurnState::Completed, false);
        let c1_new = pool
            .acquire(&a1, "s2", "workspace-write", dir.path(), Some("m1"), None, |_, _, _, _, _| {
                Ok(FakeChild::new(2))
            })
            .unwrap();
        assert!(c1.is_closed());
        assert_eq!(pool.len(), 0);

        // Fill pool to capacity (2) and verify LRU eviction.
        let k1_new = WarmSessionPool::<FakeChild>::make_key(
            &a1,
            "s2",
            "workspace-write",
            dir.path(),
            Some("m1"),
            None,
        );
        let k2 = WarmSessionPool::<FakeChild>::make_key(
            &a2,
            "s2",
            "read-only",
            dir.path(),
            None,
            None,
        );
        let k3 = WarmSessionPool::<FakeChild>::make_key(
            &a3,
            "s3",
            "read-only",
            dir.path(),
            None,
            None,
        );
        let c2 = FakeChild::new(3);
        let c3 = FakeChild::new(4);
        pool.release(k1_new, c1_new.clone(), TurnState::Completed, false);
        pool.release(k2, c2.clone(), TurnState::Completed, false);
        pool.release(k3, c3.clone(), TurnState::Completed, false);
        assert_eq!(pool.len(), 2);
        assert!(c1_new.is_closed());
        assert!(!c2.is_closed());
        assert!(!c3.is_closed());

        // Non-completed or cancelled/aborted releases must close immediately and not pool.
        let c_fail = FakeChild::new(5);
        pool.release(
            WarmSessionPool::<FakeChild>::make_key(&a1, "sx", "read-only", dir.path(), None, None),
            c_fail.clone(),
            TurnState::Failed,
            false,
        );
        assert!(c_fail.is_closed());

        let c_cancel = FakeChild::new(6);
        pool.release(
            WarmSessionPool::<FakeChild>::make_key(&a1, "sy", "read-only", dir.path(), None, None),
            c_cancel.clone(),
            TurnState::Completed,
            true,
        );
        assert!(c_cancel.is_closed());
        assert_eq!(pool.len(), 2);

        assert_eq!(pool.terminate_all(), 2);
        assert!(pool.is_empty());
        assert!(c2.is_closed());
        assert!(c3.is_closed());
    }

    #[test]
    fn reaper_timer_closes_expired_idle_children() {
        let dir = tempfile::tempdir().unwrap();
        let pool: WarmSessionPool<FakeChild> = WarmSessionPool::new_with_options(
            4,
            Duration::from_millis(60),
            Some(Duration::from_millis(20)),
            true,
        );
        let addr = parse_address("alice@local~1").unwrap();
        let key = WarmSessionPool::<FakeChild>::make_key(&addr, "s1", "read-only", dir.path(), None, None);
        let child = FakeChild::new(10);
        pool.release(key, child.clone(), TurnState::Completed, false);
        assert_eq!(pool.len(), 1);

        let deadline = Instant::now() + Duration::from_secs(2);
        while !child.is_closed() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(15));
        }
        assert!(child.is_closed());
        assert!(pool.is_empty());
        pool.close();
    }

    #[test]
    fn slot_keying_and_evict_slot() {
        let dir = tempfile::tempdir().unwrap();
        let pool: WarmSessionPool<FakeChild> =
            WarmSessionPool::new_with_options(4, Duration::from_secs(60), None, false);

        let a1 = parse_address("alice@site~1").unwrap();
        let a2 = parse_address("bob@site~2").unwrap();
        let a3 = parse_address("carol@site~3").unwrap();

        let k1 = WarmSessionPool::<FakeChild>::make_key_for_slot(
            &a1,
            "s1",
            "workspace-write",
            dir.path(),
            None,
            None,
            Some("slot-a"),
        );
        let k2 = WarmSessionPool::<FakeChild>::make_key_for_slot(
            &a2,
            "s2",
            "workspace-write",
            dir.path(),
            None,
            None,
            Some("slot-a"),
        );
        let k3 = WarmSessionPool::<FakeChild>::make_key_for_slot(
            &a3,
            "s3",
            "workspace-write",
            dir.path(),
            None,
            None,
            Some("slot-b"),
        );
        let c1 = FakeChild::new(1);
        let c2 = FakeChild::new(2);
        let c3 = FakeChild::new(3);
        pool.release(k1, c1.clone(), TurnState::Completed, false);
        pool.release(k2, c2.clone(), TurnState::Completed, false);
        pool.release(k3, c3.clone(), TurnState::Completed, false);
        assert_eq!(pool.len(), 3);

        // Acquiring same identity with different slot_id must miss & close old child.
        let c3_switched = pool
            .acquire_for_slot(
                &a3,
                "s3",
                "workspace-write",
                dir.path(),
                None,
                None,
                Some("slot-c"),
                |_, _, _, _, _| Ok(FakeChild::new(99)),
            )
            .unwrap();
        assert_eq!(c3_switched.id, 99);
        assert!(c3.is_closed());
        assert_eq!(pool.len(), 2);

        // Put c3_switched back under slot-c, then evict slot-a: only c1 and c2 close.
        let k3c = WarmSessionPool::<FakeChild>::make_key_for_slot(
            &a3,
            "s3",
            "workspace-write",
            dir.path(),
            None,
            None,
            Some("slot-c"),
        );
        pool.release(k3c, c3_switched.clone(), TurnState::Completed, false);
        assert_eq!(pool.evict_slot("slot-a"), 2);
        assert!(c1.is_closed());
        assert!(c2.is_closed());
        assert!(!c3_switched.is_closed());
        assert_eq!(pool.len(), 1);
    }

    #[test]
    fn take_existing_for_slot_hits_live_and_closes_stale_mismatch() {
        let dir = tempfile::tempdir().unwrap();
        let pool: WarmSessionPool<FakeChild> =
            WarmSessionPool::new_with_options(4, Duration::from_secs(60), None, false);
        let a1 = parse_address("alice@site~1").unwrap();

        assert!(
            pool.take_existing_for_slot(
                &a1,
                "s1",
                "full-access",
                dir.path(),
                Some("m1"),
                None,
                Some("slot-1"),
            )
            .is_none()
        );

        let k1 = WarmSessionPool::<FakeChild>::make_key_for_slot(
            &a1,
            "s1",
            "full-access",
            dir.path(),
            Some("m1"),
            None,
            Some("slot-1"),
        );
        let c1 = FakeChild::new(11);
        pool.release(k1.clone(), c1.clone(), TurnState::Completed, false);

        let taken = pool
            .take_existing_for_slot(
                &a1,
                "s1",
                "full-access",
                dir.path(),
                Some("m1"),
                None,
                Some("slot-1"),
            )
            .expect("expected live warm hit");
        assert_eq!(taken.id, 11);
        assert_eq!(pool.len(), 0);

        // Put it back, then query with a different model_hint -> miss & closes stale child.
        pool.release(k1, taken, TurnState::Completed, false);
        assert!(
            pool.take_existing_for_slot(
                &a1,
                "s1",
                "full-access",
                dir.path(),
                Some("m2"),
                None,
                Some("slot-1"),
            )
            .is_none()
        );
        assert!(c1.is_closed());
        assert_eq!(pool.len(), 0);
    }
}
