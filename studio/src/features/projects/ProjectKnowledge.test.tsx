// @vitest-environment happy-dom
import { act, type ReactNode } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS, INITIAL_WIKI_BY_PROJECT } from '../../__tests__/fixtures';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import type { Attachment, Thread, ThreadPostItem } from '../../types/models';
import { ProjectArtifacts, ProjectBriefing, ProjectResources } from './ProjectKnowledge';
import { briefing, hasNewerPosts, recentArtifacts } from './projectKnowledgeData';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const projectId = 'proj-axi';
const file: Attachment = {
  name: 'review.patch', uri: '/api/v1/blobs/' + 'a'.repeat(64),
  sha256: 'a'.repeat(64),
  path: 'review.patch', size: '42 B', kind: 'diff', isText: true,
};
const post: ThreadPostItem = {
  type: 'post', seq: 4, id: 'p4', author: 'alice@laptop', body: 'Use option A',
  inReplyTo: null, attachments: [file], createdAt: '12:34:56', mentions: [], triggeredRuns: [], fusedSourceSeqs: [2, 3],
};
const thread: Thread = {
  ...INITIAL_THREADS[0]!, items: [post], summary: '**Update**', summaryPostSeq: 3, detailLoaded: false,
};
const props = { threads: [thread], projectId };
const container = document.createElement('div');
let root: ReturnType<typeof createRoot>;

async function render(view: ReactNode, viewer = thread.starter) {
  document.body.appendChild(container);
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{
        viewer, projects: INITIAL_PROJECTS, identities: INITIAL_IDENTITIES, threads: [thread], wikiByProject: INITIAL_WIKI_BY_PROJECT,
      }}>
        {view}
      </StudioProvider>
    </I18nProvider>,
  ));
}

afterEach(async () => {
  if (container.isConnected) await act(async () => root.unmount());
  container.remove();
  localStorage.clear();
});

it('reports coverage of open, visible sources and excludes drafts, superseded agreements and ordinary posts', async () => {
  const ordinary = { ...post, body: 'Unapproved', fusedSourceSeqs: [] };
  const other: Thread = {
    ...thread, id: 'other', summary: '', items: [ordinary, { ...post, body: 'Old decision', seq: 3, fusedIntoSeq: 4 }],
    fuseDrafts: [{ id: 'd', threadId: 'other', sourceSeqs: [2, 3], status: 'reviewing', round: 1, draftMarkdown: 'A draft',
      comments: [], createdBy: thread.starter, createdAt: '', updatedAt: '' }],
  };
  const threads: Thread[] = [thread, other, { ...thread, status: 'closed' }, { ...thread, projectId: null }, { ...thread, syncStatus: 'revoked' }];
  expect(briefing({ threads, projectId })).toMatchObject({ coverage: 1, total: 2 });
  expect(hasNewerPosts({ ...thread, currentSeq: 4, items: [] })).toBe(true);
  expect(hasNewerPosts({ ...thread, summaryPostSeq: 4 })).toBe(false);
  await render(<ProjectBriefing projectId={projectId} threads={threads} />);
  expect(container.textContent).toContain('Use option A');
  expect(container.textContent).toContain('截至第 3 帖');
  expect(container.textContent).toContain('有更新的帖子');
  expect(container.textContent).not.toMatch(/Unapproved|Old decision|A draft/);
  expect(container.querySelector('a[href="/threads/th-42#post-4"]')).toBeTruthy();
});

it('hides an empty briefing and keeps both kinds of evidence in the compact preview', async () => {
  await render(<ProjectBriefing projectId={projectId} threads={[{ ...thread, summary: '', items: [] }]} />);
  expect(container.querySelector('h2')).toBeNull();
  const threads = [thread, { ...thread, id: 'second', items: [], summaryUpdatedAt: '17:00:00' }];
  const { entries } = briefing({ projectId, threads });
  expect(entries.map(({ post }) => post?.seq)).toEqual([undefined, 4, undefined]);
});

it('retains distinct files from folded posts, links to the agreement, and searches the list', async () => {
  const source: ThreadPostItem = {
    ...post, seq: 2, id: 'p2', fusedIntoSeq: 4, fusedSourceSeqs: [], createdAt: '11:00:00',
    attachments: [file, { ...file, name: 'changes.txt', sha256: undefined, uri: 'https://example.com/' }],
  };
  const threads = [{ ...thread, items: [source, post] }];
  expect(recentArtifacts({ threads, projectId }).map(({ file }) => file.name)).toEqual(['review.patch', 'changes.txt']);
  await render(<ProjectArtifacts threads={threads} projectId={projectId} />);
  expect(container.querySelector('a[download]')?.getAttribute('href')).toBe('/api/v1/blobs/' + 'a'.repeat(64));
  expect(container.querySelector('a[href^="https"]')).toBeNull();
  const input = container.querySelector('input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!.call(input, 'CHANGES');
    input.dispatchEvent(new Event('input', { bubbles: true }));
  });
  expect(container.textContent).toContain('changes.txt');
  expect(container.textContent).not.toContain('review.patch');
  expect(container.querySelector('a')?.getAttribute('href')).toBe('/threads/th-42#post-4');
  expect(container.textContent).toContain('查看第 2 帖');
});

it('persists wiki pins only for the local viewer and checks project access independently', async () => {
  const resources = <ProjectResources {...props} threads={[]} />;
  await render(resources);
  const pageLinks = () => container.querySelectorAll('li a');
  expect(pageLinks().length).toBeGreaterThan(1);
  const target = pageLinks()[1]!.getAttribute('href');
  expect(target).toMatch(/^\/projects\/proj-axi\/wiki\/[^/]+$/);
  await act(async () => container.querySelectorAll('li button')[1]!.dispatchEvent(new MouseEvent('click', { bubbles: true })));
  await act(async () => root.unmount());
  await render(resources);
  expect(pageLinks()).toHaveLength(1);
  expect(pageLinks()[0]?.getAttribute('href')).toEqual(target);
  await act(async () => root.unmount());
  await render(resources, 'carol@idc');
  expect(pageLinks().length).toBeGreaterThan(1);
  await act(async () => root.unmount());
  await render(resources, 'dave@eu-gpu');
  expect(pageLinks()).toHaveLength(0);
});
