import { useEffect, useState } from 'react';
import {
  Button,
  Layer,
  Modal,
  Search,
  Tag,
  Tile,
} from '@carbon/react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { Chat, Folder, Undo } from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import { useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { fuzzyQueryScore } from '../lib/fuzzy';
import { formatLocalDateTime } from '../lib/localTime';
import '../features/modals/modals.scss';

export function ArchivedThreadsModal() {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    theme,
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
  }, [archivedThreadsOpen]);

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
    <Modal
      open={archivedThreadsOpen}
      passiveModal
      onRequestClose={() => setArchivedThreadsOpen(false)}
      modalHeading={`${t('archivedThreadsModalTitle')} (${archivedThreads.length})`}
      modalLabel={t('archivedThreadsModalTitle')}
      size="md"
    >
      <div className="cb-modal-stack">
        <Layer>
          <Search
            data-modal-primary-focus
            id="cb-archived-threads-search"
            size="md"
            labelText={t('archivedThreadsSearchPlaceholder')}
            placeholder={t('archivedThreadsSearchPlaceholder')}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            onClear={() => setQuery('')}
          />
        </Layer>

        {archivedThreads.length > 0 ? (
          <ul className="cb-archived-list">
            {archivedThreads.map((th) => {
              const proj = getProject(th.projectId);
              const postCount = th.items.filter((i) => i.type === 'post').length;
              const handleOpen = () => {
                openThread(th.id);
                setArchivedThreadsOpen(false);
              };
              return (
                <li key={th.id}>
                  <Layer withBackground>
                    <Tile className="cb-archived-row">
                      <button
                        type="button"
                        className="cb-archived-row-btn"
                        onClick={handleOpen}
                      >
                        <div className="cb-archived-row-title-line">
                          <span className="cb-archived-row-title">
                            <span className="cb-archived-row-iid">#{th.iid}</span>
                            {th.title}
                          </span>
                          {proj ? (
                            <Tag size="sm" type="cool-gray" renderIcon={Folder}>
                              {proj.name}
                            </Tag>
                          ) : null}
                        </div>
                        <div className="cb-archived-row-meta">
                          <span className="cb-archived-meta-item">
                            <Chat size={14} aria-hidden="true" />
                            <span>{postCount}</span>
                          </span>
                          <time className="cb-modal-mono">
                            {formatLocalDateTime(th.updatedAt)}
                          </time>
                        </div>
                      </button>

                      <Button
                        kind="tertiary"
                        size="sm"
                        renderIcon={Undo}
                        onClick={() => toggleUserThreadArchived(th.id)}
                      >
                        {t('archivedThreadsRestoreBtn')}
                      </Button>
                    </Tile>
                  </Layer>
                </li>
              );
            })}
          </ul>
        ) : (
          <div className="cb-modal-empty">
            <NoDataEmptyState
              size="sm"
              title={t('archivedThreadsEmpty')}
              illustrationTheme={theme === 'dark' ? 'dark' : 'light'}
            />
          </div>
        )}
      </div>
    </Modal>
  );
}
