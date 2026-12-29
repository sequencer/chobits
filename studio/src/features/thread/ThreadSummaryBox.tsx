import { memo, useEffect, useMemo, useRef, useState } from 'react';
import { Button, InlineNotification, Layer, TextArea, Tile } from '@carbon/react';
import { FastIconButton as IconButton, FastTag as Tag } from '../../components/FastCarbon';
import { AiGenerate, Checkmark, ChevronDown, ChevronUp, Edit, Renew } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatVisibleAddress, formatVisibleName, prettifyComposerChange, prettifyComposerText } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { MarkdownBody, extractSiteFromAddress } from '../../lib/markdownRenderer';
import {
  AUTO_SUMMARY_SETTLE_MS, computeSummaryRefreshAnchor, hasActiveThreadTurn,
  isThreadSummaryRefreshing, resolveEffectiveSummaryAgent,
} from '../../lib/threadSummaryController';
import type { Thread } from '../../types/models';
import './thread.scss';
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
  const isTurnActive = useMemo(() => hasActiveThreadTurn(thread, executionHolds), [thread, executionHolds]);
  const refreshAnchorSeq = useMemo(
    () => computeSummaryRefreshAnchor(thread, identities, executionHolds),
    [thread, identities, executionHolds],
  );

  const [isEditing, setIsEditing] = useState(false);
  const [isCollapsed, setIsCollapsed] = useState(false);
  const [draftSummary, setDraftSummary] = useState(() => prettifyComposerText(thread.summary));
  const [pickerOpen, setPickerOpen] = useState(false);
  const [summaryError, setSummaryError] = useState<string | null>(null);
  const [savingSummary, setSavingSummary] = useState(false);
  const pickerRef = useRef<HTMLDivElement | null>(null);
  const lastAutoKeyRef = useRef<string | null>(null);
  const activeThreadIdRef = useRef(thread.id);

  useEffect(() => {
    activeThreadIdRef.current = thread.id;
    setSummaryError(null);
    setSavingSummary(false);
  }, [thread.id]);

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
  const isRefreshing = useMemo(() => isThreadSummaryRefreshing(thread), [thread]);

  useEffect(() => {
    if (!canTalk || isEditing || isRefreshing || refreshAnchorSeq === null) return;
    const triggerKey = `${thread.id}:${refreshAnchorSeq}`;
    if (lastAutoKeyRef.current === triggerKey) return;
    const timer = window.setTimeout(() => { lastAutoKeyRef.current = triggerKey; void actions.refreshThreadSummary(thread.id); }, AUTO_SUMMARY_SETTLE_MS);
    return () => window.clearTimeout(timer);
  }, [actions, canTalk, isEditing, isRefreshing, refreshAnchorSeq, thread.id]);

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
  const updatedLabel = thread.summaryUpdatedAt ? formatLocalDateTime(thread.summaryUpdatedAt) : '';
  const summaryIsStale =
    typeof thread.summaryRevision === 'number' &&
    typeof thread.revision === 'number' &&
    thread.revision > thread.summaryRevision;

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
    <Layer className="cb-summary-layer">
      <Tile className={`cb-summary-box${!isEditing && isCollapsed ? ' is-collapsed' : ''}`}>
        <div className="cb-summary-head">
          <div className="cb-summary-head-left">
            <strong className="cb-summary-heading">{t('summaryTitle')}</strong>
            <span className="cb-summary-badge">{isRefreshing ? t('summaryRefreshingBadge') : t('summaryAutoBadge')}</span>
            {typeof thread.summaryRevision === 'number' && (
              <Tag type="cool-gray" size="sm">{t('summaryRevisionLabel', { rev: thread.summaryRevision })}</Tag>
            )}
            {summaryIsStale && (
              <Tag type="warm-gray" size="sm">{t('summaryStaleTag')}</Tag>
            )}
            {updatedLabel && <span className="cb-summary-updated">{t('summaryUpdatedAt', { time: updatedLabel })}</span>}
          </div>
          <div className="cb-summary-head-actions">
            {canTalk && (
              <>
                <IconButton kind="ghost" size="sm" disabled={isRefreshing} label={t('summaryRefresh')} onClick={() => void handleManualRefresh()}><Renew size={16} /></IconButton>
                <IconButton
                  kind={isEditing ? 'tertiary' : 'ghost'} size="sm" disabled={savingSummary} label={isEditing ? t('summaryEditing') : t('summaryEdit')} aria-pressed={isEditing}
                  onClick={() => { setSummaryError(null); if (!isEditing) { setDraftSummary(prettifyComposerText(thread.summary)); setIsCollapsed(false); } setIsEditing((prev) => !prev); }}
                ><Edit size={16} /></IconButton>
              </>
            )}
            <IconButton kind="ghost" size="sm" label={isCollapsed ? t('summaryExpand') : t('summaryCollapse')} aria-expanded={!isCollapsed} onClick={() => setIsCollapsed((prev) => !prev)}>
              {isCollapsed ? <ChevronDown size={16} /> : <ChevronUp size={16} />}
            </IconButton>
          </div>
        </div>

        {summaryError && (
          <InlineNotification
            kind="error"
            lowContrast
            title={tc('errorTitle')}
            subtitle={summaryError}
            onCloseButtonClick={() => setSummaryError(null)}
          />
        )}

        {isEditing && canTalk ? (
          <div className="cb-summary-editor">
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
        ) : !isCollapsed && (
          <div className="cb-summary-body">
            {thread.summary.trim() ? (
              <MarkdownBody
                text={thread.summary}
                authorSite={thread.summaryAuthor ? (getIdentity(thread.summaryAuthor)?.site ?? extractSiteFromAddress(thread.summaryAuthor)) : null}
                localSite={localSite}
                onOpenFile={(path) => actions.openAttachmentInEditor(thread.id, path)}
                onJumpSeq={(seq) => actions.openThread(thread.id, seq)}
              />
            ) : (
              <span className="cb-summary-empty">{isTurnActive || isRefreshing ? t('summaryWaitingForTurn') : t('summaryAutoEmptyHint')}</span>
            )}
          </div>
        )}

        {(isEditing || !isCollapsed) && (
          <div className="cb-summary-footer">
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
        )}
      </Tile>
    </Layer>
  );
});
