import { useEffect, useState } from 'react';
import { ChevronDown, ChevronUp, Pencil, RefreshCw } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { MarkdownBody } from '../../lib/markdownLite';
import type { Thread } from '../../types/models';

export interface ThreadSummaryBoxProps {
  thread: Thread;
}

export function ThreadSummaryBox({ thread }: ThreadSummaryBoxProps) {
  const {
    getThreadAccess,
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
  const [draftSummary, setDraftSummary] = useState(thread.summary);

  useEffect(() => {
    setIsEditing(false);
    setDraftSummary(thread.summary);
  }, [thread.id]);

  if (thread.summaryAgent === null) {
    return (
      <div className="gl-description-box is-unconfigured" title={t('summaryUnconfiguredHint')}>
        <span className="gl-summary-unconfigured-title">{t('summaryTitle')}</span>
        <span className="gl-summary-unconfigured-sep" aria-hidden="true">·</span>
        <span className="gl-summary-unconfigured-hint">{t('summaryUnconfiguredHint')}</span>
      </div>
    );
  }

  const generatedAfter = t('summaryGeneratedAfter');

  return (
    <div className={`gl-description-box${!isEditing && isCollapsed ? ' is-collapsed' : ''}`}>
      <div className="gl-description-head">
        <div style={{ display: 'flex', alignItems: 'center', gap: 8, flexWrap: 'wrap' }}>
          <strong style={{ color: 'var(--text)' }}>{t('summaryTitle')}</strong>
          <span className="gl-badge blue">{t('summaryAutoBadge')}</span>
          <span>
            {t('summaryGeneratedBefore')} <IdentityBadge address={thread.summaryAgent} />
            {generatedAfter ? ` ${generatedAfter}` : ''}
            {thread.summaryUpdatedAt ? t('summaryUpdatedAt', { time: thread.summaryUpdatedAt }) : ''}
          </span>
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
                  setDraftSummary(thread.summary);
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
            onChange={(e) => setDraftSummary(e.target.value)}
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
    </div>
  );
}
