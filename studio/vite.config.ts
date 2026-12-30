import { execFileSync } from 'node:child_process';
import { copyFileSync, existsSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import react from '@vitejs/plugin-react';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';

const gateway = process.env.CHOBITS_GATEWAY ?? 'http://127.0.0.1:8080';

const DEMO_SEO_META = [
  '    <meta name="description" content="Chobits Studio — One workspace for your CLI agents. Run Codex, Claude Code, Oh My Pi, and Antigravity inside branching threads, a unified code workbench, and human approval gates." />',
  '    <meta property="og:type" content="website" />',
  '    <meta property="og:title" content="Chobits Studio — One workspace for your CLI agents" />',
  '    <meta property="og:description" content="Self-hosted orchestration for CLI agents with branching threads, a unified code workbench, pooled accounts, and hash-bound approval gates." />',
  '    <meta name="twitter:card" content="summary_large_image" />',
  '    <meta name="twitter:title" content="Chobits Studio — One workspace for your CLI agents" />',
  '    <meta name="twitter:description" content="Run Codex, Claude Code, Oh My Pi, and Antigravity across your own machines with human approval boundaries." />',
].join('\n');

function studioDemoEntryPlugin(outDir: string): Plugin {
  let resolvedRoot = process.cwd();

  return {
    name: 'chobits-studio-demo-entry',
    configResolved(config) {
      resolvedRoot = config.root;
    },
    transformIndexHtml: {
      order: 'pre',
      handler(html) {
        return html
          .replace('</title>', `</title>\n${DEMO_SEO_META}`)
          .replace('src="/src/main.tsx"', 'src="/src/demo/main.tsx"');
      },
    },
    closeBundle() {
      // Cloudflare Pages natively serves index.html (HTTP 200) for all SPA routes
      // ONLY when no root 404.html or catch-all _redirects is present.
      // Emit 404.html + .nojekyll only when explicitly targeting GitHub Pages.
      if (process.env.VITE_GITHUB_PAGES !== '1') return;
      const targetDir = resolve(resolvedRoot, outDir);
      const indexHtml = resolve(targetDir, 'index.html');
      if (!existsSync(indexHtml)) return;
      copyFileSync(indexHtml, resolve(targetDir, '404.html'));
      writeFileSync(resolve(targetDir, '.nojekyll'), '', 'utf8');
    },
  };
}

/**
 * Splits minified CSS into top-level statements (rules, `@media`, `@supports`,
 * `@keyframes`, `@charset`, etc.) while respecting string literals and comments.
 */
function splitTopLevelCssStatements(css: string): string[] {
  const out: string[] = [];
  let start = 0;
  let depth = 0;
  let quote: string | null = null;
  for (let i = 0; i < css.length; i++) {
    const ch = css[i];
    if (quote) {
      if (ch === '\\') {
        i++;
      } else if (ch === quote) {
        quote = null;
      }
      continue;
    }
    if (ch === '/' && css[i + 1] === '*') {
      const end = css.indexOf('*/', i + 2);
      if (end === -1) break;
      i = end + 1;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
    } else if (ch === '{') {
      depth++;
    } else if (ch === '}') {
      depth = Math.max(0, depth - 1);
      if (depth === 0) {
        const stmt = css.slice(start, i + 1).trim();
        if (stmt) out.push(stmt);
        start = i + 1;
      }
    } else if (ch === ';' && depth === 0) {
      const stmt = css.slice(start, i + 1).trim();
      if (stmt) out.push(stmt);
      start = i + 1;
    }
  }
  const tail = css.slice(start).trim();
  if (tail) out.push(tail);
  return out;
}

/**
 * Strips exact duplicate CSS rules from lazy-loaded stylesheets when those
 * identical rules are already emitted in the always-loaded entry `index-*.css`
 * (e.g. Carbon's `.cds--popover`, `.cds--btn`, `.cds--layer-*` dependencies
 * re-emitted by standalone Sass entry partials).
 */
function dedupeCssAgainstBase(css: string, baseStatements: ReadonlySet<string>, scope = ''): string {
  const kept: string[] = [];
  for (const stmt of splitTopLevelCssStatements(css)) {
    if (baseStatements.has(`${scope}\0${stmt}`)) continue;
    if (/^@(?:media|supports|layer)\b/.test(stmt)) {
      const openIdx = stmt.indexOf('{');
      const closeIdx = stmt.lastIndexOf('}');
      if (openIdx !== -1 && closeIdx > openIdx) {
        const header = stmt.slice(0, openIdx + 1);
        const inner = stmt.slice(openIdx + 1, closeIdx);
        const nextScope = `${scope}\u0001${header}`;
        const filteredInner = dedupeCssAgainstBase(inner, baseStatements, nextScope);
        if (filteredInner) kept.push(`${header}${filteredInner}}`);
        continue;
      }
    }
    kept.push(stmt);
  }
  return kept.join('');
}

function splitCssSelectors(prelude: string): string[] {
  const out: string[] = [];
  let start = 0;
  let parenDepth = 0;
  let quote: string | null = null;
  for (let i = 0; i < prelude.length; i++) {
    const ch = prelude[i];
    if (quote) {
      if (ch === '\\') i++;
      else if (ch === quote) quote = null;
      continue;
    }
    if (ch === '"' || ch === "'") quote = ch;
    else if (ch === '(') parenDepth++;
    else if (ch === ')') parenDepth = Math.max(0, parenDepth - 1);
    else if (ch === ',' && parenDepth === 0) {
      const sel = prelude.slice(start, i).trim();
      if (sel) out.push(sel);
      start = i + 1;
    }
  }
  const tail = prelude.slice(start).trim();
  if (tail) out.push(tail);
  return out;
}

const LAZY_POPOVER_SELECTOR_RE = /\.cds--(?:popover|tooltip|toggletip|definition-tooltip|definition-term)\b/;
const KEEP_ENTRY_SELECTOR_RE = /\.cds--(?:header|btn)\b/;

/**
 * Strips transitive `.cds--popover` / `.cds--tooltip` rules pulled into
 * `index-*.css` by `@carbon/styles/scss/components/button` (`@use '../tooltip'`)
 * so lazy-loaded popover/tooltip/overflow-menu partials own them instead.
 */
function stripLazyPopoverCssFromEntry(css: string): string {
  const kept: string[] = [];
  for (const stmt of splitTopLevelCssStatements(css)) {
    if (/^@(?:media|supports|layer)\b/.test(stmt)) {
      const openIdx = stmt.indexOf('{');
      const closeIdx = stmt.lastIndexOf('}');
      if (openIdx !== -1 && closeIdx > openIdx) {
        const header = stmt.slice(0, openIdx + 1);
        const inner = stmt.slice(openIdx + 1, closeIdx);
        const filteredInner = stripLazyPopoverCssFromEntry(inner);
        if (filteredInner) kept.push(`${header}${filteredInner}}`);
        continue;
      }
    }
    if (stmt.startsWith('@')) {
      kept.push(stmt);
      continue;
    }
    const openIdx = stmt.indexOf('{');
    if (openIdx === -1) {
      kept.push(stmt);
      continue;
    }
    const prelude = stmt.slice(0, openIdx).trim();
    const selectors = splitCssSelectors(prelude);
    if (
      selectors.length > 0 &&
      selectors.every((sel) => LAZY_POPOVER_SELECTOR_RE.test(sel) && !KEEP_ENTRY_SELECTOR_RE.test(sel))
    ) {
      continue;
    }
    kept.push(stmt);
  }
  return kept.join('');
}

function dedupeEntryCssPlugin(): Plugin {
  return {
    name: 'chobits-dedupe-entry-css',
    enforce: 'post',
    generateBundle(_options, bundle) {
      let entryCssFile: string | null = null;
      for (const [fileName, item] of Object.entries(bundle)) {
        if (item.type === 'asset' && /^assets\/index-[^/]+\.css$/.test(fileName)) {
          entryCssFile = fileName;
          break;
        }
      }
      if (!entryCssFile) return;
      const entryAsset = bundle[entryCssFile];
      if (!entryAsset || entryAsset.type !== 'asset' || typeof entryAsset.source !== 'string') return;

      entryAsset.source = stripLazyPopoverCssFromEntry(entryAsset.source);

      const baseStatements = new Set<string>();
      const collectBase = (css: string, scope = '') => {
        for (const stmt of splitTopLevelCssStatements(css)) {
          baseStatements.add(`${scope}\0${stmt}`);
          if (/^@(?:media|supports|layer)\b/.test(stmt)) {
            const openIdx = stmt.indexOf('{');
            const closeIdx = stmt.lastIndexOf('}');
            if (openIdx !== -1 && closeIdx > openIdx) {
              const header = stmt.slice(0, openIdx + 1);
              collectBase(stmt.slice(openIdx + 1, closeIdx), `${scope}\u0001${header}`);
            }
          }
        }
      };
      collectBase(entryAsset.source);

      for (const [fileName, item] of Object.entries(bundle)) {
        if (
          fileName === entryCssFile ||
          item.type !== 'asset' ||
          !fileName.endsWith('.css') ||
          typeof item.source !== 'string'
        ) {
          continue;
        }
        const deduped = dedupeCssAgainstBase(item.source, baseStatements);
        if (deduped.length < item.source.length) {
          item.source = deduped;
        }
      }
    },
  };
}

export default defineConfig(({ mode }) => {
  const isDemo = mode === 'demo';
  const base = process.env.VITE_BASE_URL || '/';
  const outDir = isDemo ? 'dist-demo' : 'dist';

  return {
    base,
    // The Nix build passes the prepared directory. Local demo commands use the same derivation.
    publicDir: isDemo ? process.env.CHOBITS_DEMO_PUBLIC_DIR || execFileSync('nix', [
      'build', '--no-link', '--print-out-paths', '.#chobits-studio-demo-assets',
    ], { cwd: resolve(process.cwd(), '..'), encoding: 'utf8', stdio: ['ignore', 'pipe', 'inherit'] }).trim() : undefined,
    plugins: isDemo
      ? [studioDemoEntryPlugin(outDir), react(), dedupeEntryCssPlugin()]
      : [react(), dedupeEntryCssPlugin()],
    build: {
      outDir,
      sourcemap: false,
      rolldownOptions: {
        output: {
          codeSplitting: {
            groups: [
              {
                name: 'react-vendor',
                test: /[\\/]node_modules[\\/](react|react-dom|scheduler)[\\/]/,
                priority: 40,
              },
              {
                name: 'carbon-shared',
                test: /[\\/]node_modules[\\/]@carbon[\\/](?:react[\\/]es[\\/](?:components[\\/](?:UIShell|Button|Grid|Theme|Layer|Tile|IconIndicator|Search|Form|Stack|Notification|Link|InlineNotification)|internal|prop-types)|motion|icons-react)[\\/]/,
                minShareCount: 2,
                priority: 30,
              },
              {
                name: 'studio-core',
                test: /[\\/]src[\\/](?:api[\\/](?:devtools|devtoolsRecorder|studioContext|wakePlan)|components[\\/](?:FastCarbon|Avatar|IdentityBadge)|i18n[\\/](?:common|index)|lib[\\/](?:identityPrettifier|inlineMention|localTime|panelSizing|secretLeaseTokens|studioRouter|superformulaAvatarCore|threadStream|webCliLoginHelpers)|types[\\/]models)\.[jt]sx?$/,
                minShareCount: 2,
                priority: 20,
              },
            ],
          },

        },
      },
    },
    css: {
      preprocessorOptions: {
        scss: {
          quietDeps: true,
        },
      },
    },
    server: {
      watch: { awaitWriteFinish: { stabilityThreshold: 100, pollInterval: 20 } },
      proxy: isDemo
        ? undefined
        : {
            '/studio-banner.json': { target: gateway },
            '/api': { target: gateway, ws: true },
          },
    },
    test: {
      include: ['src/**/*.test.{ts,tsx}'],
      environment: 'node',
      setupFiles: ['./src/__tests__/browserDefaults.ts'],
      clearMocks: true,
      restoreMocks: true,
    },
  };
});
