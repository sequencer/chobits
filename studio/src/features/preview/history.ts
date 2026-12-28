import type { PreviewInputs, PreviewPlugin, PreviewWorkspace } from '../../api/httpClient';

export interface HistoryEntry {
  id: string; plugin: string; version: string; name: string;
  inputs: PreviewInputs; pinned: boolean; lastUsed: number;
}

export const historyKey = ({ site, user, workspace }: PreviewWorkspace) =>
  `chobits.previews.v1:${site}:${user}:${workspace}`;

export function readHistory(key: string): HistoryEntry[] {
  try {
    const entries: HistoryEntry[] = JSON.parse(localStorage.getItem(key) ?? '[]');
    return entries.filter((e) => typeof e?.name === 'string' && typeof e.id === 'string' && e.inputs);
  } catch { return []; }
}

// Only round-trip fields explicitly declared by this installed plugin.
export function remember(plugin: PreviewPlugin, name: string, inputs: PreviewInputs, previous?: HistoryEntry): HistoryEntry {
  const safe = Object.fromEntries(plugin.inputs
    .filter(({ id, type }) => type !== 'secret' && Object.hasOwn(inputs, id))
    .map(({ id }) => [id, inputs[id]!]));
  return {
    id: previous?.id ?? crypto.randomUUID(), plugin: plugin.id, version: plugin.version,
    name, inputs: safe, pinned: previous?.pinned ?? false, lastUsed: Date.now(),
  };
}

export function ordered(entries: HistoryEntry[]) {
  return [...entries].sort((a, b) => Number(b.pinned) - Number(a.pinned) || b.lastUsed - a.lastUsed).slice(0, 30);
}
