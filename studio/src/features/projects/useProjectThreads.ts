import { runningAgentsFor } from '../../lib/threadActivity';
import { useMemo } from 'react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { sameIdentity } from '../../api/studioPermissions';
import { prettifyPlainTextMentions } from '../../lib/identityPrettifier';
import { parseToLocalDate } from '../../lib/localTime';
import type { Thread, ThreadPostItem } from '../../types/models';

export interface ProjectAttention {
  kind: 'execution' | 'spawn' | 'mention';
  id: string;
  thread: Thread;
  seq?: number;
  author?: string;
  createdAt?: string;
  preview: string;
}

export interface ProjectThreadRow {
  thread: Thread;
  latest?: ThreadPostItem;
  running: number;
  runningAgents: string[];
  pending: number;
  unread: number;
  attention: ProjectAttention[];
  preview: string;
  canPin: boolean;
}

export function postPreview(post: ThreadPostItem) {
  return excerpt(post.body.trim() || post.attachments.map((a) => a.name).join(', '));
}

function threadActivity(thread: Thread, viewer: string) {
  let latest: ThreadPostItem | undefined;
  const runningAgents = thread.status === 'open' ? runningAgentsFor(thread) : [];
  // List-only threads may have a mention sequence without the corresponding post.
  const mentions = new Set(thread.unhandledMentionSeqs);
  const attention: ProjectAttention[] = [];
  for (const item of thread.items) {
    if (item.type !== 'post') continue;
    if (!item.fusedIntoSeq && (!latest || item.seq > latest.seq) && (item.body.trim() || item.attachments.length)) {
      latest = item;
    }
    const mentioned = mentions.delete(item.seq) || item.unhandledMentionFor?.some((a) => sameIdentity(a, viewer));
    if (mentioned && !sameIdentity(item.author, viewer)) {
      attention.push({
        kind: 'mention', id: item.id, thread, seq: item.seq, author: item.author,
        createdAt: item.createdAt, preview: postPreview(item),
      });
    }
  }
  for (const seq of mentions) {
    const post = thread.unhandledMentions?.find((p) => p.seq === seq);
    attention.push({
      kind: 'mention', id: post?.id ?? String(seq), thread, seq,
      author: post?.author, createdAt: post?.createdAt, preview: post ? postPreview(post) : '',
    });
  }
  return { latest, runningAgents, attention, preview: latest ? postPreview(latest) : excerpt(thread.summary) };
}

export function useProjectThreads(threads: Thread[]): ProjectThreadRow[] {
  const { canDecideExecutionHold, canDecideSpawnRequest } = useStudioActions();
  const { viewer, getUnreadCountForThread, getPendingExecutionHoldsForThread, getPendingSpawnRequestsForThread, canPinThread } =
    useStudioSelector((s) => ({
      viewer: s.viewer, getUnreadCountForThread: s.getUnreadCountForThread, canPinThread: s.canPinThread,
      getPendingExecutionHoldsForThread: s.getPendingExecutionHoldsForThread,
      getPendingSpawnRequestsForThread: s.getPendingSpawnRequestsForThread,
    }), shallowEqual);

  return useMemo(() => threads.map((thread) => {
    const { latest, runningAgents, attention, preview } = threadActivity(thread, viewer);
    const closed = thread.status === 'closed';
    const holds = closed ? [] : getPendingExecutionHoldsForThread(thread.id);
    const requests = closed ? [] : getPendingSpawnRequestsForThread(thread.id);
    for (const hold of holds) {
      if (!canDecideExecutionHold(hold)) continue;
      attention.push({
        kind: 'execution', id: hold.id, thread, seq: hold.triggerPostSeq,
        author: hold.requesterAddress, createdAt: hold.createdAt, preview: excerpt(hold.payloadPreview || hold.reason),
      });
    }
    for (const request of requests) {
      if (!canDecideSpawnRequest(request)) continue;
      attention.push({
        kind: 'spawn', id: request.id, thread, seq: request.triggeredBySeq ?? undefined,
        author: request.requesterAddress, createdAt: request.createdAt,
        preview: excerpt([request.targetSite || request.siteId, request.model || request.harness, request.reason].filter(Boolean).join(' · ')),
      });
    }
    return {
      thread, latest, preview, running: runningAgents.length, runningAgents: [...new Set(runningAgents)], attention: closed ? [] : attention,
      unread: getUnreadCountForThread(thread), pending: holds.length + requests.length, canPin: canPinThread(thread),
    };
  }), [
    threads, viewer, getPendingExecutionHoldsForThread, getPendingSpawnRequestsForThread,
    canDecideExecutionHold, canDecideSpawnRequest, getUnreadCountForThread, canPinThread,
  ]);
}

// The demo also has local clock-only timestamps.
export function newestFirst(a: string, b: string) {
  const left = parseToLocalDate(a);
  const right = parseToLocalDate(b);
  return left && right ? right.getTime() - left.getTime() : b.localeCompare(a);
}

function excerpt(body: string) {
  const plain = prettifyPlainTextMentions(body.slice(0, 800), { mode: 'short-at-site' })
    .replace(/^#{1,6}\s+/gm, '').replace(/\*\*|`/g, '').replace(/\s+/g, ' ').trim();
  return plain.length > 200 ? plain.slice(0, 200) + '…' : plain;
}
