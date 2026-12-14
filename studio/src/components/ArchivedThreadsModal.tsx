import { useEffect, useState, type KeyboardEvent } from 'react';
import { Archive, ArchiveRestore, FolderKanban, MessageSquare } from 'lucide-react';
import { useStudio } from '../api/studioContext';
import { useI18n, useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { fuzzyQueryScore } from '../lib/fuzzy';
import { formatLocalDateTime } from '../lib/localTime';

export function ArchivedThreadsModal() {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const {
    threads,
    archivedThreadsOpen,
    setArchivedThreadsOpen,
    getProject,
    getThreadAccess,
    isThreadUserArchived,
    toggleUserThreadArchived,
    openThread,
  } = useStudio();

  const [query, setQuery] = useState('');

  useEffect(() => {
    if (!archivedThreadsOpen) return;
    setQuery('');
    const handleKeyDown = (e: globalThis.KeyboardEvent) => {
      if (e.key === 'Escape') {
        setArchivedThreadsOpen(false);
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => document.removeEventListener('keydown', handleKeyDown);
  }, [archivedThreadsOpen, setArchivedThreadsOpen]);

  if (!archivedThreadsOpen) return null;

  const trimmed = query.trim();
  const archivedThreads = threads
    .filter((th) => isThreadUserArchived(th.id) && getThreadAccess(th).canRead)
    .filter((th) => {
      if (!trimmed) return true;
      const proj = getProject(th.projectId);
      return (
        fuzzyQueryScore(trimmed, [`#${th.iid}`, String(th.iid), th.title, proj?.name]) > 0
      );
    });

  return (
    <div
      className="overlay center"
      role="dialog"
      aria-modal="true"
      aria-labelledby="archivedThreadsModalTitle"
      onClick={(e) => {
        if (e.target === e.currentTarget) {
          setArchivedThreadsOpen(false);
        }
      }}
    >
      <div className="modal" style={{ maxWidth: 560 }}>
        <div className="modal-head">
          <div style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
            <Archive size={16} aria-hidden="true" />
            <strong id="archivedThreadsModalTitle">{t('archivedThreadsModalTitle')}</strong>
            <span className="gl-badge">{archivedThreads.length}</span>
          </div>
          <button
            type="button"
            className="btn-sm"
            onClick={() => setArchivedThreadsOpen(false)}
          >
            {tc('close')}
          </button>
        </div>

        <div className="modal-body" style={{ gap: 10 }}>
          <input
            type="text"
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={t('archivedThreadsSearchPlaceholder')}
            autoFocus
            style={{ padding: '7px 10px' }}
          />

          <div className="gl-archived-modal-list">
            {archivedThreads.length > 0 ? (
              archivedThreads.map((th) => {
                const proj = getProject(th.projectId);
                const postCount = th.items.filter((i) => i.type === 'post').length;
                const handleOpen = () => {
                  openThread(th.id);
                  setArchivedThreadsOpen(false);
                };
                const handleKey = (e: KeyboardEvent<HTMLDivElement>) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault();
                    handleOpen();
                  }
                };
                return (
                  <div key={th.id} className="gl-dash-row">
                    <div
                      className="gl-dash-row-main clickable"
                      role="button"
                      tabIndex={0}
                      onClick={handleOpen}
                      onKeyDown={handleKey}
                    >
                      <div className="gl-dash-row-content">
                        <div className="gl-dash-hero-row">
                          <span className="gl-dash-hero-title">
                            <span className="gl-dash-iid">#{th.iid}</span>
                            {th.title}
                          </span>
                          {proj && (
                            <span className="gl-project-pill">
                              <FolderKanban size={11} aria-hidden="true" />
                              <span>{proj.name}</span>
                            </span>
                          )}
                        </div>
                        <div
                          style={{
                            display: 'flex',
                            alignItems: 'center',
                            gap: 10,
                            fontSize: 11.5,
                            color: 'var(--text-muted)',
                          }}
                        >
                          <span style={{ display: 'inline-flex', alignItems: 'center', gap: 4 }}>
                            <MessageSquare size={11} aria-hidden="true" />
                            <span>{postCount}</span>
                          </span>
                          <time className="mono">{formatLocalDateTime(th.updatedAt)}</time>
                        </div>
                      </div>
                    </div>
                    <div className="gl-dash-actions">
                      <button
                        type="button"
                        className="btn-sm"
                        onClick={() => toggleUserThreadArchived(th.id)}
                      >
                        <ArchiveRestore size={12} aria-hidden="true" />
                        <span>{t('archivedThreadsRestoreBtn')}</span>
                      </button>
                    </div>
                  </div>
                );
              })
            ) : (
              <div className="gl-dash-empty">{t('archivedThreadsEmpty')}</div>
            )}
          </div>
        </div>
      </div>
    </div>
  );
}
