import { useEffect, useState, type FormEvent, type JSX } from 'react';
import {
  Button,
  Column,
  Form,
  GlobalTheme,
  Grid,
  InlineNotification,
  Loading,
  Stack,
  TextInput,
  Theme,
  Tile,
} from '@carbon/react';
import { ArrowRight } from '@carbon/icons-react';
import { useBrowserTheme } from '../../lib/browserPreferences';
import { useSliceT } from '../../i18n';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { oauthStartUrl } from './oauth';
import './sign-in.scss';

export const USER_ID_PATTERN = /^[A-Za-z0-9._-]{1,128}$/;

export function isValidUserId(raw: string): boolean {
  return USER_ID_PATTERN.test(raw.trim());
}

function useAuthTheme() {
  return useBrowserTheme('auto') === 'dark' ? 'g100' : 'g10';
}

export interface BootScreenProps {
  reconnecting: boolean;
  errorMessage: string | null;
  onRetry: () => void;
}

export function BootScreen({ reconnecting, errorMessage, onRetry }: BootScreenProps): JSX.Element {
  const ts = useSliceT(SHELL_MESSAGES);
  const theme = useAuthTheme();
  return (
    <GlobalTheme theme={theme}>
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
  const theme = useAuthTheme();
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
    <GlobalTheme theme={theme}>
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

const reliefRows = [
  ['bar', 'pill', 'disc', 'pill', 'disc'],
  ['disc', 'bar', 'pill', 'disc', 'pill'],
  ['pill', 'disc', 'disc', 'bar', 'pill'],
  ['bar', 'disc', 'pill', 'disc', 'bar'],
  ['pill', 'bar', 'disc', 'pill', 'disc'],
  ['disc', 'pill', 'disc', 'pill', 'bar'],
];

function isPlainAuthChallenge(message?: string): boolean {
  const trimmed = message?.trim() ?? '';
  return (
    !trimmed ||
    trimmed === '{}' ||
    trimmed === 'HTTP 401' ||
    trimmed === 'Unauthorized' ||
    trimmed === 'Missing X-Auth-Issuer / X-Auth-Subject'
  );
}

export function UnauthorizedScreen({ message }: UnauthorizedScreenProps): JSX.Element {
  const ts = useSliceT(SHELL_MESSAGES);
  const theme = useAuthTheme();
  const [banner, setBanner] = useState('');
  useEffect(() => {
    const controller = new AbortController();
    // Keep the sign-in link usable even if an older server lacks this endpoint.
    void fetch('/studio-banner.json', { signal: controller.signal, cache: 'no-store' })
      .then((response) => response.ok ? response.json() : null)
      .then((data) => {
        if (typeof data?.studioBanner === 'string') setBanner(data.studioBanner.trim());
      })
      .catch(() => {});
    return () => controller.abort();
  }, []);

  // A plain challenge is the normal entry point. Keep specific session errors visible.
  const trimmedMessage = message?.trim() ?? '';
  const showMessage = !isPlainAuthChallenge(trimmedMessage);

  return (
    <Theme
      as="main"
      theme={theme}
      className="cb-auth-screen cb-sign-in"
      data-studio-settled="true"
    >
      <Grid fullWidth className="cb-sign-in__grid">
        <Column sm={4} md={8} lg={6} className="cb-sign-in__panel">
          <Tile className="cb-sign-in__tile">
            <Stack gap={7}>
              <img src="/icon.svg" alt="" width="48" height="48" />
              <Stack gap={4}>
                <h1>{banner || ts('authUnauthorizedTitle')}</h1>
                <p>{ts('authUnauthorizedDefaultMsg')}</p>
                {showMessage && <p role="status">{trimmedMessage}</p>}
              </Stack>
              <Button as="a" href={oauthStartUrl()} kind="primary" size="xl" renderIcon={ArrowRight}>
                {ts('authSignInBtn')}
              </Button>
            </Stack>
          </Tile>
        </Column>
        <Column sm={4} md={8} lg={10} className="cb-sign-in__relief" aria-hidden="true">
          {reliefRows.map((row, index) => (
            <div className="cb-sign-in__row" key={index}>
              {row.map((shape, i) => (
                <span className={`cb-sign-in__${shape}`} key={i} />
              ))}
            </div>
          ))}
        </Column>
      </Grid>
    </Theme>
  );
}
