import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { JSX, ReactNode } from 'react';
import { createPortal } from 'react-dom';
import {
  Button,
  Checkbox,
  ComposedModal,
  InlineNotification,
  Layer,
  ModalBody,
  ModalFooter,
  PasswordInput,
  ProgressIndicator,
  ProgressStep,
  Select,
  SelectItem,
  Tag,
  TextInput,
  Theme,
  Tooltip,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import {
  Checkmark,
  Close,
  Copy,
  Information,
  Launch,
  Renew,
  Time,
} from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import type { UpdateWorkerAccountSlotPatch } from '../api/httpClient';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type {
  SlotExternalPolicy,
  SlotLocalPolicy,
  WorkerAccountSlot,
  WorkerLoginAuthMethod,
  WorkerLoginSession,
} from '../types/models';
import '../features/modals/modals.scss';

export interface WebCliLoginModalProps {
  workerAddress: string;
  harness?: string;
  initialLabel?: string;
  reloginSlotId?: string;
  initialSession?: WorkerLoginSession | null;
  onClose: () => void;
  onCompleted?: (slot: WorkerAccountSlot) => void;
}

export type OAuthSubmissionValidationResult =
  | { ok: true; value: string }
  | {
      ok: false;
      reason:
        | 'empty'
        | 'too_long'
        | 'whitespace_or_control'
        | 'invalid_callback_url'
        | 'invalid_characters';
    };

export function validateOAuthCodeOrCallbackInput(raw: string): OAuthSubmissionValidationResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, reason: 'empty' };
  }
  if (trimmed.length > 2048) {
    return { ok: false, reason: 'too_long' };
  }
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f || /\s/.test(trimmed[i]!)) {
      return { ok: false, reason: 'whitespace_or_control' };
    }
  }
  if (trimmed.includes('://')) {
    const rest = trimmed.startsWith('http://localhost:')
      ? trimmed.slice('http://localhost:'.length)
      : trimmed.startsWith('http://127.0.0.1:')
        ? trimmed.slice('http://127.0.0.1:'.length)
        : null;
    if (!rest) {
      return { ok: false, reason: 'invalid_callback_url' };
    }
    const slashIdx = rest.indexOf('/');
    if (slashIdx <= 0) {
      return { ok: false, reason: 'invalid_callback_url' };
    }
    const portStr = rest.slice(0, slashIdx);
    const pathAndQuery = rest.slice(slashIdx);
    const port = Number(portStr);
    if (
      !/^\d+$/.test(portStr) ||
      portStr.includes('@') ||
      !Number.isInteger(port) ||
      port < 1 ||
      port > 65535
    ) {
      return { ok: false, reason: 'invalid_callback_url' };
    }
    if (!pathAndQuery.includes('/auth/callback') && !pathAndQuery.includes('code=')) {
      return { ok: false, reason: 'invalid_callback_url' };
    }
    return { ok: true, value: trimmed };
  }
  if (trimmed.length < 4 || !/^[A-Za-z0-9._~+/=\-:@%#]+$/.test(trimmed)) {
    return { ok: false, reason: 'invalid_characters' };
  }
  return { ok: true, value: trimmed };
}

export function sanitizeExternalAuthUrl(raw?: string | null): string | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || trimmed.length > 2048) return null;
  for (let i = 0; i < trimmed.length; i += 1) {
    const code = trimmed.charCodeAt(i);
    if (code <= 0x20 || code === 0x7f) return null;
  }
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol === 'https:') {
      return parsed.toString();
    }
    if (
      parsed.protocol === 'http:' &&
      (parsed.hostname === 'localhost' || parsed.hostname === '127.0.0.1')
    ) {
      return parsed.toString();
    }
    return null;
  } catch {
    return null;
  }
}

export function formatHarnessDisplayName(harness: string): string {
  const normalized = harness.trim().toLowerCase();
  switch (normalized) {
    case 'codex':
      return 'Codex';
    case 'agy':
      return 'Antigravity';
    case 'omp':
      return 'Oh My Pi';
    case 'opencode':
      return 'OpenCode';
    case 'claude':
      return 'Claude Code';
    default:
      return normalized
        ? `${normalized.charAt(0).toUpperCase()}${normalized.slice(1)}`
        : '';
  }
}

export function harnessSupportsApiKey(harness: string): boolean {
  return harness.trim().toLowerCase() !== 'agy';
}

function loginStatusIndicatorKind(
  status: WorkerLoginSession['status'],
): 'succeeded' | 'failed' | 'in-progress' | 'pending' {
  if (status === 'completed') return 'succeeded';
  if (status === 'failed' || status === 'cancelled') return 'failed';
  if (status === 'running') return 'in-progress';
  return 'pending';
}

interface FieldLabelWithTooltipProps {
  label: string;
  tooltip: string;
}

function FieldLabelWithTooltip({ label, tooltip }: FieldLabelWithTooltipProps): JSX.Element {
  return (
    <div className="cb-connect-field-head">
      <span className="cb-connect-field-label" aria-hidden="true">
        {label}
      </span>
      <Tooltip align="top" label={tooltip}>
        <button type="button" className="cb-connect-info-trigger">
          <Information size={16} />
        </button>
      </Tooltip>
    </div>
  );
}

export function WebCliLoginModal({
  workerAddress,
  harness,
  initialLabel,
  reloginSlotId,
  initialSession = null,
  onClose,
  onCompleted,
}: WebCliLoginModalProps): JSX.Element {
  const {
    theme,
    viewer,
    peeringEnabled,
    identities,
    workerResources,
    workerAccounts,
    teams,
    startWorkerLoginSession,
    getWorkerLoginSession,
    submitWorkerLoginSession,
    cancelWorkerLoginSession,
    updateWorkerAccountSlot,
    subscribeWorkerLoginUpdates,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const localSite = useMemo(() => {
    const parsed = parseIdentityAddress(viewer);
    const viewerId = identities.find(
      (id) => id.address === viewer || id.address === parsed.canonical,
    );
    return viewerId?.site || parsed.site || '';
  }, [identities, viewer]);

  const localWorkers = useMemo(() => {
    const filtered = localSite
      ? workerResources.filter((w) => w.site === localSite)
      : workerResources;
    if (filtered.some((w) => w.address === workerAddress)) {
      return filtered;
    }
    const matching = workerResources.find((w) => w.address === workerAddress);
    return matching ? [matching, ...filtered] : filtered;
  }, [localSite, workerAddress, workerResources]);

  const localTeams = useMemo(
    () => (localSite ? teams.filter((tm) => tm.siteId === localSite) : teams),
    [localSite, teams],
  );

  const existingSlot = useMemo(
    () =>
      reloginSlotId
        ? (workerAccounts.find((s) => s.id === reloginSlotId) ?? null)
        : null,
    [reloginSlotId, workerAccounts],
  );

  const [stepIndex, setStepIndex] = useState<0 | 1 | 2>(() => {
    if (!initialSession) return 0;
    return initialSession.status === 'completed' ? 2 : 1;
  });
  const [selectedWorkerAddr, setSelectedWorkerAddr] = useState<string>(
    initialSession?.workerAddress || workerAddress,
  );
  const [connectionLabel, setConnectionLabel] = useState<string>(
    initialSession?.committedSlot?.label ||
      initialSession?.label ||
      initialLabel ||
      existingSlot?.label ||
      '',
  );
  const [authMethod, setAuthMethod] = useState<WorkerLoginAuthMethod>(
    initialSession?.authMethod ?? 'oauth',
  );
  const [ompProvider, setOmpProvider] = useState<'anthropic' | 'openai' | 'google'>('anthropic');
  const [apiKeyInput, setApiKeyInput] = useState<string>('');
  const [oauthCodeInput, setOauthCodeInput] = useState<string>('');
  const [oauthInputError, setOauthInputError] = useState<string | null>(null);
  const [copiedCode, setCopiedCode] = useState<string | null>(null);

  const [localPolicy, setLocalPolicy] = useState<SlotLocalPolicy>(
    initialSession?.committedSlot?.localPolicy ??
      existingSlot?.localPolicy ??
      'allow_borrow',
  );
  const [selectedTeamIds, setSelectedTeamIds] = useState<string[]>(() => {
    if (initialSession?.committedSlot) return initialSession.committedSlot.teamIds;
    if (existingSlot) return existingSlot.teamIds;
    return localTeams[0] ? [localTeams[0].id] : [];
  });
  const [externalPolicy, setExternalPolicy] = useState<SlotExternalPolicy>(
    initialSession?.committedSlot?.externalPolicy ??
      existingSlot?.externalPolicy ??
      'local_only',
  );

  const [session, setSession] = useState<WorkerLoginSession | null>(initialSession);
  const [committedSlot, setCommittedSlot] = useState<WorkerAccountSlot | null>(
    initialSession?.committedSlot ?? null,
  );
  const [error, setError] = useState<string | null>(initialSession?.error ?? null);
  const [busy, setBusy] = useState<boolean>(false);

  const completedNotifiedRef = useRef<boolean>(false);

  const selectedWorker = useMemo(
    () => localWorkers.find((w) => w.address === selectedWorkerAddr) ?? null,
    [localWorkers, selectedWorkerAddr],
  );
  const effectiveHarness =
    session?.harness || selectedWorker?.harness || harness || 'codex';
  const canUseApiKey = harnessSupportsApiKey(effectiveHarness);
  const effectiveAuthMethod: WorkerLoginAuthMethod =
    canUseApiKey ? authMethod : 'oauth';

  const sessionId = session?.id ?? null;
  const sessionStatus = session?.status ?? 'pending';
  const isSessionActive =
    Boolean(sessionId) && (sessionStatus === 'pending' || sessionStatus === 'running');

  const notifyCompletedOnce = useCallback(
    (slot: WorkerAccountSlot) => {
      if (!completedNotifiedRef.current) {
        completedNotifiedRef.current = true;
        onCompleted?.(slot);
      }
    },
    [onCompleted],
  );

  const applySessionUpdate = useCallback((next: WorkerLoginSession) => {
    setSession(next);
    if (next.error) {
      setError(next.error);
    }
    if (next.status === 'completed' && next.committedSlot) {
      const slot = next.committedSlot;
      setCommittedSlot(slot);
      setConnectionLabel((prev) => prev.trim() || slot.label);
      setLocalPolicy(slot.localPolicy);
      setSelectedTeamIds(slot.teamIds);
      setExternalPolicy(slot.externalPolicy);
      setError(null);
      setStepIndex(2);
    }
  }, []);

  useEffect(() => {
    if (!sessionId) return;
    return subscribeWorkerLoginUpdates((updated) => {
      if (updated.id === sessionId) {
        applySessionUpdate(updated);
      }
    });
  }, [applySessionUpdate, sessionId, subscribeWorkerLoginUpdates]);

  useEffect(() => {
    if (!sessionId || !isSessionActive) return;
    let active = true;
    const timer = setInterval(() => {
      void getWorkerLoginSession(sessionId).then((res) => {
        if (!active) return;
        if (res.session) {
          applySessionUpdate(res.session);
        }
      });
    }, 400);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, [applySessionUpdate, getWorkerLoginSession, isSessionActive, sessionId]);

  const startOAuthSession = useCallback(async () => {
    setError(null);
    setOauthCodeInput('');
    setOauthInputError(null);
    setBusy(true);
    const res = await startWorkerLoginSession({
      workerAddress: selectedWorkerAddr,
      authMethod: 'oauth',
      label: connectionLabel.trim() || undefined,
      reloginSlotId: reloginSlotId || undefined,
      localPolicy,
      teamIds: localPolicy === 'allow_team' ? selectedTeamIds : undefined,
    });
    setBusy(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    if (res.session) {
      setStepIndex(res.session.status === 'completed' ? 2 : 1);
      applySessionUpdate(res.session);
    }
  }, [
    applySessionUpdate,
    connectionLabel,
    localPolicy,
    reloginSlotId,
    selectedTeamIds,
    selectedWorkerAddr,
    startWorkerLoginSession,
  ]);

  const handleStep1Next = async (): Promise<void> => {
    if (!selectedWorkerAddr) return;
    setError(null);
    if (effectiveAuthMethod === 'api_key') {
      setStepIndex(1);
      return;
    }
    await startOAuthSession();
  };

  const handleStep2Back = async (): Promise<void> => {
    setError(null);
    setOauthInputError(null);
    if (sessionId && isSessionActive) {
      setBusy(true);
      await cancelWorkerLoginSession(sessionId);
      setBusy(false);
    }
    setSession(null);
    setStepIndex(0);
  };

  const handleSubmitApiKey = async (): Promise<void> => {
    const cleanKey = apiKeyInput.trim();
    if (!cleanKey) return;
    setError(null);
    setBusy(true);
    const res = await startWorkerLoginSession({
      workerAddress: selectedWorkerAddr,
      authMethod: 'api_key',
      apiKey: cleanKey,
      provider: effectiveHarness.toLowerCase() === 'omp' ? ompProvider : undefined,
      label: connectionLabel.trim() || undefined,
      reloginSlotId: reloginSlotId || undefined,
      localPolicy,
      teamIds: localPolicy === 'allow_team' ? selectedTeamIds : undefined,
    });
    setBusy(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    setApiKeyInput('');
    if (res.session) {
      applySessionUpdate(res.session);
    }
  };

  const handleSubmitOAuthVerification = async (): Promise<void> => {
    if (!sessionId || !isSessionActive) return;
    const challenge = session?.challenge;
    const needsCode =
      challenge?.awaitingCode || challenge?.phase === 'oauth_code' || Boolean(oauthCodeInput.trim());

    setError(null);
    setOauthInputError(null);

    if (needsCode) {
      const check = validateOAuthCodeOrCallbackInput(oauthCodeInput);
      if (!check.ok) {
        const msg =
          check.reason === 'whitespace_or_control'
            ? t('webLoginOAuthCodeInvalidWhitespace')
            : check.reason === 'invalid_callback_url'
              ? t('webLoginOAuthCodeInvalidUrl')
              : t('webLoginOAuthCodeInvalidChars');
        setOauthInputError(msg);
        return;
      }
      setBusy(true);
      const res = await submitWorkerLoginSession(sessionId, { code: check.value });
      setBusy(false);
      if (res.error) {
        setError(res.error);
      } else if (res.session) {
        setOauthCodeInput('');
        applySessionUpdate(res.session);
      }
      return;
    }

    setBusy(true);
    const res = await submitWorkerLoginSession(sessionId, { confirm: true });
    setBusy(false);
    if (res.error) {
      setError(res.error);
    } else if (res.session) {
      applySessionUpdate(res.session);
    }
  };

  const handleFinishConnect = async (): Promise<void> => {
    if (!committedSlot) {
      onClose();
      return;
    }
    setError(null);
    const nextLabel = connectionLabel.trim() || committedSlot.label;
    const nextTeams = localPolicy === 'allow_team' ? selectedTeamIds : [];
    const patch: UpdateWorkerAccountSlotPatch = {};
    let hasChanges = false;

    if (nextLabel !== committedSlot.label) {
      patch.label = nextLabel;
      hasChanges = true;
    }
    if (localPolicy !== committedSlot.localPolicy) {
      patch.localPolicy = localPolicy;
      hasChanges = true;
    }
    if (
      localPolicy === 'allow_team' &&
      JSON.stringify([...nextTeams].sort()) !==
        JSON.stringify([...committedSlot.teamIds].sort())
    ) {
      patch.teamIds = nextTeams;
      hasChanges = true;
    }
    if (peeringEnabled && externalPolicy !== committedSlot.externalPolicy) {
      patch.externalPolicy = externalPolicy;
      if (externalPolicy === 'local_only') {
        patch.delegations = [];
      }
      hasChanges = true;
    }

    if (!hasChanges) {
      notifyCompletedOnce(committedSlot);
      onClose();
      return;
    }

    setBusy(true);
    const res = await updateWorkerAccountSlot(committedSlot.id, patch);
    setBusy(false);
    if (res.error) {
      setError(res.error);
      return;
    }
    const finalSlot = res.slot ?? committedSlot;
    setCommittedSlot(finalSlot);
    notifyCompletedOnce(finalSlot);
    onClose();
  };

  const handleCancelOrClose = async (): Promise<void> => {
    if (sessionId && isSessionActive) {
      await cancelWorkerLoginSession(sessionId);
    } else if (committedSlot) {
      notifyCompletedOnce(committedSlot);
    }
    onClose();
  };

  const handleCopyCode = (code: string): void => {
    if (typeof navigator !== 'undefined' && navigator.clipboard?.writeText) {
      void navigator.clipboard.writeText(code).catch(() => {});
    }
    setCopiedCode(code);
    setTimeout(() => {
      setCopiedCode((prev) => (prev === code ? null : prev));
    }, 2000);
  };

  const handleToggleTeam = (teamId: string): void => {
    setSelectedTeamIds((prev) =>
      prev.includes(teamId) ? prev.filter((id) => id !== teamId) : [...prev, teamId],
    );
  };

  const challenge = session?.challenge ?? null;
  const safeAuthUrl = useMemo(
    () => sanitizeExternalAuthUrl(challenge?.authUrl),
    [challenge?.authUrl],
  );
  const deviceCode = challenge?.deviceCode?.trim() || null;
  const requiresOAuthCode =
    Boolean(challenge?.awaitingCode) || challenge?.phase === 'oauth_code';

  const statusText =
    sessionStatus === 'completed'
      ? t('webLoginStatusCompleted')
      : sessionStatus === 'failed'
        ? t('webLoginStatusFailed')
        : sessionStatus === 'cancelled'
          ? t('webLoginStatusCancelled')
          : challenge?.phase === 'verifying' || challenge?.codeSubmitted
            ? t('webLoginStatusVerifying')
            : sessionStatus === 'running'
              ? t('webLoginStatusRunning')
              : t('webLoginStatusPending');

  const harnessTitle = formatHarnessDisplayName(effectiveHarness);
  const sidebarTitle = harnessTitle
    ? t('webLoginTitle', { harness: harnessTitle })
    : t('webLoginTitleFallback');
  const isReloginFlow = Boolean(session?.isRelogin || reloginSlotId);
  const carbonTheme = theme === 'dark' ? 'g100' : 'white';

  const renderStep1 = (): ReactNode => (
    <>
      <div className="cb-connect-step-header">
        <h3 className="cb-connect-step-title">{t('webLoginStep1Title')}</h3>
        <p className="cb-connect-step-desc">{t('webLoginStep1Desc')}</p>
      </div>

      <Layer>
        <div className="cb-connect-fields">
          {localWorkers.length > 0 ? (
            <div className="cb-connect-field">
              <FieldLabelWithTooltip
                label={t('webLoginWorkerLabel')}
                tooltip={t('webLoginWorkerTooltip')}
              />
              <Select
                id="cb-connect-worker"
                hideLabel
                labelText={t('webLoginWorkerLabel')}
                value={selectedWorkerAddr}
                disabled={isReloginFlow}
                onChange={(e) => {
                  const nextAddr = e.target.value;
                  setSelectedWorkerAddr(nextAddr);
                  const nextWorker = localWorkers.find((w) => w.address === nextAddr);
                  if (nextWorker && !harnessSupportsApiKey(nextWorker.harness)) {
                    setAuthMethod('oauth');
                  }
                }}
              >
                {localWorkers.map((w) => (
                  <SelectItem
                    key={w.address}
                    value={w.address}
                    text={`${w.name} (${w.harness}@${w.site})`}
                  />
                ))}
              </Select>
            </div>
          ) : null}

          <div className="cb-connect-field">
            <FieldLabelWithTooltip
              label={t('webLoginConfigNameLabel')}
              tooltip={t('webLoginConfigNameTooltip')}
            />
            <TextInput
              id="cb-connect-name"
              hideLabel
              labelText={t('webLoginConfigNameLabel')}
              placeholder={t('webLoginConfigNamePlaceholder')}
              value={connectionLabel}
              onChange={(e) => setConnectionLabel(e.target.value)}
            />
          </div>

          <div className="cb-connect-field">
            <FieldLabelWithTooltip
              label={t('webLoginAuthMethodLabel')}
              tooltip={t('webLoginAuthMethodTooltip')}
            />
            <Select
              id="cb-connect-auth-method"
              hideLabel
              labelText={t('webLoginAuthMethodLabel')}
              value={effectiveAuthMethod}
              disabled={!canUseApiKey}
              onChange={(e) =>
                setAuthMethod(e.target.value === 'api_key' ? 'api_key' : 'oauth')
              }
            >
              <SelectItem value="oauth" text={t('webLoginAuthMethodOAuth')} />
              {canUseApiKey ? (
                <SelectItem value="api_key" text={t('webLoginAuthMethodApiKey')} />
              ) : null}
            </Select>
          </div>

          {effectiveAuthMethod === 'api_key' &&
          effectiveHarness.toLowerCase() === 'omp' ? (
            <div className="cb-connect-field">
              <FieldLabelWithTooltip
                label={t('webLoginProviderLabel')}
                tooltip={t('webLoginProviderTooltip')}
              />
              <Select
                id="cb-connect-provider"
                hideLabel
                labelText={t('webLoginProviderLabel')}
                value={ompProvider}
                onChange={(e) =>
                  setOmpProvider(
                    e.target.value === 'openai' || e.target.value === 'google'
                      ? e.target.value
                      : 'anthropic',
                  )
                }
              >
                <SelectItem value="anthropic" text={t('webLoginProviderAnthropic')} />
                <SelectItem value="openai" text={t('webLoginProviderOpenAI')} />
                <SelectItem value="google" text={t('webLoginProviderGoogle')} />
              </Select>
            </div>
          ) : null}
        </div>
      </Layer>
    </>
  );

  const renderStep2 = (): ReactNode => {
    if (effectiveAuthMethod === 'api_key') {
      return (
        <>
          <div className="cb-connect-step-header">
            <h3 className="cb-connect-step-title">{t('webLoginStep2Title')}</h3>
            <p className="cb-connect-step-desc">{t('webLoginStep2DescApiKey')}</p>
          </div>

          {isSessionActive ? (
            <div className="cb-connect-status-row">
              <IconIndicator kind="in-progress" label={t('webLoginStatusVerifying')} />
            </div>
          ) : null}

          <Layer>
            <div className="cb-connect-fields">
              <div className="cb-connect-field">
                <FieldLabelWithTooltip
                  label={t('webLoginApiTokenLabel')}
                  tooltip={t('webLoginApiTokenTooltip')}
                />
                <PasswordInput
                  id="cb-connect-api-token"
                  hideLabel
                  labelText={t('webLoginApiTokenLabel')}
                  placeholder={t('webLoginApiTokenPlaceholder')}
                  showPasswordLabel={t('webLoginShowPasswordLabel')}
                  hidePasswordLabel={t('webLoginHidePasswordLabel')}
                  value={apiKeyInput}
                  disabled={busy || isSessionActive}
                  onChange={(e) => setApiKeyInput(e.target.value)}
                  data-testid="web-login-api-token-input"
                />
              </div>
            </div>
          </Layer>
        </>
      );
    }

    return (
      <>
        <div className="cb-connect-step-header">
          <h3 className="cb-connect-step-title">{t('webLoginStep2Title')}</h3>
          <p className="cb-connect-step-desc">{t('webLoginStep2DescOAuth')}</p>
        </div>

        <div className="cb-connect-status-row" data-testid="web-login-status-row">
          <IconIndicator
            kind={loginStatusIndicatorKind(sessionStatus)}
            label={statusText}
          />
          {(sessionStatus === 'failed' || sessionStatus === 'cancelled') && !busy ? (
            <Button
              kind="tertiary"
              size="sm"
              renderIcon={Renew}
              onClick={() => void startOAuthSession()}
              data-testid="web-login-retry-btn"
            >
              {t('webLoginRetryBtn')}
            </Button>
          ) : null}
        </div>

        {(safeAuthUrl || deviceCode || requiresOAuthCode) ? (
          <div
            className="cb-connect-challenge-card"
            data-testid="web-login-challenge-card"
          >
            {safeAuthUrl ? (
              <div className="cb-connect-challenge-block">
                <FieldLabelWithTooltip
                  label={t('webLoginAuthUrlLabel')}
                  tooltip={t('webLoginAuthUrlTooltip')}
                />
                <div>
                  <Button
                    as="a"
                    href={safeAuthUrl}
                    target="_blank"
                    rel="noopener noreferrer"
                    kind="tertiary"
                    size="md"
                    renderIcon={Launch}
                    data-testid="web-login-open-url-btn"
                  >
                    {t('webLoginOpenBrowserBtn')}
                  </Button>
                </div>
                <span className="cb-connect-url-preview">{safeAuthUrl}</span>
              </div>
            ) : null}

            {deviceCode ? (
              <div className="cb-connect-challenge-block">
                <FieldLabelWithTooltip
                  label={t('webLoginDeviceCodeLabel')}
                  tooltip={t('webLoginDeviceCodeTooltip')}
                />
                <div className="cb-connect-device-code-row">
                  <span
                    className="cb-connect-device-code-value"
                    data-testid="web-login-device-code"
                  >
                    {deviceCode}
                  </span>
                  <Button
                    kind="ghost"
                    size="sm"
                    renderIcon={copiedCode === deviceCode ? Checkmark : Copy}
                    onClick={() => handleCopyCode(deviceCode)}
                    data-testid="web-login-copy-code-btn"
                  >
                    {copiedCode === deviceCode
                      ? t('webLoginCopiedBtn')
                      : t('webLoginCopyCodeBtn')}
                  </Button>
                </div>
                <span className="cb-modal-helper">{t('webLoginDeviceCodeHint')}</span>
              </div>
            ) : null}

            {requiresOAuthCode ? (
              <Layer>
                <div className="cb-connect-field">
                  <FieldLabelWithTooltip
                    label={t('webLoginOAuthCodeLabel')}
                    tooltip={t('webLoginOAuthCodeTooltip')}
                  />
                  <PasswordInput
                    id="cb-connect-oauth-code"
                    hideLabel
                    labelText={t('webLoginOAuthCodeLabel')}
                    placeholder={t('webLoginOAuthCodePlaceholder')}
                    showPasswordLabel={t('webLoginShowPasswordLabel')}
                    hidePasswordLabel={t('webLoginHidePasswordLabel')}
                    value={oauthCodeInput}
                    invalid={Boolean(oauthInputError)}
                    invalidText={oauthInputError ?? undefined}
                    disabled={!isSessionActive || Boolean(challenge?.codeSubmitted) || busy}
                    onChange={(e) => {
                      setOauthCodeInput(e.target.value);
                      if (oauthInputError) setOauthInputError(null);
                    }}
                    data-testid="web-login-oauth-code-input"
                  />
                </div>
              </Layer>
            ) : null}
          </div>
        ) : null}
      </>
    );
  };

  const renderStep3 = (): ReactNode => (
    <>
      <div className="cb-connect-step-header">
        <h3 className="cb-connect-step-title">{t('webLoginStep3Title')}</h3>
        <p className="cb-connect-step-desc">{t('webLoginStep3Desc')}</p>
      </div>

      {committedSlot ? (
        <div className="cb-connect-verified-card" data-testid="web-login-verified-slot">
          <IconIndicator
            kind="succeeded"
            label={t('webLoginSlotSavedHint', { label: committedSlot.label })}
          />
          <span className="cb-connect-verified-meta">
            {committedSlot.resourceAddress}
          </span>
        </div>
      ) : null}

      <Layer>
        <div className="cb-connect-fields">
          <div className="cb-connect-field">
            <FieldLabelWithTooltip
              label={t('webLoginConfigNameLabel')}
              tooltip={t('webLoginConfigNameTooltip')}
            />
            <TextInput
              id="cb-connect-final-name"
              hideLabel
              labelText={t('webLoginConfigNameLabel')}
              value={connectionLabel}
              onChange={(e) => setConnectionLabel(e.target.value)}
            />
          </div>

          <div className="cb-connect-field">
            <FieldLabelWithTooltip
              label={t('workerAccountsLocalPolicyLabel')}
              tooltip={t('webLoginLocalPolicyTooltip')}
            />
            <Select
              id="cb-connect-local-policy"
              hideLabel
              labelText={t('workerAccountsLocalPolicyLabel')}
              value={localPolicy}
              onChange={(e) => setLocalPolicy(e.target.value as SlotLocalPolicy)}
            >
              <SelectItem
                value="owner_only"
                text={t('workerAccountsPolicyOwnerOnly')}
              />
              <SelectItem
                value="allow_borrow"
                text={t('workerAccountsPolicyAllowBorrow')}
              />
              <SelectItem
                value="allow_team"
                text={t('workerAccountsPolicyAllowTeam')}
              />
              <SelectItem
                value="allow_global"
                text={t('workerAccountsPolicyAllowGlobal')}
              />
            </Select>
          </div>

          {localPolicy === 'allow_team' ? (
            <div className="cb-connect-field">
              <span className="cb-connect-field-label">
                {t('workerAccountsTeamsLabel')}
              </span>
              {localTeams.length === 0 ? (
                <span className="cb-modal-helper">
                  {t('workerAccountsNoTeamsHint')}
                </span>
              ) : (
                <div className="cb-connect-team-list">
                  {localTeams.map((team) => (
                    <Checkbox
                      key={team.id}
                      id={`cb-connect-team-${team.id}`}
                      labelText={team.name}
                      checked={selectedTeamIds.includes(team.id)}
                      onChange={() => handleToggleTeam(team.id)}
                    />
                  ))}
                </div>
              )}
            </div>
          ) : null}

          {peeringEnabled ? (
            <div className="cb-connect-field">
              <FieldLabelWithTooltip
                label={t('workerAccountsExternalPolicyLabel')}
                tooltip={t('webLoginExternalPolicyTooltip')}
              />
              <Select
                id="cb-connect-external-policy"
                hideLabel
                labelText={t('workerAccountsExternalPolicyLabel')}
                value={externalPolicy}
                onChange={(e) =>
                  setExternalPolicy(e.target.value as SlotExternalPolicy)
                }
              >
                <SelectItem
                  value="local_only"
                  text={t('workerAccountsExternalLocalOnly')}
                />
                <SelectItem
                  value="share_control"
                  text={t('workerAccountsExternalShareControl')}
                />
              </Select>
            </div>
          ) : null}
        </div>
      </Layer>
    </>
  );

  const renderFooterButtons = (): ReactNode => {
    if (stepIndex === 0) {
      return (
        <>
          <Button
            kind="secondary"
            onClick={() => void handleCancelOrClose()}
            disabled={busy}
          >
            {t('webLoginCancelBtn')}
          </Button>
          <Button
            kind="primary"
            onClick={() => void handleStep1Next()}
            disabled={busy || !selectedWorkerAddr}
            data-testid="web-login-next-btn"
          >
            {t('webLoginNextBtn')}
          </Button>
        </>
      );
    }

    if (stepIndex === 1) {
      if (effectiveAuthMethod === 'api_key') {
        return (
          <>
            <Button
              kind="secondary"
              onClick={() => void handleStep2Back()}
              disabled={busy || isSessionActive}
              data-testid="web-login-back-btn"
            >
              {t('webLoginBackBtn')}
            </Button>
            <Button
              kind="primary"
              onClick={() => void handleSubmitApiKey()}
              disabled={busy || isSessionActive || !apiKeyInput.trim()}
              data-testid="web-login-verify-btn"
            >
              {busy || isSessionActive
                ? t('webLoginVerifyingBtn')
                : t('webLoginNextBtn')}
            </Button>
          </>
        );
      }

      const canVerifyOAuth =
        isSessionActive &&
        !challenge?.codeSubmitted &&
        !busy &&
        (!requiresOAuthCode || Boolean(oauthCodeInput.trim()));

      return (
        <>
          <Button
            kind="secondary"
            onClick={() => void handleStep2Back()}
            disabled={busy}
            data-testid="web-login-back-btn"
          >
            {t('webLoginBackBtn')}
          </Button>
          <Button
            kind="primary"
            onClick={() => void handleSubmitOAuthVerification()}
            disabled={!canVerifyOAuth}
            data-testid="web-login-verify-btn"
          >
            {busy || challenge?.codeSubmitted
              ? t('webLoginVerifyingBtn')
              : t('webLoginVerifyBtn')}
          </Button>
        </>
      );
    }

    return (
      <>
        <Button
          kind="secondary"
          onClick={() => void handleCancelOrClose()}
          disabled={busy}
        >
          {tc('close')}
        </Button>
        <Button
          kind="primary"
          onClick={() => void handleFinishConnect()}
          disabled={busy}
          data-testid="web-login-connect-btn"
        >
          {t('webLoginConnectBtn')}
        </Button>
      </>
    );
  };

  const modalNode = (
    <Theme theme={carbonTheme}>
      <ComposedModal
        open
        size="lg"
        isFullWidth
        className="cb-stacked-modal"
        containerClassName="cb-connect-modal-container"
        preventCloseOnClickOutside={isSessionActive || busy}
        onClose={() => {
          void handleCancelOrClose();
          return false;
        }}
        data-testid="web-cli-login-modal"
      >
        <ModalBody className="cb-connect-modal-body">
          <div className="cb-connect-shell">
            <aside className="cb-connect-sidebar" data-testid="web-login-sidebar">
              <div className="cb-connect-sidebar-header">
                <h2 className="cb-connect-sidebar-title">{sidebarTitle}</h2>
                <div className="cb-connect-setup-time">
                  <Time size={16} />
                  <span>{t('webLoginSetupTime')}</span>
                </div>
                <div className="cb-connect-sidebar-badges">
                  <Tag size="sm" type="purple">
                    {effectiveHarness}
                  </Tag>
                  {isReloginFlow ? (
                    <Tag size="sm" type="blue">
                      {t('webLoginReloginBadge')}
                    </Tag>
                  ) : null}
                </div>
              </div>

              <ProgressIndicator
                vertical
                currentIndex={stepIndex}
                className="cb-connect-progress"
              >
                <ProgressStep
                  label={t('webLoginStep1Label')}
                  complete={stepIndex > 0}
                  current={stepIndex === 0}
                />
                <ProgressStep
                  label={t('webLoginStep2Label')}
                  complete={stepIndex > 1}
                  current={stepIndex === 1}
                  invalid={Boolean(error && stepIndex === 1)}
                  disabled={stepIndex < 1}
                />
                <ProgressStep
                  label={t('webLoginStep3Label')}
                  complete={false}
                  current={stepIndex === 2}
                  invalid={Boolean(error && stepIndex === 2)}
                  disabled={stepIndex < 2}
                />
              </ProgressIndicator>
            </aside>

            <div className="cb-connect-main">
              <div className="cb-connect-close-bar">
                <Button
                  kind="ghost"
                  size="md"
                  hasIconOnly
                  renderIcon={Close}
                  iconDescription={tc('close')}
                  onClick={() => void handleCancelOrClose()}
                  data-testid="web-login-close-btn"
                />
              </div>

              <div className="cb-connect-content">
                {stepIndex === 0
                  ? renderStep1()
                  : stepIndex === 1
                    ? renderStep2()
                    : renderStep3()}

                {error ? (
                  <InlineNotification
                    kind="error"
                    lowContrast
                    hideCloseButton
                    title={error}
                  />
                ) : null}
              </div>

              <ModalFooter className="cb-connect-footer">
                {renderFooterButtons()}
              </ModalFooter>
            </div>
          </div>
        </ModalBody>
      </ComposedModal>
    </Theme>
  );

  if (typeof document !== 'undefined' && document.body) {
    return createPortal(modalNode, document.body);
  }
  return modalNode;
}
