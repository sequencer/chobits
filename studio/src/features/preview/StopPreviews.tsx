import { InlineNotification, Modal } from '@carbon/react';
import { useState } from 'react';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { useI18n, useSliceT } from '../../i18n';
import { PREVIEW_MESSAGES } from '../../i18n/previewMessages';
import { useSessions, type PreviewSessions, type Session } from './PreviewSessions';

export function StopPreviews({ sessions, targets, cancel, onStopped }: {
  sessions: PreviewSessions; targets: readonly Session[]; cancel: () => void; onStopped?: () => void;
}) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PREVIEW_MESSAGES);
  const { items, pending } = useSessions(sessions);
  const [error, setError] = useState('');
  const [saving, setSaving] = useState(false);
  const remaining = targets.filter((s) => items.includes(s));
  async function submit() {
    if (pending || saving) return;
    setSaving(true);
    try {
      await sessions.close(remaining, t('busy'));
      cancel();
      onStopped?.();
    } catch (e) {
      setError(formatServiceErrorMessage(e, locale));
      setSaving(false);
    }
  }
  return <Modal open danger modalHeading={onStopped ? t('closeAll') : t('stop')}
    onRequestClose={() => { if (!saving) cancel(); }} onRequestSubmit={() => void submit()}
    primaryButtonDisabled={Boolean(pending) || saving} primaryButtonText={t('stop')} secondaryButtonText={tc('cancel')}>
    {remaining.map((item) => <p key={item.id}>{item.label} / {item.name}</p>)}
    <p>{t('disconnect')}</p>
    {pending && !saving && <p>{t('busy')}</p>}
    {error && <InlineNotification lowContrast kind="error" title={t('error')} subtitle={error} hideCloseButton />}
  </Modal>;
}
