export type OAuthSubmissionValidationResult =
  | { ok: true; value: string }
  | {
      ok: false;
      reason: 'empty' | 'too_long' | 'whitespace_or_control' | 'invalid_callback_url' | 'invalid_characters';
    };

const LOCALHOST_CALLBACK_RE = /^http:\/\/(?:localhost|127\.0\.0\.1):(\d+)(\/.*)$/;
const HARNESS_NAMES: Record<string, string> = {
  codex: 'Codex',
  agy: 'Antigravity',
  omp: 'Oh My Pi',
  opencode: 'OpenCode',
  claude: 'Claude Code',
};

export function validateOAuthCodeOrCallbackInput(raw: string): OAuthSubmissionValidationResult {
  const trimmed = raw.trim();
  if (!trimmed) return { ok: false, reason: 'empty' };
  if (trimmed.length > 2048) return { ok: false, reason: 'too_long' };
  if (/[\x00-\x20\x7f\s]/.test(trimmed)) return { ok: false, reason: 'whitespace_or_control' };
  if (trimmed.includes('://')) {
    const m = LOCALHOST_CALLBACK_RE.exec(trimmed);
    const port = m ? Number(m[1]) : 0;
    const pq = m?.[2] ?? '';
    if (!m || !Number.isInteger(port) || port < 1 || port > 65535 || (!pq.includes('/auth/callback') && !pq.includes('code='))) {
      return { ok: false, reason: 'invalid_callback_url' };
    }
    return { ok: true, value: trimmed };
  }
  return trimmed.length < 4 || !/^[A-Za-z0-9._~+/=\-:@%#]+$/.test(trimmed)
    ? { ok: false, reason: 'invalid_characters' }
    : { ok: true, value: trimmed };
}

export function sanitizeExternalAuthUrl(raw?: string | null): string | null {
  const trimmed = raw?.trim() ?? '';
  if (!trimmed || trimmed.length > 2048 || /[\x00-\x20\x7f]/.test(trimmed)) return null;
  try {
    const u = new URL(trimmed);
    if (u.protocol === 'https:' || (u.protocol === 'http:' && (u.hostname === 'localhost' || u.hostname === '127.0.0.1'))) {
      return u.toString();
    }
  } catch {
    /* invalid URL */
  }
  return null;
}

export function formatHarnessDisplayName(harness: string): string {
  const norm = harness.trim().toLowerCase();
  return HARNESS_NAMES[norm] ?? (norm ? `${norm.charAt(0).toUpperCase()}${norm.slice(1)}` : '');
}

export function harnessSupportsApiKey(harness: string): boolean {
  return harness.trim().toLowerCase() !== 'agy';
}
