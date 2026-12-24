import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type RefObject,
} from 'react';
import { Button, Tag } from '@carbon/react';
import {
  ArrowLeft,
  ArrowRight,
  Checkmark,
  Locked,
  Settings,
} from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import { bestFuzzyScore } from '../features/modals/newThreadIsland';
import { useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { formatSecretMagicPlaceholder } from '../lib/secretLeaseTokens';
import type { UserSecret } from '../types/models';
import {
  measureTextareaCaretCoords,
  type CompletionAnchorCoords,
  type CompletionPlacement,
  type CompletionTransitionPhase,
} from './MentionCompletionWizard';
import './mentionCompletionWizard.scss';

export type SlashWizardStage = 'command' | 'secrets' | 'lease';

interface SlashWizardState {
  anchorStart: number;
  anchorEnd: number;
  coords: CompletionAnchorCoords;
  stage: SlashWizardStage;
  fuzzyQuery: string;
  activeKey: string;
  selectedSecretIds: string[];
  ttl: string;
  maxUses: string;
  transitionPhase: CompletionTransitionPhase;
  error: string | null;
}

interface SlashSelectableItem {
  key: string;
  kind: 'insert-secret' | 'secret' | 'open-settings';
  secret?: UserSecret;
}

const TTL_PRESETS = ['15m', '1h', '1d', '1w'] as const;
const COUNT_PRESETS = ['1', '3', '5', '10'] as const;
const ENTER_SETTLE_MS = 240;
const EXIT_STAGE_MS = 120;

export interface UseSlashCommandWizardOptions {
  text: string;
  onChangeText: (nextValue: string) => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  anchorContainerRef?: RefObject<HTMLElement | null>;
  placement: CompletionPlacement;
  active?: boolean;
  paused?: boolean;
  onBeforeOpen?: () => void;
  onCaretRestored?: () => void;
  /** Optional callback invoked before navigating to User Settings (e.g. closing NewThreadModal). */
  onNavigateSettings?: () => void;
}

export interface SlashCommandWizardController {
  isOpen: boolean;
  mintingLease: boolean;
  closeReset: () => void;
  toggleAtCursor: () => void;
  interceptTextareaChange: (rawValue: string, rawCursor: number) => boolean;
  handleTextareaKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => boolean;
  menuProps: SlashCommandMenuProps;
}

export interface SlashCommandMenuProps {
  wizardState: SlashWizardState | null;
  placement: CompletionPlacement;
  mintingLease: boolean;
  items: SlashSelectableItem[];
  resolvedActiveKey: string;
  selectedSecrets: UserSecret[];
  fuzzyInputRef: RefObject<HTMLInputElement | null>;
  ttlInputRef: RefObject<HTMLInputElement | null>;
  onFuzzyChange: (val: string) => void;
  onFuzzyKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => void;
  onHoverItem: (key: string) => void;
  onClickItem: (item: SlashSelectableItem) => void;
  onAdvanceToLease: () => void;
  onStepBack: () => void;
  onChangeTtl: (ttl: string) => void;
  onChangeMaxUses: (maxUses: string) => void;
  onLeaseKeyDown: (e: ReactKeyboardEvent<HTMLElement>) => void;
  onConfirmLease: () => void;
  testIdPrefix?: string;
}

export function useSlashCommandWizard({
  text,
  onChangeText,
  textareaRef,
  anchorContainerRef,
  placement,
  active = true,
  paused = false,
  onBeforeOpen,
  onCaretRestored,
  onNavigateSettings,
}: UseSlashCommandWizardOptions): SlashCommandWizardController {
  const t = useSliceT(SHELL_MESSAGES);
  const { secrets, mintSecretLeases, openUserSettings } = useStudio();

  const [wizard, setWizard] = useState<SlashWizardState | null>(null);
  const [mintingLease, setMintingLease] = useState(false);

  const fuzzyInputRef = useRef<HTMLInputElement | null>(null);
  const ttlInputRef = useRef<HTMLInputElement | null>(null);
  const transitionTimerRef = useRef<number | null>(null);
  const settleTimerRef = useRef<number | null>(null);
  const pendingCaretRef = useRef<number | null>(null);

  const clearTimers = useCallback(() => {
    if (transitionTimerRef.current !== null && typeof window !== 'undefined') {
      window.clearTimeout(transitionTimerRef.current);
      transitionTimerRef.current = null;
    }
    if (settleTimerRef.current !== null && typeof window !== 'undefined') {
      window.clearTimeout(settleTimerRef.current);
      settleTimerRef.current = null;
    }
  }, []);

  useEffect(() => () => clearTimers(), [clearTimers]);

  const closeReset = useCallback(() => {
    clearTimers();
    setWizard(null);
    setMintingLease(false);
    pendingCaretRef.current = null;
  }, [clearTimers]);

  useEffect(() => {
    if (!active) closeReset();
  }, [active, closeReset]);

  // Focus the active popup input (fuzzy search in stages 1-2, TTL input in stage 3).
  useLayoutEffect(() => {
    if (!active || !wizard || paused) return;
    const targetInput =
      wizard.stage === 'lease' ? ttlInputRef.current : fuzzyInputRef.current;
    if (
      targetInput &&
      typeof document !== 'undefined' &&
      document.activeElement !== targetInput &&
      !targetInput.closest('.cb-slash-lease-form')?.contains(document.activeElement)
    ) {
      try {
        targetInput.focus({ preventScroll: true });
      } catch {
        targetInput.focus();
      }
    }
  }, [active, paused, wizard]);

  // Restore caret to textarea right after closing the popup and committing text.
  useLayoutEffect(() => {
    if (
      !active ||
      wizard !== null ||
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
          try {
            el.focus({ preventScroll: true });
          } catch {
            el.focus();
          }
          el.setSelectionRange(clamped, clamped);
          onCaretRestored?.();
        }
      });
      return () => window.cancelAnimationFrame(rafId);
    }
    return undefined;
  }, [active, onCaretRestored, paused, text, textareaRef, wizard]);

  useEffect(() => {
    if (!wizard || wizard.transitionPhase !== 'entering') return undefined;
    if (typeof window === 'undefined') return undefined;
    if (settleTimerRef.current !== null) {
      window.clearTimeout(settleTimerRef.current);
    }
    settleTimerRef.current = window.setTimeout(() => {
      settleTimerRef.current = null;
      setWizard((prev) =>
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
  }, [wizard]);

  const items = useMemo<SlashSelectableItem[]>(() => {
    if (!wizard) return [];
    const q = wizard.fuzzyQuery.trim();

    if (wizard.stage === 'command') {
      const score = bestFuzzyScore(q, [
        'insert secret',
        'secret',
        'credential',
        'token',
        'lease',
        t('slashCmdInsertSecretTitle'),
        '插入密钥',
        '凭据',
        '令牌',
      ]);
      if (q && score === null) return [];
      return [{ key: 'cmd:insert-secret', kind: 'insert-secret' }];
    }

    if (wizard.stage === 'secrets') {
      if (secrets.length === 0) {
        return [{ key: 'action:open-settings', kind: 'open-settings' }];
      }
      const scored = secrets
        .map((sec) => ({
          sec,
          score: bestFuzzyScore(q, [sec.name, `$${sec.name}`, sec.description]),
        }))
        .filter((e): e is { sec: UserSecret; score: number } => e.score !== null)
        .sort((a, b) => b.score - a.score || a.sec.name.localeCompare(b.sec.name));
      return scored.map(({ sec }) => ({
        key: `secret:${sec.id}`,
        kind: 'secret',
        secret: sec,
      }));
    }

    return [];
  }, [secrets, t, wizard]);

  const resolvedActiveKey = useMemo(() => {
    if (!wizard || items.length === 0) return '';
    if (wizard.activeKey && items.some((it) => it.key === wizard.activeKey)) {
      return wizard.activeKey;
    }
    return items[0]!.key;
  }, [items, wizard]);

  const selectedSecrets = useMemo(() => {
    if (!wizard) return [];
    const byId = new Map(secrets.map((s) => [s.id, s]));
    return wizard.selectedSecretIds
      .map((id) => byId.get(id))
      .filter((s): s is UserSecret => Boolean(s));
  }, [secrets, wizard]);

  const replaceTriggerAndClose = useCallback(
    (replacement: string) => {
      if (!wizard) return;
      const start = Math.max(0, Math.min(wizard.anchorStart, text.length));
      const end = Math.max(start, Math.min(wizard.anchorEnd, text.length));
      const nextText = `${text.slice(0, start)}${replacement}${text.slice(end)}`;
      const nextCaret = start + replacement.length;
      clearTimers();
      pendingCaretRef.current = nextCaret;
      setWizard(null);
      setMintingLease(false);
      onChangeText(nextText);
    },
    [clearTimers, onChangeText, text, wizard],
  );

  const dismissKeepSlash = useCallback(
    (trailingSpace = false) => {
      if (!wizard) return;
      const extra =
        wizard.stage === 'command'
          ? `${wizard.fuzzyQuery}${trailingSpace ? ' ' : ''}`
          : '';
      replaceTriggerAndClose(`/${extra}`);
    },
    [replaceTriggerAndClose, wizard],
  );

  const deleteTriggerSlashAndClose = useCallback(() => {
    replaceTriggerAndClose('');
  }, [replaceTriggerAndClose]);

  const transitionStage = useCallback(
    (nextStage: SlashWizardStage, patch?: Partial<SlashWizardState>) => {
      clearTimers();
      setWizard((prev) =>
        prev ? { ...prev, transitionPhase: 'exiting', error: null } : null,
      );
      if (typeof window === 'undefined') {
        setWizard((prev) =>
          prev
            ? {
                ...prev,
                ...patch,
                stage: nextStage,
                fuzzyQuery: '',
                activeKey: '',
                transitionPhase: 'entering',
                error: null,
              }
            : null,
        );
        return;
      }
      transitionTimerRef.current = window.setTimeout(() => {
        transitionTimerRef.current = null;
        setWizard((prev) =>
          prev
            ? {
                ...prev,
                ...patch,
                stage: nextStage,
                fuzzyQuery: '',
                activeKey: '',
                transitionPhase: 'entering',
                error: null,
              }
            : null,
        );
      }, EXIT_STAGE_MS);
    },
    [clearTimers],
  );

  const toggleSecretSelection = useCallback((secret: UserSecret) => {
    if (secret.needsUpdate) return;
    setWizard((prev) => {
      if (!prev) return null;
      const exists = prev.selectedSecretIds.includes(secret.id);
      const nextIds = exists
        ? prev.selectedSecretIds.filter((id) => id !== secret.id)
        : [...prev.selectedSecretIds, secret.id];
      return {
        ...prev,
        selectedSecretIds: nextIds,
        activeKey: `secret:${secret.id}`,
        error: null,
      };
    });
  }, []);

  const advanceToLease = useCallback(() => {
    if (!wizard || wizard.stage !== 'secrets') return;
    let nextSelected = wizard.selectedSecretIds;
    if (nextSelected.length === 0) {
      const activeItem = items.find((it) => it.key === resolvedActiveKey);
      if (activeItem?.kind === 'open-settings') {
        deleteTriggerSlashAndClose();
        onNavigateSettings?.();
        openUserSettings('secrets');
        return;
      }
      if (activeItem?.secret && !activeItem.secret.needsUpdate) {
        nextSelected = [activeItem.secret.id];
      }
    }
    if (nextSelected.length === 0) {
      setWizard((prev) =>
        prev ? { ...prev, error: t('slashSecretSelectAtLeastOne') } : null,
      );
      return;
    }
    transitionStage('lease', { selectedSecretIds: nextSelected });
  }, [
    deleteTriggerSlashAndClose,
    items,
    onNavigateSettings,
    openUserSettings,
    resolvedActiveKey,
    t,
    transitionStage,
    wizard,
  ]);

  const handleClickItem = useCallback(
    (item: SlashSelectableItem) => {
      if (!wizard || wizard.transitionPhase === 'exiting' || mintingLease) return;
      if (item.kind === 'insert-secret') {
        transitionStage('secrets');
        return;
      }
      if (item.kind === 'open-settings') {
        deleteTriggerSlashAndClose();
        onNavigateSettings?.();
        openUserSettings('secrets');
        return;
      }
      if (item.kind === 'secret' && item.secret) {
        toggleSecretSelection(item.secret);
      }
    },
    [
      deleteTriggerSlashAndClose,
      mintingLease,
      onNavigateSettings,
      openUserSettings,
      toggleSecretSelection,
      transitionStage,
      wizard,
    ],
  );

  const stepBack = useCallback(() => {
    if (!wizard || mintingLease) return;
    if (wizard.stage === 'command') {
      deleteTriggerSlashAndClose();
      return;
    }
    if (wizard.stage === 'secrets') {
      transitionStage('command', { selectedSecretIds: [] });
      return;
    }
    transitionStage('secrets');
  }, [deleteTriggerSlashAndClose, mintingLease, transitionStage, wizard]);

  const confirmLease = useCallback(async () => {
    if (!wizard || wizard.stage !== 'lease' || mintingLease) return;
    const ttlTrimmed = wizard.ttl.trim();
    const parsedMaxUses = Number.parseInt(wizard.maxUses.trim(), 10);
    if (!ttlTrimmed) {
      setWizard((prev) =>
        prev ? { ...prev, error: t('slashSecretInvalidTtl') } : null,
      );
      return;
    }
    if (!Number.isInteger(parsedMaxUses) || parsedMaxUses < 1) {
      setWizard((prev) =>
        prev ? { ...prev, error: t('slashSecretInvalidCount') } : null,
      );
      return;
    }

    setMintingLease(true);
    setWizard((prev) => (prev ? { ...prev, error: null } : null));
    const res = await mintSecretLeases({
      secretIds: wizard.selectedSecretIds,
      ttl: ttlTrimmed,
      maxUses: parsedMaxUses,
    });
    setMintingLease(false);

    if (res.error || !res.leases || res.leases.length === 0) {
      setWizard((prev) =>
        prev
          ? { ...prev, error: res.error ?? t('slashSecretMintFailed') }
          : null,
      );
      return;
    }

    const magicTokens = res.leases
      .map((l) => formatSecretMagicPlaceholder(l.secretName))
      .join(' ');
    replaceTriggerAndClose(`${magicTokens} `);
  }, [mintSecretLeases, mintingLease, replaceTriggerAndClose, t, wizard]);

  const cycleActive = useCallback(
    (delta: number) => {
      if (!wizard || items.length === 0 || wizard.transitionPhase === 'exiting') {
        return;
      }
      const curIdx = items.findIndex((it) => it.key === resolvedActiveKey);
      const baseIdx = curIdx === -1 ? 0 : curIdx;
      const nextIdx = (baseIdx + delta + items.length) % items.length;
      const nextKey = items[nextIdx]?.key;
      if (!nextKey) return;
      setWizard((prev) => (prev ? { ...prev, activeKey: nextKey } : null));
    },
    [items, resolvedActiveKey, wizard],
  );

  const handleFuzzyKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLElement>): boolean => {
      if (!wizard) return false;
      if (e.nativeEvent.isComposing) return true;

      if (e.key === 'Tab') {
        e.preventDefault();
        cycleActive(e.shiftKey ? -1 : 1);
        return true;
      }
      if (e.key === 'ArrowDown') {
        e.preventDefault();
        cycleActive(1);
        return true;
      }
      if (e.key === 'ArrowUp') {
        e.preventDefault();
        cycleActive(-1);
        return true;
      }
      if (e.key === ' ' && wizard.stage === 'secrets') {
        const activeItem = items.find((it) => it.key === resolvedActiveKey);
        if (activeItem?.secret) {
          e.preventDefault();
          toggleSecretSelection(activeItem.secret);
          return true;
        }
      }
      if (e.key === ' ' && wizard.stage === 'command' && items.length === 0) {
        // User typed e.g. `/btw` followed by Space -> commit `/btw ` directly into textarea!
        e.preventDefault();
        dismissKeepSlash(true);
        return true;
      }
      if (e.key === 'Enter' && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
        e.preventDefault();
        if (wizard.stage === 'command') {
          const activeItem = items.find((it) => it.key === resolvedActiveKey);
          if (activeItem) {
            handleClickItem(activeItem);
          } else {
            dismissKeepSlash(false);
          }
          return true;
        }
        if (wizard.stage === 'secrets') {
          advanceToLease();
          return true;
        }
      }
      if (e.key === 'Backspace' && wizard.fuzzyQuery.length === 0) {
        e.preventDefault();
        stepBack();
        return true;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        if (wizard.stage === 'command') {
          dismissKeepSlash(false);
        } else {
          deleteTriggerSlashAndClose();
        }
        return true;
      }
      return false;
    },
    [
      advanceToLease,
      cycleActive,
      deleteTriggerSlashAndClose,
      dismissKeepSlash,
      handleClickItem,
      items,
      resolvedActiveKey,
      stepBack,
      toggleSecretSelection,
      wizard,
    ],
  );

  const handleLeaseKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLElement>) => {
      if (!wizard || wizard.stage !== 'lease') return;
      if (e.nativeEvent.isComposing) return;
      if (e.key === 'Enter' && !e.shiftKey) {
        e.preventDefault();
        e.stopPropagation();
        void confirmLease();
        return;
      }
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        deleteTriggerSlashAndClose();
      }
    },
    [confirmLease, deleteTriggerSlashAndClose, wizard],
  );

  const interceptTextareaChange = useCallback(
    (rawVal: string, rawCursor: number): boolean => {
      if (wizard) {
        if (wizard.stage !== 'lease' && rawVal.length > text.length) {
          const added = rawVal.slice(
            Math.max(0, rawCursor - (rawVal.length - text.length)),
            rawCursor,
          );
          setWizard((prev) =>
            prev ? { ...prev, fuzzyQuery: prev.fuzzyQuery + added } : null,
          );
        }
        return true;
      }

      const justTypedSlash =
        rawVal.length > text.length &&
        rawCursor > 0 &&
        rawVal[rawCursor - 1] === '/' &&
        (rawCursor === 1 || /\s/.test(rawVal[rawCursor - 2] ?? ''));

      if (justTypedSlash) {
        onBeforeOpen?.();
        onChangeText(rawVal);
        const anchorStart = rawCursor - 1;
        const coords = measureTextareaCaretCoords(
          textareaRef.current,
          anchorContainerRef?.current ?? null,
          anchorStart,
          placement,
        );
        setWizard({
          anchorStart,
          anchorEnd: rawCursor,
          coords,
          stage: 'command',
          fuzzyQuery: '',
          activeKey: '',
          selectedSecretIds: [],
          ttl: '1h',
          maxUses: '1',
          transitionPhase: 'entering',
          error: null,
        });
        return true;
      }

      return false;
    },
    [
      anchorContainerRef,
      onBeforeOpen,
      onChangeText,
      placement,
      text.length,
      textareaRef,
      wizard,
    ],
  );

  const toggleAtCursor = useCallback(() => {
    if (wizard) {
      deleteTriggerSlashAndClose();
      return;
    }
    onBeforeOpen?.();
    const el = textareaRef.current;
    const base = el?.value ?? text;
    const cursor = el?.selectionStart ?? base.length;
    const end = el?.selectionEnd ?? cursor;
    const needsSpace = cursor > 0 && !/\s/.test(base[cursor - 1] ?? '');
    const prefix = needsSpace ? ' /' : '/';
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
    setWizard({
      anchorStart,
      anchorEnd,
      coords,
      stage: 'secrets',
      fuzzyQuery: '',
      activeKey: '',
      selectedSecretIds: [],
      ttl: '1h',
      maxUses: '1',
      transitionPhase: 'entering',
      error: null,
    });
  }, [
    anchorContainerRef,
    deleteTriggerSlashAndClose,
    onBeforeOpen,
    onChangeText,
    placement,
    text,
    textareaRef,
    wizard,
  ]);

  const handleTextareaKeyDown = useCallback(
    (e: ReactKeyboardEvent<HTMLElement>): boolean => {
      if (!wizard) return false;
      if (wizard.stage === 'lease') {
        handleLeaseKeyDown(e);
        return true;
      }
      return handleFuzzyKeyDown(e);
    },
    [handleFuzzyKeyDown, handleLeaseKeyDown, wizard],
  );

  return {
    isOpen: wizard !== null,
    mintingLease,
    closeReset,
    toggleAtCursor,
    interceptTextareaChange,
    handleTextareaKeyDown,
    menuProps: {
      wizardState: wizard,
      placement,
      mintingLease,
      items,
      resolvedActiveKey,
      selectedSecrets,
      fuzzyInputRef,
      ttlInputRef,
      onFuzzyChange: (val: string) => {
        setWizard((prev) =>
          prev ? { ...prev, fuzzyQuery: val, activeKey: '' } : null,
        );
      },
      onFuzzyKeyDown: (e) => {
        handleFuzzyKeyDown(e);
      },
      onHoverItem: (key: string) => {
        setWizard((prev) => (prev ? { ...prev, activeKey: key } : null));
      },
      onClickItem: handleClickItem,
      onAdvanceToLease: advanceToLease,
      onStepBack: stepBack,
      onChangeTtl: (ttl: string) => {
        setWizard((prev) => (prev ? { ...prev, ttl, error: null } : null));
      },
      onChangeMaxUses: (maxUses: string) => {
        setWizard((prev) => (prev ? { ...prev, maxUses, error: null } : null));
      },
      onLeaseKeyDown: handleLeaseKeyDown,
      onConfirmLease: () => {
        void confirmLease();
      },
    },
  };
}

export function SlashCommandMenu({
  wizardState,
  placement,
  mintingLease,
  items,
  resolvedActiveKey,
  selectedSecrets,
  fuzzyInputRef,
  ttlInputRef,
  onFuzzyChange,
  onFuzzyKeyDown,
  onHoverItem,
  onClickItem,
  onAdvanceToLease,
  onStepBack,
  onChangeTtl,
  onChangeMaxUses,
  onLeaseKeyDown,
  onConfirmLease,
  testIdPrefix = 'slash-completion',
}: SlashCommandMenuProps) {
  const t = useSliceT(SHELL_MESSAGES);
  if (!wizardState) return null;

  const isAbove = placement === 'above-container';
  const menuClass = [
    'cb-nt-completion-menu',
    'cb-slash-completion-menu',
    isAbove ? 'cb-nt-completion-menu--above' : '',
  ]
    .filter(Boolean)
    .join(' ');

  const listClass = [
    'cb-nt-completion-list',
    wizardState.transitionPhase === 'entering'
      ? 'cb-nt-completion-list--entering'
      : '',
    wizardState.transitionPhase === 'exiting'
      ? 'cb-nt-completion-list--exiting'
      : '',
  ]
    .filter(Boolean)
    .join(' ');

  const positionStyle = isAbove
    ? { left: `${wizardState.coords.left}px` }
    : {
        top: `${wizardState.coords.top}px`,
        left: `${wizardState.coords.left}px`,
      };

  const stageLabel =
    wizardState.stage === 'command'
      ? '/'
      : wizardState.stage === 'secrets'
        ? t('slashStageSelectSecrets')
        : t('slashStageConfigureLease');

  return (
    <div
      className={menuClass}
      style={positionStyle}
      role="dialog"
      aria-label={stageLabel}
      data-testid={`${testIdPrefix}-menu`}
      data-stage={wizardState.stage}
    >
      <div className="cb-nt-completion-head">
        {wizardState.stage !== 'command' && (
          <button
            type="button"
            className="cb-slash-back-btn"
            aria-label={t('slashBackAria')}
            onClick={onStepBack}
          >
            <ArrowLeft size={14} aria-hidden="true" />
          </button>
        )}
        <span className="cb-nt-completion-stage-label">{stageLabel}</span>
        {wizardState.stage !== 'lease' && (
          <input
            ref={fuzzyInputRef}
            type="text"
            className="cb-nt-completion-search"
            aria-label={t('newThreadCompletionFilterRoot')}
            placeholder={
              wizardState.stage === 'command'
                ? t('slashFilterCommandsPlaceholder')
                : t('slashFilterSecretsPlaceholder')
            }
            value={wizardState.fuzzyQuery}
            onChange={(e) => onFuzzyChange(e.target.value)}
            onKeyDown={onFuzzyKeyDown}
            data-testid={`${testIdPrefix}-search`}
          />
        )}
      </div>

      {wizardState.stage !== 'lease' ? (
        <>
          <div className={listClass} role="listbox">
            {items.length === 0 ? (
              <div className="cb-nt-completion-empty">
                {t('slashNoMatchingCommand')}
              </div>
            ) : (
              items.map((item) => {
                const isActive = item.key === resolvedActiveKey;

                if (item.kind === 'insert-secret') {
                  return (
                    <div key={item.key} className="cb-nt-completion-row">
                      <button
                        type="button"
                        role="option"
                        aria-selected={isActive}
                        className={`cb-nt-completion-option${
                          isActive ? ' is-active' : ''
                        }`}
                        onMouseEnter={() => onHoverItem(item.key)}
                        onClick={() => onClickItem(item)}
                        data-testid={`${testIdPrefix}-opt-insert-secret`}
                      >
                        <span className="cb-nt-completion-main">
                          <span className="cb-nt-completion-icon-badge">
                            <Locked size={16} aria-hidden="true" />
                          </span>
                          <span className="cb-nt-completion-text-col">
                            <span className="cb-nt-completion-title">
                              {t('slashCmdInsertSecretTitle')}
                            </span>
                            <span className="cb-nt-completion-sub">
                              {t('slashCmdInsertSecretSub')}
                            </span>
                          </span>
                        </span>
                        <span className="cb-nt-completion-right">
                          <ArrowRight size={14} aria-hidden="true" />
                        </span>
                      </button>
                    </div>
                  );
                }

                if (item.kind === 'open-settings') {
                  return (
                    <div key={item.key} className="cb-nt-completion-row">
                      <button
                        type="button"
                        role="option"
                        aria-selected={isActive}
                        className={`cb-nt-completion-option${
                          isActive ? ' is-active' : ''
                        }`}
                        onMouseEnter={() => onHoverItem(item.key)}
                        onClick={() => onClickItem(item)}
                        data-testid={`${testIdPrefix}-opt-open-settings`}
                      >
                        <span className="cb-nt-completion-main">
                          <span className="cb-nt-completion-icon-badge">
                            <Settings size={16} aria-hidden="true" />
                          </span>
                          <span className="cb-nt-completion-text-col">
                            <span className="cb-nt-completion-title">
                              {t('slashNoSecretsConfigureTitle')}
                            </span>
                            <span className="cb-nt-completion-sub">
                              {t('slashNoSecretsConfigureSub')}
                            </span>
                          </span>
                        </span>
                        <span className="cb-nt-completion-right">
                          <ArrowRight size={14} aria-hidden="true" />
                        </span>
                      </button>
                    </div>
                  );
                }

                const sec = item.secret!;
                const isSelected = wizardState.selectedSecretIds.includes(sec.id);

                return (
                  <div key={item.key} className="cb-nt-completion-row">
                    <button
                      type="button"
                      role="option"
                      aria-selected={isSelected}
                      disabled={sec.needsUpdate}
                      className={`cb-nt-completion-option${
                        isActive ? ' is-active' : ''
                      }${isSelected ? ' is-checked' : ''}`}
                      onMouseEnter={() => onHoverItem(item.key)}
                      onClick={() => onClickItem(item)}
                      data-testid={`${testIdPrefix}-secret-${sec.name}`}
                    >
                      <span className="cb-nt-completion-main">
                        <span
                          className={`cb-slash-check-box${
                            isSelected ? ' is-checked' : ''
                          }`}
                          aria-hidden="true"
                        >
                          {isSelected && <Checkmark size={12} />}
                        </span>
                        <span className="cb-nt-completion-text-col">
                          <span className="cb-nt-completion-mono">
                            ${sec.name}
                          </span>
                          {sec.description && (
                            <span className="cb-nt-completion-sub">
                              {sec.description}
                            </span>
                          )}
                        </span>
                      </span>
                      <span className="cb-nt-completion-right">
                        {sec.needsUpdate ? (
                          <Tag type="red" size="sm">
                            {t('settingsSecretsNeedsUpdateTag')}
                          </Tag>
                        ) : (
                          <Locked size={14} aria-hidden="true" />
                        )}
                      </span>
                    </button>
                  </div>
                );
              })
            )}
          </div>

          {wizardState.stage === 'secrets' &&
            items.some((it) => it.kind === 'secret') && (
              <div className="cb-slash-footer">
                <span className="cb-nt-completion-meta">
                  {t('slashMultiSelectHint')}
                </span>
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={ArrowRight}
                  onClick={onAdvanceToLease}
                  data-testid={`${testIdPrefix}-next-btn`}
                >
                  {wizardState.selectedSecretIds.length > 0
                    ? t('slashContinueCountBtn', {
                        count: wizardState.selectedSecretIds.length,
                      })
                    : t('slashContinueBtn')}
                </Button>
              </div>
            )}
        </>
      ) : (
        <div
          className="cb-slash-lease-form"
          onKeyDown={onLeaseKeyDown}
          data-testid={`${testIdPrefix}-lease-form`}
        >
          <div className="cb-slash-selected-chips">
            {selectedSecrets.map((sec) => (
              <Tag key={sec.id} type="teal" size="sm">
                🔒${sec.name}
              </Tag>
            ))}
          </div>

          <div className="cb-slash-field">
            <label
              htmlFor={`${testIdPrefix}-ttl-input`}
              className="cb-slash-field-label"
            >
              {t('slashLeaseTtlLabel')}
            </label>
            <div className="cb-slash-presets">
              {TTL_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  className={`cb-slash-preset-chip${
                    wizardState.ttl.trim() === preset ? ' is-selected' : ''
                  }`}
                  onClick={() => onChangeTtl(preset)}
                >
                  {preset}
                </button>
              ))}
            </div>
            <input
              ref={ttlInputRef}
              id={`${testIdPrefix}-ttl-input`}
              type="text"
              className="cb-slash-input"
              placeholder="1mo1w1d1h30m"
              value={wizardState.ttl}
              onChange={(e) => onChangeTtl(e.target.value)}
              data-testid={`${testIdPrefix}-ttl-input`}
            />
            <span className="cb-slash-field-hint">
              {t('slashLeaseTtlHint')}
            </span>
          </div>

          <div className="cb-slash-field">
            <label
              htmlFor={`${testIdPrefix}-count-input`}
              className="cb-slash-field-label"
            >
              {t('slashLeaseCountLabel')}
            </label>
            <div className="cb-slash-presets">
              {COUNT_PRESETS.map((preset) => (
                <button
                  key={preset}
                  type="button"
                  className={`cb-slash-preset-chip${
                    wizardState.maxUses.trim() === preset ? ' is-selected' : ''
                  }`}
                  onClick={() => onChangeMaxUses(preset)}
                >
                  {preset}×
                </button>
              ))}
            </div>
            <input
              id={`${testIdPrefix}-count-input`}
              type="number"
              min={1}
              max={10000}
              step={1}
              className="cb-slash-input"
              value={wizardState.maxUses}
              onChange={(e) => onChangeMaxUses(e.target.value)}
              data-testid={`${testIdPrefix}-count-input`}
            />
          </div>

          <div className="cb-slash-footer">
            <span className="cb-nt-completion-meta">
              {mintingLease
                ? t('slashMintingStatus')
                : t('slashConfirmEnterHint')}
            </span>
            <Button
              kind="primary"
              size="sm"
              renderIcon={Locked}
              disabled={mintingLease}
              onClick={onConfirmLease}
              data-testid={`${testIdPrefix}-confirm-btn`}
            >
              {t('slashConfirmInsertBtn')}
            </Button>
          </div>
        </div>
      )}

      {wizardState.error && (
        <div
          className="cb-nt-completion-error"
          role="alert"
          data-testid={`${testIdPrefix}-error`}
        >
          {wizardState.error}
        </div>
      )}
    </div>
  );
}
