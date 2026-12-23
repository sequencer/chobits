import {
  useEffect,
  useId,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
} from 'react';
import {
  Button,
  IconButton,
  Modal,
  OverflowMenu,
  OverflowMenuItem,
  Tag,
  TextInput,
} from '@carbon/react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import {
  Add,
  At,
  Book,
  ChevronDown,
  ChevronUp,
  Close,
  Code,
  Column,
  Compare,
  Copy,
  Download,
  FolderOpen,
  OpenPanelLeft,
  OverflowMenuHorizontal,
  Pin,
  Reset,
  Save,
  SplitScreen,
  TextWrap,
  Undo,
} from '@carbon/icons-react';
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
import { FloatingContextMenu, type ContextMenuAction } from './FileTree';
import { LanguagePicker } from './LanguagePicker';
import { LineCounts } from './LineCounts';
import {
  listEditorLanguages,
  MonacoCompareSurface,
  MonacoSurface,
  type CompareControls,
} from './MonacoSurface';
import { appleKeyboard } from './textZoom';
import './editor.scss';

const DEFAULT_FONT_SIZE = 13;
const MIN_FONT_SIZE = 10;
const MAX_FONT_SIZE = 28;
const ZOOM_STORAGE_KEY = 'chobits.editorFontSize';

type MarkdownViewMode = 'code' | 'split' | 'preview';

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
 * Carbon Monaco Editor + Shiki + Diff Compare + Markdown Split/Preview + FileBrowser workbench.
 */
export function StudioEditorPane({
  thread,
  fileBrowserWidth,
  rightPaneWidth,
  onFileBrowserWidthChange,
}: StudioEditorPaneProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const newFileInputId = useId();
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
  const canTalk = access.canTalk;
  const files = filesByThread[thread.id] ?? [];
  const repo = gitByThread[thread.id];
  const slug = getThreadWorkspaceSlug(thread);
  const repoRoot = `/workspaces/${slug}`;

  const gitStatus = useMemo(
    () => deriveWorkspaceGitStatus(repoRoot, files, repo),
    [repoRoot, files, repo],
  );
  const marks = useMemo(() => gitMarks(gitStatus), [gitStatus]);

  const openTabs = useMemo(() => {
    const raw = openTabsByThread[thread.id] ?? [];
    return raw.filter(
      (tabPath) =>
        files.some((f) => f.path === tabPath) ||
        Boolean(repo && Object.prototype.hasOwnProperty.call(repo.headFiles, tabPath)),
    );
  }, [files, openTabsByThread, repo, thread.id]);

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
  const [mdSplitMap, setMdSplitMap] = useState<Record<string, boolean>>({});
  const activeMdKey = activePath ? `${thread.id}::${activePath}` : '';
  const storedPreview = activePath ? (markdownPreviewByThread[thread.id]?.[activePath] ?? true) : false;
  const markdownMode: MarkdownViewMode =
    !isMarkdown || activeDeleted || comparing
      ? 'code'
      : mdSplitMap[activeMdKey]
        ? 'split'
        : storedPreview
          ? 'preview'
          : 'code';

  const setMarkdownMode = (mode: MarkdownViewMode) => {
    if (!activePath) return;
    setMdSplitMap((prev) => ({ ...prev, [activeMdKey]: mode === 'split' }));
    if (mode !== 'split') {
      setFileMarkdownPreview(thread.id, activePath, mode === 'preview');
    }
  };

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
  const [tabContextMenu, setTabContextMenu] = useState<{
    tabPath: string;
    position: { x: number; y: number };
  } | null>(null);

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
    const strip = tabStripRef.current;
    const activeTab = strip?.querySelector<HTMLElement>('.cb-editor-tab[data-selected]');
    if (!strip || !activeTab) return;
    const tabLeft = activeTab.offsetLeft;
    const tabRight = tabLeft + activeTab.offsetWidth;
    if (tabLeft < strip.scrollLeft) {
      strip.scrollLeft = tabLeft;
    } else if (tabRight > strip.scrollLeft + strip.clientWidth) {
      strip.scrollLeft = tabRight - strip.clientWidth;
    }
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

  const revertLabel = locale === 'zh-CN' ? '撤销未保存更改' : 'Revert changes';
  const copyContentLabel = locale === 'zh-CN' ? '复制文件内容' : 'Copy file content';
  const mdSplitLabel = locale === 'zh-CN' ? '分屏预览 Markdown' : 'Split Markdown view';

  const buildTabMenuActions = (tabPath: string): ContextMenuAction[] => {
    const isPreview = previewTab === tabPath;
    const savedTabsToClose = openTabs.filter((p) => !isPathDirty(p));
    const currentFile = files.find((f) => f.path === tabPath);
    const currentDirty = Boolean(currentFile && currentFile.content !== currentFile.savedContent);

    const actions: ContextMenuAction[] = [];

    if (isPreview) {
      actions.push({
        id: 'pin',
        label: t('tabKeepOpen'),
        icon: <Pin size={16} aria-hidden="true" />,
        onSelect: () => pinEditorTab(thread.id, tabPath),
      });
    }

    actions.push(
      {
        id: 'close',
        label: t('tabClose'),
        icon: <Close size={16} aria-hidden="true" />,
        onSelect: () => requestCloseTabs([tabPath]),
      },
      {
        id: 'close-others',
        label: t('tabCloseOthers'),
        disabled: openTabs.length < 2,
        onSelect: () => requestCloseTabs(openTabs.filter((each) => each !== tabPath)),
      },
      {
        id: 'close-saved',
        label: t('tabCloseSaved'),
        disabled: savedTabsToClose.length === 0,
        onSelect: () => requestCloseTabs(savedTabsToClose),
      },
      {
        id: 'close-all',
        label: t('tabCloseAll'),
        onSelect: () => requestCloseTabs([...openTabs]),
      },
      {
        id: 'reveal',
        label: t('tabRevealInFiles'),
        icon: <FolderOpen size={16} aria-hidden="true" />,
        hasDivider: true,
        onSelect: () => requestRevealInFiles(thread.id, tabPath),
      },
    );

    if (canTalk) {
      actions.push({
        id: 'mention',
        label: t('ctxMention'),
        icon: <At size={16} aria-hidden="true" />,
        onSelect: () => insertTextIntoComposer(thread.id, `chobits-file://${tabPath} `),
      });
    }

    if (currentFile && currentDirty && canTalk) {
      actions.push({
        id: 'revert',
        label: revertLabel,
        icon: <Undo size={16} aria-hidden="true" />,
        onSelect: () => updateWorkspaceFileContent(thread.id, tabPath, currentFile.savedContent),
      });
    }

    if (currentFile) {
      actions.push(
        {
          id: 'copy-content',
          label: copyContentLabel,
          icon: <Copy size={16} aria-hidden="true" />,
          onSelect: () => void copyClipboard(currentFile.content),
        },
        {
          id: 'download',
          label: t('tabDownloadFile'),
          icon: <Download size={16} aria-hidden="true" />,
          onSelect: () => downloadFileText(basename(currentFile.path), currentFile.content),
        },
      );
    }

    actions.push({
      id: 'copy-path',
      label: t('tabCopyPath'),
      icon: <Copy size={16} aria-hidden="true" />,
      onSelect: () => void copyClipboard(tabPath),
    });

    return actions;
  };

  const activeText = activeFileObj ? activeFileObj.content : '';
  const activeBytes = utf8ByteLength(activeText);
  const apple = appleKeyboard();
  const activeDirHint = activePath ? parent(activePath) : '';

  const handleOpenNewFileDialog = () => {
    setNewFileInput(activeDirHint ? `${activeDirHint}/` : '');
    setNewFileModalOpen(true);
  };

  const handleCreateFromModal = () => {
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

  const previewFontStyle = {
    '--editor-font-size': `${fontSize}px`,
  } as CSSProperties;

  const dirtyClosingPaths = closingQueue ? closingQueue.filter(isPathDirty) : [];
  const closingMessage =
    dirtyClosingPaths.length === 1 && dirtyClosingPaths[0]
      ? t('closeUnsavedOne', { name: basename(dirtyClosingPaths[0]) })
      : t('closeUnsavedMany', { count: dirtyClosingPaths.length });

  const activeTabOverflowActions = activePath ? buildTabMenuActions(activePath) : [];

  return (
    <section className="cb-editor-pane" aria-label={t('tabStudioEditor')}>
      {/* Top tab strip */}
      <div
        ref={tabStripRef}
        className="cb-editor-tabs"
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
          const tab = target?.closest<HTMLElement>('.cb-editor-tab')?.dataset.tab;
          if (
            event.button !== 0 ||
            tab === undefined ||
            target?.closest('.cb-editor-tab-close')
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
          const idx = [...event.currentTarget.querySelectorAll<HTMLElement>('.cb-editor-tab')].filter(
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
        <div className="cb-editor-tab-tool">
          <IconButton
            kind="ghost"
            size="sm"
            label={t('browseWorkdirTitle')}
            isSelected={fileBrowserOpen}
            onClick={toggleFileBrowser}
          >
            <OpenPanelLeft size={16} aria-hidden="true" />
          </IconButton>
        </div>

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
            <div
              key={tabPath}
              className="cb-editor-tab"
              data-tab={tabPath}
              data-selected={isSelected || undefined}
              data-preview={isPreview || undefined}
              data-dirty={tabDirty || undefined}
              data-deleted={isDeleted || undefined}
              data-git={tabMark?.kind}
              title={tabPath}
              onContextMenu={(event) => {
                event.preventDefault();
                setTabContextMenu({
                  tabPath,
                  position: { x: event.clientX, y: event.clientY },
                });
              }}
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
                className="cb-editor-tab-btn"
                onClick={() => openWorkspaceFile(thread.id, tabPath, { preview: isPreview })}
                onDoubleClick={() => pinEditorTab(thread.id, tabPath)}
              >
                <img
                  className="cb-editor-tab-icon"
                  src={iconUrl(fileIconName(base), dark)}
                  alt=""
                  draggable={false}
                />
                <span className="cb-editor-tab-label">{base}</span>
                {disambiguate && <span className="cb-editor-tab-dir">{parentDir}</span>}
                {tabDirty && (
                  <span
                    className="cb-editor-tab-dirty-dot"
                    aria-label={t('unsavedBadge')}
                    title={t('unsavedBadge')}
                  />
                )}
              </button>
              <button
                type="button"
                className="cb-editor-tab-close"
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
                <Close size={14} aria-hidden="true" />
              </button>
            </div>
          );
        })}

        {canTalk && (
          <div className="cb-editor-tab-add">
            <IconButton
              kind="ghost"
              size="sm"
              label={t('newTabBtnTitle')}
              onClick={handleOpenNewFileDialog}
            >
              <Add size={16} aria-hidden="true" />
            </IconButton>
          </div>
        )}
      </div>

      {/* Main split: FileBrowser left + Editor body right */}
      <div className="cb-editor-body">
        {fileBrowserOpen && (
          <div className="cb-browser-col" style={{ width: `${effectiveBrowserWidth}px` }}>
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

        <div className="cb-editor-col">
          {activePath ? (
            <>
              {/* Editor Action Toolbar */}
              <div className="cb-editor-toolbar" role="toolbar" aria-label={t('tabStudioEditor')}>
                <div className="cb-editor-file-meta">
                  <span
                    className="cb-editor-file-path"
                    title={`workspaces/${slug}/${activePath}`}
                  >
                    {`\u200e${activePath}\u200e`}
                  </span>

                  {activeChange && activeChange.kind !== 'ignored' && (
                    <span
                      className="cb-editor-git-letter"
                      data-git={activeChange.kind}
                      title={markWords({ kind: activeChange.kind, own: true }, false, locale)}
                    >
                      {LETTERS[activeChange.kind]}
                    </span>
                  )}

                  {!canTalk && (
                    <Tag size="sm" type="warm-gray">
                      {tc('permRead')}
                    </Tag>
                  )}
                </div>

                <div className="cb-editor-toolbar-actions">
                  {isMarkdown && !activeDeleted && !comparing && (
                    <div
                      className="cb-editor-toolbar-group"
                      role="group"
                      aria-label={t('tabPreviewMd')}
                    >
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('tabEditFile')}
                        isSelected={markdownMode === 'code'}
                        onClick={() => setMarkdownMode('code')}
                      >
                        <Code size={16} aria-hidden="true" />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={mdSplitLabel}
                        isSelected={markdownMode === 'split'}
                        onClick={() => setMarkdownMode('split')}
                      >
                        <SplitScreen size={16} aria-hidden="true" />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('tabPreviewMd')}
                        isSelected={markdownMode === 'preview'}
                        onClick={() => setMarkdownMode('preview')}
                      >
                        <Book size={16} aria-hidden="true" />
                      </IconButton>
                    </div>
                  )}

                  {comparing && (
                    <div className="cb-editor-toolbar-group">
                      {diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('diffPrevChange')}
                        onClick={() => controlsRef.current?.previous()}
                      >
                        <ChevronUp size={16} aria-hidden="true" />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('diffNextChange')}
                        onClick={() => controlsRef.current?.next()}
                      >
                        <ChevronDown size={16} aria-hidden="true" />
                      </IconButton>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={t('diffSideBySide')}
                        isSelected={compareSideBySide}
                        onClick={() => setCompareSideBySide(!compareSideBySide)}
                      >
                        <Column size={16} aria-hidden="true" />
                      </IconButton>
                    </div>
                  )}

                  {hasHeadBaseline && !activeDeleted && (
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={t('tabCompareHead')}
                      isSelected={comparing}
                      onClick={() => setFileCompareMode(thread.id, activePath, !comparing)}
                    >
                      <Compare size={16} aria-hidden="true" />
                    </IconButton>
                  )}

                  <IconButton
                    kind="ghost"
                    size="sm"
                    label={`${t('toggleWrapTitle')} (${apple ? '⌥Z' : 'Alt+Z'})`}
                    isSelected={editorWordWrap}
                    onClick={() => setEditorWordWrap(!editorWordWrap)}
                  >
                    <TextWrap size={16} aria-hidden="true" />
                  </IconButton>

                  {canTalk && (
                    <IconButton
                      kind="ghost"
                      size="sm"
                      label={t('mentionPathTitle')}
                      onClick={() =>
                        insertTextIntoComposer(thread.id, `chobits-file://${activePath} `)
                      }
                    >
                      <At size={16} aria-hidden="true" />
                    </IconButton>
                  )}

                  {!activeDeleted && activeFileObj && (
                    <>
                      <IconButton
                        kind="ghost"
                        size="sm"
                        label={revertLabel}
                        disabled={!isDirty || !canTalk}
                        onClick={() =>
                          updateWorkspaceFileContent(
                            thread.id,
                            activePath,
                            activeFileObj.savedContent,
                          )
                        }
                      >
                        <Undo size={16} aria-hidden="true" />
                      </IconButton>
                      <IconButton
                        kind={isDirty && canTalk ? 'primary' : 'ghost'}
                        size="sm"
                        label={`${tc('save')} (${apple ? '⌘S' : 'Ctrl+S'})`}
                        disabled={!isDirty || !canTalk}
                        onClick={() => saveWorkspaceFile(thread.id, activePath)}
                      >
                        <Save size={16} aria-hidden="true" />
                      </IconButton>
                    </>
                  )}

                  <OverflowMenu
                    size="sm"
                    flipped
                    iconDescription={t('moreActions')}
                    aria-label={t('moreActions')}
                    renderIcon={OverflowMenuHorizontal}
                  >
                    {activeTabOverflowActions.map((action) => (
                      <OverflowMenuItem
                        key={action.id}
                        itemText={action.label}
                        disabled={action.disabled}
                        isDelete={action.danger}
                        hasDivider={action.hasDivider}
                        onClick={action.onSelect}
                      />
                    ))}
                  </OverflowMenu>
                </div>
              </div>

              {activeDeleted && activeHeadText !== undefined && (
                <div className="cb-editor-conflict" role="status">
                  <span>{t('deletedHeadNotice')}</span>
                  {canTalk && (
                    <Button
                      kind="ghost"
                      size="sm"
                      renderIcon={Reset}
                      onClick={() => createWorkspaceFile(thread.id, activePath, activeHeadText)}
                    >
                      {t('restoreDeletedFile')}
                    </Button>
                  )}
                </div>
              )}

              {/* Editor body: Markdown preview, Markdown split, Diff Compare, or Monaco Surface */}
              {markdownMode === 'preview' ? (
                <div className="cb-code-preview" style={previewFontStyle}>
                  <div className="cb-code-preview-inner">
                    <GfmMarkdown text={activeText} />
                  </div>
                </div>
              ) : markdownMode === 'split' ? (
                <div className="cb-md-split">
                  <div className="cb-md-split-editor">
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
                  </div>
                  <div className="cb-code-preview" style={previewFontStyle}>
                    <div className="cb-code-preview-inner">
                      <GfmMarkdown text={activeText} />
                    </div>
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

              {/* Carbon Status Bar */}
              <div className="cb-editor-status">
                <span>
                  {t('editorCursorPos', {
                    line: cursorPos.lineNumber,
                    col: cursorPos.column,
                  })}
                  {cursorPos.selectedLength > 0
                    ? ` ${t('editorSelectedChars', { count: cursorPos.selectedLength })}`
                    : ''}
                </span>
                {isDirty && <span className="cb-editor-status-dirty">{t('unsavedBadge')}</span>}
                {comparing && diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                <span className="cb-editor-status-gap" />
                {fontSize !== DEFAULT_FONT_SIZE && (
                  <button
                    type="button"
                    className="cb-status-trigger"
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
            <div className="cb-editor-empty">
              <NoDataEmptyState
                size="sm"
                illustrationTheme={dark ? 'dark' : 'light'}
                title={t('emptyEditorTitle')}
                subtitle={t('emptyEditorHint')}
                action={
                  !fileBrowserOpen
                    ? {
                        text: t('openWorkdirFilesBtn'),
                        kind: 'primary',
                        onClick: toggleFileBrowser,
                      }
                    : undefined
                }
              />
            </div>
          )}
        </div>
      </div>

      {/* Tab right-click context menu */}
      <FloatingContextMenu
        position={tabContextMenu?.position ?? null}
        actions={tabContextMenu ? buildTabMenuActions(tabContextMenu.tabPath) : []}
        ariaLabel={t('openWorkspaceFilesAria')}
        onClose={() => setTabContextMenu(null)}
      />

      {/* New workspace file Carbon Modal */}
      <Modal
        open={newFileModalOpen}
        size="sm"
        modalHeading={t('newFileDialogTitle')}
        primaryButtonText={t('createBtn')}
        secondaryButtonText={tc('cancel')}
        primaryButtonDisabled={!newFileInput.trim().replace(/^\/+|\/+$/g, '')}
        shouldSubmitOnEnter
        onRequestClose={() => setNewFileModalOpen(false)}
        onRequestSubmit={handleCreateFromModal}
      >
        <p className="cb-modal-desc">{t('newFileDialogDesc')}</p>
        <TextInput
          data-modal-primary-focus
          id={newFileInputId}
          labelText={t('newFilePathLabel')}
          placeholder={t('newFilePlaceholder')}
          value={newFileInput}
          onChange={(event) => setNewFileInput(event.target.value)}
        />
      </Modal>

      {/* Unsaved changes confirmation Carbon Modal */}
      <Modal
        open={Boolean(closingQueue)}
        size="sm"
        modalHeading={t('closeUnsavedTitle')}
        primaryButtonText={t('saveAndCloseBtn')}
        secondaryButtons={[
          {
            buttonText: tc('cancel'),
            onClick: () => setClosingQueue(null),
          },
          {
            buttonText: t('dontSaveBtn'),
            onClick: () => {
              if (closingQueue) {
                closeEditorTabs(thread.id, closingQueue);
              }
              setClosingQueue(null);
            },
          },
        ]}
        onRequestClose={() => setClosingQueue(null)}
        onRequestSubmit={() => {
          if (closingQueue) {
            for (const p of dirtyClosingPaths) {
              saveWorkspaceFile(thread.id, p);
            }
            closeEditorTabs(thread.id, closingQueue);
          }
          setClosingQueue(null);
        }}
      >
        <p className="cb-modal-desc">{closingMessage}</p>
      </Modal>
    </section>
  );
}
