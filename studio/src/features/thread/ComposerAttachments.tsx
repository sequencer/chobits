import { memo, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { createPortal } from 'react-dom';
import { Button, DismissibleTag, InlineLoading, Theme } from '@carbon/react';
import { Close, Image as ImageIcon, Renew } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { useStudioSelector } from '../../api/studioContext';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useI18n, useSliceT } from '../../i18n/index';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getBlobDownloadUrl } from '../../lib/blobUri';
import { extractMarkdownImageEmbeds, type MarkdownImageEmbed } from '../../lib/markdownImages';
import { resolveSafeMediaInfo, getStagedMediaBlob } from '../../lib/mediaPreview';
import { AttachmentImage, useAttachmentMedia, type AttachmentMediaEntry } from './AttachmentMedia';
import { MediaGallery, GalleryImage } from '../../components/MediaGallery';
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

interface ComposerStagedImageCardProps {
  entry: AttachmentMediaEntry;
  threadId: string | null;
  backendConnected: boolean;
  tagLabel: 'path' | 'name';
  onRemove: (uri: string) => void;
  onOpenLightbox: (key: string) => void;
}

const ComposerStagedImageCard = memo(function ComposerStagedImageCard({
  entry,
  threadId,
  backendConnected,
  tagLabel,
  onRemove,
  onOpenLightbox,
}: ComposerStagedImageCardProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const { att } = entry;

  const displayName = (tagLabel === 'name' ? att.name || att.path : att.path || att.name) || 'image';
  const removeLabel = t('removeAttachmentAria', { path: displayName });

  const { status, url, error, containerRef, loadNow, retry, onMediaError } =
    useAttachmentMedia({ entry, threadId, backendConnected });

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
          onClick={() => onOpenLightbox(entry.key)}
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
  onOpenLightbox: (key: string) => void;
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
        onClick={() => onOpenLightbox(embed.src)}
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
  const { locale } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);

  const [lightbox, setLightbox] = useState<{ scopeKey: string; key: string } | null>(null);
  const scopeKey = threadId ?? '__new_thread__';
  const activeLightbox = lightbox && lightbox.scopeKey === scopeKey ? lightbox.key : null;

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
    (key: string) => {
      setLightbox({ scopeKey, key });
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
      return { imageEntries: [] as AttachmentMediaEntry[], tagAttachments: attachments };
    }
    const imgs: AttachmentMediaEntry[] = [];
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

  const galleryItems = activeLightbox ? [
    ...imageEntries.map((entry) => ({
      key: entry.key,
      name: entry.att.name || entry.att.path,
      size: entry.att.size,
      thumbnail: <AttachmentImage thumbnail entry={entry} threadId={threadId} backendConnected={backendConnected} />,
    })),
    ...markdownEmbeds.map((embed) => ({
      key: embed.src,
      name: embed.label,
      thumbnail: <img src={embed.src} alt="" loading="lazy" referrerPolicy="no-referrer" />,
    })),
  ] : [];
  const position = galleryItems.findIndex((item) => item.key === activeLightbox);
  const entry = imageEntries[position];
  const embed = markdownEmbeds[position - imageEntries.length];
  const downloadable = entry?.att.sha256 && (backendConnected || getStagedMediaBlob(entry.att.sha256));
  const lightboxNode = entry || embed ? (
    <Theme theme={theme === 'dark' ? 'g100' : 'g10'}>
      <MediaGallery
        items={galleryItems}
        index={position}
        onSelect={(index) => openLightbox(galleryItems[index]!.key)}
        onClose={closeLightbox}
        onDownload={downloadable ? () => triggerDownload(entry.att) : undefined}
      >
        {entry
          ? <AttachmentImage entry={entry} threadId={threadId} backendConnected={backendConnected} />
          : embed && <GalleryImage src={embed.src} alt={embed.label} referrerPolicy="no-referrer" />}
      </MediaGallery>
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
