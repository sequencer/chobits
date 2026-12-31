import { useCallback, useEffect, useLayoutEffect, useRef, useState, useSyncExternalStore, type RefCallback } from 'react';
import { registerSessionCleanup } from '../api/sessionCleanup';
import {
  buildMediaStreamUrl,
  isMediaServiceWorkerReady,
  subscribeMediaServiceWorker,
  type MediaStreamDescriptor,
} from './mediaServiceWorker';
import {
  AUTO_INLINE_MEDIA_MAX_BYTES,
  classifyExternalHttpsMediaKind,
  listAllowlistedStreamMimes,
  normalizeBaseMimeType,
  resolveSafeMediaInfo,
  type MediaPreviewKind,
  type SafeMediaInfo,
} from './mediaTypes';

export type { MediaPreviewKind, MediaStreamDescriptor, SafeMediaInfo };
export {
  AUTO_INLINE_MEDIA_MAX_BYTES,
  classifyExternalHttpsMediaKind,
  listAllowlistedStreamMimes,
  resolveSafeMediaInfo,
};

const MAX_CACHED_IDLE_ITEMS = 32;
const MAX_CACHED_IDLE_BYTES = 96 * 1024 * 1024;
const MAX_STAGED_MEDIA_ITEMS = 32;
const STAGED_SHA256_RE = /^[0-9a-f]{64}$/i;

interface CacheEntry {
  key: string;
  url: string | null;
  byteSize: number;
  refCount: number;
  lastUsedAt: number;
  inFlight: Promise<string> | null;
}

const mediaUrlCache = new Map<string, CacheEntry>();
// Invalidated entries are unavailable to new viewers but still owned by existing ones.
const retiredEntries = new Set<CacheEntry>();
const stagedMediaBlobs = new Map<string, Blob>();
let stagedMediaBytes = 0;

/**
 * Cache an in-memory uploaded `Blob`/`File` by SHA-256 so composer image previews
 * render immediately without re-downloading bytes that are already in browser memory.
 */
export function rememberStagedMediaBlob(sha256: string, blob: Blob): void {
  const key = sha256.trim().toLowerCase();
  if (!STAGED_SHA256_RE.test(key)) return;
  if (blob.size > AUTO_INLINE_MEDIA_MAX_BYTES) return;

  const existing = stagedMediaBlobs.get(key);
  if (existing) {
    stagedMediaBytes = Math.max(0, stagedMediaBytes - existing.size);
    stagedMediaBlobs.delete(key);
  }
  stagedMediaBlobs.set(key, blob);
  stagedMediaBytes += blob.size;

  while (
    stagedMediaBlobs.size > MAX_STAGED_MEDIA_ITEMS ||
    (stagedMediaBytes > MAX_CACHED_IDLE_BYTES && stagedMediaBlobs.size > 1)
  ) {
    const oldestKey = stagedMediaBlobs.keys().next().value;
    if (oldestKey === undefined) break;
    const removed = stagedMediaBlobs.get(oldestKey);
    stagedMediaBlobs.delete(oldestKey);
    if (removed) stagedMediaBytes = Math.max(0, stagedMediaBytes - removed.size);
  }
}

export function getStagedMediaBlob(sha256?: string | null): Blob | null {
  if (!sha256) return null;
  const key = sha256.trim().toLowerCase();
  const found = stagedMediaBlobs.get(key);
  if (!found) return null;
  // Refresh insertion order for LRU eviction.
  stagedMediaBlobs.delete(key);
  stagedMediaBlobs.set(key, found);
  return found;
}

function revokeObjectUrlSafe(url: string | null): void {
  if (!url) return;
  if (typeof URL !== 'undefined' && typeof URL.revokeObjectURL === 'function') {
    try {
      URL.revokeObjectURL(url);
    } catch {
      /* ignore revoke errors */
    }
  }
}

function evictIdleEntries(): void {
  const idle: CacheEntry[] = [];
  let idleBytes = 0;
  for (const entry of mediaUrlCache.values()) {
    if (entry.refCount === 0 && entry.url) {
      idle.push(entry);
      idleBytes += entry.byteSize;
    }
  }
  if (idle.length <= MAX_CACHED_IDLE_ITEMS && idleBytes <= MAX_CACHED_IDLE_BYTES) return;
  idle.sort((a, b) => a.lastUsedAt - b.lastUsedAt);
  let remainingItems = idle.length;
  let remainingBytes = idleBytes;
  for (const entry of idle) {
    if (remainingItems <= MAX_CACHED_IDLE_ITEMS && remainingBytes <= MAX_CACHED_IDLE_BYTES) break;
    mediaUrlCache.delete(entry.key);
    revokeObjectUrlSafe(entry.url);
    remainingItems -= 1;
    remainingBytes -= entry.byteSize;
  }
}

export function invalidateMediaObjectUrl(cacheKey: string, expectedUrl?: string): void {
  const entry = mediaUrlCache.get(cacheKey);
  if (!entry || (expectedUrl && entry.url !== expectedUrl)) return;
  mediaUrlCache.delete(cacheKey);
  if (!entry.url) return;
  if (entry.refCount === 0) revokeObjectUrlSafe(entry.url);
  else retiredEntries.add(entry);
}

export function clearMediaObjectUrlCache(): void {
  for (const entry of mediaUrlCache.values()) {
    revokeObjectUrlSafe(entry.url);
  }
  mediaUrlCache.clear();
  for (const entry of retiredEntries) revokeObjectUrlSafe(entry.url);
  retiredEntries.clear();
  stagedMediaBlobs.clear();
  stagedMediaBytes = 0;
}

registerSessionCleanup(clearMediaObjectUrlCache);

function stampSafeBlobMime(blob: Blob, mimeType: string): Blob {
  if (normalizeBaseMimeType(blob.type) === mimeType) return blob;
  if (typeof blob.slice === 'function') {
    return blob.slice(0, blob.size, mimeType);
  }
  return new Blob([blob], { type: mimeType });
}

function retainEntry(entry: CacheEntry): () => void {
  entry.refCount += 1;
  entry.lastUsedAt = Date.now();
  let released = false;
  return () => {
    if (released) return;
    released = true;
    entry.refCount -= 1;
    if (entry.refCount !== 0) return;
    if (retiredEntries.delete(entry)) {
      revokeObjectUrlSafe(entry.url);
      return;
    }
    if (mediaUrlCache.get(entry.key) !== entry) return;
    entry.lastUsedAt = Date.now();
    if (!entry.url && !entry.inFlight) mediaUrlCache.delete(entry.key);
    else evictIdleEntries();
  };
}

/**
 * Acquire a ref-counted, deduplicated `blob:` object URL for an authorized media resource.
 * Stamps the allowlisted MIME type zero-copy via `blob.slice` before calling `URL.createObjectURL`.
 */
export function acquireMediaObjectUrl(
  cacheKey: string,
  mimeType: string,
  loader: () => Promise<Blob>,
): { promise: Promise<string>; release: () => void } {
  let entry = mediaUrlCache.get(cacheKey);
  if (!entry) {
    entry = {
      key: cacheKey,
      url: null,
      byteSize: 0,
      refCount: 0,
      lastUsedAt: Date.now(),
      inFlight: null,
    };
    mediaUrlCache.set(cacheKey, entry);
  }
  const release = retainEntry(entry);

  if (entry.url) {
    return { promise: Promise.resolve(entry.url), release };
  }

  let promise = entry.inFlight;
  if (!promise) {
    const activeEntry = entry;
    promise = loader()
      .then((rawBlob) => {
        if (typeof URL === 'undefined' || typeof URL.createObjectURL !== 'function') {
          throw new Error('Object URLs are unavailable in this environment');
        }
        const typed = stampSafeBlobMime(rawBlob, mimeType);
        const createdUrl = URL.createObjectURL(typed);
        // If cache was cleared or invalidated while in-flight, revoke immediately and do not reinsert.
        if (mediaUrlCache.get(cacheKey) !== activeEntry) {
          revokeObjectUrlSafe(createdUrl);
          throw new Error('Media session was reset');
        }
        activeEntry.url = createdUrl;
        activeEntry.byteSize = typed.size;
        activeEntry.inFlight = null;
        activeEntry.lastUsedAt = Date.now();
        if (activeEntry.refCount === 0) {
          evictIdleEntries();
        }
        return createdUrl;
      })
      .catch((err) => {
        if (mediaUrlCache.get(cacheKey) === activeEntry) {
          activeEntry.inFlight = null;
          if (!activeEntry.url) {
            mediaUrlCache.delete(cacheKey);
          }
        }
        throw err;
      });
    activeEntry.inFlight = promise;
  }

  return { promise, release };
}

// Deliver a cache hit synchronously under a retained reference. A null loader
// allows large previews to share an existing URL without starting a download.
function subscribeMediaUrl(
  cacheKey: string,
  mimeType: string,
  loader: (() => Promise<Blob>) | null,
  onUrl: (url: string | null) => void,
  onError: (error: unknown) => void,
) {
  const entry = mediaUrlCache.get(cacheKey);
  if (entry?.url) {
    const release = retainEntry(entry);
    onUrl(entry.url);
    return release;
  }

  onUrl(null);
  if (!loader) return;
  const { promise, release } = acquireMediaObjectUrl(cacheKey, mimeType, loader);
  let active = true;
  void promise.then(
    (url) => { if (active) onUrl(url); },
    (error: unknown) => { if (active) onError(error); },
  );
  return () => {
    active = false;
    release();
  };
}

export type MediaObjectUrlStatus = 'idle' | 'deferred' | 'loading' | 'ready' | 'error';

export interface UseMediaObjectUrlOptions {
  cacheKey: string | null;
  mimeType: string | null;
  enabled: boolean;
  fallbackUrl: string | null;
  sizeBytes?: number;
  lazy?: boolean;
  stream?: MediaStreamDescriptor | null;
  loader: () => Promise<Blob>;
  formatError?: (err: unknown) => string;
}

export interface UseMediaObjectUrlResult {
  status: MediaObjectUrlStatus;
  url: string | null;
  error: string | null;
  containerRef: RefCallback<HTMLElement>;
  loadNow: () => void;
  retry: () => void;
  onMediaError: () => void;
}

export function useMediaObjectUrl({
  cacheKey,
  mimeType,
  enabled,
  fallbackUrl,
  sizeBytes,
  lazy = true,
  stream,
  loader,
  formatError,
}: UseMediaObjectUrlOptions): UseMediaObjectUrlResult {
  const swReady = useSyncExternalStore(
    subscribeMediaServiceWorker,
    isMediaServiceWorkerReady,
    () => false,
  );
  const [swFallbackKey, setSwFallbackKey] = useState<string | null>(null);
  const useSwStreaming = Boolean(
    enabled &&
      swReady &&
      stream &&
      mimeType &&
      mimeType !== 'image/svg+xml' &&
      swFallbackKey !== cacheKey,
  );

  // Vite statically folds `import.meta.env.MODE === 'test'` to `false` in production builds.
  const supportsObserver =
    lazy &&
    import.meta.env.MODE !== 'test' &&
    typeof window !== 'undefined' &&
    typeof IntersectionObserver !== 'undefined';

  const [isVisible, setIsVisible] = useState(!supportsObserver);
  const [manualLoadKey, setManualLoadKey] = useState<string | null>(null);
  const [retryCount, setRetryCount] = useState(0);
  const requestKey = cacheKey ? `${cacheKey}::${retryCount}` : null;
  const [state, setState] = useState<{
    requestKey: string | null;
    status: MediaObjectUrlStatus;
    url: string | null;
    error: string | null;
  }>({ requestKey: null, status: 'idle', url: null, error: null });

  const loaderRef = useRef(loader);
  const formatErrorRef = useRef(formatError);
  const isVisibleRef = useRef(!supportsObserver);
  useLayoutEffect(() => {
    loaderRef.current = loader;
    formatErrorRef.current = formatError;
    isVisibleRef.current = isVisible;
  });

  const observerRef = useRef<IntersectionObserver | null>(null);
  const containerRef = useCallback<RefCallback<HTMLElement>>(
    (node) => {
      if (observerRef.current) {
        observerRef.current.disconnect();
        observerRef.current = null;
      }
      if (!node || !supportsObserver || isVisibleRef.current) return;
      const obs = new IntersectionObserver(
        (entries) => {
          if (entries.some((e) => e.isIntersecting)) {
            isVisibleRef.current = true;
            setIsVisible(true);
            obs.disconnect();
            if (observerRef.current === obs) observerRef.current = null;
          }
        },
        { rootMargin: '300px' },
      );
      observerRef.current = obs;
      obs.observe(node);
    },
    [supportsObserver],
  );

  useEffect(
    () => () => {
      observerRef.current?.disconnect();
      observerRef.current = null;
    },
    [],
  );

  const isOversized =
    typeof sizeBytes === 'number' && sizeBytes > AUTO_INLINE_MEDIA_MAX_BYTES;
  const userRequested = Boolean(cacheKey && manualLoadKey === cacheKey);
  const cacheOnly = isOversized && !userRequested;
  const shouldAcquire = Boolean(
    !useSwStreaming && enabled && cacheKey && mimeType && (userRequested || isVisible),
  );

  // Acquire during commit, after the previous viewer releases its reference
  // and before paint. An uncommitted render must never borrow or retain a URL.
  useLayoutEffect(() => {
    if (!shouldAcquire || !cacheKey || !mimeType || !requestKey) return undefined;
    return subscribeMediaUrl(
      cacheKey,
      mimeType,
      cacheOnly ? null : () => loaderRef.current(),
      (url) => {
        if (url) {
          setState({ requestKey, status: 'ready', url, error: null });
        } else {
          setState((previous) => previous.requestKey === requestKey
            ? { requestKey: null, status: 'idle', url: null, error: null }
            : previous);
        }
      },
      (err) => {
        const msg = formatErrorRef.current
          ? formatErrorRef.current(err)
          : err instanceof Error
            ? err.message
            : String(err);
        setState({ requestKey, status: 'error', url: null, error: msg });
      },
    );
  }, [shouldAcquire, cacheOnly, cacheKey, mimeType, requestKey]);

  const loadNow = useCallback(() => {
    if (cacheKey) setManualLoadKey(cacheKey);
  }, [cacheKey]);

  const retry = useCallback(() => {
    if (useSwStreaming && cacheKey) {
      setSwFallbackKey(cacheKey);
      setManualLoadKey(cacheKey);
      return;
    }
    if (cacheKey) setManualLoadKey(cacheKey);
    setRetryCount((n) => n + 1);
  }, [cacheKey, useSwStreaming]);

  const onMediaError = useCallback(() => {
    if (useSwStreaming && cacheKey) {
      setSwFallbackKey(cacheKey);
      // Respect the 32 MiB OOM guard: auto-fallback to `blob:` only when within inline limits;
      // oversized media transitions to `'deferred'` until the user explicitly clicks Load preview.
      if (!isOversized) {
        isVisibleRef.current = true;
        setIsVisible(true);
      }
      return;
    }
    if (cacheKey && requestKey) {
      if (state.url) invalidateMediaObjectUrl(cacheKey, state.url);
      setState({ requestKey, status: 'error', url: null, error: null });
    }
  }, [cacheKey, isOversized, requestKey, state.url, useSwStreaming]);

  if (!enabled) {
    return {
      status: fallbackUrl ? 'ready' : 'idle',
      url: fallbackUrl,
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  if (useSwStreaming && stream && mimeType) {
    return {
      status: 'ready',
      url: buildMediaStreamUrl(stream, mimeType),
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  if (!cacheKey || !mimeType || !requestKey) {
    return {
      status: 'idle',
      url: null,
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  if (cacheOnly && state.requestKey !== requestKey) {
    return {
      status: 'deferred',
      url: null,
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  if (!shouldAcquire) {
    return {
      status: 'idle',
      url: null,
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  if (state.requestKey !== requestKey) {
    return {
      status: 'loading',
      url: null,
      error: null,
      containerRef,
      loadNow,
      retry,
      onMediaError,
    };
  }

  return {
    status: state.status,
    url: state.url,
    error: state.error,
    containerRef,
    loadNow,
    retry,
    onMediaError,
  };
}
