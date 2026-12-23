import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { ClipboardEvent, FormEvent, JSX, KeyboardEvent as ReactKeyboardEvent } from 'react';
import {
  Button,
  ComposedModal,
  InlineNotification,
  Link,
  ModalBody,
  ModalFooter,
  ModalHeader,
  Tag,
  TextInput,
  preview__IconIndicator as IconIndicator,
} from '@carbon/react';
import { Checkmark, Copy, Launch, Send } from '@carbon/icons-react';
import { useStudio } from '../api/studioContext';
import type { WorkerLoginInputPayload } from '../api/httpClient';
import { IDENTITY_MESSAGES } from '../i18n/identityMessages';
import { useI18n, useSliceT } from '../i18n/index';
import type { WorkerAccountSlot, WorkerLoginScreenSnapshot, WorkerLoginSession } from '../types/models';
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
  const withoutUrls = text.replace(URL_REGEX, ' ');
  const seen = new Set<string>();
  const codes: string[] = [];
  let match: RegExpExecArray | null;
  const re = new RegExp(DEVICE_CODE_REGEX.source, 'g');
  while ((match = re.exec(withoutUrls)) !== null) {
    const code = match[1];
    if (!code) continue;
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
        <div key={row} className="cb-cli-term-line">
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
      <div key={row} className="cb-cli-term-line">
        {before}
        <span className="cb-cli-cursor" data-testid="web-login-cursor">
          {cursorChar}
        </span>
        {after}
      </div>,
    );
  }
  return lines;
}

function loginStatusIndicatorKind(
  status: WorkerLoginSession['status'],
): 'succeeded' | 'failed' | 'in-progress' | 'pending' {
  if (status === 'completed') return 'succeeded';
  if (status === 'failed' || status === 'cancelled') return 'failed';
  if (status === 'running') return 'in-progress';
  return 'pending';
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

  useEffect(() => {
    if (!sessionId) return;
    return subscribeWorkerLoginUpdates((updated) => {
      if (updated.id === sessionId) {
        applySessionUpdate(updated);
      }
    });
  }, [applySessionUpdate, sessionId, subscribeWorkerLoginUpdates]);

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
    <ComposedModal
      open
      size="lg"
      preventCloseOnClickOutside={isActive}
      onClose={() => {
        void handleCancelOrClose();
        return false;
      }}
      data-testid="web-cli-login-modal"
    >
      <ModalHeader
        label={workerAddress}
        title={t('webLoginTitle')}
        iconDescription={tc('close')}
        closeModal={() => void handleCancelOrClose()}
      >
        <div className="cb-cli-header-meta">
          {displayHarness ? (
            <Tag size="sm" type="purple">
              {displayHarness}
            </Tag>
          ) : null}
          {session?.isRelogin || reloginSlotId ? (
            <Tag size="sm" type="blue">
              {t('webLoginReloginBadge')}
            </Tag>
          ) : null}
          <IconIndicator
            kind={loginStatusIndicatorKind(sessionStatus)}
            label={statusText}
          />
        </div>
      </ModalHeader>

      <ModalBody>
        <div className="cb-modal-stack">
          {(detectedUrls.length > 0 || detectedCodes.length > 0) ? (
            <div className="cb-cli-helpers" data-testid="web-login-extracted-helpers">
              {detectedUrls.length > 0 ? (
                <div className="cb-cli-helper-row">
                  <span className="cb-cli-helper-label">
                    {t('webLoginDetectedUrlsLabel')}:
                  </span>
                  {detectedUrls.map((url) => (
                    <Link
                      key={url}
                      href={url}
                      target="_blank"
                      rel="noopener noreferrer"
                      renderIcon={Launch}
                    >
                      {url}
                    </Link>
                  ))}
                </div>
              ) : null}

              {detectedCodes.length > 0 ? (
                <div className="cb-cli-helper-row">
                  <span className="cb-cli-helper-label">
                    {t('webLoginDetectedCodesLabel')}:
                  </span>
                  {detectedCodes.map((code) => (
                    <span key={code} className="cb-cli-code-chip">
                      <Tag size="md" type="cyan">
                        <span className="cb-modal-mono">{code}</span>
                      </Tag>
                      <Button
                        kind="ghost"
                        size="sm"
                        renderIcon={copiedCode === code ? Checkmark : Copy}
                        onClick={() => handleCopyCode(code)}
                      >
                        {copiedCode === code
                          ? t('webLoginCopiedBtn')
                          : t('webLoginCopyCodeBtn')}
                      </Button>
                    </span>
                  ))}
                </div>
              ) : null}
            </div>
          ) : null}

          <div
            ref={termRef}
            tabIndex={0}
            role="application"
            aria-label={t('webLoginTerminalAria')}
            className="cb-cli-terminal"
            data-testid="web-login-terminal"
            onKeyDown={handleTerminalKeyDown}
            onPaste={handleTerminalPaste}
            onClick={() => termRef.current?.focus()}
          >
            {session?.screen ? (
              renderTerminalLines(session.screen)
            ) : (
              <div className="cb-cli-term-line cb-cli-term-placeholder">
                {statusText}
              </div>
            )}
          </div>

          <div className="cb-modal-helper">{t('webLoginTerminalHint')}</div>

          <div className="cb-cli-keys-row">
            <Button
              kind="tertiary"
              size="sm"
              disabled={!isActive || !sessionId}
              onClick={() => void dispatchInput({ key: 'enter' })}
            >
              Enter
            </Button>
            <Button
              kind="tertiary"
              size="sm"
              disabled={!isActive || !sessionId}
              onClick={() => void dispatchInput({ key: 'tab' })}
            >
              Tab
            </Button>
            <Button
              kind="tertiary"
              size="sm"
              disabled={!isActive || !sessionId}
              onClick={() => void dispatchInput({ key: 'escape' })}
            >
              Esc
            </Button>
            <Button
              kind="tertiary"
              size="sm"
              disabled={!isActive || !sessionId}
              onClick={() => void dispatchInput({ key: 'ctrl_c' })}
            >
              Ctrl+C
            </Button>
          </div>

          <form onSubmit={handlePasteBarSubmit} className="cb-cli-paste-form">
            <div className="cb-cli-paste-input">
              <TextInput
                id="cb-cli-paste-input"
                size="sm"
                hideLabel
                labelText={t('webLoginPasteAria')}
                placeholder={t('webLoginPastePlaceholder')}
                value={pasteInput}
                onChange={(e) => setPasteInput(e.target.value)}
                disabled={!isActive || !sessionId}
              />
            </div>
            <Button
              type="submit"
              kind="primary"
              size="sm"
              renderIcon={Send}
              disabled={!isActive || !sessionId || !pasteInput.trim() || sending}
            >
              {t('webLoginPasteSendBtn')}
            </Button>
          </form>

          {session?.status === 'completed' && session.committedSlot ? (
            <InlineNotification
              kind="success"
              lowContrast
              hideCloseButton
              title={t('webLoginSlotSavedHint', { label: session.committedSlot.label })}
            />
          ) : null}

          {error ? (
            <InlineNotification
              kind="error"
              lowContrast
              hideCloseButton
              title={error}
            />
          ) : null}
        </div>
      </ModalBody>

      <ModalFooter>
        {isActive ? (
          <Button kind="danger" onClick={() => void handleCancelOrClose()}>
            {t('webLoginCancelBtn')}
          </Button>
        ) : (
          <Button kind="primary" onClick={onClose}>
            {t('webLoginDoneBtn')}
          </Button>
        )}
      </ModalFooter>
    </ComposedModal>
  );
}
