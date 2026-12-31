import { useEffect, useState } from 'react';
import { InlineLoading, Modal } from '@carbon/react';
import { apiDownloadBlob } from '../../api/httpClient';
import { useI18n, useSliceT } from '../../i18n';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';

// Apply the policy before the browser parses any attachment markup. The iframe
// allows inline scripts but must never share Studio's origin.
const htmlPolicy = [
  "default-src 'none'",
  "base-uri 'none'",
  "form-action 'none'",
  "script-src 'unsafe-inline'",
  "style-src 'unsafe-inline'",
  'img-src data: blob:',
  'media-src data: blob:',
  'font-src data:',
].join('; ');

const htmlPrefix = `<!doctype html>
<meta http-equiv="Content-Security-Policy" content="${htmlPolicy}">
<meta name="referrer" content="no-referrer">`;

type HtmlPreview =
  | { status: 'loading' }
  | { status: 'failed' }
  | { status: 'ready'; blob: Blob; srcDoc: string };

function useHtmlPreview(htmlSha: string | undefined, threadId: string) {
  const [preview, setPreview] = useState<HtmlPreview>({ status: 'loading' });

  useEffect(() => {
    if (!htmlSha) return;
    let closed = false;
    async function load(sha: string) {
      try {
        const blob = await apiDownloadBlob(sha, threadId);
        if (closed) return;
        const srcDoc = htmlPrefix + (await blob.text());
        if (!closed) setPreview({ status: 'ready', blob, srcDoc });
      } catch {
        if (!closed) setPreview({ status: 'failed' });
      }
    }
    void load(htmlSha);
    return () => { closed = true; };
  }, [htmlSha, threadId]);

  return htmlSha ? preview : null;
}

interface AttachmentFileModalProps {
  name: string;
  size: string;
  threadId: string;
  htmlSha?: string;
  onClose: () => void;
  onDownload: (blob?: Blob) => void;
}

export function AttachmentFileModal({
  name, size, threadId, htmlSha, onClose, onDownload,
}: AttachmentFileModalProps) {
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const preview = useHtmlPreview(htmlSha, threadId);

  return (
    <Modal
      open
      size={preview ? 'lg' : 'sm'}
      className="cb-image-lightbox-modal"
      modalHeading={name}
      modalLabel={size}
      closeButtonLabel={tc('close')}
      onRequestClose={onClose}
      primaryButtonText={t('attachmentDownloadLabel')}
      secondaryButtonText={tc(preview ? 'close' : 'cancel')}
      onRequestSubmit={() => {
        onDownload(preview?.status === 'ready' ? preview.blob : undefined);
        onClose();
      }}
    >
      {!preview && <p>{t('confirmAttachmentDownload')}</p>}
      {preview?.status === 'loading' && <InlineLoading description={t('mediaLoadingLabel')} />}
      {preview?.status === 'failed' && <p role="alert">{t('mediaLoadErrorTitle')}</p>}
      {preview?.status === 'ready' && (
        <iframe
          className="cb-html-preview"
          title={name}
          sandbox="allow-scripts"
          referrerPolicy="no-referrer"
          srcDoc={preview.srcDoc}
        />
      )}
    </Modal>
  );
}
