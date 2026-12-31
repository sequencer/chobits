//! Ephemeral telemetry. Only claims and leases determine worker presence.
use super::types::{FedError, FedResult, WorkerResources};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use std::{collections::HashMap, sync::Mutex};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ResourceReport {
    harness: String,
    worker_instance_id: Uuid,
    #[serde(flatten)]
    resources: WorkerResources,
}

const SAMPLE_TTL: Duration = Duration::seconds(30);

pub(super) fn current(sample: &WorkerResources, now: DateTime<Utc>) -> bool {
    let age = now - sample.sampled_at;
    age >= Duration::seconds(-5) && age < SAMPLE_TTL
}

#[derive(Default)]
pub(super) struct ResourceCache {
    state: Mutex<CacheState>,
}

#[derive(Default)]
struct CacheState {
    samples: HashMap<String, HashMap<String, WorkerResources>>,
    next_sweep: Option<DateTime<Utc>>,
}

impl ResourceCache {
    pub(super) fn record(&self, report: ResourceReport, now: DateTime<Utc>) -> FedResult<()> {
        let harness = report.harness.trim().to_ascii_lowercase();
        let sample = report.resources;
        if harness.is_empty() || harness.len() > 128 || !sample.valid_percentages() {
            return Err(FedError::BadRequest(
                "Invalid worker resource report".into(),
            ));
        }
        if !current(&sample, now) {
            return Ok(());
        }
        let mut state = self.state.lock().unwrap();
        // Reads check freshness independently. Sweep at most once per TTL.
        if state.next_sweep.is_none_or(|deadline| now >= deadline) {
            state.samples.retain(|_, instances| {
                instances.retain(|_, prior| current(prior, now));
                !instances.is_empty()
            });
            state.next_sweep = Some(now + SAMPLE_TTL);
        }
        let instances = state.samples.entry(harness).or_default();
        let key = report.worker_instance_id.to_string();
        if instances
            .get(&key)
            .is_none_or(|old| old.sampled_at < sample.sampled_at)
        {
            instances.insert(key, sample);
        }
        Ok(())
    }

    // Idle polls have no durable owner. Once leased, never substitute another
    // process's host metrics, even if its sample is newer.
    pub(super) fn latest(
        &self,
        harness: &str,
        owner: Option<&str>,
        now: DateTime<Utc>,
    ) -> Option<WorkerResources> {
        let state = self.state.lock().unwrap();
        let instances = state.samples.get(harness)?;
        match owner {
            Some(id) => instances.get(id).filter(|s| current(s, now)),
            None => instances
                .values()
                .filter(|s| current(s, now))
                .max_by_key(|s| s.sampled_at),
        }
        .cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(id: Uuid, sampled_at: DateTime<Utc>) -> ResourceReport {
        ResourceReport {
            harness: "Codex".into(),
            worker_instance_id: id,
            resources: WorkerResources {
                cpu_usage_pct: 50,
                memory_usage_pct: 50,
                memory_available_bytes: 1024,
                disk_usage_pct: 50,
                disk_available_bytes: 2048,
                sampled_at,
            },
        }
    }

    #[test]
    fn expired_samples_are_hidden_before_the_next_sweep() {
        let cache = ResourceCache::default();
        let now = Utc::now();
        let old = Uuid::new_v4();
        let live = Uuid::new_v4();
        cache
            .record(report(old, now - Duration::seconds(29)), now)
            .unwrap();
        let later = now + Duration::seconds(2);
        cache.record(report(live, later), later).unwrap();
        assert!(
            cache
                .latest("codex", Some(&old.to_string()), later)
                .is_none()
        );
        assert_eq!(cache.state.lock().unwrap().samples["codex"].len(), 2);
        cache
            .record(report(live, now + SAMPLE_TTL), now + SAMPLE_TTL)
            .unwrap();
        assert_eq!(cache.state.lock().unwrap().samples["codex"].len(), 1);
    }

    #[test]
    fn lease_owner_wins_and_expiration_does_not_fall_back_to_another_instance() {
        let cache = ResourceCache::default();
        let now = Utc::now();
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        for (id, age) in [(owner, 29), (other, 0)] {
            cache
                .record(report(id, now - Duration::seconds(age)), now)
                .unwrap();
        }
        assert_eq!(cache.latest("codex", None, now).unwrap().sampled_at, now);
        assert_eq!(
            cache
                .latest("codex", Some(&owner.to_string()), now)
                .unwrap()
                .sampled_at,
            now - Duration::seconds(29)
        );
        assert!(
            cache
                .latest(
                    "codex",
                    Some(&owner.to_string()),
                    now + Duration::seconds(1)
                )
                .is_none()
        );
    }
}
