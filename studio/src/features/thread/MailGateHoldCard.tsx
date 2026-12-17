import { useEffect, useState, type KeyboardEvent } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import type { AncestorHoldWarningDetails, HoldHashBinding } from '../../api/httpClient';
import { useStudio, type MailGateDecisionOptions } from '../../api/studioContext';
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
  const [submitting, setSubmitting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [pendingConflict, setPendingConflict] = useState<AncestorHoldWarningDetails | null>(null);
  const [pendingDecision, setPendingDecision] = useState<{
    action: 'release' | 'reject';
    grantPolicy?: ResourceSharePolicy;
  } | null>(null);
  const [confirmedAncestors, setConfirmedAncestors] = useState<HoldHashBinding[]>([]);

  const allowedToDecide = canDecide && canDecideMailHold(hold);

  useEffect(() => {
    setConfirmAction(null);
    setGrantPolicy('');
    setSubmitting(false);
    setErrorMessage(null);
    setPendingConflict(null);
    setPendingDecision(null);
    setConfirmedAncestors([]);
  }, [hold.id, hold.status]);

  const submitDecision = async (
    action: 'release' | 'reject',
    chosenPolicy?: ResourceSharePolicy,
    options?: MailGateDecisionOptions,
  ) => {
    setSubmitting(true);
    setErrorMessage(null);
    try {
      const res = await decideMailGateHold(hold.id, action, chosenPolicy, options);
      if (res.ok) {
        setConfirmAction(null);
        setGrantPolicy('');
        setPendingConflict(null);
        setPendingDecision(null);
        setConfirmedAncestors([]);
        return;
      }
      if ('conflict' in res) {
        setPendingDecision({ action, grantPolicy: chosenPolicy });
        setPendingConflict(res.conflict);
        setConfirmAction(null);
        return;
      }
      setErrorMessage(res.error);
    } finally {
      setSubmitting(false);
    }
  };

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
        {errorMessage && (
          <div
            className="gl-gate-error-banner"
            style={{ fontSize: 12, color: 'var(--danger-fg, #b42318)', marginBottom: 6 }}
          >
            {tt('mailGateDecisionFailed', { error: errorMessage })}
          </div>
        )}
        {hold.status === 'pending' ? (
          allowedToDecide ? (
            pendingConflict ? (
              <div
                key={`conflict-${pendingConflict.code}`}
                className="gl-gate-confirm-bar is-release"
                role="group"
                style={{ flexDirection: 'column', alignItems: 'stretch', gap: 6 }}
                onClick={(e) => e.stopPropagation()}
              >
                <strong style={{ fontSize: 12 }}>
                  {pendingConflict.code === 'unapproved_ancestor_holds'
                    ? tt('mailGateAncestorUnapprovedTitle')
                    : tt('mailGateAncestorRejectedTitle')}
                </strong>
                <span style={{ fontSize: 11, color: 'var(--text-muted)' }}>
                  {tt('mailGateAncestorDesc', {
                    count: pendingConflict.ancestor_holds.length,
                  })}
                </span>
                <ul style={{ margin: 0, paddingLeft: 16, fontSize: 11 }}>
                  {pendingConflict.ancestor_holds.map((anc) => (
                    <li key={anc.hold_id}>
                      <strong>{formatVisibleAddress(anc.sender)}</strong> ({anc.reason}):{' '}
                      {prettifyPlainTextMentions(anc.payload_preview, { mode: 'name-only' })}
                    </li>
                  ))}
                </ul>
                <div style={{ display: 'flex', gap: 6, justifyContent: 'flex-end' }}>
                  <button
                    type="button"
                    className="gl-btn gl-btn-sm gl-gate-silent-btn is-cancel"
                    disabled={submitting}
                    onClick={(e) => {
                      e.stopPropagation();
                      setPendingConflict(null);
                      setPendingDecision(null);
                      setConfirmedAncestors([]);
                    }}
                  >
                    {tt('mailGateAncestorCancelBtn')}
                  </button>
                  <button
                    type="button"
                    className="gl-btn gl-btn-sm gl-gate-confirm-btn is-release"
                    disabled={submitting}
                    onClick={(e) => {
                      e.stopPropagation();
                      if (!pendingDecision) return;
                      const mergedMap = new Map<string, HoldHashBinding>(
                        confirmedAncestors.map((b) => [b.hold_id, b]),
                      );
                      if (pendingConflict.code === 'unapproved_ancestor_holds') {
                        for (const anc of pendingConflict.ancestor_holds) {
                          mergedMap.set(anc.hold_id, {
                            hold_id: anc.hold_id,
                            revision: anc.revision,
                            content_hash: anc.content_hash,
                            recipients_hash: anc.recipients_hash,
                            attachments_hash: anc.attachments_hash,
                          });
                        }
                      }
                      const nextBindings = Array.from(mergedMap.values());
                      setConfirmedAncestors(nextBindings);
                      void submitDecision(pendingDecision.action, pendingDecision.grantPolicy, {
                        confirmAncestorApproval: nextBindings.length > 0,
                        confirmedAncestorHolds: nextBindings,
                        confirmRejectedAncestors:
                          pendingConflict.code === 'rejected_ancestor_holds',
                      });
                    }}
                  >
                    {tt('mailGateAncestorConfirmBtn')}
                  </button>
                </div>
              </div>
            ) : activeConfirm === null ? (
              <div key="idle" className="gl-gate-actions-group">
                <button
                  type="button"
                  className="gl-btn gl-btn-sm gl-gate-silent-btn is-reject"
                  disabled={submitting}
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
                  disabled={submitting}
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
                  disabled={submitting}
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
                  disabled={submitting}
                  onClick={(e) => {
                    e.stopPropagation();
                    const action = activeConfirm;
                    const chosenPolicy =
                      action === 'release' && grantPolicy ? grantPolicy : undefined;
                    void submitDecision(action, chosenPolicy);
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
