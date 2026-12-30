import { reloadStudio } from '../lib/reloadStudio';
import { Component } from 'react';
import type { ErrorInfo, JSX, ReactNode } from 'react';
import { Button, GlobalTheme, InlineNotification, Stack, Tile } from '@carbon/react';
import { useOptionalI18n } from '../i18n';
import { COMMON_MESSAGES } from '../i18n/common';
import { SHELL_MESSAGES } from '../i18n/shellMessages';

function ErrorFallback({ message }: { message: string }): JSX.Element {
  const i18n = useOptionalI18n();
  const locale = i18n?.locale ?? 'en';
  const title = SHELL_MESSAGES[locale].errorBoundaryTitle;
  const desc = SHELL_MESSAGES[locale].errorBoundaryDesc;
  const reloadLabel = SHELL_MESSAGES[locale].errorBoundaryReloadBtn;
  const theme =
    typeof document !== 'undefined' && document.documentElement.dataset.theme === 'dark'
      ? 'g100'
      : 'g10';

  return (
    <GlobalTheme theme={theme}>
      <div className="gl-auth-screen cb-auth-screen" role="alert">
        <Tile className="cb-auth-tile">
          <Stack gap={5}>
            <h1 className="cb-auth-heading">{title}</h1>
            <p className="cb-auth-subtitle">{message || desc}</p>
            <Button type="button" onClick={reloadStudio}>
              {reloadLabel}
            </Button>
          </Stack>
        </Tile>
      </div>
    </GlobalTheme>
  );
}

export interface AppErrorBoundaryProps {
  children: ReactNode;
}

interface AppErrorBoundaryState {
  error: Error | null;
}

export class AppErrorBoundary extends Component<AppErrorBoundaryProps, AppErrorBoundaryState> {
  override state: AppErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): AppErrorBoundaryState {
    return { error };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error('Chobits Studio crashed while rendering:', error, info);
  }

  override render(): ReactNode {
    if (this.state.error) {
      return <ErrorFallback message={this.state.error.message} />;
    }
    return this.props.children;
  }
}

interface ScopedErrorFallbackProps {
  message: string;
  label?: string;
  className?: string;
  onRetry: () => void;
  onDismiss?: () => void;
}

function ScopedErrorFallback({
  message,
  label,
  className,
  onRetry,
  onDismiss,
}: ScopedErrorFallbackProps): JSX.Element {
  const i18n = useOptionalI18n();
  const locale = i18n?.locale ?? 'en';
  const msgs = SHELL_MESSAGES[locale];
  const closeLabel = COMMON_MESSAGES[locale].close;

  return (
    <div className={className ? `${className} cb-scoped-error` : 'cb-scoped-error'} role="alert">
      <div className="cb-scoped-error-inner">
        <InlineNotification
          kind="error"
          lowContrast
          hideCloseButton
          title={label || msgs.panelErrorBoundaryTitle}
          subtitle={message || msgs.panelErrorBoundaryDesc}
        />
        <div className="cb-scoped-error-actions">
          <Button type="button" kind="tertiary" size="sm" onClick={onRetry}>
            {msgs.panelErrorBoundaryRetryBtn}
          </Button>
          <Button type="button" kind="secondary" size="sm" onClick={reloadStudio}>
            {msgs.errorBoundaryReloadBtn}
          </Button>
          {onDismiss && (
            <Button type="button" kind="ghost" size="sm" onClick={onDismiss}>
              {closeLabel}
            </Button>
          )}
        </div>
      </div>
    </div>
  );
}

export interface ScopedErrorBoundaryProps {
  children: ReactNode;
  resetKey?: string | number;
  label?: string;
  onDismiss?: () => void;
  className?: string;
}

interface ScopedErrorBoundaryState {
  error: Error | null;
  prevResetKey: string | number | undefined;
}

export class ScopedErrorBoundary extends Component<
  ScopedErrorBoundaryProps,
  ScopedErrorBoundaryState
> {
  override state: ScopedErrorBoundaryState = {
    error: null,
    prevResetKey: this.props.resetKey,
  };

  static getDerivedStateFromProps(
    props: ScopedErrorBoundaryProps,
    state: ScopedErrorBoundaryState,
  ): Partial<ScopedErrorBoundaryState> | null {
    if (props.resetKey !== state.prevResetKey) {
      return { error: null, prevResetKey: props.resetKey };
    }
    return null;
  }

  static getDerivedStateFromError(error: Error): Partial<ScopedErrorBoundaryState> {
    return { error };
  }

  override componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error('Chobits Studio panel failed to render:', error, info);
  }

  override render(): ReactNode {
    if (this.state.error) {
      return (
        <ScopedErrorFallback
          message={this.state.error.message}
          label={this.props.label}
          className={this.props.className}
          onRetry={() => this.setState({ error: null })}
          onDismiss={this.props.onDismiss}
        />
      );
    }
    return this.props.children;
  }
}
