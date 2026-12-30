import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Button, DismissibleTag, InlineLoading, Modal, Theme } from '@carbon/react';
import { Close, Image as ImageIcon, Renew } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { useStudioSelector } from '../../api/studioContext';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useI18n, useSliceT } from '../../i18n/index';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getBlobDownloadUrl } from '../../lib/blobUri';
import { extractMarkdownImageEmbeds, type MarkdownImageEmbed } from '../../lib/markdownImages';
import {
  getStagedMediaBlob,
  resolveSafeMediaInfo,
  useMediaObjectUrl,
  type SafeMediaInfo,
} from '../../lib/mediaPreview';
import type { Attachment } from '../../types/models';
import { downloadBlobFile } from '../editor/editorUtils';
import type { PostAttachmentsError } from './PostAttachments';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';
import './thread.scss';

export interface ComposerAttachmentsProps {
  attachments: readonly Attachment[];
  draftText: string;
  threadId: string | null;
  showImagePreviews?: boolean;
  tagLabel?: 'path' | 'name';
  className?: string;
  testId?: string;
  onRemoveAttachment: (uri: string) => void;
  onError?: (err: PostAttachmentsError) => void;
  onLightboxOpenChange?: (open: boolean) => void;
}

interface StagedImageEntry {
  att: Attachment;
  media: SafeMediaInfo;
  blobUrl: string | null;
  key: string;
}

interface ComposerLightboxTarget {
  name: string;
  size?: string;
  url: string;
  isExternal?: boolean;
  downloadAtt?: Attachment;
}

interface ComposerStagedImageCardProps {
  entry: StagedImageEntry;
  threadId: string | null;
  backendConnected: boolean;
  tagLabel: 'path' | 'name';
  onRemove: (uri: string) => void;
  onOpenLightbox: (target: ComposerLightboxTarget) => void;
}

const ComposerStagedImageCard = memo(function ComposerStagedImageCard({
  entry,
  threadId,
  backendConnected,
  tagLabel,
  onRemove,
  onOpenLightbox,
}: ComposerStagedImageCardProps) {
  const { locale } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const { att, media, blobUrl } = entry;

  const displayName = (tagLabel === 'name' ? att.name || att.path : att.path || att.name) || 'image';
  const removeLabel = t('removeAttachmentAria', { path: displayName });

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

  const { status, url, error, containerRef, loadNow, retry, onMediaError } = useMediaObjectUrl({
    cacheKey,
    mimeType: media.mimeType,
    enabled: hasAuthorizedSource,
    fallbackUrl,
    sizeBytes: att.sizeBytes,
    stream,
    loader,
    formatError: formatErr,
  });

  const removeButton = (
    <button
      type="button"
      className="cb-composer-image-remove"
      title={removeLabel}
      aria-label={removeLabel}
      onClick={() => onRemove(att.uri)}
    >
      <Close size={16} aria-hidden="true" />
    </button>
  );

  if (status === 'ready' && url) {
    return (
      <div className="cb-composer-image-item" data-media-source="attachment">
        <button
          ref={containerRef}
          type="button"
          className="cb-image-card cb-composer-image-card"
          title={t('imagePreviewTitle', { name: att.name || displayName })}
          aria-label={t('imagePreviewTitle', { name: att.name || displayName })}
          onClick={() =>
            onOpenLightbox({
              name: att.name || displayName,
              size: att.size,
              url,
              downloadAtt: att,
            })
          }
        >
          <img
            src={url}
            alt={att.name || displayName}
            className="cb-composer-image-thumb"
            loading="lazy"
            onError={onMediaError}
          />
        </button>
        {removeButton}
      </div>
    );
  }

  return (
    <div
      ref={containerRef}
      className={`cb-media-placeholder cb-composer-media-placeholder${status === 'error' ? ' is-error' : ''}`}
      data-media-kind="image"
      data-media-source="attachment"
    >
      <ImageIcon size={16} aria-hidden="true" />
      <span className="cb-att-name" title={displayName}>{displayName}</span>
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
      {removeButton}
    </div>
  );
});

interface ComposerMarkdownImageCardProps {
  embed: MarkdownImageEmbed;
  onOpenLightbox: (target: ComposerLightboxTarget) => void;
}

const ComposerMarkdownImageCard = memo(function ComposerMarkdownImageCard({
  embed,
  onOpenLightbox,
}: ComposerMarkdownImageCardProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const [retrySeq, setRetrySeq] = useState(0);
  const [failed, setFailed] = useState<{ src: string; seq: number } | null>(null);
  const isError = failed !== null && failed.src === embed.src && failed.seq === retrySeq;

  if (isError) {
    return (
      <div
        className="cb-media-placeholder cb-composer-media-placeholder is-error"
        data-media-kind="image"
        data-media-source="markdown"
      >
        <ImageIcon size={16} aria-hidden="true" />
        <span className="cb-att-name" title={embed.label}>{embed.label}</span>
        <span className="cb-media-error-text">{t('mediaLoadErrorTitle')}</span>
        <Button
          kind="ghost"
          size="sm"
          renderIcon={Renew}
          onClick={() => setRetrySeq((n) => n + 1)}
        >
          {git('retry')}
        </Button>
      </div>
    );
  }

  return (
    <div className="cb-composer-image-item" data-media-source="markdown">
      <button
        type="button"
        className="cb-image-card cb-composer-image-card"
        title={t('imagePreviewTitle', { name: embed.label })}
        aria-label={t('imagePreviewTitle', { name: embed.label })}
        onClick={() =>
          onOpenLightbox({
            name: embed.label,
            url: embed.src,
            isExternal: true,
          })
        }
      >
        <img
          key={retrySeq}
          src={embed.src}
          alt={embed.alt || embed.label}
          title={embed.title}
          className="cb-composer-image-thumb"
          loading="lazy"
          referrerPolicy="no-referrer"
          onError={() => setFailed({ src: embed.src, seq: retrySeq })}
        />
      </button>
    </div>
  );
});

export const ComposerAttachments = memo(function ComposerAttachments({
  attachments,
  draftText,
  threadId,
  showImagePreviews = true,
  tagLabel = 'path',
  className,
  testId,
  onRemoveAttachment,
  onError,
  onLightboxOpenChange,
}: ComposerAttachmentsProps) {
  const backendConnected = useStudioSelector((s) => s.backendConnected);
  const theme = useStudioSelector((s) => s.theme);
  const { locale, tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const [lightbox, setLightbox] = useState<{ scopeKey: string; target: ComposerLightboxTarget } | null>(null);
  const scopeKey = threadId ?? '__new_thread__';
  const activeLightbox = lightbox && lightbox.scopeKey === scopeKey ? lightbox.target : null;

  const lightboxOpenRef = useRef(false);
  const onLightboxOpenChangeRef = useRef(onLightboxOpenChange);
  useEffect(() => {
    onLightboxOpenChangeRef.current = onLightboxOpenChange;
  });
  useEffect(
    () => () => {
      if (lightboxOpenRef.current) {
        lightboxOpenRef.current = false;
        onLightboxOpenChangeRef.current?.(false);
      }
    },
    [],
  );

  const openLightbox = useCallback(
    (target: ComposerLightboxTarget) => {
      setLightbox({ scopeKey, target });
      if (!lightboxOpenRef.current) {
        lightboxOpenRef.current = true;
        onLightboxOpenChangeRef.current?.(true);
      }
    },
    [scopeKey],
  );

  const closeLightbox = useCallback(() => {
    setLightbox(null);
    if (lightboxOpenRef.current) {
      lightboxOpenRef.current = false;
      onLightboxOpenChangeRef.current?.(false);
    }
  }, []);

  const triggerDownload = useCallback(
    (att: Attachment) => {
      const sha256 = att.sha256;
      const name = att.name || att.path || 'attachment.bin';
      if (!sha256) return;
      const cached = getStagedMediaBlob(sha256);
      if (cached) {
        downloadBlobFile(name, cached);
        return;
      }
      if (!backendConnected) return;
      void apiDownloadBlob(sha256, threadId)
        .then((blob) => downloadBlobFile(name, blob))
        .catch((err) => {
          onError?.({
            title: t('downloadFailedTitle'),
            message: formatServiceErrorMessage(err, locale),
          });
        });
    },
    [backendConnected, locale, onError, t, threadId],
  );

  const { imageEntries, tagAttachments } = useMemo(() => {
    if (!showImagePreviews) {
      return { imageEntries: [] as StagedImageEntry[], tagAttachments: attachments };
    }
    const imgs: StagedImageEntry[] = [];
    const tags: Attachment[] = [];
    attachments.forEach((att, idx) => {
      const media = resolveSafeMediaInfo(att.name || att.path, att.mediaType);
      const blobUrl = getBlobDownloadUrl(att.sha256);
      const hasStagedLocal = Boolean(att.sha256 && getStagedMediaBlob(att.sha256));
      const canRenderImage =
        att.kind === 'image' &&
        media?.kind === 'image' &&
        Boolean(hasStagedLocal || (blobUrl && backendConnected) || (!backendConnected && (blobUrl || att.uri)));
      if (canRenderImage && media) {
        imgs.push({
          att,
          media,
          blobUrl,
          key: `composer-img-${att.sha256 ?? att.uri ?? att.name}-${idx}`,
        });
      } else {
        tags.push(att);
      }
    });
    return { imageEntries: imgs, tagAttachments: tags };
  }, [attachments, backendConnected, showImagePreviews]);

  const markdownEmbeds = useMemo(
    () => (showImagePreviews ? extractMarkdownImageEmbeds(draftText) : []),
    [draftText, showImagePreviews],
  );

  if (imageEntries.length === 0 && markdownEmbeds.length === 0 && tagAttachments.length === 0) {
    return null;
  }

  const canDownloadLightbox = Boolean(
    activeLightbox?.downloadAtt?.sha256 &&
      (backendConnected || getStagedMediaBlob(activeLightbox.downloadAtt.sha256)),
  );

  const lightboxNode = activeLightbox ? (
    <Theme theme={theme === 'dark' ? 'g100' : 'g10'}>
      <Modal
        open
        size="lg"
        className="cb-image-lightbox-modal"
        passiveModal={!canDownloadLightbox}
        modalHeading={activeLightbox.name}
        modalLabel={activeLightbox.size}
        closeButtonLabel={tc('close')}
        onRequestClose={closeLightbox}
        {...(canDownloadLightbox && activeLightbox.downloadAtt
          ? {
              primaryButtonText: t('attachmentDownloadLabel'),
              secondaryButtonText: tc('close'),
              onRequestSubmit: () => triggerDownload(activeLightbox.downloadAtt!),
            }
          : {})}
      >
        <div className="cb-image-lightbox-stage">
          <img
            src={activeLightbox.url}
            alt={activeLightbox.name}
            className="cb-image-lightbox-img"
            referrerPolicy={activeLightbox.isExternal ? 'no-referrer' : undefined}
          />
        </div>
      </Modal>
    </Theme>
  ) : null;

  const hasImages = imageEntries.length > 0 || markdownEmbeds.length > 0;

  return (
    <div className={className} data-testid={testId}>
      {hasImages && (
        <div className="cb-composer-image-strip" data-testid="composer-image-strip">
          {imageEntries.map((entry) => (
            <ComposerStagedImageCard
              key={entry.key}
              entry={entry}
              threadId={threadId}
              backendConnected={backendConnected}
              tagLabel={tagLabel}
              onRemove={onRemoveAttachment}
              onOpenLightbox={openLightbox}
            />
          ))}
          {markdownEmbeds.map((embed) => (
            <ComposerMarkdownImageCard
              key={`composer-md-img-${embed.src}`}
              embed={embed}
              onOpenLightbox={openLightbox}
            />
          ))}
        </div>
      )}
      {tagAttachments.length > 0 && (
        <div className="cb-composer-att-tags">
          {tagAttachments.map((att) => {
            const text = (tagLabel === 'name' ? att.name || att.path : att.path || att.name) || 'attachment';
            const removeAria = t('removeAttachmentAria', { path: text });
            return (
              <DismissibleTag
                key={att.uri}
                size="sm"
                type="cool-gray"
                text={text}
                title={removeAria}
                dismissTooltipLabel={removeAria}
                onClose={() => onRemoveAttachment(att.uri)}
              />
            );
          })}
        </div>
      )}
      {lightboxNode && typeof document !== 'undefined' && document.body
        ? createPortal(lightboxNode, document.body)
        : lightboxNode}
    </div>
  );
});
