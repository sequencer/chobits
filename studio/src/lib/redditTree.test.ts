import { describe, expect, it } from 'vitest';
import { INITIAL_MAIL_HOLDS, INITIAL_THREADS } from '../api/demoData';
import { ancestorSeqsOf, buildRedditCommentTree } from './redditTree';

describe('buildRedditCommentTree', () => {
  it('nests th-42 branch replies under #2 and attaches pending mail gate holds', () => {
    const thread42 = INITIAL_THREADS.find((t) => t.id === 'th-42');
    expect(thread42).toBeDefined();

    const tree = buildRedditCommentTree(thread42!, INITIAL_MAIL_HOLDS);
    expect(tree.roots.map((r) => r.post.seq)).toEqual([1]);

    const root = tree.roots[0]!;
    expect(root.descendantCount).toBe(6);
    expect(root.children.map((c) => c.post.seq)).toEqual([2]);

    const node2 = root.children[0]!;
    expect(node2.children.map((c) => c.post.seq)).toEqual([3, 6]);

    const branch3 = node2.children[0]!;
    const branch6 = node2.children[1]!;

    // Older resolved sub-branch collapses by default while the active branch with pending hold stays open.
    expect(branch3.subtreeMaxSeq).toBe(5);
    expect(branch3.subtreeHasPendingHold).toBe(false);
    expect(branch3.defaultCollapsed).toBe(true);

    expect(branch6.subtreeMaxSeq).toBe(7);
    expect(branch6.subtreeHasPendingHold).toBe(true);
    expect(branch6.defaultCollapsed).toBe(false);
    const node7 = branch6.children[0]!;
    expect(node7.post.seq).toBe(7);
    expect(node7.holds.some((h) => h.id === 'hold-42-01' && h.status === 'pending')).toBe(
      true,
    );
  });

  it('computes ancestor chain for jump expansion without cycles', () => {
    const thread42 = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const tree = buildRedditCommentTree(thread42, INITIAL_MAIL_HOLDS);
    expect(ancestorSeqsOf(tree.parentBySeq, 5)).toEqual([4, 3, 2, 1]);
    expect(ancestorSeqsOf(tree.parentBySeq, 7)).toEqual([6, 2, 1]);
    expect(ancestorSeqsOf(tree.parentBySeq, 1)).toEqual([]);
  });
});
