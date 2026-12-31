import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  INITIAL_EXECUTION_HOLDS,
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import type { Thread, ThreadPostItem } from '../../types/models';
import { PostEditForm } from './PostEditForm';
import { PostEditHistoryModal } from './PostEditHistoryModal';
import { ThreadTimeline } from './ThreadTimeline';

const TEST_BOOTSTRAP = {
  viewer: 'alice@laptop',
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
  executionHolds: INITIAL_EXECUTION_HOLDS,
};

describe('Post editing UI', () => {
  it('shows Edit button only on viewer-authored posts and renders (edited) badge on edited posts', () => {
    const base = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const editedThread: Thread = {
      ...base,
      items: base.items.map((item) =>
        item.type === 'post' && item.seq === 1
          ? {
              ...item,
              editSeq: 1,
              editedAt: '2026-12-30T12:15:00Z',
              originalBody: 'Original text before edit',
              edits: [
                {
                  editSeq: 1,
                  revision: 9,
                  editor: item.author,
                  body: item.body,
                  mentions: item.mentions,
                  attachments: item.attachments,
                  createdAt: '2026-12-30T12:15:00Z',
                },
              ],
            }
          : item,
      ),
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ ...TEST_BOOTSTRAP, threads: [editedThread] }}>
          <ThreadTimeline thread={editedThread} />
        </StudioProvider>
      </I18nProvider>,
    );

    // Post #1 is authored by alice@laptop (viewer) -> shows Edit button and (edited) badge
    expect(html).toContain('data-testid="edit-post-btn-1"');
    expect(html).toContain('data-testid="post-edited-badge-1"');
    // Post #2 is authored by another participant -> must NOT show Edit button
    expect(html).not.toContain('data-testid="edit-post-btn-2"');
  });

  it('renders PostEditForm with textarea, silent checkbox, attach button, and save/cancel actions', () => {
    const thread = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
    const post = thread.items.find((i): i is ThreadPostItem => i.type === 'post' && i.seq === 1)!;

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <PostEditForm thread={thread} post={{ ...post, silent: true }} onClose={() => {}} />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('data-testid="post-edit-form-1"');
    expect(html).toContain('data-testid="post-edit-textarea-1"');
    expect(html).toContain('data-testid="post-edit-save-1"');
    expect(html).toContain('data-testid="post-edit-cancel-1"');
    expect(html).toMatch(/<input(?=[^>]*post-edit-silent-1)(?=[^>]*checked)[^>]*>/);
  });

  it('renders PostEditHistoryModal with append-only versions in reverse chronological order', () => {
    const post: ThreadPostItem = {
      type: 'post',
      id: 'post-7',
      seq: 7,
      author: 'alice@laptop',
      createdAt: '2026-12-30T12:00:00Z',
      inReplyTo: null,
      body: 'Second edited version',
      mentions: [],
      attachments: [],
      triggeredRuns: [],
      editSeq: 2,
      editedAt: '2026-12-30T12:10:00Z',
      originalBody: 'Original version body',
      edits: [
        {
          editSeq: 1,
          revision: 10,
          editor: 'alice@laptop',
          body: 'First edited version',
          mentions: [],
          attachments: [],
          silent: true,
          createdAt: '2026-12-30T12:05:00Z',
        },
        {
          editSeq: 2,
          revision: 11,
          editor: 'alice@laptop',
          body: 'Second edited version',
          mentions: [],
          attachments: [],
          silent: false,
          createdAt: '2026-12-30T12:10:00Z',
        },
      ],
    };

    const html = renderToStaticMarkup(
      <I18nProvider>
        <StudioProvider initialBootstrap={TEST_BOOTSTRAP}>
          <PostEditHistoryModal
            threadId="th-42"
            post={post}
            localSite="laptop"
            onClose={() => {}}
            onOpenFile={() => {}}
            onError={() => {}}
          />
        </StudioProvider>
      </I18nProvider>,
    );

    expect(html).toContain('data-testid="post-edit-history-7"');
    expect(html).toContain('Second edited version');
    expect(html).toContain('First edited version');
    expect(html).toContain('Original version body');
    // Newest version appears before original
    expect(html.indexOf('Second edited version')).toBeLessThan(html.indexOf('Original version body'));
  });
});
