import { ArrowLeft, ArrowRight, Edit3, FolderOpen, Plus, Trash2 } from 'lucide-react';
import { useRef, useState, type CSSProperties } from 'react';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { IdentityBadge } from '../../components/IdentityBadge';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import { formatVisibleName, prettifyComposerChange } from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import { groupWikiPages } from '../../lib/wikiToc';

export interface ProjectWikiPageProps {
  splitPct?: number;
  onSplitPctChange?: (next: number) => void;
}

/**
 * Center documentation workspace for reading, editing, and organizing Project Wiki articles.
 */
export function ProjectWikiPage({ splitPct, onSplitPctChange }: ProjectWikiPageProps = {}) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    viewer,
    activeProjectId,
    wikiByProject,
    activeWikiSlugByProject,
    wikiDraftMode,
    wikiDraftGroup,
    wikiDraftTitle,
    wikiDraftBody,
    getProject,
    canManageProject,
    getIdentity,
    openGlobalWiki,
    openProjectDashboard,
    selectProjectWikiPage,
    startNewWikiPage,
    startEditWikiPage,
    updateWikiDraft,
    cancelWikiPageEdit,
    saveProjectWikiPage,
    deleteProjectWikiPage,
  } = useStudio();

  const [editorTab, setEditorTab] = useState<'write' | 'preview' | 'split'>('split');
  const splitStageRef = useRef<HTMLDivElement | null>(null);
  const splitBounds = PANEL_SIZE_BOUNDS.wikiSplitPct;
  const effectiveSplitPct = splitPct ?? splitBounds.defaultValue;

  const project = getProject(activeProjectId);
  if (!project) {
    return (
      <main className="gl-center">
        <div className="gl-scroll">
          <div className="gl-container">
            <div className="gl-dash-empty">{t('wikiEmptyBody')}</div>
          </div>
        </div>
      </main>
    );
  }

  const pages = wikiByProject[project.id] ?? [];
  const grouped = groupWikiPages(pages, t('wikiNavGeneralGroup'));
  const orderedPages = grouped.flatMap((g) => g.pages);
  const existingGroups = grouped.map((g) => g.group);

  const activeSlug = activeWikiSlugByProject[project.id] ?? orderedPages[0]?.slug ?? '';
  const activeIndex = orderedPages.findIndex((p) => p.slug === activeSlug);
  const resolvedIndex = activeIndex >= 0 ? activeIndex : 0;
  const activePage = orderedPages[resolvedIndex] ?? null;
  const prevPage = resolvedIndex > 0 ? orderedPages[resolvedIndex - 1] ?? null : null;
  const nextPage =
    resolvedIndex < orderedPages.length - 1 ? orderedPages[resolvedIndex + 1] ?? null : null;

  const canManage = canManageProject(project);
  const viewerPerm = project.members.find((m) => m.address === viewer)?.permission;
  const canEdit = canManage || viewerPerm === 'talk';
  const authorInfo = activePage ? getIdentity(activePage.updatedBy) : undefined;

  const handleSave = (e: React.FormEvent) => {
    e.preventDefault();
    saveProjectWikiPage(project.id, {
      originalSlug: wikiDraftMode === 'edit' ? activePage?.slug : undefined,
      group: wikiDraftGroup,
      title: wikiDraftTitle,
      body: wikiDraftBody,
    });
  };

  return (
    <main className="gl-center">
      <div className="gl-scroll">
        <div className="gl-container gl-wiki-doc-wrap">
          <div className="gl-wiki-topbar">
            <nav className="gl-wiki-breadcrumbs" aria-label={t('wikiHeadingSuffix')}>
              <button
                type="button"
                className="gl-wiki-crumb-btn"
                onClick={openGlobalWiki}
              >
                {t('wikiCrumbGlobal')}
              </button>
              <span className="gl-wiki-heading-sep">/</span>
              <button
                type="button"
                className="gl-wiki-crumb-btn"
                onClick={() => openProjectDashboard(project.id)}
              >
                {project.name}
              </button>
              <span className="gl-wiki-heading-sep">/</span>
              <span className="gl-wiki-crumb-group">
                {wikiDraftMode !== 'view'
                  ? wikiDraftGroup || t('wikiNavGeneralGroup')
                  : (activePage?.group || t('wikiNavGeneralGroup'))}
              </span>
              {(wikiDraftMode === 'new' || activePage) && (
                <>
                  <span className="gl-wiki-heading-sep">/</span>
                  <span className="gl-wiki-crumb-current">
                    {wikiDraftMode === 'new'
                      ? wikiDraftTitle.trim() || t('wikiNewPageHeading')
                      : activePage?.title}
                  </span>
                </>
              )}
            </nav>

            <div className="gl-wiki-topbar-actions">
              {!canEdit && <span className="gl-wiki-readonly-hint">{t('wikiReadOnlyHint')}</span>}
              {canEdit && wikiDraftMode === 'view' && activePage && (
                <button
                  type="button"
                  className="btn-sm"
                  onClick={() => startEditWikiPage(project.id, activePage.slug)}
                >
                  <Edit3 size={13} aria-hidden="true" />
                  <span>{t('wikiEditPageBtn')}</span>
                </button>
              )}
              {canEdit && wikiDraftMode === 'view' && (
                <button
                  type="button"
                  className="btn-sm btn-primary"
                  onClick={() => startNewWikiPage(project.id, activePage?.group)}
                >
                  <Plus size={14} aria-hidden="true" />
                  <span>{t('wikiNewPageBtn')}</span>
                </button>
              )}
              {canManage && wikiDraftMode === 'view' && activePage && pages.length > 1 && (
                <button
                  type="button"
                  className="btn-sm btn-danger-subtle"
                  onClick={() => deleteProjectWikiPage(project.id, activePage.slug)}
                >
                  <Trash2 size={13} aria-hidden="true" />
                  <span>{t('wikiDeletePageBtn')}</span>
                </button>
              )}
            </div>
          </div>

          <section className="gl-wiki-article">
            {wikiDraftMode !== 'view' && canEdit ? (
              <form className="gl-wiki-editor-form" onSubmit={handleSave}>
                <div className="gl-wiki-meta-fields">
                  <label className="gl-wiki-field-label">
                    <span>{t('wikiGroupLabel')}</span>
                    <input
                      type="text"
                      className="gl-wiki-title-input"
                      value={wikiDraftGroup}
                      placeholder={t('wikiGroupPlaceholder')}
                      onChange={(e) => updateWikiDraft({ group: e.target.value })}
                    />
                  </label>
                  <label className="gl-wiki-field-label">
                    <span>{t('wikiTitleLabel')}</span>
                    <input
                      type="text"
                      className="gl-wiki-title-input"
                      value={wikiDraftTitle}
                      placeholder={t('wikiTitlePlaceholder')}
                      onChange={(e) => updateWikiDraft({ title: e.target.value })}
                      required
                    />
                  </label>
                </div>

                {existingGroups.length > 0 && (
                  <div className="gl-wiki-group-chips">
                    {existingGroups.map((g) => (
                      <button
                        key={g}
                        type="button"
                        className={`gl-wiki-group-chip${wikiDraftGroup === g ? ' active' : ''}`}
                        onClick={() => updateWikiDraft({ group: g })}
                      >
                        <FolderOpen size={11} aria-hidden="true" />
                        <span>{g}</span>
                      </button>
                    ))}
                  </div>
                )}

                <div className="gl-wiki-editor-tabs">
                  {(['write', 'split', 'preview'] as const).map((tab) => (
                    <button
                      key={tab}
                      type="button"
                      className={`gl-editor-tab${editorTab === tab ? ' active' : ''}`}
                      onClick={() => setEditorTab(tab)}
                    >
                      {tab === 'write'
                        ? t('wikiTabWrite')
                        : tab === 'split'
                          ? t('wikiTabSplit')
                          : t('wikiTabPreview')}
                    </button>
                  ))}
                </div>

                <div
                  ref={splitStageRef}
                  className={`gl-wiki-editor-stage mode-${editorTab}`}
                  style={
                    editorTab === 'split'
                      ? ({ '--wiki-split-left': `${effectiveSplitPct}%` } as CSSProperties)
                      : undefined
                  }
                >
                  {editorTab !== 'preview' && (
                    <textarea
                      className="gl-wiki-body-textarea"
                      rows={18}
                      value={wikiDraftBody}
                      placeholder={t('wikiBodyPlaceholder')}
                      onChange={(e) => {
                        const targetEl = e.currentTarget;
                        const rawCursor = targetEl.selectionStart ?? e.target.value.length;
                        const prettified = prettifyComposerChange(e.target.value, rawCursor);
                        updateWikiDraft({ body: prettified.value });
                        if (prettified.value !== e.target.value) {
                          window.requestAnimationFrame(() => {
                            targetEl.setSelectionRange(prettified.cursor, prettified.cursor);
                          });
                        }
                      }}
                    />
                  )}
                  {editorTab === 'split' && onSplitPctChange && (
                    <PanelResizeHandle
                      orientation="vertical"
                      edge="right"
                      unit="pct"
                      inlineSplit
                      containerRef={splitStageRef}
                      value={effectiveSplitPct}
                      min={splitBounds.min}
                      max={splitBounds.max}
                      defaultValue={splitBounds.defaultValue}
                      ariaLabel={tp('resizeWikiSplitAria')}
                      onChange={onSplitPctChange}
                    />
                  )}
                  {editorTab !== 'write' && (
                    <div className="gl-wiki-live-preview gl-wiki-md">
                      {wikiDraftBody.trim() ? (
                        <GfmMarkdown text={wikiDraftBody} mode="streaming" />
                      ) : (
                        <p className="gl-wiki-empty">{t('wikiEmptyBody')}</p>
                      )}
                    </div>
                  )}
                </div>

                <div className="gl-wiki-editor-actions">
                  <button
                    type="button"
                    className="btn-sm"
                    onClick={cancelWikiPageEdit}
                  >
                    {tc('cancel')}
                  </button>
                  <button type="submit" className="btn-sm btn-confirm">
                    {tc('save')}
                  </button>
                </div>
              </form>
            ) : activePage ? (
              <>
                <header className="gl-wiki-article-head">
                  <div>
                    <div className="gl-wiki-article-group-pill">
                      <FolderOpen size={12} aria-hidden="true" />
                      <span>{activePage.group || t('wikiNavGeneralGroup')}</span>
                    </div>
                    <h1 className="gl-wiki-article-title">{activePage.title}</h1>
                    <div className="gl-wiki-article-meta">
                      <Avatar address={activePage.updatedBy} size="xs" />
                      <IdentityBadge address={activePage.updatedBy} />
                      <span>
                        {t('wikiUpdatedMeta', {
                          author: authorInfo?.displayName || formatVisibleName(activePage.updatedBy),
                          time: formatLocalDateTime(activePage.updatedAt),
                        })}
                      </span>
                    </div>
                  </div>
                </header>

                <div className="gl-wiki-md">
                  {activePage.body.trim() ? (
                    <GfmMarkdown text={activePage.body} />
                  ) : (
                    <p className="gl-wiki-empty">{t('wikiEmptyBody')}</p>
                  )}
                </div>

                {(prevPage || nextPage) && (
                  <footer className="gl-wiki-prev-next">
                    {prevPage ? (
                      <button
                        type="button"
                        className="gl-wiki-pager-card prev"
                        onClick={() => selectProjectWikiPage(project.id, prevPage.slug)}
                      >
                        <span className="gl-wiki-pager-label">
                          <ArrowLeft size={12} aria-hidden="true" />
                          <span>{t('wikiPrevPage')}</span>
                        </span>
                        <span className="gl-wiki-pager-title">{prevPage.title}</span>
                      </button>
                    ) : (
                      <span />
                    )}

                    {nextPage && (
                      <button
                        type="button"
                        className="gl-wiki-pager-card next"
                        onClick={() => selectProjectWikiPage(project.id, nextPage.slug)}
                      >
                        <span className="gl-wiki-pager-label">
                          <span>{t('wikiNextPage')}</span>
                          <ArrowRight size={12} aria-hidden="true" />
                        </span>
                        <span className="gl-wiki-pager-title">{nextPage.title}</span>
                      </button>
                    )}
                  </footer>
                )}
              </>
            ) : (
              <div className="gl-wiki-empty">{t('wikiEmptyBody')}</div>
            )}
          </section>
        </div>
      </div>
    </main>
  );
}
