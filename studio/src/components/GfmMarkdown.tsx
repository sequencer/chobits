import {
  Children,
  cloneElement,
  createContext,
  isValidElement,
  useContext,
  useMemo,
  type ReactNode,
} from 'react';
import { Locked } from '@carbon/icons-react';
import { Streamdown, defaultComponents, type Components } from 'streamdown/core';
import { StudioContext } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import {
  DELETED_ACCOUNT_LABEL,
  formatVisibleName,
  resolveUniqueBareMention,
  stripAddressUuids,
} from '../lib/identityPrettifier';
import {
  STUDIO_CONTROLS,
  STUDIO_DISABLED_AUTOLINKS,
  STUDIO_REHYPE_PLUGINS,
  buildChobitsRemarkPlugins,
  isAllowedRenderedImageSrc,
  isAllowedRenderedLinkHref,
  studioStreamdownPlugins,
} from '../lib/streamdownPlugins';
import { extractWikiToc, toHeadingSlug } from '../lib/wikiToc';
import type { Identity } from '../types/models';
import { IdentityBadge } from './IdentityBadge';

export interface GfmMarkdownProps {
  text: string;
  mode?: 'static' | 'streaming';
}

const GFM_MENTION_LOCAL = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const GFM_MENTION_SITE = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const GFM_HEX_UUID = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

function prettifyStringSegment(
  text: string,
  keyPrefix: string,
  identities: readonly Identity[],
  hasStudio: boolean,
): ReactNode[] {
  const pattern = new RegExp(
    [
      'chobits-secret:\\/\\/(?<secretToken>[A-Za-z0-9_-]{16,128})\\/(?<secretName>[A-Za-z_][A-Za-z0-9_]*)(?![A-Za-z0-9_/-])',
      '🔒\\$(?<magicSecretName>[A-Za-z_][A-Za-z0-9_]*)',
      `(?<![A-Za-z0-9._~@-])@(?<mention>${GFM_MENTION_LOCAL}(?:~[A-Za-z0-9._-]+)?@${GFM_MENTION_SITE}(?:~[A-Za-z0-9._-]+)?)`,
      `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${GFM_MENTION_LOCAL}~${GFM_HEX_UUID})(?![A-Za-z0-9_~@-])`,
      `(?<![A-Za-z0-9._~@-])@(?<bareMention>${GFM_MENTION_LOCAL})(?![A-Za-z0-9_~@-])`,
    ].join('|'),
    'g',
  );
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  let match: RegExpExecArray | null;

  const pushChip = (rawAddress: string, key: string) => {
    if (hasStudio) {
      nodes.push(<IdentityBadge key={key} asMentionChip address={rawAddress} />);
    } else if (isDeletedSentinelAddress(rawAddress)) {
      nodes.push(
        <span key={key} className="gl-id gl-mention-chip is-deleted">
          <span className="id-name">{DELETED_ACCOUNT_LABEL}</span>
        </span>,
      );
    } else {
      nodes.push(
        <span key={key} className="gl-id gl-mention-chip">
          <span className="id-at">@</span>
          <span className="id-name">{formatVisibleName(rawAddress)}</span>
        </span>,
      );
    }
  };

  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }
    const tokenKey = `${keyPrefix}-${tokenIdx++}`;
    const groups = match.groups ?? {};
    if (groups.secretName !== undefined || groups.magicSecretName !== undefined) {
      const secName = groups.secretName ?? groups.magicSecretName!;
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
    } else if (groups.mention !== undefined) {
      pushChip(groups.mention, tokenKey);
    } else if (groups.uuidMention !== undefined) {
      pushChip(groups.uuidMention, tokenKey);
    } else if (groups.bareMention !== undefined) {
      const resolved = resolveUniqueBareMention(groups.bareMention, identities);
      if (resolved) {
        pushChip(resolved.address, tokenKey);
      } else {
        nodes.push(`@${groups.bareMention}`);
      }
    }
    lastIndex = pattern.lastIndex;
  }

  if (lastIndex < text.length) {
    nodes.push(stripAddressUuids(text.slice(lastIndex)));
  }

  return nodes;
}

function prettifyGfmChildren(
  children: ReactNode,
  identities: readonly Identity[],
  hasStudio: boolean,
): ReactNode {
  return Children.map(children, (child, idx) => {
    if (typeof child === 'string') {
      return prettifyStringSegment(child, `gfm-${idx}`, identities, hasStudio);
    }
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (
        child.type === 'span' &&
        !cls.includes('katex') &&
        !cls.includes('gl-id') &&
        !cls.includes('cb-secret-lease-pill') &&
        child.props.children !== undefined
      ) {
        return cloneElement(
          child,
          undefined,
          prettifyGfmChildren(child.props.children, identities, hasStudio),
        );
      }
    }
    return child;
  });
}

function stripUuidsInChildren(children: ReactNode): ReactNode {
  return Children.map(children, (child) => {
    if (typeof child === 'string') {
      return stripAddressUuids(child);
    }
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (child.type === 'span' && !cls.includes('katex') && child.props.children !== undefined) {
        return cloneElement(child, undefined, stripUuidsInChildren(child.props.children));
      }
    }
    return child;
  });
}

function extractPlainHeadingText(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') {
    return String(node);
  }
  if (Array.isArray(node)) {
    return node.map(extractPlainHeadingText).join('');
  }
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return extractPlainHeadingText(node.props.children);
  }
  return '';
}

interface GfmRenderContextValue {
  identities: readonly Identity[];
  hasStudio: boolean;
  mode: 'static' | 'streaming';
  tocByLine: ReadonlyMap<number, string>;
}

const EMPTY_TOC_MAP: ReadonlyMap<number, string> = new Map();

const GfmRenderContext = createContext<GfmRenderContextValue>({
  identities: [],
  hasStudio: false,
  mode: 'static',
  tocByLine: EMPTY_TOC_MAP,
});

function resolveHeadingId(
  ctx: GfmRenderContextValue,
  node: { position?: { start?: { line?: number } } } | undefined,
  children: ReactNode,
): string {
  // In static mode, AST line numbers match the full source document (supporting duplicate titles).
  // In streaming mode, Streamdown parses each block independently starting at line 1, so derive
  // the anchor deterministically from heading text via the shared `toHeadingSlug` helper.
  if (ctx.mode === 'static') {
    const line = node?.position?.start?.line;
    if (line && ctx.tocByLine.has(line)) {
      return ctx.tocByLine.get(line)!;
    }
  }
  return toHeadingSlug(stripAddressUuids(extractPlainHeadingText(children)).trim());
}

const DefaultH1 = defaultComponents.h1;
const DefaultH2 = defaultComponents.h2;
const DefaultH3 = defaultComponents.h3;
const DefaultH4 = defaultComponents.h4;
const DefaultP = defaultComponents.p;
const DefaultLi = defaultComponents.li;
const DefaultTd = defaultComponents.td;
const DefaultTh = defaultComponents.th;
const DefaultBlockquote = defaultComponents.blockquote;

// Module-level constant component map so Streamdown's React.memo and per-block memoization
// stay referentially stable across Wiki draft keystrokes and split-pane resizes.
const GFM_COMPONENTS: Components = {
  h1: ({ node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultH1 id={resolveHeadingId(ctx, node, children)} {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultH1>
    );
  },
  h2: ({ node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultH2 id={resolveHeadingId(ctx, node, children)} {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultH2>
    );
  },
  h3: ({ node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultH3 id={resolveHeadingId(ctx, node, children)} {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultH3>
    );
  },
  h4: ({ node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultH4 id={resolveHeadingId(ctx, node, children)} {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultH4>
    );
  },
  p: ({ children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultP {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultP>
    );
  },
  li: ({ children, className, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    const isTask = typeof className === 'string' && className.includes('task-list-item');
    const mergedClass = isTask ? `${className} md-task-item` : className;
    return (
      <DefaultLi className={mergedClass} {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultLi>
    );
  },
  td: ({ children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultTd {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultTd>
    );
  },
  th: ({ children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultTh {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultTh>
    );
  },
  blockquote: ({ children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <DefaultBlockquote {...props}>
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </DefaultBlockquote>
    );
  },
  strong: ({ node: _node, children, className, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return (
      <strong
        data-streamdown="strong"
        className={className ? `font-semibold ${className}` : 'font-semibold'}
        {...props}
      >
        {prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}
      </strong>
    );
  },
  em: ({ node: _node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return <em {...props}>{prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}</em>;
  },
  del: ({ node: _node, children, ...props }) => {
    const ctx = useContext(GfmRenderContext);
    return <del {...props}>{prettifyGfmChildren(children, ctx.identities, ctx.hasStudio)}</del>;
  },
  inlineCode: ({ node: _node, children, className, ...props }) => (
    <code
      data-streamdown="inline-code"
      className={className ? `md-inline-code ${className}` : 'md-inline-code'}
      {...props}
    >
      {stripUuidsInChildren(children)}
    </code>
  ),
  a: ({ node: _node, href, title, children, ...props }) => {
    const cleanedChildren = stripUuidsInChildren(children);
    if (!href || !isAllowedRenderedLinkHref(href)) {
      return <>{cleanedChildren}</>;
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
        {cleanedChildren}
      </a>
    );
  },
  img: ({ src, alt, title }) => {
    if (!src) return null;
    const verdict = isAllowedRenderedImageSrc(src);
    if (!verdict.allowed) return null;
    return (
      <img
        src={src}
        alt={alt ? stripAddressUuids(alt) : ''}
        title={title ? stripAddressUuids(title) : undefined}
        className="md-image"
        loading="lazy"
        referrerPolicy={verdict.isExternal ? 'no-referrer' : undefined}
      />
    );
  },
};

const WIKI_REMARK_PLUGINS = buildChobitsRemarkPlugins();

/**
 * Full GitHub Flavored Markdown renderer powered by Streamdown with Shiki code highlighting,
 * KaTeX math, CJK support, and heading anchor IDs for Wiki TOC navigation.
 */
export function GfmMarkdown({ text, mode = 'static' }: GfmMarkdownProps) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);
  const tocItems = useMemo(() => extractWikiToc(text), [text]);
  const tocByLine = useMemo<ReadonlyMap<number, string>>(
    () => new Map(tocItems.map((item) => [item.line, item.id])),
    [tocItems],
  );
  const ctxValue = useMemo<GfmRenderContextValue>(
    () => ({ identities, hasStudio, mode, tocByLine }),
    [identities, hasStudio, mode, tocByLine],
  );

  return (
    <GfmRenderContext.Provider value={ctxValue}>
      <div className="chobits-streamdown-root">
        <Streamdown
          mode={mode}
          parseIncompleteMarkdown={mode === 'streaming'}
          plugins={studioStreamdownPlugins}
          remarkPlugins={WIKI_REMARK_PLUGINS}
          rehypePlugins={STUDIO_REHYPE_PLUGINS}
          disableAutolinkProtocols={STUDIO_DISABLED_AUTOLINKS}
          components={GFM_COMPONENTS}
          lineNumbers={true}
          codeBlockMaxHeight={480}
          tableMaxHeight={420}
          controls={STUDIO_CONTROLS}
        >
          {text}
        </Streamdown>
      </div>
    </GfmRenderContext.Provider>
  );
}
