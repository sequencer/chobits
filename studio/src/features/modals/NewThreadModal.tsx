import { useEffect, useMemo, useRef, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { extractMentions, parseIdentityAddress } from '../../api/wakePlan';
import type { WorkerResource } from '../../types/models';
import { Avatar } from '../../components/Avatar';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle,
  prettifyComposerChange,
  replaceAgentMentionHandles,
} from '../../lib/identityPrettifier';

/**
 * Picks the default local worker resource for auto-spawning a thread's initial agent.
 * Prefers online workers on `viewerSite` that `viewerAddress` is allowed to spawn from.
 */
export function pickDefaultThreadWorker(
  workers: readonly WorkerResource[],
  viewerSite: string,
  viewerAddress: string,
): WorkerResource | null {
  if (!viewerSite) return null;
  const localUsable = workers.filter(
    (w) =>
      w.site === viewerSite &&
      (w.sharable || w.owners.length === 0 || w.owners.includes(viewerAddress)),
  );
  if (localUsable.length === 0) return null;
  return localUsable.find((w) => w.status === 'online') ?? localUsable[0] ?? null;
}

function deriveThreadTitleFromPrompt(prompt: string, defaultTitle: string): string {
  const lines = prompt
    .split(/\r?\n/)
    .map((line) => line.trim())
    .filter(Boolean);
  const firstLine = lines[0];
  if (!firstLine) return defaultTitle;

  const stripped =
    firstLine
      .replace(
        /^(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?)?[\s,:;-]*)+/,
        '',
      )
      .trim() || firstLine;
  const capped = stripped.slice(0, 68).trim();
  return capped ? capped.charAt(0).toUpperCase() + capped.slice(1) : defaultTitle;
}

export function NewThreadModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);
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
    getProject,
    spawnAndOpenAgentProfile,
  } = useStudio();

  const viewerDrafts = userThreadDraftsByViewer[viewer] ?? [];
  const editingDraft = editingThreadDraftId
    ? viewerDrafts.find((d) => d.id === editingThreadDraftId) ?? null
    : null;

  const [title, setTitle] = useState('');
  const [prompt, setPrompt] = useState('');
  const [projectId, setProjectId] = useState<string>('');
  const [summaryAgent, setSummaryAgent] = useState<string>('');
  const [mentionQuery, setMentionQuery] = useState<string | null>(null);
  const promptRef = useRef<HTMLTextAreaElement | null>(null);
  const promptBoxRef = useRef<HTMLDivElement | null>(null);

  const talkableProjects = projects.filter(
    (proj) =>
      proj.status !== 'archived' &&
      (proj.creator === viewer ||
        proj.members.some(
          (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
        )),
  );
  const agentIdentities = identities.filter(
    (id) => id.kind === 'agent' && !id.archived && id.status !== 'archived',
  );

  useEffect(() => {
    if (!newThreadModalOpen) return;

    if (editingDraft) {
      const validDraftProj =
        editingDraft.projectId && talkableProjects.some((p) => p.id === editingDraft.projectId)
          ? editingDraft.projectId
          : '';
      setTitle(editingDraft.title);
      setPrompt(editingDraft.prompt);
      setProjectId(validDraftProj);
      setSummaryAgent(editingDraft.summaryAgent ?? '');
    } else {
      const preferred =
        newThreadDefaultProjectId &&
        talkableProjects.some((p) => p.id === newThreadDefaultProjectId)
          ? newThreadDefaultProjectId
          : '';

      setTitle('');
      setPrompt('');
      setProjectId(preferred);
      setSummaryAgent('');
    }

    setSummaryAgent(editingDraft ? editingDraft.summaryAgent ?? '' : '');
    setMentionQuery(null);

    const timer = window.setTimeout(() => {
      promptRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
    // Re-sync modal defaults only when opened, target draft changes, or default project changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [newThreadModalOpen, newThreadDefaultProjectId, editingThreadDraftId]);

  useEffect(() => {
    if (!newThreadModalOpen || !lastAgentRename) return;
    setPrompt((prev) =>
      replaceAgentMentionHandles(prev, lastAgentRename.fromAddress, lastAgentRename.toAddress),
    );
    setSummaryAgent((prev) =>
      prev === lastAgentRename.fromAddress ? lastAgentRename.toAddress : prev,
    );
  }, [lastAgentRename, newThreadModalOpen]);

  useEffect(() => {
    if (!newThreadModalOpen) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        closeNewThreadModal();
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [newThreadModalOpen, closeNewThreadModal]);

  useEffect(() => {
    if (!newThreadModalOpen || mentionQuery === null) return;
    const handlePointerDown = (e: MouseEvent) => {
      if (promptBoxRef.current && !promptBoxRef.current.contains(e.target as Node)) {
        setMentionQuery(null);
      }
    };
    document.addEventListener('mousedown', handlePointerDown);
    return () => document.removeEventListener('mousedown', handlePointerDown);
  }, [newThreadModalOpen, mentionQuery]);

  const mentionMatches = useMemo(() => {
    if (mentionQuery === null) return [];
    const q = mentionQuery.toLowerCase();
    return identities.filter(
      (id) =>
        !(id.kind === 'agent' && (id.archived || id.status === 'archived')) &&
        (id.address.toLowerCase().includes(q) ||
          id.displayName.toLowerCase().includes(q) ||
          (id.model ?? '').toLowerCase().includes(q)),
    );
  }, [identities, mentionQuery]);

  if (!newThreadModalOpen) return null;

  const insertPopoverMention = (address: string) => {
    const el = promptRef.current;
    const mentionText = `${formatMentionHandle(address)} `;
    const mentionTailRe = /(^|\s)@[A-Za-z0-9._~@-]*$/;
    setPrompt((prev) => {
      if (!el) {
        if (!prev) return mentionText;
        const needsSpace = !/\s$/.test(prev);
        return `${prev}${needsSpace ? ' ' : ''}${mentionText}`;
      }
      const cursor = Math.min(el.selectionStart ?? prev.length, prev.length);
      const before = prev.slice(0, cursor);
      const after = prev.slice(cursor);
      if (mentionTailRe.test(before)) {
        return `${before.replace(mentionTailRe, `$1${mentionText}`)}${after}`;
      }
      if (mentionTailRe.test(prev)) {
        return prev.replace(mentionTailRe, `$1${mentionText}`);
      }
      if (!prev) return mentionText;
      const needsSpace = !/\s$/.test(prev);
      return `${prev}${needsSpace ? ' ' : ''}${mentionText}`;
    });
    setMentionQuery(null);
  };

  const selectedProject = projectId ? getProject(projectId) : null;
  const projectHint = selectedProject
    ? t('newThreadProjectInherits', {
        members: [selectedProject.creator, ...selectedProject.members.map((m) => m.address)]
          .map((addr) => formatMentionHandle(addr))
          .join(', '),
      })
    : t('newThreadProjectPersonalHint');

  const insertAgentMention = (address: string) => {
    const mention = `${formatMentionHandle(address)} `;
    setPrompt((prev) => {
      if (!prev) return mention;
      const needsSpace = !/\s$/.test(prev);
      return `${prev}${needsSpace ? ' ' : ''}${mention}`;
    });
    promptRef.current?.focus();
  };

  const canSaveDraft = Boolean(title.trim() || prompt.trim());

  const handleSaveDraft = () => {
    if (!canSaveDraft) return;
    saveThreadDraft({
      id: editingDraft?.id ?? null,
      title: title.trim(),
      prompt,
      projectId: projectId || null,
      summaryAgent: summaryAgent || null,
    });
    closeNewThreadModal();
  };

  const handleDeleteDraft = () => {
    if (!editingDraft) return;
    deleteThreadDraft(editingDraft.id);
    closeNewThreadModal();
  };

  const handleSubmit = () => {
    const trimmedPrompt = prompt.trim();
    const firstAgent = agentIdentities[0];
    const effectivePrompt =
      trimmedPrompt ||
      (firstAgent
        ? `${formatMentionHandle(firstAgent.address)} ${t('newThreadFallbackHelloLower')}`
        : t('newThreadFallbackHello'));
    const effectiveTitle =
      title.trim() || deriveThreadTitleFromPrompt(effectivePrompt, t('newThreadDefaultTitle'));

    const mentionedAddrs = extractMentions(effectivePrompt, identities);
    const hasMentionedAgent = mentionedAddrs.some((addr) => {
      const id = identities.find((item) => item.address === addr);
      return Boolean(id && id.kind === 'agent' && !id.archived && id.status !== 'archived');
    });
    const viewerSite =
      identities.find((item) => item.address === viewer)?.site ?? parseIdentityAddress(viewer).site;
    const defaultWorker = hasMentionedAgent
      ? null
      : pickDefaultThreadWorker(workerResources, viewerSite, viewer);

    const createdId = createThread({
      title: effectiveTitle,
      prompt: effectivePrompt,
      projectId: projectId || null,
      summaryAgent: summaryAgent || null,
      spawnAgent: defaultWorker ? { workerAddress: defaultWorker.address } : undefined,
    });

    if (createdId && editingDraft) {
      deleteThreadDraft(editingDraft.id);
    }

    closeNewThreadModal();
    if (createdId) {
      openThread(createdId);
    }
  };

  return (
    <div
      className="overlay center"
      role="dialog"
      aria-modal="true"
      aria-labelledby="newThreadModalTitle"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          closeNewThreadModal();
        }
      }}
    >
      <div className="modal" style={{ maxWidth: 580 }}>
        <div className="modal-head">
          <strong id="newThreadModalTitle">
            {editingDraft ? t('newThreadEditDraftTitle') : t('newThreadModalTitle')}
          </strong>
          <button type="button" className="btn-sm" onClick={closeNewThreadModal}>
            {tc('close')}
          </button>
        </div>

        <div className="modal-body">
          <div ref={promptBoxRef} style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <label
              htmlFor="new-thread-prompt-input"
              style={{ fontSize: 12, fontWeight: 600 }}
            >
              {t('newThreadInitialPrompt')}
            </label>
            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              {t('newThreadPromptHint')}
            </span>
            <div style={{ position: 'relative', zIndex: 20 }}>
              {mentionQuery !== null &&
                (mentionMatches.length > 0 || agentIdentities.length === 0) && (
                  <div
                    className="mention-popover mention-popover-down"
                    onMouseDown={(e) => e.preventDefault()}
                  >
                    {agentIdentities.length === 0 && (
                      <div className="gl-mention-empty-spawn">
                        <div>
                          <strong>{tt('mentionEmptyNoAgentsTitle')}</strong>
                          <div className="gl-mention-empty-desc">
                            {tt('mentionEmptyNoAgentsDesc')}
                          </div>
                        </div>
                        <button
                          type="button"
                          className="btn-sm btn-confirm"
                          onClick={(e) => {
                            const anchor = e.currentTarget;
                            setMentionQuery(null);
                            void spawnAndOpenAgentProfile(anchor, {
                              onSpawned: (created) => insertPopoverMention(created.address),
                            });
                          }}
                        >
                          {tt('mentionEmptySpawnBtn')}
                        </button>
                      </div>
                    )}
                    {mentionMatches.map((id) => (
                      <button
                        key={id.address}
                        type="button"
                        className="mention-option"
                        onClick={() => insertPopoverMention(id.address)}
                      >
                        <span
                          style={{
                            display: 'inline-flex',
                            alignItems: 'center',
                            gap: 8,
                            minWidth: 0,
                          }}
                        >
                          <Avatar address={id.address} size="xs" disablePopover />
                          <IdentityBadge address={id.address} alwaysFull disablePopover />
                        </span>
                        <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                          {id.kind === 'agent'
                            ? `${id.harness ?? tc('kindAgent')} · ${id.model ?? ''}`
                            : id.displayName}
                        </span>
                      </button>
                    ))}
                  </div>
                )}
              <textarea
                id="new-thread-prompt-input"
                ref={promptRef}
                rows={4}
                value={prompt}
                onChange={(e) => {
                  const rawVal = e.target.value;
                  const rawCursor = e.target.selectionStart ?? rawVal.length;
                  const prettified = prettifyComposerChange(rawVal, rawCursor);
                  const val = prettified.value;
                  setPrompt(val);
                  const before = val.slice(0, prettified.cursor);
                  const match = before.match(/(?:^|\s)@([A-Za-z0-9._~@-]*)$/);
                  setMentionQuery(match ? (match[1] ?? '') : null);
                  if (prettified.value !== rawVal && promptRef.current) {
                    const targetEl = promptRef.current;
                    window.requestAnimationFrame(() => {
                      targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
                    });
                  }
                }}
                onKeyDown={(e) => {
                  if (e.key === 'Escape' && mentionQuery !== null) {
                    e.stopPropagation();
                    setMentionQuery(null);
                    return;
                  }
                  if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                    e.preventDefault();
                    handleSubmit();
                  }
                }}
                placeholder={t('newThreadPromptPlaceholder')}
                style={{ padding: '8px 10px', width: '100%', boxSizing: 'border-box' }}
              />
            </div>
          </div>

          {workerResources.length > 0 && (
            <div>
              <button
                type="button"
                className="btn-subtle"
                onClick={(e) => {
                  void spawnAndOpenAgentProfile(e.currentTarget, {
                    onSpawned: (created) => insertAgentMention(created.address),
                  });
                }}
              >
                {t('spawnAgentToggleBtn')}
              </button>
            </div>
          )}

          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newThreadTitleLabel')}{' '}
              <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                {t('optionalTag')}
              </span>
            </span>
            <input
              type="text"
              value={title}
              onChange={(e) => setTitle(e.target.value)}
              placeholder={t('newThreadTitlePlaceholder')}
              style={{ padding: '7px 10px' }}
            />
          </label>

          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newThreadProjectLabel')}{' '}
              <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                {t('newThreadProjectPermHint')}
              </span>
            </span>
            <select
              value={projectId}
              onChange={(e) => setProjectId(e.target.value)}
              style={{ padding: '6px 8px', fontSize: 12.5 }}
            >
              <option value="">{t('newThreadNoProject')}</option>
              {talkableProjects.map((proj) => (
                <option key={proj.id} value={proj.id}>
                  {proj.name}
                </option>
              ))}
            </select>
            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>{projectHint}</span>
          </label>

          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newThreadSummaryAgentLabel')}{' '}
              <span style={{ fontWeight: 400, color: 'var(--text-muted)' }}>
                {t('optionalTag')}
              </span>
            </span>
            <select
              value={summaryAgent}
              onChange={(e) => setSummaryAgent(e.target.value)}
              style={{ padding: '6px 8px', fontSize: 12.5 }}
            >
              <option value="">{t('newThreadNoSummaryAgent')}</option>
              {agentIdentities.map((agent) => (
                <option key={agent.address} value={agent.address}>
                  {agent.displayName} ({formatMentionHandle(agent.address)})
                </option>
              ))}
            </select>
          </label>

          <div
            style={{
              display: 'flex',
              justifyContent: 'space-between',
              alignItems: 'center',
              gap: 8,
              flexWrap: 'wrap',
              paddingTop: 4,
            }}
          >
            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              <code className="mono">Ctrl+Enter</code> {t('newThreadCtrlEnterHint')}
            </span>
            <div style={{ display: 'flex', gap: 8, flexWrap: 'wrap' }}>
              {editingDraft && (
                <button
                  type="button"
                  className="btn-danger-subtle"
                  onClick={handleDeleteDraft}
                >
                  {t('newThreadDeleteDraftBtn')}
                </button>
              )}
              <button type="button" disabled={!canSaveDraft} onClick={handleSaveDraft}>
                {t('newThreadSaveDraftBtn')}
              </button>
              <button type="button" onClick={closeNewThreadModal}>
                {tc('cancel')}
              </button>
              <button type="button" className="btn-confirm" onClick={handleSubmit}>
                {t('newThreadSubmitBtn')}
              </button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
