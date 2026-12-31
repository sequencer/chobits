import { useCallback, useMemo } from 'react';
import { Button, InlineLoading } from '@carbon/react';
import { Image as ImageIcon, Renew, Video, VolumeUp } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import type { MarkdownImageEmbed } from '../../lib/markdownImages';
import { GalleryImage, type GalleryItem, type ImageZoom } from '../../components/MediaGallery';
import { useI18n, useSliceT } from '../../i18n';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getStagedMediaBlob, useMediaObjectUrl, type SafeMediaInfo } from '../../lib/mediaPreview';
import type { Attachment } from '../../types/models';

export interface AttachmentMediaEntry {
  att: Attachment;
  media: SafeMediaInfo;
  blobUrl: string | null;
  key: string;
}

interface SourceProps {
  entry: AttachmentMediaEntry;
  threadId: string | null;
  backendConnected: boolean;
}

export function useAttachmentMedia({ entry, threadId, backendConnected, lazy = true }: SourceProps & { lazy?: boolean }) {
  const { locale } = useI18n();
  const { att, media, blobUrl } = entry;
  const sha = att.sha256?.trim().toLowerCase() ?? null;
  const localBlob = sha ? getStagedMediaBlob(sha) : null;
  const hasAuthorizedSource = Boolean(sha && (localBlob || backendConnected));
  const cacheKey = hasAuthorizedSource
    ? `blob:${threadId ?? 'staged'}:${sha}:${media.mimeType}`
    : null;
  const fallbackUrl = !hasAuthorizedSource && !backendConnected ? (blobUrl ?? (att.uri || null)) : null;

  const loader = useCallback(() => {
    if (!sha) return Promise.reject(new Error('Missing blob digest'));
    const cached = getStagedMediaBlob(sha);
    if (cached) return Promise.resolve(cached);
    return apiDownloadBlob(sha, threadId);
  }, [sha, threadId]);

  const formatErr = useCallback(
    (err: unknown) => formatServiceErrorMessage(err, locale),
    [locale],
  );

  const stream = useMemo(
    () =>
      !localBlob && backendConnected && threadId && sha
        ? { source: 'blob' as const, threadId, sha256: sha }
        : null,
    [backendConnected, localBlob, sha, threadId],
  );

  return useMediaObjectUrl({
    cacheKey,
    lazy,
    mimeType: media.mimeType,
    enabled: hasAuthorizedSource,
    fallbackUrl,
    sizeBytes: att.sizeBytes,
    stream,
    loader,
    formatError: formatErr,
  });
}

export type AttachmentGalleryItem = GalleryItem & (
  | { source: 'attachment'; entry: AttachmentMediaEntry }
  | { source: 'markdown'; embed: MarkdownImageEmbed }
);

export function attachmentGalleryItem(
  entry: AttachmentMediaEntry,
  threadId: string | null,
  backendConnected: boolean,
): AttachmentGalleryItem {
  const { key, att, media } = entry;
  const Icon = media.kind === 'audio' ? VolumeUp : Video;
  return {
    source: 'attachment',
    kind: media.kind,
    entry,
    key,
    name: att.name || att.path,
    size: att.size,
    thumbnail: media.kind === 'image'
      ? <AttachmentThumbnail entry={entry} threadId={threadId} backendConnected={backendConnected} />
      : <Icon size={14} aria-hidden="true" />,
  };
}

function AttachmentThumbnail(source: SourceProps) {
  const { status, url, containerRef, onMediaError } = useAttachmentMedia(source);
  return status === 'ready' && url
    ? <img ref={containerRef} src={url} alt="" loading="lazy" onError={onMediaError} />
    : <span ref={containerRef}><ImageIcon size={20} /></span>;
}

export function AttachmentImage({ zoom, ...source }: SourceProps & { zoom: ImageZoom }) {
  const state = useAttachmentMedia({ ...source, lazy: false });
  const { status, url, onMediaError } = state;
  const { att } = source.entry;
  if (status === 'ready' && url) {
    return <GalleryImage zoom={zoom} src={url} alt={att.name || att.path} onError={onMediaError} />;
  }
  return <ImagePlaceholder state={state} att={att} />;
}

export function ImagePlaceholder({ state, att }: { state: ReturnType<typeof useAttachmentMedia>; att: Attachment }) {
  const { status, error, containerRef, loadNow, retry } = state;
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  return (
    <div
      ref={containerRef}
      className={`cb-media-placeholder${status === 'error' ? ' is-error' : ''}`}
      data-media-kind="image"
    >
      <ImageIcon size={16} aria-hidden="true" />
      <span className="cb-att-name">{att.name}</span>
      {status === 'deferred' && (
        <Button kind="tertiary" size="sm" onClick={loadNow}>
          {t('mediaLoadPreviewBtn', { size: att.size })}
        </Button>
      )}
      {status === 'loading' && (
        <InlineLoading status="active" description={t('mediaLoadingLabel')} />
      )}
      {status === 'error' && (
        <>
          <span className="cb-media-error-text">{error || t('mediaLoadErrorTitle')}</span>
          <Button kind="ghost" size="sm" renderIcon={Renew} onClick={retry}>
            {git('retry')}
          </Button>
        </>
      )}
    </div>
  );
}
