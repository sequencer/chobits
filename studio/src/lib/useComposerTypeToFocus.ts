import { useEffect } from 'react';
import { flushSync } from 'react-dom';
import { useStudioDom } from '../api/studioDomContext';
import { hasVisibleModal } from './hasVisibleModal';
import type { ComposerCollapseBinding } from './useComposerCollapse';

function isTypingKey(event: KeyboardEvent): boolean {
  if (event.defaultPrevented || event.ctrlKey || event.altKey || event.metaKey || event.repeat) return false;
  const { key } = event;
  if (key === 'Dead' || key === 'Process' || event.keyCode === 229) return true;
  return key !== ' ' && Array.from(key).length === 1;
}

interface TypeToFocusOptions {
  enabled: boolean;
  restore: ComposerCollapseBinding['restore'];
}

export function useComposerTypeToFocus({ enabled, restore }: TypeToFocusOptions): void {
  const { scrollContainerRef } = useStudioDom();
  useEffect(() => {
    if (!enabled) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (!isTypingKey(event)) return;
      const target = event.target;
      if (target !== document.body && target !== scrollContainerRef.current) return;
      if (document.activeElement !== target || (target instanceof HTMLElement && target.isContentEditable)) return;
      if (document.getSelection()?.isCollapsed === false || hasVisibleModal()) return;

      // Remove inert and focus before the browser inserts the first character or starts IME.
      flushSync(() => restore({ focus: true }));
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [enabled, restore, scrollContainerRef]);
}
