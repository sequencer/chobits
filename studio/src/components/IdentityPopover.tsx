import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { JSX } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import * as THREE from 'three';
import { OrbitControls } from 'three/examples/jsm/controls/OrbitControls.js';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { SpawnAgentFields } from '../features/modals/SpawnAgentModal';
import { formatMentionHandle } from '../lib/identityPrettifier';
import {
  translateIdentityStatus,
  translateRoleLabel,
  translateSiteStatus,
} from '../i18n/common';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import {
  getAvatarDataUri,
  mountIdentityAvatarScene,
  type MountedAvatarScene,
} from '../lib/superformulaAvatar';
import type { Identity, SiteInfo, ThreadAccessInfo } from '../types/models';
import { IdentityBadge } from './IdentityBadge';

function siteStatusBadgeClass(status: SiteInfo['status']): string {
  if (status === 'online') return 'open';
  if (status === 'degraded') return 'warn';
  return 'err';
}

function identityStatusBadgeClass(status: Identity['status']): string {
  if (status === 'online') return 'open';
  if (status === 'idle') return 'warn';
  if (status === 'archived') return 'err';
  return 'blue';
}

function roleBadgeClass(roleLabel: ThreadAccessInfo['roleLabel']): string {
  if (roleLabel === 'Creator') return 'blue';
  if (roleLabel === 'Member · Talk' || roleLabel === 'Public · Talk') return 'open';
  if (roleLabel === 'Member · Read-only') return 'warn';
  return 'err';
}

export function IdentityPopover(): JSX.Element | null {
  const {
    identityPopover,
    setIdentityPopover,
    getIdentity,
    sites,
    workerResources,
    threads,
    activeThreadId,
    centerView,
    getThreadAccess,
    insertTextIntoComposer,
    openThread,
    updateAgent,
    archiveAgent,
    viewer,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const popoverRef = useRef<HTMLDivElement | null>(null);
  const stageRef = useRef<HTMLDivElement | null>(null);
  const [copied, setCopied] = useState(false);
  const [webglFailed, setWebglFailed] = useState(false);
  const [pos, setPos] = useState<{ left: number; top: number }>({ left: 24, top: 64 });
  const [editOpen, setEditOpen] = useState(false);
  const [editWorker, setEditWorker] = useState('');
  const [editName, setEditName] = useState('');
  const [editHarness, setEditHarness] = useState<Identity['harnessConfig']>();
  const [editModel, setEditModel] = useState('');
  const [editEffort, setEditEffort] = useState('');
  const [editSandboxMode, setEditSandboxMode] = useState('');
  const [editError, setEditError] = useState<string | null>(null);
  const [editSaving, setEditSaving] = useState(false);

  const rawAddr = identityPopover ? identityPopover.address.replace(/^@/, '') : null;
  const resolvedInfo = rawAddr ? getIdentity(rawAddr) : undefined;
  const addr = resolvedInfo?.address ?? rawAddr;

  useEffect(() => {
    setCopied(false);
    setWebglFailed(false);
    setEditOpen(false);
    setEditError(null);
    setEditSaving(false);
  }, [addr]);

  useEffect(() => {
    if (!copied) return;
    const timer = window.setTimeout(() => {
      setCopied(false);
    }, 1200);
    return () => {
      window.clearTimeout(timer);
    };
  }, [copied]);

  useEffect(() => {
    if (!identityPopover) return;

    const handleKeyDown = (e: KeyboardEvent): void => {
      if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        setIdentityPopover(null);
      }
    };

    const handlePointerDown = (e: PointerEvent): void => {
      const target = e.target;
      if (popoverRef.current && target instanceof Node && popoverRef.current.contains(target)) {
        return;
      }
      if (target instanceof Element && target.closest('[data-identity-addr]')) {
        return;
      }
      setIdentityPopover(null);
    };

    const handleResize = (): void => {
      setIdentityPopover(null);
    };

    document.addEventListener('keydown', handleKeyDown, true);
    document.addEventListener('pointerdown', handlePointerDown);
    window.addEventListener('resize', handleResize);
    return () => {
      document.removeEventListener('keydown', handleKeyDown, true);
      document.removeEventListener('pointerdown', handlePointerDown);
      window.removeEventListener('resize', handleResize);
    };
  }, [identityPopover, setIdentityPopover]);

  useEffect(() => {
    if (!addr) return;
    const stageEl = stageRef.current;
    if (!stageEl) return;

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

      renderer = new THREE.WebGLRenderer({
        antialias: true,
        alpha: false,
        powerPreference: 'high-performance',
      });
      renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
      renderer.setSize(width, height);
      renderer.toneMapping = THREE.ACESFilmicToneMapping;
      renderer.toneMappingExposure = 1.22;

      stageEl.innerHTML = '';
      stageEl.appendChild(renderer.domElement);

      controls = new OrbitControls(camera, renderer.domElement);
      controls.enableDamping = true;
      controls.dampingFactor = 0.06;
      controls.enablePan = false;
      controls.minDistance = 2.6;
      controls.maxDistance = 9.0;
      controls.autoRotate = true;
      controls.autoRotateSpeed = 1.5;

      const keyLight = new THREE.DirectionalLight(0xffffff, 1.15);
      keyLight.position.set(4, 6, 5);
      scene.add(keyLight);

      mounted = mountIdentityAvatarScene(renderer, scene, addr);

      const handleResize = (): void => {
        if (disposed || !renderer || !stageEl) return;
        const nextW = Math.max(stageEl.clientWidth, 1);
        const nextH = Math.max(stageEl.clientHeight, 1);
        camera.aspect = nextW / nextH;
        camera.updateProjectionMatrix();
        renderer.setSize(nextW, nextH);
      };

      if (typeof ResizeObserver !== 'undefined') {
        resizeObserver = new ResizeObserver(handleResize);
        resizeObserver.observe(stageEl);
      }

      const animate = (): void => {
        if (disposed || !renderer || !controls) return;
        rafId = window.requestAnimationFrame(animate);
        controls.update();
        renderer.render(scene, camera);
      };
      animate();
    } catch {
      setWebglFailed(true);
    }

    return () => {
      disposed = true;
      if (rafId) window.cancelAnimationFrame(rafId);
      if (resizeObserver) resizeObserver.disconnect();
      if (controls) controls.dispose();
      if (mounted) mounted.dispose();
      if (renderer) renderer.dispose();
      stageEl.innerHTML = '';
    };
  }, [addr]);

  useLayoutEffect(() => {
    if (!identityPopover) return;
    const vw = typeof window !== 'undefined' ? window.innerWidth : 1024;
    const vh = typeof window !== 'undefined' ? window.innerHeight : 768;
    const popW = popoverRef.current?.offsetWidth ?? 480;
    const popH = popoverRef.current?.offsetHeight ?? 260;
    const rect = identityPopover.anchorRect;

    const left = Math.min(Math.max(12, rect.left), Math.max(12, vw - popW - 12));
    const fitsBelow = rect.bottom + 6 + popH <= vh - 12 || rect.top < popH + 16;
    const top = fitsBelow
      ? Math.min(rect.bottom + 6, Math.max(12, vh - popH - 12))
      : Math.max(12, rect.top - popH - 6);

    setPos({ left: Math.round(left), top: Math.round(top) });
  }, [identityPopover, editOpen]);

  if (!identityPopover || !addr) return null;

  const parsed = parseIdentityAddress(addr);
  const namePart = parsed.name;
  const siteId = parsed.site;
  const info = resolvedInfo ?? getIdentity(addr);
  const siteInfo = sites.find((s) => s.id === (info?.site ?? siteId));

  const activeThread = threads.find((tItem) => tItem.id === activeThreadId) ?? null;
  const viewerAccess = activeThread ? getThreadAccess(activeThread) : null;
  const isArchivedAgent = Boolean(info?.archived || info?.status === 'archived');
  const canEditAgent =
    info?.kind === 'agent' &&
    !isArchivedAgent &&
    workerResources.length > 0 &&
    Boolean(info.workerAddress);

  const handleToggleEdit = (): void => {
    if (!editOpen && info?.kind === 'agent') {
      setEditWorker(info.workerAddress ?? workerResources[0]?.address ?? '');
      setEditName(info.name || parsed.name);
      setEditHarness(info.harnessConfig);
      setEditModel(info.model ?? '');
      setEditEffort(info.reasoningEffort ?? '');
      setEditSandboxMode(info.sandboxMode ?? '');
      setEditError(null);
    }
    setEditOpen((prev) => !prev);
  };

  const handleSaveAgent = async (): Promise<void> => {
    if (!info || editSaving) return;
    const cleanName = editName.trim();
    if (!cleanName) {
      setEditError(t('unknownValue'));
      return;
    }
    setEditSaving(true);
    setEditError(null);
    const res = await updateAgent(info.address, {
      name: cleanName,
      harnessConfig: editHarness,
      model: editModel.trim(),
      reasoningEffort: editEffort,
      ...(editSandboxMode === (info.sandboxMode ?? '') ? {} : { sandboxMode: editSandboxMode }),
    });
    setEditSaving(false);
    if (res.error) {
      setEditError(res.error);
      return;
    }
    setEditOpen(false);
  };
  const showThreadRow = centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canRead);
  const canMention =
    !isArchivedAgent && centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canTalk);

  const participant = activeThread?.participants.find(
    (p) => p.address === addr || (rawAddr !== null && p.address === rawAddr),
  );
  const hasRunning =
    activeThread?.items.some(
      (item) =>
        item.type === 'run' &&
        (item.agent === addr || (rawAddr !== null && item.agent === rawAddr)) &&
        item.status === 'running',
    ) ?? false;
  const targetAccess = activeThread ? getThreadAccess(activeThread, addr) : null;

  const titleText = info ? info.displayName : namePart;

  const handleCopy = (): void => {
    const full = `@${parsed.canonical}`;
    if (
      typeof navigator !== 'undefined' &&
      navigator.clipboard &&
      typeof navigator.clipboard.writeText === 'function'
    ) {
      navigator.clipboard.writeText(full).catch(() => {});
    }
    setCopied(true);
  };

  const handleMention = (): void => {
    if (activeThread && canMention) {
      insertTextIntoComposer(activeThread.id, `${formatMentionHandle(addr)} `);
    }
    setIdentityPopover(null);
  };

  return (
    <div
      ref={popoverRef}
      className="gl-id-popover"
      role="dialog"
      aria-label={t('popoverAriaLabel')}
      style={{ position: 'fixed', left: `${pos.left}px`, top: `${pos.top}px` }}
    >
      <div className="gl-id-popover-layout">
        <div className="gl-id-popover-3d-stage">
          {webglFailed ? (
            <div
              style={{
                width: '100%',
                height: '100%',
                display: 'flex',
                alignItems: 'center',
                justifyContent: 'center',
                padding: '10px',
              }}
            >
              <img
                src={getAvatarDataUri(addr)}
                alt={formatMentionHandle(addr)}
                style={{
                  width: '124px',
                  height: '124px',
                  borderRadius: info?.kind === 'agent' ? '10px' : '50%',
                  border: '1px solid var(--border)',
                }}
              />
            </div>
          ) : (
            <div ref={stageRef} style={{ width: '100%', height: '100%' }} />
          )}
          {!webglFailed ? <div className="gl-id-popover-3d-hint">{t('viewerHint')}</div> : null}
        </div>

        <div className="gl-id-popover-info">
          <div className="gl-id-popover-head">
            <div className="gl-id-popover-title-wrap">
              <div className="gl-id-popover-title">
                <span>{titleText}</span>
                {info ? (
                  <>
                    <span className={`gl-badge ${info.kind === 'agent' ? 'purple' : ''}`}>
                      {info.kind === 'agent' ? tc('kindAgent') : tc('kindHuman')}
                    </span>
                    <span
                      className={`gl-badge ${identityStatusBadgeClass(info.status)}`}
                      style={{ padding: '0 5px', fontSize: '10.5px' }}
                    >
                      {translateIdentityStatus(info.status, tc)}
                    </span>
                    {info.kind === 'human' && (addr === viewer || rawAddr === viewer) ? (
                      <span className="gl-badge blue">{t('signedInBadge')}</span>
                    ) : null}
                  </>
                ) : (
                  <span className="gl-badge">{t('unregisteredBadge')}</span>
                )}
              </div>
              <div className="gl-id-popover-addr">
                <IdentityBadge address={addr} alwaysFull disablePopover />
              </div>
              {parsed.uuid ? (
                <div className="gl-id-popover-sub mono">
                  <span
                    className="gl-badge"
                    style={{ padding: '0 5px', fontSize: '10px' }}
                    title={t('uuidBadgeTitle')}
                  >
                    ~{parsed.uuid}
                  </span>
                </div>
              ) : null}
            </div>
            <button
              type="button"
              className="gl-id-popover-close"
              aria-label={t('closePopoverAriaLabel')}
              onClick={() => setIdentityPopover(null)}
            >
              &times;
            </button>
          </div>

          <div className="gl-id-popover-body">
            <div className="gl-id-popover-row">
              <span className="gl-id-popover-key">{t('roleLabel')}</span>
              <span className="gl-id-popover-val">{info?.role || t('defaultRoleCollaborator')}</span>
            </div>

            {info?.kind === 'agent' ? (
              <div className="gl-id-popover-row">
                <span className="gl-id-popover-key">{t('harnessLabel')}</span>
                <span className="gl-id-popover-val">
                  <code className="mono">{info.harness ?? t('unknownValue')}</code> &middot;{' '}
                  {t('modelPrefix')} <code className="mono">{info.model ?? t('unknownValue')}</code>
                  {info.reasoningEffort ? (
                    <>
                      {' '}
                      &middot; {t('effortPrefix')}{' '}
                      <code className="mono">{info.reasoningEffort}</code>
                    </>
                  ) : null}
                  {info.sandboxMode ? (
                    <>
                      {' '}
                      &middot; {t('permissionPrefix')}{' '}
                      <code className="mono">{info.sandboxMode}</code>
                    </>
                  ) : null}
                </span>
              </div>
            ) : null}

            {info?.kind === 'agent' && info.originThreadId ? (
              <div className="gl-id-popover-row">
                <span className="gl-id-popover-key">{t('createdInLabel')}</span>
                <span className="gl-id-popover-val">
                  <button
                    type="button"
                    className="gl-id-thread-chip"
                    onClick={() => {
                      openThread(info.originThreadId!);
                      setIdentityPopover(null);
                    }}
                  >
                    <span className="mono">#{info.originThreadIid ?? '?'}</span>
                    {info.originThreadTitle ? ` · ${info.originThreadTitle}` : ''}
                  </button>
                </span>
              </div>
            ) : null}

            {info?.kind === 'agent' && info.workingThreads && info.workingThreads.length > 0 ? (
              <div className="gl-id-popover-row">
                <span className="gl-id-popover-key">{t('workingInLabel')}</span>
                <span className="gl-id-popover-val gl-id-thread-chips">
                  {info.workingThreads.map((wt) => (
                    <button
                      key={wt.id}
                      type="button"
                      className="gl-id-thread-chip"
                      onClick={() => {
                        openThread(wt.id);
                        setIdentityPopover(null);
                      }}
                    >
                      <span className="mono">#{wt.iid}</span>
                      {wt.title ? ` ${wt.title}` : ''}
                    </button>
                  ))}
                </span>
              </div>
            ) : null}

            <div className="gl-id-popover-row">
              <span className="gl-id-popover-key">{t('siteLabel')}</span>
              <span className="gl-id-popover-val">
                {siteInfo ? (
                  <>
                    <strong>{siteInfo.label}</strong>{' '}
                    <span className="mono" style={{ color: 'var(--text-muted)' }}>
                      ({siteInfo.id})
                    </span>{' '}
                    <span
                      className={`gl-badge ${siteStatusBadgeClass(siteInfo.status)}`}
                      style={{ padding: '0 5px', fontSize: '10.5px' }}
                    >
                      {translateSiteStatus(siteInfo.status, tc)}
                    </span>
                    <div className="gl-id-popover-sub mono">{siteInfo.trustDomain}</div>
                    <div className="gl-id-popover-sub">
                      {siteInfo.subnet} &middot; {siteInfo.transport}
                    </div>
                  </>
                ) : (
                  siteId || t('unknownValue')
                )}
              </span>
            </div>

            {showThreadRow && activeThread ? (
              <div className="gl-id-popover-row">
                <span className="gl-id-popover-key">{tc('threadPrefix', { iid: activeThread.iid })}</span>
                <span className="gl-id-popover-val">
                  {info?.kind === 'agent' ? (
                    participant?.subscribed ? (
                      <>
                        {t('subscribedWakePrefix')}{' '}
                        <code className="mono">{participant.triggerPolicy ?? 'mention'}</code>
                        {hasRunning ? (
                          <>
                            {' '}
                            <span
                              className="gl-badge blue"
                              style={{ padding: '0 5px', fontSize: '10.5px' }}
                            >
                              {tc('runRunning')}
                            </span>
                          </>
                        ) : null}
                      </>
                    ) : (
                      t('notSubscribed')
                    )
                  ) : (
                    <>
                      {targetAccess ? (
                        <span
                          className={`gl-badge ${roleBadgeClass(targetAccess.roleLabel)}`}
                          style={{ padding: '0 6px', fontSize: '10.5px' }}
                        >
                          {translateRoleLabel(targetAccess.roleLabel, tc)}
                        </span>
                      ) : null}
                      {targetAccess ? ' · ' : ''}
                      {participant?.subscribed ? t('subscribed') : t('notSubscribed')}
                    </>
                  )}
                </span>
              </div>
            ) : null}

            {canEditAgent ? (
              <div className="gl-id-edit-section">
                <button
                  type="button"
                  className="gl-id-edit-toggle"
                  data-testid="agent-profile-edit-toggle"
                  aria-expanded={editOpen}
                  onClick={handleToggleEdit}
                >
                  {editOpen ? (
                    <ChevronDown size={13} aria-hidden="true" />
                  ) : (
                    <ChevronRight size={13} aria-hidden="true" />
                  )}
                  <span>{t('editAgentToggle')}</span>
                </button>
                {editOpen && (
                  <div className="gl-id-edit-panel">
                    <SpawnAgentFields
                      workerAddress={editWorker}
                      onWorkerAddressChange={setEditWorker}
                      workerReadOnly
                      name={editName}
                      onNameChange={setEditName}
                      harnessConfig={editHarness}
                      onHarnessConfigChange={setEditHarness}
                      model={editModel}
                      onModelChange={setEditModel}
                      reasoningEffort={editEffort}
                      onReasoningEffortChange={setEditEffort}
                      sandboxMode={editSandboxMode}
                      onSandboxModeChange={setEditSandboxMode}
                      error={editError}
                    />
                    <div className="gl-id-edit-actions">
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => setEditOpen(false)}
                      >
                        {t('editAgentCancelBtn')}
                      </button>
                      <button
                        type="button"
                        className="btn-sm btn-confirm"
                        disabled={editSaving}
                        onClick={() => void handleSaveAgent()}
                      >
                        {editSaving ? t('editAgentSavingBtn') : t('editAgentSaveBtn')}
                      </button>
                    </div>
                  </div>
                )}
              </div>
            ) : null}
          </div>

          <div className="gl-id-popover-actions">
            <button type="button" className="btn-sm" onClick={handleCopy}>
              {copied ? t('copied') : t('copyAddress')}
            </button>
            {canMention ? (
              <button type="button" className="btn-sm btn-confirm" onClick={handleMention}>
                {t('mentionButton')}
              </button>
            ) : null}
            {info?.kind === 'agent' && !isArchivedAgent ? (
              <button
                type="button"
                className="btn-sm btn-danger-subtle"
                onClick={() => archiveAgent(info.address)}
              >
                {t('archiveAgentBtn')}
              </button>
            ) : null}
          </div>
        </div>
      </div>
    </div>
  );
}
