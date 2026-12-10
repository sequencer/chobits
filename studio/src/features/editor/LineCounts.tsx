/** Diff line addition and deletion counters styled as +N / −M. */
export function LineCounts({ added, removed }: { added: number; removed: number }) {
  return (
    <span
      className="line-counts"
      aria-label={`+${added.toLocaleString()}, -${removed.toLocaleString()}`}
    >
      <span className="line-counts-added">+{added.toLocaleString()}</span>
      <span className="line-counts-removed">−{removed.toLocaleString()}</span>
    </span>
  );
}
