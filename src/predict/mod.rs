//! Per-user as-you-type word completion runtime for Studio prompt composers.
//!
//! Shares a single immutable `&'static WebPrior` across the server process while
//! strictly isolating learned N-gram histories per canonical user identity (`actor`),
//! preventing private project/thread vocabulary from ever leaking across users.

pub mod lz4;
pub mod ngram;
pub mod prose;

use std::collections::HashMap;
use std::sync::Mutex;

use ngram::NgramPredictor;

/// Maximum number of active per-user predictors kept warm in RAM (LRU-evicted).
/// Evicted users re-hydrate seamlessly from their own authored SQLite posts on next use.
pub const MAX_CACHED_USER_PREDICTORS: usize = 32;

/// Maximum recent user-authored posts replayed when cold-hydrating a user's predictor.
pub const COLD_HYDRATE_POST_LIMIT: i64 = 500;

/// Maximum UTF-8 tail of `before` inspected per completion request.
pub const MAX_BEFORE_BYTES: usize = 4096;

/// Maximum UTF-8 byte length of a single word `prefix`.
pub const MAX_PREFIX_BYTES: usize = 128;

#[derive(Clone, Copy, Debug)]
pub struct Query<'a> {
    pub before: &'a str,
    pub prefix: &'a str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub suffix: String,
    pub confidence: f32,
}

struct UserPredictorEntry {
    predictor: NgramPredictor,
    pending_live_posts: Vec<String>,
    hydrated: bool,
    last_touch: u64,
}

struct PoolInner {
    tick: u64,
    users: HashMap<String, UserPredictorEntry>,
}

/// Thread-safe, per-user isolated word-prediction pool attached to [`crate::federation::FederationEngine`].
pub struct UserPredictRuntime {
    inner: Mutex<PoolInner>,
}

impl Default for UserPredictRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl UserPredictRuntime {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(PoolInner {
                tick: 0,
                users: HashMap::new(),
            }),
        }
    }

    /// Check whether `user_key` already has a hydrated predictor in the LRU cache.
    pub fn is_user_hydrated(&self, user_key: &str) -> bool {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.users.get(user_key).is_some_and(|e| e.hydrated)
    }

    /// Install cold-hydrated historical posts (chronological order, oldest first) for `user_key`.
    /// Any live posts observed concurrently while SQLite history was loading are replayed on top.
    pub fn hydrate_user(&self, user_key: &str, chronological_posts: &[String]) {
        let Ok(mut predictor) = NgramPredictor::new() else {
            return;
        };
        for post in chronological_posts {
            predictor.observe(post);
        }

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.users.get(user_key).is_some_and(|e| e.hydrated) {
            return;
        }
        let pending = guard
            .users
            .remove(user_key)
            .map(|e| e.pending_live_posts)
            .unwrap_or_default();
        for live in &pending {
            predictor.observe(live);
        }
        Self::evict_if_full(&mut guard, user_key);
        guard.tick = guard.tick.wrapping_add(1);
        let touch = guard.tick;
        guard.users.insert(
            user_key.to_owned(),
            UserPredictorEntry {
                predictor,
                pending_live_posts: Vec::new(),
                hydrated: true,
                last_touch: touch,
            },
        );
    }

    /// Observe a newly committed prompt/reply only if `user_key` is already hydrated in RAM.
    /// (If not yet hydrated, future cold-hydration from `studio_thread_posts` will include it
    /// without double-counting.)
    pub fn observe_if_hydrated(&self, user_key: &str, prompt: &str) {
        if prompt.trim().is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let PoolInner { tick, users } = &mut *guard;
        if let Some(entry) = users.get_mut(user_key) {
            *tick = tick.wrapping_add(1);
            entry.last_touch = *tick;
            if entry.hydrated {
                entry.predictor.observe(prompt);
            } else {
                entry.pending_live_posts.push(prompt.to_owned());
            }
        }
    }

    /// Observe a newly submitted prompt/reply authored by `user_key`.
    pub fn observe(&self, user_key: &str, prompt: &str) {
        if prompt.trim().is_empty() {
            return;
        }
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.tick = guard.tick.wrapping_add(1);
        let touch = guard.tick;
        if let Some(entry) = guard.users.get_mut(user_key) {
            entry.last_touch = touch;
            if entry.hydrated {
                entry.predictor.observe(prompt);
            } else {
                entry.pending_live_posts.push(prompt.to_owned());
            }
            return;
        }
        let Ok(mut predictor) = NgramPredictor::new() else {
            return;
        };
        predictor.observe(prompt);
        Self::evict_if_full(&mut guard, user_key);
        guard.users.insert(
            user_key.to_owned(),
            UserPredictorEntry {
                predictor,
                pending_live_posts: vec![prompt.to_owned()],
                hydrated: false,
                last_touch: touch,
            },
        );
    }

    /// Complete `prefix` given preceding text `before` strictly using `user_key`'s personal predictor.
    pub fn complete(&self, user_key: &str, before: &str, prefix: &str) -> Option<Suggestion> {
        if prefix.is_empty() || prefix.len() > MAX_PREFIX_BYTES {
            return None;
        }
        if !prefix.chars().all(prose::is_word_char) {
            return None;
        }
        let before_tail = if before.len() > MAX_BEFORE_BYTES {
            let cut = before.ceil_char_boundary(before.len() - MAX_BEFORE_BYTES);
            &before[cut..]
        } else {
            before
        };

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.users.contains_key(user_key) {
            let predictor = NgramPredictor::new().ok()?;
            Self::evict_if_full(&mut guard, user_key);
            guard.tick = guard.tick.wrapping_add(1);
            let touch = guard.tick;
            guard.users.insert(
                user_key.to_owned(),
                UserPredictorEntry {
                    predictor,
                    pending_live_posts: Vec::new(),
                    hydrated: false,
                    last_touch: touch,
                },
            );
        }
        guard.tick = guard.tick.wrapping_add(1);
        let touch = guard.tick;
        let entry = guard.users.get_mut(user_key)?;
        entry.last_touch = touch;
        entry.predictor.complete(&Query {
            before: before_tail,
            prefix,
        })
    }

    fn evict_if_full(pool: &mut PoolInner, incoming_key: &str) {
        if pool.users.contains_key(incoming_key) || pool.users.len() < MAX_CACHED_USER_PREDICTORS {
            return;
        }
        if let Some(oldest_key) = pool
            .users
            .iter()
            .min_by_key(|(_, entry)| entry.last_touch)
            .map(|(k, _)| k.clone())
        {
            pool.users.remove(&oldest_key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn suffix(engine: &mut NgramPredictor, before: &str, prefix: &str) -> Option<String> {
        engine.complete(&Query { before, prefix }).map(|s| s.suffix)
    }

    fn observe_times(engine: &mut NgramPredictor, prompt: &str, times: usize) {
        for _ in 0..times {
            engine.observe(prompt);
        }
    }

    #[test]
    fn finished_word_holds_its_own_mass() {
        let mut engine = NgramPredictor::new().unwrap();
        assert_eq!(suffix(&mut engine, "", "th").as_deref(), Some("e"));
        assert_eq!(suffix(&mut engine, "", "the"), None);
    }

    #[test]
    fn ghost_stays_while_typing_through_it() {
        let mut engine = NgramPredictor::new().unwrap();
        observe_times(&mut engine, "can you refactor the parser module", 20);
        observe_times(&mut engine, "the refactoring went well overall", 8);
        assert_eq!(suffix(&mut engine, "can you ", "re").as_deref(), Some("factor"));
        assert_eq!(suffix(&mut engine, "can you ", "ref").as_deref(), Some("actor"));
        assert_eq!(suffix(&mut engine, "can you ", "refa").as_deref(), Some("ctor"));
    }

    #[test]
    fn one_off_typos_are_never_offered_until_repeated_jargon() {
        let mut engine = NgramPredictor::new().unwrap();
        engine.observe("please check the iterastion count and the zqorbit value");
        let typo = "iterastion";
        for k in 2..typo.len() {
            assert_ne!(
                suffix(&mut engine, "check the ", &typo[..k]).as_deref(),
                Some(&typo[k..])
            );
        }
        assert_ne!(suffix(&mut engine, "the ", "zq").as_deref(), Some("orbit"));
        observe_times(&mut engine, "please check the zqorbit value", 2);
        assert_eq!(suffix(&mut engine, "the ", "zq").as_deref(), Some("orbit"));
    }

    #[test]
    fn learned_casing_and_single_letter_context_completion() {
        let mut engine = NgramPredictor::new().unwrap();
        observe_times(&mut engine, "log in with OAuth and open the PRs page", 4);
        assert_eq!(suffix(&mut engine, "log in with ", "OA").as_deref(), Some("uth"));
        assert_eq!(suffix(&mut engine, "open the ", "PR").as_deref(), Some("s"));
        assert_eq!(suffix(&mut engine, "log in with ", "oa").as_deref(), Some("uth"));

        observe_times(&mut engine, "can you help me figure out why the build fails", 3);
        observe_times(&mut engine, "I need to figure out the release notes", 2);
        assert_eq!(
            suffix(&mut engine, "Can you help me figure ", "o").as_deref(),
            Some("ut")
        );
        assert_eq!(suffix(&mut engine, "", "I"), None);
    }

    #[test]
    fn snapshot_round_trips_and_rejects_corrupt_or_unknown_versions() {
        let queries = [
            ("can you ", "ref"),
            ("log in with ", "OA"),
            ("", "th"),
            ("please check the ", "zq"),
            ("the ", "par"),
        ];
        let mut engine = NgramPredictor::new().unwrap();
        observe_times(&mut engine, "can you refactor the parser module", 5);
        observe_times(&mut engine, "log in with OAuth then check the zqorbit value", 3);
        let expected: Vec<_> = queries
            .iter()
            .map(|&(before, prefix)| engine.complete(&Query { before, prefix }))
            .collect();
        let bytes = engine.to_snapshot().unwrap();

        let mut restored = NgramPredictor::from_snapshot(&bytes).unwrap();
        let actual: Vec<_> = queries
            .iter()
            .map(|&(before, prefix)| restored.complete(&Query { before, prefix }))
            .collect();
        assert_eq!(actual, expected);
        assert!(actual.iter().filter(|h| h.is_some()).count() >= 4);

        let mut future = bytes.clone();
        future[8] = future[8].wrapping_add(1);
        assert!(NgramPredictor::from_snapshot(&future).is_err());
        assert!(NgramPredictor::from_snapshot(&bytes[..bytes.len() - 5]).is_err());
    }

    #[test]
    fn per_user_isolation_never_leaks_vocabulary_between_users() {
        let runtime = UserPredictRuntime::new();
        runtime.hydrate_user(
            "alice@site-a~11111111-2222-4333-8444-555555555555",
            &[
                "please verify the xylophonetoken module carefully".to_owned(),
                "we updated the xylophonetoken configuration today".to_owned(),
                "check the xylophonetoken latency numbers".to_owned(),
            ],
        );
        runtime.hydrate_user("bob@site-a~22222222-3333-4444-8555-666666666666", &[]);

        let alice_pick = runtime.complete(
            "alice@site-a~11111111-2222-4333-8444-555555555555",
            "please check the ",
            "xyloph",
        );
        assert_eq!(
            alice_pick.as_ref().map(|s| s.suffix.as_str()),
            Some("onetoken")
        );

        let bob_pick = runtime.complete(
            "bob@site-a~22222222-3333-4444-8555-666666666666",
            "please check the ",
            "xyloph",
        );
        assert_ne!(
            bob_pick.as_ref().map(|s| s.suffix.as_str()),
            Some("onetoken"),
            "Alice's private vocabulary must never leak into Bob's predictor"
        );
    }
}
