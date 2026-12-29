import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { parseToLocalDate } from '../../lib/localTime';
import { resolveLatestAgreementSeq } from '../../lib/threadStream';
import { getThreadMaxPostSeq } from '../../lib/threadSummaryController';
import type { Thread, ThreadPostItem } from '../../types/models';

export interface ProjectKnowledgeProps {
  threads: Thread[];
  projectId: string | null;
}

// The demo also has local clock-only timestamps.
export function newestFirst(a: string, b: string) {
  const left = parseToLocalDate(a);
  const right = parseToLocalDate(b);
  return left && right ? right.getTime() - left.getTime() : b.localeCompare(a);
}

function openThreads({ threads, projectId }: ProjectKnowledgeProps) {
  return threads.filter((thread) => thread.projectId === projectId && thread.status === 'open' && thread.syncStatus !== 'revoked');
}

export function recentArtifacts(props: ProjectKnowledgeProps) {
  return openThreads(props).flatMap((thread) => {
    const posts = thread.items.filter((item): item is ThreadPostItem => item.type === 'post');
    const bySeq = new Map(posts.map((post) => [post.seq, post]));
    return posts.filter((post) => post.attachments.length).map((post) => {
      const agreement = resolveLatestAgreementSeq(post.seq, bySeq);
      // Fuse retains the files on the agreement. Avoid listing those copies twice.
      const retained = agreement ? bySeq.get(agreement)?.attachments : undefined;
      const files = retained ? post.attachments.filter((file) => !retained.some((copy) =>
        copy.name === file.name && (copy.sha256 ? copy.sha256 === file.sha256 : copy.uri === file.uri))) : post.attachments;
      return { thread, post, files, agreement };
    });
  })
    .sort((a, b) => newestFirst(a.post.createdAt, b.post.createdAt) || b.post.seq - a.post.seq)
    .slice(0, 100)
    .flatMap(({ thread, post, files, agreement }) => files.map((file, index) => ({ thread, post, file, index, agreement })));
}

export function briefing(props: ProjectKnowledgeProps) {
  const threads = openThreads(props);
  const entries: { thread: Thread; post?: ThreadPostItem; time: string }[] = [];
  for (const thread of threads) {
    if (thread.summary.trim()) entries.push({ thread, time: thread.summaryUpdatedAt ?? '' });
    // Only committed Fuse posts name their sources. Exclude superseded agreements.
    for (const post of thread.items) {
      if (post.type === 'post' && post.fusedSourceSeqs?.length && post.fusedIntoSeq == null && post.body.trim()) {
        entries.push({ thread, post, time: post.createdAt });
      }
    }
  }
  entries.sort((a, b) => newestFirst(a.time, b.time) || (b.post?.seq ?? 0) - (a.post?.seq ?? 0));
  // Keep both kinds of evidence visible in the two-excerpt preview.
  const otherKind = entries.findIndex((entry) => Boolean(entry.post) !== Boolean(entries[0]?.post));
  if (otherKind > 1) entries.splice(1, 0, ...entries.splice(otherKind, 1));
  const coverage = new Set(entries.map(({ thread }) => thread)).size;
  return { entries, coverage, total: threads.length };
}

export function hasNewerPosts(thread: Thread) {
  if (thread.summaryPostSeq != null) {
    return Math.max(thread.currentSeq ?? 0, getThreadMaxPostSeq(thread)) > thread.summaryPostSeq;
  }
  const updated = thread.summaryUpdatedAt;
  return Boolean(updated && thread.items.some((item) => item.type === 'post' && newestFirst(item.createdAt, updated) < 0));
}

export function excerpt(body: string) {
  const plain = prettifyPlainTextMentions(body.slice(0, 800), { mode: 'short-at-site' })
    .replace(/^#{1,6}\s+/gm, '').replace(/\*\*|`/g, '').replace(/\s+/g, ' ').trim();
  return plain.length > 200 ? plain.slice(0, 200) + '…' : plain;
}
