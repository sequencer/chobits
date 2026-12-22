import { createCjkPlugin } from '@streamdown/cjk';
import { createMathPlugin } from '@streamdown/math';
import {
  defaultRehypePlugins,
  defaultRemarkPlugins,
  type PluginConfig,
  type StreamdownProps,
} from 'streamdown/core';
import { resolveBlobHttpUrl, resolveMarkdownImageSrc } from './blobUri';
import { stripAddressUuids } from './identityPrettifier';
import { studioCodePlugin } from './streamdownShiki';
import { parseStructuredQuoteHeader } from './threadStream';

const cjkPlugin = createCjkPlugin({ singleTilde: false });
const mathPlugin = createMathPlugin({ singleDollarTextMath: true });

/**
 * Shared Streamdown plugin bundle for Chobits Studio:
 * - Studio's lazy Shiki highlighter (with HDL/CUDA aliases & UUID stripping)
 * - CJK typography/emphasis fixes (singleTilde disabled to preserve `~<uuid>` tokens)
 * - KaTeX math (`$...$` inline and `$$...$$` display)
 */
export const studioStreamdownPlugins: PluginConfig = {
  code: studioCodePlugin,
  cjk: cjkPlugin,
  math: mathPlugin,
};

export const VERIFIED_BLOB_HTTP_RE = /^\/fed\/v1\/blobs\/([0-9a-f]{64})$/;

/**
 * External/fragment link schemes permitted in Markdown links.
 * Deliberately excludes `/fed/v1/blobs/` so user-authored paths cannot bypass
 * `chobits-blob://` + `allowedBlobShas` verification.
 */
export function isSafeExternalLinkUrl(url: string): boolean {
  const lower = url.trim().toLowerCase();
  return (
    lower.startsWith('https://') ||
    lower.startsWith('http://') ||
    lower.startsWith('mailto:') ||
    lower.startsWith('#')
  );
}

/**
 * Defense-in-depth check for rendered `<img>` `src` values.
 */
export function isAllowedRenderedImageSrc(
  src: string,
  allowedBlobShas?: ReadonlySet<string>,
): { allowed: boolean; isExternal: boolean } {
  const blobMatch = VERIFIED_BLOB_HTTP_RE.exec(src);
  if (blobMatch && blobMatch[1]) {
    if (allowedBlobShas !== undefined && !allowedBlobShas.has(blobMatch[1])) {
      return { allowed: false, isExternal: false };
    }
    return { allowed: true, isExternal: false };
  }
  if (src.startsWith('https://')) {
    return { allowed: true, isExternal: true };
  }
  return { allowed: false, isExternal: false };
}

/**
 * Defense-in-depth check for rendered `<a>` `href` values.
 */
export function isAllowedRenderedLinkHref(
  href: string,
  allowedBlobShas?: ReadonlySet<string>,
): boolean {
  const blobMatch = VERIFIED_BLOB_HTTP_RE.exec(href);
  if (blobMatch && blobMatch[1]) {
    return allowedBlobShas === undefined || allowedBlobShas.has(blobMatch[1]);
  }
  return isSafeExternalLinkUrl(href);
}

interface MdastNode {
  type: string;
  value?: string;
  url?: string;
  alt?: string | null;
  title?: string | null;
  identifier?: string;
  label?: string;
  children?: MdastNode[];
  data?: {
    hProperties?: Record<string, string>;
    hChildren?: MdastNode[];
  };
}

interface RefDefinition {
  url: string;
  title: string | null;
}

function flattenMdastText(node: MdastNode): string {
  if (typeof node.value === 'string') return node.value;
  if (Array.isArray(node.children)) {
    return node.children.map(flattenMdastText).join('');
  }
  return '';
}

function collectDefinitions(nodes: MdastNode[], defs: Map<string, RefDefinition>): void {
  for (const node of nodes) {
    if (node.type === 'definition' && typeof node.identifier === 'string') {
      const key = node.identifier.toLowerCase();
      if (!defs.has(key)) {
        defs.set(key, {
          url: node.url ?? '',
          title: typeof node.title === 'string' ? node.title : null,
        });
      }
    }
    if (Array.isArray(node.children)) {
      collectDefinitions(node.children, defs);
    }
  }
}

/**
 * Extracts a Chobits structured quote header (`@author (#seq) 写道：`) from the first line
 * of a blockquote's leading paragraph while keeping all remaining inline/block Markdown intact.
 */
function extractQuoteHeaderFromBlockquote(bqNode: MdastNode): void {
  const children = bqNode.children;
  if (!Array.isArray(children) || children.length === 0) return;

  const first = children[0];
  if (!first || first.type !== 'paragraph' || !Array.isArray(first.children) || first.children.length === 0) {
    return;
  }

  // Only inspect leading text before the first hard/soft line break so rich Markdown
  // (bold/links/code/math) on the remainder of the line or subsequent lines stays intact.
  const firstInline = first.children[0];
  if (!firstInline || firstInline.type !== 'text' || typeof firstInline.value !== 'string') {
    return;
  }

  const newlineIdx = firstInline.value.indexOf('\n');
  const headText = newlineIdx === -1 ? firstInline.value : firstInline.value.slice(0, newlineIdx);
  const restOfFirstText = newlineIdx === -1 ? '' : firstInline.value.slice(newlineIdx + 1);

  const parsed = parseStructuredQuoteHeader(headText.trim());
  if (!parsed) return;

  bqNode.data = {
    ...bqNode.data,
    hProperties: {
      ...bqNode.data?.hProperties,
      dataQuoteAuthor: parsed.author,
      dataQuoteSeq: String(parsed.seq),
    },
  };

  // Rebuild the leading text node with only the quote header stripped.
  const remainingPrefix =
    parsed.inlineRemainder && restOfFirstText
      ? `${parsed.inlineRemainder}\n${restOfFirstText}`
      : parsed.inlineRemainder || restOfFirstText;

  if (remainingPrefix.length > 0) {
    firstInline.value = remainingPrefix;
  } else {
    first.children.shift();
    // If the header ended with a hard Markdown break (`<br>`), drop that separator break too.
    if (first.children[0]?.type === 'break') {
      first.children.shift();
    }
  }

  if (first.children.length === 0) {
    children.shift();
  }
}

function stripUuidsInSubtree(nodes: MdastNode[]): void {
  for (const node of nodes) {
    if (typeof node.value === 'string') {
      node.value = stripAddressUuids(node.value);
    }
    if (typeof node.title === 'string') {
      node.title = stripAddressUuids(node.title);
    }
    if (typeof node.alt === 'string') {
      node.alt = stripAddressUuids(node.alt);
    }
    if (Array.isArray(node.children)) {
      stripUuidsInSubtree(node.children);
    }
  }
}

function resolveValidatedLinkUrl(
  rawUrl: string,
  allowedBlobShas?: ReadonlySet<string>,
): string | null {
  const trimmed = rawUrl.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith('chobits-blob://')) {
    return resolveBlobHttpUrl(trimmed, allowedBlobShas);
  }
  return isSafeExternalLinkUrl(trimmed) ? trimmed : null;
}

function transformMdastChildren(
  nodes: MdastNode[],
  defs: Map<string, RefDefinition>,
  allowedBlobShas?: ReadonlySet<string>,
  enableStructuredQuotes?: boolean,
): void {
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    if (!node) continue;

    // Remove reference definitions after collecting them so remark-rehype never resolves
    // unvalidated reference URLs.
    if (node.type === 'definition') {
      nodes.splice(i, 1);
      i--;
      continue;
    }

    if (
      node.type === 'code' ||
      node.type === 'inlineCode' ||
      node.type === 'math' ||
      node.type === 'inlineMath'
    ) {
      const isMath = node.type === 'math' || node.type === 'inlineMath';
      const cleanVal = (v: string) =>
        stripAddressUuids(isMath ? v.replace(/\\~(?=[0-9a-fA-F]{6,})/g, '~') : v);
      if (typeof node.value === 'string') {
        node.value = cleanVal(node.value);
      }
      if (Array.isArray(node.data?.hChildren)) {
        for (const child of node.data.hChildren) {
          if (typeof child.value === 'string') {
            child.value = cleanVal(child.value);
          }
        }
        stripUuidsInSubtree(node.data.hChildren);
      }
      continue;
    }

    if (node.type === 'blockquote' && enableStructuredQuotes) {
      extractQuoteHeaderFromBlockquote(node);
    }

    if (node.type === 'image' || node.type === 'imageReference') {
      const def =
        node.type === 'imageReference' && typeof node.identifier === 'string'
          ? defs.get(node.identifier.toLowerCase())
          : undefined;
      const rawUrl = node.type === 'imageReference' ? (def?.url ?? '') : (node.url ?? '');
      const rawTitle = node.type === 'imageReference' ? (def?.title ?? null) : (node.title ?? null);
      const resolved = rawUrl ? resolveMarkdownImageSrc(rawUrl, allowedBlobShas) : null;

      if (resolved) {
        nodes[i] = {
          type: 'image',
          url: resolved.src,
          alt: typeof node.alt === 'string' ? stripAddressUuids(node.alt) : '',
          title: typeof rawTitle === 'string' ? stripAddressUuids(rawTitle) : null,
        };
      } else {
        const altText = node.alt ?? '';
        const titlePart = rawTitle ? ` "${rawTitle}"` : '';
        nodes[i] = {
          type: 'text',
          value: stripAddressUuids(
            node.type === 'imageReference' && !def
              ? `![${altText}][${node.label ?? node.identifier ?? ''}]`
              : `![${altText}](${rawUrl}${titlePart})`,
          ),
        };
      }
      continue;
    }

    if (node.type === 'link' || node.type === 'linkReference') {
      const def =
        node.type === 'linkReference' && typeof node.identifier === 'string'
          ? defs.get(node.identifier.toLowerCase())
          : undefined;
      const rawUrl = node.type === 'linkReference' ? (def?.url ?? '') : (node.url ?? '');
      const rawTitle = node.type === 'linkReference' ? (def?.title ?? null) : (node.title ?? null);
      const validated = resolveValidatedLinkUrl(rawUrl, allowedBlobShas);

      if (validated) {
        const linkChildren = Array.isArray(node.children) ? node.children : [];
        transformMdastChildren(linkChildren, defs, allowedBlobShas, enableStructuredQuotes);
        stripUuidsInSubtree(linkChildren);
        nodes[i] = {
          type: 'link',
          url: validated,
          title: typeof rawTitle === 'string' ? stripAddressUuids(rawTitle) : null,
          children: linkChildren,
        };
      } else {
        const label = flattenMdastText(node);
        nodes[i] = {
          type: 'text',
          value: stripAddressUuids(
            rawUrl.startsWith('chobits-blob://')
              ? `[${label}](${rawUrl})`
              : label || rawUrl,
          ),
        };
      }
      continue;
    }

    if (Array.isArray(node.children)) {
      transformMdastChildren(node.children, defs, allowedBlobShas, enableStructuredQuotes);
    }
  }
}

interface RemarkChobitsOptions {
  allowedBlobShas?: ReadonlySet<string>;
  enableStructuredQuotes?: boolean;
}

/**
 * Remark plugin that enforces Chobits blob/image/link URL allowlists (including reference
 * definitions), strips `~<uuid>` tokens from code/math/link/image AST nodes, and extracts
 * structured quote headers without destroying Markdown inside quoted bodies.
 */
function remarkChobitsSecurity(options?: RemarkChobitsOptions) {
  const allowedBlobShas = options?.allowedBlobShas;
  const enableStructuredQuotes = Boolean(options?.enableStructuredQuotes);
  return (tree: MdastNode) => {
    if (!Array.isArray(tree.children)) return;
    const defs = new Map<string, RefDefinition>();
    collectDefinitions(tree.children, defs);
    transformMdastChildren(tree.children, defs, allowedBlobShas, enableStructuredQuotes);
  };
}

const DEFAULT_REMARK_PLUGINS = Object.values(defaultRemarkPlugins);

export function buildChobitsRemarkPlugins(
  allowedBlobShas?: ReadonlySet<string>,
  options?: { enableStructuredQuotes?: boolean },
): NonNullable<StreamdownProps['remarkPlugins']> {
  return [
    ...DEFAULT_REMARK_PLUGINS,
    [
      remarkChobitsSecurity,
      {
        allowedBlobShas,
        enableStructuredQuotes: Boolean(options?.enableStructuredQuotes),
      },
    ],
  ];
}

// Extend Streamdown's default rehype-sanitize schema to preserve our MDAST-emitted
// structured quote attributes (`data-quote-author`, `data-quote-seq`) on `<blockquote>`.
const defaultSanitizeEntry = defaultRehypePlugins.sanitize;
const [sanitizePluginFn, baseSanitizeSchema] = Array.isArray(defaultSanitizeEntry)
  ? (defaultSanitizeEntry as [unknown, { attributes?: Record<string, unknown[]> }])
  : [defaultSanitizeEntry, {} as { attributes?: Record<string, unknown[]> }];

export const STUDIO_REHYPE_PLUGINS: NonNullable<StreamdownProps['rehypePlugins']> = [
  [
    sanitizePluginFn as never,
    {
      ...baseSanitizeSchema,
      attributes: {
        ...baseSanitizeSchema?.attributes,
        blockquote: [
          ...(baseSanitizeSchema?.attributes?.blockquote ?? []),
          'dataQuoteAuthor',
          'dataQuoteSeq',
        ],
      },
    },
  ],
  ...(defaultRehypePlugins.undoubleClobberPrefix
    ? [defaultRehypePlugins.undoubleClobberPrefix]
    : []),
  ...(defaultRehypePlugins.harden ? [defaultRehypePlugins.harden] : []),
];

export const STUDIO_CONTROLS = {
  code: { copy: true, download: true },
  table: { copy: true, download: true, fullscreen: true },
} as const;

export const STUDIO_DISABLED_AUTOLINKS = ['mailto'];
