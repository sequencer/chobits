import { Children, isValidElement, useMemo, type ReactNode } from 'react';
import ReactMarkdown, { type Components } from 'react-markdown';
import remarkGfm from 'remark-gfm';
import { extractWikiToc } from '../lib/wikiToc';
import { ShikiCodeBlock } from './ShikiCodeBlock';

export interface GfmMarkdownProps {
  text: string;
}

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

function makeGfmComponents(
  tocByLine: Map<number, string>,
  fallbackQueue: string[],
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
          {children}
        </h1>
      );
    },
    h2({ node, children, ...props }) {
      return (
        <h2 id={headingId(node)} {...props}>
          {children}
        </h2>
      );
    },
    h3({ node, children, ...props }) {
      return (
        <h3 id={headingId(node)} {...props}>
          {children}
        </h3>
      );
    },
    h4({ node, children, ...props }) {
      return (
        <h4 id={headingId(node)} {...props}>
          {children}
        </h4>
      );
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
        const rawCode = flattenText(first.props.children).replace(/\n$/, '');
        return <ShikiCodeBlock code={rawCode} language={langMatch?.[1]} />;
      }
      return <pre className="shiki-code-block">{children}</pre>;
    },
    code({ className, children, ...props }) {
      return (
        <code className={className ? `md-inline-code ${className}` : 'md-inline-code'} {...props}>
          {children}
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
  };
}

/**
 * Full GitHub Flavored Markdown renderer with Shiki code highlighting and heading anchor IDs.
 */
export function GfmMarkdown({ text }: GfmMarkdownProps) {
  const tocItems = useMemo(() => extractWikiToc(text), [text]);
  const tocByLine = useMemo(
    () => new Map(tocItems.map((item) => [item.line, item.id])),
    [tocItems],
  );
  const fallbackIds = useMemo(() => tocItems.map((item) => item.id), [tocItems]);
  const components = makeGfmComponents(tocByLine, fallbackIds);

  return (
    <ReactMarkdown remarkPlugins={[remarkGfm]} components={components}>
      {text}
    </ReactMarkdown>
  );
}
