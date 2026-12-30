import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.scss';
import App from './App';
import { reloadStudio } from './lib/reloadStudio';

// A redeploy removes lazy chunks an already-open tab still references: load the new build.
// Throttled to once per 10 s so a chunk that stays unavailable cannot cause a reload loop.
window.addEventListener('vite:preloadError', () => {
  const key = 'chobits.chunkReloadAt';
  if (Date.now() - Number(sessionStorage.getItem(key) ?? 0) < 10_000) return;
  sessionStorage.setItem(key, String(Date.now()));
  reloadStudio();
});

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
