import { memo } from 'react';
import { ProgressBar } from '@carbon/react';
import type { UploadProgress } from '../api/httpClient';
import { formatSize } from '../files/paths';
import { useSliceT } from '../i18n';
import { THREAD_MESSAGES } from '../i18n/threadMessages';
import './upload-progress.scss';

export interface UploadBatchProgress {
  fileName: string;
  fileIndex: number;
  totalFiles: number;
  phase: UploadProgress['phase'];
  loadedBytes: number;
  totalBytes: number;
  percent: number;
}

export function buildBatchProgress(params: {
  fileName: string;
  fileIndex: number;
  totalFiles: number;
  completedBytes: number;
  totalBatchBytes: number;
  fileProgress: UploadProgress;
}): UploadBatchProgress {
  const { fileName, fileIndex, totalFiles, completedBytes, totalBatchBytes, fileProgress } = params;
  const totalBytes = Math.max(totalBatchBytes, completedBytes + fileProgress.total);
  const loadedBytes = Math.min(totalBytes, completedBytes + fileProgress.loaded);
  const percent = totalBytes > 0
    ? Math.min(100, Math.round((loadedBytes / totalBytes) * 100))
    : (fileProgress.phase === 'uploading' ? 100 : 0);
  return {
    fileName,
    fileIndex,
    totalFiles,
    phase: fileProgress.phase,
    loadedBytes,
    totalBytes,
    percent,
  };
}

export interface UploadProgressBarProps {
  progress: UploadBatchProgress;
  variant?: 'default' | 'compact' | 'inline';
  testId?: string;
}

export const UploadProgressBar = memo(function UploadProgressBar({
  progress,
  variant = 'default',
  testId,
}: UploadProgressBarProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const label = progress.totalFiles > 1
    ? t('uploadProgressBatch', {
      current: progress.fileIndex,
      total: progress.totalFiles,
      name: progress.fileName,
    })
    : t('uploadProgressSingle', { name: progress.fileName });

  const indeterminate = progress.phase === 'hashing' && progress.loadedBytes === 0;
  const helperText = indeterminate
    ? (progress.totalBytes > 0
      ? t('uploadProgressHashingSize', { size: formatSize(progress.totalBytes) })
      : t('uploadProgressHashing'))
    : (progress.totalBytes > 0
      ? t('uploadProgressBytes', {
        percent: progress.percent,
        loaded: formatSize(progress.loadedBytes),
        total: formatSize(progress.totalBytes),
      })
      : `${progress.percent}%`);

  const variantClass = variant === 'default' ? '' : ` cb-upload-progress--${variant}`;

  return (
    <div
      className={`cb-upload-progress${variantClass}`}
      data-testid={testId}
      title={label}
    >
      <ProgressBar
        size="small"
        status="active"
        label={label}
        helperText={helperText}
        max={100}
        value={indeterminate ? undefined : progress.percent}
      />
    </div>
  );
});
