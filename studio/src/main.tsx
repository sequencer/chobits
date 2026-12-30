import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.scss';
import { initStudioMediaStreaming } from './api/mediaStreaming';
import App from './App';

initStudioMediaStreaming();

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
