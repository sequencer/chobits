import { useEffect, useMemo, useRef, useState } from 'react';
import {
  Button,
  IconButton,
  Layer,
  TextArea,
  Tile,
} from '@carbon/react';
import {
  AiGenerate,
  Checkmark,
  ChevronDown,
  ChevronUp,
  Edit,
  Renew,
} from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatVisibleAddress,
  formatVisibleName,
  prettifyComposerChange,
  prettifyComposerText,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { MarkdownBody } from '../../lib/markdownLite';
import {
  AUTO_SUMMARY_SETTLE_MS,
  computeSummaryRefreshAnchor,
  hasActiveThreadTurn,
  isThreadSummaryRefreshing,
  resolveEffectiveSummaryAgent,
} from '../../lib/threadSummaryController';
import type { Thread } from '../../types/models';
import './thread.scss';

export interface ThreadSummaryBoxProps {
  thread: Thread;
}

export function ThreadSummaryBox({ thread }: ThreadSummaryBoxProps) {
  const {
    identities,
    mailHolds,
    getIdentity,
    getThreadAccess,
    setThreadSummaryAgent,
    refreshThreadSummary,
    updateThreadSummaryManual,
    openAttachmentInEditor,
    openThread,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const access = getThreadAccess(thread);
  const [isEditing, setIsEditing] = useState(false);
  const [isCollapsed, setIsCollapsed] = useState(false);
  const [draftSummary, setDraftSummary] = useState(() =>
    prettifyComposerText(thread.summary),
  );
  const [pickerOpen, setPickerOpen] = useState(false);
  const pickerRef = useRef<HTMLDivElement | null>(null);
  const lastAutoTriggeredKeyRef = useRef<string | null>(null);

  const localActiveAgents = useMemo(() => {
    const hostLower = thread.hostSite.toLowerCase();
    return identities.filter(
      (id) =>
        id.kind === 'agent' &&
        !id.archived &&
        id.status !== 'archived' &&
        (!hostLower || !id.site || id.site.toLowerCase() === hostLower),
    );
  }, [identities, thread.hostSite]);

  const resolvedSummary = useMemo(
    () => resolveEffectiveSummaryAgent(thread, identities),
    [identities, thread],
  );
  const isRefreshing = useMemo(() => isThreadSummaryRefreshing(thread), [thread]);
  const isTurnActive = useMemo(
    () => hasActiveThreadTurn(thread, mailHolds),
    [mailHolds, thread],
  );
  const refreshAnchorSeq = useMemo(
    () => computeSummaryRefreshAnchor(thread, identities, mailHolds),
    [identities, mailHolds, thread],
  );

  useEffect(() => {
    setIsEditing(false);
    setDraftSummary(prettifyComposerText(thread.summary));
    setPickerOpen(false);
  }, [thread.id]);

  // Oh My Pi `ComposerPredictionController`-style settled side-turn trigger:
  // once active turns settle and a new post anchor is uncovered, fire one
  // background `/btw` summary refresh and cancel immediately if new work starts.
  useEffect(() => {
    if (!access.canTalk || isEditing || isRefreshing || refreshAnchorSeq === null) {
      return;
    }
    const triggerKey = `${thread.id}:${refreshAnchorSeq}`;
    if (lastAutoTriggeredKeyRef.current === triggerKey) {
      return;
    }
    const timer = window.setTimeout(() => {
      lastAutoTriggeredKeyRef.current = triggerKey;
      refreshThreadSummary(thread.id);
    }, AUTO_SUMMARY_SETTLE_MS);
    return () => {
      window.clearTimeout(timer);
    };
  }, [
    access.canTalk,
    isEditing,
    isRefreshing,
    refreshAnchorSeq,
    refreshThreadSummary,
    thread.id,
  ]);

  useEffect(() => {
    if (!pickerOpen) return;
    const handlePointerDown = (e: MouseEvent) => {
      if (pickerRef.current && !pickerRef.current.contains(e.target as Node)) {
        setPickerOpen(false);
      }
    };
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        setPickerOpen(false);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('mousedown', handlePointerDown);
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [pickerOpen]);

  const renderAgentPicker = () => {
    const isAuto = resolvedSummary.mode === 'auto';
    const effectiveAddr = resolvedSummary.address;
    const effectiveInfo = effectiveAddr ? getIdentity(effectiveAddr) : null;
    const effectiveName = effectiveAddr
      ? effectiveInfo?.name || formatVisibleName(effectiveAddr)
      : '';
    const pillLabel = isAuto
      ? effectiveName
        ? t('summaryAutoAgentPill', { agent: effectiveName })
        : t('summaryAutoIdlePill')
      : effectiveName;
    const canConfigure = access.canTalk && localActiveAgents.length > 0;

    return (
      <div className="cb-summary-agent-picker" ref={pickerRef}>
        <button
          type="button"
          className={`cb-summary-agent-trigger is-selected${isAuto ? ' is-auto' : ''}`}
          disabled={!canConfigure}
          title={
            canConfigure
              ? t('summaryChangeAgentTitle')
              : effectiveAddr
                ? formatVisibleAddress(effectiveAddr)
                : pillLabel
          }
          aria-haspopup={canConfigure ? 'listbox' : undefined}
          aria-expanded={canConfigure ? pickerOpen : undefined}
          aria-label={canConfigure ? t('summaryPickerAria') : pillLabel}
          onClick={() => {
            if (canConfigure) {
              setPickerOpen((prev) => !prev);
            }
          }}
        >
          {effectiveAddr ? (
            <Avatar address={effectiveAddr} size="xs" disablePopover />
          ) : (
            <AiGenerate size={16} aria-hidden="true" />
          )}
          <span className="cb-summary-agent-name">{pillLabel}</span>
          {canConfigure && <ChevronDown size={16} aria-hidden="true" />}
        </button>

        {pickerOpen && canConfigure && (
          <div
            className="cb-summary-agent-menu"
            role="listbox"
            aria-label={t('summaryPickerAria')}
          >
            <button
              type="button"
              role="option"
              aria-selected={isAuto}
              className={`cb-summary-agent-option${isAuto ? ' is-active' : ''}`}
              onClick={() => {
                if (!isAuto) {
                  setThreadSummaryAgent(thread.id, null);
                }
                setPickerOpen(false);
              }}
            >
              <AiGenerate size={16} aria-hidden="true" />
              <span className="cb-summary-agent-name">
                {t('summaryAutoFollowOption')}
              </span>
              {isAuto && <Checkmark size={16} aria-hidden="true" />}
            </button>
            <div className="cb-summary-agent-sep" role="separator" />
            {localActiveAgents.map((agent) => {
              const isCurrent = !isAuto && agent.address === thread.summaryAgent;
              const agentLabel = agent.name || formatVisibleName(agent.address);
              return (
                <button
                  key={agent.address}
                  type="button"
                  role="option"
                  aria-selected={isCurrent}
                  className={`cb-summary-agent-option${isCurrent ? ' is-active' : ''}`}
                  title={formatVisibleAddress(agent.address)}
                  onClick={() => {
                    setThreadSummaryAgent(thread.id, agent.address);
                    setPickerOpen(false);
                  }}
                >
                  <Avatar address={agent.address} size="xs" disablePopover />
                  <span className="cb-summary-agent-name">{agentLabel}</span>
                  {agent.model && !isCurrent && (
                    <span className="cb-summary-agent-meta">{agent.model}</span>
                  )}
                  {isCurrent && <Checkmark size={16} aria-hidden="true" />}
                </button>
              );
            })}
          </div>
        )}
      </div>
    );
  };

  const updatedLabel = thread.summaryUpdatedAt
    ? formatLocalDateTime(thread.summaryUpdatedAt)
    : '';

  return (
    <Layer className="cb-summary-layer">
      <Tile
        className={`cb-summary-box${!isEditing && isCollapsed ? ' is-collapsed' : ''}`}
      >
        <div className="cb-summary-head">
          <div className="cb-summary-head-left">
            <strong className="cb-summary-heading">{t('summaryTitle')}</strong>
            <span className="cb-summary-badge">
              {isRefreshing ? t('summaryRefreshingBadge') : t('summaryAutoBadge')}
            </span>
            {updatedLabel && (
              <span className="cb-summary-updated">
                {t('summaryUpdatedAt', { time: updatedLabel })}
              </span>
            )}
          </div>

          <div className="cb-summary-head-actions">
            {access.canTalk && (
              <IconButton
                kind="ghost"
                size="sm"
                disabled={isRefreshing}
                label={t('summaryRefresh')}
                onClick={() => refreshThreadSummary(thread.id)}
              >
                <Renew size={16} />
              </IconButton>
            )}
            {access.canTalk && (
              <IconButton
                kind={isEditing ? 'tertiary' : 'ghost'}
                size="sm"
                label={isEditing ? t('summaryEditing') : t('summaryEdit')}
                aria-pressed={isEditing}
                onClick={() => {
                  if (!isEditing) {
                    setDraftSummary(prettifyComposerText(thread.summary));
                    setIsCollapsed(false);
                  }
                  setIsEditing((prev) => !prev);
                }}
              >
                <Edit size={16} />
              </IconButton>
            )}
            <IconButton
              kind="ghost"
              size="sm"
              label={isCollapsed ? t('summaryExpand') : t('summaryCollapse')}
              aria-expanded={!isCollapsed}
              onClick={() => setIsCollapsed((prev) => !prev)}
            >
              {isCollapsed ? <ChevronDown size={16} /> : <ChevronUp size={16} />}
            </IconButton>
          </div>
        </div>

        {isEditing && access.canTalk ? (
          <div className="cb-summary-editor">
            <TextArea
              id={`thread-summary-${thread.id}`}
              labelText={t('summaryTitle')}
              hideLabel
              rows={5}
              value={draftSummary}
              onChange={(e) => {
                const targetEl = e.currentTarget;
                const rawCursor = targetEl.selectionStart ?? e.target.value.length;
                const prettified = prettifyComposerChange(e.target.value, rawCursor);
                setDraftSummary(prettified.value);
                if (prettified.value !== e.target.value) {
                  window.requestAnimationFrame(() => {
                    targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
                  });
                }
              }}
              placeholder={t('summaryPlaceholder')}
            />
            <div className="cb-summary-editor-actions">
              <Button
                kind="secondary"
                size="sm"
                onClick={() => setIsEditing(false)}
              >
                {tc('cancel')}
              </Button>
              <Button
                kind="primary"
                size="sm"
                onClick={() => {
                  updateThreadSummaryManual(thread.id, draftSummary);
                  setIsEditing(false);
                }}
              >
                {t('summarySaveContext')}
              </Button>
            </div>
          </div>
        ) : (
          !isCollapsed && (
            <div className="cb-summary-body">
              {thread.summary.trim() ? (
                <MarkdownBody
                  text={thread.summary}
                  onOpenFile={(path) => openAttachmentInEditor(thread.id, path)}
                  onJumpSeq={(seq) => openThread(thread.id, seq)}
                />
              ) : (
                <span className="cb-summary-empty">
                  {isTurnActive || isRefreshing
                    ? t('summaryWaitingForTurn')
                    : t('summaryAutoEmptyHint')}
                </span>
              )}
            </div>
          )
        )}

        {(isEditing || !isCollapsed) && (
          <div className="cb-summary-footer">{renderAgentPicker()}</div>
        )}
      </Tile>
    </Layer>
  );
}
