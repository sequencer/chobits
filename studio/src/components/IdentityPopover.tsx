import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { JSX } from 'react';
import {
  Button,
  IconButton,
  Layer,
  Tag,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Archive,
  Chat,
  Checkmark,
  ChevronDown,
  ChevronRight,
  Close,
  Copy,
  Save,
} from '@carbon/icons-react';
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
import '../features/modals/modals.scss';

function siteStatusIndicatorKind(
  status: SiteInfo['status'],
): 'succeeded' | 'caution-minor' | 'failed' {
  if (status === 'online') return 'succeeded';
  if (status === 'degraded') return 'caution-minor';
  return 'failed';
}

function identityStatusIndicatorKind(
  status: Identity['status'],
): 'succeeded' | 'caution-minor' | 'failed' | 'informative' {
  if (status === 'online') return 'succeeded';
  if (status === 'idle') return 'caution-minor';
  if (status === 'archived') return 'failed';
  return 'informative';
}

function roleTagType(
  roleLabel: ThreadAccessInfo['roleLabel'],
): 'blue' | 'teal' | 'warm-gray' | 'cool-gray' {
  if (roleLabel === 'Creator') return 'blue';
  if (roleLabel === 'Member · Talk' || roleLabel === 'Public · Talk') return 'teal';
  if (roleLabel === 'Member · Read-only') return 'warm-gray';
  return 'cool-gray';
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
    const popW = popoverRef.current?.offsetWidth ?? 520;
    const popH = popoverRef.current?.offsetHeight ?? 280;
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
      model: editModel.trim(),
      reasoningEffort: editEffort,
      sandboxMode: editSandboxMode,
    });
    setEditSaving(false);
    if (res.error) {
      setEditError(res.error);
      return;
    }
    setEditOpen(false);
  };

  const showThreadRow =
    centerView === 'thread' && activeThread !== null && Boolean(viewerAccess?.canRead);
  const canMention =
    !isArchivedAgent &&
    centerView === 'thread' &&
    activeThread !== null &&
    Boolean(viewerAccess?.canTalk);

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
      className="cb-identity-popover"
      role="dialog"
      aria-label={t('popoverAriaLabel')}
      style={{ left: `${pos.left}px`, top: `${pos.top}px` }}
    >
      <Layer withBackground>
        <div className="cb-identity-popover-layout">
          <div className="cb-identity-popover-stage-col">
            {webglFailed ? (
              <div className="cb-identity-popover-fallback">
                <img
                  src={getAvatarDataUri(addr)}
                  alt={formatMentionHandle(addr)}
                  className={`cb-identity-popover-fallback-img${
                    info?.kind === 'agent' ? ' is-agent' : ''
                  }`}
                />
              </div>
            ) : (
              <div ref={stageRef} className="cb-identity-popover-canvas" />
            )}
            {!webglFailed ? (
              <div className="cb-identity-popover-stage-hint">{t('viewerHint')}</div>
            ) : null}
          </div>

          <div className="cb-identity-popover-info">
            <div className="cb-identity-popover-head">
              <div className="cb-identity-popover-title-wrap">
                <div className="cb-identity-popover-title-row">
                  <h3 className="cb-identity-popover-name">{titleText}</h3>
                  {info ? (
                    <>
                      <Tag size="sm" type={info.kind === 'agent' ? 'purple' : 'cool-gray'}>
                        {info.kind === 'agent' ? tc('kindAgent') : tc('kindHuman')}
                      </Tag>
                      <IconIndicator
                        kind={identityStatusIndicatorKind(info.status)}
                        label={translateIdentityStatus(info.status, tc)}
                      />
                      {info.kind === 'human' && (addr === viewer || rawAddr === viewer) ? (
                        <Tag size="sm" type="blue">
                          {t('signedInBadge')}
                        </Tag>
                      ) : null}
                    </>
                  ) : (
                    <Tag size="sm" type="gray">
                      {t('unregisteredBadge')}
                    </Tag>
                  )}
                </div>

                <IdentityBadge address={addr} alwaysFull disablePopover />

                {parsed.uuid ? (
                  <div className="cb-dir-tag-row">
                    <Tag size="sm" type="cool-gray" title={t('uuidBadgeTitle')}>
                      <span className="cb-modal-mono">~{parsed.uuid}</span>
                    </Tag>
                  </div>
                ) : null}
              </div>

              <IconButton
                kind="ghost"
                size="sm"
                label={t('closePopoverAriaLabel')}
                onClick={() => setIdentityPopover(null)}
              >
                <Close size={16} />
              </IconButton>
            </div>

            <dl className="cb-identity-popover-rows">
              <div className="cb-identity-popover-row">
                <dt className="cb-identity-popover-key">{t('roleLabel')}</dt>
                <dd className="cb-identity-popover-val">
                  {info?.role || t('defaultRoleCollaborator')}
                </dd>
              </div>

              {info?.kind === 'agent' ? (
                <div className="cb-identity-popover-row">
                  <dt className="cb-identity-popover-key">{t('harnessLabel')}</dt>
                  <dd className="cb-identity-popover-val">
                    <code className="cb-modal-mono">{info.harness ?? t('unknownValue')}</code>
                    {' · '}
                    {t('modelPrefix')}{' '}
                    <code className="cb-modal-mono">{info.model ?? t('unknownValue')}</code>
                    {info.reasoningEffort ? (
                      <>
                        {' · '}
                        {t('effortPrefix')}{' '}
                        <code className="cb-modal-mono">{info.reasoningEffort}</code>
                      </>
                    ) : null}
                    {info.sandboxMode ? (
                      <>
                        {' · '}
                        {t('permissionPrefix')}{' '}
                        <code className="cb-modal-mono">{info.sandboxMode}</code>
                      </>
                    ) : null}
                  </dd>
                </div>
              ) : null}

              {info?.kind === 'agent' && info.originThreadId ? (
                <div className="cb-identity-popover-row">
                  <dt className="cb-identity-popover-key">{t('createdInLabel')}</dt>
                  <dd className="cb-identity-popover-val">
                    <Button
                      kind="ghost"
                      size="sm"
                      onClick={() => {
                        openThread(info.originThreadId!);
                        setIdentityPopover(null);
                      }}
                    >
                      #{info.originThreadIid ?? '?'}
                      {info.originThreadTitle ? ` · ${info.originThreadTitle}` : ''}
                    </Button>
                  </dd>
                </div>
              ) : null}

              {info?.kind === 'agent' &&
              info.workingThreads &&
              info.workingThreads.length > 0 ? (
                <div className="cb-identity-popover-row">
                  <dt className="cb-identity-popover-key">{t('workingInLabel')}</dt>
                  <dd className="cb-identity-popover-val cb-identity-popover-chips">
                    {info.workingThreads.map((wt) => (
                      <Button
                        key={wt.id}
                        kind="ghost"
                        size="sm"
                        onClick={() => {
                          openThread(wt.id);
                          setIdentityPopover(null);
                        }}
                      >
                        #{wt.iid}
                        {wt.title ? ` ${wt.title}` : ''}
                      </Button>
                    ))}
                  </dd>
                </div>
              ) : null}

              <div className="cb-identity-popover-row">
                <dt className="cb-identity-popover-key">{t('siteLabel')}</dt>
                <dd className="cb-identity-popover-val">
                  {siteInfo ? (
                    <>
                      <div className="cb-dir-tag-row">
                        <strong>{siteInfo.label}</strong>
                        <span className="cb-modal-mono cb-modal-helper">
                          ({siteInfo.id})
                        </span>
                        <IconIndicator
                          kind={siteStatusIndicatorKind(siteInfo.status)}
                          label={translateSiteStatus(siteInfo.status, tc)}
                        />
                      </div>
                      <div className="cb-identity-popover-sub cb-modal-mono">
                        {siteInfo.trustDomain}
                      </div>
                      <div className="cb-identity-popover-sub">
                        {siteInfo.subnet} &middot; {siteInfo.transport}
                      </div>
                    </>
                  ) : (
                    siteId || t('unknownValue')
                  )}
                </dd>
              </div>

              {showThreadRow && activeThread ? (
                <div className="cb-identity-popover-row">
                  <dt className="cb-identity-popover-key">
                    {tc('threadPrefix', { iid: activeThread.iid })}
                  </dt>
                  <dd className="cb-identity-popover-val">
                    {info?.kind === 'agent' ? (
                      participant?.subscribed ? (
                        <div className="cb-dir-tag-row">
                          <span>
                            {t('subscribedWakePrefix')}{' '}
                            <code className="cb-modal-mono">
                              {participant.triggerPolicy ?? 'mention'}
                            </code>
                          </span>
                          {hasRunning ? (
                            <IconIndicator
                              kind="in-progress"
                              label={tc('runRunning')}
                            />
                          ) : null}
                        </div>
                      ) : (
                        t('notSubscribed')
                      )
                    ) : (
                      <div className="cb-dir-tag-row">
                        {targetAccess ? (
                          <Tag size="sm" type={roleTagType(targetAccess.roleLabel)}>
                            {translateRoleLabel(targetAccess.roleLabel, tc)}
                          </Tag>
                        ) : null}
                        <span>
                          {participant?.subscribed ? t('subscribed') : t('notSubscribed')}
                        </span>
                      </div>
                    )}
                  </dd>
                </div>
              ) : null}
            </dl>

            {canEditAgent ? (
              <div className="cb-identity-edit-section">
                <Button
                  kind="ghost"
                  size="sm"
                  data-testid="agent-profile-edit-toggle"
                  aria-expanded={editOpen}
                  renderIcon={editOpen ? ChevronDown : ChevronRight}
                  onClick={handleToggleEdit}
                >
                  {t('editAgentToggle')}
                </Button>

                {editOpen ? (
                  <Layer withBackground className="cb-identity-edit-panel">
                    <SpawnAgentFields
                      workerAddress={editWorker}
                      onWorkerAddressChange={setEditWorker}
                      workerReadOnly
                      name={editName}
                      onNameChange={setEditName}
                      model={editModel}
                      onModelChange={setEditModel}
                      reasoningEffort={editEffort}
                      onReasoningEffortChange={setEditEffort}
                      sandboxMode={editSandboxMode}
                      onSandboxModeChange={setEditSandboxMode}
                      error={editError}
                    />
                    <div className="cb-identity-edit-actions">
                      <Button
                        kind="secondary"
                        size="sm"
                        onClick={() => setEditOpen(false)}
                      >
                        {t('editAgentCancelBtn')}
                      </Button>
                      <Button
                        kind="primary"
                        size="sm"
                        renderIcon={Save}
                        disabled={editSaving}
                        onClick={() => void handleSaveAgent()}
                      >
                        {editSaving ? t('editAgentSavingBtn') : t('editAgentSaveBtn')}
                      </Button>
                    </div>
                  </Layer>
                ) : null}
              </div>
            ) : null}

            <div className="cb-identity-popover-actions">
              <Button
                kind="tertiary"
                size="sm"
                renderIcon={copied ? Checkmark : Copy}
                onClick={handleCopy}
              >
                {copied ? t('copied') : t('copyAddress')}
              </Button>
              {canMention ? (
                <Button
                  kind="primary"
                  size="sm"
                  renderIcon={Chat}
                  onClick={handleMention}
                >
                  {t('mentionButton')}
                </Button>
              ) : null}
              {info?.kind === 'agent' && !isArchivedAgent ? (
                <Button
                  kind="danger--tertiary"
                  size="sm"
                  renderIcon={Archive}
                  onClick={() => archiveAgent(info.address)}
                >
                  {t('archiveAgentBtn')}
                </Button>
              ) : null}
            </div>
          </div>
        </div>
      </Layer>
    </div>
  );
}
