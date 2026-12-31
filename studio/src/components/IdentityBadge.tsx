import { isDeletedSentinelAddress, parseIdentityAddress } from '../lib/identity';
import { memo, type JSX, type KeyboardEvent, type MouseEvent } from 'react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { DELETED_ACCOUNT_LABEL } from '../lib/identityPrettifier';

export interface IdentityBadgeProps {
  address: string;
  alwaysFull?: boolean;
  disablePopover?: boolean;
  asMentionChip?: boolean;
  localSite?: string | null;
  hideAt?: boolean;
  className?: string;
}

export const IdentityBadge = memo(function IdentityBadge({
  address,
  alwaysFull = false,
  disablePopover = false,
  asMentionChip = false,
  localSite,
  hideAt = false,
  className,
}: IdentityBadgeProps): JSX.Element {
  const parsed = parseIdentityAddress(address);
  const isDeleted = isDeletedSentinelAddress(address);
  const raw = parsed.canonical;
  const name = parsed.name;
  const site = !alwaysFull && localSite && parsed.site.toLowerCase() === localSite.toLowerCase() ? '' : parsed.site;
  const displayName = isDeleted ? DELETED_ACCOUNT_LABEL : name;

  const interactive =
    !disablePopover &&
    !isDeleted &&
    !name.startsWith('thread.') &&
    !raw.startsWith('thread.') &&
    !address.startsWith('thread.');

  const { isAgent, isPopoverOpen, popoverRect } = useStudioSelector((s) => {
    const identity = isDeleted ? undefined : (s.getIdentity(raw) ?? s.getIdentity(address));
    const pop = interactive && s.identityPopover?.address === raw ? s.identityPopover : null;
    return {
      isAgent: identity?.kind === 'agent',
      isPopoverOpen: Boolean(pop),
      popoverRect: pop?.anchorRect ?? null,
    };
  }, shallowEqual);
  const { setIdentityPopover } = useStudioActions();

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
    if (
      popoverRect &&
      Math.abs(popoverRect.top - rect.top) < 2 &&
      Math.abs(popoverRect.left - rect.left) < 2
    ) {
      setIdentityPopover(null);
      return;
    }
    setIdentityPopover({
      address: raw,
      anchorRect: { top: rect.top, left: rect.left, bottom: rect.bottom, right: rect.right },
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
      data-identity-trigger={interactive ? '' : undefined}
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      onClick={interactive ? handleClick : undefined}
      onKeyDown={interactive ? handleKeyDown : undefined}
    >
      {!hideAt && <span className="id-at">@</span>}
      <span className="id-name">{displayName}</span>
      {site ? <span className="id-site">@{site}</span> : null}
    </span>
  );
});
