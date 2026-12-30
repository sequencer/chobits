import { afterEach, expect, it, vi } from 'vitest';
import { apiGetProjectActivity } from '../../api/httpClient';
import { normalizeThread } from '../../api/wireAdapters';
import { withActivity } from './useProjectActivity';

afterEach(() => vi.unstubAllGlobals());

it('uses local IDs and keeps partial previews out of the thread history', async () => {
  const items = [
    { type: 'post', seq: 1, body: 'Excerpt…' },
    { type: 'post', seq: 2, body: 'Agreement', fusedSourceSeqs: [1] },
    { type: 'run', runId: 'a', status: 'running' },
  ];
  const fetch = vi.fn(async () => Response.json({ local: items, closed: items, other: items }));
  vi.stubGlobal('fetch', fetch);
  const activity = await apiGetProjectActivity('project/a', new AbortController().signal);
  expect(fetch).toHaveBeenCalledWith('/api/v1/studio/project-activity?projectId=project%2Fa', expect.anything());
  const active = normalizeThread({ id: 'local', threadId: 'canonical' });
  const closed = normalizeThread({ id: 'closed', status: 'closed' });
  const rows = withActivity([active, closed], activity);
  expect(rows).toHaveLength(2);
  expect(rows[0]?.items).toMatchObject(items);
  expect(rows[0]?.detailLoaded).toBe(false);
  expect(rows[1]).toBe(closed);
  expect(active.items).toEqual([]);
  const full = normalizeThread({ id: 'local', posts: [{ seq: 1, body: 'Full post' }], runs: [{ runId: 'a', status: 'completed' }] });
  expect(withActivity([full], activity)[0]?.items).toMatchObject([
    { body: 'Full post' }, { runId: 'a', status: 'completed' }, { seq: 2 },
  ]);
});
