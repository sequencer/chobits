import {
  Children,
  cloneElement,
  createContext,
  isValidElement,
  memo,
  useContext,
  useMemo,
  useRef,
  type MutableRefObject,
  type ReactNode,
} from 'react';
import { Locked } from '@carbon/icons-react';
import { durationModerate01 } from '@carbon/motion';
import 'streamdown/styles.css';
import { Streamdown, defaultComponents, type Components } from 'streamdown/core';
import { StudioStoreContext, useOptionalStudioSelector } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import { Avatar } from '../components/Avatar';
import { IdentityBadge } from '../components/IdentityBadge';
import type { Attachment, Identity } from '../types/models';
import { parseChobitsBlobUri, resolveBlobHttpUrl } from './blobUri';
import {
  DELETED_ACCOUNT_LABEL,
  formatVisibleName,
  resolveUniqueBareMention,
  stripAddressUuids,
} from './identityPrettifier';
import {
  STUDIO_CONTROLS,
  STUDIO_DISABLED_AUTOLINKS,
  STUDIO_REHYPE_PLUGINS,
  buildChobitsRemarkPlugins,
  isAllowedRenderedImageSrc,
  isAllowedRenderedLinkHref,
  useStudioStreamdownPlugins,
} from './streamdownPlugins';
import { toHeadingSlug } from './wikiToc';

export interface MarkdownBodyProps {
  text: string;
  attachments?: readonly Attachment[];
  mode?: 'static' | 'streaming';
  isStreaming?: boolean;
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
  onOpenChain?: (seq: number) => void;
  openChainLabel?: string;
}

const MENTION_LOCAL_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const MENTION_SITE_PART = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const HEX_UUID_PART = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

const SECRET_PARTS = [
  'chobits-secret:\\/\\/(?<secretToken>[A-Za-z0-9_-]{16,128})\\/(?<secretName>[A-Za-z_][A-Za-z0-9_]*)(?![A-Za-z0-9_/-])',
  '🔒\\$(?<magicSecretName>[A-Za-z_][A-Za-z0-9_]*)',
];
const MENTION_PARTS = [
  `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~[A-Za-z0-9._-]+)?)`,
  `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
  `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
];

const FULL_ENRICH_RE = new RegExp(
  [
    ...SECRET_PARTS,
    'chobits-blob:\\/\\/sha256\\/(?<blobBareSha>[0-9a-f]{64})\\/(?<blobBareName>[^\\s)]+)',
    'chobits-file:\\/\\/(?<fileRaw>[A-Za-z0-9._/\\-]+)',
    ...MENTION_PARTS,
    '(?<seqPrefix>^|[\\s(（])#(?<seqNum>\\d+)\\b',
  ].join('|'),
  'g',
);

const GFM_ENRICH_RE = new RegExp([...SECRET_PARTS, ...MENTION_PARTS].join('|'), 'g');
const INLINE_MENTION_RE = new RegExp(['`(?<inlineCode>[^`]+)`', ...MENTION_PARTS].join('|'), 'g');
const FAST_SKIP_RE = /[@#~`$]|chobits-/;

const EMPTY_IDENTITIES: readonly Identity[] = [];
const EMPTY_SHA_SET: ReadonlySet<string> = new Set();
const bareMentionCache = new WeakMap<readonly Identity[], Map<string, Identity | null>>();

function resolveBareCached(bare: string, identities: readonly Identity[]): Identity | null {
  let map = bareMentionCache.get(identities);
  if (!map) {
    map = new Map<string, Identity | null>();
    bareMentionCache.set(identities, map);
  }
  const key = bare.toLowerCase();
  if (map.has(key)) return map.get(key) ?? null;
  const resolved = resolveUniqueBareMention(bare, identities) ?? null;
  map.set(key, resolved);
  return resolved;
}

export function renderMentionNode(rawAddress: string, key: string, hasStudio: boolean): ReactNode {
  if (hasStudio) return <IdentityBadge key={key} asMentionChip address={rawAddress} />;
  if (isDeletedSentinelAddress(rawAddress)) {
    return (
      <span key={key} className="gl-id gl-mention-chip is-deleted">
        <span className="id-name">{DELETED_ACCOUNT_LABEL}</span>
      </span>
    );
  }
  return (
    <span key={key} className="gl-id gl-mention-chip">
      <span className="id-at">@</span>
      <span className="id-name">{formatVisibleName(rawAddress)}</span>
    </span>
  );
}

interface MarkdownCallbacks {
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
  onOpenChain?: (seq: number) => void;
}

export interface MarkdownRenderContextValue {
  identities: readonly Identity[];
  hasStudio: boolean;
  allowedBlobShas?: ReadonlySet<string>;
  openChainLabel?: string;
  hasOpenChain: boolean;
  callbacksRef: MutableRefObject<MarkdownCallbacks>;
  wikiMode?: 'static' | 'streaming';
  tocByLine?: ReadonlyMap<number, string>;
  wrapImagesInLinks: boolean;
  fullEnrich: boolean;
}

const DEFAULT_CALLBACKS_REF: MutableRefObject<MarkdownCallbacks> = { current: {} };

export const MarkdownRenderContext = createContext<MarkdownRenderContextValue>({
  identities: EMPTY_IDENTITIES,
  hasStudio: false,
  hasOpenChain: false,
  callbacksRef: DEFAULT_CALLBACKS_REF,
  wrapImagesInLinks: true,
  fullEnrich: true,
});

function enrichTextSegment(
  text: string,
  keyPrefix: string,
  ctx: MarkdownRenderContextValue,
): ReactNode {
  if (!FAST_SKIP_RE.test(text)) return text;
  const pattern = ctx.fullEnrich ? FULL_ENRICH_RE : GFM_ENRICH_RE;
  pattern.lastIndex = 0;
  let match = pattern.exec(text);
  if (!match) return stripAddressUuids(text);

  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;

  do {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }
    const tokenKey = `${keyPrefix}-t-${tokenIdx++}`;
    const g = match.groups ?? {};

    if (g.secretName !== undefined || g.magicSecretName !== undefined) {
      const secName = g.secretName ?? g.magicSecretName!;
      nodes.push(
        <span
          key={tokenKey}
          className="cb-secret-lease-pill"
          data-secret-name={secName}
          title={`Leased secret $${secName}`}
        >
          <Locked size={12} aria-hidden="true" />
          <span className="cb-secret-lease-pill__name">${secName}</span>
        </span>,
      );
    } else if (g.blobBareSha !== undefined && g.blobBareName !== undefined) {
      const blobName = g.blobBareName.replace(/[.,:;。，]+$/, '');
      const trailing = g.blobBareName.slice(blobName.length);
      const rawUri = `chobits-blob://sha256/${g.blobBareSha}/${blobName}`;
      const blobUrl = blobName ? resolveBlobHttpUrl(rawUri, ctx.allowedBlobShas) : null;
      nodes.push(
        blobUrl ? (
          <a
            key={tokenKey}
            href={blobUrl}
            target="_blank"
            rel="noreferrer"
            className="gl-att-chip is-clickable"
            title={blobName}
          >
            <code className="mono">{rawUri}</code>
          </a>
        ) : (
          rawUri
        ),
      );
      if (trailing) nodes.push(trailing);
    } else if (g.fileRaw !== undefined) {
      const filePath = g.fileRaw.replace(/[.,:;。，]+$/, '');
      const trailing = g.fileRaw.slice(filePath.length);
      nodes.push(
        filePath ? (
          <button
            key={tokenKey}
            type="button"
            className="gl-att-chip is-clickable"
            onClick={() => ctx.callbacksRef.current.onOpenFile?.(filePath)}
            title={`Open ${filePath} in Studio Editor`}
          >
            <code className="mono">chobits-file://{filePath}</code>
          </button>
        ) : (
          `chobits-file://${g.fileRaw}`
        ),
      );
      if (trailing) nodes.push(trailing);
    } else if (g.mention !== undefined) {
      nodes.push(renderMentionNode(g.mention, tokenKey, ctx.hasStudio));
    } else if (g.uuidMention !== undefined) {
      nodes.push(renderMentionNode(g.uuidMention, tokenKey, ctx.hasStudio));
    } else if (g.bareMention !== undefined) {
      const resolved = resolveBareCached(g.bareMention, ctx.identities);
      nodes.push(resolved ? renderMentionNode(resolved.address, tokenKey, ctx.hasStudio) : `@${g.bareMention}`);
    } else if (g.seqNum !== undefined) {
      const seqNum = Number(g.seqNum);
      if (g.seqPrefix) nodes.push(g.seqPrefix);
      nodes.push(
        <a
          key={tokenKey}
          href={`#post-${seqNum}`}
          className="chobits-seq-link"
          onClick={(e) => {
            const onJumpSeq = ctx.callbacksRef.current.onJumpSeq;
            if (onJumpSeq) {
              e.preventDefault();
              onJumpSeq(seqNum);
            }
          }}
        >
          #{seqNum}
        </a>,
      );
    }
    lastIndex = pattern.lastIndex;
  } while ((match = pattern.exec(text)) !== null);

  if (lastIndex < text.length) nodes.push(stripAddressUuids(text.slice(lastIndex)));
  return nodes;
}

function enrichChildren(children: ReactNode, ctx: MarkdownRenderContextValue): ReactNode {
  return Children.map(children, (child, idx) => {
    if (typeof child === 'string') return enrichTextSegment(child, `en-${idx}`, ctx);
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (
        child.type === 'span' &&
        !cls.includes('katex') &&
        !cls.includes('gl-id') &&
        !cls.includes('gl-att-chip') &&
        !cls.includes('cb-secret-lease-pill') &&
        child.props.children !== undefined
      ) {
        return cloneElement(child, undefined, enrichChildren(child.props.children, ctx));
      }
    }
    return child;
  });
}

function stripUuidsInReactChildren(children: ReactNode): ReactNode {
  return Children.map(children, (child) => {
    if (typeof child === 'string') return stripAddressUuids(child);
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (child.type === 'span' && !cls.includes('katex') && child.props.children !== undefined) {
        return cloneElement(child, undefined, stripUuidsInReactChildren(child.props.children));
      }
    }
    return child;
  });
}

function extractPlainHeadingText(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(extractPlainHeadingText).join('');
  if (isValidElement<{ children?: ReactNode }>(node)) return extractPlainHeadingText(node.props.children);
  return '';
}

function resolveHeadingId(
  ctx: MarkdownRenderContextValue,
  node: { position?: { start?: { line?: number } } } | undefined,
  children: ReactNode,
): string | undefined {
  if (!ctx.wikiMode) return undefined;
  if (ctx.wikiMode === 'static') {
    const line = node?.position?.start?.line;
    if (line && ctx.tocByLine?.has(line)) return ctx.tocByLine.get(line);
  }
  return toHeadingSlug(stripAddressUuids(extractPlainHeadingText(children)).trim());
}

const DefaultH1 = defaultComponents.h1;
const DefaultH2 = defaultComponents.h2;
const DefaultH3 = defaultComponents.h3;
const DefaultH4 = defaultComponents.h4;
const DefaultH5 = defaultComponents.h5;
const DefaultH6 = defaultComponents.h6;
const DefaultP = defaultComponents.p;
const DefaultTd = defaultComponents.td;
const DefaultTh = defaultComponents.th;

export const SHARED_MARKDOWN_COMPONENTS: Components = {
  h1: ({ node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const id = resolveHeadingId(ctx, node, children);
    return <DefaultH1 {...props} {...(id ? { id } : {})}>{enrichChildren(children, ctx)}</DefaultH1>;
  },
  h2: ({ node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const id = resolveHeadingId(ctx, node, children);
    return <DefaultH2 {...props} {...(id ? { id } : {})}>{enrichChildren(children, ctx)}</DefaultH2>;
  },
  h3: ({ node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const id = resolveHeadingId(ctx, node, children);
    return <DefaultH3 {...props} {...(id ? { id } : {})}>{enrichChildren(children, ctx)}</DefaultH3>;
  },
  h4: ({ node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const id = resolveHeadingId(ctx, node, children);
    return <DefaultH4 {...props} {...(id ? { id } : {})}>{enrichChildren(children, ctx)}</DefaultH4>;
  },
  h5: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH5 {...props}>{enrichChildren(children, ctx)}</DefaultH5>;
  },
  h6: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH6 {...props}>{enrichChildren(children, ctx)}</DefaultH6>;
  },
  p: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultP {...props}>{enrichChildren(children, ctx)}</DefaultP>;
  },
  td: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultTd {...props}>{enrichChildren(children, ctx)}</DefaultTd>;
  },
  th: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultTh {...props}>{enrichChildren(children, ctx)}</DefaultTh>;
  },
  li: ({ children, className, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const DefaultLi = defaultComponents.li!;
    const mergedClass =
      typeof className === 'string' && className.includes('task-list-item')
        ? `${className} md-task-item`
        : className;
    return <DefaultLi className={mergedClass} {...props}>{enrichChildren(children, ctx)}</DefaultLi>;
  },
  strong: ({ node: _node, children, className, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return (
      <strong
        data-streamdown="strong"
        className={className ? `font-semibold ${className}` : 'font-semibold'}
        {...props}
      >
        {enrichChildren(children, ctx)}
      </strong>
    );
  },
  em: ({ node: _node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <em {...props}>{enrichChildren(children, ctx)}</em>;
  },
  del: ({ node: _node, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <del {...props}>{enrichChildren(children, ctx)}</del>;
  },
  inlineCode: ({ node: _node, children, className, ...props }) => (
    <code
      data-streamdown="inline-code"
      className={className ? `md-inline-code ${className}` : 'md-inline-code'}
      {...props}
    >
      {stripUuidsInReactChildren(children)}
    </code>
  ),
  a: ({ node: _node, href, title, children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const cleaned = stripUuidsInReactChildren(children);
    if (!href || !isAllowedRenderedLinkHref(href, ctx.allowedBlobShas)) return <>{cleaned}</>;
    return (
      <a
        href={href}
        title={title ? stripAddressUuids(title) : undefined}
        target="_blank"
        rel="noreferrer"
        data-streamdown="link"
        {...props}
      >
        {cleaned}
      </a>
    );
  },
  img: ({ src, alt, title }) => {
    const ctx = useContext(MarkdownRenderContext);
    if (!src) return null;
    const verdict = isAllowedRenderedImageSrc(src, ctx.allowedBlobShas);
    if (!verdict.allowed) return null;
    const cleanAlt = alt ? stripAddressUuids(alt) : '';
    const cleanTitle = title ? stripAddressUuids(title) : undefined;
    const imgEl = (
      <img
        src={src}
        alt={cleanAlt}
        title={cleanTitle}
        className="md-image"
        loading="lazy"
        referrerPolicy={verdict.isExternal ? 'no-referrer' : undefined}
      />
    );
    if (!ctx.wrapImagesInLinks) return imgEl;
    return (
      <a href={src} target="_blank" rel="noreferrer" className="md-image-link" title={cleanTitle || cleanAlt || undefined}>
        {imgEl}
      </a>
    );
  },
  blockquote: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const qp = props as Record<string, unknown>;
    const rawAuthor = qp['data-quote-author'];
    const seq = typeof qp['data-quote-seq'] === 'string' ? Number(qp['data-quote-seq']) : NaN;
    if (ctx.fullEnrich && typeof rawAuthor === 'string' && rawAuthor && Number.isFinite(seq) && seq > 0) {
      const hasBody = Children.toArray(children).some(
        (child) => !(typeof child === 'string' && child.trim() === ''),
      );
      return (
        <div className="dl-inline-quote" data-quoted-seq={seq}>
          <div className="dl-inline-quote-head">
            <span className="dl-inline-quote-meta">
              {ctx.hasStudio && <Avatar address={rawAuthor} size="xs" disablePopover />}
              {renderMentionNode(rawAuthor, `qh-${seq}`, ctx.hasStudio)}
              <a
                href={`#post-${seq}`}
                className="gl-reply-pill mono"
                onClick={(e) => {
                  const { onOpenChain, onJumpSeq } = ctx.callbacksRef.current;
                  if (onOpenChain) {
                    e.preventDefault();
                    onOpenChain(seq);
                  } else if (onJumpSeq) {
                    e.preventDefault();
                    onJumpSeq(seq);
                  }
                }}
              >
                #{seq}
              </a>
            </span>
          </div>
          {hasBody && <div className="dl-inline-quote-text">{children}</div>}
        </div>
      );
    }
    const DefaultBq = defaultComponents.blockquote!;
    return <DefaultBq {...props}>{enrichChildren(children, ctx)}</DefaultBq>;
  },
};

export const InlineMentionText = memo(function InlineMentionText({ text }: { text: string }) {
  const hasStudio = Boolean(useContext(StudioStoreContext));
  const identities = useOptionalStudioSelector((s) => s.identities, EMPTY_IDENTITIES);

  if (!FAST_SKIP_RE.test(text)) return <>{text}</>;
  INLINE_MENTION_RE.lastIndex = 0;
  let match = INLINE_MENTION_RE.exec(text);
  if (!match) return <>{stripAddressUuids(text)}</>;

  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  do {
    if (match.index > lastIndex) nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    const tokenKey = `inline-m-${tokenIdx++}`;
    const g = match.groups ?? {};
    if (g.inlineCode !== undefined) {
      nodes.push(<code key={tokenKey} className="md-inline-code">{stripAddressUuids(g.inlineCode)}</code>);
    } else if (g.mention !== undefined) {
      nodes.push(renderMentionNode(g.mention, tokenKey, hasStudio));
    } else if (g.uuidMention !== undefined) {
      nodes.push(renderMentionNode(g.uuidMention, tokenKey, hasStudio));
    } else if (g.bareMention !== undefined) {
      const resolved = resolveBareCached(g.bareMention, identities);
      nodes.push(resolved ? renderMentionNode(resolved.address, tokenKey, hasStudio) : `@${g.bareMention}`);
    }
    lastIndex = INLINE_MENTION_RE.lastIndex;
  } while ((match = INLINE_MENTION_RE.exec(text)) !== null);
  if (lastIndex < text.length) nodes.push(stripAddressUuids(text.slice(lastIndex)));
  return <>{nodes}</>;
});

export const MarkdownBody = memo(function MarkdownBody({
  text,
  attachments,
  mode,
  isStreaming = false,
  onOpenFile,
  onJumpSeq,
  onOpenChain,
  openChainLabel,
}: MarkdownBodyProps) {
  const hasStudio = Boolean(useContext(StudioStoreContext));
  const identities = useOptionalStudioSelector((s) => s.identities, EMPTY_IDENTITIES);

  const callbacksRef = useRef<MarkdownCallbacks>({ onOpenFile, onJumpSeq, onOpenChain });
  callbacksRef.current = { onOpenFile, onJumpSeq, onOpenChain };

  const blobShaKey =
    attachments === undefined
      ? '__unrestricted__'
      : attachments
          .map((att) => parseChobitsBlobUri(att.uri)?.sha256)
          .filter((sha): sha is string => Boolean(sha))
          .sort()
          .join(',');

  const allowedBlobShas = useMemo<ReadonlySet<string> | undefined>(() => {
    if (blobShaKey === '__unrestricted__') return undefined;
    if (blobShaKey === '') return EMPTY_SHA_SET;
    return new Set(blobShaKey.split(','));
  }, [blobShaKey]);

  const remarkPlugins = useMemo(
    () => buildChobitsRemarkPlugins(allowedBlobShas, { enableStructuredQuotes: true }),
    [allowedBlobShas],
  );

  const hasOpenChain = Boolean(onOpenChain);
  const renderCtxValue = useMemo<MarkdownRenderContextValue>(
    () => ({
      identities,
      hasStudio,
      allowedBlobShas,
      openChainLabel,
      hasOpenChain,
      callbacksRef,
      wrapImagesInLinks: true,
      fullEnrich: true,
    }),
    [identities, hasStudio, allowedBlobShas, openChainLabel, hasOpenChain],
  );

  const normalized = (text || '').replace(/\r\n/g, '\n');
  const plugins = useStudioStreamdownPlugins(normalized);
  const animatedConfig = useMemo(
    () =>
      isStreaming
        ? ({ animation: 'fadeIn', duration: Number.parseInt(durationModerate01, 10), sep: 'word' } as const)
        : false,
    [isStreaming],
  );
  if (!normalized.trim()) return null;

  const effectiveMode = mode ?? (isStreaming ? 'streaming' : 'static');

  return (
    <MarkdownRenderContext.Provider value={renderCtxValue}>
      <div className="chobits-streamdown-root">
        <Streamdown
          mode={effectiveMode}
          isAnimating={isStreaming}
          parseIncompleteMarkdown={effectiveMode === 'streaming'}
          animated={animatedConfig}
          caret={isStreaming ? 'block' : undefined}
          plugins={plugins}

          remarkPlugins={remarkPlugins}
          rehypePlugins={STUDIO_REHYPE_PLUGINS}
          disableAutolinkProtocols={STUDIO_DISABLED_AUTOLINKS}
          components={SHARED_MARKDOWN_COMPONENTS}
          lineNumbers={true}
          codeBlockMaxHeight={420}
          tableMaxHeight={360}
          controls={STUDIO_CONTROLS}
        >
          {normalized}
        </Streamdown>
      </div>
    </MarkdownRenderContext.Provider>
  );
});
