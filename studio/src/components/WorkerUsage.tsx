import { useEffect, useState } from 'react';
import { ProgressBar, Tile } from '@carbon/react';
import { apiListWorkerResources, apiThreadWorkers } from '../api/httpClient';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useSliceT } from '../i18n';
import { formatLocalDateTime } from '../lib/localTime';
import type { WorkerResource } from '../types/models';
import './WorkerUsage.scss';

const SAMPLE_TTL_MS = 30_000;
const CLOCK_SKEW_MS = 5_000;
const POLL_MS = 10_000;
const REQUEST_TIMEOUT_MS = 20_000;

type Entry = Pick<WorkerResource, 'address' | 'resources'>;

export function WorkerUsageRow({ entry, now }: { entry: Entry; now: number }) {
  const t = useSliceT(IDENTITY_MESSAGES);
  const r = entry.resources;
  const age = r ? now - Date.parse(r.sampledAt) : Infinity;
  const available = (bytes: number) => t('resourceAvailable', { size: (bytes / 2 ** 30).toFixed(1) });
  return (
    <Tile className="cb-worker-usage-row">
      <strong className="mono">{entry.address}</strong>
      {r && age >= -CLOCK_SKEW_MS && age < SAMPLE_TTL_MS ? (
        <>
          <time className="cb-text-helper" dateTime={r.sampledAt}>{formatLocalDateTime(r.sampledAt)}</time>
          <div className="cb-worker-usage-metrics">
            <ProgressBar label={`${t('resourceCpu')} ${r.cpuUsagePct}%`} value={r.cpuUsagePct} max={100} size="small" />
            <ProgressBar label={`${t('resourceMemory')} ${r.memoryUsagePct}%`} value={r.memoryUsagePct} max={100} size="small" helperText={available(r.memoryAvailableBytes)} />
            <ProgressBar label={`${t('resourceDisk')} ${r.diskUsagePct}%`} value={r.diskUsagePct} max={100} size="small" helperText={available(r.diskAvailableBytes)} />
          </div>
        </>
      ) : <span className="cb-text-helper">{t('resourceUnavailable')}</span>}
    </Tile>
  );
}

function useWorkerUsage(thread?: string) {
  const [entries, setEntries] = useState<Entry[]>([]);
  const [now, setNow] = useState(Date.now);
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    let active: AbortController | undefined;
    async function refresh() {
      if (active || document.hidden) return;
      const controller = new AbortController();
      const { signal } = controller;
      active = controller;
      const timeout = window.setTimeout(() => controller.abort(), REQUEST_TIMEOUT_MS);
      try {
        const rows = thread
          ? await apiThreadWorkers(thread, signal)
          : (await apiListWorkerResources(signal)).filter(w => w.isLocal);
        if (signal.aborted) return;
        setNow(Date.now());
        setEntries(rows);
        setFailed(false);
      } catch {
        if (active !== controller) return;
        setEntries([]);
        setFailed(true);
      } finally {
        window.clearTimeout(timeout);
        active = undefined;
      }
    }
    const requestRefresh = () => { void refresh(); };
    requestRefresh();
    const poll = window.setInterval(requestRefresh, POLL_MS);
    document.addEventListener('visibilitychange', requestRefresh);
    return () => {
      active?.abort();
      active = undefined;
      window.clearInterval(poll);
      document.removeEventListener('visibilitychange', requestRefresh);
    };
  }, [thread]);
  useEffect(() => {
    // Wake only when a sample expires, including while a peer stalls.
    const deadlines = entries.flatMap(({ resources }) => resources
      ? [Date.parse(resources.sampledAt) + SAMPLE_TTL_MS] : []);
    const next = Math.min(...deadlines.filter(deadline => deadline > now));
    if (!Number.isFinite(next)) return;
    const timer = window.setTimeout(() => setNow(Date.now()), Math.max(0, next - Date.now()));
    return () => window.clearTimeout(timer);
  }, [entries, now]);
  return { entries, failed, now };
}

export function WorkerUsage({ query, thread }: { query: string; thread?: string }) {
  const t = useSliceT(IDENTITY_MESSAGES);
  const { entries, failed, now } = useWorkerUsage(thread);
  const search = query.trim().toLowerCase();
  const visible = entries.filter(w => w.address.toLowerCase().includes(search));
  if (!failed && !visible.length) return null;
  return (
    <section className="cb-worker-usage">
      <h3 className="cb-site-section-title">{t('resourceUsage')}</h3>
      <span className="cb-text-helper">{t(thread ? 'resourceThread' : 'resourceLocal')}</span>
      {failed && <span role="status">{t('resourceError')}</span>}
      {visible.map(entry => <WorkerUsageRow key={entry.address} entry={entry} now={now} />)}
    </section>
  );
}
