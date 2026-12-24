import { memo, useMemo, useState } from 'react';
import { Button, Layer, Modal, Search, Tile } from '@carbon/react';
import { FastTag as Tag } from './FastCarbon';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { Chat, Folder, Undo } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { useSliceT } from '../i18n';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { fuzzyQueryScore } from '../lib/fuzzy';
import { formatLocalDateTime } from '../lib/localTime';
import '../features/modals/modals.scss';
import '../lib/carbonSetup';
import '../styles/carbon-modal.scss';
import '../styles/carbon-empty-states.scss';

const ArchivedThreadsModalBody = memo(function ArchivedThreadsModalBody() {
  const t = useSliceT(SHELL_MESSAGES);
  const actions = useStudioActions();
  const { theme, threads, getProject, getThreadAccess, isThreadUserArchived } = useStudioSelector(
    (s) => ({
      theme: s.theme, threads: s.threads, getProject: s.getProject,
      getThreadAccess: s.getThreadAccess, isThreadUserArchived: s.isThreadUserArchived,
    }),
    shallowEqual,
  );
  const [query, setQuery] = useState('');

  const archivedThreads = useMemo(() => {
    const trimmed = query.trim();
    return threads.filter((th) => {
      if (!isThreadUserArchived(th.id) || !getThreadAccess(th).canRead) return false;
      if (!trimmed) return true;
      return fuzzyQueryScore(trimmed, [`#${th.iid}`, String(th.iid), th.title, getProject(th.projectId)?.name]) > 0;
    });
  }, [getProject, getThreadAccess, isThreadUserArchived, query, threads]);

  return (
    <Modal
      open
      passiveModal
      onRequestClose={() => actions.setArchivedThreadsOpen(false)}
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
              const postCount = th.items.reduce((n, i) => n + (i.type === 'post' ? 1 : 0), 0);
              return (
                <li key={th.id}>
                  <Layer withBackground>
                    <Tile className="cb-archived-row">
                      <button
                        type="button"
                        className="cb-archived-row-btn"
                        onClick={() => { actions.openThread(th.id); actions.setArchivedThreadsOpen(false); }}
                      >
                        <div className="cb-archived-row-title-line">
                          <span className="cb-archived-row-title">
                            <span className="cb-archived-row-iid">#{th.iid}</span>
                            {th.title}
                          </span>
                          {proj && <Tag size="sm" type="cool-gray" renderIcon={Folder}>{proj.name}</Tag>}
                        </div>
                        <div className="cb-archived-row-meta">
                          <span className="cb-archived-meta-item"><Chat size={14} aria-hidden="true" /><span>{postCount}</span></span>
                          <time className="cb-modal-mono">{formatLocalDateTime(th.updatedAt)}</time>
                        </div>
                      </button>
                      <Button kind="tertiary" size="sm" renderIcon={Undo} onClick={() => actions.toggleUserThreadArchived(th.id)}>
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
            <NoDataEmptyState size="sm" title={t('archivedThreadsEmpty')} illustrationTheme={theme === 'dark' ? 'dark' : 'light'} />
          </div>
        )}
      </div>
    </Modal>
  );
});

export const ArchivedThreadsModal = memo(function ArchivedThreadsModal() {
  return useStudioSelector((s) => s.archivedThreadsOpen) ? <ArchivedThreadsModalBody /> : null;
});
