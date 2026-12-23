import type { JSX, KeyboardEvent, MouseEvent } from 'react';
import { useStudio } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { getAvatarDataUri } from '../lib/superformulaAvatar';

export type AvatarSize = 'xs' | 'sm' | 'md' | 'lg' | 'xl' | '2xl';

export interface AvatarProps {
  address: string;
  size?: AvatarSize;
  className?: string;
  disablePopover?: boolean;
  onClick?: (e: MouseEvent<HTMLImageElement>) => void;
  title?: string;
  alt?: string;
}

const SIZE_PX: Record<AvatarSize, number> = {
  xs: 18,
  sm: 24,
  md: 32,
  lg: 36,
  xl: 44,
  '2xl': 80,
};

export function Avatar({
  address,
  size = 'md',
  className,
  disablePopover = false,
  onClick,
  title,
  alt,
}: AvatarProps): JSX.Element {
  const { getIdentity, identityPopover, setIdentityPopover } = useStudio();
  const cleanAddr = address.replace(/^@/, '');
  const isDeleted = isDeletedSentinelAddress(cleanAddr);
  const identity = isDeleted ? undefined : (getIdentity(cleanAddr) ?? getIdentity(address));
  const kindClass = identity?.kind === 'agent' ? 'agent' : 'human';
  const px = SIZE_PX[size];
  const src = getAvatarDataUri(identity?.address || cleanAddr || address);

  const hasCustomClick = typeof onClick === 'function';
  const canOpenPopover =
    !hasCustomClick &&
    !disablePopover &&
    !isDeleted &&
    !cleanAddr.startsWith('thread.') &&
    !address.startsWith('thread.') &&
    !cleanAddr.startsWith('project:') &&
    !address.startsWith('project:');
  const interactive = hasCustomClick || canOpenPopover;
  const isPopoverOpen = canOpenPopover && identityPopover?.address === cleanAddr;

  const cls = [
    'gl-avatar',
    kindClass,
    size,
    interactive ? 'is-clickable' : undefined,
    isPopoverOpen ? 'is-popover-open' : undefined,
    className,
  ]
    .filter(Boolean)
    .join(' ');

  const togglePopover = (target: HTMLElement): void => {
    const rect = target.getBoundingClientRect();
    const isSameAnchor =
      identityPopover?.address === cleanAddr &&
      Math.abs(identityPopover.anchorRect.top - rect.top) < 2 &&
      Math.abs(identityPopover.anchorRect.left - rect.left) < 2;
    if (isSameAnchor) {
      setIdentityPopover(null);
      return;
    }
    setIdentityPopover({
      address: cleanAddr,
      anchorRect: {
        top: rect.top,
        left: rect.left,
        bottom: rect.bottom,
        right: rect.right,
      },
    });
  };

  const handleClick = (e: MouseEvent<HTMLImageElement>): void => {
    if (hasCustomClick) {
      onClick(e);
      return;
    }
    if (!canOpenPopover) return;
    e.preventDefault();
    e.stopPropagation();
    togglePopover(e.currentTarget);
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLImageElement>): void => {
    if (!interactive) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
      if (hasCustomClick) {
        e.currentTarget.click();
        return;
      }
      togglePopover(e.currentTarget);
    }
  };

  const visibleLabel =
    cleanAddr.startsWith('project:') || cleanAddr.startsWith('thread.')
      ? cleanAddr
      : formatMentionHandle(cleanAddr);

  return (
    <img
      className={cls}
      src={src}
      width={px}
      height={px}
      decoding="sync"
      alt={alt ?? visibleLabel}
      title={title ?? alt ?? visibleLabel}
      data-identity-addr={canOpenPopover ? cleanAddr : undefined}
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      onClick={interactive ? handleClick : undefined}
      onKeyDown={interactive ? handleKeyDown : undefined}
    />
  );
}
