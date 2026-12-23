import { useEffect, useState, type KeyboardEvent } from 'react';
import {
  Button,
  InlineNotification,
  Layer,
  Select,
  SelectItem,
  Tag,
  Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { ChevronDown, ChevronRight, Document } from '@carbon/icons-react';
import type { AncestorHoldWarningDetails, HoldHashBinding } from '../../api/httpClient';
import { useStudio, type MailGateDecisionOptions } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle,
  formatVisibleAddress,
  formatVisibleName,
  prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { MailGateHold, ResourceSharePolicy, Thread } from '../../types/models';
import './thread.scss';

export interface MailGateHoldCardProps {
  hold: MailGateHold;
  canDecide: boolean;
  variant?: 'dashboard' | 'thread';
  thread?: Thread;
}

function holdIndicatorKind(
  status: MailGateHold['status'],
): 'pending' | 'succeeded' | 'failed' | 'unknown' {
  switch (status) {
    case 'pending':
      return 'pending';
    case 'released':
      return 'succeeded';
    case 'rejected':
      return 'failed';
    case 'invalidated':
      return 'unknown';
  }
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
  const [pendingConflict, setPendingConflict] =
    useState<AncestorHoldWarningDetails | null>(null);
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

  const requestSummary = prettifyPlainTextMentions(
    hold.payloadPreview.trim() || hold.reason,
    { mode: 'name-only' },
  );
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
          : tt('mailGateStatusPending');

  const decidedByLabel = hold.decidedBy ? formatVisibleAddress(hold.decidedBy) : null;
  const decidedByShort = hold.decidedBy ? formatVisibleName(hold.decidedBy) : null;
  const decidedAtLabel = hold.decidedAt ? formatLocalDateTime(hold.decidedAt) : null;
  const createdAtLabel = formatLocalDateTime(hold.createdAt);
  const auditTitle =
    decidedByLabel && decidedAtLabel
      ? `${statusLabel} · ${decidedByLabel} · ${decidedAtLabel}`
      : statusLabel;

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

  const isMainInteractive = Boolean(isDashboard && thread) || isDecided;

  const mainContent = (
    <>
      <div className="cb-hold-title-line">
        <IconIndicator
          compact={isDecided}
          kind={holdIndicatorKind(hold.status)}
          label={statusLabel}
        />
        <IdentityBadge address={hold.sender} />
        <span className="cb-hold-verb">{ts('inboxGateWantsToAccess')}</span>
        <IdentityBadge address={hold.recipient} />
      </div>

      {!isCollapsed && (
        <>
          <div className="cb-hold-summary" title={requestSummary}>
            {requestSummary}
          </div>

          <div className="cb-hold-meta">
            <time
              className="cb-hold-time mono"
              title={ts('inboxGateSentAt', { time: createdAtLabel })}
            >
              {createdAtLabel}
            </time>

            {isDashboard && thread && (
              <Tag type="cool-gray" size="sm">
                #{thread.iid} {thread.title}
              </Tag>
            )}

            {variant === 'thread' &&
              hold.attachmentPaths.length > 0 &&
              hold.attachmentPaths.map((path) => (
                <button
                  key={path}
                  type="button"
                  className="gl-att-chip"
                  onClick={(e) => {
                    e.stopPropagation();
                    openAttachmentInEditor(hold.threadId, path);
                  }}
                >
                  <Document size={12} aria-hidden="true" />
                  <span className="cb-att-name">{path}</span>
                </button>
              ))}
          </div>
        </>
      )}
    </>
  );

  const cardClassName = `cb-hold-card status-${hold.status}${
    isDecided ? ' is-decided' : ''
  }${variant === 'thread' ? ' in-thread' : ''}${
    isCollapsed ? ' is-collapsed' : ''
  }`;

  const cardInner = (
    <>
      <div className="cb-hold-top">
        {isMainInteractive ? (
          <div
            className="cb-hold-main is-clickable"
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
            {mainContent}
          </div>
        ) : (
          <div className="cb-hold-main">{mainContent}</div>
        )}

        <div className="cb-hold-actions-col">
          {hold.status === 'pending' ? (
            allowedToDecide ? (
              !pendingConflict && activeConfirm === null ? (
                <div className="cb-hold-btn-row">
                  <Button
                    kind="danger--tertiary"
                    size="sm"
                    disabled={submitting}
                    onClick={(e) => {
                      e.stopPropagation();
                      setConfirmAction('reject');
                    }}
                  >
                    {ts('inboxGateRejectBtn')}
                  </Button>
                  <Button
                    kind="primary"
                    size="sm"
                    disabled={submitting}
                    onClick={(e) => {
                      e.stopPropagation();
                      setConfirmAction('release');
                    }}
                  >
                    {ts('inboxGateApproveBtn')}
                  </Button>
                </div>
              ) : null
            ) : (
              <span
                className="cb-hold-readonly"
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
            <button
              type="button"
              className="cb-hold-audit-toggle"
              aria-expanded={expanded}
              title={auditTitle}
              onClick={() => setExpanded((prev) => !prev)}
            >
              {decidedByShort && decidedAtLabel && (
                <span>{`${decidedByShort} · ${decidedAtLabel}`}</span>
              )}
              {isCollapsed ? (
                <ChevronRight size={12} aria-hidden="true" />
              ) : (
                <ChevronDown size={12} aria-hidden="true" />
              )}
            </button>
          )}
        </div>
      </div>

      {errorMessage && (
        <InlineNotification
          kind="error"
          lowContrast
          hideCloseButton
          title={tt('mailGateDecisionFailed', { error: errorMessage })}
        />
      )}

      {hold.status === 'pending' && allowedToDecide && activeConfirm !== null && !pendingConflict && (
        <div
          className="cb-hold-confirm-bar"
          role="group"
          aria-label={
            activeConfirm === 'release'
              ? ts('inboxGateConfirmApprovePrompt')
              : ts('inboxGateConfirmRejectPrompt')
          }
          onClick={(e) => e.stopPropagation()}
        >
          <span className="cb-hold-confirm-text">
            {activeConfirm === 'release'
              ? ts('inboxGateConfirmApprovePrompt')
              : ts('inboxGateConfirmRejectPrompt')}
          </span>

          {activeConfirm === 'release' && (
            <Layer>
              <div className="cb-hold-policy-select">
                <Select
                  id={`hold-policy-${hold.id}`}
                  labelText={ts('inboxGateApprovePolicyAria')}
                  hideLabel
                  size="sm"
                  inline
                  value={grantPolicy}
                  onChange={(e) =>
                    setGrantPolicy(e.target.value as '' | ResourceSharePolicy)
                  }
                >
                  <SelectItem value="" text={ts('inboxGateApproveOnce')} />
                  <SelectItem value="1d" text={ts('settingsResPolicy1d')} />
                  <SelectItem value="1w" text={ts('settingsResPolicy1w')} />
                  <SelectItem value="1m" text={ts('settingsResPolicy1m')} />
                  <SelectItem value="3m" text={ts('settingsResPolicy3m')} />
                  <SelectItem value="1y" text={ts('settingsResPolicy1y')} />
                  <SelectItem
                    value="permanent"
                    text={ts('settingsResPolicyPermanent')}
                  />
                </Select>
              </div>
            </Layer>
          )}

          <div className="cb-hold-btn-row">
            <Button
              kind="ghost"
              size="sm"
              disabled={submitting}
              onClick={(e) => {
                e.stopPropagation();
                setConfirmAction(null);
              }}
            >
              {ts('inboxGateCancelBtn')}
            </Button>
            <Button
              kind={activeConfirm === 'release' ? 'primary' : 'danger'}
              size="sm"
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
            </Button>
          </div>
        </div>
      )}

      {hold.status === 'pending' && allowedToDecide && pendingConflict && (
        <div
          className="cb-hold-conflict"
          role="group"
          onClick={(e) => e.stopPropagation()}
        >
          <InlineNotification
            kind="warning"
            lowContrast
            hideCloseButton
            title={
              pendingConflict.code === 'unapproved_ancestor_holds'
                ? tt('mailGateAncestorUnapprovedTitle')
                : tt('mailGateAncestorRejectedTitle')
            }
            subtitle={tt('mailGateAncestorDesc', {
              count: pendingConflict.ancestor_holds.length,
            })}
          />

          <ul className="cb-hold-conflict-list">
            {pendingConflict.ancestor_holds.map((anc) => (
              <li key={anc.hold_id}>
                <strong>{formatVisibleAddress(anc.sender)}</strong> ({anc.reason}):{' '}
                {prettifyPlainTextMentions(anc.payload_preview, { mode: 'name-only' })}
              </li>
            ))}
          </ul>

          <div className="cb-hold-conflict-actions">
            <Button
              kind="secondary"
              size="sm"
              disabled={submitting}
              onClick={(e) => {
                e.stopPropagation();
                setPendingConflict(null);
                setPendingDecision(null);
                setConfirmedAncestors([]);
              }}
            >
              {tt('mailGateAncestorCancelBtn')}
            </Button>
            <Button
              kind="primary"
              size="sm"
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
            </Button>
          </div>
        </div>
      )}
    </>
  );

  if (isDecided) {
    return (
      <div
        className={cardClassName}
        data-mail-hold-id={hold.id}
        data-devtools-hold-id={hold.id}
      >
        {cardInner}
      </div>
    );
  }

  return (
    <Layer>
      <Tile
        className={cardClassName}
        data-mail-hold-id={hold.id}
        data-devtools-hold-id={hold.id}
      >
        {cardInner}
      </Tile>
    </Layer>
  );
}
