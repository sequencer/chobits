import { parseIdentityAddress } from '../../api/wakePlan';
import type { Identity, Thread, WorkerModelOption } from '../../types/models';

export const NT_LINE_HEIGHT = 22;
export const NT_MIN_WIDTH = 300;
export const NT_MIN_HEIGHT = 180;
export const NT_DEFAULT_WIDTH = 680;
export const NT_DEFAULT_HEIGHT = 340;
export const NT_VIEWPORT_MARGIN = 16;
export const NT_AUTO_GROW_LINES = 5;

export interface IslandRect {
  left: number;
  top: number;
  width: number;
  height: number;
}

export type ResizeDir = 'n' | 's' | 'e' | 'w' | 'nw' | 'ne' | 'sw' | 'se';

export interface MentionToken {
  query: string;
  start: number;
  end: number;
}

const MENTION_TOKEN_RE = /(?:^|\s)(@([A-Za-z0-9._~@-]*))$/;

/**
 * Clamps width/height to the viewport and returns a centered floating island rect.
 */
export function computeCenteredIslandRect(
  width: number,
  height: number,
  viewportW: number,
  viewportH: number,
): IslandRect {
  const maxW = Math.max(160, viewportW - NT_VIEWPORT_MARGIN * 2);
  const maxH = Math.max(120, viewportH - NT_VIEWPORT_MARGIN * 2);
  const minW = Math.min(NT_MIN_WIDTH, maxW);
  const minH = Math.min(NT_MIN_HEIGHT, maxH);
  const w = Math.round(Math.max(minW, Math.min(width, maxW)));
  const h = Math.round(Math.max(minH, Math.min(height, maxH)));
  return {
    left: Math.round((viewportW - w) / 2),
    top: Math.round((viewportH - h) / 2),
    width: w,
    height: h,
  };
}

/**
 * Computes a symmetric, centered resize from a border drag so the dragged edge tracks 1:1.
 */
export function computeSymmetricResize(
  startW: number,
  startH: number,
  dx: number,
  dy: number,
  dir: ResizeDir,
  viewportW: number,
  viewportH: number,
): IslandRect {
  let width = startW;
  let height = startH;

  if (dir.includes('e')) {
    width = startW + dx * 2;
  } else if (dir.includes('w')) {
    width = startW - dx * 2;
  }

  if (dir.includes('s')) {
    height = startH + dy * 2;
  } else if (dir.includes('n')) {
    height = startH - dy * 2;
  }

  return computeCenteredIslandRect(width, height, viewportW, viewportH);
}

/**
 * Expands the island height in 5-line steps when content reaches the last visible line.
 * Never shrinks the island automatically when content becomes shorter.
 */
export function computeAutoGrowHeight(
  currentHeight: number,
  contentLines: number,
  visibleLines: number,
  viewportH: number,
): number {
  if (contentLines < visibleLines) {
    return currentHeight;
  }
  const maxH = Math.max(NT_MIN_HEIGHT, viewportH - NT_VIEWPORT_MARGIN * 2);
  const steps = Math.ceil((contentLines - visibleLines + 1) / NT_AUTO_GROW_LINES);
  const nextHeight = currentHeight + steps * NT_AUTO_GROW_LINES * NT_LINE_HEIGHT;
  return Math.min(maxH, nextHeight);
}

/**
 * Computes inline dialog dimensions strictly smaller than the prompt input bounds.
 */
export function computeInlineDialogSize(
  promptW: number,
  promptH: number,
  maxWidth: number,
): { width: number; maxHeight: number } {
  const pw = Math.floor(promptW);
  const ph = Math.floor(promptH);
  const width = Math.min(maxWidth, Math.max(120, pw - 24), Math.max(1, pw - 8));
  const maxHeight = Math.max(1, Math.min(ph - 20, ph - 8));
  return { width, maxHeight };
}

/**
 * Detects an active `@query` mention token immediately preceding the caret.
 */
export function findMentionToken(value: string, cursor: number): MentionToken | null {
  const clampedCursor = Math.max(0, Math.min(cursor, value.length));
  const before = value.slice(0, clampedCursor);
  const match = before.match(MENTION_TOKEN_RE);
  if (!match) {
    return null;
  }
  const fullToken = match[1] ?? '';
  const query = match[2] ?? '';
  return {
    query,
    start: clampedCursor - fullToken.length,
    end: clampedCursor,
  };
}

/**
 * Chooses `'below'` or `'above'` relative to the caret, flipping when space below is tight.
 */
export function computeMentionPlacement(
  caretTop: number,
  caretBottom: number,
  viewportH: number,
): 'above' | 'below' {
  const spaceBelow = viewportH - caretBottom - 12;
  const spaceAbove = caretTop - 12;
  return spaceBelow < 200 && spaceAbove > spaceBelow ? 'above' : 'below';
}

/**
 * Orders completion keys so `'create'` always sits on the side closest to the cursor.
 */
export function buildOrderedMentionKeys(
  placement: 'above' | 'below',
  matchAddresses: string[],
): string[] {
  return placement === 'below' ? ['create', ...matchAddresses] : [...matchAddresses, 'create'];
}

export interface HarnessModelOption {
  id: string;
  displayName?: string;
  isDefault: boolean;
  reasoningEfforts?: string[];
  defaultReasoningEffort?: string;
}

export interface ThinkingEffortOption {
  value: string;
  isRecommended: boolean;
}

const HARNESS_SUPPORTED_MODELS: Record<string, readonly string[]> = {
  codex: [
    'gpt-6.3-astra',
    'gpt-6.2-astra',
    'gpt-6.2-sol',
    'gpt-6.1-terra',
    'gpt-6.1-sol',
    'gpt-6-astra',
    'gpt-6-sol',
    'gpt-6-luna',
    'gpt-5.6-luna',
  ],
  claude: [
    'claude-opus-4.6',
    'claude-sonnet-4.6',
    'claude-opus-4.5',
    'claude-sonnet-4.5',
    'claude-haiku-4.5',
  ],
  omp: [
    'gemini-4-carbon',
    'gemini-4-neon',
    'gemini-helium',
    'gemini-4-hydrogen',
    'gemini-3.5-flash-lite',
  ],
  opencode: [
    'qwen3-coder-480b',
    'deepseek-v3.2',
    'deepseek-r1',
    'claude-sonnet-4.6',
  ],
  agy: [
    'gemini-4-carbon-high',
    'gemini-4-neon-high',
    'gemini-helium-high',
    'gemini-4-hydrogen-high',
    'claude-opus-5-5-high',
    'claude-sonnet-5-5-high',
  ],
};

const WORD_BOUNDARY_CHARS = new Set(['-', '_', '.', '@', '/', ':', ' ']);

/**
 * Computes a case-insensitive fuzzy match score (exact > prefix > substring > subsequence),
 * or returns `null` when not all characters of `query` match in order.
 */
export function fuzzyMatchScore(query: string, candidate: string): number | null {
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  const target = candidate.toLowerCase();
  if (!target) return null;

  if (target === q) {
    return 1000;
  }
  if (target.startsWith(q)) {
    return 850 - Math.min(200, target.length);
  }
  const subIdx = target.indexOf(q);
  if (subIdx !== -1) {
    const boundaryBonus =
      subIdx === 0 || WORD_BOUNDARY_CHARS.has(target[subIdx - 1] ?? '') ? 60 : 0;
    return 650 + boundaryBonus - subIdx * 4 - Math.min(120, target.length);
  }

  let qi = 0;
  let score = 200;
  let prevMatchIdx = -2;
  for (let ti = 0; ti < target.length && qi < q.length; ti += 1) {
    if (target[ti] === q[qi]) {
      if (ti === prevMatchIdx + 1) {
        score += 20;
      } else if (prevMatchIdx >= 0) {
        score -= Math.min(24, (ti - prevMatchIdx - 1) * 2);
      }
      if (ti === 0 || WORD_BOUNDARY_CHARS.has(target[ti - 1] ?? '')) {
        score += 26;
      }
      prevMatchIdx = ti;
      qi += 1;
    }
  }

  if (qi < q.length) {
    return null;
  }
  return Math.max(1, score - Math.min(80, target.length));
}

/**
 * Returns the highest fuzzy match score across multiple searchable fields, or `null` if none match.
 */
export function bestFuzzyScore(
  query: string,
  fields: readonly (string | null | undefined)[],
): number | null {
  const q = query.trim();
  if (!q) return 1;
  let best: number | null = null;
  for (const field of fields) {
    if (!field) continue;
    const s = fuzzyMatchScore(q, field);
    if (s !== null && (best === null || s > best)) {
      best = s;
    }
  }
  return best;
}

/**
 * Returns the ordered list of models supported by a harness, preferring the live
 * `reportedModels` catalog pushed by the worker to the server and placing `defaultModel` first.
 */
export function getSupportedModelsForHarness(
  harness: string,
  defaultModel?: string | null,
  extraKnownModels: readonly string[] = [],
  reportedModels?: readonly WorkerModelOption[] | null,
): HarnessModelOption[] {
  const normHarness = harness.trim().toLowerCase();
  const liveCatalog = (reportedModels ?? []).filter((m) => Boolean(m?.id?.trim()));
  const trimmedDefault = defaultModel?.trim() ?? '';
  const seen = new Set<string>();
  const result: HarnessModelOption[] = [];

  const liveByKey = new Map<string, WorkerModelOption>();
  for (const m of liveCatalog) {
    const key = m.id.trim().toLowerCase();
    if (!liveByKey.has(key)) {
      liveByKey.set(key, m);
    }
  }

  const pushUnique = (modelId: string, isDefault: boolean, meta?: WorkerModelOption) => {
    const clean = modelId.trim();
    if (!clean) return;
    const key = clean.toLowerCase();
    if (seen.has(key)) return;
    seen.add(key);
    const resolvedMeta = meta ?? liveByKey.get(key);
    const opt: HarnessModelOption = { id: clean, isDefault };
    if (resolvedMeta?.displayName?.trim()) {
      opt.displayName = resolvedMeta.displayName.trim();
    }
    if (resolvedMeta?.reasoningEfforts && resolvedMeta.reasoningEfforts.length > 0) {
      opt.reasoningEfforts = [...resolvedMeta.reasoningEfforts];
    }
    if (resolvedMeta?.defaultReasoningEffort?.trim()) {
      opt.defaultReasoningEffort = resolvedMeta.defaultReasoningEffort.trim();
    }
    result.push(opt);
  };

  if (trimmedDefault) {
    pushUnique(trimmedDefault, true);
  }

  if (liveCatalog.length > 0) {
    const explicitLiveDefault = !trimmedDefault
      ? liveCatalog.find((m) => m.isDefault)
      : undefined;
    if (explicitLiveDefault) {
      pushUnique(explicitLiveDefault.id, true, explicitLiveDefault);
    }
    for (const m of liveCatalog) {
      pushUnique(m.id, !trimmedDefault && !explicitLiveDefault && result.length === 0, m);
    }
  } else {
    const baseCatalog = HARNESS_SUPPORTED_MODELS[normHarness] ?? [
      'gpt-6.3-astra',
      'claude-sonnet-4.6',
      'gemini-4-carbon',
    ];
    for (const m of baseCatalog) {
      pushUnique(m, !trimmedDefault && result.length === 0);
    }
  }

  for (const m of extraKnownModels) {
    pushUnique(m, false);
  }
  return result;
}

/**
 * Returns valid thinking/reasoning effort options for `(harness, model)`, preferring
 * live per-model `reasoningEfforts` and `defaultReasoningEffort` reported by the worker harness.
 */
export function getThinkingEffortsForModel(
  harness: string,
  model: string,
  reportedModels?: readonly WorkerModelOption[] | null,
): ThinkingEffortOption[] {
  const normHarness = harness.trim().toLowerCase();
  const normModel = model.trim().toLowerCase();

  if (reportedModels && reportedModels.length > 0) {
    const matched = reportedModels.find(
      (m) => m.id.trim().toLowerCase() === normModel,
    );
    if (matched?.reasoningEfforts && matched.reasoningEfforts.length > 0) {
      const seen = new Set<string>();
      const deduped: string[] = [];
      for (const raw of matched.reasoningEfforts) {
        const val = raw.trim().toLowerCase();
        if (val && !seen.has(val)) {
          seen.add(val);
          deduped.push(val);
        }
      }
      if (deduped.length > 0) {
        const defEff = matched.defaultReasoningEffort?.trim().toLowerCase() ?? '';
        const recommended =
          (defEff && deduped.includes(defEff) ? defEff : null) ??
          (deduped.includes('medium') ? 'medium' : null) ??
          (deduped.includes('high') ? 'high' : null) ??
          deduped[0]!;
        return deduped.map((value) => ({
          value,
          isRecommended: value === recommended,
        }));
      }
    }
  }

  const isLightModel =
    normModel.includes('flash') ||
    normModel.includes('mini') ||
    normModel.includes('haiku') ||
    normModel.includes('luna');

  let levels: readonly string[];
  let preferred = isLightModel ? 'medium' : 'high';
  switch (normHarness) {
    case 'agy':
      levels = isLightModel
        ? ['none', 'low', 'medium', 'high']
        : ['low', 'medium', 'high', 'xhigh', 'max'];
      break;
    case 'omp':
      levels = isLightModel
        ? ['off', 'minimal', 'low', 'medium', 'high', 'auto']
        : ['low', 'medium', 'high', 'xhigh', 'max', 'persistent'];
      break;
    case 'claude':
      levels = isLightModel
        ? ['low', 'medium', 'high']
        : ['low', 'medium', 'high', 'max'];
      break;
    case 'codex':
      if (normModel.includes('luna')) {
        levels = ['low', 'medium', 'high', 'xhigh', 'max'];
        preferred = 'medium';
      } else if (normModel.includes('astra')) {
        levels = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'persistent'];
        preferred = 'medium';
      } else if (normModel.includes('sol') || normModel.includes('terra')) {
        levels = ['low', 'medium', 'high', 'xhigh', 'max', 'ultra'];
        preferred = 'medium';
      } else if (normModel === 'o3' || normModel === 'o4-mini') {
        levels = ['low', 'medium', 'high'];
      } else {
        levels = ['low', 'medium', 'high', 'xhigh', 'max'];
      }
      break;
    case 'opencode':
      levels = normModel.includes('r1')
        ? ['low', 'medium', 'high', 'xhigh']
        : ['low', 'medium', 'high'];
      break;
    default:
      levels = ['low', 'medium', 'high'];
      break;
  }

  return levels.map((value) => ({
    value,
    isRecommended: value === preferred,
  }));
}

export interface RootMentionGroupEntry {
  kind: 'create' | 'human' | 'agent';
  key: string;
  score: number;
  identity?: Identity;
  isThreadAttendee?: boolean;
}

function normalizeAddrKey(raw: string): string {
  const parsed = parseIdentityAddress(raw);
  return (parsed.shortAtSite || parsed.canonical).toLowerCase();
}

/**
 * Builds ordered, non-empty Stage-0 (`root`) completion groups:
 * - New Thread (`originThread === null`): `[Create]`, `[Humans]`, `[Agents in other threads]`
 * - Thread Reply (`originThread !== null`): `[Thread attendees]`, `[Create]`, `[Other humans]`, `[Other agents in other threads]`
 */
export function buildRootMentionGroups(params: {
  query: string;
  identities: readonly Identity[];
  viewer: string;
  localSite: string;
  originThread: Thread | null;
  createKeywords: readonly string[];
  formatHandle?: (address: string) => string;
}): {
  groups: RootMentionGroupEntry[][];
  flatItems: RootMentionGroupEntry[];
  bestActiveKey: string;
} {
  const {
    query,
    identities,
    viewer,
    localSite,
    originThread,
    createKeywords,
    formatHandle,
  } = params;
  const q = query.trim();
  const viewerKey = normalizeAddrKey(viewer);

  const createScore = bestFuzzyScore(q, createKeywords);
  const createEntry: RootMentionGroupEntry | null =
    !q || createScore !== null
      ? { kind: 'create', key: 'create', score: q ? (createScore ?? 1) : 1 }
      : null;

  const activeIdentities = identities.filter(
    (id) => !(id.kind === 'agent' && (id.archived || id.status === 'archived')),
  );

  const scoreIdentity = (id: Identity): number | null =>
    bestFuzzyScore(q, [
      id.displayName,
      id.name,
      id.address,
      formatHandle ? formatHandle(id.address) : id.address,
      id.kind === 'human' ? id.role : id.harness,
      id.model,
      id.originThreadTitle,
    ]);

  if (!originThread) {
    const humans = activeIdentities
      .filter((id) => id.kind === 'human')
      .map((id) => ({ id, score: scoreIdentity(id) }))
      .filter((x): x is { id: Identity; score: number } => x.score !== null)
      .sort((a, b) => {
        if (q && b.score !== a.score) return b.score - a.score;
        const aViewer = normalizeAddrKey(a.id.address) === viewerKey ? 1 : 0;
        const bViewer = normalizeAddrKey(b.id.address) === viewerKey ? 1 : 0;
        if (aViewer !== bViewer) return aViewer - bViewer;
        return a.id.displayName.localeCompare(b.id.displayName);
      })
      .map<RootMentionGroupEntry>(({ id, score }) => ({
        kind: 'human',
        key: `human:${id.address}`,
        score,
        identity: id,
      }));

    const agents = activeIdentities
      .filter((id) => id.kind === 'agent')
      .map((id) => ({ id, score: scoreIdentity(id) }))
      .filter((x): x is { id: Identity; score: number } => x.score !== null)
      .sort((a, b) => {
        if (q && b.score !== a.score) return b.score - a.score;
        const aLocal = a.id.site === localSite ? 0 : 1;
        const bLocal = b.id.site === localSite ? 0 : 1;
        if (aLocal !== bLocal) return aLocal - bLocal;
        return a.id.displayName.localeCompare(b.id.displayName);
      })
      .map<RootMentionGroupEntry>(({ id, score }) => ({
        kind: 'agent',
        key: `agent:${id.address}`,
        score,
        identity: id,
      }));

    const groups = [
      createEntry ? [createEntry] : [],
      humans,
      agents,
    ].filter((g) => g.length > 0);
    const flatItems = groups.flat();

    let bestActiveKey = flatItems[0]?.key ?? '';
    if (q && flatItems.length > 0) {
      const nonCreate = [...humans, ...agents].sort((a, b) => b.score - a.score)[0];
      if (nonCreate && (!createEntry || nonCreate.score >= createEntry.score)) {
        bestActiveKey = nonCreate.key;
      } else if (createEntry) {
        bestActiveKey = createEntry.key;
      }
    }

    return { groups, flatItems, bestActiveKey };
  }

  // Thread Reply mode:
  // 1. Thread attendees (first place)
  // 2. Create new agent (next)
  // 3. Other humans
  // 4. Other agents in other threads
  const attendeeKeys = new Set<string>();
  const lastActivityIdx = new Map<string, number>();

  if (originThread.starter) {
    attendeeKeys.add(normalizeAddrKey(originThread.starter));
  }
  for (const p of originThread.participants) {
    if (p.subscribed) {
      attendeeKeys.add(normalizeAddrKey(p.address));
    }
  }
  originThread.items.forEach((item, idx) => {
    if (item.type === 'post') {
      const k = normalizeAddrKey(item.author);
      attendeeKeys.add(k);
      lastActivityIdx.set(k, idx);
    } else if (item.type === 'run') {
      const k = normalizeAddrKey(item.agent);
      attendeeKeys.add(k);
      lastActivityIdx.set(k, idx);
    }
  });

  const isThreadAttendee = (id: Identity): boolean => {
    if (attendeeKeys.has(normalizeAddrKey(id.address))) return true;
    if (id.originThreadId === originThread.id) return true;
    if (id.workingThreads?.some((wt) => wt.id === originThread.id)) return true;
    return false;
  };

  const attendees: { id: Identity; score: number }[] = [];
  const otherHumans: { id: Identity; score: number }[] = [];
  const otherAgents: { id: Identity; score: number }[] = [];

  for (const id of activeIdentities) {
    const score = scoreIdentity(id);
    if (score === null) continue;
    if (isThreadAttendee(id)) {
      attendees.push({ id, score });
    } else if (id.kind === 'human') {
      otherHumans.push({ id, score });
    } else {
      otherAgents.push({ id, score });
    }
  }

  attendees.sort((a, b) => {
    if (q && b.score !== a.score) return b.score - a.score;
    const aKey = normalizeAddrKey(a.id.address);
    const bKey = normalizeAddrKey(b.id.address);
    const aViewer = aKey === viewerKey ? 1 : 0;
    const bViewer = bKey === viewerKey ? 1 : 0;
    if (aViewer !== bViewer) return aViewer - bViewer;
    const aAct = lastActivityIdx.get(aKey) ?? -1;
    const bAct = lastActivityIdx.get(bKey) ?? -1;
    if (bAct !== aAct) return bAct - aAct;
    const aLocal = a.id.site === localSite ? 0 : 1;
    const bLocal = b.id.site === localSite ? 0 : 1;
    if (aLocal !== bLocal) return aLocal - bLocal;
    return a.id.displayName.localeCompare(b.id.displayName);
  });

  otherHumans.sort((a, b) => {
    if (q && b.score !== a.score) return b.score - a.score;
    const aViewer = normalizeAddrKey(a.id.address) === viewerKey ? 1 : 0;
    const bViewer = normalizeAddrKey(b.id.address) === viewerKey ? 1 : 0;
    if (aViewer !== bViewer) return aViewer - bViewer;
    return a.id.displayName.localeCompare(b.id.displayName);
  });

  otherAgents.sort((a, b) => {
    if (q && b.score !== a.score) return b.score - a.score;
    const aLocal = a.id.site === localSite ? 0 : 1;
    const bLocal = b.id.site === localSite ? 0 : 1;
    if (aLocal !== bLocal) return aLocal - bLocal;
    return a.id.displayName.localeCompare(b.id.displayName);
  });

  const attendeeGroup: RootMentionGroupEntry[] = attendees.map(({ id, score }) => ({
    kind: id.kind,
    key: `${id.kind}:${id.address}`,
    score,
    identity: id,
    isThreadAttendee: true,
  }));
  const otherHumanGroup: RootMentionGroupEntry[] = otherHumans.map(({ id, score }) => ({
    kind: 'human',
    key: `human:${id.address}`,
    score,
    identity: id,
    isThreadAttendee: false,
  }));
  const otherAgentGroup: RootMentionGroupEntry[] = otherAgents.map(({ id, score }) => ({
    kind: 'agent',
    key: `agent:${id.address}`,
    score,
    identity: id,
    isThreadAttendee: false,
  }));

  const groups = [
    attendeeGroup,
    createEntry ? [createEntry] : [],
    otherHumanGroup,
    otherAgentGroup,
  ].filter((g) => g.length > 0);
  const flatItems = groups.flat();

  let bestActiveKey = flatItems[0]?.key ?? '';
  if (q && flatItems.length > 0) {
    let best = flatItems[0]!;
    for (const entry of flatItems) {
      if (entry.score > best.score) {
        best = entry;
      }
    }
    bestActiveKey = best.key;
  }

  return { groups, flatItems, bestActiveKey };
}
