// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useState } from 'react';
import { createRoot, type Root } from 'react-dom/client';
import { afterEach, describe, expect, it } from 'vitest';
import {
  INITIAL_IDENTITIES,
  INITIAL_EXECUTION_HOLDS,
  INITIAL_PROJECTS,
} from '../../__tests__/fixtures';
import { useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import type { Thread } from '../../types/models';
import { FuseReviewModal } from './FuseReviewModal';
import { ThreadTimeline } from './ThreadTimeline';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

function makeFuseThread(): Thread {
  return {
    id: 'th-fuse-ui',
    iid: 99,
    projectId: null,
    hostSite: 'laptop',
    title: 'Thread Fuse Test',
    status: 'open',
    starter: 'alice@laptop',
    createdAt: '2026-12-25T10:00:00Z',
    updatedAt: '2026-12-25T10:05:00Z',
    summaryAgent: null,
    summary: '',
    summaryUpdatedAt: null,
    participants: [
      { address: 'alice@laptop', subscribed: true },
      { address: 'coder@laptop', subscribed: true, triggerPolicy: 'mention' },
    ],
    items: [
      {
        type: 'post',
        id: 'p1',
        seq: 1,
        author: 'alice@laptop',
        createdAt: '2026-12-25T10:00:00Z',
        inReplyTo: null,
        body: 'Root discussion prompt',
        mentions: [],
        attachments: [],
        triggeredRuns: [],
      },
      {
        type: 'post',
        id: 'p2',
        seq: 2,
        author: 'coder@laptop',
        createdAt: '2026-12-25T10:01:00Z',
        inReplyTo: 1,
        body: 'First reply in chain',
        mentions: [],
        attachments: [],
        triggeredRuns: [],
      },
      {
        type: 'post',
        id: 'p3',
        seq: 3,
        author: 'alice@laptop',
        createdAt: '2026-12-25T10:02:00Z',
        inReplyTo: 2,
        body: 'Follow-up agreement point',
        mentions: [],
        attachments: [],
        triggeredRuns: [],
      },
    ],
  };
}

function LiveTimeline() {
  const current = useStudioSelector((s) => s.threads[0]!);
  return <ThreadTimeline thread={current} />;
}

function FuseHarness({ threadId }: { threadId: string }) {
  const actions = useStudioActions();
  const thread = useStudioSelector((s) => s.threads.find((t) => t.id === threadId) ?? null);
  const [open, setOpen] = useState(false);

  if (!thread) return null;
  const draft = thread.fuseDrafts?.[0] ?? null;

  return (
    <div>
      <button
        type="button"
        data-testid="start-fuse-btn"
        onClick={() => {
          void actions.createFuseDraft(thread.id, { sourceSeqs: [2, 3] }).then((res) => {
            if (res.draft) setOpen(true);
          });
        }}
      >
        Start Fuse
      </button>
      <ThreadTimeline thread={thread} />
      <FuseReviewModal
        open={open && Boolean(draft)}
        threadId={thread.id}
        draft={draft}
        onClose={() => setOpen(false)}
        onCommitted={() => setOpen(false)}
      />
    </div>
  );
}

async function flushUi() {
  await act(async () => {
    await Promise.resolve();
    await Promise.resolve();
  });
}

function setTextAreaValue(el: HTMLTextAreaElement, value: string) {
  const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
  setter?.call(el, value);
  el.dispatchEvent(new Event('input', { bubbles: true }));
  el.dispatchEvent(new Event('change', { bubbles: true }));
}

describe('Thread Fuse UI & Folded Disclosure', () => {
  let root: Root | null = null;
  let container: HTMLElement | null = null;

  afterEach(async () => {
    if (root) {
      await act(async () => {
        root?.unmount();
      });
      root = null;
    }
    container?.remove();
    container = null;
  });

  it('discards selections when switching between reply chains', async () => {
    const thread = makeFuseThread();
    const post = thread.items.find((item) => item.type === 'post')!;
    thread.items = [1, 2, 3, 4, 5, 6].map((seq) => ({
      ...post, seq, id: 'p' + seq, inReplyTo: seq === 1 || seq === 4 ? null : seq - 1,
    }));
    function ChainPicker() {
      const actions = useStudioActions();
      const current = useStudioSelector((s) => s.threads[0]!);
      return (
        <>
          <button onClick={() => actions.setThreadFocusSeq(3)}>First</button>
          <button onClick={() => actions.setThreadFocusSeq(6)}>Second</button>
          <output>{current.fuseDrafts?.[0]?.sourceSeqs.join(',')}</output>
          <ThreadTimeline thread={current} />
        </>
      );
    }
    container = document.body.appendChild(document.createElement('div'));
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={{ viewer: thread.starter, identities: INITIAL_IDENTITIES, threads: [thread] }}>
            <ChainPicker />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    const click = async (selector: string) => {
      await act(async () => container!.querySelector<HTMLButtonElement>(selector)!.click());
    };
    await click(':scope > button:first-child');
    await click('[data-testid="fuse-select-seq-2"]');
    await click('[data-testid="fuse-select-seq-3"]');
    await click(':scope > button:nth-child(2)');
    expect(container.querySelector('[data-testid="fuse-select-seq-2"]')).toBeNull();
    await click('[data-testid="fuse-chain-btn"]');
    expect(container.querySelector('output')?.textContent).toBe('4,5,6');
  });

  it('supports line-click comments, AI revision, commit, and expanding folded source posts', async () => {
    const thread = makeFuseThread();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
              executionHolds: INITIAL_EXECUTION_HOLDS,
            }}
          >
            <FuseHarness threadId={thread.id} />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    // Start fuse draft for posts #2 and #3
    const startBtn = container.querySelector('[data-testid="start-fuse-btn"]') as HTMLButtonElement;
    await act(async () => {
      startBtn.click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-review-modal"]')).not.toBeNull();
    const line1Btn = container.querySelector('[data-testid="fuse-line-1"]') as HTMLButtonElement;
    expect(line1Btn).not.toBeNull();

    // Click line 1 -> add inline review comment
    await act(async () => {
      line1Btn.click();
    });
    const commentInput = container.querySelector('[data-testid="fuse-comment-input-1"]') as HTMLTextAreaElement;
    expect(commentInput).not.toBeNull();
    await act(async () => {
      setTextAreaValue(commentInput, 'Include explicit deadline');
    });
    const saveCommentBtn = container.querySelector('[data-testid="fuse-comment-save-1"]') as HTMLButtonElement;
    await act(async () => {
      saveCommentBtn.click();
    });
    await flushUi();

    // Revise with AI -> advances to Round 2 and incorporates comment
    const reviseBtn = container.querySelector('[data-testid="fuse-revise-btn"]') as HTMLButtonElement;
    expect(reviseBtn.disabled).toBe(false);
    await act(async () => {
      reviseBtn.click();
    });
    await flushUi();
    expect(container.textContent).toContain('Include explicit deadline');

    // Commit Fuse -> soft-folds #2 & #3 into #4 and shows folded disclosure
    const commitBtn = container.querySelector('[data-testid="fuse-commit-btn"]') as HTMLButtonElement;
    await act(async () => {
      commitBtn.click();
    });
    await flushUi();

    expect(container.querySelector('[data-post-seq="2"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="3"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="4"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="toggle-include-folded"]')).toBeNull();
    expect(container.querySelector('[data-testid="folded-posts-4"]')).toBeNull();

    // Expand folded posts disclosure on #4
    const toggleFoldedBtn = container.querySelector('[data-testid="fused-toggle-4"]') as HTMLButtonElement;
    expect(toggleFoldedBtn).not.toBeNull();
    await act(async () => {
      toggleFoldedBtn.click();
    });
    const foldedBox = container.querySelector('[data-testid="folded-posts-4"]');
    expect(foldedBox).not.toBeNull();
    expect(foldedBox?.textContent).toContain('First reply in chain');
    expect(foldedBox?.textContent).toContain('Follow-up agreement point');
  });

  it('surfaces unanchored comments when lines are removed in raw edit mode', async () => {
    const thread = makeFuseThread();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
              executionHolds: INITIAL_EXECUTION_HOLDS,
            }}
          >
            <FuseHarness threadId={thread.id} />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    const startBtn = container.querySelector('[data-testid="start-fuse-btn"]') as HTMLButtonElement;
    await act(async () => {
      startBtn.click();
    });
    await flushUi();

    const lineButtons = container.querySelectorAll('[data-testid^="fuse-line-"]');
    const lastLineBtn = lineButtons[lineButtons.length - 1] as HTMLButtonElement;
    const lastLineNum = Number(lastLineBtn.dataset.testid?.replace('fuse-line-', ''));
    await act(async () => {
      lastLineBtn.click();
    });
    const commentInput = container.querySelector(
      `[data-testid="fuse-comment-input-${lastLineNum}"]`,
    ) as HTMLTextAreaElement;
    await act(async () => {
      setTextAreaValue(commentInput, 'Keep this constraint short');
    });
    const saveBtn = container.querySelector(
      `[data-testid="fuse-comment-save-${lastLineNum}"]`,
    ) as HTMLButtonElement;
    await act(async () => {
      saveBtn.click();
    });
    await flushUi();

    // Toggle to Raw edit -> shrink draft to 1 line -> toggle back to Line review
    const rawToggle = container.querySelector('button[role="switch"]') as HTMLButtonElement;
    expect(rawToggle).not.toBeNull();
    await act(async () => {
      rawToggle.click();
    });
    const rawEditor = container.querySelector('textarea[id^="fuse-raw-editor-"]') as HTMLTextAreaElement;
    expect(rawEditor).not.toBeNull();
    await act(async () => {
      setTextAreaValue(rawEditor, 'Single line agreement');
    });
    await act(async () => {
      rawToggle.click();
    });
    await flushUi();

    const unanchoredBox = container.querySelector('[data-testid="fuse-unanchored-comments"]');
    expect(unanchoredBox).not.toBeNull();
    expect(unanchoredBox?.textContent).toContain('Keep this constraint short');
    expect(unanchoredBox?.textContent).toContain(`L${lastLineNum}`);
  });

  it('right-click enters select mode, left-click toggles posts, and Escape exits select mode', async () => {
    const thread = makeFuseThread();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
            }}
          >
            <LiveTimeline />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    const post2 = container.querySelector('[data-post-seq="2"]') as HTMLElement;
    expect(post2).not.toBeNull();
    await act(async () => {
      post2.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 120, clientY: 160 }));
    });
    await flushUi();

    const menuItems = Array.from(document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
    const selectItem = menuItems.find((btn) => btn.textContent?.includes('选择以合并'));
    expect(selectItem).toBeDefined();
    await act(async () => {
      selectItem!.click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-select-bar"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-seq-2"]')?.getAttribute('aria-checked')).toBe('true');

    // Left-click post #3 to add to selection
    const post3 = container.querySelector('[data-post-seq="3"]') as HTMLElement;
    await act(async () => {
      post3.click();
    });
    expect(container.querySelector('[data-testid="fuse-select-seq-3"]')?.getAttribute('aria-checked')).toBe('true');
    expect((container.querySelector('[data-testid="fuse-start-compact-btn"]') as HTMLButtonElement).disabled).toBe(false);

    // Escape exits select mode
    await act(async () => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
    });
    expect(container.querySelector('[data-testid="fuse-select-bar"]')).toBeNull();
  });

  it('supports drag-and-select while skipping interleaved off-branch posts', async () => {
    const thread = makeFuseThread();
    thread.items = [
      { type: 'post', id: 'p1', seq: 1, author: 'alice@laptop', createdAt: '2026-12-25T10:00:00Z', inReplyTo: null, body: 'Root', mentions: [], attachments: [], triggeredRuns: [] },
      { type: 'post', id: 'p2', seq: 2, author: 'coder@laptop', createdAt: '2026-12-25T10:01:00Z', inReplyTo: 1, body: 'Branch A1', mentions: [], attachments: [], triggeredRuns: [] },
      { type: 'post', id: 'p3', seq: 3, author: 'alice@laptop', createdAt: '2026-12-25T10:02:00Z', inReplyTo: 1, body: 'Off-branch sibling', mentions: [], attachments: [], triggeredRuns: [] },
      { type: 'post', id: 'p4', seq: 4, author: 'alice@laptop', createdAt: '2026-12-25T10:03:00Z', inReplyTo: 2, body: 'Branch A2', mentions: [], attachments: [], triggeredRuns: [] },
    ];
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
            }}
          >
            <LiveTimeline />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    await act(async () => {
      (container!.querySelector('[data-testid="enter-fuse-select-btn"]') as HTMLButtonElement).click();
    });

    const rectMap = new Map<number, DOMRect>([
      [1, new DOMRect(0, 100, 400, 80)],
      [2, new DOMRect(0, 200, 400, 80)],
      [3, new DOMRect(0, 300, 400, 80)],
      [4, new DOMRect(0, 400, 400, 80)],
    ]);
    for (const [seq, rect] of rectMap) {
      const el = container.querySelector(`[data-post-seq="${seq}"]`) as HTMLElement;
      Object.defineProperty(el, 'getBoundingClientRect', { value: () => rect, configurable: true });
    }

    const post1 = container.querySelector('[data-post-seq="1"]') as HTMLElement;
    await act(async () => {
      post1.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true, cancelable: true, button: 0, clientX: 50, clientY: 120 }));
      window.dispatchEvent(new PointerEvent('pointermove', { bubbles: true, cancelable: true, button: 0, clientX: 60, clientY: 420 }));
    });
    expect(container.querySelector('[data-testid="fuse-drag-marquee"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="fuse-skipped-tag"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-seq-1"]')?.getAttribute('aria-checked')).toBe('true');
    expect(container.querySelector('[data-testid="fuse-select-seq-2"]')?.getAttribute('aria-checked')).toBe('true');
    expect(container.querySelector('[data-testid="fuse-select-seq-3"]')?.getAttribute('aria-checked')).toBe('false');
    expect(container.querySelector('[data-testid="fuse-select-seq-4"]')?.getAttribute('aria-checked')).toBe('true');

    await act(async () => {
      window.dispatchEvent(new PointerEvent('pointerup', { bubbles: true, cancelable: true, button: 0, clientX: 60, clientY: 420 }));
    });
    expect(container.querySelector('[data-testid="fuse-drag-marquee"]')).toBeNull();
  });

  it('right-click fuses a reply chain straight into interactive compact mode with source preview and commits', async () => {
    const thread = makeFuseThread();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
            }}
          >
            <LiveTimeline />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    const post2 = container.querySelector('[data-post-seq="2"]') as HTMLElement;
    await act(async () => {
      post2.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 100, clientY: 140 }));
    });
    await flushUi();

    const menuItems = Array.from(document.body.querySelectorAll<HTMLButtonElement>('[role="menuitem"]'));
    const fuseChainItem = menuItems.find((btn) => btn.textContent?.includes('合并此回复链'));
    expect(fuseChainItem).toBeDefined();
    await act(async () => {
      fuseChainItem!.click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-review-modal"]')).not.toBeNull();
    // Open collapsible source messages panel
    const sourcesToggle = container.querySelector('[data-testid="fuse-sources-toggle"]') as HTMLButtonElement;
    expect(sourcesToggle).not.toBeNull();
    await act(async () => {
      sourcesToggle.click();
    });
    const sourcesPanel = container.querySelector('[data-testid="fuse-sources-panel"]');
    expect(sourcesPanel?.textContent).toContain('Root discussion prompt');
    expect(sourcesPanel?.textContent).toContain('First reply in chain');
    expect(sourcesPanel?.textContent).toContain('Follow-up agreement point');

    await act(async () => {
      (container!.querySelector('[data-testid="fuse-commit-btn"]') as HTMLButtonElement).click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-review-modal"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="1"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="4"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-bar"]')).toBeNull();
  });

  it('enters interactive compact mode from the sticky FuseSelectBar and exits select mode on commit', async () => {
    const thread = makeFuseThread();
    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
            }}
          >
            <LiveTimeline />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    await act(async () => {
      (container!.querySelector('[data-testid="enter-fuse-select-btn"]') as HTMLButtonElement).click();
    });
    await act(async () => {
      (container!.querySelector('[data-testid="fuse-select-seq-2"]') as HTMLButtonElement).click();
      (container!.querySelector('[data-testid="fuse-select-seq-3"]') as HTMLButtonElement).click();
    });
    await act(async () => {
      (container!.querySelector('[data-testid="fuse-start-compact-btn"]') as HTMLButtonElement).click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-review-modal"]')).not.toBeNull();
    await act(async () => {
      (container!.querySelector('[data-testid="fuse-commit-btn"]') as HTMLButtonElement).click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-select-bar"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="2"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="3"]')).toBeNull();
    expect(container.querySelector('[data-post-seq="4"]')).not.toBeNull();
  });

  it('clears main-stream Fuse select mode, selection, and context menu when entering and exiting a reply chain', async () => {
    const thread = makeFuseThread();
    function TimelineWithChainToggle() {
      const actions = useStudioActions();
      const current = useStudioSelector((s) => s.threads[0]!);
      return (
        <>
          <button type="button" data-testid="open-chain-btn" onClick={() => actions.setThreadFocusSeq(3)}>
            Open chain
          </button>
          <button type="button" data-testid="close-chain-btn" onClick={() => actions.setThreadFocusSeq(null)}>
            Close chain
          </button>
          <ThreadTimeline thread={current} />
        </>
      );
    }

    container = document.createElement('div');
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread],
            }}
          >
            <TimelineWithChainToggle />
          </StudioProvider>
        </I18nProvider>,
      );
    });
    await flushUi();

    await act(async () => {
      (container!.querySelector('[data-testid="enter-fuse-select-btn"]') as HTMLButtonElement).click();
    });
    await act(async () => {
      (container!.querySelector('[data-testid="fuse-select-seq-2"]') as HTMLButtonElement).click();
    });
    const post2 = container.querySelector('[data-post-seq="2"]') as HTMLElement;
    await act(async () => {
      post2.dispatchEvent(new MouseEvent('contextmenu', { bubbles: true, cancelable: true, clientX: 120, clientY: 160 }));
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-select-bar"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-seq-2"]')?.getAttribute('aria-checked')).toBe('true');
    expect(document.body.querySelector('[role="menu"]')).not.toBeNull();

    await act(async () => {
      (container!.querySelector('[data-testid="open-chain-btn"]') as HTMLButtonElement).click();
    });
    await flushUi();

    expect(document.body.querySelector('[role="menu"]')).toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-bar"]')).toBeNull();

    await act(async () => {
      (container!.querySelector('[data-testid="close-chain-btn"]') as HTMLButtonElement).click();
    });
    await flushUi();

    expect(container.querySelector('[data-testid="fuse-select-bar"]')).toBeNull();
    expect(container.querySelector('[data-testid="fuse-select-seq-2"]')).toBeNull();
    expect(document.body.querySelector('[role="menu"]')).toBeNull();
    expect(
      (container.querySelector('[data-testid="enter-fuse-select-btn"]') as HTMLButtonElement).getAttribute('aria-pressed'),
    ).toBe('false');
  });
});
