export interface ProgrammaticScrollEvent {
  scroller: HTMLElement;
  smooth: boolean;
  targetTop: number | null;
}

type ProgrammaticScrollListener = (event: ProgrammaticScrollEvent) => void;

interface ScrollerRecord {
  depth: number;
  listeners: Set<ProgrammaticScrollListener>;
}

const records = new WeakMap<HTMLElement, ScrollerRecord>();

function getOrCreateRecord(scroller: HTMLElement): ScrollerRecord {
  let rec = records.get(scroller);
  if (!rec) {
    rec = { depth: 0, listeners: new Set() };
    records.set(scroller, rec);
  }
  return rec;
}

export function isInProgrammaticScroll(scroller: HTMLElement): boolean {
  return (records.get(scroller)?.depth ?? 0) > 0;
}

export function subscribeProgrammaticScroll(
  scroller: HTMLElement,
  listener: ProgrammaticScrollListener,
): () => void {
  const rec = getOrCreateRecord(scroller);
  rec.listeners.add(listener);
  return () => {
    rec.listeners.delete(listener);
  };
}

export interface ProgrammaticScrollOptions {
  smooth?: boolean;
  targetTop?: number;
}

/**
 * Wraps a programmatic scroll mutation on `scroller` so scroll-reactive UI
 * (such as mobile composer auto-collapse) re-anchors directly at the scroll site
 * instead of guessing with fixed timeouts.
 */
export function runProgrammaticScroll(
  scroller: HTMLElement,
  mutate: () => void,
  options?: ProgrammaticScrollOptions,
): void {
  const rec = getOrCreateRecord(scroller);
  rec.depth += 1;
  try {
    mutate();
  } finally {
    rec.depth -= 1;
  }
  const event: ProgrammaticScrollEvent = {
    scroller,
    smooth: Boolean(options?.smooth),
    targetTop:
      options?.targetTop !== undefined && Number.isFinite(options.targetTop)
        ? options.targetTop
        : null,
  };
  for (const listener of rec.listeners) {
    listener(event);
  }
}
