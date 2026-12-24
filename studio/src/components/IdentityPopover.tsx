import { lazy, memo, Suspense, useCallback, useEffect, useLayoutEffect, useRef, useState, type JSX, type ReactNode } from 'react';
import { Button, InlineLoading, Layer, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from './FastCarbon';
import { Archive, Chat, Checkmark, ChevronDown, ChevronRight, Close, Copy, Save, SettingsAdjust } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { isAgentReadyToMention, parseIdentityAddress } from '../api/wakePlan';
import { countHarnessOverrides, hasCustomInstructions } from '../lib/agentHarness';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { translateIdentityStatus, translateRoleLabel, translateSiteStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import { getAvatarSvgDataUri } from '../lib/superformulaAvatarCore';
import type { Identity, IdentityPopoverState, SiteInfo, ThreadAccessInfo } from '../types/models';
import { IdentityBadge } from './IdentityBadge';
import '../features/modals/modals.scss';

const IdentityAvatar3DStage = lazy(() =>
  import('./IdentityAvatar3DStage').then((m) => ({ default: m.IdentityAvatar3DStage })),
);
const SpawnAgentFields = lazy(() =>
  import('../features/modals/SpawnAgentFields').then((m) => ({ default: m.SpawnAgentFields })),
);

const SITE_KIND: Record<SiteInfo['status'], 'succeeded' | 'caution-minor' | 'failed'> = {
  online: 'succeeded', degraded: 'caution-minor', offline: 'failed',
};
const IDENTITY_KIND: Record<Identity['status'], 'succeeded' | 'caution-minor' | 'failed' | 'informative' | 'not-started'> = {
  online: 'succeeded', idle: 'caution-minor', archived: 'failed', offline: 'not-started', busy: 'informative',
};
const ROLE_TAG: Partial<Record<ThreadAccessInfo['roleLabel'], 'blue' | 'teal' | 'warm-gray'>> = {
  Creator: 'blue', 'Member · Talk': 'teal', 'Public · Talk': 'teal', 'Member · Read-only': 'warm-gray',
};

interface AgentEditState {
  worker: string; name: string; model: string; effort: string; sandboxMode: string;
  error: string | null; saving: boolean;
}

function InfoRow({ label, valClass, children }: { label: string; valClass?: string; children: ReactNode }) {
  return (
    <div className="cb-identity-popover-row">
      <dt className="cb-identity-popover-key">{label}</dt>
      <dd className={valClass ? `cb-identity-popover-val ${valClass}` : 'cb-identity-popover-val'}>{children}</dd>
    </div>
  );
}

const IdentityPopoverBody = memo(function IdentityPopoverBody({
  identityPopover,
}: { identityPopover: NonNullable<IdentityPopoverState> }): JSX.Element | null {
  const actions = useStudioActions();
  const { getIdentity, sites, workerResources, activeThread, centerView, getThreadAccess, viewer } = useStudioSelector(
    (s) => ({
      getIdentity: s.getIdentity, sites: s.sites, workerResources: s.workerResources,
      activeThread: s.threads.find((tItem) => tItem.id === s.activeThreadId) ?? null,
      centerView: s.centerView, getThreadAccess: s.getThreadAccess, viewer: s.viewer,
    }),
    shallowEqual,
  );
  const { locale, tc } = useI18n();
  const zh = locale === 'zh-CN';
  const t = useSliceT(IDENTITY_MESSAGES);

  const popoverRef = useRef<HTMLDivElement | null>(null);
  const initialViewportWidthRef = useRef(typeof window !== 'undefined' ? window.innerWidth : 1024);
  const [copied, setCopied] = useState(false);
  const [webglFailed, setWebglFailed] = useState(false);
  const [pos, setPos] = useState({ left: 24, top: 64 });
  const [viewportTick, setViewportTick] = useState(0);
  const [edit, setEdit] = useState<AgentEditState | null>(null);

  const rawAddr = identityPopover.address.replace(/^@/, '');
  const resolvedInfo = rawAddr ? getIdentity(rawAddr) : undefined;
  const addr = resolvedInfo?.address ?? rawAddr;
  const handleWebglFailed = useCallback(() => setWebglFailed(true), []);

  useEffect(() => { setCopied(false); setWebglFailed(false); setEdit(null); }, [addr]);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1200);
    return () => window.clearTimeout(timer);
  }, [copied]);

  useEffect(() => {
    initialViewportWidthRef.current = window.innerWidth;
    const close = () => actions.setIdentityPopover(null);
    const onKeyDown = (e: KeyboardEvent) => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); } };
    const onPointerDown = (e: PointerEvent) => {
      const el = e.target;
      if ((popoverRef.current && el instanceof Node && popoverRef.current.contains(el)) || (el instanceof Element && el.closest('[data-identity-addr]'))) return;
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
  }, [actions]);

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
  }, [identityPopover, edit, viewportTick]);

  if (!addr) return null;

  const parsed = parseIdentityAddress(addr);
  const info = resolvedInfo ?? getIdentity(addr);
  const siteInfo = sites.find((s) => s.id === (info?.site ?? parsed.site));
  const viewerAccess = activeThread ? getThreadAccess(activeThread) : null;
  const isAgent = info?.kind === 'agent';
  const isArchivedAgent = Boolean(info?.archived || info?.status === 'archived');
  const canEditAgent = isAgent && !isArchivedAgent && workerResources.length > 0 && Boolean(info.workerAddress);
  const showThreadRow = centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canRead);
  const canMention = !isArchivedAgent && (!isAgent || !info || isAgentReadyToMention(info)) && centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canTalk);
  const participant = activeThread?.participants.find((p) => p.address === addr || p.address === rawAddr);
  const hasRunning =
    activeThread?.items.some((item) => item.type === 'run' && (item.agent === addr || item.agent === rawAddr) && item.status === 'running') ?? false;
  const targetAccess = activeThread ? getThreadAccess(activeThread, addr) : null;
  const patchEdit = (p: Partial<AgentEditState>) => setEdit((cur) => (cur ? { ...cur, ...p } : cur));

  const handleSaveAgent = async () => {
    if (!info || !edit || edit.saving) return;
    const cleanName = edit.name.trim();
    if (!cleanName) return patchEdit({ error: t('unknownValue') });
    patchEdit({ saving: true, error: null });
    const res = await actions.updateAgent(info.address, {
      name: cleanName, model: edit.model.trim(), reasoningEffort: edit.effort, sandboxMode: edit.sandboxMode,
    });
    if (res.error) patchEdit({ saving: false, error: res.error });
    else setEdit(null);
  };

  return (
    <div ref={popoverRef} className="cb-identity-popover" role="dialog" aria-label={t('popoverAriaLabel')} style={{ left: `${pos.left}px`, top: `${pos.top}px` }}>
      <Layer withBackground>
        <div className="cb-identity-popover-layout">
          <div className="cb-identity-popover-stage-col">
            {webglFailed ? (
              <div className="cb-identity-popover-fallback">
                <img src={getAvatarSvgDataUri(addr)} alt={formatMentionHandle(addr)} className={`cb-identity-popover-fallback-img${isAgent ? ' is-agent' : ''}`} />
              </div>
            ) : (
              <>
                <div className="cb-identity-popover-canvas">
                  <Suspense
                    fallback={
                      <div className="cb-identity-popover-fallback">
                        <img src={getAvatarSvgDataUri(addr)} alt={formatMentionHandle(addr)} className={`cb-identity-popover-fallback-img${isAgent ? ' is-agent' : ''}`} />
                      </div>
                    }
                  >
                    <IdentityAvatar3DStage address={addr} onWebglFailed={handleWebglFailed} />
                  </Suspense>
                </div>
                <div className="cb-identity-popover-stage-hint">{t('viewerHint')}</div>
              </>
            )}
          </div>

          <div className="cb-identity-popover-info">
            <div className="cb-identity-popover-head">
              <div className="cb-identity-popover-title-wrap">
                <div className="cb-identity-popover-title-row">
                  <h3 className="cb-identity-popover-name">{info ? info.displayName : parsed.name}</h3>
                  {info ? (
                    <>
                      <Tag size="sm" type={isAgent ? 'purple' : 'cool-gray'}>{isAgent ? tc('kindAgent') : tc('kindHuman')}</Tag>
                      <IconIndicator kind={IDENTITY_KIND[info.status] ?? 'informative'} label={translateIdentityStatus(info.status, tc)} />
                      {info.kind === 'human' && (addr === viewer || rawAddr === viewer) && <Tag size="sm" type="blue">{t('signedInBadge')}</Tag>}
                    </>
                  ) : <Tag size="sm" type="gray">{t('unregisteredBadge')}</Tag>}
                </div>
                <IdentityBadge address={addr} alwaysFull disablePopover />
                {parsed.uuid && (
                  <div className="cb-dir-tag-row">
                    <Tag size="sm" type="cool-gray" title={t('uuidBadgeTitle')}><span className="cb-modal-mono">~{parsed.uuid}</span></Tag>
                  </div>
                )}
              </div>
              <IconButton kind="ghost" size="sm" label={t('closePopoverAriaLabel')} onClick={() => actions.setIdentityPopover(null)}><Close size={16} /></IconButton>
            </div>

            <dl className="cb-identity-popover-rows">
              <InfoRow label={t('roleLabel')}>{info?.role || t('defaultRoleCollaborator')}</InfoRow>
              {isAgent && info && (
                <InfoRow label={t('harnessLabel')}>
                  {info.readinessState === 'loading' ? (
                    <InlineLoading description={info.readinessReason || t('agentInfoLoading')} />
                  ) : (
                    <>
                      <code className="cb-modal-mono">{info.harness ?? t('unknownValue')}</code>
                      {' · '}{t('modelPrefix')} <code className="cb-modal-mono">{info.model ?? t('unknownValue')}</code>
                      {info.reasoningEffort && <>{' · '}{t('effortPrefix')} <code className="cb-modal-mono">{info.reasoningEffort}</code></>}
                      {info.slotRemainingPct !== undefined && <>{' · '}{t('workerAccountsRemainingPct', { pct: Math.max(0, Math.min(100, Math.round(info.slotRemainingPct))) })}</>}
                      {info.sandboxMode && <>{' · '}{t('permissionPrefix')} <code className="cb-modal-mono">{info.sandboxMode}</code></>}
                      {countHarnessOverrides(info.harnessConfig) > 0 && (
                        <div className="cb-dir-tag-row">
                          <Tag size="sm" type="blue">{countHarnessOverrides(info.harnessConfig)} {zh ? '项自定义参数' : 'custom overrides'}</Tag>
                          {hasCustomInstructions(info.harnessConfig) && <Tag size="sm" type="teal">{zh ? '自定义提示词' : 'Custom prompt'}</Tag>}
                        </div>
                      )}
                      {info.readinessState === 'unavailable' && (
                        <div className="cb-modal-helper">
                          <IconIndicator kind="failed" label={t('agentUnavailableLabel')} />{' '}
                          {info.readinessReason}
                        </div>
                      )}
                    </>
                  )}
                </InfoRow>
              )}
              {isAgent && info?.originThreadId && (
                <InfoRow label={t('createdInLabel')}>
                  <Button kind="ghost" size="sm" onClick={() => { actions.openThread(info.originThreadId!); actions.setIdentityPopover(null); }}>
                    #{info.originThreadIid ?? '?'}{info.originThreadTitle ? ` · ${info.originThreadTitle}` : ''}
                  </Button>
                </InfoRow>
              )}
              {isAgent && info?.workingThreads?.length ? (
                <InfoRow label={t('workingInLabel')} valClass="cb-identity-popover-chips">
                  {info.workingThreads.map((wt) => (
                    <Button key={wt.id} kind="ghost" size="sm" onClick={() => { actions.openThread(wt.id); actions.setIdentityPopover(null); }}>
                      #{wt.iid}{wt.title ? ` ${wt.title}` : ''}
                    </Button>
                  ))}
                </InfoRow>
              ) : null}
              <InfoRow label={t('siteLabel')}>
                {siteInfo ? (
                  <>
                    <div className="cb-dir-tag-row">
                      <strong>{siteInfo.label}</strong>
                      <span className="cb-modal-mono cb-modal-helper">({siteInfo.id})</span>
                      <IconIndicator kind={SITE_KIND[siteInfo.status] ?? 'failed'} label={translateSiteStatus(siteInfo.status, tc)} />
                    </div>
                    <div className="cb-identity-popover-sub cb-modal-mono">{siteInfo.trustDomain}</div>
                    <div className="cb-identity-popover-sub">{siteInfo.subnet} &middot; {siteInfo.transport}</div>
                  </>
                ) : (parsed.site || t('unknownValue'))}
              </InfoRow>
              {showThreadRow && activeThread && (
                <InfoRow label={tc('threadPrefix', { iid: activeThread.iid })}>
                  {isAgent ? (
                    participant?.subscribed ? (
                      <div className="cb-dir-tag-row">
                        <span>{t('subscribedWakePrefix')} <code className="cb-modal-mono">{participant.triggerPolicy ?? 'mention'}</code></span>
                        {hasRunning && <IconIndicator kind="in-progress" label={tc('runRunning')} />}
                      </div>
                    ) : t('notSubscribed')
                  ) : (
                    <div className="cb-dir-tag-row">
                      {targetAccess && <Tag size="sm" type={ROLE_TAG[targetAccess.roleLabel] ?? 'cool-gray'}>{translateRoleLabel(targetAccess.roleLabel, tc)}</Tag>}
                      <span>{participant?.subscribed ? t('subscribed') : t('notSubscribed')}</span>
                    </div>
                  )}
                </InfoRow>
              )}
            </dl>

            {canEditAgent && (
              <div className="cb-identity-edit-section">
                <Button
                  kind="ghost" size="sm" data-testid="agent-profile-edit-toggle" aria-expanded={Boolean(edit)} renderIcon={edit ? ChevronDown : ChevronRight}
                  onClick={() => setEdit((cur) => cur || !info ? null : { worker: info.workerAddress ?? workerResources[0]?.address ?? '', name: info.name || parsed.name, model: info.model ?? '', effort: info.reasoningEffort ?? '', sandboxMode: info.sandboxMode ?? '', error: null, saving: false })}
                >
                  {t('editAgentToggle')}
                </Button>
                <Button
                  kind="tertiary" size="sm" data-testid="agent-detailed-config-btn" renderIcon={SettingsAdjust}
                  onClick={() => { actions.openAgentConfigModal(info.address); actions.setIdentityPopover(null); }}
                >
                  {zh ? '详细参数配置' : 'Detailed settings'}
                </Button>
                {edit && (
                  <Layer withBackground className="cb-identity-edit-panel">
                    <Suspense fallback={null}>
                      <SpawnAgentFields
                        workerAddress={edit.worker} onWorkerAddressChange={(worker) => patchEdit({ worker })} workerReadOnly
                        name={edit.name} onNameChange={(name) => patchEdit({ name })} model={edit.model} onModelChange={(model) => patchEdit({ model })}
                        reasoningEffort={edit.effort} onReasoningEffortChange={(effort) => patchEdit({ effort })}
                        sandboxMode={edit.sandboxMode} onSandboxModeChange={(sandboxMode) => patchEdit({ sandboxMode })} error={edit.error}
                      />
                    </Suspense>
                    <div className="cb-identity-edit-actions">
                      <Button kind="secondary" size="sm" onClick={() => setEdit(null)}>{t('editAgentCancelBtn')}</Button>
                      <Button kind="primary" size="sm" renderIcon={Save} disabled={edit.saving} onClick={() => void handleSaveAgent()}>{t(edit.saving ? 'editAgentSavingBtn' : 'editAgentSaveBtn')}</Button>
                    </div>
                  </Layer>
                )}
              </div>
            )}

            <div className="cb-identity-popover-actions">
              <Button kind="tertiary" size="sm" renderIcon={copied ? Checkmark : Copy} onClick={() => { navigator.clipboard?.writeText?.(`@${parsed.canonical}`).catch(() => {}); setCopied(true); }}>
                {t(copied ? 'copied' : 'copyAddress')}
              </Button>
              {canMention && (
                <Button kind="primary" size="sm" renderIcon={Chat} onClick={() => { if (activeThread) actions.insertTextIntoComposer(activeThread.id, `${formatMentionHandle(addr)} `); actions.setIdentityPopover(null); }}>
                  {t('mentionButton')}
                </Button>
              )}
              {isAgent && info && !isArchivedAgent && (
                <Button kind="danger--tertiary" size="sm" renderIcon={Archive} onClick={() => actions.archiveAgent(info.address)}>{t('archiveAgentBtn')}</Button>
              )}
            </div>
          </div>
        </div>
      </Layer>
    </div>
  );
});

export const IdentityPopover = memo(function IdentityPopover(): JSX.Element | null {
  const identityPopover = useStudioSelector((s) => s.identityPopover);
  return identityPopover ? <IdentityPopoverBody identityPopover={identityPopover} /> : null;
});
