import { useState } from 'react';
import { Popover, PopoverContent, Tag } from '@carbon/react';
import { Branch, WarningAlt } from '@carbon/icons-react';
import type { GitStatus } from '../../files/git';
import { useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';

/** Branch badge + Carbon Popover showing ahead/behind counts, upstream tracking, and commit SHA. */
export function GitBranchPopover({ status }: { status: GitStatus }) {
  const t = useSliceT(PANEL_MESSAGES);
  const [open, setOpen] = useState(false);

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
    <span className="cb-branch-slot">
      <Popover
        open={open}
        onRequestClose={() => setOpen(false)}
        align="bottom-end"
        dropShadow
        border
      >
        <button
          type="button"
          className="cb-branch-trigger"
          aria-expanded={open}
          aria-haspopup="dialog"
          aria-label={said.join(', ')}
          onClick={() => setOpen((prev) => !prev)}
        >
          <Branch size={16} aria-hidden="true" />
          <span className="cb-branch-name">{name}</span>
          {counts && <span className="cb-branch-counts">{counts}</span>}
          {status.too_many && (
            <WarningAlt size={16} className="cb-branch-warning-icon" aria-hidden="true" />
          )}
        </button>
        <PopoverContent>
          <div className="cb-branch-popover-content">
            <p className="cb-branch-popover-title">
              <Branch size={16} aria-hidden="true" />
              <span>{status.branch ?? `${t('gitDetachedPrefix')} ${name}`}</span>
            </p>
            {status.branch && <p className="cb-branch-popover-text">{upstream}</p>}
            <div className="cb-branch-popover-meta">
              {status.commit && (
                <Tag size="sm" type="cool-gray">
                  {t('gitAtCommit', { commit: status.commit.slice(0, 7) })}
                </Tag>
              )}
              {counts && (
                <Tag size="sm" type="gray">
                  {counts}
                </Tag>
              )}
            </div>
            {status.too_many && (
              <p className="cb-branch-popover-warning">
                <WarningAlt size={16} aria-hidden="true" />
                <span>{t('gitTooManyChanges')}</span>
              </p>
            )}
          </div>
        </PopoverContent>
      </Popover>
    </span>
  );
}
