import { memo, useEffect, useLayoutEffect, useRef, useState, type JSX, type ReactNode } from 'react';
import { Button, InlineLoading, InlineNotification, Layer, Select, SelectItem, TextInput } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from './FastCarbon';
import { Archive, Chat, Checkmark, Close, Copy, Edit, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { sameIdentity } from '../api/studioPermissions';
import { isAgentReadyToMention, parseIdentityAddress } from '../api/wakePlan';
import { countHarnessOverrides, hasCustomInstructions } from '../lib/agentHarness';
import { getHarnessLogo } from '../lib/harnessLogo';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { translateIdentityStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { useI18n, useSliceT } from '../i18n/index';
import { AvatarImage } from './AvatarImage';
import type { IdentityPopoverState } from '../types/models';
import { getSupportedModelsForHarness, getThinkingEffortsForModel } from '../features/modals/newThreadIsland';
import '../features/modals/modals.scss';

type AgentField = 'name' | 'model' | 'reasoningEffort' | 'sandboxMode';
interface AgentEditState {
  field: AgentField;
  value: string;
  displayName: string;
  saving: boolean;
}

function InfoRow({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="cb-identity-popover-row">
      <dt className="cb-identity-popover-key">{label}</dt>
      <dd className="cb-identity-popover-val">{children}</dd>
    </div>
  );
}

const IdentityPopoverBody = memo(function IdentityPopoverBody({
  identityPopover,
}: { identityPopover: NonNullable<IdentityPopoverState> }): JSX.Element | null {
  const actions = useStudioActions();
  const { getIdentity, workerResources, activeThread, centerView, getThreadAccess } = useStudioSelector(
    (s) => ({
      getIdentity: s.getIdentity, workerResources: s.workerResources,
      activeThread: s.threads.find((tItem) => tItem.id === s.activeThreadId) ?? null,
      centerView: s.centerView, getThreadAccess: s.getThreadAccess,
    }),
    shallowEqual,
  );
  const { locale, tc } = useI18n();
  const zh = locale === 'zh-CN';
  const t = useSliceT(IDENTITY_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);

  const popoverRef = useRef<HTMLDivElement | null>(null);
  const initialViewportWidthRef = useRef(typeof window !== 'undefined' ? window.innerWidth : 1024);
  const [copied, setCopied] = useState(false);
  const [pos, setPos] = useState({ left: 24, top: 64 });
  const [viewportTick, setViewportTick] = useState(0);
  const [edit, setEdit] = useState<AgentEditState | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);
  const [archiving, setArchiving] = useState(false);

  const editingField = edit?.field;
  const saving = edit?.saving;
  const rawAddr = identityPopover.address.replace(/^@/, '');
  const info = rawAddr ? getIdentity(rawAddr) : undefined;
  const addr = info?.address ?? rawAddr;

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1200);
    return () => window.clearTimeout(timer);
  }, [copied]);

  useEffect(() => {
    initialViewportWidthRef.current = window.innerWidth;
    const close = () => actions.setIdentityPopover(null);
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return;
      e.preventDefault();
      e.stopPropagation();
      if (editingField) {
        if (!saving) { setEdit(null); setActionError(null); }
      } else close();
    };
    const onPointerDown = (e: PointerEvent) => {
      const el = e.target;
      if ((popoverRef.current && el instanceof Node && popoverRef.current.contains(el)) || (el instanceof Element && el.closest('[data-identity-trigger]'))) return;
      close();
    };
    const onResize = () => {
      if (Math.abs(window.innerWidth - initialViewportWidthRef.current) > 40) close();
      else setViewportTick((n) => n + 1);
    };
    document.addEventListener('keydown', onKeyDown, true);
    document.addEventListener('pointerdown', onPointerDown);
    window.addEventListener('resize', onResize);
    return () => { document.removeEventListener('keydown', onKeyDown, true); document.removeEventListener('pointerdown', onPointerDown); window.removeEventListener('resize', onResize); };
  }, [actions, editingField, saving]);

  useLayoutEffect(() => {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
    const vh = typeof window !== 'undefined' ? (window.visualViewport?.height ?? window.innerHeight) : 768;
    const popW = popoverRef.current?.offsetWidth ?? 520;
    const popH = popoverRef.current?.offsetHeight ?? 280;
    const rect = identityPopover.anchorRect;
    const left = Math.min(Math.max(12, rect.left), Math.max(12, vw - popW - 12));
    const fitsBelow = rect.bottom + 6 + popH <= vh - 12 || rect.top < popH + 16;
    const top = fitsBelow ? Math.min(rect.bottom + 6, Math.max(12, vh - popH - 12)) : Math.max(12, rect.top - popH - 6);
    setPos({ left: Math.round(left), top: Math.round(top) });
  }, [identityPopover, edit?.field, actionError, viewportTick]);

  if (!addr) return null;

  const parsed = parseIdentityAddress(addr);
  const account = parsed.uuid || !rawAddr.includes('~') ? parsed : parseIdentityAddress(rawAddr);
  const uuid = account.uuid;
  const viewerAccess = activeThread ? getThreadAccess(activeThread) : null;
  const participant = activeThread?.participants.find((p) => sameIdentity(p.address, addr));
  const isAgent = (participant?.kind ?? info?.kind) === 'agent';
  const logo = isAgent ? getHarnessLogo(info?.harness) : undefined;
  const isArchivedAgent = Boolean(info?.archived || info?.status === 'archived');
  const canManageAgent = isAgent && Boolean(info) && (info?.canManage ?? true);
  const canEditAgent = canManageAgent && !isArchivedAgent && Boolean(info?.workerAddress);
  const canMention = !isArchivedAgent && (!isAgent || !info || isAgentReadyToMention(info)) && centerView === 'thread' && activeThread?.status === 'open' && Boolean(viewerAccess?.canTalk);
  const worker = workerResources.find((w) => w.address === info?.workerAddress);
  const models = getSupportedModelsForHarness(worker?.harness ?? '', worker?.defaultModel, [], worker?.models);
  const efforts = getThinkingEffortsForModel(worker?.harness ?? '', info?.model || worker?.defaultModel || '', worker?.models);
  const permissions = worker?.allowedPermissions ?? [];
  const canArchive = canManageAgent && !isArchivedAgent;
  const patchEdit = (p: Partial<AgentEditState>) => setEdit((cur) => (cur ? { ...cur, ...p } : cur));

  const handleCopyAddress = () => {
    const writeText = navigator.clipboard?.writeText;
    if (!writeText) {
      setActionError(ts('clipboardCopyFailed'));
      return;
    }
    setActionError(null);
    void writeText.call(navigator.clipboard, `@${account.canonical}`).then(
      () => setCopied(true),
      () => setActionError(ts('clipboardCopyFailed')),
    );
  };

  const handleArchiveAgent = async () => {
    if (!info || archiving) return;
    setActionError(null);
    setArchiving(true);
    const res = await actions.archiveAgent(info.address);
    setArchiving(false);
    if (res.error) setActionError(res.error);
  };

  const handleSaveAgent = async () => {
    if (!info || !edit || edit.saving) return;
    const value = edit.value.trim();
    patchEdit({ saving: true });
    setActionError(null);
    const res = await actions.updateAgent(info.address, edit.field === 'name'
      ? {
          ...(info.canRename !== false && value !== info.name ? { name: value } : {}),
          ...(edit.displayName.trim() !== info.displayName ? { displayName: edit.displayName.trim() } : {}),
        }
      : { [edit.field]: value });
    if (res.error) {
      patchEdit({ saving: false });
      setActionError(res.error);
    } else setEdit(null);
  };

  const fieldRow = (field: AgentField, label: string, value: string, options?: string[]) => {
    const editing = edit?.field === field;
    const editable = canEditAgent && (!options || options.length > 0);
    const id = 'agent-profile-' + field;
    return (
      <InfoRow label={label}>
        {editing ? (
          <form className="cb-identity-editor" onSubmit={(e) => { e.preventDefault(); void handleSaveAgent(); }}>
            {options ? (
              <Select
                id={id} size="sm" labelText={label} hideLabel autoFocus disabled={edit.saving}
                value={edit.value} onChange={(e) => patchEdit({ value: e.target.value })}
              >
                {!options.includes(value) && <SelectItem value={value} text={value || t('unknownValue')} disabled />}
                {options.map((option) => <SelectItem key={option} value={option} text={option} />)}
              </Select>
            ) : (
              <>
                {info?.canRename !== false && (
                  <TextInput id={id} size="sm" labelText={label} hideLabel autoFocus required
                    disabled={edit.saving} value={edit.value} onChange={(e) => patchEdit({ value: e.target.value })} />
                )}
                <TextInput id="agent-profile-display-name" size="sm" labelText={t('displayNameLabel')}
                  autoFocus={info?.canRename === false} disabled={edit.saving} required value={edit.displayName}
                  onChange={(e) => patchEdit({ displayName: e.target.value })} />
              </>
            )}
            <div className="cb-identity-edit-actions">
              <Button type="button" kind="secondary" size="sm" disabled={edit.saving}
                onClick={() => { setEdit(null); setActionError(null); }}>{tc('cancel')}</Button>
              <Button type="submit" size="sm" disabled={edit.saving || !edit.value.trim() ||
                (field === 'name' && !edit.displayName.trim()) || (edit.value.trim() === value &&
                  (field !== 'name' || edit.displayName.trim() === info?.displayName))}>
                {t(edit.saving ? 'editAgentSavingBtn' : 'editAgentSaveBtn')}
              </Button>
            </div>
          </form>
        ) : (
          <>
            <span>{value || t('unknownValue')}</span>
            {editable && (
              <IconButton kind="ghost" size="sm" label={t('editField', { field: field === 'name' && info?.canRename === false ? t('displayNameLabel') : label })} disabled={!!edit || archiving}
                onClick={() => {
                  setActionError(null);
                  setEdit({ field, value, displayName: info?.displayName || value, saving: false });
                }}>
                <Edit size={16} />
              </IconButton>
            )}
          </>
        )}
      </InfoRow>
    );
  };

  return (
    <div ref={popoverRef} className="cb-identity-popover" role="dialog" aria-label={t('popoverAriaLabel')} style={{ left: `${pos.left}px`, top: `${pos.top}px` }}>
      <Layer withBackground>
        <div className="cb-identity-popover-info">
          <div className="cb-identity-popover-head">
            <AvatarImage address={addr} logo={logo} priority alt={formatMentionHandle(addr)}
              className={`cb-identity-popover-image${isAgent ? ' is-agent' : ''}`} />
            <div className="cb-identity-popover-title-wrap">
              <h3 className="cb-identity-popover-name">{info?.displayName || parsed.name}</h3>
              <span className="cb-modal-helper">{info ? translateIdentityStatus(info.status, tc) : t('unregisteredBadge')}</span>
            </div>
            <IconButton kind="ghost" size="sm" label={t('closePopoverAriaLabel')} onClick={() => actions.setIdentityPopover(null)}>
              <Close size={16} />
            </IconButton>
          </div>

          <dl className="cb-identity-popover-rows">
            {fieldRow('name', t('nameLabel'), info?.name || parsed.name)}
            <InfoRow label={t('addressLabel')}>
              <span className="cb-modal-mono">{formatMentionHandle(addr)}</span>
              <IconButton kind="ghost" size="sm" label={t(copied ? 'copied' : 'copyAddress')} onClick={handleCopyAddress}>
                {copied ? <Checkmark size={16} /> : <Copy size={16} />}
              </IconButton>
            </InfoRow>
            {uuid && <InfoRow label={t('uuidLabel')}><span className="cb-modal-mono">{uuid}</span></InfoRow>}
            <InfoRow label={t('siteLabel')}>{info?.site || parsed.site || t('unknownValue')}</InfoRow>
            {isAgent && info && (
              <>
                <InfoRow label={t('harnessLabel')}>{info.harness || t('unknownValue')}</InfoRow>
                {fieldRow('model', t('modelLabel'), info.model ?? '', models.map((model) => model.id))}
                {fieldRow('reasoningEffort', t('effortLabel'), info.reasoningEffort ?? '', efforts.map((effort) => effort.value))}
                {fieldRow('sandboxMode', t('permissionLabel'), info.sandboxMode ?? '', permissions)}
                {countHarnessOverrides(info.harnessConfig) > 0 && (
                  <InfoRow label={zh ? '自定义参数' : 'Overrides'}>
                    <div className="cb-dir-tag-row">
                      <Tag size="sm" type="blue">{countHarnessOverrides(info.harnessConfig)} {zh ? '项参数' : 'overrides'}</Tag>
                      {hasCustomInstructions(info.harnessConfig) && <Tag size="sm" type="teal">{zh ? '提示词' : 'Prompt'}</Tag>}
                    </div>
                  </InfoRow>
                )}
                {info.originThreadId && (
                  <InfoRow label={t('createdInLabel')}>
                    <Button kind="ghost" size="sm" onClick={() => { actions.openThread(info.originThreadId!); actions.setIdentityPopover(null); }}>
                      {info.originThreadIid != null ? '#' + info.originThreadIid : info.originThreadId}
                    </Button>
                  </InfoRow>
                )}
              </>
            )}
          </dl>

          {isAgent && info?.readinessState === 'loading' && <InlineLoading description={info.readinessReason || t('agentInfoLoading')} />}
          {isAgent && info?.readinessState === 'unavailable' && <span>{info.readinessReason || t('agentUnavailableLabel')}</span>}
          {actionError && (
            <InlineNotification kind="error" lowContrast title={tc('errorTitle')} subtitle={actionError} onCloseButtonClick={() => setActionError(null)} />
          )}
        </div>
        {(canMention || canEditAgent || canArchive) && (
          <div className="cb-identity-popover-actions">
            {canMention && (
              <Button kind="primary" size="xl" renderIcon={Chat} disabled={archiving || !!edit}
                onClick={() => { if (activeThread) actions.insertTextIntoComposer(activeThread.id, `${formatMentionHandle(addr)} `); actions.setIdentityPopover(null); }}>
                {t('mentionButton')}
              </Button>
            )}
            {canEditAgent && info && (
              <Button kind="tertiary" size="xl" data-testid="agent-detailed-config-btn" renderIcon={SettingsAdjust} disabled={archiving || !!edit}
                onClick={() => { actions.openAgentConfigModal(info.address); actions.setIdentityPopover(null); }}>
                {zh ? '详细参数配置' : 'Detailed settings'}
              </Button>
            )}
            {canArchive && (
              <Button kind="danger" size="xl" renderIcon={Archive} disabled={archiving || !!edit} onClick={() => void handleArchiveAgent()}>
                {t('archiveAgentBtn')}
              </Button>
            )}
          </div>
        )}
      </Layer>
    </div>
  );
});

export const IdentityPopover = memo(function IdentityPopover(): JSX.Element | null {
  const { identityPopover, resolvedAddr } = useStudioSelector(
    (s) => {
      const pop = s.identityPopover;
      if (!pop) return { identityPopover: null, resolvedAddr: '' };
      const raw = pop.address.replace(/^@/, '');
      const resolved = raw ? s.getIdentity(raw)?.address : undefined;
      return { identityPopover: pop, resolvedAddr: resolved ?? raw };
    },
    shallowEqual,
  );
  if (!identityPopover || !resolvedAddr) return null;
  return <IdentityPopoverBody key={resolvedAddr} identityPopover={identityPopover} />;
});
