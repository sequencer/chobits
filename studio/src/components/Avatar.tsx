import { memo, type JSX, type KeyboardEvent, type MouseEvent } from 'react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import { useOptionalI18n } from '../i18n';
import { getHarnessLogo } from '../lib/harnessLogo';
import { formatMentionHandle } from '../lib/identityPrettifier';
import { getAvatarSvgDataUri } from '../lib/superformulaAvatarCore';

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

export const Avatar = memo(function Avatar({
  address,
  size = 'md',
  className,
  disablePopover = false,
  onClick,
  title,
  alt,
}: AvatarProps): JSX.Element {
  const cleanAddr = address.charCodeAt(0) === 64 ? address.slice(1) : address;
  const isDeleted = isDeletedSentinelAddress(cleanAddr);
  const hasCustomClick = typeof onClick === 'function';
  const canOpenPopover =
    !hasCustomClick &&
    !disablePopover &&
    !isDeleted &&
    !cleanAddr.startsWith('thread.') &&
    !address.startsWith('thread.') &&
    !cleanAddr.startsWith('project:') &&
    !address.startsWith('project:');

  const { resolvedAddress, kind, harness, isPopoverOpen } = useStudioSelector((s) => {
    const identity = isDeleted ? undefined : (s.getIdentity(cleanAddr) ?? s.getIdentity(address));
    return {
      resolvedAddress: identity?.address || cleanAddr || address,
      kind: identity?.kind ?? 'human',
      harness: identity?.kind === 'agent' ? identity.harness : undefined,
      isPopoverOpen: canOpenPopover && s.identityPopover?.address === cleanAddr,
    };
  }, shallowEqual);
  const { setIdentityPopover } = useStudioActions();
  const i18n = useOptionalI18n();

  const px = SIZE_PX[size];
  const src = getHarnessLogo(harness) ?? getAvatarSvgDataUri(resolvedAddress);
  const interactive = hasCustomClick || canOpenPopover;

  const cls = [
    'gl-avatar',
    `gl-avatar-${size}`,
    kind,
    isDeleted ? 'is-deleted' : '',
    interactive ? 'is-interactive' : '',
    isPopoverOpen ? 'is-popover-open' : '',
    className ?? '',
  ]
    .filter(Boolean)
    .join(' ');

  const togglePopover = (target: HTMLElement): void => {
    if (!canOpenPopover) return;
    if (isPopoverOpen) {
      setIdentityPopover(null);
      return;
    }
    const r = target.getBoundingClientRect();
    setIdentityPopover({
      address: cleanAddr,
      anchorRect: {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
      },
    });
  };

  const handleClick = (e: MouseEvent<HTMLImageElement>): void => {
    if (hasCustomClick) {
      onClick(e);
      return;
    }
    if (canOpenPopover) {
      e.stopPropagation();
      togglePopover(e.currentTarget);
    }
  };

  const handleKeyDown = (e: KeyboardEvent<HTMLImageElement>): void => {
    if (!canOpenPopover) return;
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      e.stopPropagation();
      togglePopover(e.currentTarget);
    }
  };

  const visibleLabel =
    cleanAddr.startsWith('project:') || cleanAddr.startsWith('thread.')
      ? cleanAddr
      : formatMentionHandle(cleanAddr);

  return (
    <img
      src={src}
      alt={alt ?? visibleLabel}
      title={title ?? (isDeleted ? (i18n?.tc('deletedAccount') ?? 'Deleted account') : visibleLabel)}
      width={px}
      height={px}
      className={cls}
      draggable={false}
      role={interactive ? 'button' : undefined}
      tabIndex={interactive ? 0 : undefined}
      aria-haspopup={canOpenPopover ? 'dialog' : undefined}
      aria-expanded={canOpenPopover ? isPopoverOpen : undefined}
      onClick={interactive ? handleClick : undefined}
      onKeyDown={canOpenPopover ? handleKeyDown : undefined}
    />
  );
});
