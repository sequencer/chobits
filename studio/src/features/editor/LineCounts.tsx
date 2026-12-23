/** Diff line addition and deletion counters styled as +N / −M with Carbon tokens. */
export function LineCounts({ added, removed }: { added: number; removed: number }) {
  return (
    <span
      className="cb-line-counts"
      aria-label={`+${added.toLocaleString()}, -${removed.toLocaleString()}`}
    >
      <span className="cb-line-counts-added">+{added.toLocaleString()}</span>
      <span className="cb-line-counts-removed">−{removed.toLocaleString()}</span>
    </span>
  );
}
