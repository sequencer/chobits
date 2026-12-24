import { memo, useEffect, useLayoutEffect, useRef, useState, type JSX, type ReactNode } from 'react';
import { Button, IconButton, Layer, Tag, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { Archive, Chat, Checkmark, ChevronDown, ChevronRight, Close, Copy, Save } from '@carbon/icons-react';
import * as THREE from 'three';
import { OrbitControls } from 'three/examples/jsm/controls/OrbitControls.js';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { SpawnAgentFields } from '../features/modals/SpawnAgentModal';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { translateIdentityStatus, translateRoleLabel, translateSiteStatus } from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import { getAvatarDataUri, mountIdentityAvatarScene, type MountedAvatarScene } from '../lib/superformulaAvatar';
import type { Identity, IdentityPopoverState, SiteInfo, ThreadAccessInfo } from '../types/models';
import { IdentityBadge } from './IdentityBadge';
import '../features/modals/modals.scss';

const SITE_KIND: Record<SiteInfo['status'], 'succeeded' | 'caution-minor' | 'failed'> = {
  online: 'succeeded', degraded: 'caution-minor', offline: 'failed',
};
const IDENTITY_KIND: Record<Identity['status'], 'succeeded' | 'caution-minor' | 'failed' | 'informative'> = {
  online: 'succeeded', idle: 'caution-minor', archived: 'failed', busy: 'informative',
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
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const popoverRef = useRef<HTMLDivElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const [copied, setCopied] = useState(false);
  const [webglFailed, setWebglFailed] = useState(false);
  const [pos, setPos] = useState({ left: 24, top: 64 });
  const [edit, setEdit] = useState<AgentEditState | null>(null);

  const rawAddr = identityPopover.address.replace(/^@/, '');
  const resolvedInfo = rawAddr ? getIdentity(rawAddr) : undefined;
  const addr = resolvedInfo?.address ?? rawAddr;

  useEffect(() => { setCopied(false); setWebglFailed(false); setEdit(null); }, [addr]);
  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => setCopied(false), 1200);
    return () => window.clearTimeout(timer);
  }, [copied]);

  useEffect(() => {
    const close = () => actions.setIdentityPopover(null);
    const onKeyDown = (e: KeyboardEvent) => { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); close(); } };
    const onPointerDown = (e: PointerEvent) => {
      const el = e.target;
      if ((popoverRef.current && el instanceof Node && popoverRef.current.contains(el)) || (el instanceof Element && el.closest('[data-identity-addr]'))) return;
      close();
    };
    document.addEventListener('keydown', onKeyDown, true);
    document.addEventListener('pointerdown', onPointerDown);
    window.addEventListener('resize', close);
    return () => { document.removeEventListener('keydown', onKeyDown, true); document.removeEventListener('pointerdown', onPointerDown); window.removeEventListener('resize', close); };
  }, [actions]);

  useEffect(() => {
    if (!addr || !stageRef.current) return;
    const stageEl = stageRef.current;
    let rafId = 0;
    let disposed = false;
    let resizeObserver: ResizeObserver | null = null;
    let renderer: THREE.WebGLRenderer | null = null;
    let controls: OrbitControls | null = null;
    let mounted: MountedAvatarScene | null = null;

    try {
      const width = Math.max(stageEl.clientWidth, 148);
      const height = Math.max(stageEl.clientHeight, 148);
      const scene = new THREE.Scene();
      const camera = new THREE.PerspectiveCamera(40, width / height, 0.1, 100);
      camera.position.set(0, 0.25, 5.15);

      renderer = new THREE.WebGLRenderer({ antialias: true, alpha: false, powerPreference: 'high-performance' });
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(width, height);
      Object.assign(renderer, { toneMapping: THREE.ACESFilmicToneMapping, toneMappingExposure: 1.22 });
      stageEl.innerHTML = '';
      stageEl.appendChild(renderer.domElement);

      controls = new OrbitControls(camera, renderer.domElement);
      Object.assign(controls, {
        enableDamping: true, dampingFactor: 0.06, enablePan: false,
        minDistance: 2.6, maxDistance: 9.0, autoRotate: true, autoRotateSpeed: 1.5,
      });

      const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
      keyLight.position.set(4, 6, 5);
      scene.add(keyLight);
      mounted = mountIdentityAvatarScene(renderer, scene, addr);

      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(() => {
          if (disposed || !renderer) return;
          const w = Math.max(stageEl.clientWidth, 1);
          const h = Math.max(stageEl.clientHeight, 1);
          camera.aspect = w / h; camera.updateProjectionMatrix(); renderer.setSize(w, h);
        });
        resizeObserver.observe(stageEl);
      }
      const animate = () => { if (!disposed && renderer && controls) { rafId = window.requestAnimationFrame(animate); controls.update(); renderer.render(scene, camera); } };
      animate();
    } catch { setWebglFailed(true); }

    return () => {
      disposed = true;
      if (rafId) window.cancelAnimationFrame(rafId);
      resizeObserver?.disconnect(); controls?.dispose(); mounted?.dispose(); renderer?.dispose();
      stageEl.innerHTML = '';
    };
  }, [addr]);

  useLayoutEffect(() => {
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 768;
    const popW = popoverRef.current?.offsetWidth ?? 520;
    const popH = popoverRef.current?.offsetHeight ?? 280;
    const rect = identityPopover.anchorRect;
    const left = Math.min(Math.max(12, rect.left), Math.max(12, vw - popW - 12));
    const fitsBelow = rect.bottom + 6 + popH <= vh - 12 || rect.top < popH + 16;
    const top = fitsBelow ? Math.min(rect.bottom + 6, Math.max(12, vh - popH - 12)) : Math.max(12, rect.top - popH - 6);
    setPos({ left: Math.round(left), top: Math.round(top) });
  }, [identityPopover, edit]);

  if (!addr) return null;

  const parsed = parseIdentityAddress(addr);
  const info = resolvedInfo ?? getIdentity(addr);
  const siteInfo = sites.find((s) => s.id === (info?.site ?? parsed.site));
  const viewerAccess = activeThread ? getThreadAccess(activeThread) : null;
  const isAgent = info?.kind === 'agent';
  const isArchivedAgent = Boolean(info?.archived || info?.status === 'archived');
  const canEditAgent = isAgent && !isArchivedAgent && workerResources.length > 0 && Boolean(info.workerAddress);
  const showThreadRow = centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canRead);
  const canMention = !isArchivedAgent && centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canTalk);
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
                <img src={getAvatarDataUri(addr)} alt={formatMentionHandle(addr)} className={`cb-identity-popover-fallback-img${isAgent ? ' is-agent' : ''}`} />
              </div>
            ) : (
              <><div ref={stageRef} className="cb-identity-popover-canvas" /><div className="cb-identity-popover-stage-hint">{t('viewerHint')}</div></>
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
                  <code className="cb-modal-mono">{info.harness ?? t('unknownValue')}</code>
                  {' · '}{t('modelPrefix')} <code className="cb-modal-mono">{info.model ?? t('unknownValue')}</code>
                  {info.reasoningEffort && <>{' · '}{t('effortPrefix')} <code className="cb-modal-mono">{info.reasoningEffort}</code></>}
                  {info.sandboxMode && <>{' · '}{t('permissionPrefix')} <code className="cb-modal-mono">{info.sandboxMode}</code></>}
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
                {edit && (
                  <Layer withBackground className="cb-identity-edit-panel">
                    <SpawnAgentFields
                      workerAddress={edit.worker} onWorkerAddressChange={(worker) => patchEdit({ worker })} workerReadOnly
                      name={edit.name} onNameChange={(name) => patchEdit({ name })} model={edit.model} onModelChange={(model) => patchEdit({ model })}
                      reasoningEffort={edit.effort} onReasoningEffortChange={(effort) => patchEdit({ effort })}
                      sandboxMode={edit.sandboxMode} onSandboxModeChange={(sandboxMode) => patchEdit({ sandboxMode })} error={edit.error}
                    />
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
