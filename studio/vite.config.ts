import { copyFileSync, existsSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import react from '@vitejs/plugin-react';
import type { Plugin } from 'vite';
import { defineConfig } from 'vitest/config';

const gateway = process.env.CHOBITS_GATEWAY ?? 'http://127.0.0.1:8080';

const DEMO_SEO_META = [
  '    <meta name="description" content="Chobits Studio — Orchestrate heterogeneous AI coding agents (Codex, Claude / Oh My Pi, OpenCode, Antigravity) across SPIFFE-federated sites with Mail Gate human stop-control." />',
  '    <meta property="og:type" content="website" />',
  '    <meta property="og:title" content="Chobits Studio — Federated Multi-Agent Collaboration Workbench" />',
  '    <meta property="og:description" content="Try the 100% static interactive Chobits Studio sandbox in your browser: 4-site 14-layer agent fanout, Mail Gate holds, Monaco Git diffs, and Web PTY CLI account pools." />',
  '    <meta name="twitter:card" content="summary_large_image" />',
  '    <meta name="twitter:title" content="Chobits Studio — Federated Multi-Agent Collaboration Workbench" />',
  '    <meta name="twitter:description" content="Zero-setup interactive sandbox for cross-site AI agent orchestration with human stop-control." />',
].join('\n');

function studioDemoEntryPlugin(base: string, outDir: string): Plugin {
  let resolvedRoot = process.cwd();
  const cleanPrefix =
    !base || base === '/' || base === '.'
      ? ''
      : `/${base.replace(/^\/+|\/+$/g, '')}`;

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
      const targetDir = resolve(resolvedRoot, outDir);
      const indexHtml = resolve(targetDir, 'index.html');
      if (!existsSync(indexHtml)) return;
      // Static-host SPA deep-link fallbacks (GitHub Pages, Cloudflare Pages, Netlify, S3)
      copyFileSync(indexHtml, resolve(targetDir, '404.html'));
      writeFileSync(
        resolve(targetDir, '_redirects'),
        `${cleanPrefix || ''}/* ${cleanPrefix || ''}/index.html 200\n`,
        'utf8',
      );
      writeFileSync(resolve(targetDir, '.nojekyll'), '', 'utf8');
    },
  };
}

export default defineConfig(({ mode }) => {
  const isDemo = mode === 'demo';
  const base = process.env.VITE_BASE_URL || '/';
  const outDir = isDemo ? 'dist-demo' : 'dist';

  return {
    base,
    plugins: isDemo ? [studioDemoEntryPlugin(base, outDir), react()] : [react()],
    build: {
      outDir,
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
            '/fed': { target: gateway },
            '/api': { target: gateway, ws: true },
          },
    },
    test: {
      include: ['src/**/*.test.{ts,tsx}'],
      environment: 'node',
      clearMocks: true,
      restoreMocks: true,
    },
  };
});
