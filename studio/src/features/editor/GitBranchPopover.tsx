import * as Popover from '@radix-ui/react-popover';
import { GitBranch, TriangleAlert } from 'lucide-react';
import type { GitStatus } from '../../files/git';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';

/** Branch badge + Radix Popover showing ahead/behind counts, upstream tracking, and commit hash. */
export function GitBranchPopover({ status }: { status: GitStatus }) {
  const t = useSliceT(PANEL_MESSAGES);
  const name = status.branch ?? status.commit?.slice(0, 7);
  if (!name) return null;

  const ahead = status.ahead ?? 0;
  const behind = status.behind ?? 0;
  const counts = [ahead ? `↑${ahead}` : '', behind ? `↓${behind}` : ''].filter(Boolean).join(' ');

  const upstream = !status.upstream
    ? t('gitNoUpstream')
    : ahead && behind
      ? t('gitAheadBehind', { ahead, behind, upstream: status.upstream })
      : ahead
        ? t('gitAhead', { ahead, upstream: status.upstream })
        : behind
          ? t('gitBehind', { behind, upstream: status.upstream })
          : t('gitUpToDate', { upstream: status.upstream });

  const said = [
    status.branch ? `${t('gitBranchPrefix')} ${name}` : `${t('gitDetachedPrefix')} ${name}`,
    status.branch ? upstream : '',
    status.too_many ? t('gitTooManyChanges') : '',
  ].filter(Boolean);

  return (
    <span className="file-branch-slot">
      <Popover.Root>
        <Popover.Trigger asChild>
          <button type="button" className="file-branch" aria-label={said.join(', ')}>
            <GitBranch size={13} aria-hidden="true" />
            <span className="file-branch-name">{name}</span>
            {counts && <span className="file-branch-counts">{counts}</span>}
            {status.too_many && (
              <TriangleAlert size={13} className="file-branch-warning" aria-hidden="true" />
            )}
          </button>
        </Popover.Trigger>
        <Popover.Portal>
          <Popover.Content
            className="menu-panel branch-details"
            align="end"
            sideOffset={4}
            collisionPadding={10}
          >
            <p className="branch-details-name">
              <GitBranch size={14} aria-hidden="true" />
              <span>
                {status.branch ?? `${t('gitDetachedPrefix')} ${name}`}
              </span>
            </p>
            {status.branch && <p>{upstream}</p>}
            {status.branch && status.commit && (
              <p className="branch-details-muted">
                {t('gitAtCommit', { commit: status.commit.slice(0, 7) })}
              </p>
            )}
            {status.too_many && (
              <p className="branch-details-warning">
                <TriangleAlert size={13} aria-hidden="true" />
                <span>{t('gitTooManyChanges')}</span>
              </p>
            )}
          </Popover.Content>
        </Popover.Portal>
      </Popover.Root>
    </span>
  );
}
