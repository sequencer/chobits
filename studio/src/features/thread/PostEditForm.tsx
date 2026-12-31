import {
  memo, useCallback, useEffect, useMemo, useRef, useState,
  type ClipboardEvent, type DragEvent, type KeyboardEvent,
} from 'react';
import { Button, Checkbox, InlineLoading, InlineNotification } from '@carbon/react';
import { Attachment as AttachmentIcon, Checkmark, Close } from '@carbon/icons-react';
import { apiUploadBlob } from '../../api/httpClient';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { MentionCompletionMenu, useMentionCompletionWizard } from '../../components/MentionCompletionWizard';
import { buildBatchProgress, UploadProgressBar, type UploadBatchProgress } from '../../components/UploadProgressBar';
import { useI18n, useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { canonicalizeMentionsForWire, prettifyComposerText } from '../../lib/identityPrettifier';
import { rememberStagedMediaBlob } from '../../lib/mediaPreview';
import type { Attachment, Thread, ThreadPostItem } from '../../types/models';
import { ComposerAttachments } from './ComposerAttachments';

export interface PostEditFormProps {
  thread: Thread;
  post: ThreadPostItem;
  onClose: () => void;
}

function attachmentsMatch(a: readonly Attachment[], b: readonly Attachment[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i]!;
    const y = b[i]!;
    if ((x.sha256 ?? '') !== (y.sha256 ?? '') || x.name !== y.name || x.uri !== y.uri) return false;
  }
  return true;
}

export const PostEditForm = memo(function PostEditForm({
  thread,
  post,
  onClose,
}: PostEditFormProps) {
  const actions = useStudioActions();
  const { locale, tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const { identities } = useStudioSelector(
    (s) => ({ identities: s.identities }),
    shallowEqual,
  );

  const initialPrettyBody = useMemo(() => prettifyComposerText(post.body), [post.body]);
  const [text, setText] = useState(initialPrettyBody);
  const [attachments, setAttachments] = useState<Attachment[]>(() => [...post.attachments]);
  const [silent, setSilent] = useState(post.silent ?? false);
  const [saving, setSaving] = useState(false);
  const [uploading, setUploading] = useState(false);
  const [uploadProgress, setUploadProgress] = useState<UploadBatchProgress | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [dragActive, setDragActive] = useState(false);

  const textareaRef = useRef<HTMLTextAreaElement | null>(null);
  const editorWrapRef = useRef<HTMLDivElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const savingRef = useRef(false);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.focus();
    const len = el.value.length;
    el.setSelectionRange(len, len);
  }, []);

  const mentionWizard = useMentionCompletionWizard({
    text,
    onChangeText: setText,
    textareaRef,
    anchorContainerRef: editorWrapRef,
    placement: 'below-caret',
    originThread: thread,
    allowCreateAgent: false,
    active: true,
  });

  const canonicalCurrent = useMemo(
    () => canonicalizeMentionsForWire(text, identities),
    [identities, text],
  );
  const attachmentsChanged = useMemo(
    () => !attachmentsMatch(attachments, post.attachments),
    [attachments, post.attachments],
  );
  const removedAnyOriginalAttachment = useMemo(() => {
    if (post.attachments.length === 0) return false;
    const currentKeys = new Set(attachments.map((a) => a.sha256 || a.uri));
    return post.attachments.some((a) => !currentKeys.has(a.sha256 || a.uri));
  }, [attachments, post.attachments]);

  const hasChanges = canonicalCurrent !== post.body || attachmentsChanged;
  const isEmpty = text.trim().length === 0 && attachments.length === 0;
  const canSave = hasChanges && !isEmpty && !saving && !uploading;

  const handleAttachFiles = useCallback(async (files: readonly File[] | FileList | null) => {
    const list = files ? Array.from(files) : [];
    if (uploading || list.length === 0) return;
    setError(null);
    setUploading(true);
    const totalBatchBytes = list.reduce((sum, file) => sum + file.size, 0);
    let completedBytes = 0;
    try {
      const added: Attachment[] = [];
      for (let i = 0; i < list.length; i += 1) {
        const file = list[i]!;
        const fileName = file.name || 'upload.bin';
        const baseCompleted = completedBytes;
        setUploadProgress(buildBatchProgress({
          fileName,
          fileIndex: i + 1,
          totalFiles: list.length,
          completedBytes: baseCompleted,
          totalBatchBytes,
          fileProgress: { phase: 'hashing', loaded: 0, total: file.size, percent: 0 },
        }));
        const uploaded = await apiUploadBlob(file, thread.id, {
          onProgress: (fileProgress) => {
            setUploadProgress(buildBatchProgress({
              fileName,
              fileIndex: i + 1,
              totalFiles: list.length,
              completedBytes: baseCompleted,
              totalBatchBytes,
              fileProgress,
            }));
          },
        });
        if (uploaded.sha256) rememberStagedMediaBlob(uploaded.sha256, file);
        added.push(uploaded);
        completedBytes += file.size;
      }
      if (added.length > 0) {
        setAttachments((prev) => {
          const seen = new Set(prev.map((a) => a.sha256 || a.uri));
          return [...prev, ...added.filter((a) => !seen.has(a.sha256 || a.uri))];
        });
      }
    } catch (err) {
      setError(t('uploadFileError', { error: formatServiceErrorMessage(err, locale) }));
    } finally {
      setUploading(false);
      setUploadProgress(null);
    }
  }, [locale, t, thread.id, uploading]);

  const handleSave = useCallback(async () => {
    if (!canSave || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    setError(null);
    try {
      const res = await actions.editPost(thread.id, post.seq, {
        body: text,
        ...(attachmentsChanged ? { attachments } : {}),
        silent,
        skippedTargets: post.skippedTargets,
        expectedEditSeq: post.editSeq ?? 0,
      });
      if (!res.ok) {
        setError(res.conflict ? t('editConflictError') : (res.error ?? tc('errorTitle')));
        return;
      }
      onClose();
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  }, [actions, attachments, attachmentsChanged, canSave, onClose, post.editSeq, post.seq, post.skippedTargets, silent, t, tc, text, thread.id]);

  const handleKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (mentionWizard.handleTextareaKeyDown(e)) return;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      onClose();
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key === 'Enter') {
      e.preventDefault();
      void handleSave();
    }
  };

  const handlePaste = (e: ClipboardEvent<HTMLTextAreaElement>) => {
    const files = Array.from(e.clipboardData?.files ?? []);
    if (files.length > 0) {
      e.preventDefault();
      void handleAttachFiles(files);
    }
  };

  const handleDrop = (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setDragActive(false);
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length > 0) void handleAttachFiles(files);
  };

  return (
    <div
      ref={editorWrapRef}
      className={`cb-post-edit-box${dragActive ? ' is-drag-active' : ''}`}
      data-testid={`post-edit-form-${post.seq}`}
      onDragOver={(e) => { e.preventDefault(); setDragActive(true); }}
      onDragLeave={() => setDragActive(false)}
      onDrop={handleDrop}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <div className="cb-post-edit-header">
        <span className="cb-post-edit-title">{t('editingPostHeading', { seq: post.seq })}</span>
        <span className="cb-post-edit-hint">{t('editSteerHint')}</span>
      </div>

      <div className="cb-post-edit-textarea-wrap">
        <textarea
          ref={textareaRef}
          className="cb-post-edit-textarea"
          data-testid={`post-edit-textarea-${post.seq}`}
          rows={Math.min(14, Math.max(3, text.split('\n').length + 1))}
          value={text}
          disabled={saving}
          onChange={(e) => {
            const val = e.target.value;
            const cursor = e.target.selectionStart ?? val.length;
            setText(val);
            mentionWizard.interceptTextareaChange(val, cursor);
          }}
          onKeyDown={handleKeyDown}
          onPaste={handlePaste}
        />
        <MentionCompletionMenu {...mentionWizard.menuProps} testIdPrefix={`edit-post-${post.seq}`} />
      </div>

      {attachments.length > 0 && (
        <ComposerAttachments
          attachments={attachments}
          draftText={text}
          threadId={thread.id}
          tagLabel="name"
          testId={`post-edit-attachments-${post.seq}`}
          onRemoveAttachment={(uri) => {
            setAttachments((prev) => prev.filter((a) => a.uri !== uri));
          }}
          onError={(err) => setError(err.message)}
        />
      )}

      {removedAnyOriginalAttachment && (
        <p className="cb-post-edit-note">{t('editRemoveAttachmentHint')}</p>
      )}

      {uploadProgress && (
        <UploadProgressBar
          progress={uploadProgress}
          variant="inline"
          testId={`post-edit-upload-progress-${post.seq}`}
        />
      )}

      {error && (
        <InlineNotification
          kind="error"
          lowContrast
          hideCloseButton={false}
          onCloseButtonClick={() => setError(null)}
          title={tc('errorTitle')}
          subtitle={error}
        />
      )}

      <div className="cb-post-edit-footer">
        <div className="cb-post-edit-controls">
          <input
            ref={fileInputRef}
            type="file"
            multiple
            hidden
            onChange={(e) => {
              void handleAttachFiles(e.target.files);
              e.target.value = '';
            }}
          />
          <Button
            kind="ghost"
            size="sm"
            renderIcon={AttachmentIcon}
            disabled={uploading || saving}
            onClick={() => fileInputRef.current?.click()}
          >
            {uploading ? t('uploadingFile') : t('btnAttachFile')}
          </Button>
          <Checkbox
            id={`post-edit-silent-${post.seq}`}
            labelText={t('editSilentLabel')}
            checked={silent}
            disabled={saving}
            onChange={(_e, { checked }) => setSilent(checked)}
          />
        </div>

        <div className="cb-post-edit-actions">
          {saving && <InlineLoading status="active" />}
          <Button
            kind="secondary"
            size="sm"
            renderIcon={Close}
            disabled={saving}
            data-testid={`post-edit-cancel-${post.seq}`}
            onClick={onClose}
          >
            {t('cancelEdit')}
          </Button>
          <Button
            kind="primary"
            size="sm"
            renderIcon={Checkmark}
            disabled={!canSave}
            data-testid={`post-edit-save-${post.seq}`}
            onClick={() => void handleSave()}
          >
            {t('saveEdit')}
          </Button>
        </div>
      </div>
    </div>
  );
});
