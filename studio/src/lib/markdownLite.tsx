import {
  Children,
  cloneElement,
  createContext,
  isValidElement,
  useContext,
  useMemo,
  useRef,
  type MutableRefObject,
  type ReactNode,
} from 'react';
import { Locked } from '@carbon/icons-react';
import { durationModerate01 } from '@carbon/motion';
import {
  Streamdown,
  defaultComponents,
  type Components,
} from 'streamdown/core';
import { StudioContext } from '../api/studioContext';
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
  studioStreamdownPlugins,
} from './streamdownPlugins';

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

const INLINE_ENRICH_SOURCE = [
  'chobits-secret:\\/\\/(?<secretToken>[A-Za-z0-9_-]{16,128})\\/(?<secretName>[A-Za-z_][A-Za-z0-9_]*)(?![A-Za-z0-9_/-])',
  '🔒\\$(?<magicSecretName>[A-Za-z_][A-Za-z0-9_]*)',
  'chobits-blob:\\/\\/sha256\\/(?<blobBareSha>[0-9a-f]{64})\\/(?<blobBareName>[^\\s)]+)',
  'chobits-file:\\/\\/(?<fileRaw>[A-Za-z0-9._/\\-]+)',
  `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~[A-Za-z0-9._-]+)?)`,
  `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
  `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
  '(?<seqPrefix>^|[\\s(（])#(?<seqNum>\\d+)\\b',
].join('|');

const EMPTY_SHA_SET: ReadonlySet<string> = new Set();

function renderMentionNode(
  rawAddress: string,
  key: string,
  hasStudio: boolean,
): ReactNode {
  if (hasStudio) {
    return <IdentityBadge key={key} asMentionChip address={rawAddress} />;
  }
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

interface MarkdownRenderContextValue {
  identities: readonly Identity[];
  hasStudio: boolean;
  allowedBlobShas?: ReadonlySet<string>;
  openChainLabel?: string;
  hasOpenChain: boolean;
  callbacksRef: MutableRefObject<MarkdownCallbacks>;
}

const DEFAULT_CALLBACKS_REF: MutableRefObject<MarkdownCallbacks> = { current: {} };

const MarkdownRenderContext = createContext<MarkdownRenderContextValue>({
  identities: [],
  hasStudio: false,
  hasOpenChain: false,
  callbacksRef: DEFAULT_CALLBACKS_REF,
});

function enrichTextSegment(
  text: string,
  keyPrefix: string,
  ctx: MarkdownRenderContextValue,
): ReactNode[] {
  const pattern = new RegExp(INLINE_ENRICH_SOURCE, 'g');
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;

  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }

    const tokenKey = `${keyPrefix}-t-${tokenIdx++}`;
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
    } else if (groups.blobBareSha !== undefined && groups.blobBareName !== undefined) {
      const blobName = groups.blobBareName.replace(/[.,:;。，]+$/, '');
      const trailing = groups.blobBareName.slice(blobName.length);
      const rawUri = `chobits-blob://sha256/${groups.blobBareSha}/${blobName}`;
      const blobUrl = blobName ? resolveBlobHttpUrl(rawUri, ctx.allowedBlobShas) : null;
      if (blobUrl) {
        nodes.push(
          <a
            key={tokenKey}
            href={blobUrl}
            target="_blank"
            rel="noreferrer"
            className="gl-att-chip is-clickable"
            title={blobName}
          >
            <code className="mono">{rawUri}</code>
          </a>,
        );
      } else {
        nodes.push(rawUri);
      }
      if (trailing) {
        nodes.push(trailing);
      }
    } else if (groups.fileRaw !== undefined) {
      const filePath = groups.fileRaw.replace(/[.,:;。，]+$/, '');
      const trailing = groups.fileRaw.slice(filePath.length);
      if (filePath) {
        nodes.push(
          <button
            key={tokenKey}
            type="button"
            className="gl-att-chip is-clickable"
            onClick={() => ctx.callbacksRef.current.onOpenFile?.(filePath)}
            title={`Open ${filePath} in Studio Editor`}
          >
            <code className="mono">chobits-file://{filePath}</code>
          </button>,
        );
      } else {
        nodes.push(`chobits-file://${groups.fileRaw}`);
      }
      if (trailing) {
        nodes.push(trailing);
      }
    } else if (groups.mention !== undefined) {
      nodes.push(renderMentionNode(groups.mention, tokenKey, ctx.hasStudio));
    } else if (groups.uuidMention !== undefined) {
      nodes.push(renderMentionNode(groups.uuidMention, tokenKey, ctx.hasStudio));
    } else if (groups.bareMention !== undefined) {
      const resolved = resolveUniqueBareMention(groups.bareMention, ctx.identities);
      if (resolved) {
        nodes.push(renderMentionNode(resolved.address, tokenKey, ctx.hasStudio));
      } else {
        nodes.push(`@${groups.bareMention}`);
      }
    } else if (groups.seqNum !== undefined) {
      const seqNum = Number(groups.seqNum);
      if (groups.seqPrefix) {
        nodes.push(groups.seqPrefix);
      }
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
  }

  if (lastIndex < text.length) {
    nodes.push(stripAddressUuids(text.slice(lastIndex)));
  }

  return nodes;
}

function enrichChildren(children: ReactNode, ctx: MarkdownRenderContextValue): ReactNode {
  return Children.map(children, (child, idx) => {
    if (typeof child === 'string') {
      return enrichTextSegment(child, `en-${idx}`, ctx);
    }
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      // Recurse into generic inline spans (including Streamdown's animated word spans)
      // while avoiding KaTeX trees and already-rendered Chobits chips.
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
    if (typeof child === 'string') {
      return stripAddressUuids(child);
    }
    if (isValidElement<{ children?: ReactNode; className?: string }>(child)) {
      const cls = child.props.className ?? '';
      if (child.type === 'span' && !cls.includes('katex') && child.props.children !== undefined) {
        return cloneElement(child, undefined, stripUuidsInReactChildren(child.props.children));
      }
    }
    return child;
  });
}

const DefaultH1 = defaultComponents.h1;
const DefaultH2 = defaultComponents.h2;
const DefaultH3 = defaultComponents.h3;
const DefaultH4 = defaultComponents.h4;
const DefaultH5 = defaultComponents.h5;
const DefaultH6 = defaultComponents.h6;
const DefaultP = defaultComponents.p;
const DefaultLi = defaultComponents.li;
const DefaultTd = defaultComponents.td;
const DefaultTh = defaultComponents.th;
const DefaultBlockquote = defaultComponents.blockquote;

// Module-level constant component map so Streamdown's React.memo and per-block memoization
// stay referentially stable across parent re-renders and keystrokes.
const MARKDOWN_COMPONENTS: Components = {
  h1: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH1 {...props}>{enrichChildren(children, ctx)}</DefaultH1>;
  },
  h2: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH2 {...props}>{enrichChildren(children, ctx)}</DefaultH2>;
  },
  h3: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH3 {...props}>{enrichChildren(children, ctx)}</DefaultH3>;
  },
  h4: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultH4 {...props}>{enrichChildren(children, ctx)}</DefaultH4>;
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
  li: ({ children, className, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const isTask = typeof className === 'string' && className.includes('task-list-item');
    const mergedClass = isTask ? `${className} md-task-item` : className;
    return (
      <DefaultLi className={mergedClass} {...props}>
        {enrichChildren(children, ctx)}
      </DefaultLi>
    );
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
  td: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultTd {...props}>{enrichChildren(children, ctx)}</DefaultTd>;
  },
  th: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    return <DefaultTh {...props}>{enrichChildren(children, ctx)}</DefaultTh>;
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
    const cleanedChildren = stripUuidsInReactChildren(children);
    if (!href || !isAllowedRenderedLinkHref(href, ctx.allowedBlobShas)) {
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
    const ctx = useContext(MarkdownRenderContext);
    if (!src) return null;
    const verdict = isAllowedRenderedImageSrc(src, ctx.allowedBlobShas);
    if (!verdict.allowed) return null;
    const cleanAlt = alt ? stripAddressUuids(alt) : '';
    const cleanTitle = title ? stripAddressUuids(title) : undefined;
    return (
      <a
        href={src}
        target="_blank"
        rel="noreferrer"
        className="md-image-link"
        title={cleanTitle || cleanAlt || undefined}
      >
        <img
          src={src}
          alt={cleanAlt}
          title={cleanTitle}
          className="md-image"
          loading="lazy"
          referrerPolicy={verdict.isExternal ? 'no-referrer' : undefined}
        />
      </a>
    );
  },
  blockquote: ({ children, ...props }) => {
    const ctx = useContext(MarkdownRenderContext);
    const quoteProps = props as Record<string, unknown>;
    const rawAuthor = quoteProps['data-quote-author'];
    const rawSeq = quoteProps['data-quote-seq'];
    const seq = typeof rawSeq === 'string' ? Number(rawSeq) : NaN;

    if (typeof rawAuthor === 'string' && rawAuthor && Number.isFinite(seq) && seq > 0) {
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

    return (
      <DefaultBlockquote {...props}>
        {enrichChildren(children, ctx)}
      </DefaultBlockquote>
    );
  },
};

/**
 * Renders inline `@identity` mentions and strips `~<uuid>` tokens inside single-line prose
 * (such as timeline system events or sidebar project descriptions).
 */
export function InlineMentionText({ text }: { text: string }) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);
  const pattern = new RegExp(
    [
      '`(?<inlineCode>[^`]+)`',
      `(?<![A-Za-z0-9._~@-])@(?<mention>${MENTION_LOCAL_PART}(?:~[A-Za-z0-9._-]+)?@${MENTION_SITE_PART}(?:~[A-Za-z0-9._-]+)?)`,
      `(?<![A-Za-z0-9._~@-])@(?<uuidMention>${MENTION_LOCAL_PART}~${HEX_UUID_PART})(?![A-Za-z0-9_~@-])`,
      `(?<![A-Za-z0-9._~@-])@(?<bareMention>${MENTION_LOCAL_PART})(?![A-Za-z0-9_~@-])`,
    ].join('|'),
    'g',
  );
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let tokenIdx = 0;
  let match: RegExpExecArray | null;
  while ((match = pattern.exec(text)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(stripAddressUuids(text.slice(lastIndex, match.index)));
    }
    const tokenKey = `inline-m-${tokenIdx++}`;
    const groups = match.groups ?? {};
    if (groups.inlineCode !== undefined) {
      nodes.push(
        <code key={tokenKey} className="md-inline-code">
          {stripAddressUuids(groups.inlineCode)}
        </code>,
      );
    } else if (groups.mention !== undefined) {
      nodes.push(renderMentionNode(groups.mention, tokenKey, hasStudio));
    } else if (groups.uuidMention !== undefined) {
      nodes.push(renderMentionNode(groups.uuidMention, tokenKey, hasStudio));
    } else if (groups.bareMention !== undefined) {
      const resolved = resolveUniqueBareMention(groups.bareMention, identities);
      if (resolved) {
        nodes.push(renderMentionNode(resolved.address, tokenKey, hasStudio));
      } else {
        nodes.push(`@${groups.bareMention}`);
      }
    }
    lastIndex = pattern.lastIndex;
  }
  if (lastIndex < text.length) {
    nodes.push(stripAddressUuids(text.slice(lastIndex)));
  }
  return <>{nodes}</>;
}

/**
 * Interactive Streamdown GFM Markdown renderer for thread notes, summaries, and Composer preview,
 * preserving Chobits `@identity`, `chobits-file://`, `chobits-blob://`, `#seq`, and structured
 * quote blocks with Shiki syntax highlighting, KaTeX math, and CJK support.
 */
export function MarkdownBody({
  text,
  attachments,
  mode,
  isStreaming = false,
  onOpenFile,
  onJumpSeq,
  onOpenChain,
  openChainLabel,
}: MarkdownBodyProps) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);

  const callbacksRef = useRef<MarkdownCallbacks>({ onOpenFile, onJumpSeq, onOpenChain });
  callbacksRef.current = { onOpenFile, onJumpSeq, onOpenChain };

  // Serialize allowed blob SHAs to a stable primitive key so fresh `[]` arrays from callers
  // (like Composer) never invalidate Streamdown's remarkPlugins memoization.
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
    }),
    [identities, hasStudio, allowedBlobShas, openChainLabel, hasOpenChain],
  );

  const normalized = (text || '').replace(/\r\n/g, '\n');
  if (!normalized.trim()) {
    return null;
  }

  const effectiveMode = mode ?? (isStreaming ? 'streaming' : 'static');
  const animatedConfig = useMemo(
    () =>
      isStreaming
        ? ({
            animation: 'fadeIn',
            duration: Number.parseInt(durationModerate01, 10),
            sep: 'word',
          } as const)
        : false,
    [isStreaming],
  );

  return (
    <MarkdownRenderContext.Provider value={renderCtxValue}>
      <div className="chobits-streamdown-root">
        <Streamdown
          mode={effectiveMode}
          isAnimating={isStreaming}
          parseIncompleteMarkdown={effectiveMode === 'streaming'}
          animated={animatedConfig}
          caret={isStreaming ? 'block' : undefined}
          plugins={studioStreamdownPlugins}
          remarkPlugins={remarkPlugins}
          rehypePlugins={STUDIO_REHYPE_PLUGINS}
          disableAutolinkProtocols={STUDIO_DISABLED_AUTOLINKS}
          components={MARKDOWN_COMPONENTS}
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
}
