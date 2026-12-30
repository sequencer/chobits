import { memo, useCallback, useEffect, useMemo, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import { createPortal } from 'react-dom';
import { Button, ComposedModal, DismissibleTag, InlineNotification, ModalBody, ModalFooter, ModalHeader, Theme } from '@carbon/react';
import { Attachment as AttachmentIcon } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { DraftSecretGrants, SlashCommandMenu, useSlashCommandWizard } from '../../components/SlashCommandWizard';
import { useDraftSecretGrants } from '../../lib/secretLeaseTokens';
import { GhostMirrorOverlay, useGhostWordCompletion, type GhostWordCompletionBinding } from '../../components/useGhostWordCompletion';
import { useI18n, useSliceT } from '../../i18n';
import { DropdownField } from '../../components/DropdownField';
import {
  apiUploadBlob,
  fetchProjectRepository,
  type RepositoryBranches,
} from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { replaceAgentMentionHandles } from '../../lib/identityPrettifier';
import type { Attachment, SpawnAgentInput } from '../../types/models';
import { prepareThreadAgent, selectedThreadAgent, threadAgentDraftAddress } from './newThreadIsland';
import './modals.scss';
import '../../styles/carbon-modal.scss';

const NewThreadModalBody = memo(function NewThreadModalBody() {
  const { locale, tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const actions = useStudioActions();
  const { theme, viewer, completionModel, projects, identities, defaultProjectId, savedDraft, lastAgentRename, canTalkInProject } = useStudioSelector(
    (s) => ({
      theme: s.theme, viewer: s.viewer, completionModel: s.completionModel, projects: s.projects, identities: s.identities, defaultProjectId: s.newThreadDefaultProjectId,
      savedDraft: (s.userThreadDraftsByViewer[s.viewer] ?? [])[0] ?? null, lastAgentRename: s.lastAgentRename,
      canTalkInProject: s.canTalkInProject,
    }),
    shallowEqual,
  );

  const talkableProjects = useMemo(
    () => projects.filter((p) => p.status !== 'archived' && canTalkInProject(p)),
    [canTalkInProject, projects],
  );
  const [prompt, setPrompt] = useState(() => savedDraft?.prompt ?? '');
  const [agentDraft, setAgentDraft] = useState<SpawnAgentInput | null>(savedDraft?.spawnAgent ?? null);
  const spawnAgent = selectedThreadAgent(prompt, agentDraft);
  const preferredProject = defaultProjectId ?? savedDraft?.projectId;
  const resolvedProjectId = preferredProject && talkableProjects.some((p) => p.id === preferredProject) ? preferredProject : null;
  const live = useStudioSelector((s) => s.isLiveSession);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const [repository, setRepository] = useState<RepositoryBranches | null>(null);
  const [workspace, setWorkspace] = useState(() => savedDraft?.projectId === resolvedProjectId
    ? savedDraft.emptyWorkspace ? ':empty' : savedDraft.baseRef ?? '' : '');
  const workspaceChoice = workspace === ':empty' ? { emptyWorkspace: true } : workspace ? { baseRef: workspace } : {};
  const [lookupFailed, setLookupFailed] = useState(false);
  const [repoError, setRepoError] = useState<unknown>(null);
  const [repoRetryCount, setRepoRetryCount] = useState(0);

  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [draftActionBusy, setDraftActionBusy] = useState(false);
  const [draftError, setDraftError] = useState<string | null>(null);

  const [attachedCopies, setAttachedCopies] = useState<Attachment[]>([]);
  const grants = useDraftSecretGrants(null);
  const hasContent = Boolean(prompt.trim() || grants.length || attachedCopies.length);
  const [attachingCopy, setAttachingCopy] = useState(false);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [failedAttachFiles, setFailedAttachFiles] = useState<File[]>([]);

  const copyFileInputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    if (!live || !resolvedProjectId) return;
    const request = new AbortController();
    setLookupFailed(false);
    setRepoError(null);
    void fetchProjectRepository(resolvedProjectId, request.signal).then((repo) => {
      if (request.signal.aborted) return;
      setRepository(repo);
      setWorkspace((value) => value === ':empty' || (value !== repo?.baseRef && repo?.branches.includes(value)) ? value : '');
    }).catch((err: unknown) => {
      if (!request.signal.aborted) {
        setLookupFailed(true);
        setRepoError(err);
      }
    });
    return () => request.abort();
  }, [live, resolvedProjectId, repoRetryCount]);
  const repoErrorDetail = lookupFailed && repoError != null ? formatServiceErrorMessage(repoError, locale) : undefined;
  const [draftConfirmOpen, setDraftConfirmOpen] = useState(false);

  const canvasRef = useRef<HTMLDivElement | null>(null);
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const ghostRef = useRef<GhostWordCompletionBinding | null>(null);
  const closeSlashRef = useRef<() => void>(() => {});

  const mentionWizard = useMentionCompletionWizard({
    text: prompt, onChangeText: setPrompt, textareaRef: promptRef, anchorContainerRef: canvasRef,
    placement: 'below-caret', originThread: null, active: true, paused: draftConfirmOpen,
    allowCreateAgent: !spawnAgent,
    onPrepareAgent: (input) => {
      const prepared = prepareThreadAgent(input, identities);
      setAgentDraft(prepared);
      return threadAgentDraftAddress(prepared);
    },
    onBeforeOpen: () => { closeSlashRef.current(); ghostRef.current?.clearGhost(); },
    onCaretRestored: () => ghostRef.current?.handleSelect(),
  });
  const slashWizard = useSlashCommandWizard({
    threadId: null,
    text: prompt, onChangeText: setPrompt, textareaRef: promptRef, anchorContainerRef: canvasRef,
    placement: 'below-caret', active: true, paused: draftConfirmOpen,
    onBeforeOpen: () => { mentionWizard.closeReset(); ghostRef.current?.clearGhost(); },
    onCaretRestored: () => ghostRef.current?.handleSelect(),
    onNavigateSettings: () => actions.closeNewThreadModal(),
  });

  const ghostCompletion = useGhostWordCompletion({
    text: prompt, viewerScope: viewer, completionModel, textareaRef: promptRef,
    disabled: Boolean(mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease || draftConfirmOpen),
    onApplyText: setPrompt,
    interceptChange: (value, cursor) => mentionWizard.interceptTextareaChange(value, cursor) || slashWizard.interceptTextareaChange(value, cursor),
  });

  useEffect(() => {
    closeSlashRef.current = slashWizard.closeReset;
    ghostRef.current = ghostCompletion;
  });

  useEffect(() => {
    const rafId = window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); }
    });
    return () => window.cancelAnimationFrame(rafId);
  }, [defaultProjectId]);

  useEffect(() => {
    if (lastAgentRename) setPrompt((p) => replaceAgentMentionHandles(p, lastAgentRename.fromAddress, lastAgentRename.toAddress));
  }, [lastAgentRename]);

  const deleteEmptySavedDraftAndClose = useCallback(async (draftId: string) => {
    setDraftActionBusy(true);
    setSubmitError(null);
    const res = await actions.deleteThreadDraft(draftId);
    setDraftActionBusy(false);
    if (res.error) {
      setSubmitError(res.error);
      return;
    }
    actions.closeNewThreadModal();
  }, [actions]);

  const requestExit = useCallback((): boolean => {
    if (submitting || draftActionBusy) return false;
    mentionWizard.closeReset(); slashWizard.closeReset();
    if (hasContent) { setDraftError(null); setDraftConfirmOpen(true); return false; }
    if (!savedDraft?.id) {
      actions.closeNewThreadModal();
      return true;
    }
    void deleteEmptySavedDraftAndClose(savedDraft.id);
    return false;
  }, [actions, deleteEmptySavedDraftAndClose, draftActionBusy, hasContent, mentionWizard, savedDraft, slashWizard, submitting]);

  const handleSelectAttachCopies = async (files: readonly File[] | FileList | null) => {
    const list = files ? Array.from(files) : [];
    if (!list.length || attachingCopy || submitting) return;
    setAttachError(null);
    setFailedAttachFiles([]);
    setAttachingCopy(true);
    const failed: File[] = [];
    let firstErr: unknown = null;
    try {
      const staged: Attachment[] = [];
      for (const file of list) {
        try {
          staged.push(await apiUploadBlob(file));
        } catch (err) {
          if (!firstErr) firstErr = err;
          failed.push(file);
        }
      }
      if (staged.length > 0) {
        setAttachedCopies((prev) => {
          const seen = new Set(prev.map((a) => a.uri));
          return [...prev, ...staged.filter((a) => !seen.has(a.uri))];
        });
      }
      if (failed.length > 0 && firstErr) {
        setFailedAttachFiles(failed);
        setAttachError(formatServiceErrorMessage(firstErr, locale));
      }
    } finally {
      setAttachingCopy(false);
      if (copyFileInputRef.current) copyFileInputRef.current.value = '';
    }
  };

  const handleCanvasDrop = (e: DragEvent<HTMLDivElement>) => {
    if (!e.dataTransfer.files || e.dataTransfer.files.length === 0) return;
    e.preventDefault();
    void handleSelectAttachCopies(e.dataTransfer.files);
  };

  const handlePromptPaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const pastedFiles: File[] = [];
    if (e.clipboardData?.files?.length) {
      pastedFiles.push(...Array.from(e.clipboardData.files));
    } else if (e.clipboardData?.items?.length) {
      for (const item of Array.from(e.clipboardData.items)) {
        if (item.kind === 'file') {
          const f = item.getAsFile();
          if (f) pastedFiles.push(f);
        }
      }
    }
    if (pastedFiles.length > 0) {
      e.preventDefault();
      void handleSelectAttachCopies(pastedFiles);
    }
  };

  const handleSubmit = async () => {
    const trimmed = prompt.trim();
    if (!hasContent || submitting || attachingCopy || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    setSubmitting(true);
    setSubmitError(null);

    const res = await actions.createThread({
      ...workspaceChoice,
      title: '',
      prompt: trimmed,
      projectId: resolvedProjectId,
      summaryAgent: null,
      spawnAgent,
      draftId: savedDraft?.id,
      ...(attachedCopies.length > 0 ? { attachments: attachedCopies } : {}),
    });
    if (res.error) {
      setSubmitError(res.error);
      setSubmitting(false);
      return;
    }
    // Store already closes modal and opens the thread on success (both connected and local modes).
  };

  const handleCloseConfirm = () => {
    if (draftActionBusy) return;
    setDraftError(null);
    setDraftConfirmOpen(false);
    mentionWizard.scheduleCaret();
  };

  const handleDiscardDraft = async () => {
    if (draftActionBusy) return;
    setDraftActionBusy(true);
    setDraftError(null);
    const res = await actions.deleteThreadDraft(savedDraft?.id);
    setDraftActionBusy(false);
    if (res.error) {
      setDraftError(res.error);
      return;
    }
    setDraftConfirmOpen(false);
    actions.closeNewThreadModal();
  };

  const handleSaveDraft = async () => {
    if (draftActionBusy || !prompt.trim()) return;
    setDraftActionBusy(true);
    setDraftError(null);
    const res = await actions.saveThreadDraft({
      ...workspaceChoice,
      id: savedDraft?.id ?? null,
      title: '',
      prompt,
      projectId: resolvedProjectId,
      summaryAgent: null,
      spawnAgent,
    });
    setDraftActionBusy(false);
    if (res.error) {
      setDraftError(res.error);
      return;
    }
    setDraftConfirmOpen(false);
    actions.closeNewThreadModal();
  };

  const carbonTheme = theme === 'dark' ? 'g100' : 'g10';
  const blockingOverlay = Boolean(mentionWizard.isOpen || slashWizard.isOpen || draftConfirmOpen);

  const mainModalNode = (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open size="lg" isFullWidth className="cb-stacked-modal cb-nt-floating-modal" containerClassName="cb-nt-floating-container"
        preventCloseOnClickOutside={blockingOverlay || attachingCopy || submitting || draftActionBusy}
        onClose={() => (blockingOverlay || attachingCopy || submitting || draftActionBusy ? false : requestExit())} data-testid="new-thread-floating-modal"
      >
        <ModalBody className="cb-nt-floating-body">
          {submitError && (
            <InlineNotification
              kind="error"
              lowContrast
              title={tc('errorTitle')}
              subtitle={submitError}
              onCloseButtonClick={() => setSubmitError(null)}
            />
          )}
          <div
            ref={canvasRef}
            className="cb-nt-canvas"
            onDragOver={(e) => { if (e.dataTransfer.types.includes('Files')) e.preventDefault(); }}
            onDrop={handleCanvasDrop}
          >
            <GhostMirrorOverlay text={prompt} cursor={ghostCompletion.cursor} ghostSuffix={ghostCompletion.ghostSuffix} onAccept={ghostCompletion.acceptSuggestion} mirrorRef={ghostCompletion.mirrorRef} className="cb-nt-ghost-mirror" testId="new-thread-ghost" />
            <textarea
              id="new-thread-prompt-input" ref={promptRef} className="cb-nt-borderless-textarea" disabled={submitting}
              aria-label={t('newThreadInitialPrompt')} placeholder={t('newThreadPromptPlaceholder')} value={prompt}
              onSelect={ghostCompletion.handleSelect} onFocus={ghostCompletion.handleFocus} onBlur={ghostCompletion.handleBlur}
              onCompositionStart={ghostCompletion.handleCompositionStart} onCompositionEnd={ghostCompletion.handleCompositionEnd} onScroll={ghostCompletion.handleScroll}
              onMouseDown={() => { if (mentionWizard.isOpen) mentionWizard.closeReset(); if (slashWizard.isOpen) slashWizard.closeReset(); }}
              onChange={ghostCompletion.handleChange}
              onPaste={handlePromptPaste}
              onKeyDown={(e) => {
                if (ghostCompletion.handleKeyDown(e) || mentionWizard.handleTextareaKeyDown(e) || slashWizard.handleTextareaKeyDown(e)) return;
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); void handleSubmit(); }
              }}
            />
            <MentionCompletionMenu {...mentionWizard.menuProps} testIdPrefix="nt-completion" />
            <SlashCommandMenu {...slashWizard.menuProps} testIdPrefix="nt-slash" />
          </div>

          <div className="cb-nt-file-section">
            <DraftSecretGrants threadId={null} grants={grants} />
            <input
              ref={copyFileInputRef}
              type="file"
              multiple
              hidden
              aria-hidden="true"
              data-testid="new-thread-attach-copy-input"
              onChange={(e) => void handleSelectAttachCopies(e.target.files)}
            />
            <div className="cb-nt-file-toolbar">
              <Button
                kind="ghost"
                size="sm"
                renderIcon={AttachmentIcon}
                disabled={attachingCopy || submitting}
                data-testid="new-thread-attach-copy-btn"
                onClick={() => copyFileInputRef.current?.click()}
              >
                {attachingCopy ? t('newThreadAttachingStatus') : t('newThreadAttachCopyBtn')}
              </Button>
            </div>

            {attachedCopies.length > 0 && (
              <div className="cb-nt-attached-copies" data-testid="new-thread-attached-copies">
                {attachedCopies.map((att) => (
                  <DismissibleTag
                    key={att.uri}
                    size="sm"
                    type="cool-gray"
                    text={att.name}
                    onClose={() => setAttachedCopies((prev) => prev.filter((a) => a.uri !== att.uri))}
                  />
                ))}
              </div>
            )}

            {attachError && (
              <div className="cb-nt-attach-error">
                <InlineNotification
                  kind="error"
                  lowContrast
                  title={t('newThreadAttachFailedTitle')}
                  subtitle={attachError}
                  onCloseButtonClick={() => { setAttachError(null); setFailedAttachFiles([]); }}
                />
                {failedAttachFiles.length > 0 && (
                  <Button
                    kind="tertiary"
                    size="sm"
                    disabled={attachingCopy}
                    onClick={() => void handleSelectAttachCopies(failedAttachFiles)}
                  >
                    {tStore('retryUploadBtn')}
                  </Button>
                )}
              </div>
            )}
          </div>

          {spawnAgent && <div className="cb-modal-helper">{t('newThreadAgentPending', { name: spawnAgent.name ?? '' })}</div>}
          {lookupFailed && (
            <div className="cb-modal-stack-sm">
              <InlineNotification
                kind="error"
                lowContrast
                hideCloseButton
                title={git('loadError')}
                subtitle={repoErrorDetail}
              />
              <Button kind="ghost" size="sm" onClick={() => setRepoRetryCount((c) => c + 1)}>
                {git('retry')}
              </Button>
            </div>
          )}
          {repository && <DropdownField id="thread-workspace" label={git('workspace')} value={workspace}
            onChange={setWorkspace} size="sm" type="inline"
            options={[['', repository.baseRef], ...repository.branches.filter((b) => b !== repository.baseRef)
              .map((b): [string, string] => [b, b]), [':empty', git('empty')]]} />}
          <div className="cb-nt-actions-bar">
            <Button kind="secondary" size="2xl" className="cb-nt-action-btn" disabled={attachingCopy || submitting || draftActionBusy} onClick={() => requestExit()} data-testid="new-thread-exit-btn">{t('newThreadExitBtn')}</Button>
            <Button kind="primary" size="2xl" className="cb-nt-action-btn" disabled={!hasContent || attachingCopy || submitting || mentionWizard.spawningAgent || slashWizard.mintingLease} onClick={() => { void handleSubmit(); }} data-testid="new-thread-create-btn">
              {t('newThreadCreateBtn')}
            </Button>
          </div>
        </ModalBody>
      </ComposedModal>
    </Theme>
  );

  const draftConfirmNode = draftConfirmOpen ? (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open size="sm" className="cb-stacked-modal cb-nt-draft-confirm-modal"
        preventCloseOnClickOutside={draftActionBusy}
        onClose={() => (draftActionBusy ? false : handleCloseConfirm())}
        data-testid="new-thread-draft-confirm-modal"
      >
        <ModalHeader title={t('newThreadDraftConfirmTitle')} iconDescription={tc('close')} />
        <ModalBody>
          <div className="cb-modal-stack-sm">
            {draftError && (
              <InlineNotification
                kind="error"
                lowContrast
                title={tc('errorTitle')}
                subtitle={draftError}
                onCloseButtonClick={() => setDraftError(null)}
              />
            )}
            <p>{t('newThreadDraftConfirmBody')}</p>
            {grants.length > 0 && <p>{t('slashDraftWarning')}</p>}
          </div>
        </ModalBody>
        <ModalFooter>
          <Button kind="danger--tertiary" disabled={draftActionBusy} data-testid="new-thread-draft-discard-btn" onClick={() => { void handleDiscardDraft(); }}>{t('newThreadDraftDiscard')}</Button>
          <Button kind="secondary" disabled={draftActionBusy} data-testid="new-thread-draft-keep-btn" onClick={handleCloseConfirm}>{t('newThreadDraftKeep')}</Button>
          <Button kind="primary" disabled={!prompt.trim() || draftActionBusy} data-testid="new-thread-draft-save-btn" onClick={() => { void handleSaveDraft(); }}>{t('newThreadSaveDraftBtn')}</Button>
        </ModalFooter>
      </ComposedModal>
    </Theme>
  ) : null;

  const canPortal = typeof document !== 'undefined' && Boolean(document.body);
  return (
    <>
      {canPortal ? createPortal(mainModalNode, document.body) : mainModalNode}
      {draftConfirmNode ? (canPortal ? createPortal(draftConfirmNode, document.body) : draftConfirmNode) : null}
    </>
  );
});

export const NewThreadModal = memo(function NewThreadModal() {
  const { open, defaultProjectId } = useStudioSelector(
    (s) => ({ open: s.newThreadModalOpen, defaultProjectId: s.newThreadDefaultProjectId }),
    shallowEqual,
  );
  return open ? <NewThreadModalBody key={defaultProjectId ?? '__none__'} /> : null;
});
