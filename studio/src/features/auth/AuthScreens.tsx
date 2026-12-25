import { useState, type FormEvent, type JSX } from 'react';
import {
  Button,
  Form,
  GlobalTheme,
  InlineNotification,
  Loading,
  Stack,
  TextInput,
  Tile,
} from '@carbon/react';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';

export const USER_ID_PATTERN = /^[A-Za-z0-9._-]{1,128}$/;

export function isValidUserId(raw: string): boolean {
  return USER_ID_PATTERN.test(raw.trim());
}

function resolveAuthTheme(): 'white' | 'g100' {
  if (typeof document !== 'undefined' && document.documentElement.dataset.theme === 'dark') {
    return 'g100';
  }
  return 'white';
}

export interface BootScreenProps {
  reconnecting: boolean;
  errorMessage: string | null;
  onRetry: () => void;
}

export function BootScreen({ reconnecting, errorMessage, onRetry }: BootScreenProps): JSX.Element {
  const ts = useSliceT(SHELL_MESSAGES);
  return (
    <GlobalTheme theme={resolveAuthTheme()}>
      <div className="gl-auth-screen cb-auth-screen" data-studio-settled="false">
        <Tile className="cb-auth-tile cb-auth-boot">
          <Loading withOverlay={false} small={false} description={ts('authBootTitle')} />
          <h1 className="cb-auth-heading">{ts('authBootTitle')}</h1>
          {reconnecting && (
            <>
              <p className="cb-auth-subtitle">{ts('authBootReconnectingDesc')}</p>
              {errorMessage && (
                <InlineNotification
                  kind="warning"
                  lowContrast
                  hideCloseButton
                  title={ts('authBootReconnectingDesc')}
                  subtitle={errorMessage}
                />
              )}
              <Button type="button" kind="secondary" size="sm" onClick={onRetry}>
                {ts('authRetryBtn')}
              </Button>
            </>
          )}
        </Tile>
      </div>
    </GlobalTheme>
  );
}

export interface OnboardingScreenProps {
  subject?: string;
  onSubmit: (localName: string, displayName: string) => Promise<string | null>;
}

export function OnboardingScreen({ subject, onSubmit }: OnboardingScreenProps): JSX.Element {
  const ts = useSliceT(SHELL_MESSAGES);
  const [userId, setUserId] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [touched, setTouched] = useState(false);
  const [submitAttempted, setSubmitAttempted] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  const trimmedId = userId.trim();
  const idValid = isValidUserId(trimmedId);
  const showIdInvalid = (touched && trimmedId.length > 0 && !idValid) || (submitAttempted && !idValid);

  const handleSubmit = async (e: FormEvent<HTMLFormElement>) => {
    e.preventDefault();
    setSubmitAttempted(true);
    setError(null);
    if (!idValid) return;
    setBusy(true);
    const err = await onSubmit(trimmedId, displayName.trim());
    setBusy(false);
    if (err) setError(err);
  };

  return (
    <GlobalTheme theme={resolveAuthTheme()}>
      <div className="gl-auth-screen cb-auth-screen" data-studio-settled="true">
        <Tile className="cb-auth-tile">
          <Form onSubmit={handleSubmit}>
            <Stack gap={5}>
              <div>
                <h1 className="cb-auth-heading">{ts('authOnboardTitle')}</h1>
                <p className="cb-auth-subtitle">
                  {ts('authOnboardSubtitle')}
                  {subject ? ` (${subject})` : ''}
                </p>
              </div>
              <TextInput
                id="chobits-onboard-id"
                labelText={ts('authOnboardIdLabel')}
                placeholder={ts('authOnboardIdPlaceholder')}
                helperText={ts('authOnboardIdHelper')}
                invalid={showIdInvalid}
                invalidText={ts('authOnboardIdInvalid')}
                required
                value={userId}
                onChange={(e) => {
                  setUserId(e.target.value);
                  if (error) setError(null);
                }}
                onBlur={() => setTouched(true)}
              />
              <TextInput
                id="chobits-onboard-display"
                labelText={ts('authOnboardDisplayLabel')}
                placeholder={ts('authOnboardDisplayPlaceholder')}
                value={displayName}
                onChange={(e) => setDisplayName(e.target.value)}
              />
              {error && (
                <InlineNotification
                  kind="error"
                  lowContrast
                  hideCloseButton
                  title={ts('authOnboardErrorTitle')}
                  subtitle={error}
                />
              )}
              <Button type="submit" disabled={busy}>
                {busy ? ts('authOnboardSubmitting') : ts('authOnboardSubmit')}
              </Button>
            </Stack>
          </Form>
        </Tile>
      </div>
    </GlobalTheme>
  );
}

export interface UnauthorizedScreenProps {
  message?: string;
}

export function UnauthorizedScreen({ message }: UnauthorizedScreenProps): JSX.Element {
  const ts = useSliceT(SHELL_MESSAGES);
  return (
    <GlobalTheme theme={resolveAuthTheme()}>
      <div className="gl-auth-screen cb-auth-screen" data-studio-settled="true">
        <Tile className="cb-auth-tile">
          <Stack gap={5}>
            <h1 className="cb-auth-heading">{ts('authUnauthorizedTitle')}</h1>
            <p className="cb-auth-subtitle">{message || ts('authUnauthorizedDefaultMsg')}</p>
            <Button type="button" onClick={() => window.location.reload()}>
              {ts('authReloadBtn')}
            </Button>
          </Stack>
        </Tile>
      </div>
    </GlobalTheme>
  );
}
