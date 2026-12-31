import { accountQuota } from '../lib/accountQuota';
import { parseIdentityAddress } from '../lib/identity';
import { memo, useCallback, useEffect, useMemo, useRef, useState, type JSX, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import {
  Button, Checkbox, ComposedModal, InlineLoading, InlineNotification, Layer, ModalBody, ModalFooter,
  PasswordInput, ProgressIndicator, ProgressStep, TextInput,
  Theme, Tooltip, preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { DropdownField } from './DropdownField';
import { FastIconButton as IconButton, FastTag as Tag } from './FastCarbon';
import { Checkmark, Close, Copy, Information, Launch, Renew, Time } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../api/studioContext';
import type { StartWorkerLoginSessionInput, UpdateWorkerAccountSlotPatch } from '../api/httpClient';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { SHELL_MESSAGES } from '../i18n/shellMessages';
import { useI18n, useSliceT } from '../i18n/index';
import {
  formatHarnessDisplayName,
  harnessSupportsApiKey,
  sanitizeExternalAuthUrl,
  validateOAuthCodeOrCallbackInput,
  type OAuthSubmissionValidationResult,
} from '../lib/webCliLoginHelpers';
import { useTransientValue } from '../lib/useTimers';
import type {
  SlotExternalPolicy, SlotLocalPolicy, WorkerAccountSlot, WorkerLoginAuthMethod, WorkerLoginSession,
} from '../types/models';
import '../styles/carbon-progress-indicator.scss';
import '../features/modals/modals.scss';
import '../styles/carbon-form-controls.scss';
import '../styles/carbon-modal.scss';
import '../styles/carbon-tooltip.scss';

export {
  formatHarnessDisplayName,
  harnessSupportsApiKey,
  sanitizeExternalAuthUrl,
  validateOAuthCodeOrCallbackInput,
  type OAuthSubmissionValidationResult,
};

export interface WebCliLoginModalProps {
  workerAddress: string; harness?: string; initialLabel?: string; reloginSlotId?: string;
  initialSession?: WorkerLoginSession | null; onClose: () => void; onCompleted?: (slot: WorkerAccountSlot) => void;
}

type IdKey = keyof (typeof IDENTITY_MESSAGES)['en'];
const LOGIN_STATUS_KIND: Record<WorkerLoginSession['status'], 'succeeded' | 'failed' | 'in-progress' | 'pending'> = {
  completed: 'succeeded', failed: 'failed', cancelled: 'failed', running: 'in-progress', pending: 'pending',
};
const TERMINAL_LOGIN_STATUSES = new Set<WorkerLoginSession['status']>(['completed', 'failed', 'cancelled']);
const LOCAL_POLICIES: readonly [SlotLocalPolicy, IdKey][] = [
  ['owner_only', 'workerAccountsPolicyOwnerOnly'], ['allow_borrow', 'workerAccountsPolicyAllowBorrow'],
  ['allow_team', 'workerAccountsPolicyAllowTeam'], ['allow_global', 'workerAccountsPolicyAllowGlobal'],
];
const OMP_PROVIDERS: readonly ['anthropic' | 'openai' | 'google', IdKey][] = [
  ['anthropic', 'webLoginProviderAnthropic'], ['openai', 'webLoginProviderOpenAI'], ['google', 'webLoginProviderGoogle'],
];

function ConnectField({ label, tooltip, block, children }: { label: string; tooltip: string; block?: boolean; children: ReactNode }): JSX.Element {
  return (
    <div className={block ? 'cb-connect-challenge-block' : 'cb-connect-field'}>
      <div className="cb-connect-field-head">
        <span className="cb-connect-field-label" aria-hidden="true">{label}</span>
        <Tooltip align="top" label={tooltip}>
          <button type="button" className="cb-connect-info-trigger"><Information size={16} /></button>
        </Tooltip>
      </div>
      {children}
    </div>
  );
}

function ConnectSelect({
  id, label, tooltip, value, disabled, onChange, options,
}: { id: string; label: string; tooltip: string; value: string; disabled?: boolean; onChange: (v: string) => void; options: readonly [string, string][] }): JSX.Element {
  return (
    <ConnectField label={label} tooltip={tooltip}>
      <DropdownField id={id} hideLabel label={label} value={value} disabled={disabled} onChange={onChange} options={options} />
    </ConnectField>
  );
}

export const WebCliLoginModal = memo(function WebCliLoginModal({
  workerAddress, harness, initialLabel, reloginSlotId, initialSession = null, onClose, onCompleted,
}: WebCliLoginModalProps): JSX.Element {
  const actions = useStudioActions();
  const { theme, viewer, peeringEnabled, identities, workerResources, workerAccounts, teams } = useStudioSelector(
    (s) => ({ theme: s.theme, viewer: s.viewer, peeringEnabled: s.peeringEnabled, identities: s.identities, workerResources: s.workerResources, workerAccounts: s.workerAccounts, teams: s.teams }),
    shallowEqual,
  );
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);
  const ts = useSliceT(SHELL_MESSAGES);

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    return identities.find((id) => id.address === viewer || id.address === parsed.canonical)?.site || parsed.site || '';
  }, [identities, viewer]);
  const localWorkers = useMemo(() => {
    const filtered = localSite ? workerResources.filter((w) => w.site === localSite) : workerResources;
    if (filtered.some((w) => w.address === workerAddress)) return filtered;
    const match = workerResources.find((w) => w.address === workerAddress);
    return match ? [match, ...filtered] : filtered;
  }, [localSite, workerAddress, workerResources]);
  const localTeams = useMemo(() => (localSite ? teams.filter((tm) => tm.siteId === localSite) : teams), [localSite, teams]);
  const existingSlot = useMemo(() => (reloginSlotId ? (workerAccounts.find((s) => s.id === reloginSlotId) ?? null) : null), [reloginSlotId, workerAccounts]);

  const [stepIndex, setStepIndex] = useState<0 | 1 | 2>(() => (!initialSession ? 0 : initialSession.status === 'completed' ? 2 : 1));
  const [form, setForm] = useState(() => ({
    workerAddr: initialSession?.workerAddress || workerAddress,
    label: initialSession?.committedSlot?.label || initialSession?.label || initialLabel || existingSlot?.label || '',
    authMethod: (initialSession?.authMethod ?? 'oauth') as WorkerLoginAuthMethod,
    ompProvider: 'anthropic' as 'anthropic' | 'openai' | 'google',
    apiKey: '', oauthCode: '',
    localPolicy: (initialSession?.committedSlot?.localPolicy ?? existingSlot?.localPolicy ?? 'allow_borrow') as SlotLocalPolicy,
    teamIds: initialSession?.committedSlot?.teamIds ?? existingSlot?.teamIds ?? (localTeams[0] ? [localTeams[0].id] : []),
    externalPolicy: (initialSession?.committedSlot?.externalPolicy ?? existingSlot?.externalPolicy ?? 'local_only') as SlotExternalPolicy,
  }));
  const [oauthInputError, setOauthInputError] = useState<string | null>(null);
  const [copiedCode, triggerCopiedCode] = useTransientValue<string>(2000);
  const [session, setSession] = useState<WorkerLoginSession | null>(initialSession);
  const sessionRef = useRef<WorkerLoginSession | null>(initialSession);
  const [committedSlot, setCommittedSlot] = useState<WorkerAccountSlot | null>(initialSession?.committedSlot ?? null);
  const [error, setError] = useState<string | null>(initialSession?.error ?? null);
  const [busy, setBusy] = useState(false);
  const completedNotifiedRef = useRef(false);
  const pollErrorCountRef = useRef(0);
  const cancelFailedSessionRef = useRef<string | null>(null);

  const patchForm = (p: Partial<typeof form>) => setForm((prev) => ({ ...prev, ...p }));
  const selectedWorker = useMemo(() => localWorkers.find((w) => w.address === form.workerAddr) ?? null, [localWorkers, form.workerAddr]);
  const effectiveHarness = session?.harness || selectedWorker?.harness || harness || 'codex';
  const canUseApiKey = harnessSupportsApiKey(effectiveHarness);
  const effectiveAuthMethod: WorkerLoginAuthMethod = canUseApiKey ? form.authMethod : 'oauth';
  const sessionId = session?.id ?? null;
  const sessionStatus = session?.status ?? 'pending';
  const isSessionActive = Boolean(sessionId) && (sessionStatus === 'pending' || sessionStatus === 'running');

  const notifyCompletedOnce = useCallback((slot: WorkerAccountSlot) => {
    if (!completedNotifiedRef.current) { completedNotifiedRef.current = true; onCompleted?.(slot); }
  }, [onCompleted]);

  const applySessionUpdate = useCallback((next: WorkerLoginSession) => {
    const cur = sessionRef.current;
    if (cur && cur.id === next.id && TERMINAL_LOGIN_STATUSES.has(cur.status) && !TERMINAL_LOGIN_STATUSES.has(next.status)) {
      return;
    }
    sessionRef.current = next;
    setSession(next);
    if (next.error) setError(next.error);
    if (next.status === 'completed' && next.committedSlot) {
      const slot = next.committedSlot;
      setCommittedSlot(slot);
      setForm((f) => ({ ...f, label: f.label.trim() || slot.label, localPolicy: slot.localPolicy, teamIds: slot.teamIds, externalPolicy: slot.externalPolicy }));
      setError(null); setStepIndex(2);
    }
  }, []);

  useEffect(() => {
    if (!sessionId) return;
    const unsub = actions.subscribeWorkerLoginUpdates((u) => { if (u.id === sessionId) applySessionUpdate(u); });
    if (!isSessionActive) return unsub;
    pollErrorCountRef.current = 0;
    let active = true;
    let timer: ReturnType<typeof setTimeout> | null = null;
    const poll = () => {
      void actions.getWorkerLoginSession(sessionId).then((res) => {
        if (!active) return;
        if (res.session) {
          pollErrorCountRef.current = 0;
          applySessionUpdate(res.session);
        } else if (res.error) {
          pollErrorCountRef.current += 1;
          if (pollErrorCountRef.current >= 3) {
            setError(res.error);
            active = false;
          }
        }
      }).finally(() => {
        if (active) timer = setTimeout(poll, 500);
      });
    };
    timer = setTimeout(poll, 500);
    return () => {
      active = false;
      if (timer !== null) clearTimeout(timer);
      unsub();
    };
  }, [actions, applySessionUpdate, isSessionActive, sessionId]);

  const startLogin = useCallback(
    async (extra: Omit<StartWorkerLoginSessionInput, 'workerAddress' | 'label' | 'reloginSlotId' | 'localPolicy' | 'teamIds'>) => {
      setError(null); setBusy(true);
      const res = await actions.startWorkerLoginSession({
        workerAddress: form.workerAddr, label: form.label.trim() || undefined, reloginSlotId: reloginSlotId || undefined,
        localPolicy: form.localPolicy, teamIds: form.localPolicy === 'allow_team' ? form.teamIds : undefined, ...extra,
      });
      setBusy(false);
      if (res.error) return setError(res.error);
      if (extra.authMethod === 'api_key') setForm((f) => ({ ...f, apiKey: '' }));
      if (res.session) {
        if (extra.authMethod === 'oauth') setStepIndex(res.session.status === 'completed' ? 2 : 1);
        applySessionUpdate(res.session);
      }
    },
    [actions, applySessionUpdate, form.label, form.localPolicy, form.teamIds, form.workerAddr, reloginSlotId],
  );

  const startOAuthSession = () => { patchForm({ oauthCode: '' }); setOauthInputError(null); return startLogin({ authMethod: 'oauth' }); };

  const handleStep2Back = async () => {
    setError(null); setOauthInputError(null);
    if (sessionId && isSessionActive && cancelFailedSessionRef.current !== sessionId) {
      setBusy(true);
      const res = await actions.cancelWorkerLoginSession(sessionId);
      setBusy(false);
      if (res.error) {
        cancelFailedSessionRef.current = sessionId;
        setError(res.error);
        return;
      }
    }
    cancelFailedSessionRef.current = null;
    sessionRef.current = null;
    setSession(null); setStepIndex(0);
  };

  const handleSubmitOAuthVerification = async () => {
    if (!sessionId || !isSessionActive) return;
    const ch = session?.challenge;
    const needsCode = ch?.awaitingCode || ch?.phase === 'oauth_code' || Boolean(form.oauthCode.trim());
    setError(null); setOauthInputError(null);
    let payload: { code?: string; confirm?: boolean } = { confirm: true };
    if (needsCode) {
      const check = validateOAuthCodeOrCallbackInput(form.oauthCode);
      if (!check.ok) {
        setOauthInputError(t(
          check.reason === 'whitespace_or_control' ? 'webLoginOAuthCodeInvalidWhitespace'
            : check.reason === 'invalid_callback_url' ? 'webLoginOAuthCodeInvalidUrl' : 'webLoginOAuthCodeInvalidChars',
        ));
        return;
      }
      payload = { code: check.value };
    }
    setBusy(true);
    const res = await actions.submitWorkerLoginSession(sessionId, payload);
    setBusy(false);
    if (res.error) setError(res.error);
    else if (res.session) { if (needsCode) patchForm({ oauthCode: '' }); applySessionUpdate(res.session); }
  };

  const handleFinishConnect = async () => {
    if (!committedSlot) return onClose();
    setError(null);
    const nextLabel = form.label.trim() || committedSlot.label;
    const nextTeams = form.localPolicy === 'allow_team' ? form.teamIds : [];
    const patch: UpdateWorkerAccountSlotPatch = {};
    if (nextLabel !== committedSlot.label) patch.label = nextLabel;
    if (form.localPolicy !== committedSlot.localPolicy) patch.localPolicy = form.localPolicy;
    if (form.localPolicy === 'allow_team' && [...nextTeams].sort().join('\0') !== [...committedSlot.teamIds].sort().join('\0')) patch.teamIds = nextTeams;
    if (peeringEnabled && form.externalPolicy !== committedSlot.externalPolicy) {
      patch.externalPolicy = form.externalPolicy;
      if (form.externalPolicy === 'local_only') patch.delegations = [];
    }
    if (Object.keys(patch).length === 0) { notifyCompletedOnce(committedSlot); return onClose(); }
    setBusy(true);
    const res = await actions.updateWorkerAccountSlot(committedSlot.id, patch);
    setBusy(false);
    if (res.error) return setError(res.error);
    const finalSlot = res.slot ?? committedSlot;
    setCommittedSlot(finalSlot); notifyCompletedOnce(finalSlot); onClose();
  };

  const handleCancelOrClose = async () => {
    if (sessionId && isSessionActive && cancelFailedSessionRef.current !== sessionId) {
      setBusy(true);
      const res = await actions.cancelWorkerLoginSession(sessionId);
      setBusy(false);
      if (res.error) {
        cancelFailedSessionRef.current = sessionId;
        setError(res.error);
        return;
      }
    } else if (!sessionId && committedSlot) {
      notifyCompletedOnce(committedSlot);
    }
    cancelFailedSessionRef.current = null;
    onClose();
  };

  const liveCommittedSlot = useMemo(
    () => (committedSlot ? (workerAccounts.find((s) => s.id === committedSlot.id) ?? committedSlot) : null),
    [committedSlot, workerAccounts],
  );
  const quota = liveCommittedSlot && accountQuota(liveCommittedSlot);
  const challenge = session?.challenge ?? null;
  const safeAuthUrl = useMemo(() => sanitizeExternalAuthUrl(challenge?.authUrl), [challenge?.authUrl]);
  const deviceCode = challenge?.deviceCode?.trim() || null;
  const requiresOAuthCode = Boolean(challenge?.awaitingCode) || challenge?.phase === 'oauth_code';
  const statusText = t(
    sessionStatus === 'completed' ? 'webLoginStatusCompleted' : sessionStatus === 'failed' ? 'webLoginStatusFailed'
      : sessionStatus === 'cancelled' ? 'webLoginStatusCancelled'
        : challenge?.phase === 'prefetching' ? 'webLoginStatusPrefetching'
          : challenge?.phase === 'verifying' || challenge?.codeSubmitted ? 'webLoginStatusVerifying'
            : sessionStatus === 'running' ? 'webLoginStatusRunning' : 'webLoginStatusPending',
  );
  const harnessTitle = formatHarnessDisplayName(effectiveHarness);
  const sidebarTitle = harnessTitle ? t('webLoginTitle', { harness: harnessTitle }) : t('webLoginTitleFallback');
  const pwLabels = { showPasswordLabel: t('webLoginShowPasswordLabel'), hidePasswordLabel: t('webLoginHidePasswordLabel') };

  const stepHeader = (titleKey: IdKey, descKey: IdKey) => (
    <div className="cb-connect-step-header">
      <h3 className="cb-connect-step-title">{t(titleKey)}</h3>
      <p className="cb-connect-step-desc">{t(descKey)}</p>
    </div>
  );

  const stepContent: ReactNode = stepIndex === 0 ? (
    <>
      {stepHeader('webLoginStep1Title', 'webLoginStep1Desc')}
      <Layer>
        <div className="cb-connect-fields">
          {localWorkers.length > 0 && (
            <ConnectSelect id="cb-connect-worker" label={t('webLoginWorkerLabel')} tooltip={t('webLoginWorkerTooltip')} value={form.workerAddr} disabled={Boolean(session?.isRelogin || reloginSlotId)} options={localWorkers.map((w) => [w.address, `${w.name} (${w.harness}@${w.site})`])} onChange={(workerAddr) => { const nextW = localWorkers.find((w) => w.address === workerAddr); patchForm({ workerAddr, ...(nextW && !harnessSupportsApiKey(nextW.harness) ? { authMethod: 'oauth' } : {}) }); }} />
          )}
          <ConnectField label={t('webLoginConfigNameLabel')} tooltip={t('webLoginConfigNameTooltip')}>
            <TextInput id="cb-connect-name" hideLabel labelText={t('webLoginConfigNameLabel')} placeholder={t('webLoginConfigNamePlaceholder')} value={form.label} onChange={(e) => patchForm({ label: e.target.value })} />
          </ConnectField>
          <ConnectSelect id="cb-connect-auth-method" label={t('webLoginAuthMethodLabel')} tooltip={t('webLoginAuthMethodTooltip')} value={effectiveAuthMethod} disabled={!canUseApiKey} onChange={(v) => patchForm({ authMethod: v === 'api_key' ? 'api_key' : 'oauth' })} options={canUseApiKey ? [['oauth', t('webLoginAuthMethodOAuth')], ['api_key', t('webLoginAuthMethodApiKey')]] : [['oauth', t('webLoginAuthMethodOAuth')]]} />
          {effectiveAuthMethod === 'api_key' && effectiveHarness.toLowerCase() === 'omp' && (
            <ConnectSelect id="cb-connect-provider" label={t('webLoginProviderLabel')} tooltip={t('webLoginProviderTooltip')} value={form.ompProvider} onChange={(v) => patchForm({ ompProvider: v === 'openai' || v === 'google' ? v : 'anthropic' })} options={OMP_PROVIDERS.map(([v, k]) => [v, t(k)])} />
          )}
        </div>
      </Layer>
    </>
  ) : stepIndex === 1 ? (
    effectiveAuthMethod === 'api_key' ? (
      <>
        {stepHeader('webLoginStep2Title', 'webLoginStep2DescApiKey')}
        {isSessionActive && <div className="cb-connect-status-row"><IconIndicator kind="in-progress" label={t('webLoginStatusVerifying')} /></div>}
        <Layer>
          <div className="cb-connect-fields">
            <ConnectField label={t('webLoginApiTokenLabel')} tooltip={t('webLoginApiTokenTooltip')}>
              <PasswordInput id="cb-connect-api-token" hideLabel labelText={t('webLoginApiTokenLabel')} placeholder={t('webLoginApiTokenPlaceholder')} {...pwLabels} value={form.apiKey} disabled={busy || isSessionActive} onChange={(e) => patchForm({ apiKey: e.target.value })} data-testid="web-login-api-token-input" />
            </ConnectField>
          </div>
        </Layer>
      </>
    ) : (
      <>
        {stepHeader('webLoginStep2Title', 'webLoginStep2DescOAuth')}
        <div className="cb-connect-status-row" data-testid="web-login-status-row">
          <IconIndicator kind={LOGIN_STATUS_KIND[sessionStatus]} label={statusText} />
          {(sessionStatus === 'failed' || sessionStatus === 'cancelled') && !busy && (
            <Button kind="tertiary" size="sm" renderIcon={Renew} onClick={() => void startOAuthSession()} data-testid="web-login-retry-btn">{t('webLoginRetryBtn')}</Button>
          )}
        </div>
        {(safeAuthUrl || deviceCode || requiresOAuthCode) && (
          <div className="cb-connect-challenge-card" data-testid="web-login-challenge-card">
            {safeAuthUrl && (
              <ConnectField block label={t('webLoginAuthUrlLabel')} tooltip={t('webLoginAuthUrlTooltip')}>
                <div>
                  <Button as="a" href={safeAuthUrl} target="_blank" rel="noopener noreferrer" kind="tertiary" size="md" renderIcon={Launch} data-testid="web-login-open-url-btn">{t('webLoginOpenBrowserBtn')}</Button>
                </div>
                <span className="cb-connect-url-preview">{safeAuthUrl}</span>
              </ConnectField>
            )}
            {deviceCode && (
              <ConnectField block label={t('webLoginDeviceCodeLabel')} tooltip={t('webLoginDeviceCodeTooltip')}>
                <div className="cb-connect-device-code-row">
                  <span className="cb-connect-device-code-value" data-testid="web-login-device-code">{deviceCode}</span>
                  <Button
                    kind="ghost" size="sm" renderIcon={copiedCode === deviceCode ? Checkmark : Copy} data-testid="web-login-copy-code-btn"
                    onClick={() => {
                      const writeText = navigator.clipboard?.writeText;
                      if (!writeText) {
                        setError(ts('clipboardCopyFailed'));
                        return;
                      }
                      setError(null);
                      void writeText.call(navigator.clipboard, deviceCode).then(
                        () => triggerCopiedCode(deviceCode),
                        () => setError(ts('clipboardCopyFailed')),
                      );
                    }}
                  >
                    {t(copiedCode === deviceCode ? 'webLoginCopiedBtn' : 'webLoginCopyCodeBtn')}
                  </Button>
                </div>
                <span className="cb-modal-helper">{t('webLoginDeviceCodeHint')}</span>
              </ConnectField>
            )}
            {requiresOAuthCode && (
              <Layer>
                <ConnectField label={t('webLoginOAuthCodeLabel')} tooltip={t('webLoginOAuthCodeTooltip')}>
                  <PasswordInput
                    id="cb-connect-oauth-code" hideLabel labelText={t('webLoginOAuthCodeLabel')} placeholder={t('webLoginOAuthCodePlaceholder')} {...pwLabels}
                    value={form.oauthCode} invalid={Boolean(oauthInputError)} invalidText={oauthInputError ?? undefined}
                    disabled={!isSessionActive || Boolean(challenge?.codeSubmitted) || busy}
                    onChange={(e) => { patchForm({ oauthCode: e.target.value }); if (oauthInputError) setOauthInputError(null); }}
                    data-testid="web-login-oauth-code-input"
                  />
                </ConnectField>
              </Layer>
            )}
          </div>
        )}
      </>
    )
  ) : (
    <>
      {stepHeader('webLoginStep3Title', 'webLoginStep3Desc')}
      {liveCommittedSlot && (
        <div className="cb-connect-verified-card" data-testid="web-login-verified-slot">
          {liveCommittedSlot.health === 'loading' ? (
            <InlineLoading description={t('webLoginPrefetchLoadingHint')} />
          ) : liveCommittedSlot.health === 'auth_expired' ? (
            <InlineNotification kind="error" lowContrast hideCloseButton title={t('workerAccountsReauthHint')} />
          ) : liveCommittedSlot.health === 'unavailable' ? (
            <InlineNotification
              kind="warning"
              lowContrast
              hideCloseButton
              title={t('webLoginPrefetchUnavailableHint')}
              subtitle={liveCommittedSlot.quotaHint ?? undefined}
            />
          ) : (
            <IconIndicator
              kind="succeeded"
              label={t('webLoginSlotSavedHint', { label: liveCommittedSlot.label })}
            />
          )}
          <span className="cb-connect-verified-meta">
            {liveCommittedSlot.resourceAddress}
            {quota
              ? ` · ${quota.summary || t('workerAccountsRemainingPct', { pct: quota.pct })}`
              : ''}
          </span>
        </div>
      )}
      <Layer>
        <div className="cb-connect-fields">
          <ConnectField label={t('webLoginConfigNameLabel')} tooltip={t('webLoginConfigNameTooltip')}>
            <TextInput id="cb-connect-final-name" hideLabel labelText={t('webLoginConfigNameLabel')} value={form.label} onChange={(e) => patchForm({ label: e.target.value })} />
          </ConnectField>
          <ConnectSelect id="cb-connect-local-policy" label={t('workerAccountsLocalPolicyLabel')} tooltip={t('webLoginLocalPolicyTooltip')} value={form.localPolicy} onChange={(v) => patchForm({ localPolicy: v as SlotLocalPolicy })} options={LOCAL_POLICIES.map(([v, k]) => [v, t(k)])} />
          {form.localPolicy === 'allow_team' && (
            <div className="cb-connect-field">
              <span className="cb-connect-field-label">{t('workerAccountsTeamsLabel')}</span>
              {localTeams.length === 0 ? <span className="cb-modal-helper">{t('workerAccountsNoTeamsHint')}</span> : (
                <div className="cb-connect-team-list">
                  {localTeams.map((team) => (
                    <Checkbox key={team.id} id={`cb-connect-team-${team.id}`} labelText={team.name} checked={form.teamIds.includes(team.id)} onChange={() => setForm((f) => ({ ...f, teamIds: f.teamIds.includes(team.id) ? f.teamIds.filter((x) => x !== team.id) : [...f.teamIds, team.id] }))} />
                  ))}
                </div>
              )}
            </div>
          )}
          {peeringEnabled && (
            <ConnectSelect id="cb-connect-external-policy" label={t('workerAccountsExternalPolicyLabel')} tooltip={t('webLoginExternalPolicyTooltip')} value={form.externalPolicy} onChange={(v) => patchForm({ externalPolicy: v as SlotExternalPolicy })} options={[['local_only', t('workerAccountsExternalLocalOnly')], ['share_control', t('workerAccountsExternalShareControl')]]} />
          )}
        </div>
      </Layer>
    </>
  );

  const canVerifyOAuth = isSessionActive && !challenge?.codeSubmitted && !busy && (!requiresOAuthCode || Boolean(form.oauthCode.trim()));
  const [secLabel, secDisabled, secClick, secTestId, priLabel, priDisabled, priClick, priTestId] =
    stepIndex === 0
      ? [t('webLoginCancelBtn'), busy, handleCancelOrClose, undefined, t('webLoginNextBtn'), busy || !form.workerAddr,
          () => (!form.workerAddr ? Promise.resolve() : effectiveAuthMethod === 'api_key' ? (setError(null), setStepIndex(1), Promise.resolve()) : startOAuthSession()), 'web-login-next-btn']
      : stepIndex === 1
        ? effectiveAuthMethod === 'api_key'
          ? [t('webLoginBackBtn'), busy || isSessionActive, handleStep2Back, 'web-login-back-btn',
              t(busy || isSessionActive ? 'webLoginVerifyingBtn' : 'webLoginNextBtn'), busy || isSessionActive || !form.apiKey.trim(),
              () => form.apiKey.trim() ? startLogin({ authMethod: 'api_key', apiKey: form.apiKey.trim(), provider: effectiveHarness.toLowerCase() === 'omp' ? form.ompProvider : undefined }) : Promise.resolve(), 'web-login-verify-btn']
          : [t('webLoginBackBtn'), busy, handleStep2Back, 'web-login-back-btn',
              t(busy || challenge?.codeSubmitted ? 'webLoginVerifyingBtn' : 'webLoginVerifyBtn'), !canVerifyOAuth, handleSubmitOAuthVerification, 'web-login-verify-btn']
        : [tc('close'), busy, handleCancelOrClose, undefined, t('webLoginConnectBtn'), busy, handleFinishConnect, 'web-login-connect-btn'];

  const modalNode = (
    <Theme theme={theme === 'dark' ? 'g100' : 'g10'}>
      <ComposedModal
        open size="lg" isFullWidth className="cb-stacked-modal" containerClassName="cb-connect-modal-container"
        preventCloseOnClickOutside={isSessionActive || busy}
        onClose={() => { void handleCancelOrClose(); return false; }} data-testid="web-cli-login-modal"
      >
        <ModalBody className="cb-connect-modal-body">
          <div className="cb-connect-shell">
            <aside className="cb-connect-sidebar" data-testid="web-login-sidebar">
              <div className="cb-connect-sidebar-header">
                <h2 className="cb-connect-sidebar-title">{sidebarTitle}</h2>
                <div className="cb-connect-setup-time"><Time size={16} /><span>{t('webLoginSetupTime')}</span></div>
                <div className="cb-connect-sidebar-badges">
                  <Tag size="sm" type="purple">{effectiveHarness}</Tag>
                  {Boolean(session?.isRelogin || reloginSlotId) && <Tag size="sm" type="blue">{t('webLoginReloginBadge')}</Tag>}
                </div>
              </div>
              <ProgressIndicator vertical currentIndex={stepIndex} className="cb-connect-progress">
                <ProgressStep label={t('webLoginStep1Label')} complete={stepIndex > 0} current={stepIndex === 0} />
                <ProgressStep label={t('webLoginStep2Label')} complete={stepIndex > 1} current={stepIndex === 1} invalid={Boolean(error && stepIndex === 1)} disabled={stepIndex < 1} />
                <ProgressStep label={t('webLoginStep3Label')} complete={false} current={stepIndex === 2} invalid={Boolean(error && stepIndex === 2)} disabled={stepIndex < 2} />
              </ProgressIndicator>
            </aside>
            <div className="cb-connect-main">
              <div className="cb-connect-close-bar">
                <IconButton kind="ghost" size="md" label={tc('close')} onClick={() => void handleCancelOrClose()} data-testid="web-login-close-btn"><Close size={16} /></IconButton>
              </div>
              <div className="cb-connect-content">
                {stepContent}
                {error && <InlineNotification kind="error" lowContrast hideCloseButton title={error} />}
              </div>
              <ModalFooter className="cb-connect-footer">
                <Button kind="secondary" onClick={() => void secClick()} disabled={secDisabled} data-testid={secTestId}>{secLabel}</Button>
                <Button kind="primary" onClick={() => void priClick()} disabled={priDisabled} data-testid={priTestId}>{priLabel}</Button>
              </ModalFooter>
            </div>
          </div>
        </ModalBody>
      </ComposedModal>
    </Theme>
  );

  return typeof document !== 'undefined' && document.body ? createPortal(modalNode, document.body) : modalNode;
});
