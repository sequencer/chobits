const CLOCK_ONLY_RE = /^\d{1,2}:\d{2}(?::\d{2}(?:\.\d{1,3})?)?$/;
const DATE_ONLY_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const ISO_TS_RE =
  /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?$/;

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function pad3(n: number): string {
  return String(n).padStart(3, '0');
}

function normalizeIsoFractionalSeconds(raw: string): string {
  return raw.replace(/\.(\d{3})\d+(?=[Z+-]|$)/, '.$1');
}

/**
 * Parses an ISO-8601 / RFC3339 timestamp or `YYYY-MM-DD` date string into a browser-local `Date`.
 * Returns `null` for empty strings or clock-only demo strings (`"16:10:04"`).
 */
export function parseToLocalDate(raw: string | null | undefined): Date | null {
  if (!raw) return null;
  const trimmed = raw.trim();
  if (!trimmed || CLOCK_ONLY_RE.test(trimmed)) return null;

  const dateOnly = DATE_ONLY_RE.exec(trimmed);
  if (dateOnly) {
    const year = Number(dateOnly[1]);
    const month = Number(dateOnly[2]);
    const day = Number(dateOnly[3]);
    const d = new Date(year, month - 1, day);
    return Number.isNaN(d.getTime()) ? null : d;
  }

  const normalized = normalizeIsoFractionalSeconds(trimmed);
  const parsed = new Date(normalized);
  if (Number.isNaN(parsed.getTime())) return null;
  return parsed;
}

/**
 * Returns `true` when `raw` looks like a full ISO-8601 date-time string.
 */
export function isIsoTimestampString(raw: string): boolean {
  return ISO_TS_RE.test(raw.trim());
}

/**
 * Formats an ISO-8601 / RFC3339 timestamp using the browser's local timezone (`YYYY-MM-DD HH:mm:ss`),
 * preserving date-only (`YYYY-MM-DD`) and demo clock strings cleanly.
 */
export function formatLocalDateTime(raw: string | null | undefined): string {
  if (!raw) return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';

  const d = parseToLocalDate(trimmed);
  if (!d) return trimmed;

  const ymd = `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  if (DATE_ONLY_RE.test(trimmed)) {
    return ymd;
  }
  return `${ymd} ${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
}

/**
 * Formats an ISO-8601 / RFC3339 timestamp as a browser-local clock string (`HH:mm:ss` or `HH:mm:ss.SSS`),
 * passing through demo clock strings cleanly.
 */
export function formatLocalTime(
  raw: string | null | undefined,
  options?: { includeMs?: boolean },
): string {
  if (!raw) return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';

  const d = parseToLocalDate(trimmed);
  if (!d) return trimmed;

  const hms = `${pad2(d.getHours())}:${pad2(d.getMinutes())}:${pad2(d.getSeconds())}`;
  return options?.includeMs ? `${hms}.${pad3(d.getMilliseconds())}` : hms;
}

/**
 * Formats an ISO-8601 / `YYYY-MM-DD` timestamp as a browser-local date (`YYYY-MM-DD`),
 * or `YYYY-MM-DD HH:mm` when the input contains a time component.
 */
export function formatLocalDate(raw: string | null | undefined): string {
  if (!raw) return '';
  const trimmed = raw.trim();
  if (!trimmed) return '';

  const d = parseToLocalDate(trimmed);
  if (!d) return trimmed;

  const ymd = `${d.getFullYear()}-${pad2(d.getMonth() + 1)}-${pad2(d.getDate())}`;
  if (DATE_ONLY_RE.test(trimmed)) {
    return ymd;
  }
  return `${ymd} ${pad2(d.getHours())}:${pad2(d.getMinutes())}`;
}
