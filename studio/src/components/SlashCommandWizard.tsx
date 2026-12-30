import { memo, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode, type RefObject } from 'react';
import { Button, DismissibleTag } from '@carbon/react';
import { FastTag as Tag } from './FastCarbon';
import { ArrowLeft, ArrowRight, Checkmark, Locked, Settings } from '@carbon/icons-react';
import { useStudioActions, useStudioSelector } from '../api/studioContext';
import { useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { beginDraftSecretMint, grantReference, removeDraftSecretGrant } from '../lib/secretLeaseTokens';
import type { MintedSecretLease, UserSecret } from '../types/models';
import {
  bestPreindexedScore, cycleListKey, filterPreindexed, getPopupPositionStyle,
  handlePopupNavKey, normalizeSearchFields, resolveActiveListKey, useCompletionPopupCore, useIsomorphicLayoutEffect,
  type BasePopupState, type CompletionPlacement, type PreindexedEntry,
} from './completionPopup';
import './mentionCompletionWizard.scss';

export type SlashWizardStage = 'command' | 'secrets' | 'lease';

export function DraftSecretGrants({ threadId, grants }: { threadId: string | null; grants: readonly MintedSecretLease[] }) {
  const t = useSliceT(SHELL_MESSAGES);
  if (!grants.length) return null;
  return (
    <div className="cb-slash-attached-grants" role="group" aria-label={t('slashAttachedGrants')}>
      {grants.map((grant) => {
        const name = grantReference(grant);
        const label = t('slashRemoveGrant', { name });
        return <DismissibleTag key={grant.leaseId} type="teal" size="sm" text={name}
          title={label} dismissTooltipLabel={label} onClose={() => removeDraftSecretGrant(threadId, grant.leaseId)} />;
      })}
    </div>
  );
}

interface SlashWizardState extends BasePopupState {
  stage: SlashWizardStage;
  selectedSecretIds: string[];
  ttl: string;
  maxUses: string;
}

interface SlashSelectableItem {
  key: string;
  kind: 'insert-secret' | 'secret' | 'open-settings';
  secret?: UserSecret;
}

const TTL_PRESETS = ['15m', '1h', '1d', '1w'] as const;
const COUNT_PRESETS = ['1', '3', '5', '10'] as const;
const ENTER_SETTLE_MS = 240, EXIT_STAGE_MS = 120;
const INSERT_SECRET_ITEMS: SlashSelectableItem[] = [{ key: 'cmd:insert-secret', kind: 'insert-secret' }];
const OPEN_SETTINGS_ITEMS: SlashSelectableItem[] = [{ key: 'action:open-settings', kind: 'open-settings' }];

export interface UseSlashCommandWizardOptions {
  threadId: string | null;
  text: string;
  onChangeText: (nextValue: string) => void;
  textareaRef: RefObject<HTMLTextAreaElement | null>;
  anchorContainerRef?: RefObject<HTMLElement | null>;
  placement: CompletionPlacement;
  active?: boolean;
  paused?: boolean;
  onBeforeOpen?: () => void;
  onCaretRestored?: () => void;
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
  threadId, text, onChangeText, textareaRef, anchorContainerRef, placement,
  active = true, paused = false, onBeforeOpen, onCaretRestored, onNavigateSettings,
}: UseSlashCommandWizardOptions): SlashCommandWizardController {
  const t = useSliceT(SHELL_MESSAGES);
  const secrets = useStudioSelector((s) => s.secrets);
  const { mintSecretLeases, openUserSettings } = useStudioActions();

  const [wizard, setWizard] = useState<SlashWizardState | null>(null);
  const [mintingLease, setMintingLease] = useState(false);
  const mintRequest = useRef<symbol | null>(null);
  useIsomorphicLayoutEffect(() => () => { mintRequest.current = null; }, [threadId]);
  const fuzzyInputRef = useRef<HTMLInputElement | null>(null);
  const ttlInputRef = useRef<HTMLInputElement | null>(null);

  const core = useCompletionPopupCore({
    state: wizard, setState: setWizard, active, paused, text, onChangeText,
    textareaRef, anchorContainerRef, placement, enterSettleMs: ENTER_SETTLE_MS,
    focusTargetRef: wizard?.stage === 'lease' ? ttlInputRef : fuzzyInputRef,
    focusGuardSelector: '.cb-slash-lease-form', onBeforeOpen, onCaretRestored,
    onResetExtra: () => { mintRequest.current = null; setMintingLease(false); },
  });

  const commandKeywords = useMemo(
    () => normalizeSearchFields(['insert secret', 'secret', 'credential', 'token', 'lease', t('slashCmdInsertSecretTitle'), '插入密钥', '凭据', '令牌']),
    [t],
  );

  const { indexedSecrets, defaultSecretItems, secretById } = useMemo(() => {
    const sorted = [...secrets].sort((a, b) => a.name.localeCompare(b.name));
    const byId = new Map<string, UserSecret>();
    const entries: PreindexedEntry<SlashSelectableItem>[] = [];
    const defaultItems: SlashSelectableItem[] = [];
    for (const sec of sorted) {
      byId.set(sec.id, sec);
      const item: SlashSelectableItem = { key: `secret:${sec.id}`, kind: 'secret', secret: sec };
      defaultItems.push(item);
      entries.push({ item, fields: normalizeSearchFields([sec.name, `$${sec.name}`, sec.description]) });
    }
    return { indexedSecrets: entries, defaultSecretItems: defaultItems, secretById: byId };
  }, [secrets]);

  const items = useMemo<SlashSelectableItem[]>(() => {
    if (!wizard) return [];
    const q = wizard.fuzzyQuery.trim().toLowerCase();
    if (wizard.stage === 'command') return !q || bestPreindexedScore(q, commandKeywords) !== null ? INSERT_SECRET_ITEMS : [];
    if (wizard.stage === 'secrets') {
      if (indexedSecrets.length === 0) return OPEN_SETTINGS_ITEMS;
      return q ? filterPreindexed(indexedSecrets, q).map((x) => x.item) : defaultSecretItems;
    }
    return [];
  }, [commandKeywords, defaultSecretItems, indexedSecrets, wizard]);

  const resolvedActiveKey = wizard ? resolveActiveListKey(items, wizard.activeKey) : '';
  const selectedSecrets = useMemo(() => {
    if (!wizard) return [];
    const out: UserSecret[] = [];
    for (const id of wizard.selectedSecretIds) { const sec = secretById.get(id); if (sec) out.push(sec); }
    return out;
  }, [secretById, wizard]);

  const replaceTriggerAndClose = (replacement: string) => {
    if (!wizard) return;
    mintRequest.current = null;
    setMintingLease(false);
    core.replaceRangeAndClose(wizard.anchorStart, wizard.anchorEnd, replacement);
  };

  const dismissKeepSlash = (trailingSpace = false) => {
    if (!wizard) return;
    replaceTriggerAndClose(`/${wizard.stage === 'command' ? `${wizard.fuzzyQuery}${trailingSpace ? ' ' : ''}` : ''}`);
  };

  const transitionStage = (nextStage: SlashWizardStage, patch?: Partial<SlashWizardState>) => {
    core.patchState({ transitionPhase: 'exiting', error: null });
    core.scheduleExit(EXIT_STAGE_MS, () => core.patchState({ ...patch, stage: nextStage, fuzzyQuery: '', activeKey: '', transitionPhase: 'entering', error: null }), true);
  };

  const toggleSecretSelection = (secret: UserSecret) => {
    if (secret.needsUpdate) return;
    setWizard((prev) => {
      if (!prev) return null;
      const selectedSecretIds = prev.selectedSecretIds.includes(secret.id)
        ? prev.selectedSecretIds.filter((id) => id !== secret.id)
        : [...prev.selectedSecretIds, secret.id];
      return { ...prev, selectedSecretIds, activeKey: `secret:${secret.id}`, error: null };
    });
  };

  const openSecretsSettings = () => { replaceTriggerAndClose(''); onNavigateSettings?.(); openUserSettings('secrets'); };

  const advanceToLease = () => {
    if (!wizard || wizard.stage !== 'secrets') return;
    let nextSelected = wizard.selectedSecretIds;
    if (nextSelected.length === 0) {
      const activeItem = items.find((it) => it.key === resolvedActiveKey);
      if (activeItem?.kind === 'open-settings') { openSecretsSettings(); return; }
      if (activeItem?.secret && !activeItem.secret.needsUpdate) nextSelected = [activeItem.secret.id];
    }
    if (nextSelected.length === 0) { core.patchState({ error: t('slashSecretSelectAtLeastOne') }); return; }
    transitionStage('lease', { selectedSecretIds: nextSelected });
  };

  const handleClickItem = (item: SlashSelectableItem) => {
    if (!wizard || wizard.transitionPhase === 'exiting' || mintingLease) return;
    if (item.kind === 'insert-secret') transitionStage('secrets');
    else if (item.kind === 'open-settings') openSecretsSettings();
    else if (item.kind === 'secret' && item.secret) toggleSecretSelection(item.secret);
  };

  const stepBack = () => {
    if (!wizard || mintingLease) return;
    if (wizard.stage === 'command') replaceTriggerAndClose('');
    else if (wizard.stage === 'secrets') transitionStage('command', { selectedSecretIds: [] });
    else transitionStage('secrets');
  };

  const confirmLease = async () => {
    if (!wizard || wizard.stage !== 'lease' || mintingLease) return;
    const ttlTrimmed = wizard.ttl.trim();
    const parsedMaxUses = Number(wizard.maxUses.trim());
    if (!ttlTrimmed) { core.patchState({ error: t('slashSecretInvalidTtl') }); return; }
    if (!Number.isInteger(parsedMaxUses) || parsedMaxUses < 1 || parsedMaxUses > 10000) { core.patchState({ error: t('slashSecretInvalidCount') }); return; }
    setMintingLease(true);
    core.patchState({ error: null });
    const request = Symbol();
    mintRequest.current = request;
    const attach = beginDraftSecretMint(threadId);
    const res = await mintSecretLeases({
      scope: 'thread',
      scopeVersion: 1,
      secretIds: wizard.selectedSecretIds,
      ttl: ttlTrimmed,
      maxUses: parsedMaxUses,
      ...(threadId ? { threadId } : {}),
    });
    if (mintRequest.current !== request) return;
    mintRequest.current = null;
    setMintingLease(false);
    if (res.error || !res.leases || !attach(res.leases)) { core.patchState({ error: res.error ?? t('slashSecretMintFailed') }); return; }
    replaceTriggerAndClose('');
  };

  const handleFuzzyKeyDown = (e: ReactKeyboardEvent<HTMLElement>): boolean => {
    if (!wizard) return false;
    return handlePopupNavKey(e, {
      queryEmpty: wizard.fuzzyQuery.length === 0,
      onCycle: (delta) => {
        if (wizard.transitionPhase === 'exiting') return;
        const nextKey = cycleListKey(items, resolvedActiveKey, delta);
        if (nextKey) core.patchState({ activeKey: nextKey });
      },
      onSpace: () => {
        if (wizard.stage === 'secrets') {
          const activeItem = items.find((it) => it.key === resolvedActiveKey);
          if (activeItem?.secret) { toggleSecretSelection(activeItem.secret); return true; }
        }
        if (wizard.stage === 'command' && items.length === 0) { dismissKeepSlash(true); return true; }
        return false;
      },
      onEnter: () => {
        if (wizard.stage === 'command') {
          const activeItem = items.find((it) => it.key === resolvedActiveKey);
          if (activeItem) handleClickItem(activeItem); else dismissKeepSlash(false);
        } else if (wizard.stage === 'secrets') advanceToLease();
      },
      onBackspaceEmpty: stepBack,
      onEscape: () => dismissKeepSlash(),
    });
  };

  const handleLeaseKeyDown = (e: ReactKeyboardEvent<HTMLElement>) => {
    if (!wizard || wizard.stage !== 'lease' || e.nativeEvent.isComposing) return;
    if (e.key === 'Enter' && !e.shiftKey) { e.preventDefault(); e.stopPropagation(); void confirmLease(); }
    else if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); dismissKeepSlash(); }
  };

  const openAtAnchor = (anchorStart: number, anchorEnd: number, stage: SlashWizardStage, el?: HTMLTextAreaElement | null) =>
    setWizard({
      anchorStart, anchorEnd, coords: core.measureAnchor(anchorStart, el), stage,
      fuzzyQuery: '', activeKey: '', selectedSecretIds: [], ttl: '1h', maxUses: '5', transitionPhase: 'entering', error: null,
    });

  return {
    isOpen: wizard !== null, mintingLease, closeReset: core.closeReset,
    toggleAtCursor: () => core.toggleTrigger('/', () => replaceTriggerAndClose(''), (s, e, el) => openAtAnchor(s, e, 'secrets', el)),
    interceptTextareaChange: (rawVal, rawCursor) =>
      core.interceptTrigger(rawVal, rawCursor, '/', (s, e) => openAtAnchor(s, e, 'command'), (added) => {
        if (wizard?.stage !== 'lease') setWizard((prev) => (prev ? { ...prev, fuzzyQuery: prev.fuzzyQuery + added } : null));
      }),
    handleTextareaKeyDown: (e) => {
      if (!wizard) return false;
      if (wizard.stage === 'lease') { handleLeaseKeyDown(e); return true; }
      return handleFuzzyKeyDown(e);
    },
    menuProps: {
      wizardState: wizard, placement, mintingLease, items, resolvedActiveKey, selectedSecrets,
      fuzzyInputRef, ttlInputRef,
      onFuzzyChange: (val) => core.patchState({ fuzzyQuery: val, activeKey: '' }),
      onFuzzyKeyDown: (e) => { handleFuzzyKeyDown(e); },
      onHoverItem: core.onHoverItem, onClickItem: handleClickItem,
      onAdvanceToLease: advanceToLease, onStepBack: stepBack,
      onChangeTtl: (ttl) => core.patchState({ ttl, error: null }),
      onChangeMaxUses: (maxUses) => core.patchState({ maxUses, error: null }),
      onLeaseKeyDown: handleLeaseKeyDown, onConfirmLease: () => { void confirmLease(); },
    },
  };
}

export const SlashCommandMenu = memo(function SlashCommandMenu({
  wizardState, placement, mintingLease, items, resolvedActiveKey, selectedSecrets,
  fuzzyInputRef, ttlInputRef, onFuzzyChange, onFuzzyKeyDown, onHoverItem, onClickItem,
  onAdvanceToLease, onStepBack, onChangeTtl, onChangeMaxUses, onLeaseKeyDown, onConfirmLease,
  testIdPrefix = 'slash-completion',
}: SlashCommandMenuProps) {
  const t = useSliceT(SHELL_MESSAGES);
  if (!wizardState) return null;

  const listClass = `cb-nt-completion-list${
    wizardState.transitionPhase === 'entering' ? ' cb-nt-completion-list--entering'
      : wizardState.transitionPhase === 'exiting' ? ' cb-nt-completion-list--exiting' : ''
  }`;
  const stageLabel = wizardState.stage === 'command' ? '/' : t(wizardState.stage === 'secrets' ? 'slashStageSelectSecrets' : 'slashStageConfigureLease');

  const renderPresetField = (cfg: {
    id: string; label: string; presets: readonly string[]; suffix?: string; value: string;
    onChange: (v: string) => void; input: ReactNode; hint?: string;
  }) => (
    <div className="cb-slash-field">
      <label htmlFor={cfg.id} className="cb-slash-field-label">{cfg.label}</label>
      <div className="cb-slash-presets">
        {cfg.presets.map((p) => (
          <button key={p} type="button" className={`cb-slash-preset-chip${cfg.value.trim() === p ? ' is-selected' : ''}`} onClick={() => cfg.onChange(p)}>
            {p}{cfg.suffix ?? ''}
          </button>
        ))}
      </div>
      {cfg.input}
      {cfg.hint && <span className="cb-slash-field-hint">{cfg.hint}</span>}
    </div>
  );

  return (
    <div
      className={`cb-nt-completion-menu cb-slash-completion-menu${placement === 'above-container' ? ' cb-nt-completion-menu--above' : ''}`}
      style={getPopupPositionStyle(placement, wizardState.coords)}
      role="dialog" aria-label={stageLabel} data-testid={`${testIdPrefix}-menu`} data-stage={wizardState.stage}
    >
      <div className="cb-nt-completion-head">
        {wizardState.stage !== 'command' && (
          <button type="button" className="cb-slash-back-btn" aria-label={t('slashBackAria')} onClick={onStepBack}>
            <ArrowLeft size={14} aria-hidden="true" />
          </button>
        )}
        <span className="cb-nt-completion-stage-label">{stageLabel}</span>
        {wizardState.stage !== 'lease' && (
          <input
            ref={fuzzyInputRef} type="text" className="cb-nt-completion-search"
            aria-label={t('newThreadCompletionFilterRoot')}
            placeholder={t(wizardState.stage === 'command' ? 'slashFilterCommandsPlaceholder' : 'slashFilterSecretsPlaceholder')}
            value={wizardState.fuzzyQuery} onChange={(e) => onFuzzyChange(e.target.value)}
            onKeyDown={onFuzzyKeyDown} data-testid={`${testIdPrefix}-search`}
          />
        )}
      </div>

      {wizardState.stage !== 'lease' ? (
        <>
          <div className={listClass} role="listbox">
            {items.length === 0 ? (
              <div className="cb-nt-completion-empty">{t('slashNoMatchingCommand')}</div>
            ) : (
              items.map((item) => {
                const isActive = item.key === resolvedActiveKey;
                const sec = item.secret;
                const isSelected = sec ? wizardState.selectedSecretIds.includes(sec.id) : false;
                const isInsert = item.kind === 'insert-secret';
                return (
                  <div key={item.key} className="cb-nt-completion-row">
                    <button
                      type="button" role="option" aria-selected={sec ? isSelected : isActive}
                      disabled={sec?.needsUpdate}
                      className={`cb-nt-completion-option${isActive ? ' is-active' : ''}${isSelected ? ' is-checked' : ''}`}
                      onMouseEnter={() => onHoverItem(item.key)} onClick={() => onClickItem(item)}
                      data-testid={sec ? `${testIdPrefix}-secret-${sec.name}` : `${testIdPrefix}-opt-${isInsert ? 'insert-secret' : 'open-settings'}`}
                    >
                      <span className="cb-nt-completion-main">
                        {sec ? (
                          <>
                            <span className={`cb-slash-check-box${isSelected ? ' is-checked' : ''}`} aria-hidden="true">
                              {isSelected && <Checkmark size={12} />}
                            </span>
                            <span className="cb-nt-completion-text-col">
                              <span className="cb-nt-completion-mono">${sec.name}</span>
                              {sec.description && <span className="cb-nt-completion-sub">{sec.description}</span>}
                            </span>
                          </>
                        ) : (
                          <>
                            <span className="cb-nt-completion-icon-badge">
                              {isInsert ? <Locked size={16} aria-hidden="true" /> : <Settings size={16} aria-hidden="true" />}
                            </span>
                            <span className="cb-nt-completion-text-col">
                              <span className="cb-nt-completion-title">{t(isInsert ? 'slashCmdInsertSecretTitle' : 'slashNoSecretsConfigureTitle')}</span>
                              <span className="cb-nt-completion-sub">{t(isInsert ? 'slashCmdInsertSecretSub' : 'slashNoSecretsConfigureSub')}</span>
                            </span>
                          </>
                        )}
                      </span>
                      <span className="cb-nt-completion-right">
                        {sec ? (
                          sec.needsUpdate ? <Tag type="red" size="sm">{t('settingsSecretsNeedsUpdateTag')}</Tag> : <Locked size={14} aria-hidden="true" />
                        ) : (
                          <ArrowRight size={14} aria-hidden="true" />
                        )}
                      </span>
                    </button>
                  </div>
                );
              })
            )}
          </div>
          {wizardState.stage === 'secrets' && items.some((it) => it.kind === 'secret') && (
            <div className="cb-slash-footer">
              <span className="cb-nt-completion-meta">{t('slashMultiSelectHint')}</span>
              <Button kind="primary" size="sm" renderIcon={ArrowRight} onClick={onAdvanceToLease} data-testid={`${testIdPrefix}-next-btn`}>
                {wizardState.selectedSecretIds.length > 0 ? t('slashContinueCountBtn', { count: wizardState.selectedSecretIds.length }) : t('slashContinueBtn')}
              </Button>
            </div>
          )}
        </>
      ) : (
        <div className="cb-slash-lease-form" onKeyDown={onLeaseKeyDown} data-testid={`${testIdPrefix}-lease-form`}>
          <p className="cb-slash-grant-warning" role="alert">{t('slashGrantWarning')}</p>
          <div className="cb-slash-selected-chips">
            {selectedSecrets.map((sec) => <Tag key={sec.id} type="teal" size="sm">🔒${sec.name}</Tag>)}
          </div>
          {renderPresetField({
            id: `${testIdPrefix}-ttl-input`, label: t('slashLeaseTtlLabel'), presets: TTL_PRESETS,
            value: wizardState.ttl, onChange: onChangeTtl, hint: t('slashLeaseTtlHint'),
            input: <input ref={ttlInputRef} id={`${testIdPrefix}-ttl-input`} type="text" className="cb-slash-input" placeholder="1mo1w1d1h30m" value={wizardState.ttl} onChange={(e) => onChangeTtl(e.target.value)} data-testid={`${testIdPrefix}-ttl-input`} />,
          })}
          {renderPresetField({
            id: `${testIdPrefix}-count-input`, label: t('slashLeaseCountLabel'), presets: COUNT_PRESETS, suffix: '×',
            value: wizardState.maxUses, onChange: onChangeMaxUses,
            input: <input id={`${testIdPrefix}-count-input`} type="number" min={1} max={10000} step={1} className="cb-slash-input" value={wizardState.maxUses} onChange={(e) => onChangeMaxUses(e.target.value)} data-testid={`${testIdPrefix}-count-input`} />,
          })}
          <div className="cb-slash-footer">
            <span className="cb-nt-completion-meta">{t(mintingLease ? 'slashMintingStatus' : 'slashConfirmEnterHint')}</span>
            <Button kind="primary" size="sm" renderIcon={Locked} disabled={mintingLease} onClick={onConfirmLease} data-testid={`${testIdPrefix}-confirm-btn`}>
              {t('slashConfirmInsertBtn')}
            </Button>
          </div>
        </div>
      )}
      {wizardState.error && <div className="cb-nt-completion-error" role="alert" data-testid={`${testIdPrefix}-error`}>{wizardState.error}</div>}
    </div>
  );
});
