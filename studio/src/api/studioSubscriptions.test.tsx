// @vitest-environment happy-dom
import { act, StrictMode, useEffect } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../__tests__/fixtures';
import { type StudioApi, useStudioActions, useStudioChannelSelector, useStudioSelector } from './studioContext';
import { StudioProvider } from './studioStore';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

it('preserves per-thread drafts across navigation and isolates typing from workspace selectors', async () => {
  const first = INITIAL_THREADS[0]!;
  const second = INITIAL_THREADS[1]!;
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  const readThread = vi.fn((state: { activeThreadId: string }) => state.activeThreadId);
  function CurrentThread() {
    return <output>{useStudioSelector(readThread)}</output>;
  }
  function Inputs() {
    const actions = useStudioActions();
    const draft = useStudioChannelSelector('draft', (s) => s.composerDraftByThread[s.activeThreadId]);
    const search = useStudioChannelSelector('search', (s) => s.sidebarSearch);
    return (
      <>
        <button onClick={() => actions.openThread(first.id)}>First</button>
        <button onClick={() => actions.openThread(second.id)}>Second</button>
        <button onClick={() => {
          actions.setComposerDraft(first.id, 'draft');
          actions.setSidebarSearch('search');
        }}>Type</button>
        <span>{draft ?? 'empty'} / {search}</span>
      </>
    );
  }
  const click = async (index: number) => {
    await act(async () => container.querySelectorAll('button')[index]!.click());
  };
  try {
    await act(async () => {
      root.render(
        <StrictMode>
          <StudioProvider initialBootstrap={{
            viewer: first.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [first, second],
          }}>
            <CurrentThread />
            <Inputs />
          </StudioProvider>
        </StrictMode>,
      );
    });
    await click(0);
    readThread.mockClear();
    await click(2);
    expect(container.querySelector('span')?.textContent).toBe('draft / search');
    expect(readThread).not.toHaveBeenCalled();
    await click(1);
    expect(container.querySelector('output')?.textContent).toBe(second.id);
    expect(container.querySelector('span')?.textContent).toBe('empty / search');
    await click(0);
    expect(container.querySelector('span')?.textContent).toBe('draft / search');
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it('keeps actions stable while retained editor callbacks read the latest panel state', async () => {
  const thread = INITIAL_THREADS[0]!;
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  const observed = new Set<StudioApi>();
  function Editor() {
    const actions = useStudioActions();
    const current = useStudioSelector((state) => state.activeThreadId);
    const file = useStudioSelector((state) => state.activeFileByThread[current]);
    const open = useStudioSelector((state) => state.rightPanelOpen);
    useEffect(() => { observed.add(actions); }, [actions]);
    return <output>{open ? file ?? 'empty' : 'closed'}</output>;
  }
  try {
    await act(async () => {
      root.render(
        <StrictMode>
          <StudioProvider initialBootstrap={{
            viewer: thread.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread],
          }}>
            <Editor />
          </StudioProvider>
        </StrictMode>,
      );
    });
    const actions = [...observed][0]!;
    await act(async () => actions.openAttachmentInEditor(thread.id, 'notes.md'));
    expect(container.textContent).toBe('notes.md');
    await act(async () => actions.toggleRightPanelMode('editor', thread.id));
    expect(container.textContent).toBe('closed');
    await act(async () => actions.toggleRightPanelMode('editor', thread.id));
    expect(container.textContent).toBe('notes.md');
    await act(async () => actions.closeEditorTab(thread.id, 'notes.md'));
    expect(container.textContent).toBe('empty');
    expect(observed.size).toBe(1);
  } finally {
    await act(async () => root.unmount());
    container.remove();
  }
});

it('keeps previews and right panel choices local to each thread across projects', async () => {
  const first = INITIAL_THREADS[0]!;
  const second = INITIAL_THREADS[1]!;
  expect(first.projectId).not.toBe(second.projectId);
  const originalUrl = window.location.href;
  window.history.replaceState(null, '', '/threads/' + first.id);
  const container = document.body.appendChild(document.createElement('div'));
  const root = createRoot(container);
  let actions: StudioApi;
  function Panel() {
    actions = useStudioActions();
    const value = useStudioSelector((s) => [
      s.activeThreadId, s.rightPanelOpen ? s.rightPanelMode : 'closed',
      s.fileBrowserOpen,
    ].join('/'));
    return <output>{value}</output>;
  }
  try {
    await act(async () => root.render(
      <StudioProvider initialBootstrap={{
        viewer: first.starter, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [first, second],
      }}>
        <Panel />
      </StudioProvider>,
    ));
    await act(async () => actions.openThread(first.id));
    await act(async () => actions.toggleRightPanelMode('preview', first.id));
    await act(async () => actions.openThread(second.id));
    expect(container.textContent).toBe(second.id + '/info/false');
    await act(async () => actions.toggleRightPanelMode('editor', second.id));
    await act(async () => actions.toggleRightPanelMode('editor', second.id));
    await act(async () => actions.openThread(first.id));
    expect(container.textContent).toBe(first.id + '/preview/false');
    await act(async () => actions.toggleRightPanelMode('preview', first.id));
    expect(container.textContent).toBe(first.id + '/closed/false');
    await act(async () => actions.openThread(second.id));
    expect(container.textContent).toBe(second.id + '/closed/true');
  } finally {
    await act(async () => root.unmount());
    window.history.replaceState(null, '', originalUrl);
    container.remove();
  }
});
