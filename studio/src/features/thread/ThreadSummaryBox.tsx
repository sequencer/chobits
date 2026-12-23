import { useEffect, useRef, useState } from 'react';
import {
  Button,
  IconButton,
  Layer,
  Tag,
  TextArea,
  Tile,
} from '@carbon/react';
import {
  AiGenerate,
  Checkmark,
  ChevronDown,
  ChevronUp,
  CloseOutline,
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
import type { Thread } from '../../types/models';
import './thread.scss';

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
  const [draftSummary, setDraftSummary] = useState(() =>
    prettifyComposerText(thread.summary),
  );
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
        return (
          <span className="cb-summary-unconfigured-readonly">
            {t('summaryNotConfigured')}
          </span>
        );
      }
      return (
        <div className="cb-summary-agent-picker" ref={pickerRef}>
          <button
            type="button"
            className="cb-summary-agent-trigger is-unconfigured"
            aria-haspopup="listbox"
            aria-expanded={pickerOpen}
            aria-label={t('summaryPickerAria')}
            onClick={() => setPickerOpen((prev) => !prev)}
          >
            <AiGenerate size={16} aria-hidden="true" />
            <span>{t('summarySelectAgentBtn')}</span>
            <ChevronDown size={16} aria-hidden="true" />
          </button>

          {pickerOpen && (
            <div
              className="cb-summary-agent-menu"
              role="listbox"
              aria-label={t('summaryPickerAria')}
            >
              {allAgents.map((agent) => {
                const agentLabel = agent.name || formatVisibleName(agent.address);
                return (
                  <button
                    key={agent.address}
                    type="button"
                    role="option"
                    aria-selected={false}
                    className="cb-summary-agent-option"
                    title={formatVisibleAddress(agent.address)}
                    onClick={() => {
                      setThreadSummaryAgent(thread.id, agent.address);
                      setPickerOpen(false);
                    }}
                  >
                    <Avatar address={agent.address} size="xs" disablePopover />
                    <span className="cb-summary-agent-name">{agentLabel}</span>
                    {agent.model && (
                      <span className="cb-summary-agent-meta">{agent.model}</span>
                    )}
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
      <div className="cb-summary-agent-picker" ref={pickerRef}>
        <button
          type="button"
          className="cb-summary-agent-trigger is-selected"
          disabled={!canConfigure}
          title={
            canConfigure
              ? t('summaryChangeAgentTitle')
              : formatVisibleAddress(currentAddr)
          }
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
          <span className="cb-summary-agent-name">{selectedLabel}</span>
          {canConfigure && <ChevronDown size={16} aria-hidden="true" />}
        </button>

        {pickerOpen && canConfigure && (
          <div
            className="cb-summary-agent-menu"
            role="listbox"
            aria-label={t('summaryPickerAria')}
          >
            {allAgents.map((agent) => {
              const isCurrent = agent.address === currentAddr;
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
                  {isCurrent && <Checkmark size={16} aria-hidden="true" />}
                </button>
              );
            })}
            <div className="cb-summary-agent-sep" role="separator" />
            <button
              type="button"
              role="option"
              aria-selected={false}
              className="cb-summary-agent-option is-disable"
              onClick={() => {
                setThreadSummaryAgent(thread.id, null);
                setPickerOpen(false);
              }}
            >
              <CloseOutline size={16} aria-hidden="true" />
              <span className="cb-summary-agent-name">
                {t('summaryDisableAgentOption')}
              </span>
            </button>
          </div>
        )}
      </div>
    );
  };

  if (thread.summaryAgent === null) {
    return (
      <Layer className="cb-summary-layer">
        <Tile
          className="cb-summary-box is-unconfigured"
          title={t('summaryUnconfiguredHint')}
        >
          <div className="cb-summary-unconfigured-copy">
            <span className="cb-summary-unconfigured-title">
              {t('summaryTitle')}
            </span>
            <span className="cb-summary-unconfigured-hint">
              {t('summaryUnconfiguredHint')}
            </span>
          </div>
          {renderAgentPicker('unconfigured')}
        </Tile>
      </Layer>
    );
  }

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
            <Tag type="blue" size="sm">
              {t('summaryAutoBadge')}
            </Tag>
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
                <span className="cb-summary-empty">{t('summaryEmpty')}</span>
              )}
            </div>
          )
        )}

        {(isEditing || !isCollapsed) && (
          <div className="cb-summary-footer">
            {renderAgentPicker('selected')}
          </div>
        )}
      </Tile>
    </Layer>
  );
}
