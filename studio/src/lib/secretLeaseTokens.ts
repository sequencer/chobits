import { useSyncExternalStore } from 'react';
import type { MintedSecretLease } from '../types/models';
import { registerSessionCleanup } from '../api/sessionCleanup';

type DraftKey = string | null;
type Grants = readonly MintedSecretLease[];
const EMPTY: Grants = [];

// One composer per local thread and one opening draft. Only these explicit
// attachments authorize a grant. Draft text, including quotes, is inert.
const pending = new Map<DraftKey, Grants>();
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

function publish() {
  for (const listener of listeners) listener();
}

export function getDraftSecretGrants(threadId: DraftKey): Grants {
  const grants = pending.get(threadId);
  return grants?.length ? grants : EMPTY;
}
export function useDraftSecretGrants(threadId: DraftKey) {
  return useSyncExternalStore(subscribe, () => getDraftSecretGrants(threadId), () => EMPTY);
}

// An asynchronous mint must never attach to a different draft after a send,
// removal, discard or logout. The snapshot is unique even for a blank draft.
export function beginDraftSecretMint(threadId: DraftKey) {
  const current = getDraftSecretGrants(threadId);
  const snapshot = current.length ? current : [];
  pending.set(threadId, snapshot);
  return (grants: Grants): boolean => {
    if (pending.get(threadId) !== snapshot || !grants.length) return false;
    const next = new Map(snapshot.map((grant) => [grant.secretId, grant]));
    for (const grant of grants) {
      if (!grant.siteId || !grant.secretId || !grant.secretName || !grant.leaseId) return false;
      next.set(grant.secretId, grant);
    }
    pending.set(threadId, [...next.values()]);
    publish();
    return true;
  };
}

export function removeDraftSecretGrant(threadId: DraftKey, leaseId: string) {
  pending.set(threadId, getDraftSecretGrants(threadId).filter((grant) => grant.leaseId !== leaseId));
  publish();
}

export function discardDraftSecretLeases(threadId: DraftKey) {
  if (pending.delete(threadId)) publish();
}

// After sending, an empty snapshot reserves the retry for the submitted
// draft. Editing its replacement cancels that reservation, even if the
// replacement contains only quotes, files, or text later deleted.
export function cancelDraftSecretRetry(threadId: DraftKey) {
  if (pending.get(threadId)?.length === 0) pending.delete(threadId);
}

export function clearMintedSecretLeases() {
  pending.clear();
  publish();
}
registerSessionCleanup(clearMintedSecretLeases);

export function submitDraftSecretLeases(threadId: DraftKey) {
  const previous = getDraftSecretGrants(threadId);
  if (!previous.length) {
    discardDraftSecretLeases(threadId);
    return undefined;
  }
  const next: Grants = [];
  pending.set(threadId, next);
  publish();
  return () => {
    if (pending.get(threadId) !== next) return;
    pending.set(threadId, previous);
    publish();
  };
}

export const grantReference = ({ secretName, siteId }: MintedSecretLease) => `🔒$${secretName}@${siteId}`;

export function appendGrantReferences(text: string, grants: Grants) {
  return grants.length ? [text, grants.map(grantReference).join(' ')].filter(Boolean).join('\n\n') : text;
}
