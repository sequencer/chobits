import { Children, isValidElement, useContext, useMemo, type ReactNode } from 'react';
import ReactMarkdown, { defaultUrlTransform, type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { StudioContext } from '../api/studioContext';
import { isDeletedSentinelAddress } from '../api/wakePlan';
import { resolveBlobHttpUrl } from '../lib/blobUri';
import {
  DELETED_ACCOUNT_LABEL,
  formatVisibleName,
  resolveUniqueBareMention,
  stripAddressUuids,
} from '../lib/identityPrettifier';
import { extractWikiToc } from '../lib/wikiToc';
import type { Identity } from '../types/models';
import { IdentityBadge } from './IdentityBadge';
import { ShikiCodeBlock } from './ShikiCodeBlock';

export interface GfmMarkdownProps {
  text: string;
}

const GFM_MENTION_LOCAL = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const GFM_MENTION_SITE = '[A-Za-z0-9_-]+(?:\\.[A-Za-z0-9_-]+)*';
const GFM_HEX_UUID = '[0-9a-fA-F]{6,}(?:-[0-9a-fA-F]{4,}){0,4}';

function flattenText(node: ReactNode): string {
  if (typeof node === 'string' || typeof node === 'number') {
    return String(node);
  }
  if (Array.isArray(node)) {
    return node.map(flattenText).join('');
  }
  if (isValidElement<{ children?: ReactNode }>(node)) {
    return flattenText(node.props.children);
  }
  return '';
}

function prettifyStringSegment(
  text: string,
  keyPrefix: string,
  identities: readonly Identity[],
  hasStudio: boolean,
): ReactNode[] {
  const pattern = new RegExp(
    [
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
    if (groups.mention !== undefined) {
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
    return child;
  });
}

function makeGfmComponents(
  tocByLine: Map<number, string>,
  fallbackQueue: string[],
  identities: readonly Identity[],
  hasStudio: boolean,
): Components {
  let cursor = 0;
  const headingId = (node: { position?: { start?: { line?: number } } } | undefined) => {
    const line = node?.position?.start?.line;
    if (line && tocByLine.has(line)) {
      return tocByLine.get(line);
    }
    return fallbackQueue[cursor++];
  };

  return {
    h1({ node, children, ...props }) {
      return (
        <h1 id={headingId(node)} {...props}>
          {prettifyGfmChildren(children, identities, hasStudio)}
        </h1>
      );
    },
    h2({ node, children, ...props }) {
      return (
        <h2 id={headingId(node)} {...props}>
          {prettifyGfmChildren(children, identities, hasStudio)}
        </h2>
      );
    },
    h3({ node, children, ...props }) {
      return (
        <h3 id={headingId(node)} {...props}>
          {prettifyGfmChildren(children, identities, hasStudio)}
        </h3>
      );
    },
    h4({ node, children, ...props }) {
      return (
        <h4 id={headingId(node)} {...props}>
          {prettifyGfmChildren(children, identities, hasStudio)}
        </h4>
      );
    },
    p({ children, ...props }) {
      return <p {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</p>;
    },
    li({ children, ...props }) {
      return <li {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</li>;
    },
    td({ children, ...props }) {
      return <td {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</td>;
    },
    th({ children, ...props }) {
      return <th {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</th>;
    },
    blockquote({ children, ...props }) {
      return <blockquote {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</blockquote>;
    },
    strong({ children, ...props }) {
      return <strong {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</strong>;
    },
    em({ children, ...props }) {
      return <em {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</em>;
    },
    del({ children, ...props }) {
      return <del {...props}>{prettifyGfmChildren(children, identities, hasStudio)}</del>;
    },
    pre({ children }) {
      const childArray = Children.toArray(children);
      const first = childArray[0];
      if (
        isValidElement<{ className?: string; children?: ReactNode }>(first) &&
        first.type === 'code'
      ) {
        const className = first.props.className ?? '';
        const langMatch = /language-([^\s]+)/.exec(className);
        const rawCode = stripAddressUuids(flattenText(first.props.children).replace(/\n$/, ''));
        return <ShikiCodeBlock code={rawCode} language={langMatch?.[1]} />;
      }
      return <pre className="shiki-code-block">{children}</pre>;
    },
    code({ className, children, ...props }) {
      const cleanedChildren = Children.map(children, (child) =>
        typeof child === 'string' ? stripAddressUuids(child) : child,
      );
      return (
        <code className={className ? `md-inline-code ${className}` : 'md-inline-code'} {...props}>
          {cleanedChildren}
        </code>
      );
    },
    a({ href, children, ...props }) {
      return (
        <a href={href} target="_blank" rel="noreferrer" {...props}>
          {children}
        </a>
      );
    },
    img({ src, alt, title, ...props }) {
      if (!src) {
        return null;
      }
      const isExternal = src.startsWith('http://') || src.startsWith('https://');
      return (
        <img
          src={src}
          alt={alt ?? ''}
          title={title}
          className="md-image"
          loading="lazy"
          referrerPolicy={isExternal ? 'no-referrer' : undefined}
          {...props}
        />
      );
    },
  };
}

/**
 * Full GitHub Flavored Markdown renderer with Shiki code highlighting and heading anchor IDs.
 */
export function GfmMarkdown({ text }: GfmMarkdownProps) {
  const studioCtx = useContext(StudioContext);
  const identities = studioCtx?.identities ?? [];
  const hasStudio = Boolean(studioCtx);
  const tocItems = useMemo(() => extractWikiToc(text), [text]);
  const tocByLine = useMemo(
    () => new Map(tocItems.map((item) => [item.line, item.id])),
    [tocItems],
  );
  const fallbackIds = useMemo(() => tocItems.map((item) => item.id), [tocItems]);
  const components = makeGfmComponents(tocByLine, fallbackIds, identities, hasStudio);

  return (
    <ReactMarkdown
      remarkPlugins={[remarkGfm]}
      components={components}
      urlTransform={(url) =>
        url.startsWith('chobits-blob://')
          ? (resolveBlobHttpUrl(url) ?? '')
          : defaultUrlTransform(url)
      }
    >
      {text}
    </ReactMarkdown>
  );
}
