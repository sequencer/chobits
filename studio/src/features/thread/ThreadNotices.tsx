import { InlineNotification } from '@carbon/react';
import { shallowEqual, useStudioSelector } from '../../api/studioContext';
import { useI18n, useSliceT } from '../../i18n';
import { translateRoleLabel } from '../../i18n/common';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import type { Thread } from '../../types/models';

export function ThreadNotices({ thread }: { thread: Thread }) {
  const { tc } = useI18n();
  const t = useSliceT(THREAD_MESSAGES);
  const { canTalk, roleLabel } = useStudioSelector((s) => s.getThreadAccess(thread), shallowEqual);
  return (
    <>
      {thread.syncStatus === 'stale' && (
        <InlineNotification kind="warning" lowContrast hideCloseButton title={t('remoteSyncStaleBanner')} />
      )}
      {thread.syncStatus === 'syncing' && (
        <InlineNotification kind="info" lowContrast hideCloseButton title={t('remoteSyncSyncingBanner', { site: thread.hostSite })} />
      )}
      {thread.syncStatus === 'revoked' && (
        <InlineNotification kind="error" lowContrast hideCloseButton title={t('remoteSyncRevokedBanner')} />
      )}

      {!canTalk && <InlineNotification kind="info" lowContrast hideCloseButton title={translateRoleLabel(roleLabel, tc)} />}
    </>
  );
}
