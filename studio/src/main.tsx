import './lib/carbonSetup';
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import './styles.scss';
import '@carbon/charts-react/styles.css';
import 'katex/dist/katex.min.css';
import 'streamdown/styles.css';
import App from './App';

createRoot(document.getElementById('root')!).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
