import {
  createContext,
  useContext,
  type ReactNode,
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type CSSProperties,
  type RefObject,
} from 'react';
import { ToastNotification } from '@carbon/react';
import { ChevronUp, Close, Notification } from '@carbon/icons-react';
import { FastHeaderGlobalAction as HeaderGlobalAction } from '../../components/FastCarbon';
import { useStudioSelector } from '../../api/studioContext';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  computeNotificationAnchorPosition,
  type NotificationAnchorPosition,
} from './globalNotificationsModel';
import { useGlobalNotifications, type GlobalNotificationQueueViewModel } from './useGlobalNotifications';
import './global-notifications.scss';

interface BellState {
  anchorRef: RefObject<HTMLButtonElement | null>;
  count: number;
  urgent: boolean;
  open: boolean;
  toggle: () => void;
}

const BellContext = createContext<BellState | null>(null);

export function NotificationBell() {
  const t = useSliceT(SHELL_MESSAGES);
  const bell = useContext(BellContext);
  if (!bell) return null;
  const { anchorRef, count, urgent, open, toggle } = bell;
  const bellLabel = count > 0 ? t('topbarNotificationsCount', { count }) : t('topbarNotificationsEmpty');
  return (
    <HeaderGlobalAction
      ref={anchorRef}
      className="cb-header-bell"
      aria-label={bellLabel}
      isActive={open}
      aria-expanded={open}
      onClick={toggle}
      tooltipAlignment="center"
      data-testid="topbar-notifications-btn"
    >
      <span className="cb-header-bell-icon-wrap">
        <Notification size={20} aria-hidden="true" />
        {count > 0 && (
          <span
            className={`cb-header-bell-badge${urgent ? ' is-urgent' : ''}`}
            aria-hidden="true"
            data-testid="topbar-notifications-badge"
          >
            {count > 99 ? '99+' : count}
          </span>
        )}
      </span>
    </HeaderGlobalAction>
  );
}

// Keep the tray outside the header's fixed dark theme while sharing its queue with the bell.
export function GlobalNotifications({ viewer, children }: { viewer: string; children: ReactNode }) {
  const blocked = useStudioSelector((s) => s.isOfflineBlocked);
  const anchorRef = useRef<HTMLButtonElement | null>(null);
  const [bellOpen, setBellOpen] = useState(false);
  const queue = useGlobalNotifications(viewer, bellOpen, setBellOpen);
  const enabled = Boolean(viewer) && !blocked;
  const bell = {
    anchorRef,
    count: enabled ? queue.count : 0,
    urgent: queue.urgent,
    open: enabled && bellOpen,
    toggle: () => { if (enabled && queue.count) setBellOpen(!bellOpen); },
  };
  return (
    <BellContext.Provider value={bell}>
      {children}
      {enabled && (
        <GlobalNotificationsTray queue={queue} anchorRef={anchorRef} bellOpen={bellOpen} setBellOpen={setBellOpen} />
      )}
    </BellContext.Provider>
  );
}

function GlobalNotificationsTray({ queue, anchorRef, bellOpen, setBellOpen }: {
  queue: GlobalNotificationQueueViewModel;
  anchorRef: RefObject<HTMLButtonElement | null>;
  bellOpen: boolean;
  setBellOpen: (open: boolean) => void;
}) {
  const t = useSliceT(SHELL_MESSAGES);
  const {
    groups,
    setPaused,
    isStacked,
    isExpanded,
    exitingIds,
    clearingAll,
    dismissOne,
    clearAll,
    activateNotification,
    toggleStack,
  } = queue;

  const [anchorPos, setAnchorPos] = useState<NotificationAnchorPosition | null>(null);
  const focusedKeyRef = useRef<string | null>(null);
  const pendingFocusRef = useRef<string | null>(null);
  const handleToggle = useCallback((key: string) => {
    pendingFocusRef.current = key;
    toggleStack(key);
  }, [toggleStack]);

  // Intercept Escape in capture phase while expanded so underlying Dashboard panes do not collapse first.
  useEffect(() => {
    if (!isExpanded) return undefined;
    const handleKeyDown = (event: KeyboardEvent) => {
      if (event.key !== 'Escape' || event.defaultPrevented) return;
      if (event.target instanceof Element && event.target.closest('[aria-modal="true"]')) return;
      event.preventDefault();
      event.stopPropagation();
      event.stopImmediatePropagation();
      const focused = groups.find((group) => group.key === focusedKeyRef.current && group.expanded);
      const target = focused ?? (!bellOpen && groups.find((group) => group.expanded));
      if (target) {
        handleToggle(target.key);
      } else if (bellOpen) {
        setBellOpen(false);
        anchorRef.current?.focus();
      }
    };
    window.addEventListener('keydown', handleKeyDown, true);
    return () => window.removeEventListener('keydown', handleKeyDown, true);
  }, [anchorRef, bellOpen, groups, isExpanded, setBellOpen, handleToggle]);

  const visibleCount = groups.reduce((count, group) => count + group.items.length, 0);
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
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={(event) => setPaused(event.currentTarget.contains(document.activeElement))}
      onFocus={() => setPaused(true)}
      onBlur={(event) => setPaused(event.currentTarget.matches(':hover'))}
      aria-label={t('globalNotifRegionAria')}
      data-testid="global-notifications-tray"
      data-stacked={isStacked ? 'true' : 'false'}
      data-expanded={isExpanded ? 'true' : 'false'}
      data-count={visibleCount}
    >
      <div
        className="cb-global-notif-list"
        data-testid="global-notifications-list"
      >
        {groups.map((group) => (
          <NotificationGroup
            key={group.key}
            group={group}
            exitingIds={exitingIds}
            dismissOne={dismissOne}
            activateNotification={activateNotification}
            onToggle={handleToggle}
            focusedKeyRef={focusedKeyRef}
            pendingFocusRef={pendingFocusRef}
          />
        ))}
      </div>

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

function NotificationGroup({
  group: { key, items, expanded }, exitingIds, dismissOne, activateNotification, onToggle, focusedKeyRef, pendingFocusRef,
}: Pick<GlobalNotificationQueueViewModel, 'exitingIds' | 'dismissOne' | 'activateNotification'> & {
  group: GlobalNotificationQueueViewModel['groups'][number];
  onToggle: (key: string) => void;
  focusedKeyRef: RefObject<string | null>;
  pendingFocusRef: RefObject<string | null>;
}) {
  const t = useSliceT(SHELL_MESSAGES);
  const stacked = items.length > 1 && !expanded;
  const frontRef = useRef<HTMLButtonElement | null>(null);
  const lessRef = useRef<HTMLButtonElement | null>(null);
  useLayoutEffect(() => {
    if (pendingFocusRef.current !== key) return;
    pendingFocusRef.current = null;
    (expanded ? lessRef : frontRef).current?.focus();
  }, [expanded, key, pendingFocusRef]);

  return (
    <div
      className={`cb-global-notif-group${stacked ? ' cb-global-notif-deck' : ''}`}
      onFocus={() => { focusedKeyRef.current = key; }}
      onBlur={() => { focusedKeyRef.current = null; }}
    >
      {expanded && (
        <button
          type="button"
          ref={lessRef}
          className="cb-global-notif-stack-toggle"
          aria-expanded
          onClick={() => onToggle(key)}
          data-testid="global-notif-less-btn"
        >
          {t('globalNotifCollapseStack')}
          <ChevronUp size={14} aria-hidden="true" />
        </button>
      )}
      {items.map((item, idx) => {
        const stackDepth = Math.min(idx, 4);
        const isExiting = exitingIds.has(item.id);
        const isInteractiveCard = !stacked || idx === 0;
        const hitAriaLabel = stacked
          ? t('globalNotifExpandStack', { count: items.length })
          : item.subtitle
            ? `${item.title} — ${item.subtitle}`
            : item.title;

        return (
          <div
            key={item.id}
            className={`cb-global-notif-slot${isExiting ? ' is-exiting' : ''}`}
            data-notification-id={item.id}
            data-notification-kind={item.kind}
            data-stack-depth={stacked ? String(stackDepth) : undefined}
            aria-hidden={stacked && idx > 0 ? true : undefined}
          >
            <div className="cb-global-notif-slot-clip">
              <div className="cb-global-notif-card">
                {isInteractiveCard && (
                  <button
                    type="button"
                    ref={idx === 0 ? frontRef : undefined}
                    className="cb-global-notif-card-hit"
                    aria-label={hitAriaLabel}
                    aria-expanded={stacked ? false : undefined}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (stacked) onToggle(key);
                      else activateNotification(item);
                    }}
                  />
                )}
                <ToastNotification
                  kind={item.carbonKind}
                  lowContrast
                  role="status"
                  hideCloseButton={stacked}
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
  );
}
