import { memo, useEffect, useState, type KeyboardEvent, type MouseEvent } from 'react';
import {
  Button, InlineNotification, Layer, Select, SelectItem, Tile,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { ChevronDown, ChevronRight, Document } from '@carbon/icons-react';
import type { AncestorHoldWarningDetails, HoldHashBinding } from '../../api/httpClient';
import { useStudioActions, useStudioSelector, type MailGateDecisionOptions } from '../../api/studioContext';
import { IdentityBadge } from '../../components/IdentityBadge';
import { useI18n, useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import {
  formatMentionHandle, formatVisibleAddress, formatVisibleName, prettifyPlainTextMentions,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import type { MailGateHold, ResourceSharePolicy, Thread } from '../../types/models';
import './thread.scss';
import '../../styles/carbon-form-controls.scss';

export interface MailGateHoldCardProps {
  hold: MailGateHold;
  canDecide: boolean;
  variant?: 'dashboard' | 'thread';
  thread?: Thread;
}

const STATUS_META = {
  pending: { kind: 'pending', key: 'mailGateStatusPending' },
  released: { kind: 'succeeded', key: 'mailGateStatusReleased' },
  rejected: { kind: 'failed', key: 'mailGateStatusRejected' },
  invalidated: { kind: 'unknown', key: 'mailGateStatusInvalidated' },
} as const;

const POLICY_OPTIONS = [
  ['', 'inboxGateApproveOnce'], ['1d', 'settingsResPolicy1d'], ['1w', 'settingsResPolicy1w'],
  ['1m', 'settingsResPolicy1m'], ['3m', 'settingsResPolicy3m'], ['1y', 'settingsResPolicy1y'],
  ['permanent', 'settingsResPolicyPermanent'],
] as const;

const stop = (fn?: () => void) => (e: MouseEvent) => { e.stopPropagation(); fn?.(); };

export const MailGateHoldCard = memo(function MailGateHoldCard({
  hold, canDecide, variant = 'thread', thread,
}: MailGateHoldCardProps) {
  const actions = useStudioActions();
  const allowedToDecide = useStudioSelector((s) => canDecide && s.canDecideMailHold(hold));
  const { tc } = useI18n();
  const ts = useSliceT(SHELL_MESSAGES);
  const tt = useSliceT(THREAD_MESSAGES);

  const [expanded, setExpanded] = useState(false);
  const [confirmAction, setConfirmAction] = useState<'release' | 'reject' | null>(null);
  const [grantPolicy, setGrantPolicy] = useState<'' | ResourceSharePolicy>('');
  const [submitting, setSubmitting] = useState(false);
  const [errorMessage, setErrorMessage] = useState<string | null>(null);
  const [pendingConflict, setPendingConflict] = useState<AncestorHoldWarningDetails | null>(null);
  const [pendingDecision, setPendingDecision] = useState<{ action: 'release' | 'reject'; grantPolicy?: ResourceSharePolicy } | null>(null);
  const [confirmedAncestors, setConfirmedAncestors] = useState<HoldHashBinding[]>([]);

  const resetDecisionUi = () => {
    setConfirmAction(null); setGrantPolicy(''); setPendingConflict(null); setPendingDecision(null); setConfirmedAncestors([]);
  };

  useEffect(() => { resetDecisionUi(); setSubmitting(false); setErrorMessage(null); }, [hold.id, hold.status]);

  useEffect(() => {
    if (confirmAction === null) return;
    const onKeyDown = (e: globalThis.KeyboardEvent) => { if (e.key === 'Escape') setConfirmAction(null); };
    document.addEventListener('keydown', onKeyDown);
    return () => document.removeEventListener('keydown', onKeyDown);
  }, [confirmAction]);

  const submitDecision = async (action: 'release' | 'reject', chosenPolicy?: ResourceSharePolicy, options?: MailGateDecisionOptions) => {
    setSubmitting(true);
    setErrorMessage(null);
    try {
      const res = await actions.decideMailGateHold(hold.id, action, chosenPolicy, options);
      if (res.ok) resetDecisionUi();
      else if ('conflict' in res) { setPendingDecision({ action, grantPolicy: chosenPolicy }); setPendingConflict(res.conflict); setConfirmAction(null); }
      else setErrorMessage(res.error);
    } finally { setSubmitting(false); }
  };

  const requestSummary = prettifyPlainTextMentions(hold.payloadPreview.trim() || hold.reason, { mode: 'name-only' });
  const isDashboard = variant === 'dashboard' && Boolean(thread);
  const isDecided = hold.status !== 'pending';
  const isCollapsed = isDecided && !expanded;
  const activeConfirm = hold.status === 'pending' ? confirmAction : null;
  const statusMeta = STATUS_META[hold.status];
  const statusLabel = tt(statusMeta.key);
  const decidedByShort = hold.decidedBy ? formatVisibleName(hold.decidedBy) : null;
  const decidedAtLabel = hold.decidedAt ? formatLocalDateTime(hold.decidedAt) : null;
  const createdAtLabel = formatLocalDateTime(hold.createdAt);
  const auditTitle = hold.decidedBy && decidedAtLabel ? `${statusLabel} · ${formatVisibleAddress(hold.decidedBy)} · ${decidedAtLabel}` : statusLabel;

  const handleMainClick = () => {
    if (isDashboard) actions.openThread(hold.threadId, hold.triggeredBySeq);
    else if (isDecided) setExpanded((prev) => !prev);
  };
  const handleMainKeyDown = (e: KeyboardEvent<HTMLDivElement>) => {
    if ((isDashboard || isDecided) && (e.key === 'Enter' || e.key === ' ')) { e.preventDefault(); handleMainClick(); }
  };

  const mainContent = (
    <>
      <div className="cb-hold-title-line">
        <IconIndicator compact={isDecided} kind={statusMeta.kind} label={statusLabel} />
        <IdentityBadge address={hold.sender} />
        <span className="cb-hold-verb">{ts('inboxGateWantsToAccess')}</span>
        <IdentityBadge address={hold.recipient} />
      </div>
      {!isCollapsed && (
        <>
          <div className="cb-hold-summary" title={requestSummary}>{requestSummary}</div>
          <div className="cb-hold-meta">
            <time className="cb-hold-time mono" title={ts('inboxGateSentAt', { time: createdAtLabel })}>{createdAtLabel}</time>
            {isDashboard && thread && <Tag type="cool-gray" size="sm">#{thread.iid} {thread.title}</Tag>}
            {variant === 'thread' && hold.attachmentPaths.map((path) => (
              <button key={path} type="button" className="gl-att-chip" onClick={stop(() => actions.openAttachmentInEditor(hold.threadId, path))}>
                <Document size={12} aria-hidden="true" /><span className="cb-att-name">{path}</span>
              </button>
            ))}
          </div>
        </>
      )}
    </>
  );

  const cardClassName = `cb-hold-card status-${hold.status}${isDecided ? ' is-decided' : ''}${variant === 'thread' ? ' in-thread' : ''}${isCollapsed ? ' is-collapsed' : ''}`;
  const cardInner = (
    <>
      <div className="cb-hold-top">
        {isDashboard || isDecided ? (
          <div
            className="cb-hold-main is-clickable" role="button" tabIndex={0}
            aria-expanded={!isDashboard && isDecided ? expanded : undefined}
            title={isDashboard && thread ? ts('inboxGateOpenThreadTitle', { iid: thread.iid, seq: hold.triggeredBySeq }) : auditTitle}
            onClick={handleMainClick} onKeyDown={handleMainKeyDown}
          >{mainContent}</div>
        ) : <div className="cb-hold-main">{mainContent}</div>}

        <div className="cb-hold-actions-col">
          {hold.status === 'pending' ? (
            allowedToDecide ? (
              !pendingConflict && activeConfirm === null && (
                <div className="cb-hold-btn-row">
                  <Button kind="danger--tertiary" size="sm" disabled={submitting} onClick={stop(() => setConfirmAction('reject'))}>{ts('inboxGateRejectBtn')}</Button>
                  <Button kind="primary" size="sm" disabled={submitting} onClick={stop(() => setConfirmAction('release'))}>{ts('inboxGateApproveBtn')}</Button>
                </div>
              )
            ) : (
              <span className="cb-hold-readonly" title={hold.approvers?.length ? `${ts('inboxGateApproversLabel')} ${hold.approvers.map((a) => formatMentionHandle(a)).join(', ')}` : undefined}>
                {hold.approvers?.length ? ts('inboxGateWaitingOwner') : tc('permRead')}
              </span>
            )
          ) : (
            <button type="button" className="cb-hold-audit-toggle" aria-expanded={expanded} title={auditTitle} onClick={() => setExpanded((prev) => !prev)}>
              {decidedByShort && decidedAtLabel && <span>{`${decidedByShort} · ${decidedAtLabel}`}</span>}
              {isCollapsed ? <ChevronRight size={12} aria-hidden="true" /> : <ChevronDown size={12} aria-hidden="true" />}
            </button>
          )}
        </div>
      </div>

      {errorMessage && <InlineNotification kind="error" lowContrast hideCloseButton title={tt('mailGateDecisionFailed', { error: errorMessage })} />}

      {hold.status === 'pending' && allowedToDecide && activeConfirm !== null && !pendingConflict && (
        <div className="cb-hold-confirm-bar" role="group" aria-label={activeConfirm === 'release' ? ts('inboxGateConfirmApprovePrompt') : ts('inboxGateConfirmRejectPrompt')} onClick={stop()}>
          <span className="cb-hold-confirm-text">{activeConfirm === 'release' ? ts('inboxGateConfirmApprovePrompt') : ts('inboxGateConfirmRejectPrompt')}</span>
          {activeConfirm === 'release' && (
            <Layer>
              <div className="cb-hold-policy-select">
                <Select id={`hold-policy-${hold.id}`} labelText={ts('inboxGateApprovePolicyAria')} hideLabel size="sm" inline value={grantPolicy} onChange={(e) => setGrantPolicy(e.target.value as '' | ResourceSharePolicy)}>
                  {POLICY_OPTIONS.map(([val, key]) => <SelectItem key={val || 'once'} value={val} text={ts(key)} />)}
                </Select>
              </div>
            </Layer>
          )}
          <div className="cb-hold-btn-row">
            <Button kind="ghost" size="sm" disabled={submitting} onClick={stop(() => setConfirmAction(null))}>{ts('inboxGateCancelBtn')}</Button>
            <Button kind={activeConfirm === 'release' ? 'primary' : 'danger'} size="sm" disabled={submitting} onClick={stop(() => { void submitDecision(activeConfirm, activeConfirm === 'release' && grantPolicy ? grantPolicy : undefined); })}>
              {activeConfirm === 'release' ? ts('inboxGateConfirmApproveBtn') : ts('inboxGateConfirmRejectBtn')}
            </Button>
          </div>
        </div>
      )}

      {hold.status === 'pending' && allowedToDecide && pendingConflict && (
        <div className="cb-hold-conflict" role="group" onClick={stop()}>
          <InlineNotification
            kind="warning" lowContrast hideCloseButton
            title={pendingConflict.code === 'unapproved_ancestor_holds' ? tt('mailGateAncestorUnapprovedTitle') : tt('mailGateAncestorRejectedTitle')}
            subtitle={tt('mailGateAncestorDesc', { count: pendingConflict.ancestor_holds.length })}
          />
          <ul className="cb-hold-conflict-list">
            {pendingConflict.ancestor_holds.map((anc) => (
              <li key={anc.hold_id}>
                <strong>{formatVisibleAddress(anc.sender)}</strong> ({anc.reason}): {prettifyPlainTextMentions(anc.payload_preview, { mode: 'name-only' })}
              </li>
            ))}
          </ul>
          <div className="cb-hold-conflict-actions">
            <Button kind="secondary" size="sm" disabled={submitting} onClick={stop(() => { setPendingConflict(null); setPendingDecision(null); setConfirmedAncestors([]); })}>
              {tt('mailGateAncestorCancelBtn')}
            </Button>
            <Button
              kind="primary" size="sm" disabled={submitting}
              onClick={stop(() => {
                if (!pendingDecision) return;
                const merged = new Map<string, HoldHashBinding>(confirmedAncestors.map((b) => [b.hold_id, b]));
                if (pendingConflict.code === 'unapproved_ancestor_holds') {
                  for (const { hold_id, revision, content_hash, recipients_hash, attachments_hash } of pendingConflict.ancestor_holds) {
                    merged.set(hold_id, { hold_id, revision, content_hash, recipients_hash, attachments_hash });
                  }
                }
                const nextBindings = Array.from(merged.values());
                setConfirmedAncestors(nextBindings);
                void submitDecision(pendingDecision.action, pendingDecision.grantPolicy, {
                  confirmAncestorApproval: nextBindings.length > 0,
                  confirmedAncestorHolds: nextBindings,
                  confirmRejectedAncestors: pendingConflict.code === 'rejected_ancestor_holds',
                });
              })}
            >{tt('mailGateAncestorConfirmBtn')}</Button>
          </div>
        </div>
      )}
    </>
  );

  if (isDecided) return <div className={cardClassName} data-mail-hold-id={hold.id} data-devtools-hold-id={hold.id}>{cardInner}</div>;
  return <Layer><Tile className={cardClassName} data-mail-hold-id={hold.id} data-devtools-hold-id={hold.id}>{cardInner}</Tile></Layer>;
});
