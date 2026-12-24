const CLOCK_ONLY_RE = /^\d{1,2}:\d{2}(?::\d{2}(?:\.\d{1,3})?)?$/;
const DATE_ONLY_RE = /^(\d{4})-(\d{2})-(\d{2})$/;
const ISO_TS_RE = /^\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?$/;
const FRAC_SEC_RE = /\.(\d{3})\d+(?=[Z+-]|$)/;

const p2 = (n: number) => String(n).padStart(2, '0');
const fmtYmd = (d: Date) => `${d.getFullYear()}-${p2(d.getMonth() + 1)}-${p2(d.getDate())}`;

export function parseToLocalDate(raw: string | null | undefined): Date | null {
  const trimmed = raw?.trim();
  if (!trimmed || CLOCK_ONLY_RE.test(trimmed)) return null;
  const dateOnly = DATE_ONLY_RE.exec(trimmed);
  const d = dateOnly
    ? new Date(Number(dateOnly[1]), Number(dateOnly[2]) - 1, Number(dateOnly[3]))
    : new Date(trimmed.replace(FRAC_SEC_RE, '.$1'));
  return Number.isNaN(d.getTime()) ? null : d;
}

export function isIsoTimestampString(raw: string): boolean {
  return ISO_TS_RE.test(raw.trim());
}

function formatWith(raw: string | null | undefined, fmt: (d: Date, isDateOnly: boolean) => string): string {
  const trimmed = raw?.trim();
  if (!trimmed) return '';
  const d = parseToLocalDate(trimmed);
  return d ? fmt(d, DATE_ONLY_RE.test(trimmed)) : trimmed;
}

export function formatLocalDateTime(raw: string | null | undefined): string {
  return formatWith(raw, (d, dateOnly) =>
    dateOnly ? fmtYmd(d) : `${fmtYmd(d)} ${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`,
  );
}

export function formatLocalTime(raw: string | null | undefined, options?: { includeMs?: boolean }): string {
  return formatWith(raw, (d) => {
    const hms = `${p2(d.getHours())}:${p2(d.getMinutes())}:${p2(d.getSeconds())}`;
    return options?.includeMs ? `${hms}.${String(d.getMilliseconds()).padStart(3, '0')}` : hms;
  });
}

export function formatLocalDate(raw: string | null | undefined): string {
  return formatWith(raw, (d, dateOnly) => (dateOnly ? fmtYmd(d) : `${fmtYmd(d)} ${p2(d.getHours())}:${p2(d.getMinutes())}`));
}
