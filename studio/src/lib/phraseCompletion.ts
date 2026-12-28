import { useSyncExternalStore } from 'react';
import { extractWordCompletionQuery } from './wordCompletion';

function preferenceKey(viewer: string) { return `chobits:deepseek-off:${viewer}`; }
const changed = 'chobits:deepseek-preference';

function subscribe(notify: () => void) {
  window.addEventListener(changed, notify);
  window.addEventListener('storage', notify);
  return () => {
    window.removeEventListener(changed, notify);
    window.removeEventListener('storage', notify);
  };
}

export function usePhrasePreference(viewer: string) {
  return useSyncExternalStore(subscribe, () => {
    try { return localStorage.getItem(preferenceKey(viewer)) !== '1'; }
    catch { return false; }
  }, () => false);
}

export function setPhrasePreference(viewer: string, enabled: boolean) {
  if (enabled) localStorage.removeItem(preferenceKey(viewer));
  else localStorage.setItem(preferenceKey(viewer), '1');
  window.dispatchEvent(new Event(changed));
}

// Only the current prose line can leave this site. Check the entire line before
// truncating so an excluded token cannot be split across the context limit.
export function phrasePrompt(text: string, cursor: number): string | null {
  if (cursor !== text.length || text.length > 20_000) return null;
  const line = text.slice(text.lastIndexOf('\n') + 1);
  if (line.length > 1000 || /[@/\\`<>{}$=]|🔒|sk-/iu.test(line)) return null;
  const trimmed = text.trimEnd();
  if (Array.from(line.trim()).length < 3 || !extractWordCompletionQuery(trimmed, trimmed.length)) return null;
  return Array.from(line).slice(-512).join('');
}
