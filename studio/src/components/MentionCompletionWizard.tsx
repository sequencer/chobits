import {
  Fragment, memo, useEffect, useMemo, useRef, useState,
  type JSX, type KeyboardEvent as ReactKeyboardEvent, type ReactNode, type RefObject,
} from 'react';
import { Add, ArrowRight, Bot, Chip, Flash } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { isAgentReadyToMention, parseIdentityAddress } from '../api/wakePlan';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from '../features/modals/newThreadIsland';
import { useI18n, useSliceT } from '../i18n';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { formatMentionHandle } from '../lib/identityPrettifier';
import type { Identity, Thread, WorkerResource } from '../types/models';
import { Avatar } from './Avatar';
import {
  bestPreindexedScore, cycleListKey, filterPreindexed, getPopupPositionStyle,
  handlePopupNavKey, measureTextareaCaretCoords, normalizeSearchFields, resolveActiveListKey,
  useCompletionPopupCore, type BasePopupState, type CompletionAnchorCoords,
  type CompletionPlacement, type CompletionTransitionPhase, type PreindexedEntry,
} from './completionPopup';
import { IdentityBadge } from './IdentityBadge';
import { formatHarnessDisplayName } from '../lib/webCliLoginHelpers';
import './mentionCompletionWizard.scss';

export { measureTextareaCaretCoords, type CompletionAnchorCoords, type CompletionPlacement, type CompletionTransitionPhase };
export type CompletionStage = 'root' | 'harness' | 'model' | 'effort';

interface CompletionWizardState extends BasePopupState {
  stage: CompletionStage;
  selectedWorker: WorkerResource | null;
  selectedModel: string | null;
}

interface SelectableCompletionItem {
  key: string;
  kind: 'create' | 'human' | 'agent' | 'harness' | 'model' | 'effort';
  identity?: Identity;
  isThreadAttendee?: boolean;
  worker?: WorkerResource;
  modelId?: string;
  modelDisplayName?: string;
  isDefaultModel?: boolean;
  effortValue?: string;
  isRecommendedEffort?: boolean;
}

const EXIT_BASE_MS = 115, EXIT_STAGGER_STEP_MS = 28, EXIT_MAX_STAGGER_ITEMS = 8, ENTER_SETTLE_MS = 260;
const CREATE_ITEM: SelectableCompletionItem = { key: 'create', kind: 'create' };
const EMPTY_STAGE = { items: [] as SelectableCompletionItem[], rootGroups: [] as SelectableCompletionItem[][], defaultRootActiveKey: '', visibleRowCount: 0 };

const exitMsForRows = (n: number) => EXIT_BASE_MS + (Math.min(Math.max(1, n), EXIT_MAX_STAGGER_ITEMS) - 1) * EXIT_STAGGER_STEP_MS;
const normalizeAddrKey = (raw: string) => { const p = parseIdentityAddress(raw); return (p.shortAtSite || p.canonical).toLowerCase(); };

export interface UseMentionCompletionWizardOptions {
  text: string;
  onChangeText: (nextValue: string) => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  anchorContainerRef?: RefObject<HTMLElement | null>;
  placement: CompletionPlacement;
  originThread?: Thread | null;
  active?: boolean;
  paused?: boolean;
  onBeforeOpen?: () => void;
  onCaretRestored?: () => void;
}

export interface MentionCompletionWizardController {
  isOpen: boolean;
  spawningAgent: boolean;
  scheduleCaret: (caretPos?: number | null) => void;
  closeReset: () => void;
  dismissKeepAt: () => void;
  toggleAtCursor: () => void;
  interceptTextareaChange: (rawValue: string, rawCursor: number) => boolean;
  handleTextareaKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => boolean;
  menuProps: MentionCompletionMenuProps;
}

export interface MentionCompletionMenuProps {
  wizardState: CompletionWizardState | null;
  placement: CompletionPlacement;
  spawningAgent: boolean;
  stageBreadcrumb: string;
  rootGroups: SelectableCompletionItem[][];
  items: SelectableCompletionItem[];
  resolvedActiveKey: string;
  hasWorkers: boolean;
  originThread: Thread | null;
  localSite: string;
  fuzzyInputRef: RefObject<HTMLInputElement | null>;
  completionListRef: RefObject<HTMLDivElement | null>;
  onFuzzyChange: (val: string) => void;
  onFuzzyKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => void;
  onHoverItem: (key: string) => void;
  onConfirmItem: (item: SelectableCompletionItem) => void;
  testIdPrefix?: string;
}

export function useMentionCompletionWizard({
  text, onChangeText, textareaRef, anchorContainerRef, placement,
  originThread = null, active = true, paused = false, onBeforeOpen, onCaretRestored,
}: UseMentionCompletionWizardOptions): MentionCompletionWizardController {
  const t = useSliceT(SHELL_MESSAGES);
  const ti = useSliceT(IDENTITY_MESSAGES);
  const { viewer, identities, workerResources } = useStudioSelector(
    (s) => ({ viewer: s.viewer, identities: s.identities, workerResources: s.workerResources }),
    shallowEqual,
  );
  const { spawnAgent } = useStudioActions();

  const [completion, setCompletion] = useState<CompletionWizardState | null>(null);
  const [spawningAgent, setSpawningAgent] = useState(false);
  const fuzzyInputRef = useRef<HTMLInputElement | null>(null);
  const completionListRef = useRef<HTMLDivElement | null>(null);
  const bufferedNextQueryRef = useRef('');

  const core = useCompletionPopupCore({
    state: completion, setState: setCompletion, active, paused, text, onChangeText,
    textareaRef, anchorContainerRef, placement, enterSettleMs: ENTER_SETTLE_MS,
    focusTargetRef: fuzzyInputRef, onBeforeOpen, onCaretRestored,
    onResetExtra: () => { setSpawningAgent(false); bufferedNextQueryRef.current = ''; },
  });

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    return identities.find((id) => id.address === viewer || id.address === parsed.canonical)?.site || parsed.site || '';
  }, [identities, viewer]);

  const indexedWorkers = useMemo<PreindexedEntry<SelectableCompletionItem>[]>(
    () =>
      [...workerResources]
        .sort((a, b) => Number(a.site !== localSite) - Number(b.site !== localSite) || formatHarnessDisplayName(a.harness).localeCompare(formatHarnessDisplayName(b.harness)))
        .map((w) => ({
          item: { key: `harness:${w.address}`, kind: 'harness', worker: w },
          fields: normalizeSearchFields([formatHarnessDisplayName(w.harness), w.harness, w.name, w.site, w.address, w.defaultModel]),
        })),
    [localSite, workerResources],
  );

  const createKeywords = useMemo(
    () => normalizeSearchFields(['create new agent', 'new agent', 'spawn agent', t('newThreadMentionCreateTitle'), '新建智能体', '创建智能体']),
    [t],
  );

  // Pre-index identities & thread attendees once per identities/thread change for O(k) keystroke filtering.
  const rootIndex = useMemo(() => {
    const viewerKey = normalizeAddrKey(viewer);
    const activeIds = identities.filter((id) => !(id.kind === 'agent' && (id.archived || id.status === 'archived')));
    const toEntry = (id: Identity, isThreadAttendee?: boolean): PreindexedEntry<SelectableCompletionItem> => ({
      item: { key: `${id.kind}:${id.address}`, kind: id.kind, identity: id, ...(isThreadAttendee !== undefined ? { isThreadAttendee } : {}) },
      fields: normalizeSearchFields([id.displayName, id.name, id.address, formatMentionHandle(id.address), id.kind === 'human' ? id.role : id.harness, id.model, id.originThreadTitle]),
    });
    const attendeeKeys = new Set<string>();
    const lastActivity = new Map<string, number>();
    if (originThread) {
      if (originThread.starter) attendeeKeys.add(normalizeAddrKey(originThread.starter));
      for (const p of originThread.participants) if (p.subscribed) attendeeKeys.add(normalizeAddrKey(p.address));
      originThread.items.forEach((item, idx) => {
        const addr = item.type === 'post' ? item.author : item.type === 'run' ? item.agent : null;
        if (addr) { const k = normalizeAddrKey(addr); attendeeKeys.add(k); lastActivity.set(k, idx); }
      });
    }

    const attIds: Identity[] = [], humanIds: Identity[] = [], agentIds: Identity[] = [];
    for (const id of activeIds) {
      const isAtt = originThread !== null && (
        attendeeKeys.has(normalizeAddrKey(id.address)) || id.originThreadId === originThread.id ||
        Boolean(id.workingThreads?.some((wt) => wt.id === originThread.id))
      );
      if (isAtt) attIds.push(id); else if (id.kind === 'human') humanIds.push(id); else agentIds.push(id);
    }

    attIds.sort((a, b) => {
      const ak = normalizeAddrKey(a.address), bk = normalizeAddrKey(b.address);
      return Number(ak === viewerKey) - Number(bk === viewerKey) || (lastActivity.get(bk) ?? -1) - (lastActivity.get(ak) ?? -1) ||
        Number(a.site !== localSite) - Number(b.site !== localSite) || a.displayName.localeCompare(b.displayName);
    });
    humanIds.sort((a, b) => Number(normalizeAddrKey(a.address) === viewerKey) - Number(normalizeAddrKey(b.address) === viewerKey) || a.displayName.localeCompare(b.displayName));
    agentIds.sort((a, b) => Number(a.site !== localSite) - Number(b.site !== localSite) || a.displayName.localeCompare(b.displayName));

    const attendees = attIds.map((id) => toEntry(id, true));
    const humans = humanIds.map((id) => toEntry(id, originThread ? false : undefined));
    const agents = agentIds.map((id) => toEntry(id, originThread ? false : undefined));
    const defaultGroups = (originThread
      ? [attendees.map((e) => e.item), [CREATE_ITEM], humans.map((e) => e.item), agents.map((e) => e.item)]
      : [[CREATE_ITEM], humans.map((e) => e.item), agents.map((e) => e.item)]
    ).filter((g) => g.length > 0);
    const defaultItems = defaultGroups.flat();
    return {
      isThreadMode: originThread !== null, attendees, humans, agents,
      emptyResult: { items: defaultItems, rootGroups: defaultGroups, defaultRootActiveKey: defaultItems[0]?.key ?? '', visibleRowCount: defaultItems.length + Math.max(0, defaultGroups.length - 1) },
    };
  }, [identities, localSite, originThread, viewer]);

  const activeWorker = completion?.selectedWorker ?? indexedWorkers[0]?.item.worker ?? null;

  const indexedModels = useMemo<PreindexedEntry<SelectableCompletionItem>[]>(() => {
    const extra = activeWorker
      ? identities.filter((id) => id.kind === 'agent' && id.harness?.toLowerCase() === activeWorker.harness.toLowerCase() && Boolean(id.model)).map((id) => id.model!)
      : [];
    return getSupportedModelsForHarness(activeWorker?.harness ?? 'codex', activeWorker?.defaultModel, extra, activeWorker?.models).map((opt) => ({
      item: { key: `model:${opt.id}`, kind: 'model', modelId: opt.id, modelDisplayName: opt.displayName, isDefaultModel: opt.isDefault },
      fields: normalizeSearchFields([opt.id, opt.displayName]),
    }));
  }, [activeWorker, identities]);

  const activeModelId = completion?.selectedModel ?? activeWorker?.defaultModel ?? indexedModels[0]?.item.modelId ?? '';

  const indexedEfforts = useMemo<PreindexedEntry<SelectableCompletionItem>[]>(
    () =>
      getThinkingEffortsForModel(activeWorker?.harness ?? 'codex', activeModelId, activeWorker?.models).map((opt) => ({
        item: { key: `effort:${opt.value}`, kind: 'effort', effortValue: opt.value, isRecommendedEffort: opt.isRecommended },
        fields: [opt.value.toLowerCase()],
      })),
    [activeModelId, activeWorker],
  );

  const stageComputation = useMemo(() => {
    if (!completion) return EMPTY_STAGE;
    const q = completion.fuzzyQuery.trim().toLowerCase();
    if (completion.stage === 'root') {
      if (!q) return rootIndex.emptyResult;
      const createScore = bestPreindexedScore(q, createKeywords);
      const createGrp = createScore !== null ? [CREATE_ITEM] : [];
      const humans = filterPreindexed(rootIndex.humans, q);
      const agents = filterPreindexed(rootIndex.agents, q);
      const attendees = rootIndex.isThreadMode ? filterPreindexed(rootIndex.attendees, q) : [];
      const rootGroups = (rootIndex.isThreadMode
        ? [attendees.map((x) => x.item), createGrp, humans.map((x) => x.item), agents.map((x) => x.item)]
        : [createGrp, humans.map((x) => x.item), agents.map((x) => x.item)]
      ).filter((g) => g.length > 0);
      const items = rootGroups.flat();

      let bestKey = items[0]?.key ?? '';
      if (!rootIndex.isThreadMode) {
        const nonCreate = humans[0] && agents[0] ? (agents[0].score > humans[0].score ? agents[0] : humans[0]) : (humans[0] ?? agents[0]);
        if (nonCreate && (createScore === null || nonCreate.score >= createScore)) bestKey = nonCreate.item.key;
        else if (createScore !== null) bestKey = CREATE_ITEM.key;
      } else {
        let bestScore = -1;
        for (const c of [
          attendees[0] && { key: attendees[0].item.key, score: attendees[0].score },
          createScore !== null ? { key: CREATE_ITEM.key, score: createScore } : undefined,
          humans[0] && { key: humans[0].item.key, score: humans[0].score },
          agents[0] && { key: agents[0].item.key, score: agents[0].score },
        ]) {
          if (c && c.score > bestScore) { bestScore = c.score; bestKey = c.key; }
        }
      }
      return { items, rootGroups, defaultRootActiveKey: bestKey, visibleRowCount: items.length + Math.max(0, rootGroups.length - 1) };
    }
    const source = completion.stage === 'harness' ? indexedWorkers : completion.stage === 'model' ? indexedModels : indexedEfforts;
    const items = q ? filterPreindexed(source, q).map((x) => x.item) : source.map((e) => e.item);
    return { items, rootGroups: [], defaultRootActiveKey: '', visibleRowCount: items.length };
  }, [completion, createKeywords, indexedEfforts, indexedModels, indexedWorkers, rootIndex]);

  const resolvedActiveKey = !completion
    ? ''
    : resolveActiveListKey(
        stageComputation.items, completion.activeKey,
        completion.stage === 'root' && stageComputation.defaultRootActiveKey
          ? stageComputation.defaultRootActiveKey
          : completion.stage === 'effort' && !completion.fuzzyQuery.trim()
            ? stageComputation.items.find((it) => it.isRecommendedEffort)?.key
            : undefined,
      );

  useEffect(() => {
    if (!completion || !completionListRef.current) return;
    const activeEl = completionListRef.current.querySelector('.cb-nt-completion-option.is-active');
    if (activeEl instanceof HTMLElement && typeof activeEl.scrollIntoView === 'function') activeEl.scrollIntoView({ block: 'nearest' });
  }, [completion, resolvedActiveKey]);

  const dismissKeepAt = () => {
    core.clearTimers();
    core.pendingCaretRef.current = completion?.anchorEnd ?? (textareaRef.current?.value ?? text).length;
    setCompletion(null);
  };

  const transitionToNextStage = (
    nextStage: CompletionStage, patch: Partial<Pick<CompletionWizardState, 'selectedWorker' | 'selectedModel'>>, rows: number,
  ) => {
    bufferedNextQueryRef.current = '';
    core.patchState({ ...patch, transitionPhase: 'exiting', error: null });
    core.scheduleExit(exitMsForRows(rows), () => {
      const fuzzyQuery = bufferedNextQueryRef.current;
      bufferedNextQueryRef.current = '';
      core.patchState({ ...patch, stage: nextStage, fuzzyQuery, activeKey: nextStage === 'root' ? 'create' : '', transitionPhase: 'entering', error: null });
    });
  };

  const finalizeAgentCreation = async (effortValue: string, rows: number) => {
    if (!completion || spawningAgent) return;
    if (!activeWorker) { core.patchState({ error: t('spawnAgentNoWorkers') }); return; }
    const { anchorStart, anchorEnd, selectedModel } = completion;
    core.clearTimers();
    setSpawningAgent(true);
    core.patchState({ transitionPhase: 'exiting', error: null });
    const animWait = new Promise<void>((resolve) => {
      if (typeof window === 'undefined') return resolve();
      core.timersRef.current.exit = window.setTimeout(() => { core.timersRef.current.exit = null; resolve(); }, exitMsForRows(rows));
    });
    const [res] = await Promise.all([
      spawnAgent({ workerAddress: activeWorker.address, model: selectedModel ?? activeWorker.defaultModel ?? undefined, reasoningEffort: effortValue, originThreadId: originThread?.id }),
      animWait,
    ]);
    setSpawningAgent(false);
    if (res.error || !res.identity) { core.patchState({ transitionPhase: 'idle', error: res.error ?? t('spawnAgentNoWorkers') }); return; }
    core.replaceRangeAndClose(anchorStart, anchorEnd, `${formatMentionHandle(res.identity.address)} `, true);
  };

  const confirmCompletionItem = (item: SelectableCompletionItem) => {
    if (!completion || completion.transitionPhase === 'exiting' || spawningAgent) return;
    const rows = stageComputation.visibleRowCount;
    if (item.kind === 'agent' && item.identity && !isAgentReadyToMention(item.identity)) {
      core.patchState({ error: item.identity.readinessReason || ti(item.identity.readinessState === 'loading' ? 'agentInfoLoading' : 'agentUnavailableLabel') });
      return;
    }
    if ((item.kind === 'human' || item.kind === 'agent') && item.identity) {
      core.replaceRangeAndClose(completion.anchorStart, completion.anchorEnd, `${formatMentionHandle(item.identity.address)} `, true);
    } else if (item.kind === 'create') transitionToNextStage('harness', {}, rows);
    else if (item.kind === 'harness' && item.worker) {
      const models = getSupportedModelsForHarness(item.worker.harness, item.worker.defaultModel, [], item.worker.models);
      if (models.length === 0) {
        core.patchState({ error: item.worker.modelsLoading ? ti('workerModelsLoadingHint') : ti('workerNoModelsError') });
        return;
      }
      transitionToNextStage('model', { selectedWorker: item.worker }, rows);
    } else if (item.kind === 'model' && item.modelId) {
      const efforts = getThinkingEffortsForModel(activeWorker?.harness ?? '', item.modelId, activeWorker?.models);
      if (efforts.length === 0) void finalizeAgentCreation('', rows);
      else transitionToNextStage('effort', { selectedModel: item.modelId }, rows);
    } else if (item.kind === 'effort' && item.effortValue) void finalizeAgentCreation(item.effortValue, rows);
  };

  const stepBackStage = () => {
    if (!completion) return;
    if (completion.stage === 'root') { core.replaceRangeAndClose(completion.anchorStart, completion.anchorEnd, '', true); return; }
    core.clearTimers();
    setCompletion((prev) => {
      if (!prev) return null;
      const [stage, activeKey]: [CompletionStage, string] =
        prev.stage === 'effort' ? ['model', prev.selectedModel ? `model:${prev.selectedModel}` : '']
          : prev.stage === 'model' ? ['harness', prev.selectedWorker ? `harness:${prev.selectedWorker.address}` : '']
            : ['root', 'create'];
      return { ...prev, stage, fuzzyQuery: '', activeKey, transitionPhase: 'entering', error: null };
    });
  };

  const handleCompletionKeyDown = (e: ReactKeyboardEvent<HTMLElement>): boolean => {
    if (!completion) return false;
    return handlePopupNavKey(e, {
      queryEmpty: completion.fuzzyQuery.length === 0,
      onCycle: (delta) => {
        if (completion.transitionPhase === 'exiting') return;
        const nextKey = cycleListKey(stageComputation.items, resolvedActiveKey, delta);
        if (nextKey) core.patchState({ activeKey: nextKey });
      },
      onEnter: () => { const target = stageComputation.items.find((it) => it.key === resolvedActiveKey); if (target) confirmCompletionItem(target); },
      onBackspaceEmpty: () => { if (completion.transitionPhase !== 'exiting') stepBackStage(); },
      onEscape: dismissKeepAt,
    });
  };

  const openAtAnchor = (anchorStart: number, anchorEnd: number, el?: HTMLTextAreaElement | null) =>
    setCompletion({
      anchorStart, anchorEnd, coords: core.measureAnchor(anchorStart, el),
      stage: 'root', fuzzyQuery: '', activeKey: '', selectedWorker: null, selectedModel: null, transitionPhase: 'entering', error: null,
    });

  const stageBreadcrumb = !completion ? ''
    : completion.stage === 'root' ? '@'
      : completion.stage === 'harness' ? t('newThreadCompletionStageHarness')
        : completion.stage === 'model'
          ? `${completion.selectedWorker ? formatHarnessDisplayName(completion.selectedWorker.harness) : ''} · ${t('newThreadCompletionStageModel')}`
          : `${completion.selectedModel ?? ''} · ${t('newThreadCompletionStageEffort')}`;

  return {
    isOpen: completion !== null, spawningAgent, scheduleCaret: core.scheduleCaret, closeReset: core.closeReset, dismissKeepAt,
    toggleAtCursor: () => core.toggleTrigger('@', dismissKeepAt, openAtAnchor),
    interceptTextareaChange: (rawVal, rawCursor) =>
      core.interceptTrigger(rawVal, rawCursor, '@', openAtAnchor, (added) => {
        if (completion?.transitionPhase === 'exiting') bufferedNextQueryRef.current += added;
        else setCompletion((prev) => (prev ? { ...prev, fuzzyQuery: prev.fuzzyQuery + added } : null));
      }),
    handleTextareaKeyDown: handleCompletionKeyDown,
    menuProps: {
      wizardState: completion, placement, spawningAgent, stageBreadcrumb,
      rootGroups: stageComputation.rootGroups, items: stageComputation.items, resolvedActiveKey,
      hasWorkers: indexedWorkers.length > 0, originThread, localSite, fuzzyInputRef, completionListRef,
      onFuzzyChange: (val) => {
        if (!completion) return;
        if (completion.transitionPhase === 'exiting') bufferedNextQueryRef.current = val;
        else core.patchState({ fuzzyQuery: val, activeKey: '' });
      },
      onFuzzyKeyDown: (e) => { handleCompletionKeyDown(e); },
      onHoverItem: core.onHoverItem,
      onConfirmItem: confirmCompletionItem,
    },
  };
}

export const MentionCompletionMenu = memo(function MentionCompletionMenu({
  wizardState, placement, spawningAgent, stageBreadcrumb, rootGroups, items,
  resolvedActiveKey, hasWorkers, originThread, localSite, fuzzyInputRef,
  completionListRef, onFuzzyChange, onFuzzyKeyDown, onHoverItem, onConfirmItem,
  testIdPrefix = 'nt-completion',
}: MentionCompletionMenuProps): JSX.Element | null {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const ti = useSliceT(IDENTITY_MESSAGES);
  if (!wizardState) return null;

  const badge = (icon: ReactNode) => <span className="cb-nt-completion-icon-badge" aria-hidden="true">{icon}</span>;
  const arrow = <ArrowRight size={14} aria-hidden="true" />;

  const renderRow = (item: SelectableCompletionItem) => {
    let testId = '', main: ReactNode = null, right: ReactNode = null;
    if (item.kind === 'create') {
      testId = `${testIdPrefix}-create-agent`;
      main = (<>{badge(<Add size={16} />)}<span className="cb-nt-completion-text-col"><span className="cb-nt-completion-title">{t('newThreadMentionCreateTitle')}</span><span className="cb-nt-completion-sub">{t('newThreadMentionCreateSub')}</span></span></>);
      right = arrow;
    } else if ((item.kind === 'human' || item.kind === 'agent') && item.identity) {
      const id = item.identity;
      const refIid = originThread && (item.isThreadAttendee || id.originThreadId === originThread.id) ? originThread.iid : (id.originThreadIid ?? id.workingThreads?.[0]?.iid);
      const unready = item.kind === 'agent' && !isAgentReadyToMention(id);
      const statusSuffix = unready
        ? (id.readinessState === 'loading' ? ti('agentInfoLoading') : ti('agentUnavailableLabel'))
        : null;
      testId = `${testIdPrefix}-${item.kind}-${id.address}`;
      main = (<><Avatar address={id.address} size="xs" disablePopover /><IdentityBadge address={id.address} alwaysFull disablePopover /></>);
      right = (
        <span className="cb-nt-completion-meta">
          {item.kind === 'human'
            ? id.displayName
            : statusSuffix
              ? statusSuffix
              : [refIid ? `#${refIid}` : null, id.model || id.harness || tc('kindAgent'), id.slotRemainingPct !== undefined ? `${Math.round(id.slotRemainingPct)}%` : null].filter(Boolean).join(' · ')}
        </span>
      );
    } else if (item.kind === 'harness' && item.worker) {
      const w = item.worker;
      testId = `${testIdPrefix}-harness-${w.harness}`;
      main = (<>{badge(<Bot size={16} />)}<span className="cb-nt-completion-title">{formatHarnessDisplayName(w.harness)}</span></>);
      right = (<><span className="cb-nt-completion-meta">{w.modelsLoading && !(w.models?.length) ? ti('workerModelsLoadingHint') : (w.site === localSite ? w.harness : `${w.harness}@${w.site}`)}</span>{arrow}</>);
    } else if (item.kind === 'model' && item.modelId) {
      const meta = [item.modelDisplayName && item.modelDisplayName.toLowerCase() !== item.modelId.toLowerCase() ? item.modelDisplayName : null, item.isDefaultModel ? t('newThreadCompletionDefaultTag') : null].filter(Boolean);
      testId = `${testIdPrefix}-model-${item.modelId}`;
      main = (<>{badge(<Chip size={16} />)}<span className="cb-nt-completion-mono">{item.modelId}</span></>);
      right = (<>{meta.length > 0 && <span className="cb-nt-completion-meta">{meta.join(' · ')}</span>}{arrow}</>);
    } else if (item.kind === 'effort' && item.effortValue) {
      testId = `${testIdPrefix}-effort-${item.effortValue}`;
      main = (<>{badge(<Flash size={16} />)}<span className="cb-nt-completion-mono">{item.effortValue}</span></>);
      right = (<>{item.isRecommendedEffort && <span className="cb-nt-completion-meta">{t('newThreadCompletionRecommendedTag')}</span>}<span className="cb-nt-completion-key">Enter</span></>);
    } else return null;

    const isActive = resolvedActiveKey === item.key;
    const isDisabled = item.kind === 'agent' && Boolean(item.identity) && !isAgentReadyToMention(item.identity!);
    return (
      <button
        key={item.key} type="button" role="option" aria-selected={isActive}
        aria-disabled={isDisabled || undefined}
        disabled={isDisabled}
        title={isDisabled ? item.identity?.readinessReason : undefined}
        className={`cb-nt-completion-row cb-nt-completion-option${isActive ? ' is-active' : ''}${isDisabled ? ' is-disabled' : ''}`}
        onMouseEnter={() => onHoverItem(item.key)} onClick={() => onConfirmItem(item)} data-testid={testId}
      >
        <span className="cb-nt-completion-main">{main}</span>
        <span className="cb-nt-completion-right">{right}</span>
      </button>
    );
  };

  return (
    <div
      className={`cb-nt-completion-menu${placement === 'above-container' ? ' cb-nt-completion-menu--above' : ''}`}
      style={getPopupPositionStyle(placement, wizardState.coords)}
      data-stage={wizardState.stage} data-testid={`${testIdPrefix}-menu`}
      onMouseDown={(e) => { if (e.target !== fuzzyInputRef.current) e.preventDefault(); }}
    >
      <div className="cb-nt-completion-head">
        <span className="cb-nt-completion-stage-label">{stageBreadcrumb}</span>
        <input
          ref={fuzzyInputRef} type="text" className="cb-nt-completion-search"
          aria-label={t('newThreadCompletionFilterRoot')} placeholder={t('newThreadCompletionFilterRoot')}
          value={wizardState.fuzzyQuery} onChange={(e) => onFuzzyChange(e.target.value)}
          onKeyDown={onFuzzyKeyDown} data-testid={`${testIdPrefix}-fuzzy-input`}
        />
      </div>
      <div ref={completionListRef} role="listbox" aria-label={stageBreadcrumb} className={`cb-nt-completion-list cb-nt-completion-list--${wizardState.transitionPhase}`}>
        {wizardState.stage === 'root'
          ? rootGroups.map((group, idx) => (
              <Fragment key={`grp-${group[0]?.key ?? idx}`}>
                {idx > 0 && <div role="separator" className="cb-nt-completion-row cb-nt-completion-sep" />}
                {group.map(renderRow)}
              </Fragment>
            ))
          : items.map(renderRow)}
        {items.length === 0 && (
          <div className="cb-nt-completion-empty">
            {wizardState.stage === 'harness' && !hasWorkers ? t('spawnAgentNoWorkers') : t('newThreadMentionEmpty')}
          </div>
        )}
      </div>
      {spawningAgent && <div className="cb-nt-completion-status">{t('newThreadCompletionSpawning')}</div>}
      {wizardState.error && <div className="cb-nt-completion-error">{wizardState.error}</div>}
    </div>
  );
});
