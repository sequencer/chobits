import {
  useEffect,
  useMemo,
  useRef,
  useState,
  type FormEvent,
  type ReactNode,
} from 'react';
import * as ContextMenu from '@radix-ui/react-context-menu';
import * as DropdownMenu from '@radix-ui/react-dropdown-menu';
import {
  AtSign,
  BookOpen,
  ChevronDown,
  ChevronUp,
  Code,
  Columns2,
  Copy,
  Download,
  FolderOpen,
  GitCompareArrows,
  MoreHorizontal,
  PanelLeft,
  Pin,
  Plus,
  RotateCcw,
  Save,
  WrapText,
  X,
} from 'lucide-react';
import { useStudio } from '../../api/studioContext';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { LETTERS, gitMarks, markWords } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, formatSize, parent } from '../../files/paths';
import { deriveWorkspaceGitStatus, utf8ByteLength } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import {
  computeEffectiveFileBrowserWidth,
  PANEL_SIZE_BOUNDS,
} from '../../lib/panelSizing';
import type { Thread } from '../../types/models';
import { FileBrowser } from './FileBrowser';
import type { MenuParts } from './FileTree';
import { LanguagePicker } from './LanguagePicker';
import { LineCounts } from './LineCounts';
import {
  listEditorLanguages,
  MonacoCompareSurface,
  MonacoSurface,
  type CompareControls,
} from './MonacoSurface';
import { appleKeyboard } from './textZoom';

const DEFAULT_FONT_SIZE = 13;
const MIN_FONT_SIZE = 10;
const MAX_FONT_SIZE = 28;
const ZOOM_STORAGE_KEY = 'chobits.editorFontSize';

function loadSavedFontSize(): number {
  try {
    const raw = localStorage.getItem(ZOOM_STORAGE_KEY);
    if (!raw) return DEFAULT_FONT_SIZE;
    const parsed = Number.parseInt(raw, 10);
    if (Number.isFinite(parsed) && parsed >= MIN_FONT_SIZE && parsed <= MAX_FONT_SIZE) {
      return parsed;
    }
  } catch {
    // Ignore storage issues
  }
  return DEFAULT_FONT_SIZE;
}

function downloadFileText(name: string, text: string) {
  const blob = new Blob([text], { type: 'text/plain;charset=utf-8' });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = name;
  anchor.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

async function copyClipboard(text: string) {
  try {
    await navigator.clipboard?.writeText(text);
  } catch {
    // Ignore clipboard rejection
  }
}

export interface StudioEditorPaneProps {
  thread: Thread;
  fileBrowserWidth?: number;
  rightPaneWidth?: number;
  onFileBrowserWidthChange?: (next: number) => void;
}

/**
 * Full meka-studio Monaco Editor + Shiki + Diff Compare + FileBrowser pane for a thread workspace.
 */
export function StudioEditorPane({
  thread,
  fileBrowserWidth,
  rightPaneWidth,
  onFileBrowserWidthChange,
}: StudioEditorPaneProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const {
    theme,
    fileBrowserOpen,
    openTabsByThread,
    previewTabByThread,
    activeFileByThread,
    filesByThread,
    gitByThread,
    compareFileByThread,
    languageOverridesByThread,
    markdownPreviewByThread,
    editorWordWrap,
    compareSideBySide,
    getThreadAccess,
    getThreadWorkspaceSlug,
    toggleFileBrowser,
    openWorkspaceFile,
    pinEditorTab,
    reorderEditorTabs,
    closeEditorTabs,
    updateWorkspaceFileContent,
    saveWorkspaceFile,
    createWorkspaceFile,
    setEditorWordWrap,
    setCompareSideBySide,
    setFileCompareMode,
    setFileLanguageOverride,
    setFileMarkdownPreview,
    requestRevealInFiles,
    insertTextIntoComposer,
  } = useStudio();

  const dark = theme === 'dark';
  const access = getThreadAccess(thread);
  const files = filesByThread[thread.id] ?? [];
  const repo = gitByThread[thread.id];
  const slug = getThreadWorkspaceSlug(thread);
  const repoRoot = `/workspaces/${slug}`;

  const gitStatus = useMemo(
    () => deriveWorkspaceGitStatus(repoRoot, files, repo),
    [repoRoot, files, repo],
  );
  const marks = useMemo(() => gitMarks(gitStatus), [gitStatus]);

  // Open tabs can reference either live workspace files OR deleted files present in Git HEAD.
  const openTabs = useMemo(() => {
    const raw = openTabsByThread[thread.id] ?? [];
    return raw.filter(
      (tabPath) =>
        files.some((f) => f.path === tabPath) ||
        Boolean(repo && Object.prototype.hasOwnProperty.call(repo.headFiles, tabPath)),
    );
  }, [files, openTabsByThread, repo, thread.id]);

  // Compute disambiguating folder labels if two open tabs share the same filename.
  const basenameCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const tabPath of openTabs) {
      const base = basename(tabPath);
      counts.set(base, (counts.get(base) ?? 0) + 1);
    }
    return counts;
  }, [openTabs]);

  const requestedActive = activeFileByThread[thread.id] ?? null;
  const fallbackTab = openTabs[openTabs.length - 1] ?? null;
  const activePath =
    requestedActive && openTabs.includes(requestedActive) ? requestedActive : fallbackTab;

  const activeFileObj = activePath ? (files.find((f) => f.path === activePath) ?? null) : null;
  const activeHeadText = activePath ? repo?.headFiles[activePath] : undefined;
  const activeDeleted = Boolean(activePath && !activeFileObj && activeHeadText !== undefined);
  const previewTab = previewTabByThread[thread.id] ?? null;

  const isDirty = Boolean(activeFileObj && activeFileObj.content !== activeFileObj.savedContent);
  const hasHeadBaseline = activeHeadText !== undefined;
  const activeChange = activePath ? marks.change(`${repoRoot}/${activePath}`) : undefined;
  const comparing = Boolean(
    activePath &&
      (activeDeleted ||
        (hasHeadBaseline && Boolean(compareFileByThread[thread.id]?.[activePath]))),
  );

  const isMarkdown = Boolean(activePath && /\.(md|markdown|mdx)$/i.test(activePath));
  const previewingMd = Boolean(
    activePath &&
      isMarkdown &&
      !activeDeleted &&
      !comparing &&
      (markdownPreviewByThread[thread.id]?.[activePath] ?? true),
  );

  const chosenLanguage = activePath ? languageOverridesByThread[thread.id]?.[activePath] : undefined;

  const [fontSize, setFontSize] = useState<number>(loadSavedFontSize);
  const [cursorPos, setCursorPos] = useState({
    lineNumber: 1,
    column: 1,
    selectedLength: 0,
  });
  const [highlightedLang, setHighlightedLang] = useState<string>('Plain text');
  const [indentation, setIndentation] = useState<string>('Spaces: 2');
  const [eolLabel, setEolLabel] = useState<'LF' | 'CRLF'>('LF');
  const [diffStats, setDiffStats] = useState<[number, number] | null>(null);
  const [newFileModalOpen, setNewFileModalOpen] = useState(false);
  const [newFileInput, setNewFileInput] = useState('');
  const [closingQueue, setClosingQueue] = useState<string[] | null>(null);

  const controlsRef = useRef<CompareControls | null>(null);
  const tabStripRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ key: string; pointer: number; x: number; moved: boolean } | undefined>(
    undefined,
  );
  const justDraggedRef = useRef(false);

  const zoomBy = (step: -1 | 0 | 1) => {
    setFontSize((prev) => {
      const next =
        step === 0 ? DEFAULT_FONT_SIZE : Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, prev + step));
      try {
        localStorage.setItem(ZOOM_STORAGE_KEY, String(next));
      } catch {
        // Ignore
      }
      return next;
    });
  };

  useEffect(() => {
    tabStripRef.current
      ?.querySelector('.code-tab[data-selected]')
      ?.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }, [activePath]);

  useEffect(() => {
    if (!comparing) setDiffStats(null);
  }, [comparing, activePath]);

  const isPathDirty = (path: string) => {
    const f = files.find((each) => each.path === path);
    return Boolean(f && f.content !== f.savedContent);
  };

  const requestCloseTabs = (paths: string[]) => {
    if (paths.length === 0) return;
    if (paths.some(isPathDirty)) {
      setClosingQueue(paths);
    } else {
      closeEditorTabs(thread.id, paths);
    }
  };

  const endTabDrag = (pointerId: number) => {
    const cur = dragRef.current;
    if (cur?.pointer !== pointerId) return;
    dragRef.current = undefined;
    if (!cur.moved) return;
    justDraggedRef.current = true;
    setTimeout(() => {
      justDraggedRef.current = false;
    });
  };

  const tabMenu = (tabPath: string, { Item, Separator }: MenuParts): ReactNode => {
    const isPreview = previewTab === tabPath;
    const savedTabsToClose = openTabs.filter((p) => !isPathDirty(p));
    const currentFile = files.find((f) => f.path === tabPath);

    return (
      <>
        {isPreview && (
          <Item className="menu-item" onSelect={() => pinEditorTab(thread.id, tabPath)}>
            <Pin size={14} aria-hidden="true" />
            {t('tabKeepOpen')}
          </Item>
        )}
        <Item className="menu-item" onSelect={() => requestCloseTabs([tabPath])}>
          <X size={14} aria-hidden="true" />
          {t('tabClose')}
        </Item>
        <Item
          className="menu-item"
          disabled={openTabs.length < 2}
          onSelect={() => requestCloseTabs(openTabs.filter((each) => each !== tabPath))}
        >
          {t('tabCloseOthers')}
        </Item>
        <Item
          className="menu-item"
          disabled={savedTabsToClose.length === 0}
          onSelect={() => requestCloseTabs(savedTabsToClose)}
        >
          {t('tabCloseSaved')}
        </Item>
        <Item className="menu-item" onSelect={() => requestCloseTabs([...openTabs])}>
          {t('tabCloseAll')}
        </Item>
        <Separator className="menu-separator" />
        <Item className="menu-item" onSelect={() => requestRevealInFiles(thread.id, tabPath)}>
          <FolderOpen size={14} aria-hidden="true" />
          {t('tabRevealInFiles')}
        </Item>
        {canTalk && (
          <Item
            className="menu-item"
            onSelect={() => insertTextIntoComposer(thread.id, `chobits-file://${tabPath} `)}
          >
            <AtSign size={14} aria-hidden="true" />
            {t('ctxMention')}
          </Item>
        )}
        {currentFile && (
          <Item
            className="menu-item"
            onSelect={() => downloadFileText(basename(currentFile.path), currentFile.content)}
          >
            <Download size={14} aria-hidden="true" />
            {t('tabDownloadFile')}
          </Item>
        )}
        <Item className="menu-item" onSelect={() => void copyClipboard(tabPath)}>
          <Copy size={14} aria-hidden="true" />
          {t('tabCopyPath')}
        </Item>
      </>
    );
  };

  const canTalk = access.canTalk;
  const activeText = activeFileObj ? activeFileObj.content : '';
  const activeBytes = utf8ByteLength(activeText);
  const apple = appleKeyboard();
  const activeDirHint = activePath ? parent(activePath) : '';

  const handleOpenNewFileDialog = () => {
    setNewFileInput(activeDirHint ? `${activeDirHint}/` : '');
    setNewFileModalOpen(true);
  };

  const handleCreateFromModal = (event: FormEvent) => {
    event.preventDefault();
    if (!canTalk) return;
    const clean = newFileInput.trim().replace(/^\/+/, '').replace(/\/+$/, '');
    if (!clean) return;
    createWorkspaceFile(thread.id, clean, '');
    setNewFileModalOpen(false);
    setNewFileInput('');
  };

  const browserBounds = PANEL_SIZE_BOUNDS.fileBrowserWidth;
  const effectiveBrowserWidth = computeEffectiveFileBrowserWidth(
    fileBrowserWidth ?? browserBounds.defaultValue,
    rightPaneWidth ?? PANEL_SIZE_BOUNDS.rightWideWidth.defaultValue,
  );
  const effectiveBrowserMax = Math.max(
    browserBounds.min,
    rightPaneWidth ? Math.min(browserBounds.max, Math.floor(rightPaneWidth - 200)) : browserBounds.max,
  );

  return (
    <section className="code-pane" aria-label={t('tabStudioEditor')}>
      {/* Top tab strip (meka-studio .code-tabs) */}
      <div
        ref={tabStripRef}
        className="code-tabs"
        role="tablist"
        aria-label={t('openWorkspaceFilesAria')}
        onWheel={(event) => {
          if (!event.deltaX && event.deltaY) {
            event.currentTarget.scrollLeft += event.deltaY;
          }
        }}
        onPointerDown={(event) => {
          justDraggedRef.current = false;
          dragRef.current = undefined;
          const target = event.target instanceof Element ? event.target : null;
          const tab = target?.closest<HTMLElement>('.code-tab')?.dataset.tab;
          if (
            event.button !== 0 ||
            tab === undefined ||
            target?.closest('.code-tab-close')
          ) {
            return;
          }
          dragRef.current = { key: tab, pointer: event.pointerId, x: event.clientX, moved: false };
        }}
        onPointerMove={(event) => {
          const cur = dragRef.current;
          if (cur?.pointer !== event.pointerId) return;
          if (!(event.buttons & 1)) {
            dragRef.current = undefined;
            return;
          }
          if (!cur.moved) {
            if (Math.abs(event.clientX - cur.x) < 5) return;
            cur.moved = true;
            event.currentTarget.setPointerCapture(event.pointerId);
            openWorkspaceFile(thread.id, cur.key);
          }
          const idx = [...event.currentTarget.querySelectorAll<HTMLElement>('.code-tab')].filter(
            (each) => {
              if (each.dataset.tab === cur.key) return false;
              const box = each.getBoundingClientRect();
              return box.left + box.width / 2 < event.clientX;
            },
          ).length;
          if (openTabs.indexOf(cur.key) !== idx) {
            reorderEditorTabs(thread.id, cur.key, idx);
          }
        }}
        onPointerUp={(event) => endTabDrag(event.pointerId)}
        onPointerCancel={(event) => endTabDrag(event.pointerId)}
        onLostPointerCapture={(event) => endTabDrag(event.pointerId)}
        onClickCapture={(event) => {
          if (!justDraggedRef.current) return;
          justDraggedRef.current = false;
          event.stopPropagation();
        }}
      >
        <button
          type="button"
          className="code-tab-files-toggle"
          aria-pressed={fileBrowserOpen}
          aria-label={t('browseWorkdirTitle')}
          title={t('browseWorkdirTitle')}
          onClick={toggleFileBrowser}
        >
          <PanelLeft size={15} aria-hidden="true" />
        </button>

        {openTabs.map((tabPath) => {
          const base = basename(tabPath);
          const parentDir = parent(tabPath);
          const disambiguate = (basenameCounts.get(base) ?? 0) > 1 && parentDir;
          const file = files.find((f) => f.path === tabPath);
          const tabDirty = Boolean(file && file.content !== file.savedContent);
          const isSelected = tabPath === activePath;
          const isPreview = tabPath === previewTab;
          const isDeleted = !file && Boolean(repo && repo.headFiles[tabPath] !== undefined);
          const tabMark = marks.get(`${repoRoot}/${tabPath}`, false);

          return (
            <ContextMenu.Root key={tabPath} modal={false}>
              <ContextMenu.Trigger asChild>
                <div
                  className="code-tab"
                  data-tab={tabPath}
                  data-selected={isSelected || undefined}
                  data-preview={isPreview || undefined}
                  data-dirty={tabDirty || undefined}
                  data-deleted={isDeleted || undefined}
                  data-git={tabMark?.kind}
                  title={tabPath}
                  onMouseDown={(event) => {
                    if (event.button === 1) event.preventDefault();
                  }}
                  onAuxClick={(event) => {
                    if (event.button === 1) {
                      event.preventDefault();
                      requestCloseTabs([tabPath]);
                    }
                  }}
                >
                  <button
                    type="button"
                    role="tab"
                    aria-selected={isSelected}
                    className="code-tab-name"
                    onClick={() => openWorkspaceFile(thread.id, tabPath, { preview: isPreview })}
                    onDoubleClick={() => pinEditorTab(thread.id, tabPath)}
                  >
                    <img
                      src={iconUrl(fileIconName(base), dark)}
                      alt=""
                      draggable={false}
                    />
                    <span>{base}</span>
                    {disambiguate && <span className="code-tab-dir">{parentDir}</span>}
                  </button>
                  <button
                    type="button"
                    className="code-tab-close"
                    aria-label={
                      tabDirty
                        ? t('closeDirtyFileAria', { name: base })
                        : t('closeFileAria', { name: base })
                    }
                    title={t('closeTabTitle')}
                    onClick={(event) => {
                      event.stopPropagation();
                      requestCloseTabs([tabPath]);
                    }}
                  >
                    <X size={13} aria-hidden="true" />
                  </button>
                </div>
              </ContextMenu.Trigger>
              <ContextMenu.Portal>
                <ContextMenu.Content className="menu-panel" collisionPadding={10}>
                  {tabMenu(tabPath, ContextMenu)}
                </ContextMenu.Content>
              </ContextMenu.Portal>
            </ContextMenu.Root>
          );
        })}

        {canTalk && (
          <button
            type="button"
            className="code-tab-new"
            aria-label={t('newTabBtnTitle')}
            title={t('newTabBtnTitle')}
            onClick={handleOpenNewFileDialog}
          >
            <Plus size={15} aria-hidden="true" />
          </button>
        )}
      </div>

      {/* Main split: FileBrowser left + Editor body right */}
      <div className="gl-studio-body">
        {fileBrowserOpen && (
          <div className="code-browser-col" style={{ width: `${effectiveBrowserWidth}px` }}>
            <FileBrowser
              thread={thread}
              files={files}
              activeFile={activePath}
              canTalk={canTalk}
              fontSize={fontSize}
              onZoom={zoomBy}
            />
            {onFileBrowserWidthChange && (
              <PanelResizeHandle
                orientation="vertical"
                edge="right"
                value={effectiveBrowserWidth}
                min={browserBounds.min}
                max={effectiveBrowserMax}
                defaultValue={browserBounds.defaultValue}
                ariaLabel={t('resizeFileBrowserAria')}
                onChange={onFileBrowserWidthChange}
              />
            )}
          </div>
        )}

        <div className="gl-studio-editor-col">
          {activePath ? (
            <>
              {/* File Action Bar (meka-studio .code-file-bar) */}
              <div className="code-file-bar">
                <span className="code-file-path mono" title={`workspaces/${slug}/${activePath}`}>
                  {`\u200e${activePath}\u200e`}
                </span>

                {activeChange && activeChange.kind !== 'ignored' && (
                  <span
                    className={`code-git-pill git-${activeChange.kind}`}
                    title={markWords({ kind: activeChange.kind, own: true }, false, locale)}
                  >
                    {LETTERS[activeChange.kind]}
                  </span>
                )}

                {!canTalk && <span className="gl-badge warn">{tc('permRead')}</span>}

                {isMarkdown && !activeDeleted && !comparing && (
                  <button
                    type="button"
                    className={`code-bar-btn${previewingMd ? ' active' : ''}`}
                    onClick={() => setFileMarkdownPreview(thread.id, activePath, !previewingMd)}
                    title={previewingMd ? t('tabEditFile') : t('tabPreviewMd')}
                  >
                    {previewingMd ? (
                      <Code size={13} aria-hidden="true" />
                    ) : (
                      <BookOpen size={13} aria-hidden="true" />
                    )}
                    <span>{previewingMd ? t('tabEditFile') : t('tabPreviewMd')}</span>
                  </button>
                )}

                {comparing && (
                  <>
                    {diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                    <button
                      type="button"
                      className="code-icon-btn"
                      aria-label={t('diffPrevChange')}
                      title={t('diffPrevChange')}
                      onClick={() => controlsRef.current?.previous()}
                    >
                      <ChevronUp size={15} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="code-icon-btn"
                      aria-label={t('diffNextChange')}
                      title={t('diffNextChange')}
                      onClick={() => controlsRef.current?.next()}
                    >
                      <ChevronDown size={15} aria-hidden="true" />
                    </button>
                    <button
                      type="button"
                      className="code-icon-btn"
                      aria-label={t('diffSideBySide')}
                      aria-pressed={compareSideBySide}
                      title={t('diffSideBySide')}
                      onClick={() => setCompareSideBySide(!compareSideBySide)}
                    >
                      <Columns2 size={15} aria-hidden="true" />
                    </button>
                  </>
                )}

                {hasHeadBaseline && !activeDeleted && (
                  <button
                    type="button"
                    className="code-icon-btn"
                    aria-label={t('tabCompareHead')}
                    aria-pressed={comparing}
                    title={t('tabCompareHead')}
                    onClick={() => setFileCompareMode(thread.id, activePath, !comparing)}
                  >
                    <GitCompareArrows size={15} aria-hidden="true" />
                  </button>
                )}

                <button
                  type="button"
                  className="code-icon-btn"
                  aria-label={t('toggleWrapTitle')}
                  aria-pressed={editorWordWrap}
                  title={`${t('toggleWrapTitle')} (${apple ? '⌥Z' : 'Alt+Z'})`}
                  onClick={() => setEditorWordWrap(!editorWordWrap)}
                >
                  <WrapText size={15} aria-hidden="true" />
                </button>

                {canTalk && (
                  <button
                    type="button"
                    className="code-icon-btn"
                    aria-label={t('mentionPathBtn')}
                    title={t('mentionPathTitle')}
                    onClick={() => insertTextIntoComposer(thread.id, `chobits-file://${activePath} `)}
                  >
                    <AtSign size={15} aria-hidden="true" />
                  </button>
                )}

                {!activeDeleted && (
                  <button
                    type="button"
                    className={`code-icon-btn${isDirty && canTalk ? ' is-save-ready' : ''}`}
                    aria-label={tc('save')}
                    title={`${tc('save')} (${apple ? '⌘S' : 'Ctrl+S'})`}
                    disabled={!isDirty || !canTalk}
                    onClick={() => saveWorkspaceFile(thread.id, activePath)}
                  >
                    <Save size={15} aria-hidden="true" />
                  </button>
                )}

                <DropdownMenu.Root modal={false}>
                  <DropdownMenu.Trigger asChild>
                    <button
                      type="button"
                      className="code-icon-btn"
                      aria-label={t('moreActions')}
                      title={t('moreActions')}
                    >
                      <MoreHorizontal size={15} aria-hidden="true" />
                    </button>
                  </DropdownMenu.Trigger>
                  <DropdownMenu.Portal>
                    <DropdownMenu.Content
                      className="menu-panel"
                      align="end"
                      sideOffset={4}
                      collisionPadding={10}
                    >
                      {tabMenu(activePath, DropdownMenu)}
                    </DropdownMenu.Content>
                  </DropdownMenu.Portal>
                </DropdownMenu.Root>
              </div>

              {activeDeleted && activeHeadText !== undefined && (
                <div className="code-conflict" role="status">
                  <span>{t('deletedHeadNotice')}</span>
                  {canTalk && (
                    <button
                      type="button"
                      className="btn-sm"
                      onClick={() => createWorkspaceFile(thread.id, activePath, activeHeadText)}
                    >
                      <RotateCcw size={12} aria-hidden="true" />
                      {t('restoreDeletedFile')}
                    </button>
                  )}
                </div>
              )}

              {/* Editor body: Markdown preview, Diff Compare, or Monaco Surface */}
              {previewingMd ? (
                <div className="code-preview" style={{ fontSize }}>
                  <div className="markdown">
                    <GfmMarkdown text={activeText} />
                  </div>
                </div>
              ) : comparing && activeHeadText !== undefined ? (
                <MonacoCompareSurface
                  threadId={thread.id}
                  filePath={activePath}
                  original={activeHeadText}
                  modifiedValue={activeDeleted ? '' : activeText}
                  fileExists={!activeDeleted}
                  chosenLanguage={chosenLanguage}
                  theme={theme}
                  readOnly={!canTalk}
                  fontSize={fontSize}
                  wordWrap={editorWordWrap}
                  sideBySide={compareSideBySide}
                  controlsRef={controlsRef}
                  onChange={(next) => {
                    if (!activeDeleted) updateWorkspaceFileContent(thread.id, activePath, next);
                  }}
                  onSave={() => {
                    if (canTalk && !activeDeleted) saveWorkspaceFile(thread.id, activePath);
                  }}
                  onZoom={zoomBy}
                  onStats={(added, removed) =>
                    setDiffStats((prev) =>
                      prev && prev[0] === added && prev[1] === removed ? prev : [added, removed],
                    )
                  }
                  onLanguageName={setHighlightedLang}
                />
              ) : (
                <MonacoSurface
                  threadId={thread.id}
                  filePath={activePath}
                  value={activeText}
                  chosenLanguage={chosenLanguage}
                  theme={theme}
                  readOnly={!canTalk}
                  fontSize={fontSize}
                  wordWrap={editorWordWrap}
                  onChange={(next) => updateWorkspaceFileContent(thread.id, activePath, next)}
                  onSave={() => {
                    if (canTalk) saveWorkspaceFile(thread.id, activePath);
                  }}
                  onWrapToggle={() => setEditorWordWrap(!editorWordWrap)}
                  onZoom={zoomBy}
                  onCursorChange={setCursorPos}
                  onLanguageName={setHighlightedLang}
                  onIndentation={setIndentation}
                  onEol={setEolLabel}
                />
              )}

              {/* Bottom Editor Status Line (meka-studio .code-status) */}
              <div className="code-status">
                <span>
                  {t('editorCursorPos', {
                    line: cursorPos.lineNumber,
                    col: cursorPos.column,
                  })}
                  {cursorPos.selectedLength > 0
                    ? ` ${t('editorSelectedChars', { count: cursorPos.selectedLength })}`
                    : ''}
                </span>
                {isDirty && <span className="code-status-dirty">{t('unsavedBadge')}</span>}
                <span className="code-status-gap" />
                {fontSize !== DEFAULT_FONT_SIZE && (
                  <button
                    type="button"
                    className="code-status-language"
                    title={t('zoomResetTitle', { size: fontSize })}
                    onClick={() => zoomBy(0)}
                  >
                    {fontSize}px
                  </button>
                )}
                <span>{formatSize(activeBytes)}</span>
                <span>{indentation}</span>
                <span>{eolLabel}</span>
                <span>UTF-8</span>
                <LanguagePicker
                  name={highlightedLang}
                  chosen={chosenLanguage}
                  languages={listEditorLanguages}
                  onChoose={(langId) => setFileLanguageOverride(thread.id, activePath, langId)}
                />
              </div>
            </>
          ) : (
            <div className="gl-studio-empty">
              <div>{t('emptyEditorTitle')}</div>
              <div style={{ fontSize: 11.5 }}>{t('emptyEditorHint')}</div>
              {!fileBrowserOpen && (
                <button type="button" className="btn-sm btn-confirm" onClick={toggleFileBrowser}>
                  {t('openWorkdirFilesBtn')}
                </button>
              )}
            </div>
          )}
        </div>
      </div>

      {/* New workspace file dialog */}
      {newFileModalOpen && (
        <div
          className="overlay center"
          role="dialog"
          aria-modal="true"
          aria-label={t('newFileDialogTitle')}
          onClick={() => setNewFileModalOpen(false)}
        >
          <div className="modal" style={{ width: 'min(440px, 100%)' }} onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <strong>{t('newFileDialogTitle')}</strong>
              <button
                type="button"
                className="btn-subtle"
                onClick={() => setNewFileModalOpen(false)}
              >
                ×
              </button>
            </div>
            <form className="modal-body" onSubmit={handleCreateFromModal}>
              <p style={{ margin: 0, fontSize: 12.5, color: 'var(--text-secondary)' }}>
                {t('newFileDialogDesc')}
              </p>
              <label style={{ display: 'flex', flexDirection: 'column', gap: 6, fontSize: 12.5 }}>
                <span style={{ fontWeight: 600 }}>{t('newFilePathLabel')}</span>
                <input
                  type="text"
                  className="mono"
                  style={{ padding: '7px 10px' }}
                  value={newFileInput}
                  onChange={(e) => setNewFileInput(e.target.value)}
                  placeholder={t('newFilePlaceholder')}
                  autoFocus
                />
              </label>
              <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8 }}>
                <button type="button" onClick={() => setNewFileModalOpen(false)}>
                  {tc('cancel')}
                </button>
                <button
                  type="submit"
                  className="btn-confirm"
                  disabled={!newFileInput.trim().replace(/^\/+|\/+$/g, '')}
                >
                  {t('createBtn')}
                </button>
              </div>
            </form>
          </div>
        </div>
      )}

      {/* Unsaved changes confirmation dialog on tab close */}
      {closingQueue && (
        <div
          className="overlay center"
          role="dialog"
          aria-modal="true"
          aria-label={t('closeUnsavedTitle')}
          onClick={() => setClosingQueue(null)}
        >
          <div className="modal" style={{ width: 'min(440px, 100%)' }} onClick={(e) => e.stopPropagation()}>
            <div className="modal-head">
              <strong>{t('closeUnsavedTitle')}</strong>
              <button type="button" className="btn-subtle" onClick={() => setClosingQueue(null)}>
                ×
              </button>
            </div>
            <div className="modal-body">
              {(() => {
                const dirtyPaths = closingQueue.filter(isPathDirty);
                const msg =
                  dirtyPaths.length === 1 && dirtyPaths[0]
                    ? t('closeUnsavedOne', { name: basename(dirtyPaths[0]) })
                    : t('closeUnsavedMany', { count: dirtyPaths.length });
                return (
                  <>
                    <p style={{ margin: 0, fontSize: 13 }}>{msg}</p>
                    <div style={{ display: 'flex', justifyContent: 'flex-end', gap: 8, flexWrap: 'wrap' }}>
                      <button type="button" onClick={() => setClosingQueue(null)}>
                        {tc('cancel')}
                      </button>
                      <button
                        type="button"
                        className="btn-danger"
                        onClick={() => {
                          closeEditorTabs(thread.id, closingQueue);
                          setClosingQueue(null);
                        }}
                      >
                        {t('dontSaveBtn')}
                      </button>
                      <button
                        type="button"
                        className="btn-confirm"
                        onClick={() => {
                          for (const p of dirtyPaths) {
                            saveWorkspaceFile(thread.id, p);
                          }
                          closeEditorTabs(thread.id, closingQueue);
                          setClosingQueue(null);
                        }}
                      >
                        {t('saveAndCloseBtn')}
                      </button>
                    </div>
                  </>
                );
              })()}
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
