import tailwindcss from '@tailwindcss/vite';
import react from '@vitejs/plugin-react';
import { defineConfig } from 'vitest/config';

const gateway = process.env.MISAKAS_GATEWAY ?? 'http://127.0.0.1:8787';

export default defineConfig({
  base: '/',
  plugins: [react(), tailwindcss()],
  server: {
    watch: { awaitWriteFinish: { stabilityThreshold: 100, pollInterval: 20 } },
    proxy: {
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
});
