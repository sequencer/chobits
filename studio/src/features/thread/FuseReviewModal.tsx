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
import { Chat, ChevronDown, ChevronRight, Close, TrashCan } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { DropdownField } from '../../components/DropdownField';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatMentionHandle, formatVisibleName } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { extractSiteFromAddress, MarkdownBody } from '../../lib/markdownRenderer';
import { resolveThreadFuseAgents } from '../../lib/threadSummaryController';
import type { FuseReviewComment, ThreadFuseDraft, ThreadPostItem } from '../../types/models';
import { PostAttachments } from './PostAttachments';
import '../../styles/carbon-modal.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-inline-loading.scss';

export interface FuseReviewModalProps {
  open: boolean;
  threadId: string;
  draft: ThreadFuseDraft | null;
  onClose: () => void;
  onCommitted: () => void;
}

function buildOutlineFromSources(posts: readonly ThreadPostItem[]): string {
  if (posts.length === 0) return '';
  const first = posts[0]!.seq;
  const last = posts[posts.length - 1]!.seq;
  return [
    `### Fused Agreement (#${first}-#${last})`,
    '',
    '**Discussion Points:**',
    ...posts.map((p) => `- **#${p.seq} (@${formatMentionHandle(p.author)}):** ${p.body.replace(/\s+/g, ' ').trim().slice(0, 140)}`),
    '',
    '**Agreed Decisions:**',
    '- ',
  ].join('\n');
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
  const { theme, thread, identities, backendConnected, viewer, viewerSite } = useStudioSelector(
    (s) => ({
      theme: s.theme,
      thread: s.threads.find((item) => item.id === threadId) ?? null,
      identities: s.identities,
      backendConnected: s.backendConnected,
      viewer: s.viewer,
      viewerSite: s.getIdentity(s.viewer)?.site ?? null,
    }),
    shallowEqual,
  );
  const localSite = viewerSite ?? extractSiteFromAddress(viewer);
  const carbonTheme = theme === 'dark' ? 'g90' : 'g10';

  const [draftText, setDraftText] = useState('');
  const [comments, setComments] = useState<FuseReviewComment[]>([]);
  const [rawEditMode, setRawEditMode] = useState(false);
  const [sourcesOpen, setSourcesOpen] = useState(false);
  const [selectedAgent, setSelectedAgent] = useState('');
  const [activeLine, setActiveLine] = useState<number | null>(null);
  const [lineCommentInput, setLineCommentInput] = useState('');
  const [generalNote, setGeneralNote] = useState('');
  const [busy, setBusy] = useState(false);
  const [localError, setLocalError] = useState<string | null>(null);
  const [dismissedDraftError, setDismissedDraftError] = useState<string | null>(null);
  const lastSyncedKeyRef = useRef<string | null>(null);
  const lastDraftIdRef = useRef<string | null>(null);

  const { agents: availableAgents, defaultAgent } = useMemo(
    () => (thread ? resolveThreadFuseAgents(thread, identities) : { agents: [], defaultAgent: null }),
    [thread, identities],
  );

  const sourcePosts = useMemo(() => {
    if (!thread || !draft) return [] as ThreadPostItem[];
    const seqSet = new Set(draft.sourceSeqs);
    return thread.items
      .filter((item): item is ThreadPostItem => item.type === 'post' && seqSet.has(item.seq))
      .sort((a, b) => a.seq - b.seq);
  }, [thread, draft]);

  const draftId = draft?.id;
  const draftRound = draft?.round;
  const draftStatus = draft?.status;
  const draftMarkdown = draft?.draftMarkdown;
  const draftComments = draft?.comments;
  const draftAgentAddress = draft?.agentAddress;

  useEffect(() => {
    if (!draftId) {
      lastSyncedKeyRef.current = null;
      lastDraftIdRef.current = null;
      return;
    }
    const isNewDraft = lastDraftIdRef.current !== draftId;
    if (isNewDraft) {
      lastDraftIdRef.current = draftId;
      setSelectedAgent(draftAgentAddress ?? defaultAgent?.address ?? '');
      setRawEditMode(draftStatus === 'reviewing' && !(draftMarkdown ?? '').trim());
      setSourcesOpen(false);
      setDismissedDraftError(null);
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
      if (isNewDraft && !(draftMarkdown ?? '').trim()) {
        setRawEditMode(true);
      }
    }
  }, [draftId, draftRound, draftStatus, draftMarkdown, draftComments, draftAgentAddress, defaultAgent]);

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
  const missingAgentForRevise = backendConnected && !selectedAgent;
  const canRevise = !isDrafting && !missingAgentForRevise && (comments.length > 0 || generalNote.trim().length > 0);
  const canCommit = !isDrafting && draftText.trim().length > 0;
  const hasEmptyManualDraft = draft.status === 'reviewing' && !draftText.trim();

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
      agentAddress: selectedAgent || undefined,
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

  const handleFillOutline = () => {
    const outline = buildOutlineFromSources(sourcePosts);
    if (!outline) return;
    setDraftText(outline);
    setRawEditMode(true);
  };

  const visibleDraftError = draft.errorMessage && draft.errorMessage !== dismissedDraftError ? draft.errorMessage : null;
  const displayError = localError || visibleDraftError || null;
  const activeAgentName = selectedAgent ? (identities.find((id) => id.address === selectedAgent)?.name || formatVisibleName(selectedAgent)) : '';

  return (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open={open}
        size="lg"
        onClose={onClose}
        preventCloseOnClickOutside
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
              onCloseButtonClick={() => {
                setLocalError(null);
                setDismissedDraftError(draft.errorMessage ?? null);
              }}
            />
          )}

          {sourcePosts.length > 0 && (
            <div className="cb-fuse-sources-disclosure">
              <button
                type="button"
                className="cb-fused-toggle-btn"
                aria-expanded={sourcesOpen}
                data-testid="fuse-sources-toggle"
                onClick={() => setSourcesOpen((v) => !v)}
              >
                {sourcesOpen ? <ChevronDown size={14} aria-hidden="true" /> : <ChevronRight size={14} aria-hidden="true" />}
                <span>{t('fuseSourcesToggle', { count: sourcePosts.length })}</span>
              </button>
              {sourcesOpen && (
                <div className="cb-fuse-sources-list" data-testid="fuse-sources-panel">
                  {sourcePosts.map((sp) => (
                    <div key={`src-${sp.id}`} className="cb-folded-post-item" data-testid={`fuse-source-post-${sp.seq}`}>
                      <div className="cb-folded-post-head">
                        <Avatar address={sp.author} size="xs" disablePopover />
                        <IdentityBadge address={sp.author} />
                        <span className="dl-meta-time">#{sp.seq} &middot; {formatLocalDateTime(sp.createdAt)}</span>
                      </div>
                      <div className="cb-folded-post-body">
                        <MarkdownBody
                          text={sp.body}
                          attachments={sp.attachments}
                          authorSite={extractSiteFromAddress(sp.author)}
                          localSite={localSite}
                          onOpenFile={(path) => actions.openAttachmentInEditor(threadId, path)}
                        />
                        <PostAttachments
                          attachments={sp.attachments}
                          threadId={threadId}
                          onError={(err) => setLocalError(`${err.title}: ${err.message}`)}
                        />
                      </div>
                    </div>
                  ))}
                </div>
              )}
            </div>
          )}

          <div className="cb-fuse-agent-row">
            <span className="cb-fuse-agent-label">{t('fuseAgentLabel')}</span>
            {availableAgents.length > 1 ? (
              <DropdownField
                id={`fuse-agent-select-${draft.id}`}
                label={t('fuseAgentLabel')}
                hideLabel
                size="sm"
                type="inline"
                value={selectedAgent}
                disabled={isDrafting}
                options={availableAgents.map((agent) => [agent.address, agent.name || formatVisibleName(agent.address)])}
                onChange={(next) => setSelectedAgent(next)}
              />
            ) : availableAgents.length === 1 || selectedAgent ? (
              <Tag type="cool-gray" size="sm">
                {activeAgentName || formatVisibleName(availableAgents[0]!.address)}
              </Tag>
            ) : (
              <Tag type="gray" size="sm">
                {t('fuseAgentManualTag')}
              </Tag>
            )}
            {missingAgentForRevise && (
              <span className="cb-fuse-agent-hint">{t('fuseNoAgentHint')}</span>
            )}
          </div>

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

              {hasEmptyManualDraft && sourcePosts.length > 0 && (
                <div className="cb-fuse-empty-manual">
                  <span className="cb-fuse-toolbar-hint">{t('fuseManualEmptyHint')}</span>
                  <Button
                    kind="tertiary"
                    size="sm"
                    data-testid="fuse-fill-outline-btn"
                    onClick={handleFillOutline}
                  >
                    {t('fuseFillOutlineBtn')}
                  </Button>
                </div>
              )}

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
                              onKeyDown={(e) => {
                                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter' && lineCommentInput.trim()) {
                                  e.preventDefault();
                                  void handleAddLineComment(lineNum, lineText);
                                }
                              }}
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
