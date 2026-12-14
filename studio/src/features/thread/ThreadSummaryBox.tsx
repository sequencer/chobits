import { useEffect, useRef, useState } from 'react';
import { Check, ChevronDown, ChevronUp, Pencil, RefreshCw, Sparkles, XCircle } from 'lucide-react';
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
import type { Thread } from '../../types/models';

export interface ThreadSummaryBoxProps {
  thread: Thread;
}

export function ThreadSummaryBox({ thread }: ThreadSummaryBoxProps) {
  const {
    identities,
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
  const [draftSummary, setDraftSummary] = useState(() => prettifyComposerText(thread.summary));
  const [pickerOpen, setPickerOpen] = useState(false);
  const pickerRef = useRef<HTMLDivElement | null>(null);

  const allAgents = identities.filter(
    (id) => id.kind === 'agent' && !id.archived && id.status !== 'archived',
  );

  useEffect(() => {
    setIsEditing(false);
    setDraftSummary(prettifyComposerText(thread.summary));
    setPickerOpen(false);
  }, [thread.id]);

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

  const renderAgentPicker = (variant: 'unconfigured' | 'selected') => {
    if (variant === 'unconfigured') {
      if (!access.canTalk || allAgents.length === 0) {
        return <span className="gl-summary-unconfigured-readonly">{t('summaryNotConfigured')}</span>;
      }
      return (
        <div className="gl-summary-agent-picker" ref={pickerRef}>
          <button
            type="button"
            className="gl-summary-agent-btn is-unconfigured"
            aria-haspopup="listbox"
            aria-expanded={pickerOpen}
            aria-label={t('summaryPickerAria')}
            onClick={() => setPickerOpen((prev) => !prev)}
          >
            <Sparkles size={12} aria-hidden="true" />
            <span>{t('summarySelectAgentBtn')}</span>
            <ChevronDown
              size={12}
              className={`gl-agent-dropdown-chevron${pickerOpen ? ' is-open' : ''}`}
              aria-hidden="true"
            />
          </button>

          {pickerOpen && (
            <div className="gl-summary-agent-menu" role="listbox" aria-label={t('summaryPickerAria')}>
              {allAgents.map((agent) => {
                const agentLabel = agent.name || formatVisibleName(agent.address);
                return (
                  <button
                    key={agent.address}
                    type="button"
                    role="option"
                    aria-selected={false}
                    className="gl-summary-agent-option"
                    title={formatVisibleAddress(agent.address)}
                    onClick={() => {
                      setThreadSummaryAgent(thread.id, agent.address);
                      setPickerOpen(false);
                    }}
                  >
                    <Avatar address={agent.address} size="xs" disablePopover />
                    <span className="gl-summary-agent-name">{agentLabel}</span>
                    {agent.model && <span className="gl-summary-agent-meta">{agent.model}</span>}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      );
    }

    const currentAddr = thread.summaryAgent;
    if (!currentAddr) return null;
    const selectedInfo = getIdentity(currentAddr);
    const selectedLabel = selectedInfo?.name || formatVisibleName(currentAddr);
    const canConfigure = access.canTalk && allAgents.length > 0;

    return (
      <div className="gl-summary-agent-picker" ref={pickerRef}>
        <button
          type="button"
          className="gl-summary-agent-btn is-selected"
          disabled={!canConfigure}
          title={canConfigure ? t('summaryChangeAgentTitle') : formatVisibleAddress(currentAddr)}
          aria-haspopup={canConfigure ? 'listbox' : undefined}
          aria-expanded={canConfigure ? pickerOpen : undefined}
          aria-label={canConfigure ? t('summaryPickerAria') : selectedLabel}
          onClick={() => {
            if (canConfigure) {
              setPickerOpen((prev) => !prev);
            }
          }}
        >
          <Avatar address={currentAddr} size="xs" disablePopover />
          <span className="gl-summary-agent-name">{selectedLabel}</span>
          {canConfigure && (
            <ChevronDown
              size={12}
              className={`gl-agent-dropdown-chevron${pickerOpen ? ' is-open' : ''}`}
              aria-hidden="true"
            />
          )}
        </button>

        {pickerOpen && canConfigure && (
          <div className="gl-summary-agent-menu" role="listbox" aria-label={t('summaryPickerAria')}>
            {allAgents.map((agent) => {
              const isCurrent = agent.address === currentAddr;
              const agentLabel = agent.name || formatVisibleName(agent.address);
              return (
                <button
                  key={agent.address}
                  type="button"
                  role="option"
                  aria-selected={isCurrent}
                  className={`gl-summary-agent-option${isCurrent ? ' is-active' : ''}`}
                  title={formatVisibleAddress(agent.address)}
                  onClick={() => {
                    setThreadSummaryAgent(thread.id, agent.address);
                    setPickerOpen(false);
                  }}
                >
                  <Avatar address={agent.address} size="xs" disablePopover />
                  <span className="gl-summary-agent-name">{agentLabel}</span>
                  {isCurrent && <Check size={12} className="gl-summary-agent-check" aria-hidden="true" />}
                </button>
              );
            })}
            <div className="gl-summary-agent-sep" role="separator" />
            <button
              type="button"
              role="option"
              aria-selected={false}
              className="gl-summary-agent-option is-disable"
              onClick={() => {
                setThreadSummaryAgent(thread.id, null);
                setPickerOpen(false);
              }}
            >
              <XCircle size={12} aria-hidden="true" />
              <span className="gl-summary-agent-name">{t('summaryDisableAgentOption')}</span>
            </button>
          </div>
        )}
      </div>
    );
  };

  if (thread.summaryAgent === null) {
    return (
      <div className="gl-description-box is-unconfigured" title={t('summaryUnconfiguredHint')}>
        <span className="gl-summary-unconfigured-title">{t('summaryTitle')}</span>
        <span className="gl-summary-unconfigured-sep" aria-hidden="true">·</span>
        <span className="gl-summary-unconfigured-hint">{t('summaryUnconfiguredHint')}</span>
        {renderAgentPicker('unconfigured')}
      </div>
    );
  }

  const updatedLabel = thread.summaryUpdatedAt
    ? formatLocalDateTime(thread.summaryUpdatedAt)
    : '';

  return (
    <div className={`gl-description-box${!isEditing && isCollapsed ? ' is-collapsed' : ''}`}>
      <div className="gl-description-head">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <strong style={{ color: 'var(--text)' }}>{t('summaryTitle')}</strong>
          <span className="gl-badge blue">{t('summaryAutoBadge')}</span>
          {updatedLabel && (
            <span>{t('summaryUpdatedAt', { time: updatedLabel })}</span>
          )}
        </div>
        <div className="gl-note-actions">
          {access.canTalk && (
            <button
              type="button"
              className="gl-summary-icon-btn"
              title={t('summaryRefresh')}
              aria-label={t('summaryRefresh')}
              onClick={() => refreshThreadSummary(thread.id)}
            >
              <RefreshCw size={14} aria-hidden="true" />
            </button>
          )}
          {access.canTalk && (
            <button
              type="button"
              className={`gl-summary-icon-btn${isEditing ? ' is-active' : ''}`}
              title={isEditing ? t('summaryEditing') : t('summaryEdit')}
              aria-label={isEditing ? t('summaryEditing') : t('summaryEdit')}
              aria-pressed={isEditing}
              onClick={() => {
                if (!isEditing) {
                  setDraftSummary(prettifyComposerText(thread.summary));
                  setIsCollapsed(false);
                }
                setIsEditing((prev) => !prev);
              }}
            >
              <Pencil size={14} aria-hidden="true" />
            </button>
          )}
          <button
            type="button"
            className="gl-summary-icon-btn"
            title={isCollapsed ? t('summaryExpand') : t('summaryCollapse')}
            aria-label={isCollapsed ? t('summaryExpand') : t('summaryCollapse')}
            aria-expanded={!isCollapsed}
            onClick={() => setIsCollapsed((prev) => !prev)}
          >
            {isCollapsed ? (
              <ChevronDown size={15} aria-hidden="true" />
            ) : (
              <ChevronUp size={15} aria-hidden="true" />
            )}
          </button>
        </div>
      </div>

      {isEditing && access.canTalk ? (
        <div className="gl-summary-editor">
          <textarea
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
          <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
            <button
              type="button"
              className="btn-sm"
              onClick={() => setIsEditing(false)}
            >
              {tc('cancel')}
            </button>
            <button
              type="button"
              className="btn-sm btn-confirm"
              onClick={() => {
                updateThreadSummaryManual(thread.id, draftSummary);
                setIsEditing(false);
              }}
            >
              {t('summarySaveContext')}
            </button>
          </div>
        </div>
      ) : (
        !isCollapsed && (
          <div className="gl-note-body">
            {thread.summary.trim() ? (
              <MarkdownBody
                text={thread.summary}
                onOpenFile={(path) => openAttachmentInEditor(thread.id, path)}
                onJumpSeq={(seq) => openThread(thread.id, seq)}
              />
            ) : (
              <span style={{ color: 'var(--text-muted)' }}>
                {t('summaryEmpty')}
              </span>
            )}
          </div>
        )
      )}

      {(isEditing || !isCollapsed) && (
        <div className="gl-summary-footer">
          {renderAgentPicker('selected')}
        </div>
      )}
    </div>
  );
}
