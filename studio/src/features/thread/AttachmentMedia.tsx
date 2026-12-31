import { useCallback, useMemo } from 'react';
import { Button, InlineLoading } from '@carbon/react';
import { Image as ImageIcon, Renew } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { GalleryImage } from '../../components/MediaGallery';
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

export function useAttachmentMedia({ entry, threadId, backendConnected }: SourceProps) {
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
    mimeType: media.mimeType,
    enabled: hasAuthorizedSource,
    fallbackUrl,
    sizeBytes: att.sizeBytes,
    stream,
    loader,
    formatError: formatErr,
  });
}

export function AttachmentImage({ thumbnail, ...source }: SourceProps & { thumbnail?: boolean }) {
  const state = useAttachmentMedia(source);
  const { status, url, containerRef, onMediaError } = state;
  const { att } = source.entry;
  if (thumbnail) {
    return status === 'ready' && url
      ? <img ref={containerRef} src={url} alt="" loading="lazy" onError={onMediaError} />
      : <span ref={containerRef}><ImageIcon size={20} /></span>;
  }
  if (status === 'ready' && url) {
    return <GalleryImage src={url} alt={att.name || att.path} onError={onMediaError} />;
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
