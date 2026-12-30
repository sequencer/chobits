import { memo, useMemo } from 'react';
import { createPortal } from 'react-dom';
import { Modal, Tag, Theme } from '@carbon/react';
import { useStudioSelector } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useSliceT } from '../../i18n/index';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatLocalDateTime } from '../../lib/localTime';
import { MarkdownBody, extractSiteFromAddress } from '../../lib/markdownRenderer';
import type { Attachment, ThreadPostItem } from '../../types/models';
import { PostAttachments, type PostAttachmentsError } from './PostAttachments';

export interface PostEditHistoryModalProps {
  threadId: string;
  post: ThreadPostItem | null;
  localSite: string;
  onClose: () => void;
  onOpenFile: (path: string) => void;
  onError: (err: PostAttachmentsError) => void;
}

interface VersionEntry {
  key: string;
  editSeq: number;
  actor: string;
  createdAt: string;
  body: string;
  mentions: string[];
  attachments: Attachment[];
  silent?: boolean;
  isCurrent: boolean;
}

export const PostEditHistoryModal = memo(function PostEditHistoryModal({
  threadId,
  post,
  localSite,
  onClose,
  onOpenFile,
  onError,
}: PostEditHistoryModalProps) {
  const t = useSliceT(THREAD_MESSAGES);
  const theme = useStudioSelector((s) => s.theme);

  const versions = useMemo<VersionEntry[]>(() => {
    if (!post) return [];
    const edits = post.edits ?? [];
    const list: VersionEntry[] = [];
    for (let i = edits.length - 1; i >= 0; i -= 1) {
      const e = edits[i]!;
      list.push({
        key: `edit-${e.editSeq}`,
        editSeq: e.editSeq,
        actor: e.editor || post.author,
        createdAt: e.createdAt,
        body: e.body,
        mentions: e.mentions,
        attachments: e.attachments,
        silent: e.silent,
        isCurrent: i === edits.length - 1,
      });
    }
    list.push({
      key: 'original',
      editSeq: 0,
      actor: post.author,
      createdAt: post.createdAt,
      body: post.originalBody ?? post.body,
      mentions: post.mentions,
      attachments: post.originalAttachments ?? post.attachments,
      isCurrent: edits.length === 0,
    });
    return list;
  }, [post]);

  if (!post) return null;

  const modalNode = (
    <Theme theme={theme === 'dark' ? 'g90' : 'white'}>
      <Modal
        open
        passiveModal
        size="lg"
        modalHeading={t('editHistoryTitle', { seq: post.seq })}
        onRequestClose={onClose}
        className="cb-post-edit-history-modal"
      >
        <div className="cb-post-edit-history-list" data-testid={`post-edit-history-${post.seq}`}>
          {versions.map((ver) => (
            <section
              key={ver.key}
              className={`cb-post-edit-history-entry${ver.isCurrent ? ' is-current' : ''}`}
              data-edit-seq={ver.editSeq}
            >
              <header className="cb-post-edit-history-head">
                <div className="cb-post-edit-history-meta">
                  <Tag size="sm" type={ver.isCurrent ? 'blue' : 'cool-gray'}>
                    {ver.editSeq === 0 ? t('editVersionOriginal') : t('editVersionLabel', { n: ver.editSeq })}
                  </Tag>
                  {ver.isCurrent && (
                    <Tag size="sm" type="teal">{t('editVersionCurrent')}</Tag>
                  )}
                  {ver.silent && (
                    <Tag size="sm" type="gray">{t('editVersionSilent')}</Tag>
                  )}
                  <IdentityBadge address={ver.actor} localSite={localSite} />
                </div>
                <span className="cb-post-edit-history-time mono">
                  {formatLocalDateTime(ver.createdAt)}
                </span>
              </header>
              <div className="cb-post-edit-history-body">
                <MarkdownBody
                  text={ver.body}
                  mentions={ver.mentions}
                  attachments={ver.attachments}
                  authorSite={extractSiteFromAddress(ver.actor)}
                  localSite={localSite}
                  onOpenFile={onOpenFile}
                />
              </div>
              {ver.attachments.length > 0 && (
                <PostAttachments attachments={ver.attachments} threadId={threadId} onError={onError} />
              )}
            </section>
          ))}
        </div>
      </Modal>
    </Theme>
  );

  return typeof document !== 'undefined' ? createPortal(modalNode, document.body) : modalNode;
});
