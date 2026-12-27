import { useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { InlineNotification, Modal, Stack } from '@carbon/react';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import type { Thread } from '../../types/models';
import '../../styles/carbon-modal.scss';

interface ThreadActionModalProps {
  heading: string;
  submitLabel: string;
  onSubmit: () => Promise<{ error?: string }>;
  onClose: () => void;
  disabled?: boolean;
  danger?: boolean;
  children: ReactNode;
}

export function ThreadActionModal({ heading, submitLabel, onSubmit, onClose, disabled, danger, children }: ThreadActionModalProps) {
  const { tc } = useI18n();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [launcher] = useState(() => document.activeElement);
  const close = () => {
    onClose();
    queueMicrotask(() => { if (launcher instanceof HTMLElement && launcher.isConnected) launcher.focus(); });
  };

  const submit = async () => {
    if (busy || disabled) return;
    setBusy(true);
    const result = await onSubmit();
    if (!result.error) return close();
    setError(result.error);
    setBusy(false);
  };

  return createPortal(
    <Modal
      open size="sm" danger={danger} modalHeading={heading} closeButtonLabel={tc('close')}
      primaryButtonText={submitLabel} secondaryButtonText={tc('cancel')} primaryButtonDisabled={busy || disabled}
      onRequestClose={() => { if (!busy) close(); }} onRequestSubmit={() => { void submit(); }}
    >
      <Stack gap={5}>
        {children}
        {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
      </Stack>
    </Modal>,
    document.body,
  );
}

export function MoveThreadModal({ thread, projectId, onClose }: {
  thread: Thread;
  projectId: string | null;
  onClose: () => void;
}) {
  const t = useSliceT(THREAD_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const actions = useStudioActions();
  const destination = useStudioSelector((s) => s.getProject(projectId));
  const allowed = useStudioSelector((s) => s.canMoveThreadToProject(thread, projectId));
  return (
    <ThreadActionModal
      heading={t('moveProjectDisclosureTitle')} submitLabel={t('moveProjectConfirmBtn')}
      disabled={!allowed} onClose={onClose} onSubmit={() => actions.moveThreadToProject(thread.id, projectId)}
    >
      <p>{t('moveProjectQuestion', { thread: thread.title, project: destination?.name ?? tp('noProjectOpen') })}</p>
      <p>{t(destination ? 'moveProjectDisclosureBody' : 'moveOutDisclosureBody')}</p>
    </ThreadActionModal>
  );
}
