import { useMemo, useState, type MouseEvent as ReactMouseEvent } from 'react';
import { Button, InlineNotification, Layer, Link, Search, Tag, Tile, preview__IconIndicator as IconIndicator } from '@carbon/react';
import { Attachment, Book, Download, Pin, PinFilled } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { downloadBlobFile } from '../editor/editorUtils';
import { PROJECT_KNOWLEDGE_MESSAGES } from '../../i18n/projectKnowledgeMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getBlobDownloadUrl } from '../../lib/blobUri';
import { formatVisibleAddress } from '../../lib/identityPrettifier';
import { formatLocalDate } from '../../lib/localTime';
import { isRemoteThread } from '../../lib/studioRouter';
import type { ProjectWikiPage, Thread } from '../../types/models';
import { briefing, excerpt, hasNewerPosts, newestFirst, recentArtifacts, type ProjectKnowledgeProps } from './projectKnowledgeData';
import { navigate, projectThreadUrl, projectWikiUrl } from './projectLinks';
import './projectKnowledge.scss';

function SourceLink({ thread, seq }: { thread: Thread; seq?: number }) {
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const { openThread } = useStudioActions();
  return (
    <Link href={projectThreadUrl(thread, seq)} onClick={(event) => navigate(event, () => openThread(thread.id, seq))}>
      <span>{isRemoteThread(thread) && thread.hostSite + ' · '}#{thread.iid} {thread.title}{seq && ' · ' + t('post', { seq })}</span>
    </Link>
  );
}

export function ProjectBriefing(props: ProjectKnowledgeProps) {
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const [expanded, setExpanded] = useState(false);
  const { entries, coverage, total } = briefing(props);
  if (!entries.length) return null;
  return (
    <Tile className="cb-project-knowledge">
      <div className="cb-knowledge-heading">
        <h2>{t('briefing')}</h2>
        <span>{t('coverage', { count: coverage, total })}</span>
      </div>
      <div className="cb-knowledge-excerpts">
        {(expanded ? entries : entries.slice(0, 2)).map(({ thread, post, time }) => (
          <article key={thread.id + ':' + (post?.seq ?? 'summary')}>
            <div className="cb-knowledge-meta">
              <Tag type={post ? 'teal' : 'blue'} size="sm">{t(post ? 'agreement' : 'summary')}</Tag>
              {time && <time>{formatLocalDate(time)}</time>}
              {post ? <span>{t('approvedBy', { author: formatVisibleAddress(post.author) })}</span>
                : !!thread.summaryPostSeq && <span>{t('coveredThrough', { seq: thread.summaryPostSeq })}</span>}
              {(thread.syncStatus === 'stale' || thread.syncStatus === 'syncing')
                ? <IconIndicator kind="caution-minor" label={t('stale')} />
                : !post && hasNewerPosts(thread) && <IconIndicator kind="caution-minor" label={t('outdated')} />}
            </div>
            <p>{excerpt(post?.body ?? thread.summary)}</p>
            <SourceLink thread={thread} seq={post?.seq} />
          </article>
        ))}
      </div>
      {entries.length > 2 && (
        <Button kind="ghost" size="sm" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          {expanded ? t('less') : t('expand', { count: entries.length })}
        </Button>
      )}
    </Tile>
  );
}

function readPins(key: string): string[] {
  try {
    const value: unknown = JSON.parse(localStorage.getItem(key) ?? '[]');
    return Array.isArray(value) ? value.filter((slug): slug is string => typeof slug === 'string') : [];
  } catch { return []; }
}

function WikiResources({ pages, projectId, storageKey }: { pages: ProjectWikiPage[]; projectId: string; storageKey: string }) {
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const { openProjectWiki } = useStudioActions();
  const [pins, setPins] = useState(() => readPins(storageKey));
  const [expanded, setExpanded] = useState(false);
  const [failed, setFailed] = useState(false);
  const sorted = [...pages].sort((a, b) => Number(pins.includes(b.slug)) - Number(pins.includes(a.slug)) || newestFirst(a.updatedAt, b.updatedAt));
  const pinned = sorted.filter((page) => pins.includes(page.slug));
  const preview = pinned.length ? pinned : sorted.slice(0, 3);

  function togglePin(slug: string) {
    const next = pins.includes(slug) ? pins.filter((item) => item !== slug) : [...pins, slug];
    setPins(next);
    try {
      localStorage.setItem(storageKey, JSON.stringify(next));
      setFailed(false);
    } catch { setFailed(true); }
  }

  return (
    <section>
      <div className="cb-knowledge-heading">
        <h3>{t(!expanded && pinned.length ? 'myPins' : 'wiki')}</h3>
        <span>{t('browserPins')}</span>
      </div>
      {failed && <p role="status">{t('saveFailed')}</p>}
      <ul>
        {(expanded ? sorted : preview).map(({ slug, title }) => {
          const pinned = pins.includes(slug);
          return (
            <li key={slug} className="cb-knowledge-page">
              <Book size={16} aria-hidden="true" />
              <Link href={projectWikiUrl(projectId, slug)} onClick={(event) => navigate(event, () => openProjectWiki(projectId, slug))}>{title}</Link>
              <Button kind="ghost" size="sm" hasIconOnly renderIcon={pinned ? PinFilled : Pin}
                iconDescription={t(pinned ? 'unpin' : 'pin', { title })} onClick={() => togglePin(slug)} />
            </li>
          );
        })}
      </ul>
      {(expanded || preview.length < pages.length) && (
        <Button kind="ghost" size="sm" aria-expanded={expanded} onClick={() => setExpanded(!expanded)}>
          {expanded ? t('less') : t('showWiki', { count: pages.length })}
        </Button>
      )}
    </section>
  );
}

function ArtifactList({ artifacts }: { artifacts: ReturnType<typeof recentArtifacts> }) {
  const backendConnected = useStudioSelector((s) => s.backendConnected);
  const { locale } = useI18n();
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const threadText = useSliceT(THREAD_MESSAGES);
  const [downloadError, setDownloadError] = useState<string | null>(null);

  const handleBlobClick = (
    event: ReactMouseEvent<HTMLAnchorElement>,
    threadId: string,
    sha256: string | undefined,
    name: string,
  ) => {
    if (!backendConnected || !sha256) return;
    event.preventDefault();
    setDownloadError(null);
    void apiDownloadBlob(sha256, threadId)
      .then((blob) => downloadBlobFile(name || 'attachment.bin', blob))
      .catch((err) => setDownloadError(formatServiceErrorMessage(err, locale)));
  };

  return (
    <>
      {downloadError && (
        <InlineNotification
          kind="error"
          lowContrast
          title={threadText('downloadFailedTitle')}
          subtitle={downloadError}
          onCloseButtonClick={() => setDownloadError(null)}
        />
      )}
      <ul className="cb-knowledge-artifacts">
        {artifacts.map(({ thread, post, file, index, agreement }) => {
          const blobUrl = getBlobDownloadUrl(file.sha256);
          return (
            <li key={thread.id + ':' + post.seq + ':' + index}>
              <Attachment size={16} aria-hidden="true" />
              <div>
                <div className="cb-knowledge-meta">
                  {blobUrl ? (
                    <Link
                      href={blobUrl}
                      download={file.name}
                      renderIcon={Download}
                      aria-label={threadText('attachmentDownloadLabel') + ' ' + file.name}
                      onClick={(event: ReactMouseEvent<HTMLAnchorElement>) =>
                        handleBlobClick(event, thread.id, file.sha256, file.name)
                      }
                    >
                      {file.name}
                    </Link>
                  ) : <strong>{file.name}</strong>}
                  <span>{file.size}</span>
                  <span>{formatVisibleAddress(post.author)}</span>
                  <span>{formatLocalDate(post.createdAt)}</span>
                </div>
                <SourceLink thread={thread} seq={agreement ?? post.seq} />
                {agreement && <div className="cb-knowledge-meta">
                  {t('folded', { seq: post.seq, action: threadText('fuseIncludeFoldedLabel') })}
                </div>}
              </div>
            </li>
          );
        })}
      </ul>
    </>
  );
}

export function ProjectResources(props: ProjectKnowledgeProps) {
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const { projectId } = props;
  const viewer = useStudioSelector((s) => s.viewer);
  const pages = useStudioSelector((s) => {
    const project = s.getProject(projectId);
    return projectId && project && s.canViewProject(project) ? s.wikiByProject[projectId] : undefined;
  });
  const storageKey = 'chobits:wiki-pins:' + JSON.stringify([viewer, projectId]);
  const artifacts = recentArtifacts(props).slice(0, 3);
  if (!artifacts.length && !pages?.length) return null;
  return (
    <Tile className="cb-project-knowledge">
      <h2>{t('resources')}</h2>
      <div className="cb-knowledge-resources">
        {projectId && !!pages?.length && <WikiResources key={storageKey} storageKey={storageKey} projectId={projectId} pages={pages} />}
        {!!artifacts.length && <section>
          <h3>{t('recentArtifacts')}</h3>
          <ArtifactList artifacts={artifacts} />
        </section>}
      </div>
    </Tile>
  );
}

export function ProjectArtifacts({ threads, projectId }: ProjectKnowledgeProps) {
  const t = useSliceT(PROJECT_KNOWLEDGE_MESSAGES);
  const [query, setQuery] = useState('');
  const artifacts = useMemo(() => recentArtifacts({ threads, projectId }), [threads, projectId]);
  const term = query.trim().toLowerCase();
  const matches = artifacts.filter(({ file, post, thread }) => !term ||
    [file.name, file.path, thread.title, '#' + thread.iid, thread.hostSite, post.author].some((value) => value.toLowerCase().includes(term)));
  return (
    <Tile className="cb-project-knowledge">
      <div className="cb-knowledge-heading">
        <h2>{t('recentArtifacts')} ({matches.length})</h2>
        <span>{t('scope')}</span>
      </div>
      {!!artifacts.length && <Layer>
        <Search size="sm" labelText={t('search')} placeholder={t('search')} value={query}
          closeButtonLabelText={t('clear')} onChange={(e) => setQuery(e.target.value)} onClear={() => setQuery('')} />
      </Layer>}
      {matches.length ? <ArtifactList artifacts={matches} /> :
        <p role="status" className="cb-knowledge-muted">{t(artifacts.length ? 'noMatch' : 'noArtifacts')}</p>}
    </Tile>
  );
}
