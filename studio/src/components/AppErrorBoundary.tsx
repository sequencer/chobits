import { Component } from 'react';
import type { ErrorInfo, JSX, ReactNode } from 'react';
import { Button, GlobalTheme, Stack, Tile } from '@carbon/react';
import { useOptionalI18n } from '../i18n';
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
      : 'white';

  return (
    <GlobalTheme theme={theme}>
      <div className="gl-auth-screen cb-auth-screen" role="alert">
        <Tile className="cb-auth-tile">
          <Stack gap={5}>
            <h1 className="cb-auth-heading">{title}</h1>
            <p className="cb-auth-subtitle">{message || desc}</p>
            <Button type="button" onClick={() => window.location.reload()}>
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
