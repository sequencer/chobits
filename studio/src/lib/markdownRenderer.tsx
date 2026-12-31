import {
  Children,
  cloneElement,
  createContext,
  isValidElement,
  memo,
  useContext,
  useMemo,
  useLayoutEffect,
  useRef,
  type MutableRefObject,
  type ReactNode,
} from 'react';
import { Locked } from '@carbon/icons-react';
import { durationModerate01 } from '@carbon/motion';
import 'streamdown/styles.css';
import { Streamdown, StreamdownContext, defaultComponents, type Components } from 'streamdown/core';
import { StudioStoreContext, useOptionalStudioSelector } from '../api/studioContext';
import { parseIdentityAddress } from '../api/wakePlan';
import { Avatar } from '../components/Avatar';
import { StudioCodeBlock } from '../components/StudioCodeBlock';
import type { Attachment, Identity } from '../types/models';
import { parseChobitsThreadUri, resolveThreadFromRef } from './studioRouter';
import { stripAddressUuids } from './identityPrettifier';
import {
  ACCOUNT_PART,
  EMPTY_IDENTITIES,
  FAST_SKIP_RE,
  InlineMentionText,
  MENTION_PARTS,
  renderMentionNode,
  resolveBareCached,
} from './inlineMention';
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
import { classifyExternalHttpsMediaKind } from './mediaTypes';
import { extractSiteFromAddress, parseWorkspaceLink } from './workspaceLink';

export { InlineMentionText, renderMentionNode, extractSiteFromAddress };

export interface MarkdownBodyProps {
  text: string;
  attachments?: readonly Attachment[];
  mentions?: readonly string[];
  authorSite?: string | null;
  localSite?: string | null;
  mode?: 'static' | 'streaming';
  isStreaming?: boolean;
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
  onOpenChain?: (seq: number) => void;
  openChainLabel?: string;
}

const SECRET_PARTS = [
  'chobits-secret:\\/\\/(?<secretToken>[A-Za-z0-9_-]{16,128})\\/(?<secretName>[A-Za-z_][A-Za-z0-9_]*)(?![A-Za-z0-9_/-])',
  '🔒\\$(?<magicSecretName>[A-Za-z_][A-Za-z0-9_]*)(?<secretSite>@[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*)?',
];

const FULL_ENRICH_RE = new RegExp(
  [
    ...SECRET_PARTS,
    'chobits-thread:\\/\\/(?<threadHome>[a-z0-9._-]+)\\/(?<threadId>[^/#?\\s)]+)(?:#post-(?<threadSeq>\\d+))?',
    '(?<![A-Za-z0-9._~:/-])(?<fileUri>file:\\/\\/[^\\s<>"\'`]+)',
    ...MENTION_PARTS,
    ACCOUNT_PART,
    '(?<seqPrefix>^|[\\s(（])#(?<seqNum>\\d+)\\b',
  ].join('|'),
  'g',
);

const GFM_ENRICH_RE = new RegExp([...SECRET_PARTS, ...MENTION_PARTS].join('|'), 'g');
const MARKDOWN_REMARK_PLUGINS = buildChobitsRemarkPlugins({ enableStructuredQuotes: true });

interface MarkdownCallbacks {
  onOpenFile?: (path: string) => void;
  onJumpSeq?: (seq: number) => void;
  onOpenChain?: (seq: number) => void;
  onOpenThreadUri?: (homeSite: string, threadId: string, postSeq?: number) => void;
}

export interface MarkdownRenderContextValue {
  identities: readonly Identity[];
  mentions?: readonly string[];
  hasStudio: boolean;
  authorSite?: string | null;
  localSite?: string | null;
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

function renderWorkspaceLinkChip(
  relPath: string,
  ctx: MarkdownRenderContextValue,
  key?: string,
): ReactNode {
  const isLocalAuthor = Boolean(ctx.authorSite && ctx.localSite && ctx.authorSite === ctx.localSite);
  if (isLocalAuthor) {
    return (
      <span
        key={key}
        role="button"
        tabIndex={0}
        className="gl-att-chip is-clickable"
        title="Open in editor"
        data-workspace-path={relPath}
        onClick={() => ctx.callbacksRef.current.onOpenFile?.(relPath)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' || e.key === ' ') {
            e.preventDefault();
            ctx.callbacksRef.current.onOpenFile?.(relPath);
          }
        }}
      >
        {relPath}
      </span>
    );
  }
  return (
    <span
      key={key}
      className="gl-att-chip is-remote"
      data-workspace-path={relPath}
      data-author-site={ctx.authorSite ?? undefined}
    >
      <span>{relPath}</span>
      {ctx.authorSite && <span className="gl-att-chip-site">@{ctx.authorSite}</span>}
    </span>
  );
}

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
          title={`$${secName}${g.secretSite ?? ''}`}
        >
          <Locked size={12} aria-hidden="true" />
          <span className="cb-secret-lease-pill__name">${secName}{g.secretSite}</span>
        </span>,
      );
    } else if (g.threadHome !== undefined && g.threadId !== undefined) {
      const cleanedId = g.threadId.replace(/[.,:;。，]+$/, '');
      const trailing = g.threadId.slice(cleanedId.length);
      const rawUri = `chobits-thread://${g.threadHome}/${cleanedId}${g.threadSeq ? `#post-${g.threadSeq}` : ''}`;
      const parsed = parseChobitsThreadUri(rawUri);
      nodes.push(
        parsed ? (
          <a
            key={tokenKey}
            href={rawUri}
            className="chobits-thread-link mono"
            data-home-site={parsed.homeSite}
            data-thread-id={parsed.threadId}
            onClick={(e) => {
              if (ctx.callbacksRef.current.onOpenThreadUri) {
                e.preventDefault();
                ctx.callbacksRef.current.onOpenThreadUri(parsed.homeSite, parsed.threadId, parsed.postSeq);
              }
            }}
          >
            {parsed.homeSite}/{parsed.threadId}{parsed.postSeq ? `#post-${parsed.postSeq}` : ''}
          </a>
        ) : (
          rawUri
        ),
      );
      if (trailing) nodes.push(trailing);
    } else if (g.fileUri !== undefined) {
      const parsed = parseWorkspaceLink(g.fileUri, { trimTrailingSentencePeriod: true });
      if (parsed) {
        nodes.push(renderWorkspaceLinkChip(parsed.relPath, ctx, tokenKey));
        if (parsed.trailing) nodes.push(parsed.trailing);
      } else {
        nodes.push(g.fileUri);
      }
    } else if (g.mention !== undefined) {
      nodes.push(renderMentionNode(g.mention, tokenKey, ctx.hasStudio, ctx.localSite));
    } else if (g.uuidMention !== undefined) {
      nodes.push(renderMentionNode(g.uuidMention, tokenKey, ctx.hasStudio, ctx.localSite));
    } else if (g.bareMention !== undefined) {
      const name = g.bareMention.toLowerCase();
      const mentioned = ctx.mentions?.filter((address) => parseIdentityAddress(address).name.toLowerCase() === name);
      const address = mentioned?.length === 1 ? mentioned[0] : resolveBareCached(g.bareMention, ctx.identities)?.address;
      nodes.push(address ? renderMentionNode(address, tokenKey, ctx.hasStudio, ctx.localSite) : `@${g.bareMention}`);
    } else if (g.account !== undefined) {
      // An ordinary email address is not a Chobits identity.
      const account = g.account;
      const { site, uuid } = parseIdentityAddress(account);
      const known = uuid || site.toLowerCase() === ctx.localSite || ctx.identities.some((id) =>
        parseIdentityAddress(id.address).shortAtSite.toLowerCase() === account.toLowerCase());
      nodes.push(known ? renderMentionNode(account, tokenKey, ctx.hasStudio, ctx.localSite, true) : account);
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
    if (isValidElement<{ children?: ReactNode; className?: string; 'data-inert'?: string; 'data-workspace-path'?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (
        child.type === 'span' &&
        child.props['data-inert'] !== 'true' &&
        !child.props['data-workspace-path'] &&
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

type HeadingComp = Components['h1'];

function makeMarkdownHeading(Tag: typeof DefaultH1): HeadingComp {
  return function MarkdownHeading({ node, children, ...props }) {
    const ctx = useContext(MarkdownRenderContext);
    const id = resolveHeadingId(ctx, node, children);
    return <Tag {...props} {...(id ? { id } : {})}>{enrichChildren(children, ctx)}</Tag>;
  };
}

function makeMarkdownEnriched<K extends 'h5' | 'h6' | 'p' | 'td' | 'th'>(
  Tag: NonNullable<Components[K]>,
): NonNullable<Components[K]> {
  const TagComp = Tag as unknown as (props: Record<string, unknown> & { children?: ReactNode }) => ReactNode;
  return function MarkdownEnriched({ children, ...props }: Record<string, unknown> & { children?: ReactNode }) {
    const ctx = useContext(MarkdownRenderContext);
    return <TagComp {...props}>{enrichChildren(children, ctx)}</TagComp>;
  } as unknown as NonNullable<Components[K]>;
}

const MarkdownEm: Components['em'] = function MarkdownEm({ node: _node, children, ...props }) {
  const ctx = useContext(MarkdownRenderContext);
  return <em {...props}>{enrichChildren(children, ctx)}</em>;
};

const MarkdownDel: Components['del'] = function MarkdownDel({ node: _node, children, ...props }) {
  const ctx = useContext(MarkdownRenderContext);
  return <del {...props}>{enrichChildren(children, ctx)}</del>;
};

const MarkdownListItem: Components['li'] = function MarkdownListItem({ children, className, ...props }) {
  const ctx = useContext(MarkdownRenderContext);
  const DefaultLi = defaultComponents.li!;
  const mergedClass =
    typeof className === 'string' && className.includes('task-list-item')
      ? `${className} md-task-item`
      : className;
  return <DefaultLi className={mergedClass} {...props}>{enrichChildren(children, ctx)}</DefaultLi>;
};

const MarkdownStrong: Components['strong'] = function MarkdownStrong({ node: _node, children, className, ...props }) {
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
};

const MarkdownSpan: Components['span'] = function MarkdownSpan({ node: _node, children, ...props }) {
  const ctx = useContext(MarkdownRenderContext);
  const sp = props as Record<string, unknown>;
  const wsPath = sp['data-workspace-path'];
  if (typeof wsPath === 'string' && wsPath) {
    return ctx.fullEnrich
      ? renderWorkspaceLinkChip(wsPath, ctx)
      : <span className="gl-att-chip is-remote" data-workspace-path={wsPath}>{wsPath}</span>;
  }
  if (sp['data-inert'] === 'true') {
    return <span data-inert="true">{children}</span>;
  }
  return <span {...props}>{children}</span>;
};

const MarkdownLink: Components['a'] = function MarkdownLink({ node: _node, href, title, children, ...props }) {
  const ctx = useContext(MarkdownRenderContext);
  const cleaned = stripUuidsInReactChildren(children);
  if (!href || !isAllowedRenderedLinkHref(href)) return <>{cleaned}</>;
  const threadRef = href.startsWith('chobits-thread://') ? parseChobitsThreadUri(href) : null;
  if (threadRef) {
    return (
      <a
        href={href}
        title={title ? stripAddressUuids(title) : `${threadRef.homeSite}/${threadRef.threadId}`}
        className="chobits-thread-link"
        data-home-site={threadRef.homeSite}
        data-thread-id={threadRef.threadId}
        data-streamdown="link"
        onClick={(e) => {
          if (ctx.callbacksRef.current.onOpenThreadUri) {
            e.preventDefault();
            ctx.callbacksRef.current.onOpenThreadUri(threadRef.homeSite, threadRef.threadId, threadRef.postSeq);
          }
        }}
        {...props}
      >
        {cleaned}
      </a>
    );
  }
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
};

const MarkdownImage: Components['img'] = function MarkdownImage({ src, alt, title }) {
  const ctx = useContext(MarkdownRenderContext);
  if (!src) return null;
  const verdict = isAllowedRenderedImageSrc(src);
  if (!verdict.allowed) return null;
  const cleanAlt = alt ? stripAddressUuids(alt) : '';
  const cleanTitle = title ? stripAddressUuids(title) : undefined;
  const mediaKind = classifyExternalHttpsMediaKind(src);
  if (mediaKind === 'video') {
    return (
      <video
        src={src}
        controls
        preload="metadata"
        playsInline
        title={cleanTitle || cleanAlt || undefined}
        aria-label={cleanAlt || cleanTitle || undefined}
        className="md-video"
      />
    );
  }
  if (mediaKind === 'audio') {
    return (
      <audio
        src={src}
        controls
        preload="metadata"
        title={cleanTitle || cleanAlt || undefined}
        aria-label={cleanAlt || cleanTitle || undefined}
        className="md-audio"
      />
    );
  }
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
};

const MarkdownBlockquote: Components['blockquote'] = function MarkdownBlockquote({ children, ...props }) {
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
            {renderMentionNode(rawAuthor, `qh-${seq}`, ctx.hasStudio, ctx.localSite)}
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
};

const CODE_LANGUAGE_RE = /language-([^\s]+)/;
const START_LINE_RE = /(?:startLine|showLineNumbers)=(\d+)/;
const NO_LINE_NUMBERS_RE = /\b(?:noLineNumbers|no-line-numbers)\b/;
const DefaultCode = defaultComponents.code;

const MarkdownCode: Components['code'] = function MarkdownCode({
  node,
  className,
  children,
  ...props
}) {
  const { lineNumbers: contextLineNumbers } = useContext(StreamdownContext);

  if (!('data-block' in props)) {
    return (
      <code
        data-streamdown="inline-code"
        className={className ? `md-inline-code ${className}` : 'md-inline-code'}
        {...props}
      >
        {stripUuidsInReactChildren(children)}
      </code>
    );
  }

  const langMatch = className?.match(CODE_LANGUAGE_RE);
  const language = langMatch?.[1] ?? '';

  if (language.toLowerCase() === 'mermaid' && DefaultCode) {
    return (
      <DefaultCode node={node} className={className} {...props}>
        {children}
      </DefaultCode>
    );
  }

  let code = '';
  if (
    isValidElement<{ children?: unknown }>(children) &&
    typeof children.props.children === 'string'
  ) {
    code = children.props.children;
  } else if (typeof children === 'string') {
    code = children;
  }

  const rawMeta = node?.properties?.metastring;
  const metastring = typeof rawMeta === 'string' ? rawMeta : undefined;
  const startLineMatch = metastring?.match(START_LINE_RE);
  const parsedStartLine = startLineMatch ? Number.parseInt(startLineMatch[1]!, 10) : undefined;
  const startLine = parsedStartLine !== undefined && parsedStartLine >= 1 ? parsedStartLine : undefined;
  const lineNumbers =
    !(metastring ? NO_LINE_NUMBERS_RE.test(metastring) : false) && contextLineNumbers !== false;

  return (
    <StudioCodeBlock
      code={code}
      language={language}
      startLine={startLine}
      lineNumbers={lineNumbers}
      className={className}
    />
  );
};

export const SHARED_MARKDOWN_COMPONENTS: Components = {
  h1: makeMarkdownHeading(DefaultH1),
  h2: makeMarkdownHeading(DefaultH2),
  h3: makeMarkdownHeading(DefaultH3),
  h4: makeMarkdownHeading(DefaultH4),
  h5: makeMarkdownEnriched<'h5'>(DefaultH5),
  h6: makeMarkdownEnriched<'h6'>(DefaultH6),
  p: makeMarkdownEnriched<'p'>(DefaultP),
  td: makeMarkdownEnriched<'td'>(DefaultTd),
  th: makeMarkdownEnriched<'th'>(DefaultTh),
  li: MarkdownListItem,
  strong: MarkdownStrong,
  em: MarkdownEm,
  del: MarkdownDel,
  span: MarkdownSpan,
  code: MarkdownCode,
  inlineCode: ({ node: _node, children, className, ...props }) => (
    <code
      data-streamdown="inline-code"
      className={className ? `md-inline-code ${className}` : 'md-inline-code'}
      {...props}
    >
      {stripUuidsInReactChildren(children)}
    </code>
  ),
  a: MarkdownLink,
  img: MarkdownImage,
  blockquote: MarkdownBlockquote,
};

export const MarkdownBody = memo(function MarkdownBody({
  text,
  mentions,
  authorSite,
  localSite,
  mode,
  isStreaming = false,
  onOpenFile,
  onJumpSeq,
  onOpenChain,
  openChainLabel,
}: MarkdownBodyProps) {
  const store = useContext(StudioStoreContext);
  const hasStudio = Boolean(store);
  const identities = useOptionalStudioSelector((s) => s.identities, EMPTY_IDENTITIES);

  const onOpenThreadUri = store
    ? (homeSite: string, threadId: string, postSeq?: number) => {
        const snap = store.getSnapshot();
        const target = resolveThreadFromRef(snap.threads, `chobits-thread://${homeSite}/${encodeURIComponent(threadId)}`);
        if (target) snap.openThread(target.id, postSeq);
      }
    : undefined;

  const callbacksRef = useRef<MarkdownCallbacks>({ onOpenFile, onJumpSeq, onOpenChain, onOpenThreadUri });
  useLayoutEffect(() => {
    callbacksRef.current = { onOpenFile, onJumpSeq, onOpenChain, onOpenThreadUri };
  });

  const normalizedAuthorSite = authorSite?.trim().toLowerCase() || null;
  const normalizedLocalSite = localSite?.trim().toLowerCase() || null;

  const hasOpenChain = Boolean(onOpenChain);
  const renderCtxValue = useMemo<MarkdownRenderContextValue>(
    () => ({
      identities,
      mentions,
      hasStudio,
      authorSite: normalizedAuthorSite,
      localSite: normalizedLocalSite,
      openChainLabel,
      hasOpenChain,
      callbacksRef,
      wrapImagesInLinks: true,
      fullEnrich: true,
    }),
    [identities, mentions, hasStudio, normalizedAuthorSite, normalizedLocalSite, openChainLabel, hasOpenChain],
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
          remarkPlugins={MARKDOWN_REMARK_PLUGINS}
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
