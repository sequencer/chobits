// @vitest-environment happy-dom
import '../../lib/carbonSetup';
import { act } from 'react';
import { createRoot } from 'react-dom/client';
import { afterEach, expect, it, vi } from 'vitest';
import { INITIAL_EXECUTION_HOLDS, INITIAL_IDENTITIES, INITIAL_PROJECTS, INITIAL_THREADS } from '../../__tests__/fixtures';
import * as api from '../../api/httpClient';
import { setPhrasePreference } from '../../lib/phraseCompletion';
import { runProgrammaticScroll, scrollElementToTop } from '../../lib/programmaticScroll';
import { clearMediaObjectUrlCache } from '../../lib/mediaPreview';
import { useStudioActions, useStudioChannelSelector } from '../../api/studioContext';
import { beginDraftSecretMint, clearMintedSecretLeases, getDraftSecretGrants } from '../../lib/secretLeaseTokens';
import { StudioDomProvider, useStudioDom } from '../../api/studioDomContext';
import { StudioProvider } from '../../api/studioStore';
import { I18nProvider } from '../../i18n';
import { SiteConsoleModal } from '../../components/SiteConsoleModal';
import { Composer } from './Composer';
import { ComposerAttachments } from './ComposerAttachments';
import { ThreadTimeline } from './ThreadTimeline';
import { NewThreadModal } from '../modals/NewThreadModal';

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const thread = INITIAL_THREADS.find((t) => t.id === 'th-42')!;
const secret = {
  id: 'secret', name: 'TOKEN', ownerAddress: 'alice@laptop', description: '', needsUpdate: false,
  activeLeaseCount: 0, totalLeaseCount: 0, totalAccessCount: 0, createdAt: '', updatedAt: '',
};
const grant = {
  secretName: secret.name, secretId: secret.id, leaseId: 'lease', siteId: 'build.example',
  ttlSpec: '1h', maxUses: 5, expiresAt: '2099-01-01T00:00:00Z', uri: 'chobits-secret-ref://TOKEN@build.example',
};

function Draft() {
  return <output>{useStudioChannelSelector('draft', (s) => s.composerDraftByThread[thread.id])}</output>;
}

const container = document.body.appendChild(document.createElement('div'));
let root: ReturnType<typeof createRoot>;

afterEach(async () => {
  await act(async () => root.unmount());
  clearMintedSecretLeases();
  clearMediaObjectUrlCache();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

async function mount(completionModel: string | null = null) {
  const jumpLatest = vi.fn();
  const predict = vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: 'p', confidence: 1 });
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{
        viewer: 'alice@laptop', completionModel, identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread], secrets: [secret],
      }}>
        <Composer thread={thread} navigation={{ hasNewer: true, jumpLatest }} />
        <Draft />
      </StudioProvider>
    </I18nProvider>,
  ));
  const el = container.querySelector<HTMLTextAreaElement>('[data-composer-input]')!;
  await act(async () => el.focus());
  const dispatch = async (event: Event) => {
    await act(async () => { el.dispatchEvent(event); });
    return event;
  };
  const input = async (value: string, start = value.length, end = start, init: InputEventInit = {}) => {
    // Simulate a native edit, bypassing React's controlled-value tracker.
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(el, value);
    el.setSelectionRange(start, end);
    await dispatch(new InputEvent('input', { bubbles: true, inputType: 'insertText', ...init }));
  };
  return { el, input, dispatch, predict, jumpLatest, draft: () => container.querySelector('output')!.textContent };
}

it('asks the timeline to reveal the latest page after sending', async () => {
  const { input, dispatch, jumpLatest } = await mount();
  await input('A new reply');
  await dispatch(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
  expect(jumpLatest).toHaveBeenCalledTimes(1);
});

const click = async (selector: string) => act(async () => document.querySelector<HTMLButtonElement>(selector)!.click());

it('mints an explicit removable thread grant and enables sending it alone', async () => {
  const mint = vi.spyOn(api, 'apiMintSecretLeases').mockResolvedValue([grant]);
  vi.spyOn(api, 'fetchUserSecrets').mockResolvedValue([secret]);
  const { el } = await mount();
  vi.useFakeTimers();
  await click('[aria-label="/ 插入密钥"]');
  await click('[data-testid="reply-slash-next-btn"]');
  await act(async () => { await vi.advanceTimersByTimeAsync(160); });
  await click('[data-testid="reply-slash-confirm-btn"]');
  expect(mint).toHaveBeenCalledWith(expect.objectContaining({
    scope: 'thread', scopeVersion: 1, threadId: thread.id, secretIds: [secret.id],
  }));
  expect(el.value).toBe('');
  expect(container.querySelector('.cb-slash-attached-grants')?.textContent).toContain('🔒$TOKEN@build.example');
  const send = container.querySelector<HTMLButtonElement>('.cds--btn--primary')!;
  expect(send.disabled).toBe(false);
  await click('.cb-slash-attached-grants button');
  expect(getDraftSecretGrants(thread.id)).toEqual([]);
  expect(send.disabled).toBe(true);
});

it('shows grants only while viewing the attached thread draft', async () => {
  root = createRoot(container);
  const other = INITIAL_THREADS.find((t) => t.id === 'th-58')!;
  const render = (active: typeof thread) => act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread, other] }}>
        <Composer key={active.id} thread={active} />
      </StudioProvider>
    </I18nProvider>,
  ));
  beginDraftSecretMint(thread.id)([grant]);
  await render(thread);
  expect(container.querySelector('.cb-slash-attached-grants')).not.toBeNull();
  await render(other);
  expect(container.querySelector('.cb-slash-attached-grants')).toBeNull();
  await render(thread);
  expect(container.querySelector('.cb-slash-attached-grants')).not.toBeNull();
});

it('allows a grant-only opening and keeps grant attachments out of saved drafts', async () => {
  function NewThread() {
    const actions = useStudioActions();
    return <><button id="open" onClick={() => actions.openNewThreadModal()}>Open</button><NewThreadModal /></>;
  }
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES }}>
        <NewThread />
      </StudioProvider>
    </I18nProvider>,
  ));
  await click('#open');
  await click('[data-testid="new-thread-exit-btn"]');
  expect(document.querySelector('[data-testid="new-thread-floating-modal"]')).toBeNull();
  await click('#open');
  await act(async () => { beginDraftSecretMint(null)([grant]); });
  const create = document.querySelector<HTMLButtonElement>('[data-testid="new-thread-create-btn"]')!;
  expect(create.disabled).toBe(false);
  await click('.cb-slash-attached-grants button');
  expect(create.disabled).toBe(true);
  const prompt = () => document.querySelector<HTMLTextAreaElement>('#new-thread-prompt-input')!;
  const text = 'Reply to 🔒$TOKEN@build.example';
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(prompt(), text);
    prompt().dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText' }));
    beginDraftSecretMint(null)([grant]);
  });
  await act(async () => {
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  });
  expect(document.querySelector('[data-testid="new-thread-draft-confirm-modal"]')).not.toBeNull();
  await click('[data-testid="new-thread-draft-save-btn"]');
  expect(getDraftSecretGrants(null)).toEqual([]);
  await click('#open');
  expect(prompt().value).toBe(text);
  expect(document.querySelector('.cb-slash-attached-grants')).toBeNull();
  await act(async () => { beginDraftSecretMint(null)([grant]); });
  await click('[data-testid="new-thread-exit-btn"]');
  await click('[data-testid="new-thread-draft-keep-btn"]');
  expect(prompt().value).toBe(text);
  const backdrop = document.querySelector<HTMLElement>('[data-testid="new-thread-floating-modal"]')!;
  await act(async () => {
    backdrop.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    backdrop.dispatchEvent(new MouseEvent('click', { bubbles: true }));
  });
  expect(document.querySelector('[data-testid="new-thread-draft-confirm-modal"]')).not.toBeNull();
  await click('[data-testid="new-thread-draft-discard-btn"]');
  expect(getDraftSecretGrants(null)).toEqual([]);
  await click('#open');
  expect(document.querySelector('[data-testid="new-thread-floating-modal"]')).not.toBeNull();
  await act(async () => {
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  });
  expect(document.querySelector('[data-testid="new-thread-draft-confirm-modal"]')).toBeNull();
  expect(document.querySelector('[data-testid="new-thread-floating-modal"]')).toBeNull();
});

it.each([
  ['@', 'completion', 'root'],
  ['/', 'slash', 'command'],
  ['/', 'slash', 'secrets'],
])('keeps a literal %s when Escape closes the %s menu at %s', async (trigger, menu, stage) => {
  const { el, input, draft } = await mount();
  expect(el.placeholder).toContain('@ 提及成员');
  expect(el.placeholder).toContain('/ 使用命令');
  if (stage === 'secrets') {
    await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="/ 插入密钥"]')!.click());
  } else {
    await input(trigger);
  }
  const selector = `[data-testid="reply-${menu}-menu"]`;
  expect(container.querySelector(selector)?.getAttribute('data-stage')).toBe(stage);
  await act(async () => {
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }));
  });
  expect(container.querySelector(selector)).toBeNull();
  expect(draft()).toBe(trigger);
  expect(el.value).toBe(trigger);
  expect(document.activeElement).toBe(el);
  expect(el.selectionStart).toBe(1);
});

it('preserves native caret and range without replaying a stale draft', async () => {
  const { el, input, draft } = await mount();
  await input('abcd');
  await input('abncd', 3);
  expect(el.selectionStart).toBe(3);
  await input('abnicd', 2, 4);
  expect([el.selectionStart, el.selectionEnd]).toEqual([2, 4]);
  expect(draft()).toBe('abnicd');
});

it('keeps IME updates in one textarea across Markdown boundaries and previews only on request', async () => {
  const { el, input, dispatch, predict, draft } = await mount();
  const prefix = 'line\n# ';
  await input(prefix);
  await dispatch(new Event('compositionstart', { bubbles: true }));
  for (const value of ['n', 'ni', '你']) {
    await input(prefix + value);
    expect(draft()).toBe(prefix + value);
    expect(el.value).toBe(prefix + value);
  }
  expect(predict).not.toHaveBeenCalled();
  await dispatch(new Event('compositionend', { bubbles: true }));
  expect(draft()).toBe(prefix + '你');
  await act(async () => el.blur());
  expect(container.querySelector('.cb-composer-preview')).toBeNull();
  await act(async () => container.querySelector<HTMLButtonElement>('[aria-label="切换 Markdown 预览"]')!.click());
  expect(container.querySelector('.cb-composer-preview h1')?.textContent).toContain('你');
  await act(async () => el.focus());
  expect(container.querySelector('.cb-composer-preview')).toBeNull();
  expect(container.querySelector('[data-composer-input]')).toBe(el);
  expect(el.value).toBe(prefix + '你');
});

it('honors native composition signals even without compositionstart and resumes on the next ordinary edit', async () => {
  const { el, input, dispatch, predict, draft } = await mount();
  await input('ni', 2, 2, { isComposing: true });
  expect(predict).not.toHaveBeenCalled();
  const marked = '@alice@local~af17423b-5499-86f2-b35c-80ee61dd2617';
  await input(marked, 0, marked.length, { inputType: 'insertCompositionText' });
  expect(draft()).toBe(marked);
  expect([el.selectionStart, el.selectionEnd]).toEqual([0, marked.length]);
  const enter = await dispatch(new KeyboardEvent('keydown', { key: 'Enter', ctrlKey: true, bubbles: true, cancelable: true }));
  expect(enter.defaultPrevented).toBe(false);
  expect(draft()).toBe(marked);
  await input('hel');
  expect(predict).toHaveBeenCalledWith({ before: '', prefix: 'hel' });
});

it('leaves IME confirmation keys alone and accepts explicit desktop completion once', async () => {
  const { el, input, dispatch, draft } = await mount();
  await input('hel');
  expect(container.querySelector('.cb-ghost-mirror-suffix')?.textContent).toBe('p');
  const key = (keyCode: number) => new KeyboardEvent('keydown', { key: 'ArrowRight', keyCode, bubbles: true, cancelable: true });
  expect((await dispatch(key(229))).defaultPrevented).toBe(false);
  expect(draft()).toBe('hel');
  expect((await dispatch(key(39))).defaultPrevented).toBe(true);
  expect(draft()).toBe('help');
  expect(el.selectionStart).toBe(4);
});

it('ignores a prediction that arrives while the IME owns the selection', async () => {
  const { el, input, dispatch, predict, draft } = await mount();
  let resolvePrediction!: (result: api.PredictWordCompleteResponse) => void;
  predict.mockReturnValueOnce(new Promise((resolve) => { resolvePrediction = resolve; }));
  await input('ni');
  expect(predict).toHaveBeenCalledOnce();
  await dispatch(new Event('compositionstart', { bubbles: true }));
  await input('nihao', 0, 5, { isComposing: true });
  await act(async () => resolvePrediction({ suffix: 'ght', confidence: 1 }));
  expect(container.querySelector('.cb-ghost-mirror-suffix')).toBeNull();
  const tab = await dispatch(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
  expect(tab.defaultPrevented).toBe(false);
  expect([el.selectionStart, el.selectionEnd]).toEqual([0, 5]);
  expect(draft()).toBe('nihao');
});

it('requests only the current committed line after a pause and accepts CJK without extra spaces', async () => {
  const remote = vi.spyOn(api, 'completePhrase').mockResolvedValue({ suffix: '连接' });
  const { input, dispatch, predict, draft } = await mount('deepseek-flash');
  predict.mockResolvedValue({ suffix: null, confidence: 0 });
  vi.useFakeTimers();
  const wait = (ms: number) => act(async () => { await vi.advanceTimersByTimeAsync(ms); });
  await dispatch(new Event('compositionstart', { bubbles: true }));
  await input('private line\nqingjiancha');
  await wait(400);
  expect(remote).not.toHaveBeenCalled();
  await input('private line\n请检查数据库');
  await dispatch(new Event('compositionend', { bubbles: true }));
  await wait(249);
  expect(remote).not.toHaveBeenCalled();
  await wait(1);
  expect(remote).toHaveBeenCalledWith('请检查数据库', expect.anything());
  expect(container.querySelector('.cb-ghost-mirror-suffix')?.textContent).toBe('连接');
  await dispatch(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }));
  expect(draft()).toBe('private line\n请检查数据库连接');
  await wait(500);
  expect(remote).toHaveBeenCalledOnce();
});

it('cancels stale phrase requests and leaves native edits and local suggestions intact', async () => {
  const remote = vi.spyOn(api, 'completePhrase');
  let finish!: (value: { suffix: string }) => void;
  remote.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }));
  const { input, predict, draft } = await mount('deepseek-flash');
  vi.useFakeTimers();
  const wait = () => act(async () => { await vi.advanceTimersByTimeAsync(300); });
  await input('hel');
  await wait();
  expect(remote).not.toHaveBeenCalled();
  predict.mockResolvedValue({ suffix: null, confidence: 0 });
  await input('Please check ');
  await wait();
  expect(remote).toHaveBeenCalledOnce();
  await input('Please check again');
  expect(remote.mock.calls[0]![1].aborted).toBe(true);
  await act(async () => finish({ suffix: 'stale' }));
  expect(container.querySelector('.cb-ghost-mirror-suffix')).toBeNull();
  remote.mockResolvedValue({ suffix: ' later' });
  await wait();
  await act(async () => container.querySelector<HTMLElement>('.cb-ghost-mirror-suffix')!.click());
  expect(draft()).toBe('Please check again later');
});

it('keeps remote prediction off by default', async () => {
  const remote = vi.spyOn(api, 'completePhrase');
  const { input, predict } = await mount();
  vi.useFakeTimers();
  predict.mockResolvedValue({ suffix: null, confidence: 0 });
  await input('请检查数据库');
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  expect(remote).not.toHaveBeenCalled();
});

it('respects the per-browser opt-out even when the site has a provider', async () => {
  const remote = vi.spyOn(api, 'completePhrase');
  const { input, predict } = await mount('deepseek-flash');
  predict.mockResolvedValue({ suffix: null, confidence: 0 });
  vi.useFakeTimers();
  await act(async () => setPhrasePreference('alice@laptop', false));
  await input('请检查数据库');
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  await act(async () => setPhrasePreference('alice@laptop', true));
  await act(async () => { await vi.advanceTimersByTimeAsync(500); });
  expect(remote).not.toHaveBeenCalled();
});

it('stages device uploads as immutable Share Server attachments and inserts file:/// workspace links without uploading', async () => {
  const uploadWs = vi.spyOn(api, 'apiUploadWorkspaceFile');
  const uploadBlob = vi.spyOn(api, 'apiUploadBlob').mockResolvedValue({
    name: 'copy.bin',
    uri: `/api/v1/blobs/${'c'.repeat(64)}`,
    path: 'copy.bin',
    size: '3 B',
    kind: 'binary',
    isText: false,
    sha256: 'c'.repeat(64),
    mediaType: 'application/octet-stream',
    sizeBytes: 3,
  });

  vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: null, confidence: 0 });
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{
        viewer: 'alice@laptop',
        identities: INITIAL_IDENTITIES,
        projects: INITIAL_PROJECTS,
        threads: [thread],
        filesByThread: {
          [thread.id]: [
            { path: 'bin/dump file.bin', content: '', sizeBytes: 16, isBinary: true, tooLarge: false, contentLoaded: false, updatedAt: '10:00', etag: '"bin-v1"' },
          ],
        },
      }}>
        <Composer thread={thread} />
        <Draft />
      </StudioProvider>
    </I18nProvider>,
  ));

  // Selecting a device file in Composer stages an immutable blob attachment (never workspace PUT).
  const copyInput = container.querySelector<HTMLInputElement>('[data-testid="composer-attach-copy-input"]')!;
  const copyFile = new File(['abc'], 'copy.bin', { type: 'application/octet-stream' });
  Object.defineProperty(copyInput, 'files', { value: [copyFile], configurable: true });
  await act(async () => { copyInput.dispatchEvent(new Event('change', { bubbles: true })); });
  expect(uploadBlob).toHaveBeenCalledWith(
    copyFile,
    thread.id,
    expect.objectContaining({ onProgress: expect.any(Function) }),
  );
  expect(uploadWs).not.toHaveBeenCalled();
  expect(container.querySelector('.cb-composer-atts')?.textContent).toContain('copy.bin');

  // Insert workspace link popover inserts encoded `file:///` link with zero Share Server or workspace uploads.
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[aria-label="插入工作区链接"]')!.click();
  });
  const wsOption = container.querySelector<HTMLButtonElement>('.cb-attach-option')!;
  expect(wsOption.textContent).toContain('bin/dump file.bin');
  await act(async () => { wsOption.click(); });
  expect(container.querySelector('output')!.textContent).toContain('file:///bin/dump%20file.bin');
  expect(uploadBlob).toHaveBeenCalledTimes(1);
  expect(uploadWs).not.toHaveBeenCalled();
});

it('renders a taller default textarea above a VS Code-style bottom bar with an icon-only paper-plane send button', async () => {
  const { el, input, draft } = await mount();

  expect(el.getAttribute('rows')).toBe('3');
  expect(el.style.height).toBe('80px');

  const editorRow = container.querySelector<HTMLElement>('.cb-composer-input-row')!;
  const bottomBar = container.querySelector<HTMLElement>('[data-testid="composer-bottom-bar"]')!;
  expect(editorRow).toBeTruthy();
  expect(bottomBar).toBeTruthy();
  expect(Boolean(editorRow.compareDocumentPosition(bottomBar) & Node.DOCUMENT_POSITION_FOLLOWING)).toBe(true);
  expect(editorRow.querySelector('.cb-composer-tools')).toBeNull();
  expect(bottomBar.querySelector('.cb-composer-tools')).toBeTruthy();

  const sendBtn = bottomBar.querySelector<HTMLButtonElement>('.cb-composer-send-btn')!;
  expect(sendBtn).toBeTruthy();
  expect(sendBtn.classList.contains('cds--btn--icon-only')).toBe(true);
  expect(sendBtn.getAttribute('aria-label')).toBe('发送消息');
  expect(sendBtn.textContent).toBe('');
  expect(sendBtn.disabled).toBe(true);

  await input('Hello bottom bar');
  expect(draft()).toBe('Hello bottom bar');
  expect(sendBtn.disabled).toBe(false);
  await act(async () => { sendBtn.click(); });
  expect(draft()).toBe('');
  expect(el.value).toBe('');
  expect(sendBtn.disabled).toBe(true);
});

it('renders a clean reply target row without adjacent tag, @ on/off, or reply-to-quote switcher while routing wakes via whisper chips', async () => {
  function ReplyTrigger() {
    const actions = useStudioActions();
    return (
      <button
        type="button"
        data-testid="set-reply-target"
        onClick={() => actions.setReplyTarget(thread.id, { seq: 7, author: 'codex-5.3@laptop' })}
      >
        set
      </button>
    );
  }

  vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: null, confidence: 0 });
  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{
        viewer: 'alice@laptop', identities: INITIAL_IDENTITIES, projects: INITIAL_PROJECTS, threads: [thread],
      }}>
        <ReplyTrigger />
        <Composer thread={thread} />
      </StudioProvider>
    </I18nProvider>,
  ));

  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="set-reply-target"]')!.click();
  });

  const refRow = container.querySelector<HTMLElement>('.dl-refs-stack .dl-ref-row')!;
  expect(refRow).toBeTruthy();
  expect(refRow.querySelector('.cds--tag')).toBeNull();

  const refControls = refRow.querySelectorAll<HTMLButtonElement>('.cb-composer-ref-controls button');
  expect(refControls).toHaveLength(1);
  expect(refControls[0]!.getAttribute('aria-label')).toBe('取消回复对象');

  const whisperBar = container.querySelector<HTMLElement>('.cb-whisper-bar')!;
  expect(whisperBar).toBeTruthy();
  const codexWakeChip = Array.from(whisperBar.querySelectorAll<HTMLButtonElement>('button.cds--tag--operational'))
    .find((btn) => btn.textContent?.includes('codex-5.3'))!;
  expect(codexWakeChip).toBeTruthy();
  expect(codexWakeChip.textContent).toContain('×');

  await act(async () => { codexWakeChip.click(); });
  const skippedChip = Array.from(container.querySelectorAll<HTMLButtonElement>('.cb-whisper-bar button.cds--tag--operational'))
    .find((btn) => btn.textContent?.includes('codex-5.3'))!;
  expect(skippedChip.textContent).toContain('+');
});

it('renders inline image thumbnails and lightbox previews in Composer for staged image uploads and Markdown image syntax', async () => {
  const shaShot = 'a'.repeat(64);
  const shaBin = 'b'.repeat(64);
  let objSeq = 0;
  vi.spyOn(URL, 'createObjectURL').mockImplementation(() => `blob:composer-preview-${++objSeq}`);
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
  const dlSpy = vi.spyOn(api, 'apiDownloadBlob');
  vi.spyOn(api, 'apiUploadBlob').mockImplementation(async (file: File) => {
    const isPng = file.type === 'image/png';
    const sha = isPng ? shaShot : shaBin;
    return {
      name: file.name,
      uri: `/api/v1/blobs/${sha}`,
      path: file.name,
      size: '4 KB',
      kind: isPng ? 'image' : 'binary',
      isText: false,
      sha256: sha,
      mediaType: file.type,
      sizeBytes: file.size,
    };
  });

  const { el, input } = await mount();

  // Attach both an image file and a binary file.
  const copyInput = container.querySelector<HTMLInputElement>('[data-testid="composer-attach-copy-input"]')!;
  const pngFile = new File(['png-data'], 'screenshot.png', { type: 'image/png' });
  const binFile = new File(['bin-data'], 'payload.bin', { type: 'application/octet-stream' });
  Object.defineProperty(copyInput, 'files', { value: [pngFile, binFile], configurable: true });
  await act(async () => {
    copyInput.dispatchEvent(new Event('change', { bubbles: true }));
  });

  await vi.waitFor(() => {
    expect(container.querySelectorAll('img.cb-composer-image-thumb')).toHaveLength(1);
  });
  // Uses cached local File directly without redundant apiDownloadBlob round-trip.
  expect(dlSpy).not.toHaveBeenCalled();
  expect(container.querySelector('img.cb-composer-image-thumb')?.getAttribute('src')).toMatch(/^blob:composer-preview-/);
  // Non-image attachment stays as a DismissibleTag while image renders as a thumbnail card.
  expect(container.querySelector('.cb-composer-att-tags')?.textContent).toContain('payload.bin');
  expect(container.querySelector('.cb-composer-att-tags')?.textContent).not.toContain('screenshot.png');

  // Typing Markdown https:// image syntax adds a live thumbnail card while ignoring inline code.
  await input('See ![UI Mock](https://cdn.example.com/ui-mock.png) and `![code](https://cdn.example.com/ignore.png)`');
  const thumbs = Array.from(container.querySelectorAll<HTMLImageElement>('img.cb-composer-image-thumb'));
  expect(thumbs).toHaveLength(2);
  expect(thumbs[1]?.getAttribute('src')).toBe('https://cdn.example.com/ui-mock.png');

  // Focusing textarea keeps the live composer image strip visible.
  await act(async () => {
    el.focus();
  });
  expect(container.querySelectorAll('img.cb-composer-image-thumb')).toHaveLength(2);

  // Clicking the staged image thumbnail opens the Carbon Modal lightbox.
  const imgCardBtn = container.querySelector<HTMLButtonElement>('button.cb-composer-image-card')!;
  await act(async () => {
    imgCardBtn.click();
  });
  expect(document.body.querySelector('.cb-image-lightbox-img')?.getAttribute('src')).toMatch(/^blob:composer-preview-/);

  expect(document.querySelector('.cb-gallery-download')).toBeTruthy();
  await act(async () => {
    document.querySelector<HTMLButtonElement>('.cb-gallery-strip button:last-child')!.click();
  });
  const external = document.querySelector('.cb-image-lightbox-img');
  expect(external?.getAttribute('src')).toBe('https://cdn.example.com/ui-mock.png');
  expect(external?.getAttribute('referrerpolicy')).toBe('no-referrer');
  expect(document.querySelector('.cb-gallery-download')).toBeNull();
  expect(dlSpy).not.toHaveBeenCalled();

  // Close lightbox and remove the staged image via its corner remove button.
  const closeModalBtn = document.body.querySelector<HTMLButtonElement>('.cb-image-lightbox-modal .cds--modal-close')!;
  await act(async () => {
    closeModalBtn.click();
  });
  const removeImgBtn = container.querySelector<HTMLButtonElement>('button.cb-composer-image-remove')!;
  expect(removeImgBtn.getAttribute('aria-label')).toContain('screenshot.png');
  await act(async () => {
    removeImgBtn.click();
  });
  expect(container.querySelectorAll('img.cb-composer-image-thumb')).toHaveLength(1);
  expect(container.querySelector('img.cb-composer-image-thumb')?.getAttribute('src')).toBe('https://cdn.example.com/ui-mock.png');
});

it('releases the parent overlay when the previewed image disappears from the draft', async () => {
  const onOpenChange = vi.fn();
  root = createRoot(container);
  const render = (draftText: string) => act(async () => root.render(
    <I18nProvider>
      <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES }}>
        <ComposerAttachments
          attachments={[]}
          draftText={draftText}
          threadId={null}
          onRemoveAttachment={() => {}}
          onLightboxOpenChange={onOpenChange}
        />
      </StudioProvider>
    </I18nProvider>,
  ));

  const draft = '![Preview](https://example.org/preview.png)';
  await render(draft);
  await click('.cb-composer-image-card');
  expect(onOpenChange).toHaveBeenCalledWith(true);
  await render('');
  expect(document.querySelector('.cb-image-lightbox-modal')).toBeNull();
  expect(onOpenChange.mock.calls).toEqual([[true], [false]]);

  await render(draft);
  expect(document.querySelector('.cb-image-lightbox-modal')).toBeNull();
});

it('renders inline image previews and stacked lightbox inside NewThreadModal without closing the modal', async () => {
  const shaNt = 'e'.repeat(64);
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:new-thread-preview-1');
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
  vi.spyOn(api, 'apiUploadBlob').mockResolvedValue({
    name: 'wireframe.png',
    uri: `/api/v1/blobs/${shaNt}`,
    path: 'wireframe.png',
    size: '8 KB',
    kind: 'image',
    isText: false,
    sha256: shaNt,
    mediaType: 'image/png',
    sizeBytes: 8192,
  });

  function NewThreadHarness() {
    const actions = useStudioActions();
    return (
      <>
        <button id="open-nt" type="button" onClick={() => actions.openNewThreadModal()}>
          Open
        </button>
        <NewThreadModal />
      </>
    );
  }

  root = createRoot(container);
  await act(async () =>
    root.render(
      <I18nProvider>
        <StudioProvider initialBootstrap={{ viewer: 'alice@laptop', identities: INITIAL_IDENTITIES }}>
          <NewThreadHarness />
        </StudioProvider>
      </I18nProvider>,
    ),
  );

  await act(async () => {
    container.querySelector<HTMLButtonElement>('#open-nt')!.click();
  });

  const fileInput = document.querySelector<HTMLInputElement>('[data-testid="new-thread-attach-copy-input"]')!;
  const pngFile = new File(['nt-png'], 'wireframe.png', { type: 'image/png' });
  Object.defineProperty(fileInput, 'files', { value: [pngFile], configurable: true });
  await act(async () => {
    fileInput.dispatchEvent(new Event('change', { bubbles: true }));
  });

  await vi.waitFor(() => {
    expect(document.querySelectorAll('img.cb-composer-image-thumb')).toHaveLength(1);
  });

  const promptEl = document.querySelector<HTMLTextAreaElement>('#new-thread-prompt-input')!;
  await act(async () => {
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(
      promptEl,
      'Design ref ![Spec](https://cdn.example.com/spec.webp)',
    );
    promptEl.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText' }));
  });

  expect(document.querySelectorAll('img.cb-composer-image-thumb')).toHaveLength(2);

  // Open and close lightbox inside NewThreadModal without triggering draft exit confirmation.
  const thumbBtn = document.querySelector<HTMLButtonElement>('button.cb-composer-image-card')!;
  await act(async () => {
    thumbBtn.click();
  });
  expect(document.body.querySelector('.cb-image-lightbox-img')?.getAttribute('src')).toBe('blob:new-thread-preview-1');

  const closeLightboxBtn = document.body.querySelector<HTMLButtonElement>('.cb-image-lightbox-modal .cds--modal-close')!;
  await act(async () => {
    closeLightboxBtn.click();
  });
  expect(document.querySelector('[data-testid="new-thread-floating-modal"]')).toBeTruthy();
  expect(document.querySelector('[data-testid="new-thread-draft-confirm-modal"]')).toBeNull();
});

it('renders a Carbon progress bar while uploading attachments in Composer and clears it on completion', async () => {
  let emitProgress: ((p: api.UploadProgress) => void) | undefined;
  let resolveUpload!: (att: {
    name: string;
    uri: string;
    path: string;
    size: string;
    kind: 'binary';
    isText: false;
    sha256: string;
    mediaType: string;
    sizeBytes: number;
  }) => void;

  vi.spyOn(api, 'apiUploadBlob').mockImplementation((_file, _threadId, options) => {
    emitProgress = options?.onProgress;
    return new Promise((resolve) => {
      resolveUpload = resolve;
    });
  });

  await mount();
  const copyInput = container.querySelector<HTMLInputElement>('[data-testid="composer-attach-copy-input"]')!;
  const file = new File([new Uint8Array(2048)], 'dataset.tar', { type: 'application/x-tar' });
  Object.defineProperty(copyInput, 'files', { value: [file], configurable: true });

  await act(async () => {
    copyInput.dispatchEvent(new Event('change', { bubbles: true }));
  });

  const progressBox = container.querySelector('[data-testid="composer-upload-progress"]');
  expect(progressBox).not.toBeNull();
  expect(progressBox?.textContent).toContain('dataset.tar');
  const bar = progressBox?.querySelector('[role="progressbar"]');
  expect(bar?.getAttribute('aria-valuenow')).toBeNull();

  await act(async () => {
    emitProgress?.({ phase: 'uploading', loaded: 1024, total: 2048, percent: 50 });
  });
  expect(bar?.getAttribute('aria-valuenow')).toBe('50');
  expect(progressBox?.textContent).toContain('50%');

  await act(async () => {
    resolveUpload({
      name: 'dataset.tar',
      uri: `/api/v1/blobs/${'f'.repeat(64)}`,
      path: 'dataset.tar',
      size: '2.0 KB',
      kind: 'binary',
      isText: false,
      sha256: 'f'.repeat(64),
      mediaType: 'application/x-tar',
      sizeBytes: 2048,
    });
  });
  expect(container.querySelector('[data-testid="composer-upload-progress"]')).toBeNull();
});

async function setViewportWidth(width: number) {
  Object.defineProperty(window, 'innerWidth', { configurable: true, writable: true, value: width });
  await act(async () => {
    window.dispatchEvent(new Event('resize'));
  });
}

async function mountComposerShell(initialWidth: number, hasNewer = false) {
  const jumpLatest = vi.fn();
  await setViewportWidth(initialWidth);
  vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: null, confidence: 0 });
  const scrollState = { scrollHeight: 2800, clientHeight: 700, scrollTop: 2100 };

  const scrollToSpy = vi.fn((arg?: ScrollToOptions | number, y?: number) => {
    const next = typeof arg === 'number' ? (y ?? arg) : (arg?.top ?? scrollState.scrollTop);
    scrollState.scrollTop = next;
  });

  function Shell() {
    const actions = useStudioActions();
    const { registerCenterContainer, registerScrollContainer } = useStudioDom();
    return (
      <div ref={registerCenterContainer} className="gl-center">
        <div
          ref={(el) => {
            registerScrollContainer(el);
            if (!el) return;
            Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => scrollState.scrollHeight });
            Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => scrollState.clientHeight });
            Object.defineProperty(el, 'scrollTop', {
              configurable: true,
              get: () => scrollState.scrollTop,
              set: (v: number) => { scrollState.scrollTop = v; },
            });
            el.scrollTo = ((arg?: ScrollToOptions | number, y?: number) => {
              scrollToSpy(arg, y);
              el.dispatchEvent(new Event('scroll'));
            }) as typeof el.scrollTo;
          }}
          className="gl-scroll has-docked-composer"
          data-testid="mobile-scroller"
        />
        <button
          type="button"
          data-testid="trigger-reply-target"
          onClick={() => actions.setReplyTarget(thread.id, { seq: 7, author: 'codex-5.3@laptop' })}
        >
          reply
        </button>
        <button
          type="button"
          data-testid="trigger-chain-mode"
          onClick={() => actions.setThreadFocusSeq(7)}
        >
          chain
        </button>
        <button type="button" data-testid="open-console" onClick={() => {
          actions.openThread(thread.id);
          actions.setSiteConsoleOpen(true);
        }}>console</button>
        <SiteConsoleModal />
        <Composer thread={thread} navigation={{ hasNewer, jumpLatest }} />
        <Draft />
      </div>
    );
  }

  root = createRoot(container);
  await act(async () => root.render(
    <I18nProvider>
      <StudioDomProvider>
        <StudioProvider initialBootstrap={{
          viewer: 'alice@laptop',
          identities: INITIAL_IDENTITIES,
          projects: INITIAL_PROJECTS,
          threads: [thread],
        }}>
          <Shell />
        </StudioProvider>
      </StudioDomProvider>
    </I18nProvider>,
  ));

  const scroller = container.querySelector<HTMLElement>('[data-testid="mobile-scroller"]')!;
  const center = container.querySelector<HTMLElement>('.gl-center')!;
  const wrap = () => container.querySelector<HTMLElement>('.dl-composer-wrap')!;
  const inner = () => container.querySelector<HTMLElement>('.cb-composer-inner')!;
  const restoreBtn = () => container.querySelector<HTMLButtonElement>('[data-testid="composer-restore-btn"]')!;
  const jumpBtn = () => container.querySelector<HTMLButtonElement>('[data-testid="composer-jump-btn"]')!;
  const jumpSlot = () => container.querySelector<HTMLElement>('.cb-composer-jump-slot')!;
  const textarea = () => container.querySelector<HTMLTextAreaElement>('[data-composer-input]')!;

  const scrollToPos = async (nextTop: number) => {
    scrollState.scrollTop = nextTop;
    await act(async () => {
      scroller.dispatchEvent(new Event('scroll'));
    });
  };

  return { jumpLatest, scroller, center, wrap, inner, restoreBtn, jumpBtn, jumpSlot, textarea, scrollState, scrollToPos, scrollToSpy };
}

it('auto-collapses the composer on large mobile scroll, restores via button, and re-opens/focuses on repeated reply to the same post', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { center, wrap, inner, restoreBtn, textarea, scrollToPos } = await mountComposerShell(390);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(restoreBtn().tabIndex).toBe(-1);

    // Small scroll (< 196px threshold for 700px viewport) keeps composer expanded.
    await scrollToPos(2010);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // Large continuous scroll collapses the composer.
    await scrollToPos(1780);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
    expect(inner().hasAttribute('inert')).toBe(true);
    expect(inner().getAttribute('aria-hidden')).toBe('true');
    expect(restoreBtn().tabIndex).toBe(0);
    expect(restoreBtn().textContent).toBe('展开');
    expect(restoreBtn().getAttribute('aria-label')).toBe('展开输入框');
    expect(restoreBtn().querySelector('.cb-composer-restore-dot')).toBeNull();
    expect(center.style.getPropertyValue('--cb-composer-height')).toBe('64px');

    // Clicking the restore button brings the composer back immediately (no timeout lockout).
    await act(async () => { restoreBtn().click(); });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(restoreBtn().tabIndex).toBe(-1);

    // Reply to #7, write a draft, blur, then scroll to collapse.
    const replyBtn = container.querySelector<HTMLButtonElement>('[data-testid="trigger-reply-target"]')!;
    await act(async () => { replyBtn.click(); });
    expect(document.activeElement).toBe(textarea());

    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea(), 'Draft note');
    await act(async () => {
      textarea().dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText' }));
    });
    await scrollToPos(1500);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
    expect(inner().hasAttribute('inert')).toBe(true);
    expect(document.activeElement).not.toBe(textarea());
    expect(restoreBtn().textContent).toBe('展开');
    expect(restoreBtn().getAttribute('aria-label')).toBe('继续输入');
    expect(restoreBtn().querySelector('.cb-composer-restore-dot')).not.toBeNull();
    expect(textarea().value).toBe('Draft note');

    // Clicking reply on the SAME post #7 again restores the composer, preserves the draft, and focuses the textarea.
    await act(async () => { replyBtn.click(); });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(textarea().value).toBe('Draft note');
    expect(document.activeElement).toBe(textarea());
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('ignores cross-screen and delayed programmatic jumps with unchanged height, then collapses on immediate manual scroll', async () => {
  vi.useFakeTimers();
  const prevWidth = window.innerWidth;
  try {
    const { scroller, wrap, scrollState, scrollToPos } = await mountComposerShell(390);

    // 1. Cross-screen programmatic jump with UNCHANGED scrollHeight (2800 -> 2800) does not collapse.
    await act(async () => {
      runProgrammaticScroll(scroller, () => {
        scrollState.scrollTop = 400;
      });
      scroller.dispatchEvent(new Event('scroll'));
    });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // 2. Manual scroll immediately after the jump (16ms later, no cooldown lockout) collapses.
    await act(async () => { vi.advanceTimersByTime(16); });
    await scrollToPos(150);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);

    // Restore for delayed-jump test.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="composer-restore-btn"]')!.click();
    });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // 3. Delayed programmatic jump (> 1200ms after trigger, simulating async pagination + jumpToPostInMain)
    //    with unchanged scrollHeight does not collapse.
    await act(async () => { vi.advanceTimersByTime(1200); });
    await act(async () => {
      runProgrammaticScroll(scroller, () => {
        scrollState.scrollTop = 1800;
        scroller.dispatchEvent(new Event('scroll'));
      });
      // Browser may also dispatch an async follow-up scroll at the jumped coordinate.
      scroller.dispatchEvent(new Event('scroll'));
    });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // 4. Smooth programmatic scroll ignores intermediate animation frames, then manual scroll after arrival collapses.
    await act(async () => {
      runProgrammaticScroll(
        scroller,
        () => {
          // Simulate browser smooth scroll starting at 1800 toward 2100 without instant jump.
        },
        { smooth: true, targetTop: 2100 },
      );
    });
    await act(async () => { vi.advanceTimersByTime(16); });
    await scrollToPos(1950);
    await act(async () => { vi.advanceTimersByTime(16); });
    await scrollToPos(2100);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // Manual scroll right after smooth arrival collapses cleanly.
    await act(async () => { vi.advanceTimersByTime(16); });
    await scrollToPos(1850);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('does not collapse when ThreadTimeline performs an internal jumpToPostInMain with unchanged scrollHeight, then collapses on immediate manual scroll', async () => {
  const prevWidth = window.innerWidth;
  await setViewportWidth(390);
  vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: null, confidence: 0 });
  const scrollState = { scrollHeight: 2800, clientHeight: 700, scrollTop: 2100 };
  const hold = {
    ...INITIAL_EXECUTION_HOLDS[0]!,
    threadId: thread.id,
    triggerPostSeq: 1,
    status: 'pending' as const,
  };

  try {
    function TimelineComposerShell() {
      const { registerCenterContainer, registerScrollContainer } = useStudioDom();
      return (
        <div ref={registerCenterContainer} className="gl-center">
          <div
            ref={(el) => {
              registerScrollContainer(el);
              if (!el) return;
              Object.defineProperty(el, 'scrollHeight', { configurable: true, get: () => scrollState.scrollHeight });
              Object.defineProperty(el, 'clientHeight', { configurable: true, get: () => scrollState.clientHeight });
              Object.defineProperty(el, 'scrollTop', {
                configurable: true,
                get: () => scrollState.scrollTop,
                set: (v: number) => { scrollState.scrollTop = v; },
              });
              el.scrollTo = ((arg?: ScrollToOptions | number, y?: number) => {
                const next = typeof arg === 'number' ? (y ?? arg) : (arg?.top ?? scrollState.scrollTop);
                scrollState.scrollTop = next;
                el.dispatchEvent(new Event('scroll'));
              }) as typeof el.scrollTo;
            }}
            className="gl-scroll has-docked-composer"
            data-testid="timeline-mobile-scroller"
          >
            <ThreadTimeline thread={thread} />
          </div>
          <Composer thread={thread} />
        </div>
      );
    }

    root = createRoot(container);
    await act(async () => root.render(
      <I18nProvider>
        <StudioDomProvider>
          <StudioProvider initialBootstrap={{
            viewer: 'alice@laptop',
            identities: INITIAL_IDENTITIES,
            projects: INITIAL_PROJECTS,
            threads: [thread],
            executionHolds: [hold],
          }}>
            <TimelineComposerShell />
          </StudioProvider>
        </StudioDomProvider>
      </I18nProvider>,
    ));

    const scroller = container.querySelector<HTMLElement>('[data-testid="timeline-mobile-scroller"]')!;
    const wrap = () => container.querySelector<HTMLElement>('.dl-composer-wrap')!;
    const jumpBtn = container.querySelector<HTMLButtonElement>('.cb-gate-jump-btn')!;
    expect(jumpBtn).toBeTruthy();

    // Clicking the gate jump strip invokes ThreadTimeline's internal jumpToPostInMain directly.
    await act(async () => { jumpBtn.click(); });
    expect(scrollState.scrollTop).toBe(0);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // Manual scroll immediately following the internal jump collapses the composer.
    scrollState.scrollTop = 260;
    await act(async () => { scroller.dispatchEvent(new Event('scroll')); });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('keeps a focused desktop editor open during reading and resumes at the caret on typing', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { inner, textarea, scrollToPos } = await mountComposerShell(1280);
    const editor = textarea();
    await act(async () => {
      editor.focus();
      Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(editor, 'abcd');
      editor.dispatchEvent(new InputEvent('input', { bubbles: true }));
      editor.setSelectionRange(2, 2);
    });
    await scrollToPos(1600);
    expect(document.activeElement).toBe(editor);
    expect(inner().hasAttribute('inert')).toBe(false);

    await act(async () => { editor.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true })); });
    expect(document.activeElement).not.toBe(editor);
    await scrollToPos(1100);
    expect(inner().hasAttribute('inert')).toBe(true);
    const key = new KeyboardEvent('keydown', { key: 'X', shiftKey: true, bubbles: true, cancelable: true });
    await act(async () => {
      document.body.dispatchEvent(key);
      // Focus must change before the browser runs the default text insertion.
      expect(document.activeElement).toBe(editor);
      expect(key.defaultPrevented).toBe(false);
    });
    expect(editor.selectionStart).toBe(2);
    expect(editor.value).toBe('abcd');
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('leaves shortcuts, navigation, other controls and visible dialogs alone, then accepts an IME start', async () => {
  const prevWidth = window.innerWidth;
  const search = document.body.appendChild(document.createElement('input'));
  const dialog = document.createElement('div');
  dialog.setAttribute('aria-modal', 'true');
  const press = (key: string, options: KeyboardEventInit = {}) =>
    document.activeElement!.dispatchEvent(new KeyboardEvent('keydown', { key, bubbles: true, ...options }));
  try {
    const { inner, textarea, scrollToPos } = await mountComposerShell(1280);
    await scrollToPos(1500);
    await act(async () => {
      press(' ');
      press('ArrowUp');
      press('Enter');
      press('k', { ctrlKey: true });
      press('a', { altKey: true });
      press('c', { metaKey: true });
      expect(inner().hasAttribute('inert')).toBe(true);
      search.focus();
      press('x');
      expect(document.activeElement).toBe(search);
      search.blur();
      document.body.appendChild(dialog);
      press('a');
      expect(inner().hasAttribute('inert')).toBe(true);
      dialog.style.visibility = 'hidden';
      press('Process');
    });
    expect(document.activeElement).toBe(textarea());
  } finally {
    dialog.remove();
    search.remove();
    await setViewportWidth(prevWidth);
  }
});

it('rechecks the same modal when its ancestor is hidden and shown again', async () => {
  const prevWidth = window.innerWidth;
  const host = document.body.appendChild(document.createElement('div'));
  const dialog = host.appendChild(document.createElement('div'));
  dialog.setAttribute('aria-modal', 'true');
  const type = () => act(async () => {
    document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true }));
  });
  try {
    const { inner, textarea, scrollToPos } = await mountComposerShell(1280);
    await scrollToPos(1500);
    await type();
    expect(inner().hasAttribute('inert')).toBe(true);

    host.style.display = 'none';
    await type();
    expect(document.activeElement).toBe(textarea());
    await act(async () => { textarea().blur(); });
    await scrollToPos(1100);
    expect(inner().hasAttribute('inert')).toBe(true);

    host.style.display = '';
    await type();
    expect(inner().hasAttribute('inert')).toBe(true);
    expect(document.activeElement).not.toBe(textarea());
  } finally {
    host.remove();
    await setViewportWidth(prevWidth);
  }
});

it('opens and focuses a collapsed editor from the site console without changing the draft', async () => {
  const prevUrl = window.location.href
  const prevWidth = window.innerWidth;
  try {
    const { inner, textarea, scrollToPos } = await mountComposerShell(1280);
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea(), 'Keep me');
    await act(async () => { textarea().dispatchEvent(new InputEvent('input', { bubbles: true })); });
    await scrollToPos(1500);
    await act(async () => { container.querySelector<HTMLButtonElement>('[data-testid="open-console"]')!.click(); });
    expect(inner().hasAttribute('inert')).toBe(true);
    const open = Array.from(document.querySelectorAll('button')).find(btn => btn.textContent?.trim() === '打开编辑器');
    expect(open).toBeDefined();
    await act(async () => { open!.click(); });
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(document.activeElement).toBe(textarea());
    expect(textarea().value).toBe('Keep me');
  } finally {
    window.history.replaceState(null, '', prevUrl);
    await setViewportWidth(prevWidth);
  }
});

it('keeps the mobile keyboard closed on tap and focuses on keyboard activation', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { restoreBtn, textarea, scrollToPos, inner } = await mountComposerShell(390);
    await scrollToPos(1500);
    await act(async () => { document.body.dispatchEvent(new KeyboardEvent('keydown', { key: 'a', bubbles: true })); });
    expect(inner().hasAttribute('inert')).toBe(true);
    await act(async () => {
      restoreBtn().dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(document.activeElement).not.toBe(textarea());
    await scrollToPos(1100);
    expect(inner().hasAttribute('inert')).toBe(true);
    await act(async () => { restoreBtn().click(); });
    expect(document.activeElement).toBe(textarea());
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('shows a desktop draft preview and jump button, and focuses the full editor on click', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { wrap, textarea, restoreBtn, jumpBtn, scrollToPos } = await mountComposerShell(1280);
    const draft = 'First line\nSecond line';
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')!.set!.call(textarea(), draft);
    await act(async () => { textarea().dispatchEvent(new InputEvent('input', { bubbles: true })); });
    await scrollToPos(1500);
    expect(wrap().classList.contains('is-desktop-collapsed')).toBe(true);
    expect(restoreBtn().textContent).toBe(draft);
    expect(jumpBtn().dataset.destination).toBe('top');
    await act(async () => {
      restoreBtn().dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(document.activeElement).toBe(textarea());
    expect(textarea().value).toBe(draft);
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('does not auto-collapse while the mobile virtual keyboard is open, and defers to chain mode', async () => {
  const prevWidth = window.innerWidth;
  try {
    // Mobile viewport with virtual keyboard open does not auto-collapse
    const mobile = await mountComposerShell(390);
    document.documentElement.setAttribute('data-vv-keyboard', 'true');
    await mobile.scrollToPos(1600);
    expect(mobile.wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    document.documentElement.removeAttribute('data-vv-keyboard');

    // Large scroll now collapses
    await mobile.scrollToPos(1300);
    expect(mobile.wrap().classList.contains('is-mobile-collapsed')).toBe(true);

    // Entering chain mode hides the restore dock in favor of the chain exit dock
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="trigger-chain-mode"]')!.click();
    });
    expect(mobile.wrap().classList.contains('is-chain-mode')).toBe(true);
    expect(mobile.wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(mobile.restoreBtn().tabIndex).toBe(-1);
  } finally {
    document.documentElement.removeAttribute('data-vv-keyboard');
    await setViewportWidth(prevWidth);
  }
});

it('consumes composer focus requests once across thread switches while still focusing on reply-from-chain', async () => {
  const other = INITIAL_THREADS.find((t) => t.id === 'th-58')!;
  vi.spyOn(api, 'completeWordPrediction').mockResolvedValue({ suffix: null, confidence: 0 });

  function DualThreadShell({ active }: { active: typeof thread }) {
    const actions = useStudioActions();
    return (
      <>
        <button
          type="button"
          data-testid="dual-reply-btn"
          onClick={() => actions.setReplyTarget(active.id, { seq: 7, author: 'codex-5.3@laptop' })}
        >
          reply
        </button>
        <button
          type="button"
          data-testid="dual-enter-chain-btn"
          onClick={() => actions.setThreadFocusSeq(7)}
        >
          chain
        </button>
        <button
          type="button"
          data-testid="dual-reply-from-chain-btn"
          onClick={() => {
            actions.setReplyTarget(active.id, { seq: 7, author: 'codex-5.3@laptop' });
            actions.setThreadFocusSeq(null);
          }}
        >
          reply-from-chain
        </button>
        <Composer key={active.id} thread={active} />
      </>
    );
  }

  root = createRoot(container);
  const renderActive = (active: typeof thread) =>
    act(async () =>
      root.render(
        <I18nProvider>
          <StudioProvider
            initialBootstrap={{
              viewer: 'alice@laptop',
              identities: INITIAL_IDENTITIES,
              projects: INITIAL_PROJECTS,
              threads: [thread, other],
            }}
          >
            <DualThreadShell active={active} />
          </StudioProvider>
        </I18nProvider>,
      ),
    );

  await renderActive(thread);
  const textarea = () => container.querySelector<HTMLTextAreaElement>('[data-composer-input]')!;

  // 1. Reply in thread A -> focuses A's textarea.
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="dual-reply-btn"]')!.click();
  });
  expect(document.activeElement).toBe(textarea());

  // 2. Cancel reply target in thread A (blurring textarea as well).
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[aria-label="取消回复对象"]')!.click();
    textarea().blur();
  });
  expect(document.activeElement).not.toBe(textarea());

  // 3. Switch to thread B and back to thread A (remounting Composer with key={active.id}):
  //    historical consumed focus request must NOT steal focus.
  await renderActive(other);
  await renderActive(thread);
  expect(document.activeElement).not.toBe(textarea());

  // 4. Enter reply chain in A and click reply-from-chain -> exits chain and focuses A's textarea once.
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="dual-enter-chain-btn"]')!.click();
  });
  await act(async () => {
    container.querySelector<HTMLButtonElement>('[data-testid="dual-reply-from-chain-btn"]')!.click();
  });
  expect(document.activeElement).toBe(textarea());

  // 5. Switch to B and back to A again -> consumed reply-from-chain request must NOT re-focus.
  await act(async () => {
    textarea().blur();
  });
  await renderActive(other);
  await renderActive(thread);
  expect(document.activeElement).not.toBe(textarea());
});

it('follows manual direction and reverses the collapsed composer button at the top and live bottom', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { textarea, scroller, wrap, restoreBtn, jumpBtn, jumpSlot, scrollState, scrollToPos, scrollToSpy } =
      await mountComposerShell(390);

    // While expanded, both island controls are non-tabbable.
    expect(restoreBtn().tabIndex).toBe(-1);
    expect(jumpBtn().tabIndex).toBe(-1);
    expect(jumpSlot().classList.contains('is-hidden')).toBe(true);

    // Programmatic scroll-to-top (e.g. from double-clicking Topbar) while expanded must not collapse composer.
    await act(async () => {
      scrollElementToTop(scroller);
    });
    expect(scrollState.scrollTop).toBe(0);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);

    // Preserve direction on the very frame that collapses the composer.
    await scrollToPos(320);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
    expect(container.querySelector('.cb-composer-restore-island')).not.toBeNull();
    expect(restoreBtn().tabIndex).toBe(0);
    expect(jumpBtn().tabIndex).toBe(0);
    expect(jumpBtn().getAttribute('aria-label')).toBe('跳至最新');
    await scrollToPos(315);
    expect(jumpBtn().dataset.destination).toBe('latest');
    await scrollToPos(310);
    expect(jumpBtn().getAttribute('aria-label')).toBe('回到顶部');
    await scrollToPos(340);
    expect(jumpBtn().dataset.destination).toBe('latest');
    await scrollToPos(300);
    expect(jumpBtn().dataset.destination).toBe('top');
    expect(jumpSlot().classList.contains('is-hidden')).toBe(false);
    expect(jumpSlot().getAttribute('aria-hidden')).toBe('false');

    // Clicking the circular scroll-to-top button smoothly jumps to top: 0 and keeps the composer collapsed.
    scrollToSpy.mockClear();
    await act(async () => {
      jumpBtn().click();
    });
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 0, behavior: 'smooth' }, undefined);
    expect(scrollState.scrollTop).toBe(0);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
    expect(jumpSlot().getAttribute('aria-hidden')).toBe('false');
    expect(jumpBtn().tabIndex).toBe(0);
    expect(restoreBtn().tabIndex).toBe(0);
    expect(jumpBtn().getAttribute('aria-label')).toBe('跳至最新');
    // Reaching the live bottom manually leaves the composer collapsed.
    await scrollToPos(2100);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(true);
    expect(document.activeElement).not.toBe(textarea());
    expect(jumpBtn().dataset.destination).toBe('top');
    scrollState.scrollHeight = scrollState.clientHeight;
    await scrollToPos(0);
    expect(jumpBtn().tabIndex).toBe(-1);
    scrollState.scrollHeight = 2800;
    await scrollToPos(120);
    expect(jumpBtn().tabIndex).toBe(0);

    // Entering chain mode hides both controls.
    await act(async () => {
      container.querySelector<HTMLButtonElement>('[data-testid="trigger-chain-mode"]')!.click();
    });
    expect(restoreBtn().tabIndex).toBe(-1);
    expect(jumpBtn().tabIndex).toBe(-1);
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('expands without focusing the input when tapping jump to latest', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { wrap, inner, textarea, jumpBtn, jumpLatest, scrollToPos } = await mountComposerShell(390);
    await scrollToPos(0);
    expect(jumpBtn().dataset.destination).toBe('latest');
    await act(async () => {
      jumpBtn().dispatchEvent(new MouseEvent('click', { bubbles: true, detail: 1 }));
    });
    expect(jumpLatest).toHaveBeenCalledTimes(1);
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(inner().hasAttribute('inert')).toBe(false);
    expect(document.activeElement).not.toBe(textarea());
    expect(jumpBtn().tabIndex).toBe(-1);
  } finally {
    await setViewportWidth(prevWidth);
  }
});

it('restores keyboard focus when jumping to the latest messages from a historical window', async () => {
  const prevWidth = window.innerWidth;
  try {
    const { jumpBtn, jumpLatest, scrollToPos, scrollState, textarea, wrap } = await mountComposerShell(390, true);
    await scrollToPos(1600);
    await scrollToPos(2100);
    expect(jumpBtn().dataset.destination).toBe('latest');
    scrollState.scrollHeight = scrollState.clientHeight;
    await scrollToPos(0);
    expect(jumpBtn().tabIndex).toBe(0);
    await act(async () => { jumpBtn().click(); });
    expect(wrap().classList.contains('is-mobile-collapsed')).toBe(false);
    expect(document.activeElement).toBe(textarea());
    expect(jumpLatest).toHaveBeenCalledTimes(1);
  } finally {
    await setViewportWidth(prevWidth);
  }
});
