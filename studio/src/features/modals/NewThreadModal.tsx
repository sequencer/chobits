import { memo, useCallback, useEffect, useId, useMemo, useRef, useState, type ClipboardEvent, type DragEvent } from 'react';
import { createPortal } from 'react-dom';
import {
  Button,
  Checkbox,
  ComposedModal,
  IconButton,
  InlineLoading,
  InlineNotification,
  ModalBody,
  ModalFooter,
  ModalHeader,
  TextInput,
  Theme,
  Toggle,
} from '@carbon/react';
import { Add, At, Attachment as AttachmentIcon, Branch, Checkmark, Close, Locked, RecentlyViewed, SendAlt } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { DraftSecretGrants, SlashCommandMenu, useSlashCommandWizard } from '../../components/SlashCommandWizard';
import { useDraftSecretGrants } from '../../lib/secretLeaseTokens';
import { GhostMirrorOverlay, useGhostWordCompletion, type GhostWordCompletionBinding } from '../../components/useGhostWordCompletion';
import { buildBatchProgress, UploadProgressBar, type UploadBatchProgress } from '../../components/UploadProgressBar';
import { useI18n, useSliceT } from '../../i18n';
import { DropdownField } from '../../components/DropdownField';
import { apiUploadBlob, testGitRepository } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { STORE_MESSAGES } from '../../i18n/storeMessages';
import { replaceAgentMentionHandles } from '../../lib/identityPrettifier';
import { rememberStagedMediaBlob } from '../../lib/mediaPreview';
import type {
  Attachment,
  GitCloneHistoryEntry,
  SpawnAgentInput,
  ThreadRepositoryAccessMode,
  ThreadRepositoryAuth,
  ThreadRepositoryInput,
} from '../../types/models';
import { ComposerAttachments } from '../thread/ComposerAttachments';
import { prepareThreadAgent, selectedThreadAgent, threadAgentDraftAddress } from './newThreadIsland';
import './modals.scss';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';
import '../../styles/carbon-tooltip.scss';

function deriveClientRepoDir(repoUrl: string, explicitDir?: string): string {
  const trimmed = explicitDir?.trim();
  if (trimmed) return trimmed;
  const cleaned = repoUrl.trim().replace(/\/+$/, '');
  const seg = cleaned.split('/').pop() ?? cleaned.split(':').pop() ?? '';
  return seg.replace(/\.git$/i, '').trim() || 'repo';
}

function repoInputFromHistory(entry: GitCloneHistoryEntry, secrets: readonly { id: string }[]): ThreadRepositoryInput {
  const validSecret = entry.secretId && secrets.some((s) => s.id === entry.secretId) ? entry.secretId : null;
  const auth: ThreadRepositoryAuth = entry.secretMissing || (entry.auth !== 'none' && !validSecret) ? 'none' : entry.auth;
  const accessMode: ThreadRepositoryAccessMode = auth === 'none' ? 'readOnly' : entry.accessMode;
  return {
    repoUrl: entry.repoUrl,
    dir: entry.dir,
    ...(entry.baseRef ? { baseRef: entry.baseRef } : {}),
    shallow: entry.shallow,
    auth,
    ...(auth === 'token' || auth === 'password' ? { username: entry.username } : {}),
    ...(auth !== 'none' ? { secretId: validSecret } : {}),
    accessMode,
    allowForcePush: accessMode === 'push' && entry.allowForcePush,
    autoClone: true,
  };
}

const NewThreadModalBody = memo(function NewThreadModalBody() {
  const { locale, tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const thread = useSliceT(THREAD_MESSAGES);
  const tStore = useSliceT(STORE_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const repoIdPrefix = useId();
  const actions = useStudioActions();
  const {
    theme, viewer, completionModel, projects, identities, defaultProjectId,
    savedDraft: initialDraft, lastAgentRename, canTalkInProject, gitCloneHistory, secrets,
  } = useStudioSelector(
    (s) => ({
      theme: s.theme, viewer: s.viewer, completionModel: s.completionModel, projects: s.projects,
      identities: s.identities, defaultProjectId: s.newThreadDefaultProjectId,
      savedDraft: (s.userThreadDraftsByViewer[s.viewer] ?? [])[0] ?? null, lastAgentRename: s.lastAgentRename,
      canTalkInProject: s.canTalkInProject,
      gitCloneHistory: s.gitCloneHistory,
      secrets: s.secrets,
    }),
    shallowEqual,
  );

  const talkableProjects = useMemo(
    () => projects.filter((p) => p.status !== 'archived' && canTalkInProject(p)),
    [canTalkInProject, projects],
  );
  // Keep the content and its version together across bootstrap refreshes.
  const [savedDraft] = useState(initialDraft);
  const [prompt, setPrompt] = useState(() => savedDraft?.prompt ?? '');
  const [agentDraft, setAgentDraft] = useState<SpawnAgentInput | null>(savedDraft?.spawnAgent ?? null);
  const spawnAgent = selectedThreadAgent(prompt, agentDraft);
  const preferredProject = defaultProjectId ?? savedDraft?.projectId;
  const resolvedProjectId = preferredProject && talkableProjects.some((p) => p.id === preferredProject) ? preferredProject : null;

  const [repositories, setRepositories] = useState<ThreadRepositoryInput[]>(() => savedDraft?.repositories ?? []);
  const [addingCustomRepo, setAddingCustomRepo] = useState(false);
  const [customUrl, setCustomUrl] = useState('');
  const [customDir, setCustomDir] = useState('');
  const [customRef, setCustomRef] = useState('');
  const [customAuth, setCustomAuth] = useState<ThreadRepositoryAuth>('none');
  const [customUsername, setCustomUsername] = useState('');
  const [customSecretId, setCustomSecretId] = useState<string | null>(null);
  const [customShallow, setCustomShallow] = useState(true);
  const [customAccess, setCustomAccess] = useState<ThreadRepositoryAccessMode>('readOnly');
  const [customForcePush, setCustomForcePush] = useState(false);
  const [customAutoClone, setCustomAutoClone] = useState(true);
  const [customBranches, setCustomBranches] = useState<string[]>([]);
  const [testingCustomRepo, setTestingCustomRepo] = useState(false);
  const [customRepoError, setCustomRepoError] = useState<string | null>(null);

  const [submitting, setSubmitting] = useState(false);
  const [submitError, setSubmitError] = useState<string | null>(null);
  const [draftActionBusy, setDraftActionBusy] = useState(false);
  const [draftError, setDraftError] = useState<string | null>(null);

  const [attachedCopies, setAttachedCopies] = useState<Attachment[]>(() => savedDraft?.attachments ?? []);
  const grants = useDraftSecretGrants(null);
  const hasContent = Boolean(prompt.trim() || grants.length || attachedCopies.length || repositories.length);
  const [attachingCopy, setAttachingCopy] = useState(false);
  const [uploadProgress, setUploadProgress] = useState<UploadBatchProgress | null>(null);
  const [attachError, setAttachError] = useState<string | null>(null);
  const [failedAttachFiles, setFailedAttachFiles] = useState<File[]>([]);

  const copyFileInputRef = useRef<HTMLInputElement | null>(null);
  const [draftConfirmOpen, setDraftConfirmOpen] = useState(false);
  const [imageLightboxOpen, setImageLightboxOpen] = useState(false);

  const canvasRef = useRef<HTMLDivElement | null>(null);
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const ghostRef = useRef<GhostWordCompletionBinding | null>(null);
  const closeSlashRef = useRef<() => void>(() => {});

  const mentionWizard = useMentionCompletionWizard({
    text: prompt, onChangeText: setPrompt, textareaRef: promptRef, anchorContainerRef: canvasRef,
    placement: 'below-caret', originThread: null, active: true, paused: draftConfirmOpen || imageLightboxOpen,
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
    placement: 'below-caret', active: true, paused: draftConfirmOpen || imageLightboxOpen,
    onBeforeOpen: () => { mentionWizard.closeReset(); ghostRef.current?.clearGhost(); },
    onCaretRestored: () => ghostRef.current?.handleSelect(),
    onNavigateSettings: () => actions.closeNewThreadModal(),
  });

  const ghostCompletion = useGhostWordCompletion({
    text: prompt, viewerScope: viewer, completionModel, textareaRef: promptRef,
    disabled: Boolean(mentionWizard.isOpen || mentionWizard.spawningAgent || slashWizard.isOpen || slashWizard.mintingLease || draftConfirmOpen || imageLightboxOpen),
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

  const clearCustomRepoFields = () => {
    setCustomUrl('');
    setCustomDir('');
    setCustomRef('');
    setCustomAuth('none');
    setCustomUsername('');
    setCustomSecretId(null);
    setCustomShallow(true);
    setCustomAccess('readOnly');
    setCustomForcePush(false);
    setCustomAutoClone(true);
    setCustomBranches([]);
    setCustomRepoError(null);
  };

  const closeCustomRepoPanel = () => {
    clearCustomRepoFields();
    setAddingCustomRepo(false);
  };

  const handleTestCustomRepo = async () => {
    const url = customUrl.trim();
    if (!url || testingCustomRepo) return;
    setTestingCustomRepo(true);
    setCustomRepoError(null);
    try {
      const res = await testGitRepository({
        repoUrl: url,
        ...(customRef.trim() ? { baseRef: customRef.trim() } : {}),
        auth: customAuth,
        ...(customAuth === 'token' || customAuth === 'password' ? { username: customUsername.trim() } : {}),
        ...(customAuth !== 'none' ? { secretId: customSecretId } : {}),
      });
      setCustomBranches(res.branches ?? []);
      if (!customRef.trim() && res.baseRef) setCustomRef(res.baseRef);
      if (!customDir.trim() && res.dir) setCustomDir(res.dir);
    } catch (err) {
      setCustomRepoError(formatServiceErrorMessage(err, locale));
    } finally {
      setTestingCustomRepo(false);
    }
  };

  const handleAddCustomRepo = () => {
    const url = customUrl.trim();
    if (!url) return;
    const dir = deriveClientRepoDir(url, customDir);
    if (repositories.some((r) => deriveClientRepoDir(r.repoUrl, r.dir).toLowerCase() === dir.toLowerCase())) {
      setCustomRepoError(`${dir}: already added`);
      return;
    }
    const nextEntry: ThreadRepositoryInput = {
      repoUrl: url,
      dir,
      ...(customRef.trim() ? { baseRef: customRef.trim() } : {}),
      shallow: customShallow,
      auth: customAuth,
      ...(customAuth === 'token' || customAuth === 'password' ? { username: customUsername.trim() } : {}),
      ...(customAuth !== 'none' ? { secretId: customSecretId } : {}),
      accessMode: customAuth === 'none' ? 'readOnly' : customAccess,
      allowForcePush: customAuth !== 'none' && customAccess === 'push' && customForcePush,
      autoClone: customAutoClone,
    };
    setRepositories((prev) => [...prev, nextEntry]);
    closeCustomRepoPanel();
  };

  const deleteEmptySavedDraftAndClose = useCallback(async (draftId: string) => {
    setDraftActionBusy(true);
    setSubmitError(null);
    const res = await actions.deleteThreadDraft(draftId, savedDraft?.version);
    setDraftActionBusy(false);
    if (res.error) {
      setSubmitError(res.error);
      return;
    }
    actions.closeNewThreadModal();
  }, [actions, savedDraft]);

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
    const totalBatchBytes = list.reduce((sum, file) => sum + file.size, 0);
    let completedBytes = 0;
    try {
      const staged: Attachment[] = [];
      for (let i = 0; i < list.length; i += 1) {
        const file = list[i]!;
        const fileName = file.name || 'upload.bin';
        const baseCompleted = completedBytes;
        setUploadProgress(buildBatchProgress({
          fileName,
          fileIndex: i + 1,
          totalFiles: list.length,
          completedBytes: baseCompleted,
          totalBatchBytes,
          fileProgress: { phase: 'hashing', loaded: 0, total: file.size, percent: 0 },
        }));
        try {
          const uploaded = await apiUploadBlob(file, undefined, {
            onProgress: (fileProgress) => {
              setUploadProgress(buildBatchProgress({
                fileName,
                fileIndex: i + 1,
                totalFiles: list.length,
                completedBytes: baseCompleted,
                totalBatchBytes,
                fileProgress,
              }));
            },
          });
          if (uploaded.sha256) rememberStagedMediaBlob(uploaded.sha256, file);
          staged.push(uploaded);
        } catch (err) {
          if (!firstErr) firstErr = err;
          failed.push(file);
        } finally {
          completedBytes += file.size;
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
      setUploadProgress(null);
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

  const canSaveDraft = Boolean(prompt.trim() || attachedCopies.length);
  const canSubmit = canSaveDraft || grants.length > 0;

  const handleSubmit = async () => {
    const trimmed = prompt.trim();
    if (!canSubmit || submitting || attachingCopy || mentionWizard.spawningAgent || slashWizard.mintingLease) return;
    ghostCompletion.clearGhost(); mentionWizard.closeReset(); slashWizard.closeReset();
    setSubmitting(true);
    setSubmitError(null);

    const res = await actions.createThread({
      ...(repositories.length > 0 ? { repositories } : {}),
      title: '',
      prompt: trimmed,
      projectId: resolvedProjectId,
      summaryAgent: null,
      spawnAgent,
      draftId: savedDraft?.id,
      draftVersion: savedDraft?.version,
      ...(attachedCopies.length > 0 ? { attachments: attachedCopies } : {}),
    });
    if (res.error) {
      setSubmitError(res.error);
      setSubmitting(false);
      return;
    }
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
    const res = await actions.deleteThreadDraft(savedDraft?.id, savedDraft?.version);
    setDraftActionBusy(false);
    if (res.error) {
      setDraftError(res.error);
      return;
    }
    setDraftConfirmOpen(false);
    actions.closeNewThreadModal();
  };

  const handleSaveDraft = async () => {
    if (draftActionBusy || !canSaveDraft) return;
    setDraftActionBusy(true);
    setDraftError(null);
    const res = await actions.saveThreadDraft({
      attachments: attachedCopies,
      ...(repositories.length > 0 ? { repositories } : {}),
      id: savedDraft?.id ?? null,
      version: savedDraft?.version,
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
  const blockingOverlay = Boolean(mentionWizard.isOpen || slashWizard.isOpen || draftConfirmOpen || imageLightboxOpen);

  const handleMainCloseRef = useRef<() => boolean>(() => false);
  const handleConfirmCloseRef = useRef<() => boolean | void>(() => false);
  useEffect(() => {
    handleMainCloseRef.current = () =>
      blockingOverlay || attachingCopy || submitting || draftActionBusy ? false : requestExit();
    handleConfirmCloseRef.current = () => (draftActionBusy ? false : handleCloseConfirm());
  });
  const handleMainClose = useCallback(() => handleMainCloseRef.current(), []);
  const handleConfirmClose = useCallback(() => handleConfirmCloseRef.current(), []);

  const customIsHttps = !customUrl.trim() || customUrl.trim().startsWith('https://');
  const customAuthOpts: [ThreadRepositoryAuth, string][] = customIsHttps
    ? [['none', git('none')], ['token', git('token')], ['password', git('password')]]
    : [['sshKey', git('sshKey')]];
  const secretOpts: [string, string][] = [['', git('selectSecret')], ...secrets.map((s): [string, string] => [s.id, s.name])];
  const validCustomSecretId = customSecretId && secrets.some((s) => s.id === customSecretId) ? customSecretId : null;
  const canSubmitCustomRepo = Boolean(
    customUrl.trim() &&
    (customAuth === 'none' || validCustomSecretId) &&
    ((customAuth !== 'token' && customAuth !== 'password') || customUsername.trim()),
  );

  const hasAutoCloneRepos = repositories.some((r) => r.autoClone !== false);
  const repoSummary = repositories.length === 0
    ? git('noGitRepository')
    : repositories.length === 1
      ? deriveClientRepoDir(repositories[0]!.repoUrl)
      : git('attachedCount', { count: repositories.length });

  const mainModalNode = (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open size="lg" isFullWidth className="cb-stacked-modal cb-nt-floating-modal" containerClassName="cb-nt-floating-container"
        preventCloseOnClickOutside={blockingOverlay || attachingCopy || submitting || draftActionBusy}
        onClose={handleMainClose} data-testid="new-thread-floating-modal"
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
            className={`cb-nt-canvas${addingCustomRepo ? ' is-compact' : ''}`}
            onDragOver={(e) => { if (e.dataTransfer.types.includes('Files')) e.preventDefault(); }}
            onDrop={handleCanvasDrop}
          >
            <div className="cb-nt-exit">
              <IconButton
                kind="ghost"
                size="lg"
                align="bottom-end"
                className="cb-nt-tool-btn"
                label={t('newThreadExitBtn')}
                disabled={attachingCopy || submitting || draftActionBusy || mentionWizard.spawningAgent || slashWizard.mintingLease}
                data-testid="new-thread-exit-btn"
                onClick={requestExit}
              >
                <Close size={20} />
              </IconButton>
            </div>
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

          <div className="cb-nt-meta-stack">
            <DraftSecretGrants threadId={null} grants={grants} />
            <ComposerAttachments
              attachments={attachedCopies}
              draftText={prompt}
              threadId={null}
              tagLabel="name"
              className="cb-nt-attached-copies cb-nt-composer-attachments"
              testId={attachedCopies.length > 0 ? 'new-thread-attached-copies' : undefined}
              onRemoveAttachment={(uri) => setAttachedCopies((prev) => prev.filter((a) => a.uri !== uri))}
              onError={(err) => setAttachError(err.message)}
              onLightboxOpenChange={setImageLightboxOpen}
            />
            {uploadProgress && (
              <UploadProgressBar
                progress={uploadProgress}
                variant="inline"
                testId="new-thread-upload-progress"
              />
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
            {spawnAgent && <div className="cb-modal-helper">{t('newThreadAgentPending', { name: spawnAgent.name ?? '' })}</div>}
          </div>

          {addingCustomRepo && (
            <div
              className="cb-nt-repo-panel"
              data-testid="new-thread-repo-panel"
              onKeyDown={(e) => {
                if (e.key === 'Escape' && e.defaultPrevented) e.stopPropagation();
              }}
            >
              <div className="cb-nt-repo-left" data-testid="new-thread-repo-left">
                <div className="cb-nt-repo-added" data-testid="new-thread-selected-repos">
                  <div className="cb-nt-repo-section-label">
                    <Branch size={14} aria-hidden="true" />
                    <span>{git('title')}</span>
                  </div>
                  {repositories.length === 0 ? (
                    <div className="cb-modal-helper">{git('noGitRepository')}</div>
                  ) : (
                    <div className="cb-nt-repo-list">
                      {repositories.map((repo) => {
                        const dir = deriveClientRepoDir(repo.repoUrl, repo.dir);
                        const modeLabel = repo.accessMode === 'push' ? git('accessPushTag') : git('accessReadOnlyTag');
                        const cloneLabel = repo.autoClone === false ? ` · ${git('onDemandTag')}` : '';
                        return (
                          <button
                            key={`${dir}:${repo.repoUrl}`}
                            type="button"
                            className="cb-nt-repo-item"
                            disabled={submitting}
                            aria-label={git('detachRepo', { name: dir })}
                            onClick={() => setRepositories((prev) => prev.filter((r) => r !== repo))}
                          >
                            <span>
                              <span className="cb-nt-repo-dir">{dir}</span>
                              {repo.baseRef && ` (${repo.baseRef})`} · {modeLabel}{cloneLabel}
                            </span>
                            <Close size={16} aria-hidden="true" />
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>

                <div className="cb-nt-repo-history" data-testid="new-thread-repo-history">
                  <div className="cb-nt-repo-section-label">
                    <RecentlyViewed size={14} aria-hidden="true" />
                    <span>{git('recentHistory')}</span>
                  </div>
                  {gitCloneHistory.length === 0 ? (
                    <div className="cb-modal-helper">{git('recentHistoryEmpty')}</div>
                  ) : (
                    <div className="cb-nt-repo-list">
                      {gitCloneHistory.slice(0, 6).map((entry) => {
                        const dirKey = deriveClientRepoDir(entry.repoUrl, entry.dir).toLowerCase();
                        const matches = (r: ThreadRepositoryInput) =>
                          deriveClientRepoDir(r.repoUrl, r.dir).toLowerCase() === dirKey || r.repoUrl === entry.repoUrl;
                        const selected = repositories.some(matches);
                        return (
                          <button
                            key={entry.repoUrl}
                            type="button"
                            className="cb-nt-repo-item"
                            disabled={submitting}
                            aria-pressed={selected}
                            data-testid={`new-thread-history-${entry.dir}`}
                            onClick={() => {
                              if (selected) {
                                setRepositories((prev) => prev.filter((r) => !matches(r)));
                                return;
                              }
                              setRepositories((prev) => [...prev, repoInputFromHistory(entry, secrets)]);
                              setAddingCustomRepo(false);
                            }}
                          >
                            <span>
                              <span className="cb-nt-repo-dir">{entry.dir}</span>
                              {entry.baseRef && ` (${entry.baseRef})`}
                            </span>
                            {selected && <Checkmark size={16} aria-hidden="true" />}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>

              <div className="cb-nt-repo-right" data-testid="new-thread-repo-right">
                <div className="cb-modal-stack-sm" data-testid="new-thread-custom-repo-form">
                  <TextInput
                    id={`${repoIdPrefix}-url`}
                    size="sm"
                    labelText={git('url')}
                    helperText={git('urlHint')}
                    value={customUrl}
                    disabled={submitting || testingCustomRepo}
                    onChange={(e) => {
                      const val = e.target.value;
                      setCustomUrl(val);
                      setCustomBranches([]);
                      setCustomRepoError(null);
                      if (val.trim() && !val.trim().startsWith('https://')) setCustomAuth('sshKey');
                      else if (customAuth === 'sshKey') setCustomAuth('none');
                    }}
                  />
                  <TextInput
                    id={`${repoIdPrefix}-dir`}
                    size="sm"
                    labelText={git('dirLabel')}
                    placeholder={git('dirPlaceholder')}
                    value={customDir}
                    disabled={submitting || testingCustomRepo}
                    onChange={(e) => setCustomDir(e.target.value)}
                  />
                  <DropdownField
                    id={`${repoIdPrefix}-auth`}
                    size="sm"
                    label={git('auth')}
                    value={customAuthOpts.some(([k]) => k === customAuth) ? customAuth : customAuthOpts[0]![0]}
                    disabled={submitting || testingCustomRepo}
                    options={customAuthOpts}
                    onChange={(nextAuth) => {
                      setCustomAuth(nextAuth);
                      if (nextAuth === 'none') {
                        setCustomUsername('');
                        setCustomSecretId(null);
                        setCustomAccess('readOnly');
                        setCustomForcePush(false);
                      } else if (nextAuth === 'sshKey') {
                        setCustomUsername('');
                      }
                    }}
                  />
                  {(customAuth === 'token' || customAuth === 'password') && (
                    <TextInput
                      id={`${repoIdPrefix}-user`}
                      size="sm"
                      labelText={git('username')}
                      value={customUsername}
                      disabled={submitting || testingCustomRepo}
                      onChange={(e) => setCustomUsername(e.target.value)}
                    />
                  )}
                  {customAuth !== 'none' && (
                    <DropdownField
                      id={`${repoIdPrefix}-secret`}
                      size="sm"
                      label={git('secret')}
                      value={validCustomSecretId ?? ''}
                      disabled={submitting || testingCustomRepo}
                      options={secretOpts}
                      onChange={(v) => setCustomSecretId(v || null)}
                    />
                  )}
                  {customBranches.length > 0 ? (
                    <DropdownField
                      id={`${repoIdPrefix}-branch-select`}
                      size="sm"
                      label={git('branch')}
                      value={customBranches.includes(customRef) ? customRef : ''}
                      disabled={submitting || testingCustomRepo}
                      options={[['', git('remote')], ...customBranches.map((b): [string, string] => [b, b])]}
                      onChange={setCustomRef}
                    />
                  ) : (
                    <TextInput
                      id={`${repoIdPrefix}-branch`}
                      size="sm"
                      labelText={git('branch')}
                      placeholder={git('branchPlaceholder')}
                      value={customRef}
                      disabled={submitting || testingCustomRepo}
                      onChange={(e) => setCustomRef(e.target.value)}
                    />
                  )}
                  <DropdownField
                    id={`${repoIdPrefix}-depth`}
                    size="sm"
                    label={git('depth')}
                    value={customShallow ? 'shallow' : 'full'}
                    disabled={submitting || testingCustomRepo}
                    options={[['shallow', git('shallow')], ['full', git('full')]]}
                    onChange={(v) => setCustomShallow(v === 'shallow')}
                  />
                  {customAuth !== 'none' && (
                    <>
                      <DropdownField
                        id={`${repoIdPrefix}-access`}
                        size="sm"
                        label={git('accessMode')}
                        value={customAccess}
                        disabled={submitting || testingCustomRepo}
                        options={[['readOnly', git('accessReadOnly')], ['push', git('accessPush')]]}
                        onChange={(next) => {
                          setCustomAccess(next);
                          if (next !== 'push') setCustomForcePush(false);
                        }}
                      />
                      {customAccess === 'push' && (
                        <Checkbox
                          id={`${repoIdPrefix}-force`}
                          labelText={git('allowForcePush')}
                          checked={customForcePush}
                          disabled={submitting || testingCustomRepo}
                          onChange={(_e, { checked }) => setCustomForcePush(checked)}
                        />
                      )}
                    </>
                  )}
                  <Toggle
                    id={`${repoIdPrefix}-autoclone`}
                    size="sm"
                    labelText={git('autoCloneLabel')}
                    labelA={git('onDemandTag')}
                    labelB={git('cloneNow')}
                    toggled={customAutoClone}
                    disabled={submitting || testingCustomRepo}
                    onToggle={setCustomAutoClone}
                  />
                  {customRepoError && (
                    <InlineNotification
                      kind="error"
                      lowContrast
                      title={customRepoError}
                      onCloseButtonClick={() => setCustomRepoError(null)}
                    />
                  )}
                  <div className="cb-wb-row-wrap">
                    <Button
                      kind="tertiary"
                      size="sm"
                      disabled={!canSubmitCustomRepo || testingCustomRepo || submitting}
                      onClick={() => void handleTestCustomRepo()}
                    >
                      {testingCustomRepo ? git('checking') : git('test')}
                    </Button>
                    <Button kind="ghost" size="sm" onClick={closeCustomRepoPanel}>{git('cancel')}</Button>
                    <Button
                      kind="primary"
                      size="sm"
                      renderIcon={Add}
                      disabled={!canSubmitCustomRepo || testingCustomRepo || submitting}
                      data-testid="new-thread-custom-repo-confirm"
                      onClick={handleAddCustomRepo}
                    >
                      {git('addRepo')}
                    </Button>
                  </div>
                </div>
              </div>
            </div>
          )}

          <div className="cb-nt-bottom-bar" data-testid="new-thread-bottom-bar">
            <div className="cb-nt-toolbar-left">
              <input
                ref={copyFileInputRef}
                type="file"
                multiple
                hidden
                aria-hidden="true"
                data-testid="new-thread-attach-copy-input"
                onChange={(e) => void handleSelectAttachCopies(e.target.files)}
              />
              <IconButton
                kind="ghost"
                size="md"
                align="top-start"
                className="cb-nt-tool-btn"
                label={attachingCopy ? t('newThreadAttachingStatus') : t('newThreadAttachCopyBtn')}
                disabled={attachingCopy || submitting}
                data-testid="new-thread-attach-copy-btn"
                onClick={() => copyFileInputRef.current?.click()}
              >
                <AttachmentIcon size={16} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="md"
                align="top-start"
                className="cb-nt-tool-btn"
                label={thread('btnMention')}
                isSelected={mentionWizard.isOpen}
                aria-expanded={mentionWizard.isOpen}
                disabled={submitting || mentionWizard.spawningAgent || slashWizard.mintingLease}
                data-testid="new-thread-mention-btn"
                onClick={mentionWizard.toggleAtCursor}
              >
                <At size={16} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="md"
                align="top-start"
                className="cb-nt-tool-btn"
                label={thread('btnInsertSecret')}
                isSelected={slashWizard.isOpen}
                aria-expanded={slashWizard.isOpen}
                disabled={submitting || mentionWizard.spawningAgent || slashWizard.mintingLease}
                data-testid="new-thread-secret-btn"
                onClick={slashWizard.toggleAtCursor}
              >
                <Locked size={16} />
              </IconButton>
              <IconButton
                kind="ghost"
                size="md"
                align="top-start"
                className={`cb-nt-tool-btn${repositories.length ? ' has-repos' : ''}`}
                isSelected={addingCustomRepo}
                aria-expanded={addingCustomRepo}
                label={git('addRepo')}
                disabled={submitting}
                data-testid="new-thread-add-repo-btn"
                onClick={() => setAddingCustomRepo((p) => !p)}
              >
                <Branch size={16} />
              </IconButton>
              <span className="cb-nt-repo-summary" role="status" title={repoSummary}>{repoSummary}</span>
            </div>
            <div className="cb-nt-toolbar-right">
              {submitting && (
                <InlineLoading
                  status="active"
                  className="cb-nt-submit-status"
                  data-testid="new-thread-submit-status"
                  description={hasAutoCloneRepos ? t('newThreadCloningRepo') : t('newThreadCreating')}
                />
              )}
              <IconButton
                kind="primary"
                size="md"
                align="top-end"
                className="cb-nt-send-btn"
                label={t('newThreadCreateBtn')}
                disabled={!canSubmit || attachingCopy || submitting || mentionWizard.spawningAgent || slashWizard.mintingLease}
                data-testid="new-thread-create-btn"
                onClick={() => { void handleSubmit(); }}
              >
                <SendAlt size={16} />
              </IconButton>
            </div>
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
        onClose={handleConfirmClose}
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
          <Button kind="primary" disabled={!canSaveDraft || draftActionBusy} data-testid="new-thread-draft-save-btn" onClick={() => { void handleSaveDraft(); }}>{t('newThreadSaveDraftBtn')}</Button>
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
