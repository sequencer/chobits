import { useSyncExternalStore } from 'react';
import { createCjkPlugin } from '@streamdown/cjk';
import { defaultRehypePlugins, defaultRemarkPlugins, type MathPlugin, type PluginConfig, type StreamdownProps } from 'streamdown/core';
import { MermaidCodeBlock } from '../components/MermaidCodeBlock';
import { resolveMarkdownImageSrc } from './blobUri';
import { stripAddressUuids } from './identityPrettifier';
import {
  isAllowedRenderedImageSrc,
  isAllowedRenderedLinkHref,
  isSafeExternalLinkUrl,
} from './markdownUrlPolicy';
import { studioCodePlugin } from './streamdownShiki';
import { parseStructuredQuoteHeader } from './threadStream';
import { parseWorkspaceLink } from './workspaceLink';

export { isAllowedRenderedImageSrc, isAllowedRenderedLinkHref, isSafeExternalLinkUrl };

const MATH_ESCAPED_TILDE_RE = /\\~(?=[0-9a-fA-F]{6,})/g;
const CODE_OR_MATH_TYPES: Record<string, true> = { code: true, inlineCode: true, math: true, inlineMath: true };

export function hasMathSyntax(text: string): boolean {
  return text.includes('$') || text.includes('\\(') || text.includes('\\[');
}

const baseStreamdownPlugins: PluginConfig = {
  code: studioCodePlugin,
  cjk: createCjkPlugin({ singleTilde: false }),
  renderers: [
    {
      language: ['mermaid', 'Mermaid', 'MERMAID'],
      component: MermaidCodeBlock,
    },
  ],
};

export const STUDIO_CUSTOM_RENDERER_LANGUAGES: ReadonlySet<string> = new Set(
  (baseStreamdownPlugins.renderers ?? []).flatMap((renderer) =>
    (Array.isArray(renderer.language) ? renderer.language : [renderer.language]).map((lang) =>
      lang.toLowerCase(),
    ),
  ),
);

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

export const STUDIO_CONTROLS = {
  code: { copy: true, download: true },
  table: { copy: true, download: true, fullscreen: true },
} as const;
export const STUDIO_DISABLED_AUTOLINKS = ['mailto'];

interface MdastNode {
  type: string;
  position?: { start: { offset?: number }; end: { offset?: number } };
  value?: string;
  url?: string;
  alt?: string | null;
  title?: string | null;
  identifier?: string;
  label?: string;
  children?: MdastNode[];
  data?: { hName?: string; hProperties?: Record<string, string>; hChildren?: MdastNode[] };
}
type RefDef = { url: string; title: string | null };

const flattenMdastText = (n: MdastNode): string =>
  typeof n.value === 'string' ? n.value : Array.isArray(n.children) ? n.children.map(flattenMdastText).join('') : '';

function makeInertSpanNode(text: string): MdastNode {
  return {
    type: 'inertMarkdown',
    data: { hName: 'span', hProperties: { dataInert: 'true' } },
    children: [{ type: 'text', value: text }],
  };
}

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

// GFM splits @agent@site.example~uuid into text, an email link, and text.
// Rejoin literal autolinks before matching accounts, including quote headers.
// Explicit links and angle-bracket autolinks have extra source delimiters.
function restoreAccountText(nodes: MdastNode[]): void {
  for (let i = nodes.length - 1; i >= 0; i--) {
    const node = nodes[i]!;
    if (node.type !== 'link' || !node.url?.startsWith('mailto:')) continue;
    const label = flattenMdastText(node);
    const start = node.position?.start.offset;
    if (node.url !== 'mailto:' + label || start === undefined || node.position?.end.offset !== start + label.length) continue;
    const prev = nodes[i - 1], next = nodes[i + 1];
    const before = prev?.type === 'text' ? prev.value ?? '' : '';
    const after = next?.type === 'text' ? next.value ?? '' : '';
    const first = prev?.type === 'text' ? i - 1 : i;
    const last = next?.type === 'text' ? i + 1 : i;
    nodes.splice(first, last - first + 1, { type: 'text', value: before + label + after });
    i = first;
  }
}

function transformMdastChildren(
  nodes: MdastNode[],
  defs: Map<string, RefDef>,
  enableStructuredQuotes?: boolean,
): void {
  restoreAccountText(nodes);
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    if (!node) continue;
    if (node.type === 'definition') { nodes.splice(i--, 1); continue; }

    // Restore grant references split by GFM email detection or by the math
    // parser treating the dollars in two adjacent references as delimiters.
    const prev = nodes[i - 1];
    if (prev?.type === 'text' && prev.value?.endsWith('🔒') && node.type === 'inlineMath'
        && /^[A-Za-z_][A-Za-z0-9_]*@[A-Za-z0-9_.-]+\s+🔒$/.test(node.value ?? '')) {
      prev.value += `$${node.value}$`;
      nodes.splice(i--, 1);
      continue;
    }
    if (prev?.type === 'text' && prev.value?.endsWith('🔒$')) {
      const label = node.type === 'link' ? flattenMdastText(node) : '';
      if (node.type === 'text' || (node.url === `mailto:${label}` && /^[A-Za-z_][A-Za-z0-9_]*@[A-Za-z0-9_.-]+$/.test(label))) {
        prev.value += node.value ?? label;
        nodes.splice(i--, 1);
        continue;
      }
    }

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

    if (node.type === 'blockquote' && enableStructuredQuotes) {
      const header = node.children?.[0]?.children;
      if (header) restoreAccountText(header);
      extractQuoteHeader(node);
    }

    if (node.type === 'image' || node.type === 'imageReference' || node.type === 'link' || node.type === 'linkReference') {
      const isImg = node.type === 'image' || node.type === 'imageReference';
      const isRef = node.type === 'imageReference' || node.type === 'linkReference';
      const def = isRef && typeof node.identifier === 'string' ? defs.get(node.identifier.toLowerCase()) : undefined;
      const url = isRef ? (def?.url ?? '') : (node.url ?? '');
      const title = isRef ? (def?.title ?? null) : (node.title ?? null);

      if (isImg) {
        const resolved = url ? resolveMarkdownImageSrc(url) : null;
        nodes[i] = resolved
          ? { type: 'image', url: resolved.src, alt: typeof node.alt === 'string' ? stripAddressUuids(node.alt) : '', title: typeof title === 'string' ? stripAddressUuids(title) : null }
          : makeInertSpanNode(stripAddressUuids(isRef && !def ? `![${node.alt ?? ''}][${node.label ?? node.identifier ?? ''}]` : `![${node.alt ?? ''}](${url}${title ? ` "${title}"` : ''})`));
      } else {
        const trimmed = url.trim();
        if (trimmed.toLowerCase().startsWith('file:')) {
          const parsedWs = parseWorkspaceLink(trimmed, { trimTrailingSentencePeriod: false });
          if (parsedWs) {
            nodes[i] = {
              type: 'workspaceLink',
              data: { hName: 'span', hProperties: { dataWorkspacePath: parsedWs.relPath } },
              children: [{ type: 'text', value: parsedWs.relPath }],
            };
          } else {
            const label = flattenMdastText(node);
            nodes[i] = makeInertSpanNode(stripAddressUuids(label && label !== url ? `[${label}](${url})` : url));
          }
          continue;
        }

        const validated = trimmed && isSafeExternalLinkUrl(trimmed) ? trimmed : null;
        if (validated) {
          const linkChildren = Array.isArray(node.children) ? node.children : [];
          transformMdastChildren(linkChildren, defs, enableStructuredQuotes);
          stripUuidsInSubtree(linkChildren);
          nodes[i] = { type: 'link', url: validated, title: typeof title === 'string' ? stripAddressUuids(title) : null, children: linkChildren };
        } else {
          const label = flattenMdastText(node);
          const isRetiredUri = trimmed.startsWith('chobits-blob://') || trimmed.startsWith('chobits-file://');
          nodes[i] = makeInertSpanNode(stripAddressUuids(isRetiredUri ? `[${label}](${url})` : label || url));
        }
      }
      continue;
    }

    if (Array.isArray(node.children)) transformMdastChildren(node.children, defs, enableStructuredQuotes);
  }
}

function remarkChobitsSecurity(options?: { enableStructuredQuotes?: boolean }) {
  return (tree: MdastNode) => {
    if (!Array.isArray(tree.children)) return;
    const defs = new Map<string, RefDef>();
    collectDefinitions(tree.children, defs);
    transformMdastChildren(tree.children, defs, Boolean(options?.enableStructuredQuotes));
  };
}

const DEFAULT_REMARK_PLUGINS = Object.values(defaultRemarkPlugins);
export function buildChobitsRemarkPlugins(
  options?: { enableStructuredQuotes?: boolean },
): NonNullable<StreamdownProps['remarkPlugins']> {
  return [...DEFAULT_REMARK_PLUGINS, [remarkChobitsSecurity, { enableStructuredQuotes: Boolean(options?.enableStructuredQuotes) }]];
}

const defaultSanitize = defaultRehypePlugins.sanitize;
const [sanitizeFn, baseSchema] = Array.isArray(defaultSanitize)
  ? (defaultSanitize as [unknown, { attributes?: Record<string, unknown[]> }])
  : [defaultSanitize, {} as { attributes?: Record<string, unknown[]> }];

export const STUDIO_REHYPE_PLUGINS: NonNullable<StreamdownProps['rehypePlugins']> = [
  [sanitizeFn as never, {
    ...baseSchema,
    attributes: {
      ...baseSchema?.attributes,
      blockquote: [...(baseSchema?.attributes?.blockquote ?? []), 'dataQuoteAuthor', 'dataQuoteSeq'],
      span: [...(baseSchema?.attributes?.span ?? []), 'dataWorkspacePath', 'dataInert'],
    },
  }],
  ...(defaultRehypePlugins.undoubleClobberPrefix ? [defaultRehypePlugins.undoubleClobberPrefix] : []),
  ...(defaultRehypePlugins.harden ? [defaultRehypePlugins.harden] : []),
];
