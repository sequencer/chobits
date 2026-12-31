//! Host usage for the worker catalog. Sampling never blocks claims or checkpoints.
use crate::{ResourceReport, WorkerConfig, WorkerError};
use std::{path::Path, sync::mpsc, time::Duration};
use uuid::Uuid;

fn used(total: u64, available: u64) -> Option<u8> {
    if total == 0 || available > total {
        return None;
    }
    Some((((total - available) as u128 * 100 + total as u128 / 2) / total as u128) as u8)
}

fn cpu(stat: &str) -> Option<(u64, u64)> {
    let mut fields = stat.lines().next()?.split_whitespace();
    if fields.next()? != "cpu" {
        return None;
    }
    // Exclude guest and guest_nice, already counted in user and nice.
    let mut ticks = [0u64; 8];
    for tick in &mut ticks {
        *tick = fields.next()?.parse().ok()?;
    }
    Some((
        ticks.into_iter().try_fold(0u64, u64::checked_add)?,
        ticks[3].checked_add(ticks[4])?,
    ))
}

fn memory(info: &str) -> Option<(u8, u64)> {
    let bytes = |key: &str| {
        info.lines()
            .find_map(|line| line.strip_prefix(key))?
            .trim()
            .strip_suffix("kB")?
            .trim()
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    let available = bytes("MemAvailable:")?;
    Some((used(bytes("MemTotal:")?, available)?, available))
}

fn disk(path: &Path) -> Option<(u8, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut data = std::mem::MaybeUninit::uninit();
    // SAFETY: path is NUL terminated and statvfs initializes data on success.
    let stat = unsafe {
        if libc::statvfs(path.as_ptr(), data.as_mut_ptr()) != 0 {
            return None;
        }
        data.assume_init()
    };
    let available = stat.f_bavail as u64;
    Some((
        used(stat.f_blocks as u64, available)?,
        available.checked_mul(stat.f_frsize as u64)?,
    ))
}

fn read_cpu() -> Option<(u64, u64)> {
    cpu(&std::fs::read_to_string("/proc/stat").ok()?)
}

fn sample(
    harness: &str,
    worker_instance_id: Uuid,
    path: &Path,
    prev: (u64, u64),
    now: (u64, u64),
) -> Option<ResourceReport> {
    let cpu_usage_pct = used(now.0.checked_sub(prev.0)?, now.1.checked_sub(prev.1)?)?;
    let (memory_usage_pct, memory_available_bytes) =
        memory(&std::fs::read_to_string("/proc/meminfo").ok()?)?;
    let (disk_usage_pct, disk_available_bytes) = disk(path)?;
    Some(ResourceReport {
        harness: harness.into(),
        worker_instance_id,
        cpu_usage_pct,
        memory_usage_pct,
        memory_available_bytes,
        disk_usage_pct,
        disk_available_bytes,
        sampled_at: chrono::Utc::now(),
    })
}

// Dropping the sender wakes the reporter on every exit path, including errors.
pub(crate) fn start(
    config: &WorkerConfig,
    instance: Uuid,
    interval: Duration,
    report: impl Fn(&ResourceReport) -> Result<(), WorkerError> + Send + 'static,
) -> mpsc::Sender<()> {
    let (stop, rx) = mpsc::channel();
    let root = crate::config::resolve_workspaces_root(config);
    let harness = config.harness_name.clone();
    if let Err(err) = std::thread::Builder::new()
        .name("worker-resources".into())
        .spawn(move || {
            let mut previous = read_cpu();
            while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(interval) {
                let current = read_cpu();
                if let Some(snapshot) = previous
                    .zip(current)
                    .and_then(|(a, b)| sample(&harness, instance, &root, a, b))
                    && let Err(err) = report(&snapshot)
                {
                    tracing::debug!(%err, "Worker resource report failed");
                }
                previous = current;
            }
        })
    {
        tracing::warn!(%err, "Worker resource monitor unavailable");
    }
    stop
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_host_counters() {
        assert_eq!(cpu("cpu 10 2 3 40 5 6 7 8 9 1\ncpu0 1"), Some((81, 45)));
        assert_eq!(cpu("cpu 1"), None);
        assert_eq!(
            memory("MemTotal: 100 kB\nMemFree: 1 kB\nMemAvailable: 25 kB"),
            Some((75, 25600))
        );
        assert_eq!(memory("MemFree: 1 kB"), None);
        assert_eq!(used(0, 0), None);
        assert_eq!(used(2, 3), None);
    }
    #[test]
    fn samples_workspace() {
        let root = tempfile::tempdir().unwrap();
        let report = sample("test", Uuid::nil(), root.path(), (100, 30), (200, 70)).unwrap();
        assert_eq!(report.cpu_usage_pct, 60);
        assert!(report.disk_usage_pct <= 100);
        assert!(sample("test", Uuid::nil(), root.path(), (200, 70), (100, 30)).is_none());
    }

    #[test]
    fn reporter_retries_and_stops_without_claims() {
        let root = tempfile::tempdir().unwrap();
        let mut cfg = WorkerConfig::test_default("test", "");
        cfg.workspaces_dir = Some(root.path().display().to_string());
        let (tx, rx) = mpsc::channel();
        let instance = Uuid::new_v4();
        let guard = start(&cfg, instance, Duration::from_millis(50), move |sample| {
            tx.send(serde_json::to_value(sample).unwrap()).unwrap();
            Err(WorkerError::Transient("offline".into()))
        });
        for _ in 0..2 {
            let sample = rx.recv_timeout(Duration::from_secs(3)).unwrap();
            assert_eq!(sample["harness"], "test");
            assert_eq!(sample["workerInstanceId"], instance.to_string());
            assert!(sample["memoryAvailableBytes"].is_u64());
            assert!(sample["sampledAt"].is_string());
        }
        drop(guard);
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        );
    }
}
