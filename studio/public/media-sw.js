// Chobits Studio Media Streaming Service Worker
// Intercepts local `/_studio_media/*` subresource requests and streams upstream
// Share Server (`babylon`) and Workspace (`aigis`) responses with `Authorization: Bearer <grant>`
// and RFC 9110 `Range` (`206 Partial Content`) support — keeping credentials out of URLs and
// persistent storage.

const GRANT_EXPIRY_SKEW_MS = 2000;
const GRANT_REQUEST_TIMEOUT_MS = 10000;
const MAX_GRANT_CACHE_ENTRIES = 64;
const SHA256_RE = /^[0-9a-f]{64}$/;

// Strict browser-safe streamable media MIME allowlist (excludes `image/svg+xml` and active documents).
const ALLOWED_STREAM_MIMES = new Set([
  'image/png',
  'image/jpeg',
  'image/gif',
  'image/webp',
  'image/avif',
  'image/apng',
  'image/bmp',
  'image/x-icon',
  'audio/mpeg',
  'audio/wav',
  'audio/ogg',
  'audio/opus',
  'audio/mp4',
  'audio/aac',
  'audio/flac',
  'audio/webm',
  'video/mp4',
  'video/webm',
  'video/ogg',
  'video/quicktime',
  'video/x-matroska',
]);

const FORBIDDEN_DESTINATIONS = new Set(['document', 'iframe', 'frame', 'object', 'embed']);

/** @type {Map<string, { grant: string, origin: string, expiresAtMs: number }>} */
const grantCache = new Map();
/** @type {Map<string, Promise<{ grant: string, origin: string, expiresAtMs: number }>>} */
const inFlightGrants = new Map();

function getMediaPrefix() {
  try {
    const scope = self.registration && self.registration.scope ? self.registration.scope : '/';
    const basePath = new URL(scope, self.location.origin).pathname.replace(/\/+$/, '');
    return `${basePath}/_studio_media/`;
  } catch {
    return '/_studio_media/';
  }
}

function putGrantCache(key, entry) {
  if (grantCache.has(key)) {
    grantCache.delete(key);
  } else if (grantCache.size >= MAX_GRANT_CACHE_ENTRIES) {
    const oldest = grantCache.keys().next().value;
    if (oldest !== undefined) grantCache.delete(oldest);
  }
  grantCache.set(key, entry);
}

function getFreshGrant(key) {
  const entry = grantCache.get(key);
  if (!entry) return null;
  if (Date.now() + GRANT_EXPIRY_SKEW_MS >= entry.expiresAtMs) {
    grantCache.delete(key);
    return null;
  }
  return entry;
}

function encodePathSegments(relPath) {
  return relPath
    .split('/')
    .map((seg) => encodeURIComponent(seg))
    .join('/');
}

function parseMediaRoute(url, mediaPrefix) {
  const rest = url.pathname.slice(mediaPrefix.length);
  const slashIdx = rest.indexOf('/');
  if (slashIdx <= 0) return null;
  const kind = rest.slice(0, slashIdx);
  const afterKind = rest.slice(slashIdx + 1);
  const secondSlash = afterKind.indexOf('/');
  if (secondSlash <= 0) return null;

  let threadId;
  try {
    threadId = decodeURIComponent(afterKind.slice(0, secondSlash));
  } catch {
    return null;
  }
  if (!threadId) return null;

  const rawTarget = afterKind.slice(secondSlash + 1);
  if (!rawTarget) return null;

  if (kind === 'blob') {
    const sha256 = rawTarget.toLowerCase();
    if (!SHA256_RE.test(sha256)) return null;
    return {
      kind: 'blob',
      threadId,
      target: sha256,
      grantKey: `blob:${threadId}:${sha256}`,
      upstreamPath: `/fed/v1/blobs/${sha256}`,
    };
  }

  if (kind === 'ws') {
    const rawSegs = rawTarget.split('/');
    const decodedSegs = [];
    for (const seg of rawSegs) {
      let decoded;
      try {
        decoded = decodeURIComponent(seg);
      } catch {
        return null;
      }
      if (!decoded || decoded === '.' || decoded === '..' || decoded.includes('/') || decoded.includes('\\')) {
        return null;
      }
      decodedSegs.push(decoded);
    }
    const relPath = decodedSegs.join('/');
    return {
      kind: 'ws',
      threadId,
      target: relPath,
      grantKey: `ws:${threadId}`,
      upstreamPath: `/fed/v1/threads/${encodeURIComponent(threadId)}/files/${encodePathSegments(relPath)}`,
    };
  }

  return null;
}

async function resolveTargetClient(clientId) {
  if (clientId && self.clients && typeof self.clients.get === 'function') {
    const exact = await self.clients.get(clientId);
    if (exact) return exact;
  }
  if (self.clients && typeof self.clients.matchAll === 'function') {
    const windows = await self.clients.matchAll({ type: 'window', includeUncontrolled: false });
    if (windows && windows.length > 0) return windows[0];
  }
  return null;
}

async function requestGrantFromTab(clientId, preResolvedClient, route, forceRefresh) {
  const client = preResolvedClient || (await resolveTargetClient(clientId));
  if (!client) {
    throw Object.assign(new Error('No active Studio tab available to authorize media stream'), { status: 503 });
  }
  return new Promise((resolve, reject) => {
    const channel = new MessageChannel();
    const timer = setTimeout(() => {
      channel.port1.onmessage = null;
      reject(Object.assign(new Error('Timed out waiting for Studio media grant'), { status: 504 }));
    }, GRANT_REQUEST_TIMEOUT_MS);

    channel.port1.onmessage = (msgEvent) => {
      clearTimeout(timer);
      const data = msgEvent.data;
      if (data && data.ok && typeof data.grant === 'string' && data.grant) {
        let normalizedOrigin = '';
        try {
          normalizedOrigin = normalizeUpstreamOrigin(data.origin);
        } catch (err) {
          reject(err);
          return;
        }
        resolve({
          grant: data.grant,
          origin: normalizedOrigin,
          expiresAtMs: typeof data.expiresAtMs === 'number' ? data.expiresAtMs : Date.now() + 55000,
        });
      } else {
        const status = data && typeof data.status === 'number' ? data.status : 403;
        reject(Object.assign(new Error((data && data.error) || 'Media grant denied'), { status }));
      }
    };

    client.postMessage(
      {
        type: 'CHOBITS_REQUEST_MEDIA_GRANT',
        kind: route.kind,
        threadId: route.threadId,
        target: route.target,
        forceRefresh: Boolean(forceRefresh),
      },
      [channel.port2],
    );
  });
}

function normalizeUpstreamOrigin(rawOrigin) {
  if (!rawOrigin || typeof rawOrigin !== 'string') return '';
  const trimmed = rawOrigin.trim();
  if (!trimmed) return '';
  let parsed;
  try {
    parsed = new URL(trimmed);
  } catch {
    throw Object.assign(new Error('Invalid media upstream origin'), { status: 502 });
  }
  if ((parsed.protocol !== 'https:' && parsed.protocol !== 'http:') || parsed.username || parsed.password) {
    throw Object.assign(new Error('Disallowed media upstream origin'), { status: 502 });
  }
  return parsed.origin;
}

function releaseClientGrants(clientId) {
  if (!clientId) return;
  const prefix = `${clientId}::`;
  for (const key of grantCache.keys()) {
    if (key.startsWith(prefix)) grantCache.delete(key);
  }
  for (const key of inFlightGrants.keys()) {
    if (key.startsWith(prefix)) inFlightGrants.delete(key);
  }
}

async function obtainGrant(clientId, route, forceRefresh) {
  let targetClient = null;
  let effectiveClientId = typeof clientId === 'string' && clientId ? clientId : '';
  if (!effectiveClientId) {
    targetClient = await resolveTargetClient('');
    if (!targetClient) {
      throw Object.assign(new Error('No active Studio tab available to authorize media stream'), { status: 503 });
    }
    effectiveClientId =
      typeof targetClient.id === 'string' && targetClient.id ? targetClient.id : 'default';
  }

  const scopedKey = `${effectiveClientId}::${route.grantKey}`;
  if (!forceRefresh) {
    const cached = getFreshGrant(scopedKey);
    if (cached) return cached;
    const pending = inFlightGrants.get(scopedKey);
    if (pending) return pending;
  } else {
    grantCache.delete(scopedKey);
    inFlightGrants.delete(scopedKey);
  }

  const reqPromise = requestGrantFromTab(effectiveClientId, targetClient, route, forceRefresh)
    .then((fresh) => {
      // Only populate cache if this request wasn't cleared while in flight.
      if (inFlightGrants.get(scopedKey) === reqPromise) {
        putGrantCache(scopedKey, fresh);
      }
      return fresh;
    })
    .finally(() => {
      if (inFlightGrants.get(scopedKey) === reqPromise) {
        inFlightGrants.delete(scopedKey);
      }
    });

  inFlightGrants.set(scopedKey, reqPromise);
  return reqPromise;
}

function isCrossOrigin(origin) {
  if (!origin) return false;
  try {
    return new URL(origin).origin !== self.location.origin;
  } catch {
    return false;
  }
}

function cancelBodySafe(res) {
  if (res && res.body && typeof res.body.cancel === 'function') {
    res.body.cancel().catch(() => {});
  }
}

async function fetchUpstream(request, route, grantEntry) {
  const upstreamUrl = new URL(route.upstreamPath, grantEntry.origin || self.location.origin).toString();
  const headers = new Headers();
  headers.set('Authorization', `Bearer ${grantEntry.grant}`);
  if (route.kind === 'ws') {
    headers.set('Accept', 'application/octet-stream');
  }
  const range = request.headers.get('Range');
  if (range) headers.set('Range', range);
  const ifRange = request.headers.get('If-Range');
  if (ifRange) headers.set('If-Range', ifRange);

  return self.fetch(upstreamUrl, {
    method: request.method === 'HEAD' ? 'HEAD' : 'GET',
    credentials: isCrossOrigin(grantEntry.origin) ? 'omit' : 'same-origin',
    headers,
    cache: 'no-store',
  });
}

function upstreamUnavailableResponse() {
  return new Response('Upstream media service unreachable', {
    status: 502,
    headers: {
      'Content-Type': 'text/plain; charset=utf-8',
      'Cache-Control': 'private, no-store',
    },
  });
}

async function handleMediaFetch(event, route, mimeType) {
  let grantEntry;
  try {
    grantEntry = await obtainGrant(event.clientId, route, false);
  } catch (err) {
    const status = err && typeof err.status === 'number' ? err.status : 503;
    return new Response(err instanceof Error ? err.message : 'Media authorization failed', {
      status,
      headers: {
        'Content-Type': 'text/plain; charset=utf-8',
        'Cache-Control': 'private, no-store',
      },
    });
  }

  let upstream;
  try {
    upstream = await fetchUpstream(event.request, route, grantEntry);
  } catch {
    return upstreamUnavailableResponse();
  }

  if (upstream.status === 401 || upstream.status === 403) {
    try {
      const refreshed = await obtainGrant(event.clientId, route, true);
      cancelBodySafe(upstream);
      try {
        upstream = await fetchUpstream(event.request, route, refreshed);
      } catch {
        return upstreamUnavailableResponse();
      }
    } catch {
      /* return original 401/403 response */
    }
  }

  const outHeaders = new Headers();
  outHeaders.set('X-Content-Type-Options', 'nosniff');
  outHeaders.set('Content-Security-Policy', "sandbox; default-src 'none'");
  outHeaders.set('Cache-Control', 'private, no-store');

  if (upstream.status === 200 || upstream.status === 206) {
    outHeaders.set('Content-Type', mimeType);
    outHeaders.set('Content-Disposition', 'inline');
  } else {
    const errCt = upstream.headers.get('Content-Type');
    if (errCt) outHeaders.set('Content-Type', errCt);
  }

  for (const h of ['Content-Length', 'Content-Range', 'Accept-Ranges', 'ETag']) {
    const val = upstream.headers.get(h);
    if (val !== null) outHeaders.set(h, val);
  }
  if ((upstream.status === 200 || upstream.status === 206) && !outHeaders.has('Accept-Ranges')) {
    outHeaders.set('Accept-Ranges', 'bytes');
  }

  const isHead = event.request.method === 'HEAD';
  if (isHead) {
    cancelBodySafe(upstream);
  }

  return new Response(isHead ? null : upstream.body, {
    status: upstream.status,
    statusText: upstream.statusText,
    headers: outHeaders,
  });
}

self.addEventListener('install', (event) => {
  if (typeof event.addRoutes === 'function') {
    const mediaPrefix = getMediaPrefix();
    try {
      event.addRoutes([
        { condition: { urlPattern: `${mediaPrefix}*` }, source: 'fetch-event' },
        { condition: { not: { urlPattern: `${mediaPrefix}*` } }, source: 'network' },
      ]);
    } catch {
      /* ignore browsers with partial static routing support */
    }
  }
  event.waitUntil(self.skipWaiting());
});

self.addEventListener('activate', (event) => {
  event.waitUntil(self.clients.claim());
});

self.addEventListener('message', (event) => {
  if (!event.data || typeof event.data !== 'object') return;
  if (event.data.type === 'CHOBITS_CLEAR_MEDIA_GRANTS') {
    grantCache.clear();
    inFlightGrants.clear();
    return;
  }
  if (event.data.type === 'CHOBITS_RELEASE_CLIENT_GRANTS') {
    const senderId =
      (event.source && typeof event.source.id === 'string' && event.source.id) ||
      (typeof event.data.clientId === 'string' ? event.data.clientId : '');
    if (senderId) releaseClientGrants(senderId);
  }
});

self.addEventListener('fetch', (event) => {
  const mediaPrefix = getMediaPrefix();
  const url = new URL(event.request.url);
  if (url.origin !== self.location.origin || !url.pathname.startsWith(mediaPrefix)) {
    return;
  }

  if (event.request.method !== 'GET' && event.request.method !== 'HEAD') {
    event.respondWith(new Response('Method Not Allowed', { status: 405 }));
    return;
  }

  if (event.request.mode === 'navigate' || FORBIDDEN_DESTINATIONS.has(event.request.destination)) {
    event.respondWith(new Response('Forbidden', { status: 403 }));
    return;
  }

  const mime = (url.searchParams.get('mime') || '').trim().toLowerCase();
  if (!ALLOWED_STREAM_MIMES.has(mime)) {
    event.respondWith(new Response('Unsupported media type', { status: 403 }));
    return;
  }

  const route = parseMediaRoute(url, mediaPrefix);
  if (!route) {
    event.respondWith(new Response('Invalid media route', { status: 400 }));
    return;
  }

  event.respondWith(handleMediaFetch(event, route, mime));
});
