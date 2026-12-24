import {
  Fragment,
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type JSX,
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
} from 'react';
import { Add, ArrowRight, Bot, Chip, Flash } from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import {
  bestFuzzyScore,
  buildRootMentionGroups,
  fuzzyMatchScore,
  getSupportedModelsForHarness,
  getThinkingEffortsForModel,
} from '../features/modals/newThreadIsland';
import { useI18n, useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { formatMentionHandle } from '../lib/identityPrettifier';
import type { Identity, Thread, WorkerResource } from '../types/models';
import { Avatar } from './Avatar';
import { IdentityBadge } from './IdentityBadge';
import { formatHarnessDisplayName } from './WebCliLoginModal';
import './mentionCompletionWizard.scss';

export type CompletionStage = 'root' | 'harness' | 'model' | 'effort';
export type CompletionTransitionPhase = 'entering' | 'idle' | 'exiting';
export type CompletionPlacement = 'below-caret' | 'above-container';

export interface CompletionAnchorCoords {
  top: number;
  left: number;
}

interface CompletionWizardState {
  anchorStart: number;
  anchorEnd: number;
  coords: CompletionAnchorCoords;
  stage: CompletionStage;
  fuzzyQuery: string;
  activeKey: string;
  selectedWorker: WorkerResource | null;
  selectedModel: string | null;
  transitionPhase: CompletionTransitionPhase;
  error: string | null;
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

const EXIT_BASE_MS = 115;
const EXIT_STAGGER_STEP_MS = 28;
const EXIT_MAX_STAGGER_ITEMS = 8;
const ENTER_SETTLE_MS = 260;

/**
 * Measures the approximate `{ top, left }` pixel offset of `charIndex` inside a `<textarea>`
 * relative to `container`, clamping cleanly so the floating completion menu fits.
 */
export function measureTextareaCaretCoords(
  textarea: HTMLTextAreaElement | null,
  container: HTMLElement | null,
  charIndex: number,
  placement: CompletionPlacement,
): CompletionAnchorCoords {
  const minMargin = placement === 'above-container' ? 0 : 20;
  const fallback: CompletionAnchorCoords = {
    top: 64,
    left: placement === 'above-container' ? 0 : 32,
  };
  if (typeof document === 'undefined' || !textarea) {
    return fallback;
  }
  const win = document.defaultView;
  if (!win) return fallback;

  const computed = win.getComputedStyle(textarea);
  const mirror = document.createElement('div');
  const propsToCopy = [
    'boxSizing',
    'width',
    'fontFamily',
    'fontSize',
    'fontWeight',
    'fontStyle',
    'letterSpacing',
    'lineHeight',
    'textTransform',
    'paddingTop',
    'paddingRight',
    'paddingBottom',
    'paddingLeft',
  ] as const;

  mirror.style.position = 'absolute';
  mirror.style.visibility = 'hidden';
  mirror.style.pointerEvents = 'none';
  mirror.style.whiteSpace = 'pre-wrap';
  mirror.style.wordWrap = 'break-word';
  mirror.style.overflowWrap = 'break-word';
  mirror.style.top = '0';
  mirror.style.left = '-9999px';

  for (const prop of propsToCopy) {
    mirror.style[prop] = computed[prop];
  }
  if (!mirror.style.width || mirror.style.width === '0px') {
    mirror.style.width = `${Math.max(240, textarea.clientWidth || 560)}px`;
  }

  const textBefore = textarea.value.slice(0, Math.max(0, charIndex));
  mirror.textContent = textBefore;
  const marker = document.createElement('span');
  marker.textContent = '@';
  mirror.appendChild(marker);
  document.body.appendChild(mirror);

  const rawTop = marker.offsetTop - textarea.scrollTop;
  let rawLeft = marker.offsetLeft - textarea.scrollLeft;
  const lineH = parseFloat(computed.lineHeight) || 24;
  document.body.removeChild(mirror);

  if (rawTop === 0 && rawLeft === 0 && textBefore.length > 0 && textarea.clientWidth === 0) {
    return fallback;
  }

  if (container && typeof textarea.getBoundingClientRect === 'function') {
    const taRect = textarea.getBoundingClientRect();
    const ctRect = container.getBoundingClientRect();
    if (ctRect.width > 0 && taRect.width > 0) {
      rawLeft += taRect.left - ctRect.left;
    }
  }

  const containerW = container?.clientWidth || textarea.clientWidth || 640;
  const containerH = container?.clientHeight || textarea.clientHeight || 340;
  const menuW = 368;
  const clampedLeft = Math.max(
    minMargin,
    Math.min(rawLeft, Math.max(minMargin, containerW - menuW - minMargin)),
  );
  const clampedTop = Math.max(
    36,
    Math.min(rawTop + lineH + 8, Math.max(56, containerH - 48)),
  );

  return {
    top: Math.round(clampedTop),
    left: Math.round(clampedLeft),
  };
}

export interface UseMentionCompletionWizardOptions {
  text: string;
  onChangeText: (nextValue: string) => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  anchorContainerRef?: RefObject<HTMLElement | null>;
  placement: CompletionPlacement;
  /** Optional active thread when replying inside a thread (`spawnAgent.originThreadId`). */
  originThread?: Thread | null;
  /** Whether the surrounding surface is active/mounted (defaults to true). */
  active?: boolean;
  /** Whether focus restoration / capture is temporarily paused (e.g. a stacked confirm dialog). */
  paused?: boolean;
  /** Fired before opening `@` completion (e.g. to clear ghost word completion or close popovers). */
  onBeforeOpen?: () => void;
  /** Fired immediately after caret is restored on the textarea. */
  onCaretRestored?: () => void;
}

export interface MentionCompletionWizardController {
  isOpen: boolean;
  spawningAgent: boolean;
  /** Call to schedule deterministic caret restoration on the textarea. */
  scheduleCaret: (caretPos?: number | null) => void;
  /** Close completion immediately without modifying text. */
  closeReset: () => void;
  /** Close completion and restore caret right after `@`. */
  dismissKeepAt: () => void;
  /** Toggle `@` completion from an explicit toolbar `@` button. */
  toggleAtCursor: () => void;
  /**
   * Intercepts `<textarea onChange>`:
   * - While completion is open, routes newly typed text into fuzzy search instead of mutating textarea text.
   * - When `@` is typed at start-of-input or after whitespace, updates text with `@`, opens completion, and returns `true`.
   * - Otherwise returns `false` so normal text handling can proceed.
   */
  interceptTextareaChange: (rawValue: string, rawCursor: number) => boolean;
  /**
   * Intercepts `<textarea onKeyDown>` when completion is open. Returns `true` if handled.
   */
  handleTextareaKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => boolean;
  /** Props passed directly to `<MentionCompletionMenu {...wizard.menuProps} />`. */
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
  text,
  onChangeText,
  textareaRef,
  anchorContainerRef,
  placement,
  originThread = null,
  active = true,
  paused = false,
  onBeforeOpen,
  onCaretRestored,
}: UseMentionCompletionWizardOptions): MentionCompletionWizardController {
  const t = useSliceT(SHELL_MESSAGES);
  const { viewer, identities, workerResources, spawnAgent } = useStudio();

  const [completion, setCompletion] = useState<CompletionWizardState | null>(null);
  const [spawningAgent, setSpawningAgent] = useState(false);

  const fuzzyInputRef = useRef<HTMLInputElement | null>(null);
  const completionListRef = useRef<HTMLDivElement | null>(null);
  const transitionTimerRef = useRef<number | null>(null);
  const settleTimerRef = useRef<number | null>(null);
  const bufferedNextQueryRef = useRef<string>('');
  const pendingCaretRef = useRef<number | null>(null);

  const clearTransitionTimers = useCallback(() => {
    if (transitionTimerRef.current !== null && typeof window !== 'undefined') {
      window.clearTimeout(transitionTimerRef.current);
      transitionTimerRef.current = null;
    }
    if (settleTimerRef.current !== null && typeof window !== 'undefined') {
      window.clearTimeout(settleTimerRef.current);
      settleTimerRef.current = null;
    }
  }, []);

  useEffect(() => () => clearTransitionTimers(), [clearTransitionTimers]);

  const closeReset = useCallback(() => {
    clearTransitionTimers();
    setCompletion(null);
    setSpawningAgent(false);
    bufferedNextQueryRef.current = '';
    pendingCaretRef.current = null;
  }, [clearTransitionTimers]);

  useEffect(() => {
    if (!active) {
      closeReset();
    }
  }, [active, closeReset]);

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    const viewerId = identities.find(
      (id) => id.address === viewer || id.address === parsed.canonical,
    );
    return viewerId?.site || parsed.site || '';
  }, [identities, viewer]);

  // Focus inline fuzzy search input synchronously so characters typed during completion never leak into textarea.
  useLayoutEffect(() => {
    if (!active || !completion || paused) return;
    const input = fuzzyInputRef.current;
    if (input && typeof document !== 'undefined' && document.activeElement !== input) {
      try {
        input.focus({ preventScroll: true });
      } catch {
        input.focus();
      }
    }
  }, [active, completion, paused]);

  // Deterministic caret restoration right after React commits `text` and unmounts the completion menu.
  useLayoutEffect(() => {
    if (
      !active ||
      completion !== null ||
      paused ||
      pendingCaretRef.current === null
    ) {
      return undefined;
    }
    const targetCaret = pendingCaretRef.current;
    pendingCaretRef.current = null;
    const el = textareaRef.current;
    if (!el) return undefined;

    const expectedVal = el.value;
    const clamped = Math.max(0, Math.min(targetCaret, expectedVal.length));
    try {
      el.focus({ preventScroll: true });
    } catch {
      el.focus();
    }
    el.setSelectionRange(clamped, clamped);
    onCaretRestored?.();

    if (typeof window !== 'undefined') {
      const rafId = window.requestAnimationFrame(() => {
        if (textareaRef.current === el && el.value === expectedVal) {
          if (typeof document !== 'undefined' && document.activeElement !== el) {
            try {
              el.focus({ preventScroll: true });
            } catch {
              el.focus();
            }
          }
          el.setSelectionRange(clamped, clamped);
          onCaretRestored?.();
        }
      });
      return () => window.cancelAnimationFrame(rafId);
    }
    return undefined;
  }, [active, completion, onCaretRestored, paused, text, textareaRef]);

  // Settle 'entering' animation state back to 'idle' so subsequent 'exiting' CSS transitions always fire cleanly.
  useEffect(() => {
    if (!completion || completion.transitionPhase !== 'entering') return undefined;
    if (typeof window === 'undefined') return undefined;
    if (settleTimerRef.current !== null) {
      window.clearTimeout(settleTimerRef.current);
    }
    settleTimerRef.current = window.setTimeout(() => {
      settleTimerRef.current = null;
      setCompletion((prev) =>
        prev && prev.transitionPhase === 'entering'
          ? { ...prev, transitionPhase: 'idle' }
          : prev,
      );
    }, ENTER_SETTLE_MS);
    return () => {
      if (settleTimerRef.current !== null) {
        window.clearTimeout(settleTimerRef.current);
        settleTimerRef.current = null;
      }
    };
  }, [completion]);

  const sortedWorkers = useMemo(() => {
    return [...workerResources].sort((a, b) => {
      const aLocal = a.site === localSite ? 0 : 1;
      const bLocal = b.site === localSite ? 0 : 1;
      if (aLocal !== bLocal) return aLocal - bLocal;
      return formatHarnessDisplayName(a.harness).localeCompare(
        formatHarnessDisplayName(b.harness),
      );
    });
  }, [localSite, workerResources]);

  const stageComputation = useMemo(() => {
    if (!completion) {
      return {
        items: [] as SelectableCompletionItem[],
        rootGroups: [] as SelectableCompletionItem[][],
        defaultRootActiveKey: '',
        visibleRowCount: 0,
      };
    }

    const q = completion.fuzzyQuery.trim();

    if (completion.stage === 'root') {
      const { groups, flatItems, bestActiveKey } = buildRootMentionGroups({
        query: q,
        identities,
        viewer,
        localSite,
        originThread,
        createKeywords: [
          'create new agent',
          'new agent',
          'spawn agent',
          t('newThreadMentionCreateTitle'),
          '新建智能体',
          '创建智能体',
        ],
        formatHandle: formatMentionHandle,
      });

      const rootGroups: SelectableCompletionItem[][] = groups.map((grp) =>
        grp.map((entry) => ({
          key: entry.key,
          kind: entry.kind,
          identity: entry.identity,
          isThreadAttendee: entry.isThreadAttendee,
        })),
      );
      const items: SelectableCompletionItem[] = flatItems.map((entry) => ({
        key: entry.key,
        kind: entry.kind,
        identity: entry.identity,
        isThreadAttendee: entry.isThreadAttendee,
      }));
      const sepCount = Math.max(0, rootGroups.length - 1);

      return {
        items,
        rootGroups,
        defaultRootActiveKey: bestActiveKey,
        visibleRowCount: items.length + sepCount,
      };
    }

    if (completion.stage === 'harness') {
      const scored = sortedWorkers
        .map((w) => ({
          w,
          score: bestFuzzyScore(q, [
            formatHarnessDisplayName(w.harness),
            w.harness,
            w.name,
            w.site,
            w.address,
            w.defaultModel,
          ]),
        }))
        .filter((entry): entry is { w: WorkerResource; score: number } => entry.score !== null)
        .sort((a, b) => (q && b.score !== a.score ? b.score - a.score : 0));

      const items: SelectableCompletionItem[] = scored.map(({ w }) => ({
        key: `harness:${w.address}`,
        kind: 'harness',
        worker: w,
      }));
      return {
        items,
        rootGroups: [],
        defaultRootActiveKey: '',
        visibleRowCount: items.length,
      };
    }

    if (completion.stage === 'model') {
      const worker = completion.selectedWorker ?? sortedWorkers[0] ?? null;
      const extraModels = worker
        ? identities
            .filter(
              (id) =>
                id.kind === 'agent' &&
                id.harness?.toLowerCase() === worker.harness.toLowerCase() &&
                Boolean(id.model),
            )
            .map((id) => id.model!)
        : [];
      const catalog = getSupportedModelsForHarness(
        worker?.harness ?? 'codex',
        worker?.defaultModel,
        extraModels,
        worker?.models,
      );
      const scored = catalog
        .map((opt) => ({
          opt,
          score: bestFuzzyScore(q, [opt.id, opt.displayName]),
        }))
        .filter(
          (entry): entry is { opt: (typeof catalog)[number]; score: number } =>
            entry.score !== null,
        )
        .sort((a, b) => (q && b.score !== a.score ? b.score - a.score : 0));

      const items: SelectableCompletionItem[] = scored.map(({ opt }) => ({
        key: `model:${opt.id}`,
        kind: 'model',
        modelId: opt.id,
        modelDisplayName: opt.displayName,
        isDefaultModel: opt.isDefault,
      }));
      return {
        items,
        rootGroups: [],
        defaultRootActiveKey: '',
        visibleRowCount: items.length,
      };
    }

    // Stage 'effort'
    const worker = completion.selectedWorker ?? sortedWorkers[0] ?? null;
    const fallbackModel =
      getSupportedModelsForHarness(
        worker?.harness ?? 'codex',
        worker?.defaultModel,
        [],
        worker?.models,
      )[0]?.id ?? '';
    const modelId = completion.selectedModel ?? worker?.defaultModel ?? fallbackModel;
    const efforts = getThinkingEffortsForModel(
      worker?.harness ?? 'codex',
      modelId,
      worker?.models,
    );
    const scored = efforts
      .map((opt) => ({
        opt,
        score: fuzzyMatchScore(q, opt.value),
      }))
      .filter(
        (entry): entry is { opt: (typeof efforts)[number]; score: number } =>
          entry.score !== null,
      )
      .sort((a, b) => (q && b.score !== a.score ? b.score - a.score : 0));

    const items: SelectableCompletionItem[] = scored.map(({ opt }) => ({
      key: `effort:${opt.value}`,
      kind: 'effort',
      effortValue: opt.value,
      isRecommendedEffort: opt.isRecommended,
    }));
    return {
      items,
      rootGroups: [],
      defaultRootActiveKey: '',
      visibleRowCount: items.length,
    };
  }, [completion, identities, localSite, originThread, sortedWorkers, t, viewer]);

  const resolvedActiveKey = useMemo(() => {
    if (!completion) return '';
    const { items, defaultRootActiveKey } = stageComputation;
    if (items.length === 0) return '';
    if (items.some((it) => it.key === completion.activeKey)) {
      return completion.activeKey;
    }
    if (completion.stage === 'root' && defaultRootActiveKey) {
      return defaultRootActiveKey;
    }
    if (completion.stage === 'effort' && !completion.fuzzyQuery.trim()) {
      const rec = items.find((it) => it.isRecommendedEffort);
      if (rec) return rec.key;
    }
    return items[0]!.key;
  }, [completion, stageComputation]);

  useEffect(() => {
    if (!completion || !completionListRef.current) return;
    const activeEl = completionListRef.current.querySelector(
      '.cb-nt-completion-option.is-active',
    );
    if (activeEl instanceof HTMLElement && typeof activeEl.scrollIntoView === 'function') {
      activeEl.scrollIntoView({ block: 'nearest' });
    }
  }, [completion, resolvedActiveKey]);

  const scheduleCaret = useCallback(
    (caretPos?: number | null) => {
      if (caretPos === null) {
        pendingCaretRef.current = null;
        return;
      }
      const el = textareaRef.current;
      const fallbackEnd = el ? el.value.length : text.length;
      const targetPos = typeof caretPos === 'number' ? caretPos : fallbackEnd;
      pendingCaretRef.current = targetPos;
      if (typeof window !== 'undefined') {
        window.requestAnimationFrame(() => {
          const target = textareaRef.current;
          if (!target) return;
          try {
            target.focus({ preventScroll: true });
          } catch {
            target.focus();
          }
          const clamped = Math.max(0, Math.min(targetPos, target.value.length));
          target.setSelectionRange(clamped, clamped);
          onCaretRestored?.();
        });
      }
    },
    [onCaretRestored, text.length, textareaRef],
  );

  const insertMentionAndClose = useCallback(
    (range: { start: number; end: number }, address: string) => {
      clearTransitionTimers();
      const inserted = `${formatMentionHandle(address)} `;
      const base = textareaRef.current?.value ?? text;
      const start = Math.max(0, Math.min(range.start, base.length));
      const end = Math.max(start, Math.min(range.end, base.length));
      const nextVal = `${base.slice(0, start)}${inserted}${base.slice(end)}`;
      const nextCaret = start + inserted.length;
      pendingCaretRef.current = nextCaret;
      onChangeText(nextVal);
      setCompletion(null);
    },
    [clearTransitionTimers, onChangeText, text, textareaRef],
  );

  const dismissKeepAt = useCallback(() => {
    clearTransitionTimers();
    const baseLen = (textareaRef.current?.value ?? text).length;
    pendingCaretRef.current = completion?.anchorEnd ?? baseLen;
    setCompletion(null);
  }, [clearTransitionTimers, completion?.anchorEnd, text, textareaRef]);

  const deleteTriggerAtAndClose = useCallback(() => {
    if (!completion) return;
    clearTransitionTimers();
    const { anchorStart, anchorEnd } = completion;
    const base = textareaRef.current?.value ?? text;
    const start = Math.max(0, Math.min(anchorStart, base.length));
    const end = Math.max(start, Math.min(anchorEnd, base.length));
    const nextVal = `${base.slice(0, start)}${base.slice(end)}`;
    pendingCaretRef.current = start;
    onChangeText(nextVal);
    setCompletion(null);
  }, [clearTransitionTimers, completion, onChangeText, text, textareaRef]);

  const transitionToNextStage = useCallback(
    (
      nextStage: CompletionStage,
      patch: Partial<Pick<CompletionWizardState, 'selectedWorker' | 'selectedModel'>>,
      rowCount: number,
    ) => {
      clearTransitionTimers();
      bufferedNextQueryRef.current = '';
      setCompletion((prev) =>
        prev
          ? {
              ...prev,
              ...patch,
              transitionPhase: 'exiting',
              error: null,
            }
          : null,
      );

      const clampedRows = Math.min(Math.max(1, rowCount), EXIT_MAX_STAGGER_ITEMS);
      const exitDurationMs = EXIT_BASE_MS + (clampedRows - 1) * EXIT_STAGGER_STEP_MS;

      if (typeof window === 'undefined') return;
      transitionTimerRef.current = window.setTimeout(() => {
        transitionTimerRef.current = null;
        const bufferedQuery = bufferedNextQueryRef.current;
        bufferedNextQueryRef.current = '';

        setCompletion((prev) => {
          if (!prev) return null;
          let defaultActiveKey = '';
          if (nextStage === 'harness') {
            const firstW = sortedWorkers[0];
            defaultActiveKey = firstW ? `harness:${firstW.address}` : '';
          } else if (nextStage === 'model') {
            const w = patch.selectedWorker ?? prev.selectedWorker ?? sortedWorkers[0];
            const models = getSupportedModelsForHarness(
              w?.harness ?? 'codex',
              w?.defaultModel,
              [],
              w?.models,
            );
            defaultActiveKey = models[0] ? `model:${models[0].id}` : '';
          } else if (nextStage === 'effort') {
            const w = patch.selectedWorker ?? prev.selectedWorker ?? sortedWorkers[0];
            const fallbackModel =
              getSupportedModelsForHarness(
                w?.harness ?? 'codex',
                w?.defaultModel,
                [],
                w?.models,
              )[0]?.id ?? '';
            const m =
              patch.selectedModel ?? prev.selectedModel ?? w?.defaultModel ?? fallbackModel;
            const efforts = getThinkingEffortsForModel(w?.harness ?? 'codex', m, w?.models);
            const rec = efforts.find((e) => e.isRecommended) ?? efforts[0];
            defaultActiveKey = rec ? `effort:${rec.value}` : '';
          } else {
            defaultActiveKey = 'create';
          }

          return {
            ...prev,
            ...patch,
            stage: nextStage,
            fuzzyQuery: bufferedQuery,
            activeKey: defaultActiveKey,
            transitionPhase: 'entering',
            error: null,
          };
        });
      }, exitDurationMs);
    },
    [clearTransitionTimers, sortedWorkers],
  );

  const finalizeAgentCreation = useCallback(
    async (effortValue: string, rowCount: number) => {
      if (!completion || spawningAgent) return;
      const worker = completion.selectedWorker ?? sortedWorkers[0] ?? null;
      if (!worker) {
        setCompletion((prev) =>
          prev ? { ...prev, error: t('spawnAgentNoWorkers') } : null,
        );
        return;
      }
      const modelId = completion.selectedModel ?? worker.defaultModel ?? undefined;
      const range = { start: completion.anchorStart, end: completion.anchorEnd };

      clearTransitionTimers();
      setSpawningAgent(true);
      setCompletion((prev) =>
        prev ? { ...prev, transitionPhase: 'exiting', error: null } : null,
      );

      const clampedRows = Math.min(Math.max(1, rowCount), EXIT_MAX_STAGGER_ITEMS);
      const exitDurationMs = EXIT_BASE_MS + (clampedRows - 1) * EXIT_STAGGER_STEP_MS;
      const animWait = new Promise<void>((resolve) => {
        if (typeof window === 'undefined') {
          resolve();
          return;
        }
        transitionTimerRef.current = window.setTimeout(() => {
          transitionTimerRef.current = null;
          resolve();
        }, exitDurationMs);
      });

      const [res] = await Promise.all([
        spawnAgent({
          workerAddress: worker.address,
          model: modelId,
          reasoningEffort: effortValue,
          originThreadId: originThread?.id,
        }),
        animWait,
      ]);

      setSpawningAgent(false);
      if (res.error || !res.identity) {
        setCompletion((prev) =>
          prev
            ? {
                ...prev,
                transitionPhase: 'idle',
                error: res.error ?? t('spawnAgentNoWorkers'),
              }
            : null,
        );
        return;
      }

      insertMentionAndClose(range, res.identity.address);
    },
    [
      clearTransitionTimers,
      completion,
      insertMentionAndClose,
      originThread?.id,
      sortedWorkers,
      spawnAgent,
      spawningAgent,
      t,
    ],
  );

  const confirmCompletionItem = useCallback(
    (item: SelectableCompletionItem) => {
      if (!completion || completion.transitionPhase === 'exiting' || spawningAgent) {
        return;
      }
      const range = { start: completion.anchorStart, end: completion.anchorEnd };
      const rowCount = stageComputation.visibleRowCount;

      switch (item.kind) {
        case 'human':
        case 'agent': {
          if (item.identity) {
            insertMentionAndClose(range, item.identity.address);
          }
          break;
        }
        case 'create': {
          transitionToNextStage('harness', {}, rowCount);
          break;
        }
        case 'harness': {
          if (item.worker) {
            transitionToNextStage('model', { selectedWorker: item.worker }, rowCount);
          }
          break;
        }
        case 'model': {
          if (item.modelId) {
            transitionToNextStage('effort', { selectedModel: item.modelId }, rowCount);
          }
          break;
        }
        case 'effort': {
          if (item.effortValue) {
            void finalizeAgentCreation(item.effortValue, rowCount);
          }
          break;
        }
      }
    },
    [
      completion,
      finalizeAgentCreation,
      insertMentionAndClose,
      spawningAgent,
      stageComputation.visibleRowCount,
      transitionToNextStage,
    ],
  );

  const cycleActiveOption = useCallback(
    (delta: number) => {
      const { items } = stageComputation;
      if (!completion || items.length === 0 || completion.transitionPhase === 'exiting') {
        return;
      }
      const curIdx = items.findIndex((it) => it.key === resolvedActiveKey);
      const baseIdx = curIdx === -1 ? 0 : curIdx;
      const nextIdx = (baseIdx + delta + items.length) % items.length;
      const nextKey = items[nextIdx]?.key;
      if (!nextKey) return;
      setCompletion((prev) => (prev ? { ...prev, activeKey: nextKey } : null));
    },
    [completion, resolvedActiveKey, stageComputation],
  );

  const stepBackStage = useCallback(() => {
    if (!completion) return;
    if (completion.stage === 'root') {
      deleteTriggerAtAndClose();
      return;
    }
    clearTransitionTimers();
    setCompletion((prev) => {
      if (!prev) return null;
      if (prev.stage === 'effort') {
        return {
          ...prev,
          stage: 'model',
          fuzzyQuery: '',
          activeKey: prev.selectedModel ? `model:${prev.selectedModel}` : '',
          transitionPhase: 'entering',
          error: null,
        };
      }
      if (prev.stage === 'model') {
        return {
          ...prev,
          stage: 'harness',
          fuzzyQuery: '',
          activeKey: prev.selectedWorker ? `harness:${prev.selectedWorker.address}` : '',
          transitionPhase: 'entering',
          error: null,
        };
      }
      return {
        ...prev,
        stage: 'root',
        fuzzyQuery: '',
        activeKey: 'create',
        transitionPhase: 'entering',
        error: null,
      };
    });
  }, [clearTransitionTimers, completion, deleteTriggerAtAndClose]);

  const handleCompletionKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLElement>): boolean => {
      if (!completion) return false;
      if (e.nativeEvent.isComposing) return true;

      if (e.key === 'Tab') {
        e.preventDefault();
        cycleActiveOption(e.shiftKey ? -1 : 1);
        return true;
      }
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        cycleActiveOption(1);
        return true;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        cycleActiveOption(-1);
        return true;
      }
      if (e.key === 'Enter' && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
        e.preventDefault();
        const target = stageComputation.items.find((it) => it.key === resolvedActiveKey);
        if (target) {
          confirmCompletionItem(target);
        }
        return true;
      }
      if (e.key === 'Backspace' && completion.fuzzyQuery.length === 0) {
        e.preventDefault();
        if (completion.transitionPhase !== 'exiting') {
          stepBackStage();
        }
        return true;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        dismissKeepAt();
        return true;
      }
      return false;
    },
    [
      completion,
      confirmCompletionItem,
      cycleActiveOption,
      dismissKeepAt,
      resolvedActiveKey,
      stageComputation.items,
      stepBackStage,
    ],
  );

  const interceptTextareaChange = useCallback(
    (rawVal: string, rawCursor: number): boolean => {
      if (completion) {
        if (rawVal.length > text.length) {
          const added = rawVal.slice(
            Math.max(0, rawCursor - (rawVal.length - text.length)),
            rawCursor,
          );
          if (completion.transitionPhase === 'exiting') {
            bufferedNextQueryRef.current += added;
          } else {
            setCompletion((prev) =>
              prev ? { ...prev, fuzzyQuery: prev.fuzzyQuery + added } : null,
            );
          }
        }
        return true;
      }

      const justTypedAt =
        rawVal.length > text.length &&
        rawCursor > 0 &&
        rawVal[rawCursor - 1] === '@' &&
        (rawCursor === 1 || /\s/.test(rawVal[rawCursor - 2] ?? ''));

      if (justTypedAt) {
        onBeforeOpen?.();
        onChangeText(rawVal);
        const anchorStart = rawCursor - 1;
        const coords = measureTextareaCaretCoords(
          textareaRef.current,
          anchorContainerRef?.current ?? null,
          anchorStart,
          placement,
        );
        setCompletion({
          anchorStart,
          anchorEnd: rawCursor,
          coords,
          stage: 'root',
          fuzzyQuery: '',
          activeKey: '',
          selectedWorker: null,
          selectedModel: null,
          transitionPhase: 'entering',
          error: null,
        });
        return true;
      }

      return false;
    },
    [
      anchorContainerRef,
      completion,
      onBeforeOpen,
      onChangeText,
      placement,
      text.length,
      textareaRef,
    ],
  );

  const toggleAtCursor = useCallback(() => {
    if (completion) {
      dismissKeepAt();
      return;
    }
    onBeforeOpen?.();
    const el = textareaRef.current;
    const base = el?.value ?? text;
    const cursor = el?.selectionStart ?? base.length;
    const end = el?.selectionEnd ?? cursor;
    const needsSpace = cursor > 0 && !/\s/.test(base[cursor - 1] ?? '');
    const prefix = needsSpace ? ' @' : '@';
    const nextVal = `${base.slice(0, cursor)}${prefix}${base.slice(end)}`;
    const anchorStart = cursor + (needsSpace ? 1 : 0);
    const anchorEnd = anchorStart + 1;

    onChangeText(nextVal);
    const coords = measureTextareaCaretCoords(
      el,
      anchorContainerRef?.current ?? null,
      anchorStart,
      placement,
    );
    setCompletion({
      anchorStart,
      anchorEnd,
      coords,
      stage: 'root',
      fuzzyQuery: '',
      activeKey: '',
      selectedWorker: null,
      selectedModel: null,
      transitionPhase: 'entering',
      error: null,
    });
  }, [
    anchorContainerRef,
    completion,
    dismissKeepAt,
    onBeforeOpen,
    onChangeText,
    placement,
    text,
    textareaRef,
  ]);

  const stageBreadcrumb = useMemo(() => {
    if (!completion) return '';
    if (completion.stage === 'root') return '@';
    const harnessName = completion.selectedWorker
      ? formatHarnessDisplayName(completion.selectedWorker.harness)
      : '';
    if (completion.stage === 'harness') {
      return t('newThreadCompletionStageHarness');
    }
    if (completion.stage === 'model') {
      return `${harnessName} · ${t('newThreadCompletionStageModel')}`;
    }
    return `${completion.selectedModel ?? ''} · ${t('newThreadCompletionStageEffort')}`;
  }, [completion, t]);

  const onFuzzyChange = useCallback(
    (val: string) => {
      if (!completion) return;
      if (completion.transitionPhase === 'exiting') {
        bufferedNextQueryRef.current = val;
        return;
      }
      // Reset explicit activeKey on query edit so best fuzzy match highlights automatically.
      setCompletion((prev) =>
        prev ? { ...prev, fuzzyQuery: val, activeKey: '' } : null,
      );
    },
    [completion],
  );

  const onHoverItem = useCallback((key: string) => {
    setCompletion((prev) => (prev ? { ...prev, activeKey: key } : null));
  }, []);

  const menuProps: MentionCompletionMenuProps = {
    wizardState: completion,
    placement,
    spawningAgent,
    stageBreadcrumb,
    rootGroups: stageComputation.rootGroups,
    items: stageComputation.items,
    resolvedActiveKey,
    hasWorkers: sortedWorkers.length > 0,
    originThread,
    localSite,
    fuzzyInputRef,
    completionListRef,
    onFuzzyChange,
    onFuzzyKeyDown: (e) => {
      handleCompletionKeyDown(e);
    },
    onHoverItem,
    onConfirmItem: confirmCompletionItem,
  };

  return {
    isOpen: completion !== null,
    spawningAgent,
    scheduleCaret,
    closeReset,
    dismissKeepAt,
    toggleAtCursor,
    interceptTextareaChange,
    handleTextareaKeyDown: handleCompletionKeyDown,
    menuProps,
  };
}

export function MentionCompletionMenu({
  wizardState,
  placement,
  spawningAgent,
  stageBreadcrumb,
  rootGroups,
  items,
  resolvedActiveKey,
  hasWorkers,
  originThread,
  localSite,
  fuzzyInputRef,
  completionListRef,
  onFuzzyChange,
  onFuzzyKeyDown,
  onHoverItem,
  onConfirmItem,
  testIdPrefix = 'nt-completion',
}: MentionCompletionMenuProps): JSX.Element | null {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);

  if (!wizardState) return null;

  const renderRow = (item: SelectableCompletionItem) => {
    const isActive = resolvedActiveKey === item.key;

    if (item.kind === 'create') {
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-create-agent`}
        >
          <span className="cb-nt-completion-main">
            <span className="cb-nt-completion-icon-badge" aria-hidden="true">
              <Add size={16} />
            </span>
            <span className="cb-nt-completion-text-col">
              <span className="cb-nt-completion-title">
                {t('newThreadMentionCreateTitle')}
              </span>
              <span className="cb-nt-completion-sub">
                {t('newThreadMentionCreateSub')}
              </span>
            </span>
          </span>
          <span className="cb-nt-completion-right">
            <ArrowRight size={14} aria-hidden="true" />
          </span>
        </button>
      );
    }

    if (item.kind === 'human' && item.identity) {
      const id = item.identity;
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-human-${id.address}`}
        >
          <span className="cb-nt-completion-main">
            <Avatar address={id.address} size="xs" disablePopover />
            <IdentityBadge address={id.address} alwaysFull disablePopover />
          </span>
          <span className="cb-nt-completion-right">
            <span className="cb-nt-completion-meta">{id.displayName}</span>
          </span>
        </button>
      );
    }

    if (item.kind === 'agent' && item.identity) {
      const id = item.identity;
      const threadRefIid =
        originThread && (item.isThreadAttendee || id.originThreadId === originThread.id)
          ? originThread.iid
          : (id.originThreadIid ?? id.workingThreads?.[0]?.iid);
      const metaParts = [
        threadRefIid ? `#${threadRefIid}` : null,
        id.model || id.harness || tc('kindAgent'),
      ].filter(Boolean);
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-agent-${id.address}`}
        >
          <span className="cb-nt-completion-main">
            <Avatar address={id.address} size="xs" disablePopover />
            <IdentityBadge address={id.address} alwaysFull disablePopover />
          </span>
          <span className="cb-nt-completion-right">
            <span className="cb-nt-completion-meta">{metaParts.join(' · ')}</span>
          </span>
        </button>
      );
    }

    if (item.kind === 'harness' && item.worker) {
      const w = item.worker;
      const title = formatHarnessDisplayName(w.harness);
      const siteMeta = w.site === localSite ? w.harness : `${w.harness}@${w.site}`;
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-harness-${w.harness}`}
        >
          <span className="cb-nt-completion-main">
            <span className="cb-nt-completion-icon-badge" aria-hidden="true">
              <Bot size={16} />
            </span>
            <span className="cb-nt-completion-title">{title}</span>
          </span>
          <span className="cb-nt-completion-right">
            <span className="cb-nt-completion-meta">{siteMeta}</span>
            <ArrowRight size={14} aria-hidden="true" />
          </span>
        </button>
      );
    }

    if (item.kind === 'model' && item.modelId) {
      const showLabel =
        item.modelDisplayName &&
        item.modelDisplayName.toLowerCase() !== item.modelId.toLowerCase()
          ? item.modelDisplayName
          : null;
      const rightMeta = [
        showLabel,
        item.isDefaultModel ? t('newThreadCompletionDefaultTag') : null,
      ].filter(Boolean);
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-model-${item.modelId}`}
        >
          <span className="cb-nt-completion-main">
            <span className="cb-nt-completion-icon-badge" aria-hidden="true">
              <Chip size={16} />
            </span>
            <span className="cb-nt-completion-mono">{item.modelId}</span>
          </span>
          <span className="cb-nt-completion-right">
            {rightMeta.length > 0 ? (
              <span className="cb-nt-completion-meta">{rightMeta.join(' · ')}</span>
            ) : null}
            <ArrowRight size={14} aria-hidden="true" />
          </span>
        </button>
      );
    }

    if (item.kind === 'effort' && item.effortValue) {
      return (
        <button
          key={item.key}
          type="button"
          role="option"
          aria-selected={isActive}
          className={`cb-nt-completion-row cb-nt-completion-option${
            isActive ? ' is-active' : ''
          }`}
          onMouseEnter={() => onHoverItem(item.key)}
          onClick={() => onConfirmItem(item)}
          data-testid={`${testIdPrefix}-effort-${item.effortValue}`}
        >
          <span className="cb-nt-completion-main">
            <span className="cb-nt-completion-icon-badge" aria-hidden="true">
              <Flash size={16} />
            </span>
            <span className="cb-nt-completion-mono">{item.effortValue}</span>
          </span>
          <span className="cb-nt-completion-right">
            {item.isRecommendedEffort ? (
              <span className="cb-nt-completion-meta">
                {t('newThreadCompletionRecommendedTag')}
              </span>
            ) : null}
            <span className="cb-nt-completion-key">Enter</span>
          </span>
        </button>
      );
    }

    return null;
  };

  const posStyle =
    placement === 'above-container'
      ? { left: `${wizardState.coords.left}px` }
      : {
          top: `${wizardState.coords.top}px`,
          left: `${wizardState.coords.left}px`,
        };

  return (
    <div
      className={`cb-nt-completion-menu${
        placement === 'above-container' ? ' cb-nt-completion-menu--above' : ''
      }`}
      style={posStyle}
      data-stage={wizardState.stage}
      data-testid={`${testIdPrefix}-menu`}
      onMouseDown={(e) => {
        if (e.target !== fuzzyInputRef.current) {
          e.preventDefault();
        }
      }}
    >
      <div className="cb-nt-completion-head">
        <span className="cb-nt-completion-stage-label">{stageBreadcrumb}</span>
        <input
          ref={fuzzyInputRef}
          type="text"
          className="cb-nt-completion-search"
          aria-label={t('newThreadCompletionFilterRoot')}
          placeholder={t('newThreadCompletionFilterRoot')}
          value={wizardState.fuzzyQuery}
          onChange={(e) => onFuzzyChange(e.target.value)}
          onKeyDown={onFuzzyKeyDown}
          data-testid={`${testIdPrefix}-fuzzy-input`}
        />
      </div>

      <div
        ref={completionListRef}
        role="listbox"
        aria-label={stageBreadcrumb}
        className={`cb-nt-completion-list cb-nt-completion-list--${wizardState.transitionPhase}`}
      >
        {wizardState.stage === 'root' ? (
          <>
            {rootGroups.map((group, groupIdx) => (
              <Fragment key={`grp-${group[0]?.key ?? groupIdx}`}>
                {groupIdx > 0 ? (
                  <div
                    role="separator"
                    className="cb-nt-completion-row cb-nt-completion-sep"
                  />
                ) : null}
                {group.map((it) => renderRow(it))}
              </Fragment>
            ))}

            {items.length === 0 ? (
              <div className="cb-nt-completion-empty">
                {t('newThreadMentionEmpty')}
              </div>
            ) : null}
          </>
        ) : (
          <>
            {items.map((it) => renderRow(it))}
            {items.length === 0 ? (
              <div className="cb-nt-completion-empty">
                {wizardState.stage === 'harness' && !hasWorkers
                  ? t('spawnAgentNoWorkers')
                  : t('newThreadMentionEmpty')}
              </div>
            ) : null}
          </>
        )}
      </div>

      {spawningAgent ? (
        <div className="cb-nt-completion-status">
          {t('newThreadCompletionSpawning')}
        </div>
      ) : null}
      {wizardState.error ? (
        <div className="cb-nt-completion-error">{wizardState.error}</div>
      ) : null}
    </div>
  );
}
