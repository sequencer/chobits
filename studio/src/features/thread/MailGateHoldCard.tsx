import { useEffect, useState, type KeyboardEvent } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { formatMentionHandle, formatVisibleAddress, prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { MailGateHold, ResourceSharePolicy, Thread } from '../../types/models';

export interface MailGateHoldCardProps {
  hold: MailGateHold;
  canDecide: boolean;
  variant?: 'dashboard' | 'thread';
  thread?: Thread;
}

export function MailGateHoldCard({
  hold,
  canDecide,
  variant = 'thread',
  thread,
}: MailGateHoldCardProps) {
  const { openThread, openAttachmentInEditor, decideMailGateHold, canDecideMailHold } =
    useStudio();
  const { tc } = useI18n();
  const ts = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const [expanded, setExpanded] = useState(false);
  const [confirmAction, setConfirmAction] = useState<'release' | 'reject' | null>(null);
  const [grantPolicy, setGrantPolicy] = useState<'' | ResourceSharePolicy>('');

  const allowedToDecide = canDecide && canDecideMailHold(hold);

  useEffect(() => {
    setConfirmAction(null);
    setGrantPolicy('');
  }, [hold.id, hold.status]);

  useEffect(() => {
    if (confirmAction === null) return;
    const handleKeyDown = (event: globalThis.KeyboardEvent) => {
      if (event.key === 'Escape') {
        setConfirmAction(null);
      }
    };
    document.addEventListener('keydown', handleKeyDown);
    return () => {
      document.removeEventListener('keydown', handleKeyDown);
    };
  }, [confirmAction]);

  const requestSummary = prettifyPlainTextMentions(hold.payloadPreview.trim() || hold.reason, {
    mode: 'name-only',
  });
  const isDashboard = variant === 'dashboard' && Boolean(thread);
  const isDecided = hold.status !== 'pending';
  const isCollapsed = isDecided && !expanded;
  const activeConfirm = hold.status === 'pending' ? confirmAction : null;

  const statusLabel =
    hold.status === 'released'
      ? tt('mailGateStatusReleased')
      : hold.status === 'rejected'
        ? tt('mailGateStatusRejected')
        : hold.status === 'invalidated'
          ? tt('mailGateStatusInvalidated')
          : null;

  const decidedByLabel = hold.decidedBy ? formatVisibleAddress(hold.decidedBy) : null;
  const decidedAtLabel = hold.decidedAt ? formatLocalDateTime(hold.decidedAt) : null;
  const createdAtLabel = formatLocalDateTime(hold.createdAt);
  const auditTitle =
    decidedByLabel && decidedAtLabel && statusLabel
      ? `${statusLabel} · ${decidedByLabel} · ${decidedAtLabel}`
      : (statusLabel ?? undefined);

  const handleMainClick = () => {
    if (isDashboard) {
      openThread(hold.threadId, hold.triggeredBySeq);
      return;
    }
    if (isDecided) {
      setExpanded((prev) => !prev);
    }
  };

  const handleMainKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (!isDashboard && !isDecided) return;
    if (event.key === 'Enter' || event.key === ' ') {
      event.preventDefault();
      handleMainClick();
    }
  };

  const content = (
    <div className="gl-dash-row-content">
      <div className="gl-gate-silent-title">
        <IdentityBadge address={hold.sender} alwaysFull />
        <span className="gl-gate-silent-verb">{ts('inboxGateWantsToAccess')}</span>
        <IdentityBadge address={hold.recipient} alwaysFull />
      </div>

      {!isCollapsed && (
        <>
          <div className="gl-gate-silent-what" title={requestSummary}>
            {requestSummary}
          </div>

          <div className="gl-gate-silent-meta">
            <time
              className="gl-gate-silent-time mono"
              title={ts('inboxGateSentAt', { time: createdAtLabel })}
            >
              {createdAtLabel}
            </time>

            {isDashboard && thread && (
              <span className="gl-gate-silent-thread">
                <span className="mono">#{thread.iid}</span> {thread.title}
              </span>
            )}

            {variant === 'thread' &&
              hold.attachmentPaths.length > 0 &&
              hold.attachmentPaths.map((path) => (
                <button
                  key={path}
                  type="button"
                  className="gl-gate-silent-att-link mono"
                  onClick={(e) => {
                    e.stopPropagation();
                    openAttachmentInEditor(hold.threadId, path);
                  }}
                >
                  {path}
                </button>
              ))}
          </div>
        </>
      )}
    </div>
  );

  const isMainInteractive = Boolean(isDashboard && thread) || isDecided;

  return (
    <div
      className={`gl-dash-row gl-gate-silent-row status-${hold.status}${
        variant === 'thread' ? ' in-thread' : ''
      }${isCollapsed ? ' is-collapsed' : ''}${
        activeConfirm ? ` is-confirming confirm-${activeConfirm}` : ''
      }`}
      data-mail-hold-id={hold.id}
    >
      {isMainInteractive ? (
        <div
          className="gl-dash-row-main clickable"
          role="button"
          tabIndex={0}
          aria-expanded={!isDashboard && isDecided ? expanded : undefined}
          title={
            isDashboard && thread
              ? ts('inboxGateOpenThreadTitle', {
                  iid: thread.iid,
                  seq: hold.triggeredBySeq,
                })
              : auditTitle
          }
          onClick={handleMainClick}
          onKeyDown={handleMainKeyDown}
        >
          {content}
        </div>
      ) : (
        <div className="gl-dash-row-main">{content}</div>
      )}

      <div className="gl-dash-actions">
        {hold.status === 'pending' ? (
          allowedToDecide ? (
            activeConfirm === null ? (
              <div key="idle" className="gl-gate-actions-group">
                <button
                  type="button"
                  className="gl-btn gl-btn-sm gl-gate-silent-btn is-reject"
                  onClick={(e) => {
                    e.stopPropagation();
                    setConfirmAction('reject');
                  }}
                >
                  {ts('inboxGateRejectBtn')}
                </button>
                <button
                  type="button"
                  className="gl-btn gl-btn-sm gl-gate-silent-btn is-approve"
                  onClick={(e) => {
                    e.stopPropagation();
                    setConfirmAction('release');
                  }}
                >
                  {ts('inboxGateApproveBtn')}
                </button>
              </div>
            ) : (
              <div
                key={activeConfirm}
                className={`gl-gate-confirm-bar is-${activeConfirm}`}
                role="group"
                aria-label={
                  activeConfirm === 'release'
                    ? ts('inboxGateConfirmApprovePrompt')
                    : ts('inboxGateConfirmRejectPrompt')
                }
              >
                <span className="gl-gate-confirm-text">
                  {activeConfirm === 'release'
                    ? ts('inboxGateConfirmApprovePrompt')
                    : ts('inboxGateConfirmRejectPrompt')}
                </span>
                {activeConfirm === 'release' && (
                  <select
                    className="gl-gate-policy-select"
                    aria-label={ts('inboxGateApprovePolicyAria')}
                    value={grantPolicy}
                    onClick={(e) => e.stopPropagation()}
                    onChange={(e) =>
                      setGrantPolicy(e.target.value as '' | ResourceSharePolicy)
                    }
                  >
                    <option value="">{ts('inboxGateApproveOnce')}</option>
                    <option value="1d">{ts('settingsResPolicy1d')}</option>
                    <option value="1w">{ts('settingsResPolicy1w')}</option>
                    <option value="1m">{ts('settingsResPolicy1m')}</option>
                    <option value="3m">{ts('settingsResPolicy3m')}</option>
                    <option value="1y">{ts('settingsResPolicy1y')}</option>
                    <option value="permanent">{ts('settingsResPolicyPermanent')}</option>
                  </select>
                )}
                <button
                  type="button"
                  className="gl-btn gl-btn-sm gl-gate-silent-btn is-cancel"
                  onClick={(e) => {
                    e.stopPropagation();
                    setConfirmAction(null);
                  }}
                >
                  {ts('inboxGateCancelBtn')}
                </button>
                <button
                  type="button"
                  className={`gl-btn gl-btn-sm gl-gate-confirm-btn is-${activeConfirm}`}
                  onClick={(e) => {
                    e.stopPropagation();
                    const action = activeConfirm;
                    const chosenPolicy =
                      action === 'release' && grantPolicy ? grantPolicy : undefined;
                    setConfirmAction(null);
                    setGrantPolicy('');
                    decideMailGateHold(hold.id, action, chosenPolicy);
                  }}
                >
                  {activeConfirm === 'release'
                    ? ts('inboxGateConfirmApproveBtn')
                    : ts('inboxGateConfirmRejectBtn')}
                </button>
              </div>
            )
          ) : (
            <span
              className="gl-gate-silent-readonly"
              title={
                hold.approvers && hold.approvers.length > 0
                  ? `${ts('inboxGateApproversLabel')} ${hold.approvers
                      .map((a) => formatMentionHandle(a))
                      .join(', ')}`
                  : undefined
              }
            >
              {hold.approvers && hold.approvers.length > 0
                ? ts('inboxGateWaitingOwner')
                : tc('permRead')}
            </span>
          )
        ) : (
          statusLabel && (
            <button
              type="button"
              className="gl-gate-silent-toggle"
              aria-expanded={expanded}
              title={auditTitle}
              onClick={() => setExpanded((prev) => !prev)}
            >
              <span>
                {isCollapsed
                  ? statusLabel
                  : `${statusLabel}${
                      decidedByLabel && decidedAtLabel
                        ? ` · ${decidedByLabel} · ${decidedAtLabel}`
                        : ''
                    }`}
              </span>
              {isCollapsed ? (
                <ChevronRight size={13} aria-hidden="true" />
              ) : (
                <ChevronDown size={13} aria-hidden="true" />
              )}
            </button>
          )
        )}
      </div>
    </div>
  );
}
