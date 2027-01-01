import { Component, type ReactNode } from 'react';
import { runProgrammaticScroll } from '../../lib/programmaticScroll';
import type { StreamTimelineUnit } from '../../lib/threadStream';

export interface ScrollAnchorSnapshot {
  seq: number;
  topOffset: number;
}

export interface ScrollAnchorBoundaryProps {
  anchorNonce: number;
  shouldAnchorAppend?: () => boolean;
  units: readonly StreamTimelineUnit[];
  active: boolean;
  getScroller: () => HTMLElement | null;
  getTurnElements: () => ReadonlyMap<number, HTMLElement>;
  onScrollAdjusted: (nextScrollTop: number) => void;
  children: ReactNode;
}

export function firstPostSeqOf(units: readonly StreamTimelineUnit[]): number | undefined {
  for (let i = 0; i < units.length; i += 1) {
    const unit = units[i]!;
    if (unit.kind === 'post') return unit.entry.post.seq;
  }
  return undefined;
}

/**
 * Anchors the reader's position synchronously in `getSnapshotBeforeUpdate`—right
 * before React mutates the DOM—on an explicit window move or local append.
 * Ordinary scrolling performs zero layout reads and zero `scrollTop` mutations.
 */
export class ScrollAnchorBoundary extends Component<
  ScrollAnchorBoundaryProps,
  Record<string, never>,
  ScrollAnchorSnapshot | null
> {
  override getSnapshotBeforeUpdate(prevProps: ScrollAnchorBoundaryProps): ScrollAnchorSnapshot | null {
    if (!this.props.active || !prevProps.active) return null;
    if (prevProps.anchorNonce === this.props.anchorNonce && !this.props.shouldAnchorAppend?.()) {
      return null;
    }

    const scroller = this.props.getScroller();
    if (!scroller) return null;

    const nextSeqs = new Set<number>();
    for (let i = 0; i < this.props.units.length; i += 1) {
      const unit = this.props.units[i]!;
      if (unit.kind === 'post') nextSeqs.add(unit.entry.post.seq);
    }

    const prevHeadSeq = firstPostSeqOf(prevProps.units);
    const nextHeadSeq = firstPostSeqOf(this.props.units);
    const pinnedRootSeq =
      prevHeadSeq !== undefined && prevHeadSeq === nextHeadSeq ? nextHeadSeq : undefined;

    const scrollerRect = scroller.getBoundingClientRect();
    const scrollerTop = scrollerRect.top;
    const scrollerBottom = scrollerRect.bottom;

    let bestInViewportSeq: number | null = null;
    let bestInViewportOffset = Number.POSITIVE_INFINITY;
    let bestFallbackSeq: number | null = null;
    let bestFallbackOffset = Number.POSITIVE_INFINITY;

    for (const [seq, el] of this.props.getTurnElements()) {
      if (!nextSeqs.has(seq) || seq === pinnedRootSeq) continue;
      const rect = el.getBoundingClientRect();
      if (rect.bottom < scrollerTop) continue;
      const topOffset = rect.top - scrollerTop;
      if (rect.top <= scrollerBottom && topOffset < bestInViewportOffset) {
        bestInViewportOffset = topOffset;
        bestInViewportSeq = seq;
      }
      if (topOffset < bestFallbackOffset) {
        bestFallbackOffset = topOffset;
        bestFallbackSeq = seq;
      }
    }

    if (bestInViewportSeq !== null) {
      return { seq: bestInViewportSeq, topOffset: bestInViewportOffset };
    }
    if (bestFallbackSeq !== null) {
      return { seq: bestFallbackSeq, topOffset: bestFallbackOffset };
    }
    return null;
  }

  override componentDidUpdate(
    _prevProps: ScrollAnchorBoundaryProps,
    _prevState: Record<string, never>,
    snapshot: ScrollAnchorSnapshot | null,
  ): void {
    if (!snapshot) return;
    const scroller = this.props.getScroller();
    const el = this.props.getTurnElements().get(snapshot.seq);
    if (!scroller || !el) return;
    const delta = (el.getBoundingClientRect().top - scroller.getBoundingClientRect().top) - snapshot.topOffset;
    if (Math.abs(delta) >= 1) {
      runProgrammaticScroll(scroller, () => {
        scroller.scrollTop += delta;
      });
    }
    this.props.onScrollAdjusted(scroller.scrollTop);
  }

  override render(): ReactNode {
    return this.props.children;
  }
}
