import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Button, ComposedModal, ModalBody, ModalFooter, ModalHeader, Theme } from '@carbon/react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { SlashCommandMenu, useSlashCommandWizard } from '../../components/SlashCommandWizard';
import { GhostMirrorOverlay, useGhostWordCompletion, type GhostWordCompletionBinding } from '../../components/useGhostWordCompletion';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { prettifyComposerChange, replaceAgentMentionHandles } from '../../lib/identityPrettifier';
import type { SpawnAgentInput } from '../../types/models';
import { prepareThreadAgent, selectedThreadAgent, threadAgentDraftAddress } from './newThreadIsland';
import './modals.scss';
import '../../styles/carbon-modal.scss';

const NewThreadModalBody = memo(function NewThreadModalBody() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { theme, viewer, projects, identities, defaultProjectId, savedDraft, lastAgentRename, canTalkInProject } = useStudioSelector(
    (s) => ({
      theme: s.theme, viewer: s.viewer, projects: s.projects, identities: s.identities, defaultProjectId: s.newThreadDefaultProjectId,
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
    text: prompt, onChangeText: setPrompt, textareaRef: promptRef, anchorContainerRef: canvasRef,
    placement: 'below-caret', active: true, paused: draftConfirmOpen,
    onBeforeOpen: () => { mentionWizard.closeReset(); ghostRef.current?.clearGhost(); },
    onCaretRestored: () => ghostRef.current?.handleSelect(),
    onNavigateSettings: () => actions.closeNewThreadModal(),
  });

  const ghostCompletion = useGhostWordCompletion({
    text: prompt, viewerScope: viewer, textareaRef: promptRef,
    disabled: Boolean(mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease || draftConfirmOpen),
    onApplyText: (nextValue, nextCursor) => { mentionWizard.scheduleCaret(nextCursor); setPrompt(nextValue); },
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

  const requestExit = useCallback((): boolean => {
    mentionWizard.closeReset(); slashWizard.closeReset();
    if (prompt.trim().length > 0) { setDraftConfirmOpen(true); return false; }
    if (savedDraft) actions.deleteThreadDraft(savedDraft.id);
    actions.closeNewThreadModal();
    return true;
  }, [actions, mentionWizard, prompt, savedDraft, slashWizard]);

  const handleSubmit = () => {
    const trimmed = prompt.trim();
    if (!trimmed || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    const createdId = actions.createThread({
      title: '', prompt: trimmed, projectId: resolvedProjectId, summaryAgent: null, spawnAgent, draftId: savedDraft?.id,
    });
    actions.closeNewThreadModal();
    if (createdId) actions.openThread(createdId);
  };

  const handleCloseConfirm = () => { setDraftConfirmOpen(false); mentionWizard.scheduleCaret(); };
  const carbonTheme = theme === 'dark' ? 'g100' : 'g10';
  const blockingOverlay = Boolean(mentionWizard.isOpen || slashWizard.isOpen || draftConfirmOpen);

  const mainModalNode = (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open size="lg" isFullWidth className="cb-stacked-modal cb-nt-floating-modal" containerClassName="cb-nt-floating-container"
        preventCloseOnClickOutside={blockingOverlay} onClose={() => (blockingOverlay ? false : requestExit())} data-testid="new-thread-floating-modal"
      >
        <ModalBody className="cb-nt-floating-body">
          <div ref={canvasRef} className="cb-nt-canvas">
            <GhostMirrorOverlay text={prompt} cursor={ghostCompletion.cursor} ghostSuffix={ghostCompletion.ghostSuffix} mirrorRef={ghostCompletion.mirrorRef} className="cb-nt-ghost-mirror" testId="new-thread-ghost" />
            <textarea
              id="new-thread-prompt-input" ref={promptRef} className="cb-nt-borderless-textarea"
              aria-label={t('newThreadInitialPrompt')} placeholder={t('newThreadPromptPlaceholder')} value={prompt}
              onSelect={ghostCompletion.handleSelect} onFocus={ghostCompletion.handleFocus} onBlur={ghostCompletion.handleBlur}
              onCompositionStart={ghostCompletion.handleCompositionStart} onCompositionEnd={ghostCompletion.handleCompositionEnd} onScroll={ghostCompletion.handleScroll}
              onMouseDown={() => { if (mentionWizard.isOpen) mentionWizard.closeReset(); if (slashWizard.isOpen) slashWizard.closeReset(); }}
              onChange={(e) => {
                const rawVal = e.target.value;
                const rawCursor = e.target.selectionStart ?? rawVal.length;
                if (mentionWizard.interceptTextareaChange(rawVal, rawCursor) || slashWizard.interceptTextareaChange(rawVal, rawCursor)) return;
                const settled = ghostCompletion.preprocessChange(rawVal, rawCursor);
                const prettified = prettifyComposerChange(settled.value, settled.cursor);
                if (prettified.value !== rawVal) mentionWizard.scheduleCaret(prettified.cursor);
                setPrompt(prettified.value);
              }}
              onKeyDown={(e) => {
                if (mentionWizard.handleTextareaKeyDown(e) || slashWizard.handleTextareaKeyDown(e) || ghostCompletion.handleKeyDown(e)) return;
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') { e.preventDefault(); handleSubmit(); }
              }}
            />
            <MentionCompletionMenu {...mentionWizard.menuProps} testIdPrefix="nt-completion" />
            <SlashCommandMenu {...slashWizard.menuProps} testIdPrefix="nt-slash" />
          </div>
          {spawnAgent && <div className="cb-modal-helper">{t('newThreadAgentPending', { name: spawnAgent.name ?? '' })}</div>}
          <div className="cb-nt-actions-bar">
            <Button kind="secondary" size="2xl" className="cb-nt-action-btn" onClick={() => requestExit()} data-testid="new-thread-exit-btn">{t('newThreadExitBtn')}</Button>
            <Button kind="primary" size="2xl" className="cb-nt-action-btn" disabled={!prompt.trim() || mentionWizard.spawningAgent || slashWizard.mintingLease} onClick={handleSubmit} data-testid="new-thread-create-btn">{t('newThreadCreateBtn')}</Button>
          </div>
        </ModalBody>
      </ComposedModal>
    </Theme>
  );

  const draftConfirmNode = draftConfirmOpen ? (
    <Theme theme={carbonTheme}>
      <ComposedModal open size="sm" className="cb-stacked-modal cb-nt-draft-confirm-modal" onClose={handleCloseConfirm} data-testid="new-thread-draft-confirm-modal">
        <ModalHeader title={t('newThreadDraftConfirmTitle')} iconDescription={tc('close')} />
        <ModalBody><p>{t('newThreadDraftConfirmBody')}</p></ModalBody>
        <ModalFooter>
          <Button kind="danger--tertiary" data-testid="new-thread-draft-discard-btn" onClick={() => { if (savedDraft) actions.deleteThreadDraft(savedDraft.id); setDraftConfirmOpen(false); actions.closeNewThreadModal(); }}>{t('newThreadDraftDiscard')}</Button>
          <Button kind="secondary" data-testid="new-thread-draft-keep-btn" onClick={handleCloseConfirm}>{t('newThreadDraftKeep')}</Button>
          <Button kind="primary" disabled={!prompt.trim()} data-testid="new-thread-draft-save-btn" onClick={() => { actions.saveThreadDraft({ id: savedDraft?.id ?? null, title: '', prompt, projectId: resolvedProjectId, summaryAgent: null, spawnAgent }); setDraftConfirmOpen(false); actions.closeNewThreadModal(); }}>{t('newThreadSaveDraftBtn')}</Button>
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
