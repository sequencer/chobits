import { getWorkspaceReadGrant, requestBlobReadGrant } from './httpClient';
import {
  configureMediaGrantResolver,
  ensureMediaServiceWorker,
  type MediaGrantResolver,
} from '../lib/mediaServiceWorker';

/**
 * Concrete Studio grant resolver wired into the media Service Worker bridge at the
 * application composition boundary (keeps `src/lib/` acyclic and decoupled from `httpClient`).
 */
export const studioMediaGrantResolver: MediaGrantResolver = ({
  kind,
  threadId,
  target,
  forceRefresh,
}) =>
  kind === 'ws'
    ? getWorkspaceReadGrant(threadId, forceRefresh)
    : requestBlobReadGrant(target, threadId);

export function initStudioMediaStreaming(): void {
  configureMediaGrantResolver(studioMediaGrantResolver);
  ensureMediaServiceWorker(studioMediaGrantResolver);
}
