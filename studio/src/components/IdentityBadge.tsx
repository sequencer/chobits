import type { JSX, KeyboardEvent, MouseEvent } from 'react';
import { useStudio } from '../api/studioContext';
import { isDeletedSentinelAddress, parseIdentityAddress } from '../api/wakePlan';
import { DELETED_ACCOUNT_LABEL } from '../lib/identityPrettifier';

export interface IdentityBadgeProps {
  address: string;
  alwaysFull?: boolean;
  disablePopover?: boolean;
  asMentionChip?: boolean;
  className?: string;
}

export function IdentityBadge({
  address,
  alwaysFull = false,
  disablePopover = false,
  asMentionChip = false,
  className,
}: IdentityBadgeProps): JSX.Element {
  const { getIdentity, identityPopover, setIdentityPopover } = useStudio();

  const parsed = parseIdentityAddress(address);
  const isDeleted = isDeletedSentinelAddress(address);
  const raw = parsed.canonical;
  const name = parsed.name;
  const site = parsed.site;
  const displayName = isDeleted ? DELETED_ACCOUNT_LABEL : name;

  const identity = isDeleted ? undefined : (getIdentity(raw) ?? getIdentity(address));
  const isAgent = identity?.kind === 'agent';
  const interactive =
    !disablePopover &&
    !isDeleted &&
    !name.startsWith('thread.') &&
    !raw.startsWith('thread.') &&
    !address.startsWith('thread.');
  const isPopoverOpen = interactive && identityPopover?.address === raw;

  const cls = [
    'gl-id',
    alwaysFull ? 'is-full' : undefined,
    asMentionChip ? 'gl-mention-chip' : undefined,
    isAgent ? 'agent' : undefined,
    isPopoverOpen ? 'is-popover-open' : undefined,
    className,
  ]
    .filter(Boolean)
    .join(' ');

  const togglePopover = (target: HTMLElement): void => {
    const rect = target.getBoundingClientRect();
    const isSameAnchor =
      identityPopover?.address === raw &&
      Math.abs(identityPopover.anchorRect.top - rect.top) < 2 &&
      Math.abs(identityPopover.anchorRect.left - rect.left) < 2;
    if (isSameAnchor) {
      setIdentityPopover(null);
      return;
    }
    setIdentityPopover({
      address: raw,
      anchorRect: {
        top: rect.top,
        left: rect.left,
        bottom: rect.bottom,
        right: rect.right,
      },
    });
  };

  const handleClick = (e: MouseEvent<HTMLSpanElement>): void => {
    if (!interactive) return;
    e.preventDefault();
    e.stopPropagation();
    togglePopover(e.currentTarget);
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLSpanElement>): void => {
    if (!interactive) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
      togglePopover(e.currentTarget);
    }
  };

  if (isDeleted) {
    return (
      <span className={`${cls} is-deleted`}>
        <span className="id-name">{DELETED_ACCOUNT_LABEL}</span>
      </span>
    );
  }

  return (
    <span
      className={cls}
      data-identity-addr={interactive ? raw : undefined}
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      onClick={interactive ? handleClick : undefined}
      onKeyDown={interactive ? handleKeyDown : undefined}
    >
      <span className="id-at">@</span>
      <span className="id-name">{displayName}</span>
      {site ? <span className="id-site">@{site}</span> : null}
    </span>
  );
}
