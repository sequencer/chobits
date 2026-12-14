import { useEffect, useRef, useState } from 'react';
import { useStudio } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  formatMentionHandle,
  prettifyComposerChange,
} from '../../lib/identityPrettifier';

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
        /^(?:@[A-Za-z0-9._-]+(?:~[A-Za-z0-9._-]+)?(?:@[A-Za-z0-9._-]+)?[\s,:;-]*)+/,
        '',
      )
      .trim() || firstLine;
  const capped = stripped.slice(0, 68).trim();
  return capped ? capped.charAt(0).toUpperCase() + capped.slice(1) : defaultTitle;
}

export function NewThreadModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    viewer,
    projects,
    identities,
    newThreadModalOpen,
    newThreadDefaultProjectId,
    userThreadDraftsByViewer,
    editingThreadDraftId,
    closeNewThreadModal,
    saveThreadDraft,
    deleteThreadDraft,
    createThread,
    openThread,
    getProject,
  } = useStudio();

  const viewerDrafts = userThreadDraftsByViewer[viewer] ?? [];
  const editingDraft = editingThreadDraftId
    ? viewerDrafts.find((d) => d.id === editingThreadDraftId) ?? null
    : null;

  const [title, setTitle] = useState('');
  const [prompt, setPrompt] = useState('');
  const [projectId, setProjectId] = useState<string>('');
  const [summaryAgent, setSummaryAgent] = useState<string>('');
  const promptRef = useRef<HTMLTextAreaElement | null>(null);

  const talkableProjects = projects.filter(
    (proj) =>
      proj.status !== 'archived' &&
      (proj.creator === viewer ||
        proj.members.some(
          (m) => m.address === viewer && (m.permission === 'talk' || m.permission === 'admin'),
        )),
  );
  const agentIdentities = identities.filter((id) => id.kind === 'agent');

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

    const timer = window.setTimeout(() => {
      promptRef.current?.focus();
    }, 0);
    return () => window.clearTimeout(timer);
    // Re-sync modal defaults only when opened, target draft changes, or default project changes.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [newThreadModalOpen, newThreadDefaultProjectId, editingThreadDraftId]);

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

  if (!newThreadModalOpen) return null;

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

    const createdId = createThread({
      title: effectiveTitle,
      prompt: effectivePrompt,
      projectId: projectId || null,
      summaryAgent: summaryAgent || null,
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
          <label style={{ display: 'flex', flexDirection: 'column', gap: 4 }}>
            <span style={{ fontSize: 12, fontWeight: 600 }}>
              {t('newThreadInitialPrompt')}
            </span>
            <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
              {t('newThreadPromptHint')}
            </span>
            <textarea
              ref={promptRef}
              rows={4}
              value={prompt}
              onChange={(e) => {
                const rawVal = e.target.value;
                const rawCursor = e.target.selectionStart ?? rawVal.length;
                const prettified = prettifyComposerChange(rawVal, rawCursor);
                setPrompt(prettified.value);
                if (prettified.value !== rawVal && promptRef.current) {
                  const targetEl = promptRef.current;
                  window.requestAnimationFrame(() => {
                    targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
                  });
                }
              }}
              onKeyDown={(e) => {
                if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
                  e.preventDefault();
                  handleSubmit();
                }
              }}
              placeholder={t('newThreadPromptPlaceholder')}
              style={{ padding: '8px 10px' }}
            />
          </label>

          {agentIdentities.length > 0 && (
            <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
              <span style={{ fontSize: 11.5, color: 'var(--text-muted)' }}>
                {t('newThreadQuickMention')}
              </span>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 6 }}>
                {agentIdentities.map((agent) => (
                  <button
                    key={agent.address}
                    type="button"
                    className="btn-sm"
                    style={{
                      fontFamily: 'var(--mono)',
                      fontSize: 11.5,
                      color: 'var(--purple)',
                      background: 'var(--purple-bg)',
                      borderColor: 'var(--purple-border)',
                    }}
                    onClick={() => insertAgentMention(agent.address)}
                  >
                    {formatMentionHandle(agent.address)}
                  </button>
                ))}
              </div>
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
