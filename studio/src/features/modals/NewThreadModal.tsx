import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import {
  Button,
  ComposedModal,
  ModalBody,
  ModalFooter,
  ModalHeader,
  Theme,
} from '@carbon/react';
import { useStudio } from '../../api/studioContext';
import {
  MentionCompletionMenu,
  useMentionCompletionWizard,
} from '../../components/MentionCompletionWizard';
import {
  SlashCommandMenu,
  useSlashCommandWizard,
} from '../../components/SlashCommandWizard';
import {
  GhostMirrorOverlay,
  useGhostWordCompletion,
  type GhostWordCompletionBinding,
} from '../../components/useGhostWordCompletion';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  prettifyComposerChange,
  replaceAgentMentionHandles,
} from '../../lib/identityPrettifier';
import './modals.scss';

export function NewThreadModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
    viewer,
    projects,
    newThreadModalOpen,
    newThreadDefaultProjectId,
    userThreadDraftsByViewer,
    lastAgentRename,
    closeNewThreadModal,
    saveThreadDraft,
    deleteThreadDraft,
    createThread,
    openThread,
  } = useStudio();

  const viewerDrafts = userThreadDraftsByViewer[viewer] ?? [];
  const savedDraft = viewerDrafts[0] ?? null;

  const [prompt, setPrompt] = useState('');
  const [resolvedProjectId, setResolvedProjectId] = useState<string | null>(null);
  const [draftConfirmOpen, setDraftConfirmOpen] = useState(false);

  const canvasRef = useRef<HTMLDivElement | null>(null);
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const ghostCompletionRef = useRef<GhostWordCompletionBinding | null>(null);
  const closeSlashRef = useRef<() => void>(() => {});

  const mentionWizard = useMentionCompletionWizard({
    text: prompt,
    onChangeText: setPrompt,
    textareaRef: promptRef,
    anchorContainerRef: canvasRef,
    placement: 'below-caret',
    originThread: null,
    active: newThreadModalOpen,
    paused: draftConfirmOpen,
    onBeforeOpen: () => {
      closeSlashRef.current();
      ghostCompletionRef.current?.clearGhost();
    },
    onCaretRestored: () => {
      ghostCompletionRef.current?.handleSelect();
    },
  });

  const slashWizard = useSlashCommandWizard({
    text: prompt,
    onChangeText: setPrompt,
    textareaRef: promptRef,
    anchorContainerRef: canvasRef,
    placement: 'below-caret',
    active: newThreadModalOpen,
    paused: draftConfirmOpen,
    onBeforeOpen: () => {
      mentionWizard.closeReset();
      ghostCompletionRef.current?.clearGhost();
    },
    onCaretRestored: () => {
      ghostCompletionRef.current?.handleSelect();
    },
    onNavigateSettings: () => {
      closeNewThreadModal();
    },
  });
  closeSlashRef.current = slashWizard.closeReset;

  const ghostCompletion = useGhostWordCompletion({
    text: prompt,
    viewerScope: viewer,
    textareaRef: promptRef,
    disabled: Boolean(
      mentionWizard.isOpen ||
        mentionWizard.spawningAgent ||
        slashWizard.isOpen ||
        slashWizard.mintingLease ||
        draftConfirmOpen,
    ),
    onApplyText: (nextValue, nextCursor) => {
      mentionWizard.scheduleCaret(nextCursor);
      setPrompt(nextValue);
    },
  });
  ghostCompletionRef.current = ghostCompletion;

  const talkableProjects = useMemo(
    () =>
      projects.filter(
        (proj) =>
          proj.status !== 'archived' &&
          (proj.creator === viewer ||
            proj.members.some(
              (m) =>
                m.address === viewer &&
                (m.permission === 'talk' || m.permission === 'admin'),
            )),
      ),
    [projects, viewer],
  );

  useEffect(() => {
    if (!newThreadModalOpen) {
      mentionWizard.closeReset();
      slashWizard.closeReset();
      return undefined;
    }

    const targetProjectId =
      newThreadDefaultProjectId &&
      talkableProjects.some((p) => p.id === newThreadDefaultProjectId)
        ? newThreadDefaultProjectId
        : null;

    setResolvedProjectId(targetProjectId);
    setPrompt(savedDraft ? savedDraft.prompt : '');
    mentionWizard.closeReset();
    slashWizard.closeReset();
    setDraftConfirmOpen(false);

    const rafId = window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) {
        el.focus();
        const end = el.value.length;
        el.setSelectionRange(end, end);
      }
    });
    return () => window.cancelAnimationFrame(rafId);
    // Re-sync target project (global -> Uncategorized null, project button -> projectId) and recover buffered draft text.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [newThreadModalOpen, newThreadDefaultProjectId]);

  useEffect(() => {
    if (!newThreadModalOpen || !lastAgentRename) return;
    setPrompt((prev) =>
      replaceAgentMentionHandles(
        prev,
        lastAgentRename.fromAddress,
        lastAgentRename.toAddress,
      ),
    );
  }, [lastAgentRename, newThreadModalOpen]);

  const requestExit = useCallback((): boolean => {
    mentionWizard.closeReset();
    slashWizard.closeReset();
    if (prompt.trim().length > 0) {
      setDraftConfirmOpen(true);
      return false;
    }
    if (savedDraft) {
      deleteThreadDraft(savedDraft.id);
    }
    closeNewThreadModal();
    return true;
  }, [closeNewThreadModal, deleteThreadDraft, mentionWizard, prompt, savedDraft]);

  if (!newThreadModalOpen) return null;

  const handleSubmit = () => {
    const trimmedPrompt = prompt.trim();
    if (!trimmedPrompt || mentionWizard.spawningAgent || slashWizard.mintingLease) return;

    ghostCompletion.clearGhost();
    mentionWizard.closeReset();
    slashWizard.closeReset();

    const createdId = createThread({
      title: '',
      prompt: trimmedPrompt,
      projectId: resolvedProjectId,
      summaryAgent: null,
    });

    if (createdId && savedDraft) {
      deleteThreadDraft(savedDraft.id);
    }

    closeNewThreadModal();
    if (createdId) {
      openThread(createdId);
    }
  };

  const handleSaveDraft = () => {
    saveThreadDraft({
      id: savedDraft?.id ?? null,
      title: '',
      prompt,
      projectId: resolvedProjectId,
      summaryAgent: null,
    });
    setDraftConfirmOpen(false);
    closeNewThreadModal();
  };

  const handleAbandonDraft = () => {
    if (savedDraft) {
      deleteThreadDraft(savedDraft.id);
    }
    setDraftConfirmOpen(false);
    closeNewThreadModal();
  };

  const carbonTheme = theme === 'dark' ? 'g100' : 'white';

  const mainModalNode = (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open={newThreadModalOpen}
        size="lg"
        isFullWidth
        className="cb-stacked-modal cb-nt-floating-modal"
        containerClassName="cb-nt-floating-container"
        preventCloseOnClickOutside={Boolean(
          mentionWizard.isOpen || slashWizard.isOpen || draftConfirmOpen,
        )}
        onClose={() => {
          if (mentionWizard.isOpen || slashWizard.isOpen || draftConfirmOpen) return false;
          return requestExit();
        }}
        data-testid="new-thread-floating-modal"
      >
        <ModalBody className="cb-nt-floating-body">
          <div ref={canvasRef} className="cb-nt-canvas">
            <GhostMirrorOverlay
              text={prompt}
              cursor={ghostCompletion.cursor}
              ghostSuffix={ghostCompletion.ghostSuffix}
              mirrorRef={ghostCompletion.mirrorRef}
              className="cb-nt-ghost-mirror"
              testId="new-thread-ghost"
            />
            <textarea
              id="new-thread-prompt-input"
              ref={promptRef}
              className="cb-nt-borderless-textarea"
              aria-label={t('newThreadInitialPrompt')}
              placeholder={t('newThreadPromptPlaceholder')}
              value={prompt}
              onSelect={ghostCompletion.handleSelect}
              onFocus={ghostCompletion.handleFocus}
              onBlur={ghostCompletion.handleBlur}
              onCompositionStart={ghostCompletion.handleCompositionStart}
              onCompositionEnd={ghostCompletion.handleCompositionEnd}
              onScroll={ghostCompletion.handleScroll}
              onMouseDown={() => {
                if (mentionWizard.isOpen) {
                  mentionWizard.closeReset();
                }
                if (slashWizard.isOpen) {
                  slashWizard.closeReset();
                }
              }}
              onChange={(e) => {
                const rawVal = e.target.value;
                const rawCursor = e.target.selectionStart ?? rawVal.length;
                if (mentionWizard.interceptTextareaChange(rawVal, rawCursor)) {
                  return;
                }
                if (slashWizard.interceptTextareaChange(rawVal, rawCursor)) {
                  return;
                }
                const settled = ghostCompletion.preprocessChange(rawVal, rawCursor);
                const prettified = prettifyComposerChange(settled.value, settled.cursor);
                if (prettified.value !== rawVal) {
                  mentionWizard.scheduleCaret(prettified.cursor);
                }
                setPrompt(prettified.value);
              }}
              onKeyDown={(e) => {
                if (mentionWizard.handleTextareaKeyDown(e)) {
                  return;
                }
                if (slashWizard.handleTextareaKeyDown(e)) {
                  return;
                }
                if (ghostCompletion.handleKeyDown(e)) {
                  return;
                }
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                  e.preventDefault();
                  handleSubmit();
                }
              }}
            />

            <MentionCompletionMenu
              {...mentionWizard.menuProps}
              testIdPrefix="nt-completion"
            />
            <SlashCommandMenu
              {...slashWizard.menuProps}
              testIdPrefix="nt-slash"
            />
          </div>

          <div className="cb-nt-actions-bar">
            <Button
              kind="secondary"
              size="2xl"
              className="cb-nt-action-btn"
              onClick={() => {
                requestExit();
              }}
              data-testid="new-thread-exit-btn"
            >
              {t('newThreadExitBtn')}
            </Button>
            <Button
              kind="primary"
              size="2xl"
              className="cb-nt-action-btn"
              disabled={
                !prompt.trim() ||
                mentionWizard.spawningAgent ||
                slashWizard.mintingLease
              }
              onClick={handleSubmit}
              data-testid="new-thread-create-btn"
            >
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
        open={draftConfirmOpen}
        size="sm"
        className="cb-stacked-modal cb-nt-draft-confirm-modal"
        onClose={() => {
          setDraftConfirmOpen(false);
          mentionWizard.scheduleCaret();
        }}
        data-testid="new-thread-draft-confirm-modal"
      >
        <ModalHeader
          title={t('newThreadDraftConfirmTitle')}
          iconDescription={tc('close')}
        />
        <ModalBody>
          <p>{t('newThreadDraftConfirmBody')}</p>
        </ModalBody>
        <ModalFooter>
          <Button
            kind="danger--tertiary"
            onClick={handleAbandonDraft}
            data-testid="new-thread-draft-discard-btn"
          >
            {t('newThreadDraftDiscard')}
          </Button>
          <Button
            kind="secondary"
            onClick={() => {
              setDraftConfirmOpen(false);
              mentionWizard.scheduleCaret();
            }}
            data-testid="new-thread-draft-keep-btn"
          >
            {t('newThreadDraftKeep')}
          </Button>
          <Button
            kind="primary"
            disabled={!prompt.trim()}
            onClick={handleSaveDraft}
            data-testid="new-thread-draft-save-btn"
          >
            {t('newThreadSaveDraftBtn')}
          </Button>
        </ModalFooter>
      </ComposedModal>
    </Theme>
  ) : null;

  if (typeof document !== 'undefined' && document.body) {
    return (
      <>
        {createPortal(mainModalNode, document.body)}
        {draftConfirmNode ? createPortal(draftConfirmNode, document.body) : null}
      </>
    );
  }

  return (
    <>
      {mainModalNode}
      {draftConfirmNode}
    </>
  );
}
