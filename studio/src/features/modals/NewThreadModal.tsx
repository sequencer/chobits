import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import {
  Button,
  ComposedModal,
  Layer,
  Modal,
  ModalBody,
  ModalFooter,
  ModalHeader,
  Select,
  SelectItem,
  TextArea,
  TextInput,
} from '@carbon/react';
import { Tearsheet } from '@carbon/ibm-products';
import { Add, Bot, TrashCan } from '@carbon/icons-react';
import { useStudio } from '../../api/studioContext';
import { parseIdentityAddress } from '../../api/wakePlan';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  formatMentionHandle,
  prettifyComposerChange,
  replaceAgentMentionHandles,
} from '../../lib/identityPrettifier';
import type { SpawnAgentInput } from '../../types/models';
import {
  buildOrderedMentionKeys,
  findMentionToken,
  type MentionToken,
} from './newThreadIsland';
import { SpawnAgentFields } from './SpawnAgentModal';
import './modals.scss';

interface MentionPopupState {
  token: MentionToken;
  activeKey: string;
}

export function NewThreadModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    projects,
    identities,
    workerResources,
    newThreadModalOpen,
    newThreadDefaultProjectId,
    userThreadDraftsByViewer,
    editingThreadDraftId,
    lastAgentRename,
    closeNewThreadModal,
    saveThreadDraft,
    deleteThreadDraft,
    createThread,
    openThread,
    spawnAgent,
  } = useStudio();

  const viewerDrafts = userThreadDraftsByViewer[viewer] ?? [];
  const editingDraft = editingThreadDraftId
    ? viewerDrafts.find((d) => d.id === editingThreadDraftId) ?? null
    : null;

  const [prompt, setPrompt] = useState('');
  const [resolvedTitle, setResolvedTitle] = useState('');
  const [resolvedProjectId, setResolvedProjectId] = useState<string | null>(null);
  const [resolvedSummaryAgent, setResolvedSummaryAgent] = useState<string | null>(null);
  const [mentionState, setMentionState] = useState<MentionPopupState | null>(null);

  const [agentDialogOpen, setAgentDialogOpen] = useState(false);
  const [pendingMentionRange, setPendingMentionRange] = useState<{
    start: number;
    end: number;
  } | null>(null);
  const [workerAddress, setWorkerAddress] = useState('');
  const [accountSlotId, setAccountSlotId] = useState('');
  const [agentName, setAgentName] = useState('');
  const [agentModel, setAgentModel] = useState('');
  const [reasoningEffort, setReasoningEffort] = useState('');
  const [sandboxMode, setSandboxMode] = useState('');
  const [agentSubmitting, setAgentSubmitting] = useState(false);
  const [agentError, setAgentError] = useState<string | null>(null);

  const [draftConfirmOpen, setDraftConfirmOpen] = useState(false);

  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const mentionListRef = useRef<HTMLDivElement | null>(null);
  const initialPromptRef = useRef<string>('');
  const agentDialogOpenRef = useRef(agentDialogOpen);
  const draftConfirmOpenRef = useRef(draftConfirmOpen);
  agentDialogOpenRef.current = agentDialogOpen;
  draftConfirmOpenRef.current = draftConfirmOpen;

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

  const activeAgents = useMemo(
    () =>
      identities.filter(
        (id) =>
          id.kind === 'agent' && !(id.archived || id.status === 'archived'),
      ),
    [identities],
  );

  useEffect(() => {
    if (!newThreadModalOpen) return;

    const initialPrompt = editingDraft ? editingDraft.prompt : '';
    if (editingDraft) {
      const validDraftProj =
        editingDraft.projectId &&
        talkableProjects.some((p) => p.id === editingDraft.projectId)
          ? editingDraft.projectId
          : null;
      setPrompt(editingDraft.prompt);
      setResolvedTitle(editingDraft.title);
      setResolvedProjectId(validDraftProj);
      setResolvedSummaryAgent(editingDraft.summaryAgent ?? null);
    } else {
      const preferred =
        newThreadDefaultProjectId &&
        talkableProjects.some((p) => p.id === newThreadDefaultProjectId)
          ? newThreadDefaultProjectId
          : null;
      setPrompt('');
      setResolvedTitle('');
      setResolvedProjectId(preferred);
      setResolvedSummaryAgent(null);
    }

    initialPromptRef.current = initialPrompt;
    setMentionState(null);
    setAgentDialogOpen(false);
    setDraftConfirmOpen(false);
    setPendingMentionRange(null);
    setAgentError(null);

    const rafId = window.requestAnimationFrame(() => {
      promptRef.current?.focus();
    });
    return () => window.cancelAnimationFrame(rafId);
    // Re-sync modal defaults only when opened, target draft changes, or default project changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [newThreadModalOpen, newThreadDefaultProjectId, editingThreadDraftId]);

  useEffect(() => {
    if (!newThreadModalOpen || !lastAgentRename) return;
    setPrompt((prev) =>
      replaceAgentMentionHandles(
        prev,
        lastAgentRename.fromAddress,
        lastAgentRename.toAddress,
      ),
    );
    setResolvedSummaryAgent((prev) =>
      prev === lastAgentRename.fromAddress ? lastAgentRename.toAddress : prev,
    );
  }, [lastAgentRename, newThreadModalOpen]);

  const mentionQuery = mentionState?.token.query ?? null;

  const mentionMatches = useMemo(() => {
    if (mentionQuery === null) return [];
    const q = mentionQuery.toLowerCase();
    return identities.filter(
      (id) =>
        !(id.kind === 'agent' && (id.archived || id.status === 'archived')) &&
        (id.address.toLowerCase().includes(q) ||
          id.displayName.toLowerCase().includes(q) ||
          (id.model ?? '').toLowerCase().includes(q) ||
          (id.harness ?? '').toLowerCase().includes(q)),
    );
  }, [identities, mentionQuery]);

  const orderedMentionKeys = useMemo(() => {
    if (!mentionState) return [];
    return buildOrderedMentionKeys(
      'below',
      mentionMatches.map((m) => m.address),
    );
  }, [mentionMatches, mentionState]);

  const activeMentionKey = useMemo(() => {
    if (!mentionState) return 'create';
    if (orderedMentionKeys.includes(mentionState.activeKey)) {
      return mentionState.activeKey;
    }
    return orderedMentionKeys[0] ?? 'create';
  }, [mentionState, orderedMentionKeys]);

  useEffect(() => {
    if (!mentionState || !mentionListRef.current) return;
    const activeEl = mentionListRef.current.querySelector('.cb-nt-mention-option.is-active');
    if (activeEl instanceof HTMLElement && typeof activeEl.scrollIntoView === 'function') {
      activeEl.scrollIntoView({ block: 'nearest' });
    }
  }, [activeMentionKey, mentionState]);

  const openOrUpdateMention = useCallback(
    (valueOverride?: string, cursorOverride?: number) => {
      if (agentDialogOpenRef.current || draftConfirmOpenRef.current) return;
      const promptEl = promptRef.current;
      const val = valueOverride ?? promptEl?.value ?? '';
      const cursor = cursorOverride ?? promptEl?.selectionStart ?? val.length;
      const token = findMentionToken(val, cursor);
      if (!token) {
        setMentionState(null);
        return;
      }

      const q = token.query.toLowerCase();
      const matches = identities.filter(
        (id) =>
          !(id.kind === 'agent' && (id.archived || id.status === 'archived')) &&
          (id.address.toLowerCase().includes(q) ||
            id.displayName.toLowerCase().includes(q) ||
            (id.model ?? '').toLowerCase().includes(q) ||
            (id.harness ?? '').toLowerCase().includes(q)),
      );

      setMentionState((prev) => {
        const queryChanged = !prev || prev.token.query !== token.query;
        const nextActiveKey = queryChanged
          ? token.query.length > 0 && matches.length > 0
            ? matches[0]!.address
            : 'create'
          : prev.activeKey;
        return {
          token,
          activeKey: nextActiveKey,
        };
      });
    },
    [identities],
  );

  const isDirty = prompt.trim().length > 0 && prompt !== initialPromptRef.current;

  const requestCancel = useCallback(() => {
    setMentionState(null);
    if (isDirty) {
      setDraftConfirmOpen(true);
      return;
    }
    closeNewThreadModal();
  }, [closeNewThreadModal, isDirty]);

  if (!newThreadModalOpen) return null;

  const selectedProject =
    resolvedProjectId
      ? talkableProjects.find((p) => p.id === resolvedProjectId) ?? null
      : null;

  const insertAddressIntoRange = (
    range: { start: number; end: number },
    address: string,
  ) => {
    const inserted = `${formatMentionHandle(address)} `;
    const current = promptRef.current?.value ?? prompt;
    const start = Math.max(0, Math.min(range.start, current.length));
    const end = Math.max(start, Math.min(range.end, current.length));
    const nextValue = `${current.slice(0, start)}${inserted}${current.slice(end)}`;
    const nextCaret = start + inserted.length;

    setPrompt(nextValue);
    window.requestAnimationFrame(() => {
      const el = promptRef.current;
      if (el) {
        el.focus();
        el.setSelectionRange(nextCaret, nextCaret);
      }
    });
  };

  const openInlineAgentDialog = (range: { start: number; end: number } | null) => {
    const firstWorker = workerResources[0];
    setPendingMentionRange(range);
    setWorkerAddress(firstWorker?.address ?? '');
    setAccountSlotId('');
    setAgentName('');
    setAgentModel(firstWorker?.defaultModel ?? '');
    setReasoningEffort('');
    setSandboxMode('');
    setAgentSubmitting(false);
    setAgentError(null);
    setAgentDialogOpen(true);
  };

  const closeAgentDialog = () => {
    setAgentDialogOpen(false);
    setPendingMentionRange(null);
    window.requestAnimationFrame(() => {
      promptRef.current?.focus();
    });
  };

  const confirmMentionItem = (key: string) => {
    if (!mentionState) return;
    const range = { start: mentionState.token.start, end: mentionState.token.end };
    setMentionState(null);
    if (key === 'create') {
      openInlineAgentDialog(range);
    } else {
      insertAddressIntoRange(range, key);
    }
  };

  const cycleMention = (delta: number) => {
    if (orderedMentionKeys.length === 0) return;
    const currentIdx = orderedMentionKeys.indexOf(activeMentionKey);
    const baseIdx = currentIdx === -1 ? 0 : currentIdx;
    const nextIdx =
      (baseIdx + delta + orderedMentionKeys.length) % orderedMentionKeys.length;
    const nextKey = orderedMentionKeys[nextIdx];
    if (!nextKey) return;
    setMentionState((prev) => (prev ? { ...prev, activeKey: nextKey } : null));
  };

  const handleQuickMention = (address: string) => {
    const cursor = promptRef.current?.selectionStart ?? prompt.length;
    const end = promptRef.current?.selectionEnd ?? cursor;
    insertAddressIntoRange({ start: cursor, end }, address);
  };

  const handleSubmit = () => {
    const trimmedPrompt = prompt.trim();
    if (!trimmedPrompt) return;

    const createdId = createThread({
      title: resolvedTitle.trim(),
      prompt: trimmedPrompt,
      projectId: resolvedProjectId,
      summaryAgent: resolvedSummaryAgent,
    });

    if (createdId && editingDraft) {
      deleteThreadDraft(editingDraft.id);
    }

    closeNewThreadModal();
    if (createdId) {
      openThread(createdId);
    }
  };

  const handleAgentSubmit = async () => {
    if (agentSubmitting || workerResources.length === 0) return;
    const worker = workerResources.find((w) => w.address === workerAddress);
    if (!worker) {
      setAgentError(t('newThreadAgentWorkerRequired'));
      return;
    }

    const cleanName = agentName.trim();
    if (cleanName) {
      const dup = identities.some(
        (id) =>
          id.site === worker.site &&
          parseIdentityAddress(id.address).name.toLowerCase() === cleanName.toLowerCase(),
      );
      if (dup) {
        setAgentError(t('spawnAgentNameHint'));
        return;
      }
    }

    const payload: SpawnAgentInput = {
      workerAddress,
      accountSlotId: accountSlotId || undefined,
      name: cleanName || undefined,
      model: agentModel.trim() || undefined,
      reasoningEffort: reasoningEffort || undefined,
      sandboxMode: sandboxMode || undefined,
    };

    setAgentSubmitting(true);
    setAgentError(null);
    const res = await spawnAgent(payload);
    setAgentSubmitting(false);
    if (res.error) {
      setAgentError(res.error);
      return;
    }

    const range = pendingMentionRange ?? {
      start: promptRef.current?.selectionStart ?? prompt.length,
      end: promptRef.current?.selectionEnd ?? prompt.length,
    };
    setAgentDialogOpen(false);
    setPendingMentionRange(null);
    if (res.identity) {
      insertAddressIntoRange(range, res.identity.address);
    }
  };

  const handleSaveDraft = () => {
    saveThreadDraft({
      id: editingDraft?.id ?? null,
      title: resolvedTitle.trim(),
      prompt,
      projectId: resolvedProjectId,
      summaryAgent: resolvedSummaryAgent,
    });
    setDraftConfirmOpen(false);
    closeNewThreadModal();
  };

  const handleDeleteDraft = () => {
    if (!editingDraft) return;
    deleteThreadDraft(editingDraft.id);
    closeNewThreadModal();
  };

  const projectMemberSummary = selectedProject
    ? selectedProject.members.length === 1
      ? t('memberCountOne', { count: 1 })
      : t('memberCountMany', { count: selectedProject.members.length })
    : '';

  return (
    <>
      <Tearsheet
        open={newThreadModalOpen}
        onClose={() => {
          if (agentDialogOpen || draftConfirmOpen) return;
          requestCancel();
        }}
        hasCloseIcon
        closeIconDescription={tc('close')}
        label={t('newThreadInitialPrompt')}
        title={editingDraft ? t('newThreadEditDraftTitle') : t('newThreadModalTitle')}
        description={t('newThreadPromptHint')}
        headerActions={
          editingDraft ? (
            <Button
              kind="danger--tertiary"
              size="sm"
              renderIcon={TrashCan}
              onClick={handleDeleteDraft}
            >
              {t('newThreadDeleteDraftBtn')}
            </Button>
          ) : undefined
        }
        actions={[
          {
            kind: 'ghost',
            label: tc('cancel'),
            onClick: requestCancel,
          },
          {
            kind: 'secondary',
            label: t('newThreadSaveDraftBtn'),
            disabled: !prompt.trim(),
            onClick: handleSaveDraft,
          },
          {
            kind: 'primary',
            label: t('newThreadSubmitBtn'),
            disabled: !prompt.trim(),
            onClick: handleSubmit,
          },
        ]}
      >
        <div className="cb-nt-body">
          <div className="cb-nt-meta-grid">
            <Select
              id="cb-nt-project-select"
              size="sm"
              labelText={`${t('newThreadProjectLabel')} ${t('newThreadProjectPermHint')}`}
              helperText={
                selectedProject
                  ? t('newThreadProjectInherits', { members: projectMemberSummary })
                  : t('newThreadProjectPersonalHint')
              }
              value={resolvedProjectId ?? ''}
              onChange={(e) => setResolvedProjectId(e.target.value || null)}
            >
              <SelectItem value="" text={t('newThreadNoProject')} />
              {talkableProjects.map((proj) => (
                <SelectItem key={proj.id} value={proj.id} text={proj.name} />
              ))}
            </Select>

            <TextInput
              id="cb-nt-title-input"
              size="sm"
              labelText={`${t('newThreadTitleLabel')} ${t('optionalTag')}`}
              placeholder={t('newThreadTitlePlaceholder')}
              value={resolvedTitle}
              onChange={(e) => setResolvedTitle(e.target.value)}
            />

            <Select
              id="cb-nt-summary-agent-select"
              size="sm"
              labelText={`${t('newThreadSummaryAgentLabel')} ${t('optionalTag')}`}
              value={resolvedSummaryAgent ?? ''}
              onChange={(e) => setResolvedSummaryAgent(e.target.value || null)}
            >
              <SelectItem value="" text={t('newThreadNoSummaryAgent')} />
              {activeAgents.map((ag) => (
                <SelectItem
                  key={ag.address}
                  value={ag.address}
                  text={`${ag.displayName} (${formatMentionHandle(ag.address)})`}
                />
              ))}
            </Select>
          </div>

          <div className="cb-nt-composer-section">
            <div className="cb-nt-composer-head">
              <div className="cb-nt-quick-mentions">
                {activeAgents.length > 0 ? (
                  <>
                    <span className="cb-nt-quick-label">{t('newThreadQuickMention')}</span>
                    {activeAgents.slice(0, 6).map((ag) => (
                      <Button
                        key={ag.address}
                        kind="ghost"
                        size="sm"
                        renderIcon={Bot}
                        onClick={() => handleQuickMention(ag.address)}
                      >
                        {formatMentionHandle(ag.address)}
                      </Button>
                    ))}
                  </>
                ) : null}
              </div>

              <Button
                kind="tertiary"
                size="sm"
                renderIcon={Add}
                onClick={() => openInlineAgentDialog(null)}
              >
                {t('spawnAgentToggleBtn').replace(/^\+\s*/, '')}
              </Button>
            </div>

            <TextArea
              id="new-thread-prompt-input"
              ref={promptRef}
              rows={8}
              labelText={t('newThreadInitialPrompt')}
              placeholder={t('newThreadPromptPlaceholder')}
              helperText={`Ctrl+Enter ${t('newThreadCtrlEnterHint')}`}
              value={prompt}
              onChange={(e) => {
                const rawVal = e.target.value;
                const rawCursor = e.target.selectionStart ?? rawVal.length;
                const prettified = prettifyComposerChange(rawVal, rawCursor);
                const val = prettified.value;
                setPrompt(val);
                openOrUpdateMention(val, prettified.cursor);
                if (prettified.value !== rawVal && promptRef.current) {
                  const targetEl = promptRef.current;
                  window.requestAnimationFrame(() => {
                    targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
                  });
                }
              }}
              onClick={() => openOrUpdateMention()}
              onKeyUp={(e) => {
                if (
                  e.key === 'ArrowLeft' ||
                  e.key === 'ArrowRight' ||
                  e.key === 'Home' ||
                  e.key === 'End'
                ) {
                  openOrUpdateMention();
                }
              }}
              onKeyDown={(e) => {
                if (mentionState) {
                  if (e.key === 'Tab') {
                    e.preventDefault();
                    cycleMention(e.shiftKey ? -1 : 1);
                    return;
                  }
                  if (e.key === 'ArrowDown') {
                    e.preventDefault();
                    cycleMention(1);
                    return;
                  }
                  if (e.key === 'ArrowUp') {
                    e.preventDefault();
                    cycleMention(-1);
                    return;
                  }
                  if (e.key === 'Enter' && !e.ctrlKey && !e.metaKey && !e.shiftKey) {
                    e.preventDefault();
                    confirmMentionItem(activeMentionKey);
                    return;
                  }
                  if (e.key === 'Escape') {
                    e.preventDefault();
                    e.stopPropagation();
                    setMentionState(null);
                    return;
                  }
                }

                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                  e.preventDefault();
                  handleSubmit();
                }
              }}
            />

            {mentionState ? (
              <div
                ref={mentionListRef}
                className="cb-nt-mention-panel"
                role="listbox"
                aria-label={t('newThreadMentionPrevious')}
                onMouseDown={(e) => e.preventDefault()}
              >
                <button
                  type="button"
                  role="option"
                  aria-selected={activeMentionKey === 'create'}
                  className={`cb-nt-mention-option${
                    activeMentionKey === 'create' ? ' is-active' : ''
                  }`}
                  onMouseEnter={() =>
                    setMentionState((prev) => (prev ? { ...prev, activeKey: 'create' } : null))
                  }
                  onClick={() => confirmMentionItem('create')}
                >
                  <span className="cb-nt-mention-main">
                    <Add size={16} aria-hidden="true" />
                    <span className="cb-nt-mention-create-text">
                      <span className="cb-nt-mention-create-title">
                        {t('newThreadMentionCreateTitle')}
                      </span>
                      <span className="cb-nt-mention-create-sub">
                        {t('newThreadMentionCreateSub')}
                      </span>
                    </span>
                  </span>
                  <span className="cb-nt-mention-right">
                    <span className="cb-nt-mention-key">Enter</span>
                  </span>
                </button>

                {mentionMatches.length > 0 ? (
                  <>
                    <div className="cb-nt-mention-section-label">
                      {t('newThreadMentionPrevious')}
                    </div>
                    {mentionMatches.map((id) => {
                      const isActive = activeMentionKey === id.address;
                      const meta =
                        id.kind === 'agent'
                          ? `${id.harness ?? tc('kindAgent')}${id.model ? ` · ${id.model}` : ''}`
                          : id.displayName;
                      return (
                        <button
                          key={id.address}
                          type="button"
                          role="option"
                          aria-selected={isActive}
                          className={`cb-nt-mention-option${isActive ? ' is-active' : ''}`}
                          onMouseEnter={() =>
                            setMentionState((prev) =>
                              prev ? { ...prev, activeKey: id.address } : null,
                            )
                          }
                          onClick={() => confirmMentionItem(id.address)}
                        >
                          <span className="cb-nt-mention-main">
                            <Avatar address={id.address} size="xs" disablePopover />
                            <IdentityBadge address={id.address} alwaysFull disablePopover />
                          </span>
                          <span className="cb-nt-mention-right">
                            <span className="cb-nt-mention-meta">{meta}</span>
                            <span className="cb-nt-mention-key">Enter</span>
                          </span>
                        </button>
                      );
                    })}
                  </>
                ) : (
                  <div className="cb-nt-mention-empty">{t('newThreadMentionEmpty')}</div>
                )}
              </div>
            ) : null}
          </div>
        </div>
      </Tearsheet>

      {agentDialogOpen ? (
        <Modal
          open={agentDialogOpen}
          onRequestClose={closeAgentDialog}
          onRequestSubmit={() => void handleAgentSubmit()}
          modalHeading={t('spawnAgentModalTitle')}
          primaryButtonText={t('newThreadAgentCreateBtn')}
          secondaryButtonText={t('spawnAgentCancelBtn')}
          primaryButtonDisabled={agentSubmitting || workerResources.length === 0}
          size="sm"
        >
          <Layer>
            <SpawnAgentFields
              workerAddress={workerAddress}
              onWorkerAddressChange={setWorkerAddress}
              accountSlotId={accountSlotId}
              onAccountSlotIdChange={setAccountSlotId}
              name={agentName}
              onNameChange={setAgentName}
              model={agentModel}
              onModelChange={setAgentModel}
              reasoningEffort={reasoningEffort}
              onReasoningEffortChange={setReasoningEffort}
              sandboxMode={sandboxMode}
              onSandboxModeChange={setSandboxMode}
              error={agentError}
            />
          </Layer>
        </Modal>
      ) : null}

      {draftConfirmOpen ? (
        <ComposedModal
          open={draftConfirmOpen}
          size="xs"
          onClose={() => {
            setDraftConfirmOpen(false);
            promptRef.current?.focus();
          }}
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
              onClick={() => {
                setDraftConfirmOpen(false);
                closeNewThreadModal();
              }}
            >
              {t('newThreadDraftDiscard')}
            </Button>
            <Button
              kind="secondary"
              onClick={() => {
                setDraftConfirmOpen(false);
                promptRef.current?.focus();
              }}
            >
              {t('newThreadDraftKeep')}
            </Button>
            <Button kind="primary" onClick={handleSaveDraft}>
              {t('newThreadSaveDraftBtn')}
            </Button>
          </ModalFooter>
        </ComposedModal>
      ) : null}
    </>
  );
}
