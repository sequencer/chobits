import { parseIdentityAddress } from '../../api/wakePlan';
import type { Identity, Thread, WorkerModelOption } from '../../types/models';

export const NT_LINE_HEIGHT = 22;
export const NT_MIN_WIDTH = 300;
export const NT_MIN_HEIGHT = 180;
export const NT_DEFAULT_WIDTH = 680;
export const NT_DEFAULT_HEIGHT = 340;
export const NT_VIEWPORT_MARGIN = 16;
export const NT_AUTO_GROW_LINES = 5;

export interface IslandRect { left: number; top: number; width: number; height: number }
export type ResizeDir = 'n' | 's' | 'e' | 'w' | 'nw' | 'ne' | 'sw' | 'se';
export interface MentionToken { query: string; start: number; end: number }
export interface ThinkingEffortOption { value: string; isRecommended: boolean }
export interface HarnessModelOption {
  id: string; displayName?: string; isDefault: boolean; reasoningEfforts?: string[]; defaultReasoningEffort?: string;
}
export interface RootMentionGroupEntry {
  kind: 'create' | 'human' | 'agent'; key: string; score: number; identity?: Identity; isThreadAttendee?: boolean;
}

const MENTION_TOKEN_RE = /(?:^|\s)(@([A-Za-z0-9._~@-]*))$/;
const LIGHT_MODEL_RE = /flash|mini|haiku|luna/;
const WORD_BOUNDARY_CHARS: Record<string, true> = { '-': true, _: true, '.': true, '@': true, '/': true, ':': true, ' ': true };

const HARNESS_SUPPORTED_MODELS: Record<string, readonly string[]> = {
  codex: ['gpt-6.3-astra', 'gpt-6.2-astra', 'gpt-6.2-sol', 'gpt-6.1-terra', 'gpt-6.1-sol', 'gpt-6-astra', 'gpt-6-sol', 'gpt-6-luna', 'gpt-5.6-luna'],
  claude: ['claude-opus-4.6', 'claude-sonnet-4.6', 'claude-opus-4.5', 'claude-sonnet-4.5', 'claude-haiku-4.5'],
  omp: ['gemini-4-carbon', 'gemini-4-neon', 'gemini-helium', 'gemini-4-hydrogen', 'gemini-3.5-flash-lite'],
  opencode: ['qwen3-coder-480b', 'deepseek-v3.2', 'deepseek-r1', 'claude-sonnet-4.6'],
  agy: ['gemini-4-carbon-high', 'gemini-4-neon-high', 'gemini-helium-high', 'gemini-4-hydrogen-high', 'claude-opus-5-5-high', 'claude-sonnet-5-5-high'],
};
const DEFAULT_FALLBACK_MODELS: readonly string[] = ['gpt-6.3-astra', 'claude-sonnet-4.6', 'gemini-4-carbon'];

export function computeCenteredIslandRect(width: number, height: number, viewportW: number, viewportH: number): IslandRect {
  const maxW = Math.max(160, viewportW - NT_VIEWPORT_MARGIN * 2);
  const maxH = Math.max(120, viewportH - NT_VIEWPORT_MARGIN * 2);
  const w = Math.round(Math.max(Math.min(NT_MIN_WIDTH, maxW), Math.min(width, maxW)));
  const h = Math.round(Math.max(Math.min(NT_MIN_HEIGHT, maxH), Math.min(height, maxH)));
  return { left: Math.round((viewportW - w) / 2), top: Math.round((viewportH - h) / 2), width: w, height: h };
}

export function computeSymmetricResize(
  startW: number, startH: number, dx: number, dy: number, dir: ResizeDir, viewportW: number, viewportH: number,
): IslandRect {
  return computeCenteredIslandRect(
    dir.includes('e') ? startW + dx * 2 : dir.includes('w') ? startW - dx * 2 : startW,
    dir.includes('s') ? startH + dy * 2 : dir.includes('n') ? startH - dy * 2 : startH,
    viewportW,
    viewportH,
  );
}

export function computeAutoGrowHeight(currentHeight: number, contentLines: number, visibleLines: number, viewportH: number): number {
  if (contentLines < visibleLines) return currentHeight;
  const maxH = Math.max(NT_MIN_HEIGHT, viewportH - NT_VIEWPORT_MARGIN * 2);
  const steps = Math.ceil((contentLines - visibleLines + 1) / NT_AUTO_GROW_LINES);
  return Math.min(maxH, currentHeight + steps * NT_AUTO_GROW_LINES * NT_LINE_HEIGHT);
}

export function computeInlineDialogSize(promptW: number, promptH: number, maxWidth: number): { width: number; maxHeight: number } {
  const pw = Math.floor(promptW);
  const ph = Math.floor(promptH);
  return { width: Math.min(maxWidth, Math.max(120, pw - 24), Math.max(1, pw - 8)), maxHeight: Math.max(1, Math.min(ph - 20, ph - 8)) };
}

export function findMentionToken(value: string, cursor: number): MentionToken | null {
  const clamped = Math.max(0, Math.min(cursor, value.length));
  const match = MENTION_TOKEN_RE.exec(value.slice(0, clamped));
  return match ? { query: match[2] ?? '', start: clamped - (match[1]?.length ?? 0), end: clamped } : null;
}

export function computeMentionPlacement(caretTop: number, caretBottom: number, viewportH: number): 'above' | 'below' {
  const spaceBelow = viewportH - caretBottom - 12;
  return spaceBelow < 200 && caretTop - 12 > spaceBelow ? 'above' : 'below';
}

export function buildOrderedMentionKeys(placement: 'above' | 'below', matchAddresses: string[]): string[] {
  return placement === 'below' ? ['create', ...matchAddresses] : [...matchAddresses, 'create'];
}

export function fuzzyMatchScore(query: string, candidate: string): number | null {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const target = candidate.toLowerCase();
  if (!target) return null;
  if (target === q) return 1000;
  if (target.startsWith(q)) return 850 - Math.min(200, target.length);
  const subIdx = target.indexOf(q);
  if (subIdx !== -1) {
    return 650 + (subIdx === 0 || WORD_BOUNDARY_CHARS[target[subIdx - 1] ?? ''] ? 60 : 0) - subIdx * 4 - Math.min(120, target.length);
  }
  let qi = 0;
  let score = 200;
  let prev = -2;
  for (let ti = 0; ti < target.length && qi < q.length; ti += 1) {
    if (target[ti] === q[qi]) {
      score += (ti === prev + 1 ? 20 : prev >= 0 ? -Math.min(24, (ti - prev - 1) * 2) : 0)
        + (ti === 0 || WORD_BOUNDARY_CHARS[target[ti - 1] ?? ''] ? 26 : 0);
      prev = ti;
      qi += 1;
    }
  }
  return qi < q.length ? null : Math.max(1, score - Math.min(80, target.length));
}

export function bestFuzzyScore(query: string, fields: readonly (string | null | undefined)[]): number | null {
  const q = query.trim();
  if (!q) return 1;
  let best: number | null = null;
  for (const field of fields) {
    const s = field ? fuzzyMatchScore(q, field) : null;
    if (s !== null && (best === null || s > best)) best = s;
  }
  return best;
}

export function getSupportedModelsForHarness(
  harness: string, defaultModel?: string | null, extraKnownModels: readonly string[] = [], reportedModels?: readonly WorkerModelOption[] | null,
): HarnessModelOption[] {
  const liveCatalog = (reportedModels ?? []).filter((m) => Boolean(m?.id?.trim()));
  const trimmedDefault = defaultModel?.trim() ?? '';
  const seen = new Set<string>();
  const result: HarnessModelOption[] = [];
  const liveByKey = new Map<string, WorkerModelOption>();
  for (const m of liveCatalog) { const k = m.id.trim().toLowerCase(); if (!liveByKey.has(k)) liveByKey.set(k, m); }

  const pushUnique = (modelId: string, isDefault: boolean, meta?: WorkerModelOption) => {
    const clean = modelId.trim();
    const key = clean.toLowerCase();
    if (!clean || seen.has(key)) return;
    seen.add(key);
    const resolved = meta ?? liveByKey.get(key);
    const opt: HarnessModelOption = { id: clean, isDefault };
    if (resolved?.displayName?.trim()) opt.displayName = resolved.displayName.trim();
    if (resolved?.reasoningEfforts?.length) opt.reasoningEfforts = [...resolved.reasoningEfforts];
    if (resolved?.defaultReasoningEffort?.trim()) opt.defaultReasoningEffort = resolved.defaultReasoningEffort.trim();
    result.push(opt);
  };

  if (trimmedDefault) pushUnique(trimmedDefault, true);
  if (liveCatalog.length > 0) {
    const liveDef = !trimmedDefault ? liveCatalog.find((m) => m.isDefault) : undefined;
    if (liveDef) pushUnique(liveDef.id, true, liveDef);
    for (const m of liveCatalog) pushUnique(m.id, !trimmedDefault && !liveDef && result.length === 0, m);
  } else {
    for (const m of HARNESS_SUPPORTED_MODELS[harness.trim().toLowerCase()] ?? DEFAULT_FALLBACK_MODELS) {
      pushUnique(m, !trimmedDefault && result.length === 0);
    }
  }
  for (const m of extraKnownModels) pushUnique(m, false);
  return result;
}

export function getThinkingEffortsForModel(
  harness: string, model: string, reportedModels?: readonly WorkerModelOption[] | null,
): ThinkingEffortOption[] {
  const normHarness = harness.trim().toLowerCase();
  const normModel = model.trim().toLowerCase();
  const matched = reportedModels?.find((m) => m.id.trim().toLowerCase() === normModel);
  if (matched?.reasoningEfforts?.length) {
    const deduped = [...new Set(matched.reasoningEfforts.map((r) => r.trim().toLowerCase()).filter(Boolean))];
    if (deduped.length > 0) {
      const defEff = matched.defaultReasoningEffort?.trim().toLowerCase() ?? '';
      const rec = (defEff && deduped.includes(defEff) ? defEff : null) ?? (deduped.includes('medium') ? 'medium' : deduped.includes('high') ? 'high' : deduped[0]!);
      return deduped.map((value) => ({ value, isRecommended: value === rec }));
    }
  }

  const isLight = LIGHT_MODEL_RE.test(normModel);
  let preferred = isLight ? 'medium' : 'high';
  let levels: readonly string[] = ['low', 'medium', 'high'];
  if (normHarness === 'agy') levels = isLight ? ['none', 'low', 'medium', 'high'] : ['low', 'medium', 'high', 'xhigh', 'max'];
  else if (normHarness === 'omp') levels = isLight ? ['off', 'minimal', 'low', 'medium', 'high', 'auto'] : ['low', 'medium', 'high', 'xhigh', 'max', 'persistent'];
  else if (normHarness === 'claude') levels = isLight ? ['low', 'medium', 'high'] : ['low', 'medium', 'high', 'max'];
  else if (normHarness === 'codex') {
    if (normModel.includes('astra')) { levels = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent']; preferred = 'medium'; }
    else if (normModel.includes('sol') || normModel.includes('terra')) { levels = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra']; preferred = 'medium'; }
    else if (normModel !== 'o3' && normModel !== 'o4-mini') { levels = ['low', 'medium', 'high', 'xhigh', 'max']; if (normModel.includes('luna')) preferred = 'medium'; }
  } else if (normHarness === 'opencode' && normModel.includes('r1')) levels = ['low', 'medium', 'high', 'xhigh'];
  return levels.map((value) => ({ value, isRecommended: value === preferred }));
}

function normalizeAddrKey(raw: string): string {
  const parsed = parseIdentityAddress(raw);
  return (parsed.shortAtSite || parsed.canonical).toLowerCase();
}

export function buildRootMentionGroups(params: {
  query: string; identities: readonly Identity[]; viewer: string; localSite: string;
  originThread: Thread | null; createKeywords: readonly string[]; formatHandle?: (address: string) => string;
}): { groups: RootMentionGroupEntry[][]; flatItems: RootMentionGroupEntry[]; bestActiveKey: string } {
  const { query, identities, viewer, localSite, originThread, createKeywords, formatHandle } = params;
  const q = query.trim();
  const viewerKey = normalizeAddrKey(viewer);
  const createScore = bestFuzzyScore(q, createKeywords);
  const createEntry: RootMentionGroupEntry | null = !q || createScore !== null ? { kind: 'create', key: 'create', score: q ? (createScore ?? 1) : 1 } : null;

  type Scored = { id: Identity; score: number };
  const attendeeKeys = new Set<string>();
  const lastActivityIdx = new Map<string, number>();
  if (originThread) {
    if (originThread.starter) attendeeKeys.add(normalizeAddrKey(originThread.starter));
    for (const p of originThread.participants) if (p.subscribed) attendeeKeys.add(normalizeAddrKey(p.address));
    originThread.items.forEach((item, idx) => {
      const addr = item.type === 'post' ? item.author : item.type === 'run' ? item.agent : null;
      if (!addr) return;
      const k = normalizeAddrKey(addr);
      attendeeKeys.add(k); lastActivityIdx.set(k, idx);
    });
  }

  const attendees: Scored[] = [];
  const humans: Scored[] = [];
  const agents: Scored[] = [];
  for (const id of identities) {
    if (id.kind === 'agent' && (id.archived || id.status === 'archived')) continue;
    const score = bestFuzzyScore(q, [
      id.displayName, id.name, id.address, formatHandle ? formatHandle(id.address) : id.address,
      id.kind === 'human' ? id.role : id.harness, id.model, id.originThreadTitle,
    ]);
    if (score === null) continue;
    const isAttendee = originThread !== null && (
      attendeeKeys.has(normalizeAddrKey(id.address)) || id.originThreadId === originThread.id ||
      Boolean(id.workingThreads?.some((wt) => wt.id === originThread.id))
    );
    (isAttendee ? attendees : id.kind === 'human' ? humans : agents).push({ id, score });
  }

  humans.sort((a, b) => (q && b.score - a.score) || Number(normalizeAddrKey(a.id.address) === viewerKey) - Number(normalizeAddrKey(b.id.address) === viewerKey) || a.id.displayName.localeCompare(b.id.displayName));
  agents.sort((a, b) => (q && b.score - a.score) || Number(a.id.site !== localSite) - Number(b.id.site !== localSite) || a.id.displayName.localeCompare(b.id.displayName));
  attendees.sort((a, b) => {
    const aKey = normalizeAddrKey(a.id.address);
    const bKey = normalizeAddrKey(b.id.address);
    return (q && b.score - a.score) || Number(aKey === viewerKey) - Number(bKey === viewerKey)
      || (lastActivityIdx.get(bKey) ?? -1) - (lastActivityIdx.get(aKey) ?? -1)
      || Number(a.id.site !== localSite) - Number(b.id.site !== localSite)
      || a.id.displayName.localeCompare(b.id.displayName);
  });

  const toEntry = ({ id, score }: Scored, isThreadAttendee?: boolean): RootMentionGroupEntry => ({
    kind: id.kind, key: `${id.kind}:${id.address}`, score, identity: id,
    ...(isThreadAttendee !== undefined ? { isThreadAttendee } : {}),
  });
  const humanGroup = humans.map((x) => toEntry(x, originThread ? false : undefined));
  const agentGroup = agents.map((x) => toEntry(x, originThread ? false : undefined));
  const createGroup = createEntry ? [createEntry] : [];
  const groups = (originThread ? [attendees.map((x) => toEntry(x, true)), createGroup, humanGroup, agentGroup] : [createGroup, humanGroup, agentGroup]).filter((g) => g.length > 0);
  const flatItems = groups.flat();

  let bestActiveKey = flatItems[0]?.key ?? '';
  if (q && flatItems.length > 0) {
    const candidates = originThread ? flatItems : [...humanGroup, ...agentGroup, ...createGroup];
    let best = candidates[0]!;
    for (const entry of candidates) if (entry.score > best.score) best = entry;
    bestActiveKey = best.key;
  }
  return { groups, flatItems, bestActiveKey };
}
