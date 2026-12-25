import { lazy, memo, Suspense, useCallback, useEffect, useId, useMemo, useRef, useState, type CSSProperties } from 'react';
import { Button, Modal, TextInput } from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { NoDataEmptyState } from '@carbon/ibm-products';
import '../../lib/carbonSetup';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-modal.scss';
import { Add, At, Book, ChevronDown, ChevronUp, Close, Code, Column, Compare, Copy, Download, FolderOpen, OpenPanelLeft, Pin, Reset, Save, SplitScreen, TextWrap, Undo } from '@carbon/icons-react';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { LETTERS, markWords } from '../../files/git';
import { fileIconName, iconUrl } from '../../files/icons';
import { basename, formatSize, parent } from '../../files/paths';
import { deriveWorkspaceGitRepos, utf8ByteLength } from '../../files/workspaceGit';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { computeEffectiveFileBrowserWidth, PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import { useSafeTimeout } from '../../lib/useTimers';
import type { Thread, WorkspaceFile } from '../../types/models';
import { copyToClipboard, downloadTextFile } from './editorUtils';
import { FileBrowser } from './FileBrowser';
import { ActionOverflowMenu, FloatingContextMenu, menuAction, ToolBtn, type ContextMenuAction } from './FileTree';
import { LanguagePicker, type LanguageOptionInfo } from './LanguagePicker';
import { LineCounts } from './LineCounts';
import type { CompareControls } from './MonacoCompareSurface';
import { appleKeyboard } from './textZoom';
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

function loadSavedFontSize(): number {
  try {
    const parsed = Number.parseInt(localStorage.getItem(ZOOM_STORAGE_KEY) ?? '', 10);
    if (Number.isFinite(parsed) && parsed >= MIN_FONT_SIZE && parsed <= MAX_FONT_SIZE) return parsed;
  } catch { /* ignore storage issues */ }
  return DEFAULT_FONT_SIZE;
}

export interface StudioEditorPaneProps {
  thread: Thread; fileBrowserWidth?: number; rightPaneWidth?: number;
  onFileBrowserWidthChange?: (next: number) => void;
}

/** Carbon Monaco Editor + Shiki + Diff Compare + Markdown Split/Preview + FileBrowser workbench. */
export const StudioEditorPane = memo(function StudioEditorPane({
  thread, fileBrowserWidth, rightPaneWidth, onFileBrowserWidthChange,
}: StudioEditorPaneProps) {
  const { locale, tc } = useI18n();
  const t = useSliceT(PANEL_MESSAGES);
  const newFileInputId = useId();
  const s = useStudioSelector(
    (st) => ({
      theme: st.theme, fileBrowserOpen: st.fileBrowserOpen,
      rawOpenTabs: st.openTabsByThread[thread.id] ?? EMPTY_STRINGS,
      previewTab: st.previewTabByThread[thread.id] ?? null,
      requestedActive: st.activeFileByThread[thread.id] ?? null,
      files: st.filesByThread[thread.id] ?? EMPTY_FILES,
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
  const marks = gitModel.marks;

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
  const activeHead = activePath ? gitModel.getHeadText(activePath) : undefined;
  const activeDeleted = Boolean(activePath && !activeFile && activeHead !== undefined);
  const isDirty = Boolean(activeFile && activeFile.content !== activeFile.savedContent);
  const activeChange = activePath ? marks.change(`${repoRoot}/${activePath}`) : undefined;
  const comparing = Boolean(activePath && (activeDeleted || (activeHead !== undefined && Boolean(s.compareMap?.[activePath]))));

  const isMarkdown = Boolean(activePath && /\.(md|markdown|mdx)$/i.test(activePath));
  const [mdSplitMap, setMdSplitMap] = useState<Record<string, boolean>>({});
  const activeMdKey = activePath ? `${thread.id}::${activePath}` : '';
  const markdownMode: MarkdownViewMode = !isMarkdown || activeDeleted || comparing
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
  const [newFileModalOpen, setNewFileModalOpen] = useState(false);
  const [newFileInput, setNewFileInput] = useState('');
  const [closingQueue, setClosingQueue] = useState<string[] | null>(null);
  const [tabContextMenu, setTabContextMenu] = useState<{ tabPath: string; position: { x: number; y: number } } | null>(null);

  const controlsRef = useRef<CompareControls | null>(null);
  const tabStripRef = useRef<HTMLDivElement>(null);
  const dragRef = useRef<{ key: string; pointer: number; x: number; moved: boolean } | undefined>(undefined);
  const justDraggedRef = useRef(false);
  const dragTimer = useSafeTimeout();

  const zoomBy = useCallback((step: -1 | 0 | 1) => {
    setFontSize((prev) => {
      const next = step === 0 ? DEFAULT_FONT_SIZE : Math.max(MIN_FONT_SIZE, Math.min(MAX_FONT_SIZE, prev + step));
      try { localStorage.setItem(ZOOM_STORAGE_KEY, String(next)); } catch { /* ignore */ }
      return next;
    });
  }, []);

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

  const isPathDirty = (path: string) => { const f = fileByPath.get(path); return Boolean(f && f.content !== f.savedContent); };
  const requestCloseTabs = (paths: string[]) => {
    if (!paths.length) return;
    if (paths.some(isPathDirty)) setClosingQueue(paths); else actions.closeEditorTabs(thread.id, paths);
  };
  const endTabDrag = (pointerId: number) => {
    const cur = dragRef.current;
    if (cur?.pointer !== pointerId) return;
    dragRef.current = undefined;
    if (cur.moved) { justDraggedRef.current = true; dragTimer.schedule(() => { justDraggedRef.current = false; }, 0); }
  };

  const revertLabel = t('tabRevertChanges');
  const copyContentLabel = t('tabCopyContent');
  const mdSplitLabel = t('tabSplitMarkdown');

  const buildTabMenuActions = (tabPath: string): ContextMenuAction[] => {
    const savedTabs = openTabs.filter((p) => !isPathDirty(p));
    const curFile = fileByPath.get(tabPath);
    const list: ContextMenuAction[] = [];
    if (s.previewTab === tabPath) list.push(menuAction('pin', t('tabKeepOpen'), () => actions.pinEditorTab(thread.id, tabPath), Pin));
    list.push(
      menuAction('close', t('tabClose'), () => requestCloseTabs([tabPath]), Close),
      menuAction('close-others', t('tabCloseOthers'), () => requestCloseTabs(openTabs.filter((p) => p !== tabPath)), undefined, { disabled: openTabs.length < 2 }),
      menuAction('close-saved', t('tabCloseSaved'), () => requestCloseTabs(savedTabs), undefined, { disabled: !savedTabs.length }),
      menuAction('close-all', t('tabCloseAll'), () => requestCloseTabs([...openTabs])),
      menuAction('reveal', t('tabRevealInFiles'), () => actions.requestRevealInFiles(thread.id, tabPath), FolderOpen, { hasDivider: true }),
    );
    if (s.canTalk) list.push(menuAction('mention', t('ctxMention'), () => actions.insertTextIntoComposer(thread.id, `chobits-file://${tabPath} `), At));
    if (curFile && curFile.content !== curFile.savedContent && s.canTalk) list.push(menuAction('revert', revertLabel, () => actions.updateWorkspaceFileContent(thread.id, tabPath, curFile.savedContent), Undo));
    if (curFile) {
      list.push(
        menuAction('copy-content', copyContentLabel, () => void copyToClipboard(curFile.content), Copy),
        menuAction('download', t('tabDownloadFile'), () => downloadTextFile(basename(curFile.path), curFile.content), Download),
      );
    }
    list.push(menuAction('copy-path', t('tabCopyPath'), () => void copyToClipboard(tabPath), Copy));
    return list;
  };

  const activeText = activeFile ? activeFile.content : '';
  const apple = appleKeyboard();
  const resolvedRightPaneWidth = rightPaneWidth ?? PANEL_SIZE_BOUNDS.rightWideWidth.defaultValue;
  const isCompactPane = resolvedRightPaneWidth <= 480;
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
  const dirtyClosingPaths = closingQueue ? closingQueue.filter(isPathDirty) : [];
  const closingMessage = dirtyClosingPaths.length === 1 && dirtyClosingPaths[0]
    ? t('closeUnsavedOne', { name: basename(dirtyClosingPaths[0]) }) : t('closeUnsavedMany', { count: dirtyClosingPaths.length });

  const onMonacoChange = useCallback((next: string) => { if (activePath && !activeDeleted) actions.updateWorkspaceFileContent(thread.id, activePath, next); }, [actions, activeDeleted, activePath, thread.id]);
  const onMonacoSave = useCallback(() => { if (s.canTalk && activePath && !activeDeleted) actions.saveWorkspaceFile(thread.id, activePath); }, [actions, activeDeleted, activePath, s.canTalk, thread.id]);
  const onWrapToggle = useCallback(() => actions.setEditorWordWrap(!s.editorWordWrap), [actions, s.editorWordWrap]);
  const onDiffStats = useCallback((a: number, r: number) => setDiffStats((p) => (p && p[0] === a && p[1] === r ? p : [a, r])), []);
  const onChooseLang = useCallback((id: string | undefined) => { if (activePath) actions.setFileLanguageOverride(thread.id, activePath, id); }, [actions, activePath, thread.id]);
  const closeTabMenu = useCallback(() => setTabContextMenu(null), []);

  const monacoSurface = activePath ? (
    <Suspense fallback={EDITOR_SUSPENSE_FALLBACK}>
      <MonacoSurface
        threadId={thread.id} filePath={activePath} value={activeText} chosenLanguage={chosenLanguage}
        theme={s.theme} readOnly={!s.canTalk} fontSize={fontSize} wordWrap={s.editorWordWrap}
        onChange={onMonacoChange} onSave={onMonacoSave} onWrapToggle={onWrapToggle} onZoom={zoomBy}
        onCursorChange={setCursorPos} onLanguageName={setHighlightedLang} onIndentation={setIndentation} onEol={setEolLabel}
      />
    </Suspense>
  ) : null;
  const mdPreview = (
    <div className="cb-code-preview" style={{ '--editor-font-size': `${fontSize}px` } as CSSProperties}>
      <div className="cb-code-preview-inner"><GfmMarkdown text={activeText} /></div>
    </div>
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
          const tabDirty = Boolean(file && file.content !== file.savedContent);
          const isSelected = tabPath === activePath;
          const isPreview = tabPath === s.previewTab;
          const isDeleted = !file && gitModel.getHeadText(tabPath) !== undefined;
          const tabMark = marks.get(`${repoRoot}/${tabPath}`, false);

          return (
            <div
              key={tabPath} className="cb-editor-tab" data-tab={tabPath} title={tabPath}
              data-selected={isSelected || undefined} data-preview={isPreview || undefined}
              data-dirty={tabDirty || undefined} data-deleted={isDeleted || undefined} data-git={tabMark?.kind}
              onContextMenu={(e) => { e.preventDefault(); setTabContextMenu({ tabPath, position: { x: e.clientX, y: e.clientY } }); }}
              onMouseDown={(e) => { if (e.button === 1) e.preventDefault(); }}
              onAuxClick={(e) => { if (e.button === 1) { e.preventDefault(); requestCloseTabs([tabPath]); } }}
            >
              <button type="button" role="tab" aria-selected={isSelected} className="cb-editor-tab-btn" onClick={() => actions.openWorkspaceFile(thread.id, tabPath, { preview: isPreview })} onDoubleClick={() => actions.pinEditorTab(thread.id, tabPath)}>
                <img className="cb-editor-tab-icon" src={iconUrl(fileIconName(base), dark)} alt="" draggable={false} />
                <span className="cb-editor-tab-label">{base}</span>
                {(basenameCounts.get(base) ?? 0) > 1 && parentDir && <span className="cb-editor-tab-dir">{parentDir}</span>}
                {tabDirty && <span className="cb-editor-tab-dirty-dot" aria-label={t('unsavedBadge')} title={t('unsavedBadge')} />}
              </button>
              <button type="button" className="cb-editor-tab-close" title={t('closeTabTitle')} aria-label={tabDirty ? t('closeDirtyFileAria', { name: base }) : t('closeFileAria', { name: base })} onClick={(e) => { e.stopPropagation(); requestCloseTabs([tabPath]); }}>
                <Close size={14} aria-hidden="true" />
              </button>
            </div>
          );
        })}

        {s.canTalk && (
          <div className="cb-editor-tab-add">
            <ToolBtn icon={Add} label={t('newTabBtnTitle')} onClick={() => { const dir = activePath ? parent(activePath) : ''; setNewFileInput(dir ? `${dir}/` : ''); setNewFileModalOpen(true); }} />
          </div>
        )}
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
            <FileBrowser thread={thread} files={s.files} activeFile={activePath} canTalk={s.canTalk} fontSize={fontSize} onZoom={zoomBy} marks={marks} />
            {!isCompactPane && onFileBrowserWidthChange && (
              <PanelResizeHandle orientation="vertical" edge="right" value={effectiveBrowserWidth} min={browserBounds.min} max={effectiveBrowserMax} defaultValue={browserBounds.defaultValue} ariaLabel={t('resizeFileBrowserAria')} onChange={onFileBrowserWidthChange} />
            )}
          </div>
        )}

        <div className="cb-editor-col">
          {activePath ? (
            <>
              <div className="cb-editor-toolbar" role="toolbar" aria-label={t('tabStudioEditor')}>
                <div className="cb-editor-file-meta">
                  <span className="cb-editor-file-path" title={`workspaces/${s.slug}/${activePath}`}>{`\u200e${activePath}\u200e`}</span>
                  {activeChange && activeChange.kind !== 'ignored' && (
                    <span className="cb-editor-git-letter" data-git={activeChange.kind} title={markWords({ kind: activeChange.kind, own: true }, false, locale)}>{LETTERS[activeChange.kind]}</span>
                  )}
                  {!s.canTalk && <Tag size="sm" type="warm-gray">{tc('permRead')}</Tag>}
                </div>

                <div className="cb-editor-toolbar-actions">
                  {isMarkdown && !activeDeleted && !comparing && (
                    <div className="cb-editor-toolbar-group" role="group" aria-label={t('tabPreviewMd')}>
                      <ToolBtn icon={Code} label={t('tabEditFile')} isSelected={markdownMode === 'code'} onClick={() => setMarkdownMode('code')} />
                      <ToolBtn icon={SplitScreen} label={mdSplitLabel} isSelected={markdownMode === 'split'} onClick={() => setMarkdownMode('split')} />
                      <ToolBtn icon={Book} label={t('tabPreviewMd')} isSelected={markdownMode === 'preview'} onClick={() => setMarkdownMode('preview')} />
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
                  {activeHead !== undefined && !activeDeleted && <ToolBtn icon={Compare} label={t('tabCompareHead')} isSelected={comparing} onClick={() => actions.setFileCompareMode(thread.id, activePath, !comparing)} />}
                  <ToolBtn icon={TextWrap} label={`${t('toggleWrapTitle')} (${apple ? '⌥Z' : 'Alt+Z'})`} isSelected={s.editorWordWrap} onClick={onWrapToggle} />
                  {s.canTalk && <ToolBtn icon={At} label={t('mentionPathTitle')} onClick={() => actions.insertTextIntoComposer(thread.id, `chobits-file://${activePath} `)} />}
                  {!activeDeleted && activeFile && (
                    <>
                      <ToolBtn icon={Undo} label={revertLabel} disabled={!isDirty || !s.canTalk} onClick={() => actions.updateWorkspaceFileContent(thread.id, activePath, activeFile.savedContent)} />
                      <ToolBtn icon={Save} kind={isDirty && s.canTalk ? 'primary' : 'ghost'} label={`${tc('save')} (${apple ? '⌘S' : 'Ctrl+S'})`} disabled={!isDirty || !s.canTalk} onClick={() => actions.saveWorkspaceFile(thread.id, activePath)} />
                    </>
                  )}
                  <ActionOverflowMenu actions={buildTabMenuActions(activePath)} label={t('moreActions')} size="sm" />
                </div>
              </div>

              {activeDeleted && activeHead !== undefined && (
                <div className="cb-editor-conflict" role="status">
                  <span>{t('deletedHeadNotice')}</span>
                  {s.canTalk && <Button kind="ghost" size="sm" renderIcon={Reset} onClick={() => actions.createWorkspaceFile(thread.id, activePath, activeHead)}>{t('restoreDeletedFile')}</Button>}
                </div>
              )}

              {markdownMode === 'preview' ? mdPreview : markdownMode === 'split' ? (
                <div className="cb-md-split"><div className="cb-md-split-editor">{monacoSurface}</div>{mdPreview}</div>
              ) : comparing && activeHead !== undefined ? (
                <Suspense fallback={EDITOR_SUSPENSE_FALLBACK}>
                  <MonacoCompareSurface
                    threadId={thread.id} filePath={activePath} original={activeHead} modifiedValue={activeDeleted ? '' : activeText}
                    fileExists={!activeDeleted} chosenLanguage={chosenLanguage} theme={s.theme} readOnly={!s.canTalk}
                    fontSize={fontSize} wordWrap={s.editorWordWrap} sideBySide={s.compareSideBySide} controlsRef={controlsRef}
                    onChange={onMonacoChange} onSave={onMonacoSave} onZoom={zoomBy} onStats={onDiffStats} onLanguageName={setHighlightedLang}
                  />
                </Suspense>
              ) : monacoSurface}

              <div className="cb-editor-status">
                <span>
                  {t('editorCursorPos', { line: cursorPos.lineNumber, col: cursorPos.column })}
                  {cursorPos.selectedLength > 0 ? ` ${t('editorSelectedChars', { count: cursorPos.selectedLength })}` : ''}
                </span>
                {isDirty && <span className="cb-editor-status-dirty">{t('unsavedBadge')}</span>}
                {comparing && diffStats && <LineCounts added={diffStats[0]} removed={diffStats[1]} />}
                <span className="cb-editor-status-gap" />
                {fontSize !== DEFAULT_FONT_SIZE && <button type="button" className="cb-status-trigger" title={t('zoomResetTitle', { size: fontSize })} onClick={() => zoomBy(0)}>{fontSize}px</button>}
                <span className="cb-editor-status-detail">{formatSize(utf8ByteLength(activeText))}</span>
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

      {newFileModalOpen && (
        <Modal
          open size="sm" modalHeading={t('newFileDialogTitle')} primaryButtonText={t('createBtn')} secondaryButtonText={tc('cancel')}
          primaryButtonDisabled={!newFileInput.trim().replace(/^\/+|\/+$/g, '')} shouldSubmitOnEnter onRequestClose={() => setNewFileModalOpen(false)}
          onRequestSubmit={() => {
            const clean = s.canTalk ? newFileInput.trim().replace(/^\/+|\/+$/g, '') : '';
            if (!clean) return;
            actions.createWorkspaceFile(thread.id, clean, '');
            setNewFileModalOpen(false); setNewFileInput('');
          }}
        >
          <p className="cb-modal-desc">{t('newFileDialogDesc')}</p>
          <TextInput data-modal-primary-focus id={newFileInputId} labelText={t('newFilePathLabel')} placeholder={t('newFilePlaceholder')} value={newFileInput} onChange={(e) => setNewFileInput(e.target.value)} />
        </Modal>
      )}

      {closingQueue && (
        <Modal
          open size="sm" modalHeading={t('closeUnsavedTitle')} primaryButtonText={t('saveAndCloseBtn')}
          secondaryButtons={[
            { buttonText: tc('cancel'), onClick: () => setClosingQueue(null) },
            { buttonText: t('dontSaveBtn'), onClick: () => { actions.closeEditorTabs(thread.id, closingQueue); setClosingQueue(null); } },
          ]}
          onRequestClose={() => setClosingQueue(null)}
          onRequestSubmit={() => {
            for (const p of dirtyClosingPaths) actions.saveWorkspaceFile(thread.id, p);
            actions.closeEditorTabs(thread.id, closingQueue);
            setClosingQueue(null);
          }}
        >
          <p className="cb-modal-desc">{closingMessage}</p>
        </Modal>
      )}
    </section>
  );
});
