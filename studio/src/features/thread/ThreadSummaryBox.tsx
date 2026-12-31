import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { Button, InlineLoading, InlineNotification, TextArea } from '@carbon/react';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { AiGenerate, Checkmark, ChevronDown, ChevronRight, Edit, Renew } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatVisibleAddress, formatVisibleName, prettifyComposerChange, prettifyComposerText, stripAddressUuids } from '../../lib/identityPrettifier';
import { formatLocalTime } from '../../lib/localTime';
import { RunProblem } from '../../components/RunProblem';
import { latestSummaryProblem, summarizeRunActivity } from '../../lib/runStatus';
import { threadActivity } from '../../lib/threadActivity';
import { MarkdownBody, extractSiteFromAddress } from '../../lib/markdownRenderer';
import {
  computeAutoSummaryDelayMs, computeSummaryRefreshAnchor,
  resolveEffectiveSummaryAgent, setAutoSummaryPreference, useAutoSummaryPreference,
} from '../../lib/threadSummaryController';
import type { Thread } from '../../types/models';
import './thread.scss';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-form-controls.scss';

export interface ThreadSummaryBoxProps { thread: Thread; }

export const ThreadSummaryBox = memo(function ThreadSummaryBox({ thread }: ThreadSummaryBoxProps) {
  const actions = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const { viewer, identities, executionHolds, canTalk, canAdmin, getIdentity } = useStudioSelector((s) => {
    const access = s.getThreadAccess(thread);
    return {
      viewer: s.viewer,
      identities: s.identities, executionHolds: s.executionHolds, getIdentity: s.getIdentity,
      canTalk: access.canTalk, canAdmin: access.canAdmin,
    };
  }, shallowEqual);
  const localSite = getIdentity(viewer)?.site ?? extractSiteFromAddress(viewer);

  // Store selectors also run for unrelated interactions such as choosing a reply.
  const { mode: summaryMode, address: summaryAddr } = useMemo(
    () => resolveEffectiveSummaryAgent(thread, identities),
    [thread, identities],
  );
  const effectiveName = summaryAddr ? getIdentity(summaryAddr)?.name || formatVisibleName(summaryAddr) : '';
  const refreshAnchorSeq = useMemo(
    () => computeSummaryRefreshAnchor(thread, identities, executionHolds),
    [thread, identities, executionHolds],
  );

  const [isExpanded, setIsExpanded] = useState(false);
  const [isEditing, setIsEditing] = useState(false);
  const [draftSummary, setDraftSummary] = useState(() => prettifyComposerText(thread.summary));
  const [pickerOpen, setPickerOpen] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [savingSummary, setSavingSummary] = useState(false);
  const [awayMs, setAwayMs] = useState(0);
  const autoSummaryEnabled = useAutoSummaryPreference(viewer);
  const pickerRef = useRef<HTMLDivElement | null>(null);
  const lastAutoKeyRef = useRef<string | null>(null);
  const hiddenSinceRef = useRef<number | null>(null);
  const activeThreadIdRef = useRef(thread.id);

  useEffect(() => {
    activeThreadIdRef.current = thread.id;
    setSummaryError(null);
    setSavingSummary(false);
    setAwayMs(0);
  }, [thread.id]);

  useEffect(() => {
    const onVisibilityChange = () => {
      if (document.visibilityState === 'hidden') {
        hiddenSinceRef.current = Date.now();
      } else if (hiddenSinceRef.current !== null) {
        setAwayMs(Date.now() - hiddenSinceRef.current);
        hiddenSinceRef.current = null;
      }
    };
    const onBlur = () => {
      if (hiddenSinceRef.current === null) hiddenSinceRef.current = Date.now();
    };
    const onFocus = () => {
      if (hiddenSinceRef.current !== null) {
        setAwayMs(Date.now() - hiddenSinceRef.current);
        hiddenSinceRef.current = null;
      }
    };
    document.addEventListener('visibilitychange', onVisibilityChange);
    window.addEventListener('blur', onBlur);
    window.addEventListener('focus', onFocus);
    return () => {
      document.removeEventListener('visibilitychange', onVisibilityChange);
      window.removeEventListener('blur', onBlur);
      window.removeEventListener('focus', onFocus);
    };
  }, []);

  const localActiveAgents = useMemo(() => {
    const hostLower = thread.hostSite.toLowerCase();
    return identities.filter(
      (id) =>
        id.kind === 'agent' &&
        !id.archived &&
        id.status !== 'archived' &&
        (!hostLower || !id.site || id.site.toLowerCase() === hostLower) &&
        (!id.originThreadId || id.originThreadId === thread.id),
    );
  }, [identities, thread.hostSite, thread.id]);
  const { summaryRun } = threadActivity(thread.items);
  const summaryProblem = useMemo(() => latestSummaryProblem(thread.items), [thread.items]);
  const isRefreshing = summaryRun !== null;
  const activity = summaryRun && summarizeRunActivity(summaryRun);
  const eventTime = formatLocalTime(activity?.activeStep?.time || summaryRun?.startedAt);
  const currentEvent = activity?.activeSummary || activity?.activeStep?.detail ||
    (summaryRun?.deliveryStage === 'queued' ? t('silentStageQueued')
      : summaryRun?.deliveryStage === 'claimed' ? t('silentStageClaimed')
      : summaryRun?.deliveryStage === 'reconciling' ? t('silentStageReconciling')
      : summaryRun?.summary || t('summaryWaitingForEvent'));

  useEffect(() => {
    if (!autoSummaryEnabled || !canTalk || isEditing || isRefreshing || !summaryAddr || refreshAnchorSeq === null) return;
    const triggerKey = `${thread.id}:${refreshAnchorSeq}`;
    if (lastAutoKeyRef.current === triggerKey) return;
    const delayMs = computeAutoSummaryDelayMs(thread, { isExpanded, awayMs });
    const timer = window.setTimeout(() => {
      lastAutoKeyRef.current = triggerKey;
      void actions.refreshThreadSummary(thread.id);
    }, delayMs);
    return () => window.clearTimeout(timer);
  }, [actions, autoSummaryEnabled, awayMs, canTalk, isEditing, isExpanded, isRefreshing, refreshAnchorSeq, summaryAddr, thread]);

  useEffect(() => {
    if (!pickerOpen) return;
    const onDown = (e: MouseEvent) => { if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) setPickerOpen(false); };
    const onKey = (e: KeyboardEvent) => { if (e.key === 'Escape') setPickerOpen(false); };
    document.addEventListener('mousedown', onDown);
    document.addEventListener('keydown', onKey);
    return () => { document.removeEventListener('mousedown', onDown); document.removeEventListener('keydown', onKey); };
  }, [pickerOpen]);

  const isAuto = summaryMode === 'auto';
  const pillLabel = isAuto ? (effectiveName ? t('summaryAutoAgentPill', { agent: effectiveName }) : t('summaryAutoIdlePill')) : effectiveName;
  const canConfigure = canAdmin && localActiveAgents.length > 0;
  const hasSummary = Boolean(thread.summary.trim());
  const panelId = `thread-summary-panel-${thread.id}`;
  const showEditor = isExpanded && isEditing && canTalk;
  const showBody = isExpanded && !showEditor && hasSummary;
  const showEmpty = isExpanded && !showEditor && !hasSummary && !summaryRun;
  const hasPanel = showEditor || showBody || showEmpty;

  const handleToggleExpanded = () => {
    if (savingSummary) return;
    if (isExpanded && isEditing) setIsEditing(false);
    setIsExpanded((prev) => !prev);
  };
  const handleManualRefresh = async () => {
    const reqThreadId = thread.id;
    setSummaryError(null);
    const res = await actions.refreshThreadSummary(reqThreadId);
    if (activeThreadIdRef.current === reqThreadId && res.error) {
      setSummaryError(res.error);
    }
  };

  const handleSaveSummary = async () => {
    if (savingSummary) return;
    const reqThreadId = thread.id;
    setSavingSummary(true);
    setSummaryError(null);
    const res = await actions.updateThreadSummaryManual(reqThreadId, draftSummary);
    if (activeThreadIdRef.current !== reqThreadId) return;
    setSavingSummary(false);
    if (res.error) {
      setSummaryError(res.error);
      return;
    }
    setIsEditing(false);
  };

  const handleSelectSummaryAgent = async (agentAddress: string | null) => {
    const reqThreadId = thread.id;
    setPickerOpen(false);
    setSummaryError(null);
    const res = await actions.setThreadSummaryAgent(reqThreadId, agentAddress);
    if (activeThreadIdRef.current === reqThreadId && res.error) {
      setSummaryError(res.error);
    }
  };

  return (
    <section className={`cb-summary-box${isExpanded ? '' : ' is-collapsed'}`}>
      <div className="cb-summary-head">
        <h2 className="cb-summary-heading">
          <button
            type="button"
            className="cb-summary-toggle"
            aria-expanded={isExpanded}
            aria-controls={hasPanel ? panelId : undefined}
            title={isExpanded ? t('summaryCollapse') : t('summaryExpand')}
            onClick={handleToggleExpanded}
          >
            {isExpanded ? <ChevronDown size={16} aria-hidden="true" /> : <ChevronRight size={16} aria-hidden="true" />}
            <span>{t('summaryTitle')}</span>
          </button>
        </h2>
        <div className="cb-summary-head-actions">
          {canTalk && (
            <>
              <button
                type="button"
                role="switch"
                aria-checked={autoSummaryEnabled}
                aria-label={t('summaryAutoToggleAria')}
                title={autoSummaryEnabled ? t('summaryAutoToggleTitleOn') : t('summaryAutoToggleTitleOff')}
                className={`cb-summary-auto-switch${autoSummaryEnabled ? ' is-on' : ' is-off'}`}
                onClick={() => setAutoSummaryPreference(viewer, !autoSummaryEnabled)}
              >
                <span className="cb-summary-auto-dot" aria-hidden="true" />
                <span>{autoSummaryEnabled ? t('summaryAutoToggleLabelOn') : t('summaryAutoToggleLabelOff')}</span>
              </button>
              <IconButton kind="ghost" size="sm" disabled={isRefreshing} label={t('summaryRefresh')} onClick={() => void handleManualRefresh()}><Renew size={16} /></IconButton>
              <IconButton
                kind={isEditing ? 'tertiary' : 'ghost'} size="sm" disabled={savingSummary} label={isEditing ? t('summaryEditing') : t('summaryEdit')} aria-pressed={isEditing}
                onClick={() => { setSummaryError(null); if (!isEditing) { setDraftSummary(prettifyComposerText(thread.summary)); setIsExpanded(true); } setIsEditing((prev) => !prev); }}
              ><Edit size={16} /></IconButton>
            </>
          )}
          <div className="cb-summary-agent-picker" ref={pickerRef}>
            <button
              type="button" className={`cb-summary-agent-trigger is-selected${isAuto ? ' is-auto' : ''}`} disabled={!canConfigure}
              title={canConfigure ? t('summaryChangeAgentTitle') : summaryAddr ? formatVisibleAddress(summaryAddr) : pillLabel}
              aria-haspopup={canConfigure ? 'listbox' : undefined} aria-expanded={canConfigure ? pickerOpen : undefined}
              aria-label={canConfigure ? t('summaryPickerAria') : pillLabel} onClick={() => canConfigure && setPickerOpen((prev) => !prev)}
            >
              {summaryAddr ? <Avatar address={summaryAddr} size="xs" disablePopover /> : <AiGenerate size={16} aria-hidden="true" />}
              <span className="cb-summary-agent-name">{pillLabel}</span>
              {canConfigure && <ChevronDown size={16} aria-hidden="true" />}
            </button>

            {pickerOpen && canConfigure && (
              <div className="cb-summary-agent-menu" role="listbox" aria-label={t('summaryPickerAria')}>
                <button type="button" role="option" aria-selected={isAuto} className={`cb-summary-agent-option${isAuto ? ' is-active' : ''}`} onClick={() => { if (!isAuto) void handleSelectSummaryAgent(null); else setPickerOpen(false); }}>
                  <AiGenerate size={16} aria-hidden="true" />
                  <span className="cb-summary-agent-name">{t('summaryAutoFollowOption')}</span>
                  {isAuto && <Checkmark size={16} aria-hidden="true" />}
                </button>
                <div className="cb-summary-agent-sep" role="separator" />
                {localActiveAgents.map((agent) => {
                  const isCurrent = !isAuto && agent.address === thread.summaryAgent;
                  return (
                    <button key={agent.address} type="button" role="option" aria-selected={isCurrent} className={`cb-summary-agent-option${isCurrent ? ' is-active' : ''}`} title={formatVisibleAddress(agent.address)} onClick={() => void handleSelectSummaryAgent(agent.address)}>
                      <Avatar address={agent.address} size="xs" disablePopover />
                      <span className="cb-summary-agent-name">{agent.name || formatVisibleName(agent.address)}</span>
                      {agent.model && !isCurrent && <span className="cb-summary-agent-meta">{agent.model}</span>}
                      {isCurrent && <Checkmark size={16} aria-hidden="true" />}
                    </button>
                  );
                })}
              </div>
            )}
          </div>
        </div>
      </div>

      {summaryRun && (
        <div className="cb-summary-progress" role="status">
          <InlineLoading description={t('summaryRefreshing')} />
          <span>{eventTime && `${eventTime} · `}{stripAddressUuids(currentEvent)}</span>
        </div>
      )}

      {summaryProblem && !isRefreshing && (
        <div className="cb-summary-body">
          <RunProblem run={summaryProblem} />
          <Button kind="ghost" size="sm" onClick={() => actions.openRunInspector(summaryProblem.runId, thread.id)}>
            {t('inspectRun')}
          </Button>
        </div>
      )}

      {summaryError && (
        <InlineNotification
          kind="error"
          lowContrast
          title={tc('errorTitle')}
          subtitle={summaryError}
          onCloseButtonClick={() => setSummaryError(null)}
        />
      )}

      {showEditor ? (
        <div id={panelId} className="cb-summary-editor">
          <TextArea
            id={`thread-summary-${thread.id}`} labelText={t('summaryTitle')} hideLabel rows={5}
            disabled={savingSummary}
            value={draftSummary} placeholder={t('summaryPlaceholder')}
            onChange={(e) => {
              const el = e.currentTarget;
              const p = prettifyComposerChange(e.target.value, el.selectionStart ?? e.target.value.length);
              setDraftSummary(p.value);
              if (p.value !== e.target.value) window.requestAnimationFrame(() => el.setSelectionRange(p.cursor, p.cursor));
            }}
          />
          <div className="cb-summary-editor-actions">
            <Button kind="secondary" size="sm" disabled={savingSummary} onClick={() => { setSummaryError(null); setIsEditing(false); }}>{tc('cancel')}</Button>
            <Button kind="primary" size="sm" disabled={savingSummary} onClick={() => void handleSaveSummary()}>{t('summarySaveContext')}</Button>
          </div>
        </div>
      ) : showBody ? (
        <div id={panelId} className="cb-summary-body">
          <MarkdownBody
            text={thread.summary}
            authorSite={thread.summaryAuthor ? (getIdentity(thread.summaryAuthor)?.site ?? extractSiteFromAddress(thread.summaryAuthor)) : null}
            localSite={localSite}
            onOpenFile={(path) => actions.openAttachmentInEditor(thread.id, path)}
            onJumpSeq={(seq) => actions.openThread(thread.id, seq)}
          />
        </div>
      ) : showEmpty && (
        <p id={panelId} className="cb-summary-empty">{t('summaryEmpty')}</p>
      )}
    </section>
  );
});
