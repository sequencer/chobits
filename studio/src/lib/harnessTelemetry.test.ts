import { describe, expect, it } from 'vitest';
import { formatCompactTokens, formatUsd } from './harnessTelemetry';

describe('harnessTelemetry formatters', () => {
  it('formats token counts and USD cost cleanly', () => {
    expect(formatCompactTokens(840)).toBe('840');
    expect(formatCompactTokens(42_600)).toBe('42.6k');
    expect(formatCompactTokens(400_000)).toBe('400k');
    expect(formatCompactTokens(1_048_576)).toBe('1.05M');
    expect(formatUsd(0)).toBe('$0.00');
    expect(formatUsd(0.0042)).toBe('$0.004');
    expect(formatUsd(0.427)).toBe('$0.43');
  });
});
