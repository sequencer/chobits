import { useSyncExternalStore } from 'react';
import { createCjkPlugin } from '@streamdown/cjk';
import { defaultRehypePlugins, defaultRemarkPlugins, type MathPlugin, type PluginConfig, type StreamdownProps } from 'streamdown/core';
import { resolveBlobHttpUrl, resolveMarkdownImageSrc } from './blobUri';
import { stripAddressUuids } from './identityPrettifier';
import { studioCodePlugin } from './streamdownShiki';
import { parseStructuredQuoteHeader } from './threadStream';

const SAFE_EXTERNAL_LINK_RE = /^(?:https?:\/\/|mailto:|chobits-thread:\/\/|#)/i;
const MATH_ESCAPED_TILDE_RE = /\\~(?=[0-9a-fA-F]{6,})/g;
const CODE_OR_MATH_TYPES: Record<string, true> = { code: true, inlineCode: true, math: true, inlineMath: true };

export function hasMathSyntax(text: string): boolean {
  return text.includes('$') || text.includes('\\(') || text.includes('\\[');
}

const baseStreamdownPlugins: PluginConfig = {
  code: studioCodePlugin,
  cjk: createCjkPlugin({ singleTilde: false }),
};

let loadedMathPlugin: MathPlugin | null = null;
let fullStreamdownPlugins: PluginConfig | null = null;
let mathLoadPromise: Promise<void> | null = null;
const mathListeners = new Set<() => void>();

// Synchronously preload KaTeX math in Vitest SSR runs; dead-code-eliminated in production builds.
if (import.meta.env.MODE === 'test') {
  // Code-split boundary: static import would force 253 KB KaTeX into every thread load.
  const { createMathPlugin } = await import('@streamdown/math');
  loadedMathPlugin = createMathPlugin({ singleDollarTextMath: true });
  fullStreamdownPlugins = { ...baseStreamdownPlugins, math: loadedMathPlugin };
}

let katexStylesRequested = false;
export function ensureKatexStyles(text: string): void {
  if (katexStylesRequested || typeof window === 'undefined') return;
  if (hasMathSyntax(text)) {
    katexStylesRequested = true;
    // Code-split KaTeX stylesheet until math markup appears.
    void import('katex/dist/katex.min.css');
  }
}

function requestMathPlugin(): void {
  if (loadedMathPlugin || mathLoadPromise || typeof window === 'undefined') return;
  katexStylesRequested = true;
  // Code-split @streamdown/math (253 KB KaTeX) + CSS on demand when math syntax is encountered.
  mathLoadPromise = Promise.all([
    import('@streamdown/math'),
    import('katex/dist/katex.min.css'),
  ])

    .then(([{ createMathPlugin }]) => {
      loadedMathPlugin = createMathPlugin({ singleDollarTextMath: true });
      fullStreamdownPlugins = { ...baseStreamdownPlugins, math: loadedMathPlugin };
      for (const listener of mathListeners) listener();
    })
    .catch(() => {
      mathLoadPromise = null;
    });
}

function subscribeMath(listener: () => void) {
  if (!loadedMathPlugin) {
    mathListeners.add(listener);
    requestMathPlugin();
  }
  return () => { mathListeners.delete(listener); };
}

const noSubscription = () => () => {};
const getMathPlugins = () => fullStreamdownPlugins ?? baseStreamdownPlugins;
const getBasePlugins = () => baseStreamdownPlugins;

export function useStudioStreamdownPlugins(text: string): PluginConfig {
  const needsMath = hasMathSyntax(text);
  const getSnapshot = needsMath ? getMathPlugins : getBasePlugins;
  return useSyncExternalStore(needsMath ? subscribeMath : noSubscription, getSnapshot, getSnapshot);
}

export const studioStreamdownPlugins: PluginConfig = fullStreamdownPlugins ?? baseStreamdownPlugins;

export const VERIFIED_BLOB_HTTP_RE = /^\/fed\/v1\/blobs\/([0-9a-f]{64})$/;
export const STUDIO_CONTROLS = {
  code: { copy: true, download: true },
  table: { copy: true, download: true, fullscreen: true },
} as const;
export const STUDIO_DISABLED_AUTOLINKS = ['mailto'];

export const isSafeExternalLinkUrl = (url: string): boolean => SAFE_EXTERNAL_LINK_RE.test(url.trim());

export function isAllowedRenderedImageSrc(
  src: string,
  allowedBlobShas?: ReadonlySet<string>,
): { allowed: boolean; isExternal: boolean } {
  const m = VERIFIED_BLOB_HTTP_RE.exec(src);
  if (m?.[1]) return { allowed: allowedBlobShas === undefined || allowedBlobShas.has(m[1]), isExternal: false };
  return src.startsWith('https://') ? { allowed: true, isExternal: true } : { allowed: false, isExternal: false };
}

export function isAllowedRenderedLinkHref(href: string, allowedBlobShas?: ReadonlySet<string>): boolean {
  const m = VERIFIED_BLOB_HTTP_RE.exec(href);
  return m?.[1] ? allowedBlobShas === undefined || allowedBlobShas.has(m[1]) : isSafeExternalLinkUrl(href);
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
  data?: { hProperties?: Record<string, string>; hChildren?: MdastNode[] };
}
type RefDef = { url: string; title: string | null };

const flattenMdastText = (n: MdastNode): string =>
  typeof n.value === 'string' ? n.value : Array.isArray(n.children) ? n.children.map(flattenMdastText).join('') : '';

function collectDefinitions(nodes: MdastNode[], defs: Map<string, RefDef>): void {
  for (const node of nodes) {
    if (node.type === 'definition' && typeof node.identifier === 'string') {
      const key = node.identifier.toLowerCase();
      if (!defs.has(key)) defs.set(key, { url: node.url ?? '', title: typeof node.title === 'string' ? node.title : null });
    }
    if (Array.isArray(node.children)) collectDefinitions(node.children, defs);
  }
}

function extractQuoteHeader(bqNode: MdastNode): void {
  const first = bqNode.children?.[0];
  const inline = first?.type === 'paragraph' ? first.children?.[0] : undefined;
  if (!first?.children || inline?.type !== 'text' || typeof inline.value !== 'string') return;
  const nl = inline.value.indexOf('\n');
  const parsed = parseStructuredQuoteHeader((nl === -1 ? inline.value : inline.value.slice(0, nl)).trim());
  if (!parsed) return;

  bqNode.data = {
    ...bqNode.data,
    hProperties: { ...bqNode.data?.hProperties, dataQuoteAuthor: parsed.author, dataQuoteSeq: String(parsed.seq) },
  };
  const rest = nl === -1 ? '' : inline.value.slice(nl + 1);
  const remaining = parsed.inlineRemainder && rest ? `${parsed.inlineRemainder}\n${rest}` : parsed.inlineRemainder || rest;
  if (remaining) {
    inline.value = remaining;
  } else {
    first.children.shift();
    if (first.children[0]?.type === 'break') first.children.shift();
  }
  if (first.children.length === 0) bqNode.children!.shift();
}

function stripUuidsInSubtree(nodes: MdastNode[]): void {
  for (const n of nodes) {
    if (typeof n.value === 'string') n.value = stripAddressUuids(n.value);
    if (typeof n.title === 'string') n.title = stripAddressUuids(n.title);
    if (typeof n.alt === 'string') n.alt = stripAddressUuids(n.alt);
    if (Array.isArray(n.children)) stripUuidsInSubtree(n.children);
  }
}

function transformMdastChildren(
  nodes: MdastNode[],
  defs: Map<string, RefDef>,
  allowedBlobShas?: ReadonlySet<string>,
  enableStructuredQuotes?: boolean,
): void {
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    if (!node) continue;
    if (node.type === 'definition') { nodes.splice(i--, 1); continue; }

    if (CODE_OR_MATH_TYPES[node.type]) {
      const isMath = node.type === 'math' || node.type === 'inlineMath';
      const clean = (v: string) => stripAddressUuids(isMath && v.includes('\\~') ? v.replace(MATH_ESCAPED_TILDE_RE, '~') : v);
      if (typeof node.value === 'string') node.value = clean(node.value);
      if (Array.isArray(node.data?.hChildren)) {
        for (const c of node.data.hChildren) if (typeof c.value === 'string') c.value = clean(c.value);
        stripUuidsInSubtree(node.data.hChildren);
      }
      continue;
    }

    if (node.type === 'blockquote' && enableStructuredQuotes) extractQuoteHeader(node);

    if (node.type === 'image' || node.type === 'imageReference' || node.type === 'link' || node.type === 'linkReference') {
      const isImg = node.type === 'image' || node.type === 'imageReference';
      const isRef = node.type === 'imageReference' || node.type === 'linkReference';
      const def = isRef && typeof node.identifier === 'string' ? defs.get(node.identifier.toLowerCase()) : undefined;
      const url = isRef ? (def?.url ?? '') : (node.url ?? '');
      const title = isRef ? (def?.title ?? null) : (node.title ?? null);

      if (isImg) {
        const resolved = url ? resolveMarkdownImageSrc(url, allowedBlobShas) : null;
        nodes[i] = resolved
          ? { type: 'image', url: resolved.src, alt: typeof node.alt === 'string' ? stripAddressUuids(node.alt) : '', title: typeof title === 'string' ? stripAddressUuids(title) : null }
          : { type: 'text', value: stripAddressUuids(isRef && !def ? `![${node.alt ?? ''}][${node.label ?? node.identifier ?? ''}]` : `![${node.alt ?? ''}](${url}${title ? ` "${title}"` : ''})`) };
      } else {
        const trimmed = url.trim();
        const validated = !trimmed ? null : trimmed.startsWith('chobits-blob://') ? resolveBlobHttpUrl(trimmed, allowedBlobShas) : isSafeExternalLinkUrl(trimmed) ? trimmed : null;
        if (validated) {
          const linkChildren = Array.isArray(node.children) ? node.children : [];
          transformMdastChildren(linkChildren, defs, allowedBlobShas, enableStructuredQuotes);
          stripUuidsInSubtree(linkChildren);
          nodes[i] = { type: 'link', url: validated, title: typeof title === 'string' ? stripAddressUuids(title) : null, children: linkChildren };
        } else {
          const label = flattenMdastText(node);
          nodes[i] = { type: 'text', value: stripAddressUuids(url.startsWith('chobits-blob://') ? `[${label}](${url})` : label || url) };
        }
      }
      continue;
    }

    if (Array.isArray(node.children)) transformMdastChildren(node.children, defs, allowedBlobShas, enableStructuredQuotes);
  }
}

function remarkChobitsSecurity(options?: { allowedBlobShas?: ReadonlySet<string>; enableStructuredQuotes?: boolean }) {
  return (tree: MdastNode) => {
    if (!Array.isArray(tree.children)) return;
    const defs = new Map<string, RefDef>();
    collectDefinitions(tree.children, defs);
    transformMdastChildren(tree.children, defs, options?.allowedBlobShas, Boolean(options?.enableStructuredQuotes));
  };
}

const DEFAULT_REMARK_PLUGINS = Object.values(defaultRemarkPlugins);
export function buildChobitsRemarkPlugins(
  allowedBlobShas?: ReadonlySet<string>,
  options?: { enableStructuredQuotes?: boolean },
): NonNullable<StreamdownProps['remarkPlugins']> {
  return [...DEFAULT_REMARK_PLUGINS, [remarkChobitsSecurity, { allowedBlobShas, enableStructuredQuotes: Boolean(options?.enableStructuredQuotes) }]];
}

const defaultSanitize = defaultRehypePlugins.sanitize;
const [sanitizeFn, baseSchema] = Array.isArray(defaultSanitize)
  ? (defaultSanitize as [unknown, { attributes?: Record<string, unknown[]> }])
  : [defaultSanitize, {} as { attributes?: Record<string, unknown[]> }];

export const STUDIO_REHYPE_PLUGINS: NonNullable<StreamdownProps['rehypePlugins']> = [
  [sanitizeFn as never, {
    ...baseSchema,
    attributes: { ...baseSchema?.attributes, blockquote: [...(baseSchema?.attributes?.blockquote ?? []), 'dataQuoteAuthor', 'dataQuoteSeq'] },
  }],
  ...(defaultRehypePlugins.undoubleClobberPrefix ? [defaultRehypePlugins.undoubleClobberPrefix] : []),
  ...(defaultRehypePlugins.harden ? [defaultRehypePlugins.harden] : []),
];
