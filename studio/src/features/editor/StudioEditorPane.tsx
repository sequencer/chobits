import { CodeFontSizeContext } from '../../lib/codeBlockFontSize';
import { lazy, memo, Suspense, useCallback, useEffect, useMemo, useRef, useState, type CSSProperties } from 'react';
import { Button, InlineLoading, InlineNotification } from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { NoDataEmptyState } from '@carbon/ibm-products';
import '../../lib/carbonSetup';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-inline-loading.scss';
import '../../styles/carbon-modal.scss';
import { At, Book, ChevronDown, ChevronUp, Close, Code, Column, Compare, Copy, Download, FolderOpen, OpenPanelLeft, Pin, Renew, SplitScreen, TextWrap, Video, VolumeUp, ZoomIn, ZoomOut } from '@carbon/icons-react';
import { apiDownloadWorkspaceFile } from '../../api/httpClient';
import { formatServiceErrorMessage } from '../../api/studioHelpers';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { LETTERS, markWords } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, formatSize, parent } from '../../files/paths';
import { deriveWorkspaceGitRepos, utf8ByteLength } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { REPOSITORY_MESSAGES } from '../../i18n/repositoryMessages';
import { THREAD_MESSAGES } from '../../i18n/threadMessages';
import { resolveSafeMediaInfo, useMediaObjectUrl, type SafeMediaInfo } from '../../lib/mediaPreview';
import { computeEffectiveFileBrowserWidth, PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import { useSafeTimeout } from '../../lib/useTimers';
import { formatWorkspaceLink } from '../../lib/workspaceLink';
import type { Thread, WorkspaceFile } from '../../types/models';
import { copyToClipboard, downloadBlobFile, downloadTextFile } from './editorUtils';
import { FileBrowser } from './FileBrowser';
import { ActionOverflowMenu, FloatingContextMenu, menuAction, ToolBtn, type ContextMenuAction } from './FileTree';
import { GitBranchPopover } from './GitBranchPopover';
import { LanguagePicker, type LanguageOptionInfo } from './LanguagePicker';
import { LineCounts } from './LineCounts';
import type { CompareControls } from './MonacoCompareSurface';
import { appleKeyboard, useTextZoom, type TextZoomPinchOptions } from '../../lib/textZoom';
import './editor.scss';

const MonacoSurface = lazy(() =>
  import('./MonacoSurface').then((m) => ({ default: m.MonacoSurface })),
);
const MonacoCompareSurface = lazy(() =>
  import('./MonacoCompareSurface').then((m) => ({ default: m.MonacoCompareSurface })),
);

let cachedEditorLanguages: LanguageOptionInfo[] | null = null;
let loadingEditorLanguages: Promise<LanguageOptionInfo[]> | null = null;
const PLAINTEXT_ONLY: LanguageOptionInfo[] = [{ id: 'plaintext', name: 'Plain text' }];

function getCachedEditorLanguages(): readonly LanguageOptionInfo[] {
  return cachedEditorLanguages ?? PLAINTEXT_ONLY;
}

function loadEditorLanguagesAsync(): Promise<LanguageOptionInfo[]> {
  if (cachedEditorLanguages) return Promise.resolve(cachedEditorLanguages);
  return (loadingEditorLanguages ??= import('./highlighter').then((m) => {
    cachedEditorLanguages = m.listEditorLanguages();
    return cachedEditorLanguages;
  }));
}

const EDITOR_SUSPENSE_FALLBACK = <div className="cb-editor-surface cb-route-loading" aria-busy="true" />;

const DEFAULT_FONT_SIZE = 13;
const MIN_FONT_SIZE = 10;
const MAX_FONT_SIZE = 28;
const ZOOM_STORAGE_KEY = 'chobits.editorFontSize';
const EMPTY_FILES: WorkspaceFile[] = [];
const EMPTY_STRINGS: string[] = [];

type MarkdownViewMode = 'code' | 'split' | 'preview';

const WorkspaceMediaPreview = memo(function WorkspaceMediaPreview({
  threadId,
  file,
  media,
  byteSize,
  dark,
  backendConnected,
  downloading,
  onDownload,
}: {
  threadId: string;
  file: WorkspaceFile;
  media: SafeMediaInfo;
  byteSize: number;
  dark: boolean;
  backendConnected: boolean;
  downloading: boolean;
  onDownload: () => void;
}) {
  const { locale } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const tThread = useSliceT(THREAD_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const name = basename(file.path);
  const cacheKey = backendConnected
    ? `ws:${threadId}:${file.path}:${file.etag ?? file.updatedAt}:${media.mimeType}`
    : null;

  const loader = useCallback(
    () => apiDownloadWorkspaceFile(threadId, file.path),
    [file.path, threadId],
  );
  const formatErr = useCallback(
    (err: unknown) => formatServiceErrorMessage(err, locale),
    [locale],
  );

  const stream = useMemo(
    () =>
      backendConnected
        ? { source: 'ws' as const, threadId, path: file.path, version: file.etag ?? file.updatedAt }
        : null,
    [backendConnected, file.etag, file.path, file.updatedAt, threadId],
  );

  const { status, url, error, containerRef, loadNow, retry, onMediaError } = useMediaObjectUrl({
    cacheKey,
    mimeType: media.mimeType,
    enabled: backendConnected,
    fallbackUrl: null,
    sizeBytes: file.sizeBytes,
    lazy: false,
    stream,
    loader,
    formatError: formatErr,
  });

  return (
    <div
      ref={containerRef}
      className="cb-editor-media-panel"
      data-testid="editor-media-panel"
      data-media-kind={media.kind}
    >
      <div className="cb-editor-media-stage">
        {!backendConnected ? (
          <div className="cb-editor-media-state">
            <img className="cb-editor-binary-icon" src={iconUrl(fileIconName(name), dark)} alt="" />
            <p className="cb-editor-binary-hint">{t('nonTextFileHint')}</p>
          </div>
        ) : status === 'ready' && url ? (
          media.kind === 'image' ? (
            <img src={url} alt={name} className="cb-editor-media-image" onError={onMediaError} />
          ) : media.kind === 'audio' ? (
            <div className="cb-editor-media-audio-wrap">
              <div className="cb-editor-media-audio-head">
                <VolumeUp size={20} aria-hidden="true" />
                <span className="cb-att-name">{name}</span>
              </div>
              <audio controls preload="metadata" src={url} className="cb-editor-media-audio" aria-label={name} onError={onMediaError} />
            </div>
          ) : (
            <video controls preload="metadata" playsInline src={url} className="cb-editor-media-video" aria-label={name} onError={onMediaError} />
          )
        ) : status === 'deferred' ? (
          <div className="cb-editor-media-state">
            {media.kind === 'audio' ? (
              <VolumeUp size={24} aria-hidden="true" />
            ) : media.kind === 'video' ? (
              <Video size={24} aria-hidden="true" />
            ) : (
              <img className="cb-editor-binary-icon" src={iconUrl(fileIconName(name), dark)} alt="" />
            )}
            <Button kind="tertiary" size="sm" onClick={loadNow}>
              {tThread('mediaLoadPreviewBtn', { size: formatSize(byteSize) })}
            </Button>
          </div>
        ) : status === 'error' ? (
          <div className="cb-editor-media-state">
            <p className="cb-editor-binary-hint">{error || tThread('mediaLoadErrorTitle')}</p>
            <Button kind="ghost" size="sm" renderIcon={Renew} onClick={retry}>
              {git('retry')}
            </Button>
          </div>
        ) : (
          <div className="cb-editor-media-state">
            <InlineLoading status="active" description={tThread('mediaLoadingLabel')} />
          </div>
        )}
      </div>
      <dl className="cb-editor-binary-meta">
        <div>
          <dt>{t('fileSizeLabel')}</dt>
          <dd className="mono">{formatSize(byteSize)}</dd>
        </div>
        {file.etag && (
          <div>
            <dt>{t('fileEtagLabel')}</dt>
            <dd className="mono">{file.etag}</dd>
          </div>
        )}
      </dl>
      <Button
        kind="primary"
        size="sm"
        renderIcon={Download}
        disabled={downloading}
        onClick={onDownload}
      >
        {t('tabDownloadFile')}
      </Button>
    </div>
  );
});

const SvgTextPreview = memo(function SvgTextPreview({ text, name }: { text: string; name: string }) {
  const src = useMemo(
    () => `data:image/svg+xml;charset=utf-8,${encodeURIComponent(text)}`,
    [text],
  );

  return (
    <div className="cb-editor-media-panel" data-testid="editor-svg-preview">
      <div className="cb-editor-media-stage">
        <img src={src} alt={name} className="cb-editor-media-image" />
      </div>
    </div>
  );
});

const MarkdownPreviewSurface = memo(function MarkdownPreviewSurface({
  text,
  fontSize,
  onZoom,
  pinch,
}: {
  text: string;
  fontSize: number;
  onZoom: (step: -1 | 0 | 1) => void;
  pinch?: TextZoomPinchOptions;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  useTextZoom(hostRef, onZoom, { pinch });

  return (
    <div
      ref={hostRef}
      className="cb-code-preview"
      style={{ '--editor-font-size': `${fontSize}px` } as CSSProperties}
    >
      <CodeFontSizeContext.Provider value={fontSize}>
        <div className="cb-code-preview-inner"><GfmMarkdown text={text} /></div>
      </CodeFontSizeContext.Provider>
    </div>
  );
});

function loadSavedFontSize(): number {
  try {
    const parsed = Number.parseInt(localStorage.getItem(ZOOM_STORAGE_KEY) ?? '', 10);
    if (Number.isFinite(parsed) && parsed >= MIN_FONT_SIZE && parsed <= MAX_FONT_SIZE) return parsed;
  } catch { /* ignore storage issues */ }
  return DEFAULT_FONT_SIZE;
}

export interface StudioEditorPaneProps {
  thread: Thread; compact?: boolean; fileBrowserWidth?: number; rightPaneWidth?: number;
  onFileBrowserWidthChange?: (nextWidth: number) => void;
}

/** Read-only Carbon Monaco viewer + Shiki + Diff Compare + Markdown Split/Preview + FileBrowser workbench. */
export const StudioEditorPane = memo(function StudioEditorPane({
  thread, compact = false, fileBrowserWidth, rightPaneWidth, onFileBrowserWidthChange,
}: StudioEditorPaneProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const git = useSliceT(REPOSITORY_MESSAGES);
  const s = useStudioSelector(
    (st) => ({
      theme: st.theme, fileBrowserOpen: st.fileBrowserOpen,
      backendConnected: st.backendConnected,
      rawOpenTabs: st.openTabsByThread[thread.id] ?? EMPTY_STRINGS,
      previewTab: st.previewTabByThread[thread.id] ?? null,
      requestedActive: st.activeFileByThread[thread.id] ?? null,
      files: st.filesByThread[thread.id] ?? EMPTY_FILES,
      workspaceFileError: st.workspaceFileErrorByThread[thread.id] ?? null,
      repo: st.gitByThread[thread.id], compareMap: st.compareFileByThread[thread.id],
      langOverrides: st.languageOverridesByThread[thread.id], mdPreviewMap: st.markdownPreviewByThread[thread.id],
      editorWordWrap: st.editorWordWrap, compareSideBySide: st.compareSideBySide,
      canTalk: st.getThreadAccess(thread).canTalk, slug: st.getThreadWorkspaceSlug(thread),
    }),
    shallowEqual,
  );
  const actions = useStudioActions();

  const dark = s.theme === 'dark';
  const repoRoot = `/workspaces/${s.slug}`;
  const fileByPath = useMemo(() => new Map(s.files.map((f) => [f.path, f])), [s.files]);
  const gitModel = useMemo(() => deriveWorkspaceGitRepos(repoRoot, s.files, s.repo), [repoRoot, s.files, s.repo]);

  const openTabs = useMemo(
    () => s.rawOpenTabs.filter((p) => fileByPath.has(p) || gitModel.getHeadText(p) !== undefined),
    [fileByPath, s.rawOpenTabs, gitModel],
  );
  const basenameCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const p of openTabs) counts.set(basename(p), (counts.get(basename(p)) ?? 0) + 1);
    return counts;
  }, [openTabs]);

  const activePath = s.requestedActive && openTabs.includes(s.requestedActive) ? s.requestedActive : (openTabs.at(-1) ?? null);
  const activeFile = activePath ? (fileByPath.get(activePath) ?? null) : null;
  const enclosingRepo = activePath ? gitModel.findRepoForPath(activePath) : undefined;
  const activeHead = activePath && enclosingRepo ? gitModel.getHeadText(activePath) : undefined;
  const activeDeleted = Boolean(activePath && gitModel.isPathDeleted(activePath, Boolean(activeFile)));
  const isNonTextOrOversized = Boolean(activeFile && (activeFile.isBinary || activeFile.tooLarge));
  const activeMedia = useMemo(
    () => (activePath && activeFile && !activeDeleted ? resolveSafeMediaInfo(activePath) : null),
    [activeDeleted, activeFile, activePath],
  );
  const isBinaryMedia = Boolean(
    isNonTextOrOversized && activeFile && activeMedia && activeMedia.mimeType !== 'image/svg+xml',
  );
  const activeChange = activePath && enclosingRepo ? enclosingRepo.marks.change(`${repoRoot}/${activePath}`) : undefined;
  const comparing = Boolean(activePath && enclosingRepo && !isNonTextOrOversized && (activeDeleted || (activeHead !== undefined && Boolean(s.compareMap?.[activePath]))));

  const isMarkdown = Boolean(activePath && !isNonTextOrOversized && /\.(md|markdown|mdx)$/i.test(activePath));
  const isSvg = Boolean(activePath && !isNonTextOrOversized && /\.svg$/i.test(activePath));
  const isPreviewableText = isMarkdown || isSvg;
  const [mdSplitMap, setMdSplitMap] = useState<Record<string, boolean>>({});
  const activeMdKey = activePath ? `${thread.id}::${activePath}` : '';
  const markdownMode: MarkdownViewMode = !isPreviewableText || activeDeleted || comparing
    ? 'code' : mdSplitMap[activeMdKey] ? 'split' : (activePath ? (s.mdPreviewMap?.[activePath] ?? true) : false) ? 'preview' : 'code';

  const setMarkdownMode = (mode: MarkdownViewMode) => {
    if (!activePath) return;
    setMdSplitMap((prev) => ({ ...prev, [activeMdKey]: mode === 'split' }));
    if (mode !== 'split') actions.setFileMarkdownPreview(thread.id, activePath, mode === 'preview');
  };

  const chosenLanguage = activePath ? s.langOverrides?.[activePath] : undefined;
  const [fontSize, setFontSize] = useState(loadSavedFontSize);
  const [cursorPos, setCursorPos] = useState({ lineNumber: 1, column: 1, selectedLength: 0 });
  const [highlightedLang, setHighlightedLang] = useState('Plain text');
  const [indentation, setIndentation] = useState('Spaces: 2');
  const [eolLabel, setEolLabel] = useState<'LF' | 'CRLF'>('LF');
  const [diffStats, setDiffStats] = useState<[number, number] | null>(null);
  const [downloadingPath, setDownloadingPath] = useState<string | null>(null);
  const [refreshing, setRefreshing] = useState(false);
  const [editorError, setEditorError] = useState<{ kind: 'refresh' | 'download'; message: string } | null>(null);
  const [tabContextMenu, setTabContextMenu] = useState<{ tabPath: string; position: { x: number; y: number } } | null>(null);

  const controlsRef = useRef<CompareControls | null>(null);
  const tabStripRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ key: string; pointer: number; x: number; moved: boolean } | undefined>(undefined);
  const justDraggedRef = useRef(false);
  const dragTimer = useSafeTimeout();

  const zoomBy = useCallback((step: -1 | 0 | 1) => {
    setFontSize((prev) => step === 0 ? DEFAULT_FONT_SIZE : Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, prev + step)));
  }, []);

  const pinch = useMemo<TextZoomPinchOptions>(() => ({
    getFontSize: () => fontSize,
    min: MIN_FONT_SIZE,
    max: MAX_FONT_SIZE,
    onSetFontSize: setFontSize,
  }), [fontSize]);

  useEffect(() => {
    try { localStorage.setItem(ZOOM_STORAGE_KEY, String(fontSize)); } catch { /* ignore */ }
  }, [fontSize]);

  useEffect(() => {
    const strip = tabStripRef.current;
    const activeTab = strip?.querySelector<HTMLElement>('.cb-editor-tab[data-selected]');
    if (!strip || !activeTab) return;
    const left = activeTab.offsetLeft;
    const right = left + activeTab.offsetWidth;
    if (left < strip.scrollLeft) strip.scrollLeft = left;
    else if (right > strip.scrollLeft + strip.clientWidth) strip.scrollLeft = right - strip.clientWidth;
  }, [activePath]);

  useEffect(() => { if (!comparing) setDiffStats(null); }, [comparing, activePath]);
  useEffect(() => { setEditorError(null); }, [thread.id, activePath]);

  const requestCloseTabs = useCallback((paths: string[]) => {
    if (!paths.length) return;
    actions.closeEditorTabs(thread.id, paths);
  }, [actions, thread.id]);

  const handleDownloadFile = useCallback(async (file: WorkspaceFile) => {
    if (!s.backendConnected) {
      downloadTextFile(basename(file.path), file.content);
      return;
    }
    setEditorError(null);
    setDownloadingPath(file.path);
    try {
      const blob = await apiDownloadWorkspaceFile(thread.id, file.path);
      downloadBlobFile(basename(file.path), blob);
    } catch (err) {
      if (!file.isBinary && !file.tooLarge && file.contentLoaded) {
        downloadTextFile(basename(file.path), file.content);
      } else {
        setEditorError({ kind: 'download', message: formatServiceErrorMessage(err, locale) });
      }
    } finally {
      setDownloadingPath((prev) => (prev === file.path ? null : prev));
    }
  }, [locale, s.backendConnected, thread.id]);

  const handleRefreshActive = useCallback(async () => {
    if (!activePath || refreshing) return;
    setEditorError(null);
    setRefreshing(true);
    try {
      const res = await actions.refreshWorkspaceFile(thread.id, activePath);
      if (res.error) setEditorError({ kind: 'refresh', message: res.error });
    } finally {
      setRefreshing(false);
    }
  }, [actions, activePath, refreshing, thread.id]);

  const endTabDrag = (pointerId: number) => {
    const cur = dragRef.current;
    if (cur?.pointer !== pointerId) return;
    dragRef.current = undefined;
    if (cur.moved) { justDraggedRef.current = true; dragTimer.schedule(() => { justDraggedRef.current = false; }, 0); }
  };

  const copyContentLabel = t('tabCopyContent');
  const mdSplitLabel = t('tabSplitMarkdown');

  const buildTabMenuActions = (tabPath: string): ContextMenuAction[] => {
    const curFile = fileByPath.get(tabPath);
    const list: ContextMenuAction[] = [];
    if (s.previewTab === tabPath) list.push(menuAction('pin', t('tabKeepOpen'), () => actions.pinEditorTab(thread.id, tabPath), Pin));
    list.push(
      menuAction('close', t('tabClose'), () => requestCloseTabs([tabPath]), Close),
      menuAction('close-others', t('tabCloseOthers'), () => requestCloseTabs(openTabs.filter((p) => p !== tabPath)), undefined, { disabled: openTabs.length < 2 }),
      menuAction('close-all', t('tabCloseAll'), () => requestCloseTabs([...openTabs])),
      menuAction('reveal', t('tabRevealInFiles'), () => actions.requestRevealInFiles(thread.id, tabPath), FolderOpen, { hasDivider: true }),
    );
    if (s.canTalk) list.push(menuAction('mention', t('ctxMention'), () => actions.insertTextIntoComposer(thread.id, `${formatWorkspaceLink(tabPath)} `), At));
    if (curFile) {
      if (!curFile.isBinary && !curFile.tooLarge) {
        list.push(menuAction('copy-content', copyContentLabel, () => void copyToClipboard(curFile.content), Copy));
      }
      list.push(menuAction('download', t('tabDownloadFile'), () => void handleDownloadFile(curFile), Download));
    }
    list.push(menuAction('copy-path', t('tabCopyPath'), () => void copyToClipboard(tabPath), Copy));
    return list;
  };

  const activeText = activeFile ? activeFile.content : '';
  const activeByteSize = activeFile?.sizeBytes ?? utf8ByteLength(activeText);
  const apple = appleKeyboard();
  const resolvedRightPaneWidth = rightPaneWidth ?? PANEL_SIZE_BOUNDS.rightWideWidth.defaultValue;
  const isCompactPane = compact || resolvedRightPaneWidth <= 480;
  const [compactBrowserOpen, setCompactBrowserOpen] = useState(() => !activePath);
  const prevActivePathRef = useRef(activePath);
  useEffect(() => {
    const prev = prevActivePathRef.current;
    prevActivePathRef.current = activePath;
    if (isCompactPane && activePath && activePath !== prev) {
      setCompactBrowserOpen(false);
    }
  }, [activePath, isCompactPane]);
  const showFileBrowser = isCompactPane ? compactBrowserOpen : s.fileBrowserOpen;
  const handleToggleFileBrowser = useCallback(() => {
    if (isCompactPane) setCompactBrowserOpen((open) => !open);
    else actions.toggleFileBrowser();
  }, [actions, isCompactPane]);

  const browserBounds = PANEL_SIZE_BOUNDS.fileBrowserWidth;
  const effectiveBrowserWidth = computeEffectiveFileBrowserWidth(fileBrowserWidth ?? browserBounds.defaultValue, resolvedRightPaneWidth);
  const effectiveBrowserMax = Math.max(browserBounds.min, rightPaneWidth ? Math.min(browserBounds.max, Math.floor(rightPaneWidth - 200)) : browserBounds.max);

  const onWrapToggle = useCallback(() => actions.setEditorWordWrap(!s.editorWordWrap), [actions, s.editorWordWrap]);
  const onDiffStats = useCallback((a: number, r: number) => setDiffStats((p) => (p && p[0] === a && p[1] === r ? p : [a, r])), []);
  const onChooseLang = useCallback((id: string | undefined) => { if (activePath) actions.setFileLanguageOverride(thread.id, activePath, id); }, [actions, activePath, thread.id]);
  const closeTabMenu = useCallback(() => setTabContextMenu(null), []);

  const monacoSurface = activePath && !isNonTextOrOversized ? (
    <Suspense fallback={EDITOR_SUSPENSE_FALLBACK}>
      <MonacoSurface
        threadId={thread.id} filePath={activePath} value={activeText} chosenLanguage={chosenLanguage}
        theme={s.theme} readOnly={true} fontSize={fontSize} wordWrap={s.editorWordWrap}
        onWrapToggle={onWrapToggle} onZoom={zoomBy}
        pinch={pinch}
        onCursorChange={setCursorPos} onLanguageName={setHighlightedLang} onIndentation={setIndentation} onEol={setEolLabel}
      />
    </Suspense>
  ) : null;
  const mdPreview = isSvg && activePath ? (
    <SvgTextPreview text={activeText} name={basename(activePath)} />
  ) : (
    <MarkdownPreviewSurface text={activeText} fontSize={fontSize} onZoom={zoomBy} pinch={pinch} />
  );

  return (
    <section className="cb-editor-pane" aria-label={t('tabStudioEditor')}>
      <div
        ref={tabStripRef} className="cb-editor-tabs" role="tablist" aria-label={t('openWorkspaceFilesAria')}
        onWheel={(e) => { if (!e.deltaX && e.deltaY) e.currentTarget.scrollLeft += e.deltaY; }}
        onPointerDown={(e) => {
          justDraggedRef.current = false; dragRef.current = undefined;
          const target = e.target instanceof Element ? e.target : null;
          const tab = target?.closest<HTMLElement>('.cb-editor-tab')?.dataset.tab;
          if (e.button === 0 && tab !== undefined && !target?.closest('.cb-editor-tab-close')) dragRef.current = { key: tab, pointer: e.pointerId, x: e.clientX, moved: false };
        }}
        onPointerMove={(e) => {
          const cur = dragRef.current;
          if (cur?.pointer !== e.pointerId) return;
          if (!(e.buttons & 1)) return void (dragRef.current = undefined);
          if (!cur.moved) {
            if (Math.abs(e.clientX - cur.x) < 5) return;
            cur.moved = true; e.currentTarget.setPointerCapture(e.pointerId); actions.openWorkspaceFile(thread.id, cur.key);
          }
          const idx = [...e.currentTarget.querySelectorAll<HTMLElement>('.cb-editor-tab')].filter((el) => {
            if (el.dataset.tab === cur.key) return false;
            const box = el.getBoundingClientRect();
            return box.left + box.width / 2 < e.clientX;
          }).length;
          if (openTabs.indexOf(cur.key) !== idx) actions.reorderEditorTabs(thread.id, cur.key, idx);
        }}
        onPointerUp={(e) => endTabDrag(e.pointerId)} onPointerCancel={(e) => endTabDrag(e.pointerId)} onLostPointerCapture={(e) => endTabDrag(e.pointerId)}
        onClickCapture={(e) => { if (justDraggedRef.current) { justDraggedRef.current = false; e.stopPropagation(); } }}
      >
        <div className="cb-editor-tab-tool"><ToolBtn icon={OpenPanelLeft} label={t('browseWorkdirTitle')} isSelected={showFileBrowser} onClick={handleToggleFileBrowser} /></div>

        {openTabs.map((tabPath) => {
          const base = basename(tabPath);
          const parentDir = parent(tabPath);
          const file = fileByPath.get(tabPath);
          const isSelected = tabPath === activePath;
          const isPreview = tabPath === s.previewTab;
          const isDeleted = gitModel.isPathDeleted(tabPath, Boolean(file));
          const tabRepo = gitModel.findRepoForPath(tabPath);
          const tabMark = tabRepo ? tabRepo.marks.get(`${repoRoot}/${tabPath}`, false) : undefined;

          return (
            <div
              key={tabPath} className="cb-editor-tab" data-tab={tabPath} title={tabPath}
              data-selected={isSelected || undefined} data-preview={isPreview || undefined}
              data-deleted={isDeleted || undefined} data-git={tabMark?.kind}
              onContextMenu={(e) => { e.preventDefault(); setTabContextMenu({ tabPath, position: { x: e.clientX, y: e.clientY } }); }}
              onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
              onAuxClick={(e) => { if (e.button === 1) { e.preventDefault(); requestCloseTabs([tabPath]); } }}
            >
              <button type="button" role="tab" aria-selected={isSelected} className="cb-editor-tab-btn" onClick={() => actions.openWorkspaceFile(thread.id, tabPath, { preview: isPreview })} onDoubleClick={() => actions.pinEditorTab(thread.id, tabPath)}>
                <img className="cb-editor-tab-icon" src={iconUrl(fileIconName(base), dark)} alt="" draggable={false} />
                <span className="cb-editor-tab-label">{base}</span>
                {(basenameCounts.get(base) ?? 0) > 1 && parentDir && <span className="cb-editor-tab-dir">{parentDir}</span>}
              </button>
              <button type="button" className="cb-editor-tab-close" title={t('closeTabTitle')} aria-label={t('closeFileAria', { name: base })} onClick={(e) => { e.stopPropagation(); requestCloseTabs([tabPath]); }}>
                <Close size={14} aria-hidden="true" />
              </button>
            </div>
          );
        })}
      </div>

      <div className={`cb-editor-body${isCompactPane ? ' is-compact' : ''}`}>
        {showFileBrowser && isCompactPane && (
          <div className="cb-browser-scrim" aria-hidden="true" onClick={() => setCompactBrowserOpen(false)} />
        )}
        {showFileBrowser && (
          <div
            className={`cb-browser-col${isCompactPane ? ' is-overlay' : ''}`}
            style={isCompactPane ? undefined : { width: `${effectiveBrowserWidth}px` }}
          >
            <FileBrowser
              thread={thread} files={s.files} activeFile={activePath} canTalk={s.canTalk}
              fontSize={fontSize} onZoom={zoomBy} pinch={pinch}
            />
            {!isCompactPane && onFileBrowserWidthChange && (
              <PanelResizeHandle orientation="vertical" edge="right" value={effectiveBrowserWidth} min={browserBounds.min} max={effectiveBrowserMax} defaultValue={browserBounds.defaultValue} ariaLabel={t('resizeFileBrowserAria')} onChange={onFileBrowserWidthChange} />
            )}
          </div>
        )}

        <div className="cb-editor-col">
          {s.workspaceFileError && (
            <div className="cb-editor-error" data-testid="editor-file-load-error">
              <InlineNotification
                kind="error"
                lowContrast
                title={t('fileLoadErrorTitle')}
                subtitle={`${s.workspaceFileError.path}: ${s.workspaceFileError.message}`}
                onCloseButtonClick={() => actions.clearWorkspaceFileError(thread.id)}
              />
              <Button
                kind="ghost"
                size="sm"
                onClick={() => actions.openWorkspaceFile(thread.id, s.workspaceFileError!.path)}
              >
                {git('retry')}
              </Button>
            </div>
          )}
          {editorError && (
            <div className="cb-editor-error" data-testid="editor-action-error">
              <InlineNotification
                kind="error"
                lowContrast
                title={editorError.kind === 'refresh' ? t('fileRefreshErrorTitle') : tc('errorTitle')}
                subtitle={editorError.message}
                onCloseButtonClick={() => setEditorError(null)}
              />
              {editorError.kind === 'refresh' && activePath && (
                <Button
                  kind="ghost"
                  size="sm"
                  disabled={refreshing}
                  onClick={() => void handleRefreshActive()}
                >
                  {git('retry')}
                </Button>
              )}
            </div>
          )}
          {activePath ? (
            <>
              <div className="cb-editor-toolbar" role="toolbar" aria-label={t('tabStudioEditor')}>
                <div className="cb-editor-file-meta">
                  <span className="cb-editor-file-path" title={`workspaces/${s.slug}/${activePath}`}>{`\u200e${activePath}\u200e`}</span>
                  {enclosingRepo && (
                    <span className="cb-editor-file-git" data-testid="editor-file-git-status">
                      {enclosingRepo.root && <Tag size="sm" type="cool-gray">{enclosingRepo.root}</Tag>}
                      <GitBranchPopover status={enclosingRepo.status} />
                      {activeChange && activeChange.kind !== 'ignored' && (
                        <span className="cb-editor-git-letter" data-git={activeChange.kind} title={markWords({ kind: activeChange.kind, own: true }, false, locale)}>{LETTERS[activeChange.kind]}</span>
                      )}
                    </span>
                  )}
                  <Tag size="sm" type="warm-gray">{tc('permRead')}</Tag>
                </div>

                <div className="cb-editor-toolbar-actions">
                  {isPreviewableText && !activeDeleted && !comparing && (
                    <div className="cb-editor-toolbar-group" role="group" aria-label={t(isSvg ? 'tabPreviewSvg' : 'tabPreviewMd')}>
                      <ToolBtn icon={Code} label={t('tabEditFile')} isSelected={markdownMode === 'code'} onClick={() => setMarkdownMode('code')} />
                      <ToolBtn icon={SplitScreen} label={isSvg ? t('tabSplitSvg') : mdSplitLabel} isSelected={markdownMode === 'split'} onClick={() => setMarkdownMode('split')} />
                      <ToolBtn icon={Book} label={t(isSvg ? 'tabPreviewSvg' : 'tabPreviewMd')} isSelected={markdownMode === 'preview'} onClick={() => setMarkdownMode('preview')} />
                    </div>
                  )}
                  {comparing && (
                    <div className="cb-editor-toolbar-group">
                      {diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                      <ToolBtn icon={ChevronUp} label={t('diffPrevChange')} onClick={() => controlsRef.current?.previous()} />
                      <ToolBtn icon={ChevronDown} label={t('diffNextChange')} onClick={() => controlsRef.current?.next()} />
                      <ToolBtn icon={Column} label={t('diffSideBySide')} isSelected={s.compareSideBySide} onClick={() => actions.setCompareSideBySide(!s.compareSideBySide)} />
                    </div>
                  )}
                  {activeHead !== undefined && !activeDeleted && !isNonTextOrOversized && (
                    <ToolBtn icon={Compare} label={t('tabCompareHead')} isSelected={comparing} onClick={() => actions.setFileCompareMode(thread.id, activePath, !comparing)} />
                  )}
                  {!isNonTextOrOversized && (
                    <ToolBtn icon={TextWrap} label={`${t('toggleWrapTitle')} (${apple ? '⌥Z' : 'Alt+Z'})`} isSelected={s.editorWordWrap} onClick={onWrapToggle} />
                  )}
                  <ToolBtn icon={Renew} label={t('refreshFileBtn')} disabled={refreshing} onClick={() => void handleRefreshActive()} />
                  {s.canTalk && <ToolBtn icon={At} label={t('mentionPathTitle')} onClick={() => actions.insertTextIntoComposer(thread.id, `${formatWorkspaceLink(activePath)} `)} />}
                  {activeFile && (
                    <ToolBtn icon={Download} label={t('tabDownloadFile')} disabled={downloadingPath === activeFile.path} onClick={() => void handleDownloadFile(activeFile)} />
                  )}
                  <ActionOverflowMenu actions={buildTabMenuActions(activePath)} label={t('moreActions')} size="sm" />
                </div>
              </div>

              {activeDeleted && activeHead !== undefined && (
                <div className="cb-editor-conflict" role="status">
                  <span>{t('deletedHeadNotice')}</span>
                </div>
              )}

              {isBinaryMedia && activeFile && activeMedia ? (
                <WorkspaceMediaPreview
                  threadId={thread.id}
                  file={activeFile}
                  media={activeMedia}
                  byteSize={activeByteSize}
                  dark={dark}
                  backendConnected={s.backendConnected}
                  downloading={downloadingPath === activeFile.path}
                  onDownload={() => void handleDownloadFile(activeFile)}
                />
              ) : isNonTextOrOversized && activeFile ? (
                <div className="cb-editor-binary-panel" data-testid="editor-binary-panel">
                  <img className="cb-editor-binary-icon" src={iconUrl(fileIconName(basename(activeFile.path)), dark)} alt="" />
                  <h4 className="cb-editor-binary-title">
                    {activeFile.tooLarge ? t('tooLargeFileTitle') : t('binaryFileTitle')}
                  </h4>
                  <p className="cb-editor-binary-hint">{t('nonTextFileHint')}</p>
                  <dl className="cb-editor-binary-meta">
                    <div>
                      <dt>{t('fileSizeLabel')}</dt>
                      <dd className="mono">{formatSize(activeByteSize)}</dd>
                    </div>
                    {activeFile.etag && (
                      <div>
                        <dt>{t('fileEtagLabel')}</dt>
                        <dd className="mono">{activeFile.etag}</dd>
                      </div>
                    )}
                  </dl>
                  <Button
                    kind="primary"
                    size="sm"
                    renderIcon={Download}
                    disabled={downloadingPath === activeFile.path}
                    onClick={() => void handleDownloadFile(activeFile)}
                  >
                    {t('tabDownloadFile')}
                  </Button>
                </div>
              ) : markdownMode === 'preview' ? mdPreview : markdownMode === 'split' ? (
                <div className="cb-md-split"><div className="cb-md-split-editor">{monacoSurface}</div>{mdPreview}</div>
              ) : comparing && activeHead !== undefined ? (
                <Suspense fallback={EDITOR_SUSPENSE_FALLBACK}>
                  <MonacoCompareSurface
                    threadId={thread.id} filePath={activePath} original={activeHead} modifiedValue={activeDeleted ? '' : activeText}
                    fileExists={!activeDeleted} chosenLanguage={chosenLanguage} theme={s.theme} readOnly={true}
                    fontSize={fontSize} wordWrap={s.editorWordWrap} sideBySide={s.compareSideBySide} controlsRef={controlsRef}
                    onZoom={zoomBy} pinch={pinch}
                    onStats={onDiffStats} onLanguageName={setHighlightedLang}
                  />
                </Suspense>
              ) : monacoSurface}

              <div className="cb-editor-status">
                {!isNonTextOrOversized && (
                  <span className="cb-editor-status-cursor">
                    {t('editorCursorPos', { line: cursorPos.lineNumber, col: cursorPos.column })}
                    {cursorPos.selectedLength > 0 ? ` ${t('editorSelectedChars', { count: cursorPos.selectedLength })}` : ''}
                  </span>
                )}
                {comparing && diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                <span className="cb-editor-status-gap" />
                {!isNonTextOrOversized && (
                  <div className="cb-editor-zoom-controls" role="group" aria-label={t('zoomResetTitle', { size: fontSize })}>
                    <button
                      type="button"
                      className="cb-status-trigger cb-editor-zoom-btn"
                      aria-label={t('editorZoomOut')}
                      title={t('editorZoomOut')}
                      disabled={fontSize <= MIN_FONT_SIZE}
                      onClick={() => zoomBy(-1)}
                    >
                      <ZoomOut size={14} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="cb-status-trigger cb-editor-zoom-readout"
                      title={t('zoomResetTitle', { size: fontSize })}
                      aria-label={t('zoomResetTitle', { size: fontSize })}
                      disabled={fontSize === DEFAULT_FONT_SIZE}
                      onClick={() => zoomBy(0)}
                    >
                      {fontSize}px
                    </button>
                    <button
                      type="button"
                      className="cb-status-trigger cb-editor-zoom-btn"
                      aria-label={t('editorZoomIn')}
                      title={t('editorZoomIn')}
                      disabled={fontSize >= MAX_FONT_SIZE}
                      onClick={() => zoomBy(1)}
                    >
                      <ZoomIn size={14} aria-hidden="true" />
                    </button>
                  </div>
                )}
                <span className="cb-editor-status-detail">{formatSize(activeByteSize)}</span>
                {!isNonTextOrOversized && (
                  <>
                    <span className="cb-editor-status-detail">{indentation}</span>
                    <span className="cb-editor-status-detail">{eolLabel}</span>
                    <span className="cb-editor-status-detail">UTF-8</span>
                    <LanguagePicker
                      name={highlightedLang}
                      chosen={chosenLanguage}
                      languages={getCachedEditorLanguages}
                      loadLanguages={loadEditorLanguagesAsync}
                      onChoose={onChooseLang}
                    />
                  </>
                )}
              </div>
            </>
          ) : (
            <div className="cb-editor-empty">
              <NoDataEmptyState size="sm" illustrationTheme={dark ? 'dark' : 'light'} title={t('emptyEditorTitle')} subtitle={t('emptyEditorHint')} action={!showFileBrowser ? { text: t('openWorkdirFilesBtn'), kind: 'primary', onClick: handleToggleFileBrowser } : undefined} />
            </div>
          )}
        </div>
      </div>

      <FloatingContextMenu position={tabContextMenu?.position ?? null} actions={tabContextMenu ? buildTabMenuActions(tabContextMenu.tabPath) : []} ariaLabel={t('openWorkspaceFilesAria')} onClose={closeTabMenu} />
    </section>
  );
});
