import { Fragment, useEffect, useState } from 'react';
import type { ThemedToken } from 'shiki/core';
import { useStudio } from '../api/studioContext';
import { loadGrammar } from '../features/editor/highlighter';

export interface ShikiCodeBlockProps {
  code: string;
  language?: string;
}

/**
 * Syntax-highlighted code block using Shiki tokens and the active Studio light/dark theme.
 */
export function ShikiCodeBlock({ code, language }: ShikiCodeBlockProps) {
  const { theme } = useStudio();
  const shikiTheme = theme === 'dark' ? 'github-dark' : 'github-light-default';
  const [lines, setLines] = useState<ThemedToken[][] | null>(null);

  useEffect(() => {
    const lang = language?.trim();
    if (!lang) {
      setLines(null);
      return;
    }

    let cancelled = false;
    void loadGrammar(lang)
      .then((loaded) => {
        if (cancelled) return;
        if (!loaded) {
          setLines(null);
          return;
        }
        const tokenized = loaded.engine.codeToTokens(code, {
          lang: loaded.id,
          theme: shikiTheme,
        });
        if (!cancelled) {
          setLines(tokenized.tokens);
        }
      })
      .catch(() => {
        if (!cancelled) {
          setLines(null);
        }
      });

    return () => {
      cancelled = true;
    };
  }, [code, language, shikiTheme]);

  return (
    <pre className="shiki-code-block" data-lang={language || undefined}>
      <code>
        {lines
          ? lines.map((line, lineIdx) => (
              <Fragment key={lineIdx}>
                {lineIdx > 0 && '\n'}
                {line.map((tok, tokIdx) => {
                  const styleBits = tok.fontStyle ?? 0;
                  return (
                    <span
                      key={tokIdx}
                      style={{
                        color: tok.color,
                        fontStyle: styleBits & 1 ? 'italic' : undefined,
                        fontWeight: styleBits & 2 ? 600 : undefined,
                        textDecoration: styleBits & 4 ? 'underline' : undefined,
                      }}
                    >
                      {tok.content}
                    </span>
                  );
                })}
              </Fragment>
            ))
          : code}
      </code>
    </pre>
  );
}
