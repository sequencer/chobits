import { memo, useCallback, useMemo, useState } from 'react';
import { createPortal } from 'react-dom';
import { Button, InlineLoading, Modal, Tag, Theme } from '@carbon/react';
import { ChevronLeft, ChevronRight, Code, Download, Image as ImageIcon, Renew, Video, VolumeUp } from '@carbon/icons-react';
import { apiDownloadBlob } from '../../api/httpClient';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { FastIconButton as IconButton } from '../../components/FastCarbon';
import { useI18n, useSliceT } from '../../i18n/index';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { getBlobDownloadUrl } from '../../lib/blobUri';
import {
  getStagedMediaBlob,
  resolveSafeMediaInfo,
  useMediaObjectUrl,
  type SafeMediaInfo,
} from '../../lib/mediaPreview';
import type { Attachment } from '../../types/models';
import { downloadBlobFile } from '../editor/editorUtils';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';

export interface PostAttachmentsError {
  title: string;
  message: string;
}

export interface PostAttachmentsProps {
  attachments: readonly Attachment[];
  threadId: string;
  onError?: (err: PostAttachmentsError) => void;
}

interface MediaAttachmentEntry {
  index: number;
  att: Attachment;
  media: SafeMediaInfo;
  blobUrl: string | null;
  key: string;
}

interface MediaItemProps {
  entry: MediaAttachmentEntry;
  threadId: string;
  backendConnected: boolean;
  inModal?: boolean;
  onOpenLightbox: (index: number) => void;
  onDownload: (att: Attachment) => void;
}

const MediaAttachmentItem = memo(function MediaAttachmentItem({
  entry,
  threadId,
  backendConnected,
  inModal,
  onOpenLightbox,
  onDownload,
}: MediaItemProps) {
  const { locale } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const { att, media, blobUrl } = entry;

  const sha = att.sha256?.trim().toLowerCase() ?? null;
  const cacheKey = backendConnected && sha ? `blob:${threadId}:${sha}:${media.mimeType}` : null;
  const fallbackUrl = !backendConnected ? (blobUrl ?? (att.uri || null)) : null;

  const loader = useCallback(() => {
    if (!sha) return Promise.reject(new Error('Missing blob digest'));
    const staged = getStagedMediaBlob(sha);
    if (staged) return Promise.resolve(staged);
    return apiDownloadBlob(sha, threadId);
  }, [sha, threadId]);

  const formatErr = useCallback(
    (err: unknown) => formatServiceErrorMessage(err, locale),
    [locale],
  );

  const stream = useMemo(
    () => (backendConnected && sha ? { source: 'blob' as const, threadId, sha256: sha } : null),
    [backendConnected, sha, threadId],
  );

  const { status, url, error, containerRef, loadNow, retry, onMediaError } = useMediaObjectUrl({
    cacheKey,
    mimeType: media.mimeType,
    enabled: Boolean(backendConnected && sha),
    fallbackUrl,
    sizeBytes: att.sizeBytes,
    stream,
    loader,
    formatError: formatErr,
  });

  if (media.kind === 'image') {
    if (status === 'ready' && url) {
      if (inModal) {
        return <img ref={containerRef} src={url} alt={att.name} className="cb-image-lightbox-img" onError={onMediaError} />;
      }
      return (
        <button
          ref={containerRef}
          type="button"
          className="cb-image-card"
          title={t('imagePreviewTitle', { name: att.name })}
          aria-label={t('imagePreviewTitle', { name: att.name })}
          onClick={() => onOpenLightbox(entry.index)}
        >
          <img src={url} alt={att.name} className="cb-image-thumb" loading="lazy" onError={onMediaError} />
        </button>
      );
    }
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

  if (media.kind === 'audio') {
    return (
      <div
        ref={containerRef}
        className={`cb-media-card cb-media-card--audio${status === 'error' ? ' is-error' : ''}`}
        data-media-kind="audio"
      >
        {!inModal && (
          <div className="cb-media-card-bar">
            <div className="cb-media-card-meta">
              <VolumeUp size={16} aria-hidden="true" />
              <span className="cb-att-name" title={att.name}>{att.name}</span>
              <span className="cb-att-size">{att.size}</span>
            </div>
            {sha && (
              <IconButton
                kind="ghost"
                size="sm"
                label={`${t('attachmentDownloadLabel')} ${att.name}`}
                onClick={() => onDownload(att)}
              >
                <Download size={16} />
              </IconButton>
            )}
          </div>
        )}
        {status === 'ready' && url ? (
          <audio
            controls
            preload="metadata"
            src={url}
            className="cb-audio-player"
            aria-label={att.name}
            onError={onMediaError}
          />
        ) : status === 'deferred' ? (
          <div className="cb-media-card-state">
            <Button kind="tertiary" size="sm" onClick={loadNow}>
              {t('mediaLoadPreviewBtn', { size: att.size })}
            </Button>
          </div>
        ) : status === 'error' ? (
          <div className="cb-media-card-state">
            <span className="cb-media-error-text">{error || t('mediaLoadErrorTitle')}</span>
            <Button kind="ghost" size="sm" renderIcon={Renew} onClick={retry}>
              {git('retry')}
            </Button>
          </div>
        ) : status === 'loading' ? (
          <div className="cb-media-card-state">
            <InlineLoading status="active" description={t('mediaLoadingLabel')} />
          </div>
        ) : (
          <div className="cb-media-card-state" />
        )}
      </div>
    );
  }

  // Video card
  return (
    <div
      ref={containerRef}
      className={`cb-media-card cb-media-card--video${status === 'error' ? ' is-error' : ''}`}
      data-media-kind="video"
    >
      {status === 'ready' && url ? (
        <video
          controls
          preload="metadata"
          playsInline
          src={url}
          className="cb-video-player"
          aria-label={att.name}
          onError={onMediaError}
        />
      ) : status === 'deferred' ? (
        <div className="cb-media-card-state cb-media-card-state--video">
          <Button kind="tertiary" size="sm" onClick={loadNow}>
            {t('mediaLoadPreviewBtn', { size: att.size })}
          </Button>
        </div>
      ) : status === 'error' ? (
        <div className="cb-media-card-state cb-media-card-state--video">
          <span className="cb-media-error-text">{error || t('mediaLoadErrorTitle')}</span>
          <Button kind="ghost" size="sm" renderIcon={Renew} onClick={retry}>
            {git('retry')}
          </Button>
        </div>
      ) : status === 'loading' ? (
        <div className="cb-media-card-state cb-media-card-state--video">
          <InlineLoading status="active" description={t('mediaLoadingLabel')} />
        </div>
      ) : (
        <div className="cb-media-card-state cb-media-card-state--video" />
      )}
      {!inModal && (
        <div className="cb-media-card-bar">
          <div className="cb-media-card-meta">
            <Video size={16} aria-hidden="true" />
            <span className="cb-att-name" title={att.name}>{att.name}</span>
            <span className="cb-att-size">{att.size}</span>
          </div>
          {sha && (
            <IconButton
              kind="ghost"
              size="sm"
              label={`${t('attachmentDownloadLabel')} ${att.name}`}
              onClick={() => onDownload(att)}
            >
              <Download size={16} />
            </IconButton>
          )}
        </div>
      )}
    </div>
  );
});

function renderAttachmentIcon(kind: Attachment['kind']) {
  if (kind === 'image') return <ImageIcon size={14} aria-hidden="true" />;
  if (kind === 'audio') return <VolumeUp size={14} aria-hidden="true" />;
  if (kind === 'video') return <Video size={14} aria-hidden="true" />;
  return <Download size={14} aria-hidden="true" />;
}

export const PostAttachments = memo(function PostAttachments({
  attachments,
  threadId,
  onError,
}: PostAttachmentsProps) {
  const actions = useStudioActions();
  const backendConnected = useStudioSelector((s) => s.backendConnected);
  const theme = useStudioSelector((s) => s.theme);
  const { locale, tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const [selection, setSelection] = useState<{ threadId: string; index: number; sha?: string | null } | null>(null);

  const triggerDownload = useCallback(
    (att: Attachment) => {
      const sha256 = att.sha256;
      const name = att.name || att.path || 'attachment.bin';
      if (!sha256) return;
      if (!backendConnected) {
        const url = getBlobDownloadUrl(sha256);
        if (!url) return;
        const link = document.createElement('a');
        link.href = url;
        link.download = name;
        link.click();
        return;
      }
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

  const openAttachment = useCallback((index: number) => {
    setSelection({ threadId, index, sha: attachments[index]?.sha256 });
  }, [attachments, threadId]);

  const mediaEntries = useMemo(() => {
    const entries: MediaAttachmentEntry[] = [];
    attachments.forEach((att, idx) => {
      const media = resolveSafeMediaInfo(att.name || att.path, att.mediaType);
      if (!media) return;
      if (att.kind !== 'image' && att.kind !== 'audio' && att.kind !== 'video') return;
      const blobUrl = getBlobDownloadUrl(att.sha256);
      if (!blobUrl && (backendConnected || !att.uri)) return;
      const entry: MediaAttachmentEntry = {
        index: idx,
        att,
        media,
        blobUrl,
        key: `${media.kind}-${att.sha256 ?? att.uri ?? att.name}-${idx}`,
      };
      entries.push(entry);
    });
    return entries;
  }, [attachments, backendConnected]);

  if (attachments.length === 0) return null;

  const imageEntries = mediaEntries.filter(({ media }) => media.kind === 'image');
  const avEntries = mediaEntries.filter(({ media }) => media.kind !== 'image');
  const selected = selection?.threadId === threadId ? attachments[selection.index] : undefined;
  const active = selected && selected.sha256 === selection?.sha ? selected : null;
  const position = mediaEntries.findIndex(({ index }) => index === selection?.index);
  const preview = mediaEntries[position];
  const canNavigate = preview && mediaEntries.length > 1;
  const move = (step: number) => {
    const next = mediaEntries[(position + step + mediaEntries.length) % mediaEntries.length];
    if (next) openAttachment(next.index);
  };
  const lightboxNode = active ? (
    <Theme theme={theme === 'dark' ? 'g100' : 'g10'}>
      <div onKeyDown={(event) => {
        if (!canNavigate || event.altKey || event.ctrlKey || event.metaKey) return;
        if (event.target instanceof HTMLMediaElement) return;
        if (event.key !== 'ArrowLeft' && event.key !== 'ArrowRight') return;
        event.preventDefault();
        event.stopPropagation();
        move(event.key === 'ArrowLeft' ? -1 : 1);
      }}>
        <Modal
          open
          size={preview ? 'lg' : 'sm'}
          className="cb-image-lightbox-modal"
          passiveModal={!active.sha256}
          modalHeading={active.name || active.path}
          modalLabel={active.size}
          closeButtonLabel={tc('close')}
          onRequestClose={() => setSelection(null)}
          primaryButtonText={t('attachmentDownloadLabel')}
          secondaryButtonText={preview ? tc('close') : tc('cancel')}
          onRequestSubmit={() => {
            triggerDownload(active);
            if (!preview) setSelection(null);
          }}
        >
          {canNavigate && (
            <div className="cb-media-navigation">
              <IconButton kind="ghost" size="sm" label={t('previousMedia')} onClick={() => move(-1)}>
                <ChevronLeft size={16} />
              </IconButton>
              <span aria-live="polite">{position + 1} / {mediaEntries.length}</span>
              <IconButton kind="ghost" size="sm" label={t('nextMedia')} onClick={() => move(1)}>
                <ChevronRight size={16} />
              </IconButton>
            </div>
          )}
          {preview ? (
            <div className="cb-image-lightbox-stage">
              <MediaAttachmentItem
                key={preview.key}
                entry={preview}
                threadId={threadId}
                backendConnected={backendConnected}
                inModal
                onOpenLightbox={openAttachment}
                onDownload={triggerDownload}
              />
            </div>
          ) : <p>{t('confirmAttachmentDownload')}</p>}
        </Modal>
      </div>
    </Theme>
  ) : null;

  return (
    <div className="dl-atts">
      {imageEntries.length > 0 && (
        <div className="cb-image-gallery">
          {imageEntries.map((entry) => (
            <MediaAttachmentItem
              key={entry.key}
              entry={entry}
              threadId={threadId}
              backendConnected={backendConnected}
              onOpenLightbox={openAttachment}
              onDownload={triggerDownload}
            />
          ))}
        </div>
      )}
      {avEntries.length > 0 && (
        <div className="cb-media-stack">
          {avEntries.map((entry) => (
            <MediaAttachmentItem
              key={entry.key}
              entry={entry}
              threadId={threadId}
              backendConnected={backendConnected}
              onOpenLightbox={openAttachment}
              onDownload={triggerDownload}
            />
          ))}
        </div>
      )}
      <div className="cb-att-list">
        {attachments.map((att, idx) => {
          const blobUrl = getBlobDownloadUrl(att.sha256);
          const isSnapshot = Boolean(att.format || att.fileCount !== undefined || att.baseCommit);
          const key = `att-${att.sha256 ?? att.uri ?? att.name}-${idx}`;
          const label = (
            <>
              <span className="cb-att-name">{att.name || att.path}</span>
              <span className="cb-att-size">{att.size}</span>
              {att.format && <Tag size="sm" type="cool-gray">{att.format}</Tag>}
              {typeof att.fileCount === 'number' && (
                <Tag size="sm" type="gray">{t('snapshotFileCountLabel', { count: att.fileCount })}</Tag>
              )}
              {att.baseCommit && (
                <Tag size="sm" type="teal">{t('snapshotBaseCommitLabel', { commit: att.baseCommit.slice(0, 7) })}</Tag>
              )}
            </>
          );
          if (blobUrl) {
            return (
              <a
                key={key}
                href={blobUrl}
                aria-haspopup="dialog"
                className="gl-att-chip"
                title={isSnapshot ? `${att.name} (${att.format ?? 'archive'})` : att.name}
                data-blob-download={att.sha256 ?? blobUrl}
                onClick={(event) => {
                  event.preventDefault();
                  openAttachment(idx);
                }}
              >
                {renderAttachmentIcon(att.kind)}{label}
              </a>
            );
          }
          if (att.isText) {
            return (
              <button
                key={key}
                type="button"
                className="gl-att-chip"
                title={t('openAttachmentTitle', { path: att.path })}
                onClick={() => actions.openAttachmentInEditor(threadId, att.path)}
              >
                <Code size={14} aria-hidden="true" />{label}
              </button>
            );
          }
          return <span key={key} className="gl-att-chip">{label}</span>;
        })}
      </div>
      {lightboxNode && typeof document !== 'undefined' && document.body
        ? createPortal(lightboxNode, document.body)
        : lightboxNode}
    </div>
  );
});
