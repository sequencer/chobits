import { memo, useEffect, useRef, useState, type CSSProperties } from 'react';
import {
  Breadcrumb, BreadcrumbItem, Button, ClickableTile, Column, Grid, InlineNotification, Layer, SelectableTag,
  Tab, TabList, Tabs, TextArea, TextInput, Tile,
} from '@carbon/react';
import { FastTag as Tag } from '../../components/FastCarbon';
import { Add, ArrowLeft, ArrowRight, Edit, FolderOpen, TrashCan } from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { shallowEqual, useStudioActions, useStudioSelector } from '../../api/studioContext';
import { useStudioDom } from '../../api/studioDomContext';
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
import '../dashboard/dashboard.scss';
import '../../lib/carbonSetup';
import '../../styles/carbon-breadcrumb.scss';
import '../../styles/carbon-empty-states.scss';
import '../../styles/carbon-form-controls.scss';
import '../../styles/carbon-tabs.scss';

export interface ProjectWikiPageProps {

  splitPct?: number;
  onSplitPctChange?: (next: number) => void;
}

type EditorTab = 'write' | 'split' | 'preview';
const EDITOR_TABS: EditorTab[] = ['write', 'split', 'preview'];

/** Center documentation workspace for reading, editing, and organizing Project Wiki articles. */
export const ProjectWikiPage = memo(function ProjectWikiPage({ splitPct, onSplitPctChange }: ProjectWikiPageProps = {}) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    theme, activeProjectId, projects, wikiByProject, activeWikiSlugByProject,
    wikiDraftMode, wikiDraftGroup, wikiDraftTitle, wikiDraftBody,
    getProject, canManageProject, canTalkInProject, getIdentity,
  } = useStudioSelector(
    (s) => ({
      theme: s.theme, activeProjectId: s.activeProjectId, projects: s.projects,
      wikiByProject: s.wikiByProject, activeWikiSlugByProject: s.activeWikiSlugByProject,
      wikiDraftMode: s.wikiDraftMode, wikiDraftGroup: s.wikiDraftGroup,
      wikiDraftTitle: s.wikiDraftTitle, wikiDraftBody: s.wikiDraftBody,
      getProject: s.getProject, canManageProject: s.canManageProject, canTalkInProject: s.canTalkInProject, getIdentity: s.getIdentity,
    }),
    shallowEqual,
  );
  const {
    openGlobalWiki, openProjectDashboard,
    selectProjectWikiPage, startNewWikiPage, startEditWikiPage, updateWikiDraft,
    cancelWikiPageEdit, saveProjectWikiPage, deleteProjectWikiPage,
  } = useStudioActions();

  const [editorTab, setEditorTab] = useState<EditorTab>('split');
  const [saving, setSaving] = useState(false);
  const [saveError, setSaveError] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const [deleteError, setDeleteError] = useState<string | null>(null);
  const { registerScrollContainer } = useStudioDom();
  const splitStageRef = useRef<HTMLDivElement | null>(null);
  const splitBounds = PANEL_SIZE_BOUNDS.wikiSplitPct;
  const effectiveSplitPct = splitPct ?? splitBounds.defaultValue;
  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';

  const activeWikiSlug = activeWikiSlugByProject[activeProjectId ?? ''] ?? '';
  useEffect(() => {
    setSaveError(null);
    setDeleteError(null);
  }, [activeProjectId, activeWikiSlug, wikiDraftMode]);

  const project = projects.find((p) => p.id === activeProjectId) ?? getProject(activeProjectId);
  if (!project) {
    return (
      <div className="gl-center">
        <div ref={registerScrollContainer} className="gl-scroll">
          <div className="gl-container cb-wiki-doc-wrap">
            <Tile className="cb-empty-tile">
              <NoDataEmptyState illustrationTheme={illustrationTheme} title={t('wikiHeadingSuffix')} subtitle={t('wikiEmptyBody')} />
            </Tile>
          </div>
        </div>
      </div>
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
  const nextPage = resolvedIndex < orderedPages.length - 1 ? orderedPages[resolvedIndex + 1] ?? null : null;

  const canManage = canManageProject(project);
  const canEdit = canTalkInProject(project);
  const authorInfo = activePage ? getIdentity(activePage.updatedBy) : undefined;

  const currentGroupLabel = (wikiDraftMode !== 'view' ? wikiDraftGroup : activePage?.group) || t('wikiNavGeneralGroup');
  const hasLeafPage = wikiDraftMode === 'new' || Boolean(activePage);
  const leafLabel = wikiDraftMode === 'new' ? wikiDraftTitle.trim() || t('wikiNewPageHeading') : activePage?.title ?? '';

  const handleSave = async (e: React.FormEvent) => {
    e.preventDefault();
    if (saving) return;
    setSaving(true);
    setSaveError(null);
    const res = await saveProjectWikiPage(project.id, {
      originalSlug: wikiDraftMode === 'edit' ? activePage?.slug : undefined,
      group: wikiDraftGroup,
      title: wikiDraftTitle,
      body: wikiDraftBody,
    });
    setSaving(false);
    if (res.error) setSaveError(res.error);
  };

  const handleDelete = async (slug: string) => {
    if (deleting) return;
    setDeleting(true);
    setDeleteError(null);
    const res = await deleteProjectWikiPage(project.id, slug);
    setDeleting(false);
    if (res.error) setDeleteError(res.error);
  };

  return (
    <div className="gl-center">
      <div ref={registerScrollContainer} className="gl-scroll">
        <div className="gl-container cb-wiki-doc-wrap">
          <Grid className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <div className="cb-wiki-topbar">
                <Breadcrumb noTrailingSlash aria-label={t('wikiHeadingSuffix')}>
                  <BreadcrumbItem href="#global-wiki" onClick={(e) => { e.preventDefault(); openGlobalWiki(); }}>
                    {t('wikiCrumbGlobal')}
                  </BreadcrumbItem>
                  <BreadcrumbItem href={`#project-${project.id}`} onClick={(e) => { e.preventDefault(); openProjectDashboard(project.id); }}>
                    {project.name}
                  </BreadcrumbItem>
                  <BreadcrumbItem isCurrentPage={!hasLeafPage}>{currentGroupLabel}</BreadcrumbItem>
                  {hasLeafPage && <BreadcrumbItem isCurrentPage>{leafLabel}</BreadcrumbItem>}
                </Breadcrumb>

                <div className="cb-wiki-topbar-actions">
                  {!canEdit && <Tag type="cool-gray" size="sm">{t('wikiReadOnlyHint')}</Tag>}
                  {canEdit && wikiDraftMode !== 'view' && (
                    <>
                      <Button kind="secondary" size="sm" disabled={saving} onClick={() => { setSaveError(null); cancelWikiPageEdit(); }}>{tc('cancel')}</Button>
                      <Button type="submit" form="cb-wiki-editor-form" kind="primary" size="sm" disabled={saving}>{tc('save')}</Button>
                    </>
                  )}
                  {canEdit && wikiDraftMode === 'view' && activePage && (
                    <Button kind="tertiary" size="sm" renderIcon={Edit} onClick={() => { setSaveError(null); setDeleteError(null); startEditWikiPage(project.id, activePage.slug); }}>
                      {t('wikiEditPageBtn')}
                    </Button>
                  )}
                  {canEdit && wikiDraftMode === 'view' && (
                    <Button kind="primary" size="sm" renderIcon={Add} onClick={() => { setSaveError(null); setDeleteError(null); startNewWikiPage(project.id, activePage?.group); }}>
                      {t('wikiNewPageBtn').replace(/^\+\s*/, '')}
                    </Button>
                  )}
                  {canManage && wikiDraftMode === 'view' && activePage && pages.length > 1 && (
                    <Button kind="danger--ghost" size="sm" renderIcon={TrashCan} disabled={deleting} onClick={() => { void handleDelete(activePage.slug); }}>
                      {t('wikiDeletePageBtn')}
                    </Button>
                  )}
                </div>
              </div>
            </Column>
          </Grid>

          <Grid className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <section aria-label={t('wikiHeadingSuffix')}>
                {wikiDraftMode !== 'view' && canEdit ? (
                  <Tile className="cb-wiki-editor-shell">
                    <Layer>
                      <form id="cb-wiki-editor-form" className="cb-wiki-editor-form" onSubmit={(e) => { void handleSave(e); }}>
                        {saveError && (
                          <InlineNotification
                            kind="error"
                            lowContrast
                            title={tc('errorTitle')}
                            subtitle={saveError}
                            onCloseButtonClick={() => setSaveError(null)}
                          />
                        )}
                        <Grid narrow className="cb-grid-narrow">
                          <Column sm={4} md={4} lg={8}>
                            <TextInput
                              id="wiki-draft-group"
                              labelText={t('wikiGroupLabel')}
                              value={wikiDraftGroup}
                              placeholder={t('wikiGroupPlaceholder')}
                              onChange={(e) => updateWikiDraft({ group: e.target.value })}
                            />
                          </Column>
                          <Column sm={4} md={4} lg={8}>
                            <TextInput
                              id="wiki-draft-title"
                              labelText={t('wikiTitleLabel')}
                              value={wikiDraftTitle}
                              placeholder={t('wikiTitlePlaceholder')}
                              onChange={(e) => updateWikiDraft({ title: e.target.value })}
                              required
                            />
                          </Column>
                        </Grid>

                        {existingGroups.length > 0 && (
                          <div className="cb-wiki-group-chips">
                            {existingGroups.map((g) => (
                              <SelectableTag
                                key={g}
                                text={g}
                                size="sm"
                                renderIcon={FolderOpen}
                                selected={wikiDraftGroup === g}
                                onChange={() => updateWikiDraft({ group: g })}
                              />
                            ))}
                          </div>
                        )}

                        <div className="cb-wiki-switcher-wrap">
                          <Tabs
                            selectedIndex={Math.max(0, EDITOR_TABS.indexOf(editorTab))}
                            onChange={({ selectedIndex }) => {
                              const next = EDITOR_TABS[selectedIndex];
                              if (next) setEditorTab(next);
                            }}
                          >
                            <TabList aria-label={t('wikiTabWrite')} size="sm">
                              <Tab>{t('wikiTabWrite')}</Tab>
                              <Tab>{t('wikiTabSplit')}</Tab>
                              <Tab>{t('wikiTabPreview')}</Tab>
                            </TabList>
                          </Tabs>
                        </div>

                        <div
                          ref={splitStageRef}
                          className={`cb-wiki-editor-stage mode-${editorTab}`}
                          style={editorTab === 'split' ? ({ '--wiki-split-left': `${effectiveSplitPct}%` } as CSSProperties) : undefined}
                        >
                          {editorTab !== 'preview' && (
                            <div className="cb-wiki-textarea-wrap">
                              <TextArea
                                id="wiki-draft-body"
                                labelText={t('wikiTabWrite')}
                                hideLabel
                                rows={18}
                                value={wikiDraftBody}
                                placeholder={t('wikiBodyPlaceholder')}
                                onChange={(e) => {
                                  const el = e.currentTarget;
                                  const prettified = prettifyComposerChange(e.target.value, el.selectionStart ?? e.target.value.length);
                                  updateWikiDraft({ body: prettified.value });
                                  if (prettified.value !== e.target.value) {
                                    window.requestAnimationFrame(() => el.setSelectionRange(prettified.cursor, prettified.cursor));
                                  }
                                }}
                              />
                            </div>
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
                            <div className="cb-wiki-live-preview gl-wiki-md">
                              {wikiDraftBody.trim() ? <GfmMarkdown text={wikiDraftBody} mode="streaming" /> : <p className="cb-text-secondary">{t('wikiEmptyBody')}</p>}
                            </div>
                          )}
                        </div>

                        <div className="cb-wiki-editor-actions">
                          <Button kind="secondary" size="md" disabled={saving} onClick={() => { setSaveError(null); cancelWikiPageEdit(); }}>{tc('cancel')}</Button>
                          <Button type="submit" kind="primary" size="md" disabled={saving}>{tc('save')}</Button>
                        </div>
                      </form>
                    </Layer>
                  </Tile>
                ) : activePage ? (
                  <>
                    {deleteError && (
                      <InlineNotification
                        kind="error"
                        lowContrast
                        title={tc('errorTitle')}
                        subtitle={deleteError}
                        onCloseButtonClick={() => setDeleteError(null)}
                      />
                    )}
                    <header className="cb-wiki-article-head">
                      <div>
                        <Tag type="cool-gray" size="sm" renderIcon={FolderOpen}>{activePage.group || t('wikiNavGeneralGroup')}</Tag>
                      </div>
                      <h1 className="cb-wiki-article-title">{activePage.title}</h1>
                      <div className="cb-wiki-article-meta">
                        <Avatar address={activePage.updatedBy} size="xs" />
                        <IdentityBadge address={activePage.updatedBy} />
                        <span>
                          {t('wikiUpdatedMeta', {
                            author: authorInfo?.displayName || formatVisibleName(activePage.updatedBy),
                            time: formatLocalDateTime(activePage.updatedAt),
                          })}
                        </span>
                      </div>
                    </header>
                    <div className="gl-wiki-md">
                      {activePage.body.trim() ? <GfmMarkdown text={activePage.body} /> : <p className="cb-text-secondary">{t('wikiEmptyBody')}</p>}
                    </div>
                  </>
                ) : (
                  <Tile className="cb-empty-tile">
                    <NoDataEmptyState
                      illustrationTheme={illustrationTheme}
                      title={t('wikiHeadingSuffix')}
                      subtitle={t('wikiEmptyBody')}
                      action={canEdit ? { text: t('wikiNewPageBtn').replace(/^\+\s*/, ''), kind: 'primary', onClick: () => startNewWikiPage(project.id) } : undefined}
                    />
                  </Tile>
                )}
              </section>
            </Column>
          </Grid>

          {wikiDraftMode === 'view' && activePage && (prevPage || nextPage) && (
            <div className="cb-wiki-pager-wrap">
              <Grid narrow className="cb-grid-narrow">
                {[
                  { page: prevPage, prefix: 'prev', cls: '', label: t('wikiPrevPage'), icon: <ArrowLeft size={14} aria-hidden="true" />, iconFirst: true },
                  { page: nextPage, prefix: 'next', cls: ' is-next', label: t('wikiNextPage'), icon: <ArrowRight size={14} aria-hidden="true" />, iconFirst: false },
                ].map(({ page, prefix, cls, label, icon, iconFirst }) => (
                  <Column key={prefix} sm={4} md={4} lg={8}>
                    {page && (
                      <ClickableTile
                        href={`#wiki-${prefix}-${page.slug}`}
                        className={`cb-wiki-pager-tile${cls}`}
                        renderIcon={iconFirst ? ArrowLeft : ArrowRight}
                        onClick={(e) => { e.preventDefault(); selectProjectWikiPage(project.id, page.slug); }}
                      >
                        <span className="cb-wiki-pager-label">
                          {iconFirst && icon}
                          <span>{label}</span>
                          {!iconFirst && icon}
                        </span>
                        <span className="cb-wiki-pager-title">{page.title}</span>
                      </ClickableTile>
                    )}
                  </Column>
                ))}
              </Grid>
            </div>
          )}
        </div>
      </div>
    </div>
  );
});
