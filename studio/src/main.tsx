import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.scss';
import App from './App';

// A redeploy removes the lazy chunks an already open tab still refers to: load the new build.
// At most once per 10 s, so a chunk that stays unavailable cannot cause a reload loop.
window.addEventListener('vite:preloadError', () => {
  const key = 'chobits.chunkReloadAt';
  if (Date.now() - Number(sessionStorage.getItem(key) ?? 0) < 10_000) return;
  sessionStorage.setItem(key, String(Date.now()));
  window.location.reload();
});

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
