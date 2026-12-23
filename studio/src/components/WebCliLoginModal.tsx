import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ClipboardEvent, FormEvent, JSX, KeyboardEvent as ReactKeyboardEvent, MouseEvent } from 'react';
import { useStudio } from '../api/studioContext';
import type { WorkerLoginInputPayload } from '../api/httpClient';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { WorkerAccountSlot, WorkerLoginScreenSnapshot, WorkerLoginSession } from '../types/models';

export interface WebCliLoginModalProps {
  workerAddress: string;
  harness?: string;
  initialLabel?: string;
  reloginSlotId?: string;
  initialSession?: WorkerLoginSession | null;
  onClose: () => void;
  onCompleted?: (slot: WorkerAccountSlot) => void;
}

const URL_REGEX = /https?:\/\/[^\s"'<>()[\]]+/gi;
const DEVICE_CODE_REGEX = /\b([A-Z0-9]{4,5}-[A-Z0-9]{4,5})\b/g;

export function extractLoginUrls(text: string): string[] {
  if (!text) return [];
  const matches = text.match(URL_REGEX) ?? [];
  const seen = new Set<string>();
  const urls: string[] = [];
  for (const raw of matches) {
    const cleaned = raw.replace(/[.,;:!?]+$/, '');
    if (cleaned && !seen.has(cleaned)) {
      seen.add(cleaned);
      urls.push(cleaned);
    }
  }
  return urls;
}

export function extractDeviceCodes(text: string): string[] {
  if (!text) return [];
  // Strip URLs first so URL path segments aren't mistaken for device codes.
  const withoutUrls = text.replace(URL_REGEX, ' ');
  const seen = new Set<string>();
  const codes: string[] = [];
  let match: RegExpExecArray | null;
  const re = new RegExp(DEVICE_CODE_REGEX.source, 'g');
  while ((match = re.exec(withoutUrls)) !== null) {
    const code = match[1];
    if (!code) continue;
    // Skip purely numeric date-like fragments (e.g. 2026-1223)
    if (/^\d+-\d+$/.test(code)) continue;
    if (!seen.has(code)) {
      seen.add(code);
      codes.push(code);
    }
  }
  return codes;
}

export function mapKeyboardEventToLoginInput(e: {
  key: string;
  ctrlKey?: boolean;
  metaKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
}): WorkerLoginInputPayload | null {
  if (e.ctrlKey && !e.altKey && !e.metaKey) {
    const lower = e.key.toLowerCase();
    if (lower === 'c') return { key: 'ctrl_c' };
    if (lower === 'd') return { key: 'ctrl_d' };
    return null;
  }
  if (e.metaKey || e.altKey) {
    return null;
  }
  switch (e.key) {
    case 'Enter':
      return { key: 'enter' };
    case 'Tab':
      return { key: e.shiftKey ? 'back_tab' : 'tab' };
    case 'Backspace':
      return { key: 'backspace' };
    case 'Escape':
      return { key: 'escape' };
    case 'ArrowUp':
      return { key: 'up' };
    case 'ArrowDown':
      return { key: 'down' };
    case 'ArrowLeft':
      return { key: 'left' };
    case 'ArrowRight':
      return { key: 'right' };
    case 'Home':
      return { key: 'home' };
    case 'End':
      return { key: 'end' };
    case 'PageUp':
      return { key: 'page_up' };
    case 'PageDown':
      return { key: 'page_down' };
    case 'Delete':
      return { key: 'delete' };
    default:
      if (e.key.length === 1) {
        return { text: e.key };
      }
      return null;
  }
}

function renderTerminalLines(screen: WorkerLoginScreenSnapshot): JSX.Element[] {
  const rowCount = Math.max(screen.visibleLines.length, Math.min(screen.rows || 0, 40));
  const lines: JSX.Element[] = [];
  for (let row = 0; row < rowCount; row += 1) {
    const rawLine = screen.visibleLines[row] ?? '';
    const isCursorRow = row === screen.cursorRow;
    if (!isCursorRow) {
      lines.push(
        <div key={row} className="wa-term-line">
          {rawLine || ' '}
        </div>,
      );
      continue;
    }
    const col = Math.max(0, screen.cursorCol);
    const padded = col >= rawLine.length ? `${rawLine}${' '.repeat(col - rawLine.length)} ` : rawLine;
    const before = padded.slice(0, col);
    const cursorChar = padded.slice(col, col + 1) || ' ';
    const after = padded.slice(col + 1);
    lines.push(
      <div key={row} className="wa-term-line">
        {before}
        <span className="wa-term-cursor" data-testid="web-login-cursor">
          {cursorChar}
        </span>
        {after}
      </div>,
    );
  }
  return lines;
}

function loginStatusBadgeClass(status: WorkerLoginSession['status']): string {
  if (status === 'completed') return 'ok';
  if (status === 'failed' || status === 'cancelled') return 'err';
  return 'warn';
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
    startWorkerLoginSession,
    getWorkerLoginSession,
    sendWorkerLoginInput,
    cancelWorkerLoginSession,
    subscribeWorkerLoginUpdates,
  } = useStudio();
  const { tc } = useI18n();
  const t = useSliceT(IDENTITY_MESSAGES);

  const [session, setSession] = useState<WorkerLoginSession | null>(initialSession);
  const [error, setError] = useState<string | null>(initialSession?.error ?? null);
  const [pasteInput, setPasteInput] = useState('');
  const [copiedCode, setCopiedCode] = useState<string | null>(null);
  const [sending, setSending] = useState(false);

  const termRef = useRef<HTMLDivElement | null>(null);
  const completedNotifiedRef = useRef(false);
  const sessionId = session?.id ?? null;
  const sessionStatus = session?.status ?? 'pending';
  const isActive = sessionStatus === 'pending' || sessionStatus === 'running';

  const applySessionUpdate = useCallback(
    (next: WorkerLoginSession) => {
      setSession(next);
      if (next.error) {
        setError(next.error);
      }
      if (
        next.status === 'completed' &&
        next.committedSlot &&
        !completedNotifiedRef.current
      ) {
        completedNotifiedRef.current = true;
        onCompleted?.(next.committedSlot);
      }
    },
    [onCompleted],
  );

  // Start a new session on mount unless one was passed directly (e.g. in tests).
  useEffect(() => {
    if (initialSession) return;
    let cancelled = false;
    void (async () => {
      const res = await startWorkerLoginSession({
        workerAddress,
        label: initialLabel?.trim() || undefined,
        reloginSlotId: reloginSlotId || undefined,
        cols: 100,
        rows: 28,
      });
      if (cancelled) return;
      if (res.error) {
        setError(res.error);
        return;
      }
      if (res.session) {
        applySessionUpdate(res.session);
      }
    })();
    return () => {
      cancelled = true;
    };
  }, [applySessionUpdate, initialLabel, initialSession, reloginSlotId, startWorkerLoginSession, workerAddress]);

  // Subscribe to instant SSE updates for this login session.
  useEffect(() => {
    if (!sessionId) return;
    return subscribeWorkerLoginUpdates((updated) => {
      if (updated.id === sessionId) {
        applySessionUpdate(updated);
      }
    });
  }, [applySessionUpdate, sessionId, subscribeWorkerLoginUpdates]);

  // Fallback polling every 400ms while pending/running so reconnects never stall UI.
  useEffect(() => {
    if (!sessionId || !isActive) return;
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
  }, [applySessionUpdate, getWorkerLoginSession, isActive, sessionId]);

  const screenText = session?.screen?.visibleText ?? '';
  const detectedUrls = useMemo(() => extractLoginUrls(screenText), [screenText]);
  const detectedCodes = useMemo(() => extractDeviceCodes(screenText), [screenText]);

  const dispatchInput = useCallback(
    async (payload: WorkerLoginInputPayload) => {
      if (!sessionId || !isActive) return;
      setSending(true);
      const res = await sendWorkerLoginInput(sessionId, payload);
      setSending(false);
      if (res.error) {
        setError(res.error);
      } else if (res.session) {
        applySessionUpdate(res.session);
      }
    },
    [applySessionUpdate, isActive, sendWorkerLoginInput, sessionId],
  );

  const handleTerminalKeyDown = (e: ReactKeyboardEvent<HTMLDivElement>): void => {
    if (!isActive || !sessionId) return;
    const payload = mapKeyboardEventToLoginInput(e);
    if (!payload) return;
    e.preventDefault();
    e.stopPropagation();
    void dispatchInput(payload);
  };

  const handleTerminalPaste = (e: ClipboardEvent<HTMLDivElement>): void => {
    if (!isActive || !sessionId) return;
    const text = e.clipboardData?.getData('text') ?? '';
    if (!text) return;
    e.preventDefault();
    e.stopPropagation();
    void dispatchInput({ text });
  };

  const handlePasteBarSubmit = (e: FormEvent<HTMLFormElement>): void => {
    e.preventDefault();
    const clean = pasteInput.trim();
    if (!clean || !sessionId || !isActive) return;
    setPasteInput('');
    void dispatchInput({ text: clean, key: 'enter' });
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

  const handleCancelOrClose = async (): Promise<void> => {
    if (sessionId && isActive) {
      await cancelWorkerLoginSession(sessionId);
    }
    onClose();
  };

  const handleBackdropClick = (e: MouseEvent<HTMLDivElement>): void => {
    if (e.target === e.currentTarget && !isActive) {
      onClose();
    }
  };

  const statusText =
    sessionStatus === 'completed'
      ? t('webLoginStatusCompleted')
      : sessionStatus === 'failed'
        ? t('webLoginStatusFailed')
        : sessionStatus === 'cancelled'
          ? t('webLoginStatusCancelled')
          : sessionStatus === 'running'
            ? t('webLoginStatusRunning')
            : t('webLoginStatusPending');

  const displayHarness = session?.harness || harness || '';

  return (
    <div className="overlay center wa-term-overlay" onClick={handleBackdropClick}>
      <div
        className="modal wa-term-modal"
        role="dialog"
        aria-modal="true"
        aria-label={t('webLoginTitle')}
        data-testid="web-cli-login-modal"
      >
        <div className="modal-head">
          <div style={{ display: 'flex', alignItems: 'center', gap: '8px', flexWrap: 'wrap' }}>
            <strong>{t('webLoginTitle')}</strong>
            <code className="mono" style={{ fontSize: '12px', color: 'var(--text-secondary)' }}>
              {workerAddress}
            </code>
            {displayHarness ? <span className="gl-badge purple">{displayHarness}</span> : null}
            {session?.isRelogin || reloginSlotId ? (
              <span className="gl-badge blue">{t('webLoginReloginBadge')}</span>
            ) : null}
            <span className={`gl-badge ${loginStatusBadgeClass(sessionStatus)}`}>
              {isActive ? <span className="gl-spinner" aria-hidden="true" /> : null}
              {statusText}
            </span>
          </div>
          <button
            type="button"
            className="btn-sm"
            onClick={() => void handleCancelOrClose()}
          >
            {tc('close')}
          </button>
        </div>

        <div className="modal-body">
          {(detectedUrls.length > 0 || detectedCodes.length > 0) && (
            <div className="wa-term-helpers" data-testid="web-login-extracted-helpers">
              {detectedUrls.length > 0 && (
                <div className="wa-term-helper-row">
                  <strong>{t('webLoginDetectedUrlsLabel')}:</strong>
                  {detectedUrls.map((url) => (
                    <a
                      key={url}
                      href={url}
                      target="_blank"
                      rel="noopener noreferrer"
                      className="wa-term-url-link"
                    >
                      {url}
                    </a>
                  ))}
                </div>
              )}
              {detectedCodes.length > 0 && (
                <div className="wa-term-helper-row">
                  <strong>{t('webLoginDetectedCodesLabel')}:</strong>
                  {detectedCodes.map((code) => (
                    <span key={code} className="wa-term-code-chip">
                      <span>{code}</span>
                      <button
                        type="button"
                        className="btn-sm"
                        style={{ padding: '1px 6px', fontSize: '11px' }}
                        onClick={() => handleCopyCode(code)}
                      >
                        {copiedCode === code ? t('webLoginCopiedBtn') : t('webLoginCopyCodeBtn')}
                      </button>
                    </span>
                  ))}
                </div>
              )}
            </div>
          )}

          <div
            ref={termRef}
            tabIndex={0}
            role="application"
            aria-label={t('webLoginTerminalAria')}
            className="wa-term-screen"
            data-testid="web-login-terminal"
            onKeyDown={handleTerminalKeyDown}
            onPaste={handleTerminalPaste}
            onClick={() => termRef.current?.focus()}
          >
            {session?.screen ? (
              renderTerminalLines(session.screen)
            ) : (
              <div className="wa-term-line" style={{ color: '#9ca3af' }}>
                {statusText}
              </div>
            )}
          </div>

          <div style={{ fontSize: '11.5px', color: 'var(--text-muted)' }}>
            {t('webLoginTerminalHint')}
          </div>

          <form onSubmit={handlePasteBarSubmit} className="wa-term-paste-bar">
            <input
              type="text"
              value={pasteInput}
              onChange={(e) => setPasteInput(e.target.value)}
              placeholder={t('webLoginPastePlaceholder')}
              aria-label={t('webLoginPasteAria')}
              disabled={!isActive || !sessionId}
              style={{ flex: 1, padding: '5px 8px', fontSize: '12px' }}
            />
            <button
              type="submit"
              className="btn-sm btn-confirm"
              disabled={!isActive || !sessionId || !pasteInput.trim() || sending}
            >
              {t('webLoginPasteSendBtn')}
            </button>
          </form>

          {session?.status === 'completed' && session.committedSlot ? (
            <div className="gl-badge ok" style={{ alignSelf: 'flex-start' }}>
              {t('webLoginSlotSavedHint', { label: session.committedSlot.label })}
            </div>
          ) : null}

          {error ? (
            <div className="gl-form-error" role="alert">
              {error}
            </div>
          ) : null}

          <div className="wa-term-foot">
            <div style={{ display: 'inline-flex', gap: '4px', flexWrap: 'wrap' }}>
              <button
                type="button"
                className="btn-sm"
                disabled={!isActive || !sessionId}
                onClick={() => void dispatchInput({ key: 'enter' })}
              >
                Enter
              </button>
              <button
                type="button"
                className="btn-sm"
                disabled={!isActive || !sessionId}
                onClick={() => void dispatchInput({ key: 'tab' })}
              >
                Tab
              </button>
              <button
                type="button"
                className="btn-sm"
                disabled={!isActive || !sessionId}
                onClick={() => void dispatchInput({ key: 'escape' })}
              >
                Esc
              </button>
              <button
                type="button"
                className="btn-sm"
                disabled={!isActive || !sessionId}
                onClick={() => void dispatchInput({ key: 'ctrl_c' })}
              >
                Ctrl+C
              </button>
            </div>

            <div style={{ display: 'inline-flex', gap: '6px' }}>
              {isActive ? (
                <button
                  type="button"
                  className="btn-sm btn-danger"
                  onClick={() => void handleCancelOrClose()}
                >
                  {t('webLoginCancelBtn')}
                </button>
              ) : (
                <button type="button" className="btn-sm btn-confirm" onClick={onClose}>
                  {t('webLoginDoneBtn')}
                </button>
              )}
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}
