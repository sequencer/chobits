import type { MouseEvent } from 'react';
import { buildStudioUrl } from '../../lib/studioRouter';
import type { Thread } from '../../types/models';

// Leave modified clicks to the browser so source links work in a new tab.
export function navigate(event: MouseEvent, open: () => void) {
  if (event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
  event.preventDefault();
  open();
}

export function projectThreadUrl(thread: Thread, seq?: number) {
  return buildStudioUrl({
    centerView: 'thread', threadId: thread.id, projectId: thread.projectId, wikiSlug: null,
    rightPanelOpen: true, rightPanelMode: 'info', fileBrowserOpen: false, scrollPostSeq: seq,
  });
}

export function projectWikiUrl(projectId: string, wikiSlug: string | null = null) {
  return buildStudioUrl({
    centerView: 'project-wiki', projectId, wikiSlug, threadId: null,
    rightPanelOpen: true, rightPanelMode: 'info', fileBrowserOpen: false,
  });
}
