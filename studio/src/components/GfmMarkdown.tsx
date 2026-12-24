import { memo, useContext, useMemo, useRef } from 'react';
import { Streamdown } from 'streamdown/core';
import { StudioStoreContext, useOptionalStudioSelector } from '../api/studioContext';
import {
  MarkdownRenderContext,
  SHARED_MARKDOWN_COMPONENTS,
  type MarkdownRenderContextValue,
} from '../lib/markdownLite';
import {
  STUDIO_CONTROLS,
  STUDIO_DISABLED_AUTOLINKS,
  STUDIO_REHYPE_PLUGINS,
  buildChobitsRemarkPlugins,
  ensureKatexStyles,
  studioStreamdownPlugins,
} from '../lib/streamdownPlugins';
import { extractWikiToc } from '../lib/wikiToc';
import type { Identity } from '../types/models';

export interface GfmMarkdownProps {
  text: string;
  mode?: 'static' | 'streaming';
}

const EMPTY_IDENTITIES: readonly Identity[] = [];
const WIKI_REMARK_PLUGINS = buildChobitsRemarkPlugins();

/**
 * Full GitHub Flavored Markdown renderer powered by Streamdown with Shiki code highlighting,
 * KaTeX math, CJK support, and heading anchor IDs for Wiki TOC navigation.
 */
export const GfmMarkdown = memo(function GfmMarkdown({ text, mode = 'static' }: GfmMarkdownProps) {
  const hasStudio = Boolean(useContext(StudioStoreContext));
  const identities = useOptionalStudioSelector((s) => s.identities, EMPTY_IDENTITIES);
  const callbacksRef = useRef({});

  ensureKatexStyles(text);

  const tocByLine = useMemo<ReadonlyMap<number, string>>(
    () => new Map(extractWikiToc(text).map((item) => [item.line, item.id])),
    [text],
  );

  const ctxValue = useMemo<MarkdownRenderContextValue>(
    () => ({
      identities,
      hasStudio,
      hasOpenChain: false,
      callbacksRef,
      wikiMode: mode,
      tocByLine,
      wrapImagesInLinks: false,
      fullEnrich: false,
    }),
    [identities, hasStudio, mode, tocByLine],
  );

  return (
    <MarkdownRenderContext.Provider value={ctxValue}>
      <div className="chobits-streamdown-root">
        <Streamdown
          mode={mode}
          parseIncompleteMarkdown={mode === 'streaming'}
          plugins={studioStreamdownPlugins}
          remarkPlugins={WIKI_REMARK_PLUGINS}
          rehypePlugins={STUDIO_REHYPE_PLUGINS}
          disableAutolinkProtocols={STUDIO_DISABLED_AUTOLINKS}
          components={SHARED_MARKDOWN_COMPONENTS}
          lineNumbers={true}
          codeBlockMaxHeight={480}
          tableMaxHeight={420}
          controls={STUDIO_CONTROLS}
        >
          {text}
        </Streamdown>
      </div>
    </MarkdownRenderContext.Provider>
  );
});
