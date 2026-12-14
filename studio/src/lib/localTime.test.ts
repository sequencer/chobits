import { describe, expect, it } from 'vitest';
import {
  formatLocalDate,
  formatLocalDateTime,
  formatLocalTime,
  isIsoTimestampString,
  parseToLocalDate,
} from './localTime';

function pad2(n: number): string {
  return String(n).padStart(2, '0');
}

function pad3(n: number): string {
  return String(n).padStart(3, '0');
}

describe('localTime', () => {
  it('converts UTC RFC3339 microsecond timestamps into exact browser-local Date values', () => {
    const raw = '2026-12-11T09:39:44.123456Z';
    const expected = new Date('2026-12-11T09:39:44.123Z');

    const parsed = parseToLocalDate(raw);
    expect(parsed).not.toBeNull();
    expect(parsed!.getTime()).toBe(expected.getTime());

    const expectedYmd = `${expected.getFullYear()}-${pad2(expected.getMonth() + 1)}-${pad2(expected.getDate())}`;
    const expectedHms = `${pad2(expected.getHours())}:${pad2(expected.getMinutes())}:${pad2(expected.getSeconds())}`;

    const formatted = formatLocalDateTime(raw);
    expect(formatted).toBe(`${expectedYmd} ${expectedHms}`);
    expect(formatted).not.toContain('T');
    expect(formatted).not.toContain('Z');

    expect(formatLocalTime(raw)).toBe(expectedHms);
    expect(formatLocalTime(raw, { includeMs: true })).toBe(
      `${expectedHms}.${pad3(expected.getMilliseconds())}`,
    );
    expect(formatLocalDate(raw)).toBe(
      `${expectedYmd} ${pad2(expected.getHours())}:${pad2(expected.getMinutes())}`,
    );
    expect(isIsoTimestampString(raw)).toBe(true);
  });

  it('preserves YYYY-MM-DD dates in local calendar without UTC shift and passes through demo clock strings', () => {
    expect(formatLocalDateTime('2026-12-11')).toBe('2026-12-11');
    expect(formatLocalDate('2026-12-11')).toBe('2026-12-11');
    expect(parseToLocalDate('16:10:04')).toBeNull();
    expect(formatLocalDateTime('16:10:04')).toBe('16:10:04');
    expect(formatLocalTime('16:10:04')).toBe('16:10:04');
    expect(formatLocalDateTime(null)).toBe('');
    expect(formatLocalTime('')).toBe('');
    expect(isIsoTimestampString('16:10:04')).toBe(false);
  });
});
