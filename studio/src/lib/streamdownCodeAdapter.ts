import { isValidElement, type ReactNode } from 'react';
import { STUDIO_CUSTOM_RENDERER_LANGUAGES } from './streamdownPlugins';

const LANGUAGE_CLASS_RE = /language-([^\s]+)/;
const START_LINE_RE = /(?:showLineNumbers|startLine)=(\d+)/;
const NO_LINE_NUMBERS_RE = /\b(?:noLineNumbers|no-line-numbers)\b/;

export interface StreamdownCodeBlockProps {
  code: string;
  language: string;
  startLine?: number;
  lineNumbers: boolean;
}

interface HastCodeNodeLike {
  properties?: Record<string, unknown>;
}

/** Returns true when `language` is owned by a registered Streamdown custom renderer (e.g. Mermaid). */
export function isStreamdownCustomRendererLanguage(language: string): boolean {
  return Boolean(language) && STUDIO_CUSTOM_RENDERER_LANGUAGES.has(language.toLowerCase());
}

/**
 * Isolates Streamdown's fenced-code `code` component props (`className`, `children`,
 * HAST `node.properties.metastring`) into structured props for `StudioCodeBlock`.
 */
export function extractStreamdownCodeBlockProps(
  className: string | undefined,
  children: ReactNode,
  node?: HastCodeNodeLike,
): StreamdownCodeBlockProps {
  const language = className?.match(LANGUAGE_CLASS_RE)?.[1] ?? '';

  let code = '';
  if (typeof children === 'string') {
    code = children;
  } else if (
    isValidElement<{ children?: unknown }>(children) &&
    typeof children.props.children === 'string'
  ) {
    code = children.props.children;
  }

  const rawMeta = node?.properties?.metastring;
  const meta = typeof rawMeta === 'string' ? rawMeta : '';
  const startLineMatch = meta.match(START_LINE_RE);
  const parsedStart = startLineMatch ? Number.parseInt(startLineMatch[1]!, 10) : undefined;
  const startLine =
    parsedStart !== undefined && Number.isFinite(parsedStart) && parsedStart >= 1
      ? parsedStart
      : undefined;
  const lineNumbers = !NO_LINE_NUMBERS_RE.test(meta);

  return { code, language, startLine, lineNumbers };
}
