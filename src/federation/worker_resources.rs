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

pub(super) fn current(sample: &WorkerResources, now: DateTime<Utc>) -> bool {
    let age = now - sample.sampled_at;
    age >= Duration::seconds(-5) && age < Duration::seconds(30)
}

#[derive(Default)]
pub(super) struct ResourceCache {
    samples: Mutex<HashMap<String, HashMap<String, WorkerResources>>>,
}

impl ResourceCache {
    pub(super) fn record(&self, report: ResourceReport, now: DateTime<Utc>) -> FedResult<()> {
        let harness = report.harness.trim().to_ascii_lowercase();
        let sample = report.resources;
        if harness.is_empty()
            || harness.len() > 128
            || sample.cpu_usage_pct > 100
            || sample.memory_usage_pct > 100
            || sample.disk_usage_pct > 100
        {
            return Err(FedError::BadRequest(
                "Invalid worker resource report".into(),
            ));
        }
        let mut samples = self.samples.lock().unwrap();
        samples.retain(|_, instances| {
            instances.retain(|_, prior| current(prior, now));
            !instances.is_empty()
        });
        if !current(&sample, now) {
            return Ok(());
        }
        let instances = samples.entry(harness).or_default();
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
        let samples = self.samples.lock().unwrap();
        let instances = samples.get(harness)?;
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

    #[test]
    fn lease_owner_wins_and_expiration_does_not_fall_back_to_another_instance() {
        let cache = ResourceCache::default();
        let now = Utc::now();
        let owner = Uuid::new_v4();
        let other = Uuid::new_v4();
        for (id, age) in [(owner, 29), (other, 0)] {
            cache
                .record(
                    ResourceReport {
                        harness: "Codex".into(),
                        worker_instance_id: id,
                        resources: WorkerResources {
                            cpu_usage_pct: 50,
                            memory_usage_pct: 50,
                            memory_available_bytes: 1024,
                            disk_usage_pct: 50,
                            disk_available_bytes: 2048,
                            sampled_at: now - Duration::seconds(age),
                        },
                    },
                    now,
                )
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
