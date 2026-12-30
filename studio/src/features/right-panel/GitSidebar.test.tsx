// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act, useContext, useMemo } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  INITIAL_FILES_BY_THREAD,
  INITIAL_GIT_BY_THREAD,
  INITIAL_GIT_CLONE_HISTORY,
  INITIAL_IDENTITIES,
  INITIAL_PROJECTS,
  INITIAL_SITES,
  INITIAL_THREAD_REPOSITORIES_BY_THREAD,
  INITIAL_THREADS,
} from '../../__tests__/fixtures';
import * as api from '../../api/httpClient';
import { StudioStoreContext, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { FileBrowser } from '../editor/FileBrowser';
import { StudioEditorPane } from '../editor/StudioEditorPane';
import { NewThreadModal } from '../modals/NewThreadModal';
import { GitSidebar } from './GitSidebar';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const container = document.createElement('div');
let root: ReturnType<typeof createRoot> | null = null;

afterEach(async () => {
  if (root && container.isConnected) {
    await act(async () => root!.unmount());
  }
  root = null;
  container.remove();
  vi.restoreAllMocks();
});

const th42 = INITIAL_THREADS[0]!;
const baseBootstrap = {
  viewer: 'alice@laptop',
  preferences: { locale: 'en' as const },
  sites: INITIAL_SITES,
  identities: INITIAL_IDENTITIES,
  projects: INITIAL_PROJECTS,
  threads: INITIAL_THREADS,
  filesByThread: INITIAL_FILES_BY_THREAD,
  gitByThread: INITIAL_GIT_BY_THREAD,
  threadRepositoriesByThread: INITIAL_THREAD_REPOSITORIES_BY_THREAD,
  gitCloneHistory: INITIAL_GIT_CLONE_HISTORY['alice@laptop']!,
};

function createEditorStoreProxy(
  parent: NonNullable<React.ContextType<typeof StudioStoreContext>>,
  activeFile: string,
) {
  let cachedBase: ReturnType<typeof parent.getSnapshot> | null = null;
  let cachedSnap: ReturnType<typeof parent.getSnapshot> | null = null;
  return {
    ...parent,
    getSnapshot: () => {
      const base = parent.getSnapshot();
      if (base === cachedBase && cachedSnap) return cachedSnap;
      cachedBase = base;
      cachedSnap = {
        ...base,
        openTabsByThread: { ...base.openTabsByThread, [th42.id]: [activeFile] },
        activeFileByThread: { ...base.activeFileByThread, [th42.id]: activeFile },
      };
      return cachedSnap;
    },
  };
}

function EditorFileHarness({ activeFile }: { activeFile: string }) {
  const parent = useContext(StudioStoreContext)!;
  const wrapped = useMemo(() => createEditorStoreProxy(parent, activeFile), [activeFile, parent]);

  return (
    <StudioStoreContext.Provider value={wrapped}>
      <StudioEditorPane thread={th42} />
    </StudioStoreContext.Provider>
  );
}

describe('Standalone Git panel, pure FileBrowser, per-file editor Git status, and NewThreadModal repo presets', () => {
  it('keeps FileBrowser pure without Changes tab, GitBranchPopover, or git status marks', async () => {
    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={baseBootstrap}>
            <FileBrowser
              thread={th42}
              files={INITIAL_FILES_BY_THREAD['th-42']!}
              activeFile="rtl/cache_ctrl.sv"
              canTalk={true}
              fontSize={13}
              onZoom={() => {}}
            />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    expect(container.querySelector('.cb-browser-switcher')).toBeNull();
    expect(container.querySelector('.cb-branch-trigger')).toBeNull();
    expect(container.querySelector('.cb-file-tree-git')).toBeNull();
    expect(container.textContent).not.toContain('Changes');
  });

  it('shows per-file Git branch/status in StudioEditorPane only for files inside a Git repo, and zero Git UI for scratchpad files', async () => {
    document.body.appendChild(container);
    root = createRoot(container);

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={baseBootstrap}>
            <EditorFileHarness activeFile="rtl/cache_ctrl.sv" />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    const repoGit = container.querySelector('[data-testid="editor-file-git-status"]');
    expect(repoGit).not.toBeNull();
    expect(repoGit?.textContent).toContain('rtl');
    expect(repoGit?.textContent).toContain('fix/axi-bresp-backpressure');
    expect(container.querySelector('button[aria-label="Changes since HEAD"]')).not.toBeNull();

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={baseBootstrap}>
            <EditorFileHarness activeFile="README.md" />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    expect(container.querySelector('[data-testid="editor-file-git-status"]')).toBeNull();
    expect(container.querySelector('button[aria-label="Changes since HEAD"]')).toBeNull();
  });

  it('renders managed repositories, recent clone history, and opens diff when clicking a working-tree change in GitSidebar', async () => {
    document.body.appendChild(container);
    root = createRoot(container);

    function Harness() {
      const mode = useStudioSelector((s) => s.rightPanelMode);
      const activeFile = useStudioSelector((s) => s.activeFileByThread[th42.id] ?? '');
      const comparing = useStudioSelector((s) => Boolean(s.compareFileByThread[th42.id]?.['rtl/cache_ctrl.sv']));
      return (
        <div>
          <output data-testid="panel-state">{`${mode}:${activeFile}:${comparing}`}</output>
          <GitSidebar thread={th42} />
        </div>
      );
    }

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={baseBootstrap}>
            <Harness />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    expect(container.querySelector('[data-testid="git-repo-card-rtl"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="git-repo-card-tb"]')).not.toBeNull();
    const card = container.querySelector('[data-testid="git-repo-card-rtl"]')!;
    expect(card.querySelector('h3')?.textContent).toBe('rtl');
    expect(card.querySelector('table')?.textContent).toContain('Push');
    const status = Array.from(card.querySelectorAll('td')).find((cell) => cell.textContent === 'Cloned');
    expect(status?.childElementCount).toBe(0);
    const copy = vi.spyOn(navigator.clipboard, 'writeText').mockResolvedValue(undefined);
    await act(async () => card.querySelector<HTMLButtonElement>('button[aria-label="Copy repository URL"]')!.click());
    expect(copy).toHaveBeenCalledWith(baseBootstrap.gitCloneHistory[0]!.repoUrl);

    expect(document.querySelector('[data-testid="git-clone-history"]')).toBeNull();
    await act(async () => container.querySelector<HTMLButtonElement>('[data-testid="git-add-repo-btn"]')!.click());
    for (const entry of baseBootstrap.gitCloneHistory.slice(0, 2)) {
      await act(async () => document.querySelector<HTMLButtonElement>(`[data-testid="git-history-use-${entry.dir}"]`)!.click());
      expect(document.querySelector<HTMLInputElement>('[data-testid="git-repo-form-add"] input')?.value).toBe(entry.repoUrl);
    }
    const cancel = Array.from(document.querySelectorAll<HTMLButtonElement>('[data-testid="git-repo-form-add"] button'))
      .find((button) => button.textContent === 'Cancel');
    await act(async () => cancel!.click());
    expect(document.querySelector('[data-testid="git-clone-history"]')).toBeNull();

    const changeBtn = container.querySelector<HTMLButtonElement>('[data-testid="git-change-item-rtl/cache_ctrl.sv"]');
    expect(changeBtn).not.toBeNull();
    await act(async () => {
      changeBtn!.click();
    });

    expect(container.querySelector('[data-testid="panel-state"]')?.textContent).toBe('editor:rtl/cache_ctrl.sv:true');
  });

  it('supports selecting recent clone history presets in NewThreadModal and submits repositories', async () => {
    document.body.appendChild(container);
    root = createRoot(container);
    vi.spyOn(api, 'openStudioEventStream').mockReturnValue(() => {});
    vi.spyOn(api, 'fetchSiteReadiness').mockResolvedValue(null);
    const createSpy = vi.spyOn(api, 'apiCreateThread').mockResolvedValue({
      thread: { ...th42, id: 'th-new', iid: 99, title: 'Multi repo' },
    });
    vi.spyOn(api, 'fetchThreadRepositories').mockResolvedValue([]);
    vi.spyOn(api, 'fetchGitCloneHistory').mockResolvedValue(INITIAL_GIT_CLONE_HISTORY['alice@laptop']!);
    vi.spyOn(api, 'apiListWorkspaceFiles').mockResolvedValue({ files: [], folders: [] });
    vi.spyOn(api, 'apiGetWorkspaceGitStatus').mockResolvedValue({
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [],
    });

    function ModalOpener() {
      const actions = useStudioActions();
      return (
        <>
          <button type="button" data-testid="open-new-thread" onClick={() => actions.openNewThreadModal(null)}>
            Open
          </button>
          <NewThreadModal />
        </>
      );
    }

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            session={{
              viewer: 'alice@laptop',
              sessionKey: 'test',
              isSiteAdmin: false,
              bootstrap: baseBootstrap,
            }}
          >
            <ModalOpener />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="open-new-thread"]')!.click();
    });

    const modalEl = document.querySelector('[data-testid="new-thread-floating-modal"]')!;
    expect(modalEl.textContent).not.toContain('Clean scratchpad by default');
    expect(modalEl.textContent).not.toContain('默认空白暂存目录');
    expect(modalEl.querySelector('[data-testid="new-thread-exit-btn"]')).not.toBeNull();
    expect(document.querySelector('[data-testid="new-thread-repo-panel"]')).toBeNull();

    const bottomBar = document.querySelector('[data-testid="new-thread-bottom-bar"]')!;
    const attachBtn = bottomBar.querySelector<HTMLButtonElement>('[data-testid="new-thread-attach-copy-btn"]')!;
    const addRepoBtn = bottomBar.querySelector<HTMLButtonElement>('[data-testid="new-thread-add-repo-btn"]')!;
    const submitBtn = bottomBar.querySelector<HTMLButtonElement>('[data-testid="new-thread-create-btn"]')!;
    expect(attachBtn.classList.contains('cds--btn--icon-only')).toBe(true);
    expect(attachBtn.classList.contains('cb-nt-tool-btn')).toBe(true);
    expect(addRepoBtn.classList.contains('cds--btn--icon-only')).toBe(true);
    expect(addRepoBtn.classList.contains('cb-nt-tool-btn')).toBe(true);
    expect(submitBtn.classList.contains('cds--btn--primary')).toBe(true);
    expect(submitBtn.classList.contains('cds--btn--icon-only')).toBe(true);

    const summary = bottomBar.querySelector('[role="status"]')!;
    expect(summary.textContent).toMatch(/No Git repository|未附加 Git 仓库/);
    const mention = bottomBar.querySelector<HTMLButtonElement>('[data-testid="new-thread-mention-btn"]')!;
    const secret = bottomBar.querySelector<HTMLButtonElement>('[data-testid="new-thread-secret-btn"]')!;
    await act(async () => mention.click());
    expect(document.querySelector('[data-testid="nt-completion-menu"]')).not.toBeNull();
    await act(async () => secret.click());
    expect(document.querySelector('[data-testid="nt-completion-menu"]')).toBeNull();
    expect(document.querySelector('[data-testid="nt-slash-menu"]')?.getAttribute('data-stage')).toBe('secrets');
    await act(async () => secret.click());

    await act(async () => {
      addRepoBtn.click();
    });

    const repoPanel = document.querySelector('[data-testid="new-thread-repo-panel"]')!;
    const repoLeft = repoPanel.querySelector('[data-testid="new-thread-repo-left"]')!;
    const repoRight = repoPanel.querySelector('[data-testid="new-thread-repo-right"]')!;
    const selectedRepos = repoLeft.querySelector('[data-testid="new-thread-selected-repos"]')!;
    const repoHistory = repoLeft.querySelector('[data-testid="new-thread-repo-history"]')!;
    expect(selectedRepos.compareDocumentPosition(repoHistory) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(repoRight.querySelector('[data-testid="new-thread-custom-repo-form"]')).not.toBeNull();

    expect(addRepoBtn.classList.contains('has-repos')).toBe(false);
    const url = repoRight.querySelector<HTMLInputElement>('input[id$="-url"]')!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value')!.set!;
      setter.call(url, 'https://example.com/demo.git');
      url.dispatchEvent(new Event('input', { bubbles: true }));
    });
    await act(async () => repoRight.querySelector<HTMLButtonElement>('[data-testid="new-thread-custom-repo-confirm"]')!.click());
    expect(document.querySelector('[data-testid="new-thread-repo-panel"]')).toBeNull();
    expect(summary.textContent).toBe('demo');
    expect(addRepoBtn.classList.contains('has-repos')).toBe(true);
    await act(async () => addRepoBtn.click());
    await act(async () => document.querySelector<HTMLButtonElement>('[data-testid="new-thread-selected-repos"] button')!.click());
    expect(addRepoBtn.classList.contains('has-repos')).toBe(false);

    const histBtn = document.querySelector<HTMLButtonElement>('[data-testid="new-thread-history-rtl"]');
    expect(histBtn).not.toBeNull();
    await act(async () => {
      histBtn!.click();
    });
    expect(document.querySelector('[data-testid="new-thread-repo-panel"]')).toBeNull();
    expect(addRepoBtn.classList.contains('has-repos')).toBe(true);
    expect(summary.textContent).toBe('axi-cache-rtl');
    await act(async () => addRepoBtn.click());
    const secondRepo = document.querySelector<HTMLButtonElement>('[data-testid="new-thread-history-tb"]')!;
    await act(async () => secondRepo.click());
    expect(summary.textContent).toMatch(/2 repositories attached|已附加 2 个仓库/);
    expect(document.querySelector('[data-testid="new-thread-repo-panel"]')).toBeNull();
    await act(async () => addRepoBtn.click());
    const historyTb = document.querySelector('[data-testid="new-thread-history-tb"]')!;
    expect(historyTb.getAttribute('aria-pressed')).toBe('true');
    await act(async () => document.querySelectorAll<HTMLButtonElement>('[data-testid="new-thread-selected-repos"] button')[1]!.click());
    expect(historyTb.getAttribute('aria-pressed')).toBe('false');
    expect(summary.textContent).toBe('axi-cache-rtl');

    const textarea = document.querySelector<HTMLTextAreaElement>('#new-thread-prompt-input')!;
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!;
      setter.call(textarea, 'Inspect rtl repo');
      textarea.dispatchEvent(new Event('input', { bubbles: true }));
    });

    await act(async () => {
      submitBtn.click();
    });

    expect(createSpy).toHaveBeenCalledTimes(1);
    expect(createSpy.mock.calls[0]![0].repositories).toEqual([
      expect.objectContaining({
        dir: 'rtl',
        repoUrl: 'https://git.chobits.internal/silicon/axi-cache-rtl.git',
        baseRef: 'fix/axi-bresp-backpressure',
        autoClone: true,
      }),
    ]);
  });

  it('shows no working tree changes for a newly attached clean repository even before filesByThread is populated', async () => {
    document.body.appendChild(container);
    root = createRoot(container);

    const cleanBootstrap = {
      ...baseBootstrap,
      filesByThread: {
        ...baseBootstrap.filesByThread,
        [th42.id]: [],
      },
      gitByThread: {
        ...baseBootstrap.gitByThread,
        [th42.id]: {
          isGitRepo: false,
          branch: '',
          commit: '',
          headFiles: {},
          repos: [
            {
              root: 'fresh-repo',
              branch: 'main',
              commit: '1234567',
              headFiles: { 'README.md': '# Fresh\n', 'src/lib.rs': 'pub fn ok() {}\n' },
              statusByPath: {},
            },
          ],
        },
      },
      threadRepositoriesByThread: {
        ...baseBootstrap.threadRepositoriesByThread,
        [th42.id]: [
          {
            dir: 'fresh-repo',
            repoUrl: 'https://git.chobits.internal/org/fresh-repo.git',
            baseRef: 'main',
            resolvedRef: 'main',
            headCommit: '1234567',
            shallow: true,
            auth: 'none' as const,
            hasCredential: false,
            credentialHealthy: true,
            ownerAddress: 'alice@laptop',
            isCredentialOwner: true,
            accessMode: 'readOnly' as const,
            allowForcePush: false,
            autoClone: true,
            cloneStatus: 'cloned' as const,
            lastError: null,
            updatedAt: Date.now(),
          },
        ],
      },
    };

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={cleanBootstrap}>
            <GitSidebar thread={th42} />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    expect(container.querySelector('[data-testid="git-repo-card-fresh-repo"]')).not.toBeNull();
    expect(container.querySelector('[data-testid="git-no-changes"]')).not.toBeNull();
    expect(container.querySelector('[data-git="deleted"]')).toBeNull();
  });

  it('shows a determinate upload progress bar in FileBrowser while uploading workspace files', async () => {
    let emitProgress: ((p: api.UploadProgress) => void) | undefined;
    let resolveUpload!: (res: api.WorkspaceUploadResult) => void;
    vi.spyOn(api, 'apiUploadWorkspaceFile').mockImplementation((_tid, _path, _file, options) => {
      emitProgress = options?.onProgress;
      return new Promise((resolve) => {
        resolveUpload = resolve;
      });
    });

    document.body.appendChild(container);
    root = createRoot(container);
    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={baseBootstrap}>
            <FileBrowser
              thread={th42}
              files={INITIAL_FILES_BY_THREAD['th-42']!}
              activeFile="rtl/cache_ctrl.sv"
              canTalk={true}
              fontSize={13}
              onZoom={() => {}}
            />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    const input = container.querySelector<HTMLInputElement>('input[type="file"]')!;
    const file = new File([new Uint8Array(1000)], 'wave.vcd', { type: 'application/octet-stream' });
    Object.defineProperty(input, 'files', { value: [file], configurable: true });
    await act(async () => {
      input.dispatchEvent(new Event('change', { bubbles: true }));
    });

    const progressEl = container.querySelector('[data-testid="workspace-upload-progress"]');
    expect(progressEl).not.toBeNull();
    expect(progressEl?.textContent).toContain('wave.vcd');

    await act(async () => {
      emitProgress?.({ phase: 'uploading', loaded: 600, total: 1000, percent: 60 });
    });
    expect(progressEl?.querySelector('[role="progressbar"]')?.getAttribute('aria-valuenow')).toBe('60');
    expect(progressEl?.textContent).toContain('60%');

    await act(async () => {
      resolveUpload({ path: 'wave.vcd', sizeBytes: 1000, etag: '"e1"' });
    });
    expect(container.querySelector('[data-testid="workspace-upload-progress"]')).toBeNull();
  });

  it('shows a Carbon spinner animation when a repository is cloning in GitSidebar and NewThreadModal', async () => {
    document.body.appendChild(container);
    root = createRoot(container);

    const cloningBootstrap = {
      ...baseBootstrap,
      threadRepositoriesByThread: {
        ...baseBootstrap.threadRepositoriesByThread,
        [th42.id]: [
          {
            dir: 'slow-repo',
            repoUrl: 'https://git.chobits.internal/org/slow-repo.git',
            baseRef: 'main',
            resolvedRef: null,
            headCommit: null,
            shallow: true,
            auth: 'none' as const,
            hasCredential: false,
            credentialHealthy: true,
            ownerAddress: 'alice@laptop',
            isCredentialOwner: true,
            accessMode: 'readOnly' as const,
            allowForcePush: false,
            autoClone: true,
            cloneStatus: 'cloning' as const,
            lastError: null,
            updatedAt: Date.now(),
          },
        ],
      },
    };

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider initialBootstrap={cloningBootstrap}>
            <GitSidebar thread={th42} />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    const spinner = container.querySelector('[data-testid="git-cloning-spinner-slow-repo"]');
    expect(spinner).not.toBeNull();
    expect(spinner?.textContent).toContain('Cloning repository');
    expect(spinner?.querySelector('.cds--loading')).not.toBeNull();
    const cloneBtn = container.querySelector<HTMLButtonElement>('[data-testid="git-clone-btn-slow-repo"]')!;
    expect(cloneBtn.disabled).toBe(true);

    let resolveCreate!: (res: { thread: typeof th42 }) => void;
    vi.spyOn(api, 'apiCreateThread').mockImplementation(
      () => new Promise((resolve) => {
        resolveCreate = resolve;
      }),
    );
    vi.spyOn(api, 'fetchThreadRepositories').mockResolvedValue([]);
    vi.spyOn(api, 'fetchGitCloneHistory').mockResolvedValue([]);
    vi.spyOn(api, 'apiListWorkspaceFiles').mockResolvedValue({ files: [], folders: [] });
    vi.spyOn(api, 'apiGetWorkspaceGitStatus').mockResolvedValue({
      isGitRepo: false,
      branch: '',
      commit: '',
      headFiles: {},
      repos: [],
    });

    function OpenNewThread() {
      const actions = useStudioActions();
      return (
        <>
          <button type="button" data-testid="open-nt-clone" onClick={() => actions.openNewThreadModal(null)}>Open</button>
          <NewThreadModal />
        </>
      );
    }

    await act(async () => {
      root!.render(
        <I18nProvider>
          <StudioProvider
            session={{
              viewer: 'alice@laptop',
              sessionKey: 'test-clone-spinner',
              isSiteAdmin: false,
              bootstrap: baseBootstrap,
            }}
          >
            <OpenNewThread />
          </StudioProvider>
        </I18nProvider>,
      );
    });

    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="open-nt-clone"]')!.click();
    });
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-testid="new-thread-add-repo-btn"]')!.click();
    });
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-testid="new-thread-history-rtl"]')!.click();
    });
    const promptInput = document.querySelector<HTMLTextAreaElement>('#new-thread-prompt-input')!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(promptInput, 'Clone and inspect');
      promptInput.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText' }));
    });
    await act(async () => {
      document.querySelector<HTMLButtonElement>('[data-testid="new-thread-create-btn"]')!.click();
    });

    const ntSpinner = document.querySelector('[data-testid="new-thread-submit-status"]');
    expect(ntSpinner).not.toBeNull();
    expect(ntSpinner?.textContent).toContain('Cloning repository');
    expect(ntSpinner?.querySelector('.cds--loading')).not.toBeNull();

    await act(async () => {
      resolveCreate({ thread: th42 });
    });
  });
});
