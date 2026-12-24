/** Formats token counts compactly in CLI style (`840`, `42.6k`, `1.05M`). */
export function formatCompactTokens(tokens: number): string {
  const n = Math.max(0, Math.round(tokens));
  if (n < 1_000) return String(n);
  if (n < 1_000_000) {
    const k = n / 1_000;
    return `${k >= 100 ? Math.round(k) : k.toFixed(1).replace(/\.0$/, '')}k`;
  }
  return `${(n / 1_000_000).toFixed(2).replace(/0$/, '').replace(/\.0$/, '')}M`;
}

/** Formats USD cost estimates cleanly (`$0.008`, `$0.42`). */
export function formatUsd(cost: number): string {
  return cost <= 0 ? '$0.00' : `$${cost.toFixed(cost < 0.01 ? 3 : 2)}`;
}
