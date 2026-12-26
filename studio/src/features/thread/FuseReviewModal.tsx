import { memo, useEffect, useMemo, useRef, useState } from 'react';
import {
  Button,
  ComposedModal,
  InlineLoading,
  InlineNotification,
  ModalBody,
  ModalFooter,
  ModalHeader,
  Tag,
  TextArea,
  Theme,
  Toggle,
} from '@carbon/react';
import { Chat, Close, TrashCan } from '@carbon/icons-react';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import type { FuseReviewComment, ThreadFuseDraft } from '../../types/models';

export interface FuseReviewModalProps {
  open: boolean;
  threadId: string;
  draft: ThreadFuseDraft | null;
  onClose: () => void;
  onCommitted: () => void;
}

export const FuseReviewModal = memo(function FuseReviewModal({
  open,
  threadId,
  draft,
  onClose,
  onCommitted,
}: FuseReviewModalProps) {
  const actions = useStudioActions();
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const theme = useStudioSelector((s) => s.theme);
  const carbonTheme = theme === 'dark' ? 'g90' : 'white';

  const [draftText, setDraftText] = useState('');
  const [comments, setComments] = useState<FuseReviewComment[]>([]);
  const [rawEditMode, setRawEditMode] = useState(false);
  const [activeLine, setActiveLine] = useState<number | null>(null);
  const [lineCommentInput, setLineCommentInput] = useState('');
  const [generalNote, setGeneralNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const lastSyncedKeyRef = useRef<string | null>(null);

  const draftId = draft?.id;
  const draftRound = draft?.round;
  const draftStatus = draft?.status;
  const draftMarkdown = draft?.draftMarkdown;
  const draftComments = draft?.comments;

  useEffect(() => {
    if (!draftId) {
      lastSyncedKeyRef.current = null;
      return;
    }
    const syncKey = `${draftId}:${draftRound}:${draftStatus}`;
    if (lastSyncedKeyRef.current === syncKey) return;
    lastSyncedKeyRef.current = syncKey;
    setDraftText(draftMarkdown ?? '');
    setComments(draftComments ?? []);
    setActiveLine(null);
    setLineCommentInput('');
    setLocalError(null);
    if (draftStatus === 'reviewing') {
      setGeneralNote('');
    }
  }, [draftId, draftRound, draftStatus, draftMarkdown, draftComments]);

  const lines = useMemo(() => draftText.replace(/\r\n/g, '\n').split('\n'), [draftText]);
  const commentsByLine = useMemo(() => {
    const map = new Map<number, FuseReviewComment[]>();
    for (const c of comments) {
      const list = map.get(c.lineStart);
      if (list) list.push(c);
      else map.set(c.lineStart, [c]);
    }
    return map;
  }, [comments]);
  const unanchoredComments = useMemo(
    () => comments.filter((c) => c.lineStart < 1 || c.lineStart > lines.length),
    [comments, lines.length],
  );

  if (!open || !draft) return null;

  const isDrafting = draft.status === 'drafting' || busy;
  const seqRangeLabel = draft.sourceSeqs.map((s) => `#${s}`).join(', ');
  const canRevise = !isDrafting && (comments.length > 0 || generalNote.trim().length > 0);
  const canCommit = !isDrafting && draftText.trim().length > 0;

  const handleAddLineComment = async (lineNum: number, lineText: string) => {
    const trimmed = lineCommentInput.trim();
    if (!trimmed) return;
    const nextComment: FuseReviewComment = {
      id: `fc-${Date.now()}-${Math.random().toString(16).slice(2, 6)}`,
      lineStart: lineNum,
      lineEnd: lineNum,
      lineText: lineText.trim(),
      comment: trimmed,
      round: draft.round,
    };
    const nextComments = [...comments, nextComment];
    setComments(nextComments);
    setLineCommentInput('');
    setActiveLine(null);
    setLocalError(null);
    const res = await actions.updateFuseDraft(threadId, draft.id, { comments: nextComments, draftMarkdown: draftText, expectedVersion: draft.version });
    if (res.error) setLocalError(res.error);
  };

  const handleRemoveComment = async (commentId: string) => {
    const nextComments = comments.filter((c) => c.id !== commentId);
    setComments(nextComments);
    setLocalError(null);
    const res = await actions.updateFuseDraft(threadId, draft.id, { comments: nextComments, draftMarkdown: draftText, expectedVersion: draft.version });
    if (res.error) setLocalError(res.error);
  };

  const renderCommentCard = (c: FuseReviewComment) => (
    <div key={c.id} className="cb-fuse-comment-card" data-testid={`fuse-comment-${c.id}`}>
      <div className="cb-fuse-comment-body">
        <span className="cb-fuse-comment-line-tag mono">L{c.lineStart}</span>
        <span>{c.comment}</span>
      </div>
      <button
        type="button"
        className="cb-fuse-comment-del"
        aria-label={t('fuseRemoveComment')}
        onClick={() => void handleRemoveComment(c.id)}
      >
        <Close size={14} />
      </button>
    </div>
  );

  const handleRevise = async () => {
    if (!canRevise) return;
    setBusy(true);
    setLocalError(null);
    const res = await actions.reviseFuseDraft(threadId, draft.id, {
      draftMarkdown: draftText,
      comments,
      instruction: generalNote.trim() || undefined,
      expectedVersion: draft.version,
    });
    setBusy(false);
    if (res.error) setLocalError(res.error);
  };

  const handleCommit = async () => {
    if (!canCommit) return;
    setBusy(true);
    setLocalError(null);
    const res = await actions.commitFuseDraft(threadId, draft.id, draftText, { expectedVersion: draft.version });
    setBusy(false);
    if (res.error) {
      setLocalError(res.error);
    } else if (res.status === 'pending') {
      setLocalError(t('fuseCommitPending'));
    } else {
      onCommitted();
    }
  };

  const handleDiscard = async () => {
    setBusy(true);
    const res = await actions.discardFuseDraft(threadId, draft.id);
    setBusy(false);
    if (res.error) setLocalError(res.error);
    else onClose();
  };

  const displayError = localError || draft.errorMessage || null;

  return (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open={open}
        size="lg"
        onClose={onClose}
        preventCloseOnClickOutside={isDrafting}
        className="cb-fuse-modal"
        data-testid="fuse-review-modal"
      >
        <ModalHeader
          title={t('fuseModalTitle')}
          label={`${t('fuseRoundLabel', { round: draft.round })} · v${draft.version ?? draft.round} · ${seqRangeLabel}`}
          iconDescription={tc('close')}
        />
        <ModalBody className="cb-fuse-modal-body">
          {displayError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={t('fuseErrorTitle')}
              subtitle={displayError}
              onCloseButtonClick={() => setLocalError(null)}
            />
          )}

          {draft.status === 'drafting' ? (
            <div className="cb-fuse-drafting-state" data-testid="fuse-drafting-state">
              <InlineLoading status="active" description={t('fuseDraftingStatus', { round: draft.round })} />
            </div>
          ) : (
            <>
              <div className="cb-fuse-toolbar">
                <span className="cb-fuse-toolbar-hint">{t('fuseLineReviewHint')}</span>
                <div className="cb-fuse-toolbar-right">
                  {comments.length > 0 && (
                    <Tag type="blue" size="sm">
                      {t('fuseCommentsCount', { count: comments.length })}
                    </Tag>
                  )}
                  <Toggle
                    id={`fuse-raw-toggle-${draft.id}`}
                    size="sm"
                    labelText={t('fuseRawEditToggle')}
                    labelA={t('fuseModeReview')}
                    labelB={t('fuseModeEdit')}
                    toggled={rawEditMode}
                    onToggle={async (checked) => {
                      if (!checked && draftText !== draft.draftMarkdown) {
                        const res = await actions.updateFuseDraft(threadId, draft.id, { draftMarkdown: draftText, comments, expectedVersion: draft.version });
                        if (res.error) setLocalError(res.error);
                      }
                      setRawEditMode(checked);
                    }}
                  />
                </div>
              </div>

              {rawEditMode ? (
                <TextArea
                  id={`fuse-raw-editor-${draft.id}`}
                  labelText={t('fuseRawEditToggle')}
                  hideLabel
                  rows={12}
                  value={draftText}
                  onChange={(e) => setDraftText(e.target.value)}
                />
              ) : (
                <div className="cb-fuse-lines" data-testid="fuse-line-list">
                  {lines.map((lineText, idx) => {
                    const lineNum = idx + 1;
                    const lineComments = commentsByLine.get(lineNum) ?? [];
                    const isCommenting = activeLine === lineNum;
                    return (
                      <div key={`line-${lineNum}`} className="cb-fuse-line-group">
                        <button
                          type="button"
                          className={`cb-fuse-line-btn${isCommenting ? ' is-active' : ''}${lineComments.length > 0 ? ' has-comments' : ''}`}
                          data-testid={`fuse-line-${lineNum}`}
                          onClick={() => {
                            if (isCommenting) {
                              setActiveLine(null);
                              setLineCommentInput('');
                            } else {
                              setActiveLine(lineNum);
                              setLineCommentInput('');
                            }
                          }}
                        >
                          <span className="cb-fuse-line-num mono">{lineNum}</span>
                          <span className="cb-fuse-line-text">{lineText || ' '}</span>
                          <span className="cb-fuse-line-action" aria-hidden="true">
                            <Chat size={14} />
                          </span>
                        </button>

                        {lineComments.map(renderCommentCard)}

                        {isCommenting && (
                          <div className="cb-fuse-comment-editor">
                            <TextArea
                              id={`fuse-comment-input-${lineNum}`}
                              labelText={t('fuseAddCommentLabel', { line: lineNum })}
                              placeholder={t('fuseCommentPlaceholder')}
                              rows={2}
                              value={lineCommentInput}
                              onChange={(e) => setLineCommentInput(e.target.value)}
                              data-testid={`fuse-comment-input-${lineNum}`}
                            />
                            <div className="cb-fuse-comment-editor-actions">
                              <Button
                                kind="ghost"
                                size="sm"
                                onClick={() => {
                                  setActiveLine(null);
                                  setLineCommentInput('');
                                }}
                              >
                                {tc('cancel')}
                              </Button>
                              <Button
                                kind="primary"
                                size="sm"
                                disabled={!lineCommentInput.trim()}
                                data-testid={`fuse-comment-save-${lineNum}`}
                                onClick={() => void handleAddLineComment(lineNum, lineText)}
                              >
                                {t('fuseAddCommentBtn')}
                              </Button>
                            </div>
                          </div>
                        )}
                      </div>
                    );
                  })}
                </div>
              )}

              {!rawEditMode && unanchoredComments.length > 0 && (
                <div className="cb-fuse-unanchored" data-testid="fuse-unanchored-comments">
                  <div className="cb-fuse-unanchored-title">{t('fuseUnanchoredCommentsLabel')}</div>
                  {unanchoredComments.map(renderCommentCard)}
                </div>
              )}

              <div className="cb-fuse-general-note">
                <TextArea
                  id={`fuse-general-note-${draft.id}`}
                  labelText={t('fuseGeneralNoteLabel')}
                  placeholder={t('fuseGeneralNotePlaceholder')}
                  rows={2}
                  value={generalNote}
                  onChange={(e) => setGeneralNote(e.target.value)}
                />
              </div>
            </>
          )}
        </ModalBody>
        <ModalFooter>
          <Button
            kind="danger--ghost"
            renderIcon={TrashCan}
            disabled={busy}
            data-testid="fuse-discard-btn"
            onClick={() => void handleDiscard()}
          >
            {t('fuseDiscardBtn')}
          </Button>
          <Button
            kind="secondary"
            disabled={!canRevise}
            data-testid="fuse-revise-btn"
            onClick={() => void handleRevise()}
          >
            {comments.length > 0
              ? t('fuseReviseWithCountBtn', { count: comments.length })
              : t('fuseReviseBtn')}
          </Button>
          <Button
            kind="primary"
            disabled={!canCommit}
            data-testid="fuse-commit-btn"
            onClick={() => void handleCommit()}
          >
            {t('fuseCommitBtn')}
          </Button>
        </ModalFooter>
      </ComposedModal>
    </Theme>
  );
});
