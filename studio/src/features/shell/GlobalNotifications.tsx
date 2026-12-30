import {
  memo,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type RefObject,
} from 'react';
import { ToastNotification } from '@carbon/react';
import { ChevronDown, ChevronUp, Close } from '@carbon/icons-react';
import { shallowEqual, useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  computeNotificationAnchorPosition,
  type NotificationAnchorPosition,
} from './globalNotificationsModel';
import { useGlobalNotifications } from './useGlobalNotifications';
import './global-notifications.scss';

type ExpandTriggerSource = 'expand-btn' | 'front-card';

export interface GlobalNotificationsProps {
  anchorRef: RefObject<HTMLButtonElement | null>;
}

export const GlobalNotifications = memo(function GlobalNotifications({ anchorRef }: GlobalNotificationsProps) {
  const { viewer, isOfflineBlocked } = useStudioSelector(
    (s) => ({ viewer: s.viewer, isOfflineBlocked: s.isOfflineBlocked }),
    shallowEqual,
  );
  if (!viewer || isOfflineBlocked) return null;
  return <GlobalNotificationsTray key={viewer} viewer={viewer} anchorRef={anchorRef} />;
});

function GlobalNotificationsTray({
  viewer,
  anchorRef,
}: {
  viewer: string;
  anchorRef: RefObject<HTMLButtonElement | null>;
}) {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    items,
    isStacked,
    isExpanded,
    exitingIds,
    clearingAll,
    dismissOne,
    clearAll,
    activateNotification,
    expandStack,
    collapseStack,
  } = useGlobalNotifications(viewer);

  const [anchorPos, setAnchorPos] = useState<NotificationAnchorPosition | null>(null);
  const expandBtnRef = useRef<HTMLButtonElement | null>(null);
  const collapseBtnRef = useRef<HTMLButtonElement | null>(null);
  const frontHitRef = useRef<HTMLButtonElement | null>(null);
  const expandTriggerSourceRef = useRef<ExpandTriggerSource | null>(null);
  const pendingFocusRestoreRef = useRef(false);

  const handleExpandFrom = useCallback(
    (source: ExpandTriggerSource) => {
      expandTriggerSourceRef.current = source;
      expandStack();
    },
    [expandStack],
  );

  const handleCollapseWithFocus = useCallback(() => {
    pendingFocusRestoreRef.current = true;
    collapseStack();
  }, [collapseStack]);

  // Move focus cleanly into the expanded list when opened, and restore focus to the opener when collapsed.
  useLayoutEffect(() => {
    if (isExpanded && expandTriggerSourceRef.current) {
      collapseBtnRef.current?.focus();
    } else if (isStacked && pendingFocusRestoreRef.current) {
      pendingFocusRestoreRef.current = false;
      const target =
        expandTriggerSourceRef.current === 'front-card'
          ? (frontHitRef.current ?? expandBtnRef.current)
          : (expandBtnRef.current ?? frontHitRef.current);
      expandTriggerSourceRef.current = null;
      target?.focus();
    } else if (!isExpanded && !isStacked) {
      pendingFocusRestoreRef.current = false;
      expandTriggerSourceRef.current = null;
    }
  }, [isExpanded, isStacked]);

  // Intercept Escape in capture phase while expanded so underlying Dashboard panes do not collapse first.
  useEffect(() => {
    if (!isExpanded) return undefined;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (event.target instanceof Element && event.target.closest('[aria-modal="true"]')) return;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();
      handleCollapseWithFocus();
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [handleCollapseWithFocus, isExpanded]);

  const visibleCount = items.length;
  useLayoutEffect(() => {
    if (visibleCount === 0) return undefined;
    const updatePosition = () => {
      const anchorEl = anchorRef.current;
      if (!anchorEl) return;
      const rect = anchorEl.getBoundingClientRect();
      if (rect.width <= 0 && rect.height <= 0) return;
      const nextPos = computeNotificationAnchorPosition(rect, window.innerWidth);
      setAnchorPos((prev) =>
        prev && prev.left === nextPos.left && prev.top === nextPos.top && prev.width === nextPos.width
          ? prev
          : nextPos,
      );
    };
    updatePosition();
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(updatePosition);
      if (anchorRef.current) observer.observe(anchorRef.current);
      const parent = anchorRef.current?.parentElement;
      if (parent) {
        observer.observe(parent);
        for (const child of Array.from(parent.children)) {
          if (child !== anchorRef.current) observer.observe(child);
        }
      }
    }
    let cancelled = false;
    void document.fonts?.ready?.then(() => {
      if (!cancelled) updatePosition();
    });
    window.addEventListener('resize', updatePosition);
    return () => {
      cancelled = true;
      observer?.disconnect();
      window.removeEventListener('resize', updatePosition);
    };
  }, [anchorRef, visibleCount]);

  if (visibleCount === 0) return null;

  const trayStyle: CSSProperties | undefined = anchorPos
    ? ({
        left: `${anchorPos.left}px`,
        top: `${anchorPos.top}px`,
        width: `${anchorPos.width}px`,
        '--cb-notif-top': `${anchorPos.top}px`,
      } as CSSProperties)
    : undefined;

  return (
    <aside
      className={`cb-global-notif-tray${isStacked ? ' is-stacked' : ''}${isExpanded ? ' is-expanded' : ''}${clearingAll ? ' is-clearing' : ''}`}
      style={trayStyle}
      aria-label={t('globalNotifRegionAria')}
      data-testid="global-notifications-tray"
      data-stacked={isStacked ? 'true' : 'false'}
      data-expanded={isExpanded ? 'true' : 'false'}
      data-count={visibleCount}
    >
      {isExpanded && (
        <button
          ref={collapseBtnRef}
          type="button"
          className="cb-global-notif-stack-toggle is-collapse"
          aria-expanded
          onClick={handleCollapseWithFocus}
          data-testid="global-notif-collapse-btn"
        >
          <span>{t('globalNotifCollapseStack', { count: visibleCount })}</span>
          <ChevronUp size={14} aria-hidden="true" />
        </button>
      )}

      <div
        className={`cb-global-notif-list${isStacked ? ' is-stacked' : ''}${isExpanded ? ' is-expanded' : ''}`}
        data-testid="global-notifications-list"
        onClick={isStacked ? () => handleExpandFrom('front-card') : undefined}
      >
        {items.map((item, idx) => {
          const stackDepth = isStacked ? Math.min(idx, 4) : 0;
          const isExiting = exitingIds.has(item.id);
          const isInteractiveCard = !isStacked || idx === 0;
          const hitAriaLabel = isStacked
            ? t('globalNotifExpandStack', { count: visibleCount })
            : item.subtitle
              ? `${item.title} — ${item.subtitle}`
              : item.title;

          return (
            <div
              key={item.id}
              className={`cb-global-notif-slot${isExiting ? ' is-exiting' : ''}`}
              data-notification-id={item.id}
              data-notification-kind={item.kind}
              data-stack-depth={isStacked ? String(stackDepth) : undefined}
              aria-hidden={isStacked && idx > 0 ? true : undefined}
            >
              <div className="cb-global-notif-slot-clip">
                <div className="cb-global-notif-card">
                  {isInteractiveCard && (
                    <button
                      ref={idx === 0 ? frontHitRef : undefined}
                      type="button"
                      className="cb-global-notif-card-hit"
                      aria-label={hitAriaLabel}
                      aria-expanded={isStacked ? false : undefined}
                      onClick={(e) => {
                        e.stopPropagation();
                        if (isStacked) handleExpandFrom('front-card');
                        else activateNotification(item);
                      }}
                    />
                  )}
                  <ToastNotification
                    kind={item.carbonKind}
                    lowContrast
                    role="status"
                    hideCloseButton={isStacked}
                    aria-label={t('globalNotifCloseAria')}
                    statusIconDescription={
                      item.carbonKind === 'warning' ? t('globalNotifStatusWarning') : t('globalNotifStatusInfo')
                    }
                    title={item.title}
                    subtitle={item.subtitle}
                    caption={item.caption}
                    onCloseButtonClick={(e) => {
                      e.stopPropagation();
                    }}
                    onClose={() => {
                      dismissOne(item.id);
                      return false;
                    }}
                  />
                </div>
              </div>
            </div>
          );
        })}
      </div>

      {isStacked && (
        <button
          ref={expandBtnRef}
          type="button"
          className="cb-global-notif-stack-toggle is-expand"
          aria-expanded={false}
          onClick={() => handleExpandFrom('expand-btn')}
          data-testid="global-notif-expand-btn"
        >
          <span>{t('globalNotifExpandStack', { count: visibleCount })}</span>
          <ChevronDown size={14} aria-hidden="true" />
        </button>
      )}

      <button
        type="button"
        className="cb-global-notif-clear-bar"
        disabled={clearingAll}
        onClick={clearAll}
        data-testid="global-notif-clear-all"
      >
        <Close size={14} aria-hidden="true" />
        <span>{t('globalNotifClearAll')}</span>
      </button>
    </aside>
  );
}
