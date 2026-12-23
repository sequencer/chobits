import { useRef, useState, type CSSProperties } from 'react';
import {
  Breadcrumb,
  BreadcrumbItem,
  Button,
  ClickableTile,
  Column,
  Grid,
  Layer,
  SelectableTag,
  Tab,
  TabList,
  Tabs,
  Tag,
  TextArea,
  TextInput,
  Tile,
} from '@carbon/react';
import {
  Add,
  ArrowLeft,
  ArrowRight,
  Edit,
  FolderOpen,
  TrashCan,
} from '@carbon/icons-react';
import { NoDataEmptyState } from '@carbon/ibm-products';
import { useStudio } from '../../api/studioContext';
import { Avatar } from '../../components/Avatar';
import { GfmMarkdown } from '../../components/GfmMarkdown';
import { IdentityBadge } from '../../components/IdentityBadge';
import { PanelResizeHandle } from '../../components/PanelResizeHandle';
import { useI18n, useSliceT } from '../../i18n';
import { PANEL_MESSAGES } from '../../i18n/panelMessages';
import { SHELL_MESSAGES } from '../../i18n/shellMessages';
import {
  formatVisibleName,
  prettifyComposerChange,
} from '../../lib/identityPrettifier';
import { formatLocalDateTime } from '../../lib/localTime';
import { PANEL_SIZE_BOUNDS } from '../../lib/panelSizing';
import { groupWikiPages } from '../../lib/wikiToc';
import '../dashboard/dashboard.scss';

export interface ProjectWikiPageProps {
  splitPct?: number;
  onSplitPctChange?: (next: number) => void;
}

type EditorTab = 'write' | 'split' | 'preview';
const EDITOR_TABS: EditorTab[] = ['write', 'split', 'preview'];

/**
 * Center documentation workspace for reading, editing, and organizing Project Wiki articles.
 */
export function ProjectWikiPage({
  splitPct,
  onSplitPctChange,
}: ProjectWikiPageProps = {}) {
  const { tc } = useI18n();
  const t = useSliceT(SHELL_MESSAGES);
  const tp = useSliceT(PANEL_MESSAGES);
  const {
    theme,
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

  const [editorTab, setEditorTab] = useState<EditorTab>('split');
  const splitStageRef = useRef<HTMLDivElement | null>(null);
  const splitBounds = PANEL_SIZE_BOUNDS.wikiSplitPct;
  const effectiveSplitPct = splitPct ?? splitBounds.defaultValue;
  const illustrationTheme = theme === 'dark' ? 'dark' : 'light';

  const project = getProject(activeProjectId);
  if (!project) {
    return (
      <div className="gl-center">
        <div className="gl-scroll">
          <div className="gl-container cb-wiki-doc-wrap">
            <Tile className="cb-empty-tile">
              <NoDataEmptyState
                illustrationTheme={illustrationTheme}
                title={t('wikiHeadingSuffix')}
                subtitle={t('wikiEmptyBody')}
              />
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

  const activeSlug =
    activeWikiSlugByProject[project.id] ?? orderedPages[0]?.slug ?? '';
  const activeIndex = orderedPages.findIndex((p) => p.slug === activeSlug);
  const resolvedIndex = activeIndex >= 0 ? activeIndex : 0;
  const activePage = orderedPages[resolvedIndex] ?? null;
  const prevPage =
    resolvedIndex > 0 ? orderedPages[resolvedIndex - 1] ?? null : null;
  const nextPage =
    resolvedIndex < orderedPages.length - 1
      ? orderedPages[resolvedIndex + 1] ?? null
      : null;

  const canManage = canManageProject(project);
  const viewerPerm = project.members.find(
    (m) => m.address === viewer,
  )?.permission;
  const canEdit = canManage || viewerPerm === 'talk';
  const authorInfo = activePage ? getIdentity(activePage.updatedBy) : undefined;

  const currentGroupLabel =
    wikiDraftMode !== 'view'
      ? wikiDraftGroup || t('wikiNavGeneralGroup')
      : activePage?.group || t('wikiNavGeneralGroup');

  const hasLeafPage = wikiDraftMode === 'new' || Boolean(activePage);
  const leafLabel =
    wikiDraftMode === 'new'
      ? wikiDraftTitle.trim() || t('wikiNewPageHeading')
      : activePage?.title ?? '';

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
    <div className="gl-center">
      <div className="gl-scroll">
        <div className="gl-container cb-wiki-doc-wrap">
          {/* Logical Group 1: Breadcrumb & Workspace Actions */}
          <Grid className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <div className="cb-wiki-topbar">
                <Breadcrumb noTrailingSlash aria-label={t('wikiHeadingSuffix')}>
                  <BreadcrumbItem
                    href="#global-wiki"
                    onClick={(e) => {
                      e.preventDefault();
                      openGlobalWiki();
                    }}
                  >
                    {t('wikiCrumbGlobal')}
                  </BreadcrumbItem>
                  <BreadcrumbItem
                    href={`#project-${project.id}`}
                    onClick={(e) => {
                      e.preventDefault();
                      openProjectDashboard(project.id);
                    }}
                  >
                    {project.name}
                  </BreadcrumbItem>
                  {hasLeafPage ? (
                    <BreadcrumbItem>{currentGroupLabel}</BreadcrumbItem>
                  ) : (
                    <BreadcrumbItem isCurrentPage>
                      {currentGroupLabel}
                    </BreadcrumbItem>
                  )}
                  {hasLeafPage && (
                    <BreadcrumbItem isCurrentPage>{leafLabel}</BreadcrumbItem>
                  )}
                </Breadcrumb>

                <div className="cb-wiki-topbar-actions">
                  {!canEdit && (
                    <Tag type="cool-gray" size="sm">
                      {t('wikiReadOnlyHint')}
                    </Tag>
                  )}
                  {canEdit && wikiDraftMode !== 'view' && (
                    <>
                      <Button
                        kind="secondary"
                        size="sm"
                        onClick={cancelWikiPageEdit}
                      >
                        {tc('cancel')}
                      </Button>
                      <Button
                        type="submit"
                        form="cb-wiki-editor-form"
                        kind="primary"
                        size="sm"
                      >
                        {tc('save')}
                      </Button>
                    </>
                  )}
                  {canEdit && wikiDraftMode === 'view' && activePage && (
                    <Button
                      kind="tertiary"
                      size="sm"
                      renderIcon={Edit}
                      onClick={() =>
                        startEditWikiPage(project.id, activePage.slug)
                      }
                    >
                      {t('wikiEditPageBtn')}
                    </Button>
                  )}
                  {canEdit && wikiDraftMode === 'view' && (
                    <Button
                      kind="primary"
                      size="sm"
                      renderIcon={Add}
                      onClick={() =>
                        startNewWikiPage(project.id, activePage?.group)
                      }
                    >
                      {t('wikiNewPageBtn').replace(/^\+\s*/, '')}
                    </Button>
                  )}
                  {canManage &&
                    wikiDraftMode === 'view' &&
                    activePage &&
                    pages.length > 1 && (
                      <Button
                        kind="danger--ghost"
                        size="sm"
                        renderIcon={TrashCan}
                        onClick={() =>
                          deleteProjectWikiPage(project.id, activePage.slug)
                        }
                      >
                        {t('wikiDeletePageBtn')}
                      </Button>
                    )}
                </div>
              </div>
            </Column>
          </Grid>

          {/* Logical Group 2: Wiki Article Reader or Editor */}
          <Grid className="cb-grid-default">
            <Column sm={4} md={8} lg={16}>
              <section aria-label={t('wikiHeadingSuffix')}>
                {wikiDraftMode !== 'view' && canEdit ? (
                  <Tile className="cb-wiki-editor-shell">
                    <Layer>
                      <form
                        id="cb-wiki-editor-form"
                        className="cb-wiki-editor-form"
                        onSubmit={handleSave}
                      >
                      <Grid narrow className="cb-grid-narrow">
                        <Column sm={4} md={4} lg={8}>
                          <TextInput
                            id="wiki-draft-group"
                            labelText={t('wikiGroupLabel')}
                            value={wikiDraftGroup}
                            placeholder={t('wikiGroupPlaceholder')}
                            onChange={(e) =>
                              updateWikiDraft({ group: e.target.value })
                            }
                          />
                        </Column>
                        <Column sm={4} md={4} lg={8}>
                          <TextInput
                            id="wiki-draft-title"
                            labelText={t('wikiTitleLabel')}
                            value={wikiDraftTitle}
                            placeholder={t('wikiTitlePlaceholder')}
                            onChange={(e) =>
                              updateWikiDraft({ title: e.target.value })
                            }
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
                          selectedIndex={Math.max(
                            0,
                            EDITOR_TABS.indexOf(editorTab),
                          )}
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
                        style={
                          editorTab === 'split'
                            ? ({
                                '--wiki-split-left': `${effectiveSplitPct}%`,
                              } as CSSProperties)
                            : undefined
                        }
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
                                const targetEl = e.currentTarget;
                                const rawCursor =
                                  targetEl.selectionStart ??
                                  e.target.value.length;
                                const prettified = prettifyComposerChange(
                                  e.target.value,
                                  rawCursor,
                                );
                                updateWikiDraft({ body: prettified.value });
                                if (prettified.value !== e.target.value) {
                                  window.requestAnimationFrame(() => {
                                    targetEl.setSelectionRange(
                                      prettified.cursor,
                                      prettified.cursor,
                                    );
                                  });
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
                            {wikiDraftBody.trim() ? (
                              <GfmMarkdown
                                text={wikiDraftBody}
                                mode="streaming"
                              />
                            ) : (
                              <p className="cb-text-secondary">
                                {t('wikiEmptyBody')}
                              </p>
                            )}
                          </div>
                        )}
                      </div>

                        <div className="cb-wiki-editor-actions">
                          <Button
                            kind="secondary"
                            size="md"
                            onClick={cancelWikiPageEdit}
                          >
                            {tc('cancel')}
                          </Button>
                          <Button type="submit" kind="primary" size="md">
                            {tc('save')}
                          </Button>
                        </div>
                      </form>
                    </Layer>
                  </Tile>
                ) : activePage ? (
                  <>
                    <header className="cb-wiki-article-head">
                      <div>
                        <Tag
                          type="cool-gray"
                          size="sm"
                          renderIcon={FolderOpen}
                        >
                          {activePage.group || t('wikiNavGeneralGroup')}
                        </Tag>
                      </div>
                      <h1 className="cb-wiki-article-title">
                        {activePage.title}
                      </h1>
                      <div className="cb-wiki-article-meta">
                        <Avatar address={activePage.updatedBy} size="xs" />
                        <IdentityBadge address={activePage.updatedBy} />
                        <span>
                          {t('wikiUpdatedMeta', {
                            author:
                              authorInfo?.displayName ||
                              formatVisibleName(activePage.updatedBy),
                            time: formatLocalDateTime(activePage.updatedAt),
                          })}
                        </span>
                      </div>
                    </header>

                    <div className="gl-wiki-md">
                      {activePage.body.trim() ? (
                        <GfmMarkdown text={activePage.body} />
                      ) : (
                        <p className="cb-text-secondary">
                          {t('wikiEmptyBody')}
                        </p>
                      )}
                    </div>
                  </>
                ) : (
                  <Tile className="cb-empty-tile">
                    <NoDataEmptyState
                      illustrationTheme={illustrationTheme}
                      title={t('wikiHeadingSuffix')}
                      subtitle={t('wikiEmptyBody')}
                      action={
                        canEdit
                          ? {
                              text: t('wikiNewPageBtn').replace(/^\+\s*/, ''),
                              kind: 'primary',
                              onClick: () => startNewWikiPage(project.id),
                            }
                          : undefined
                      }
                    />
                  </Tile>
                )}
              </section>
            </Column>
          </Grid>

          {/* Logical Group 3: Previous / Next Article Pagination */}
          {wikiDraftMode === 'view' && activePage && (prevPage || nextPage) && (
            <div className="cb-wiki-pager-wrap">
              <Grid narrow className="cb-grid-narrow">
                <Column sm={4} md={4} lg={8}>
                  {prevPage && (
                    <ClickableTile
                      href={`#wiki-prev-${prevPage.slug}`}
                      className="cb-wiki-pager-tile"
                      onClick={(e) => {
                        e.preventDefault();
                        selectProjectWikiPage(project.id, prevPage.slug);
                      }}
                    >
                      <span className="cb-wiki-pager-label">
                        <ArrowLeft size={14} aria-hidden="true" />
                        <span>{t('wikiPrevPage')}</span>
                      </span>
                      <span className="cb-wiki-pager-title">
                        {prevPage.title}
                      </span>
                    </ClickableTile>
                  )}
                </Column>
                <Column sm={4} md={4} lg={8}>
                  {nextPage && (
                    <ClickableTile
                      href={`#wiki-next-${nextPage.slug}`}
                      className="cb-wiki-pager-tile is-next"
                      onClick={(e) => {
                        e.preventDefault();
                        selectProjectWikiPage(project.id, nextPage.slug);
                      }}
                    >
                      <span className="cb-wiki-pager-label">
                        <span>{t('wikiNextPage')}</span>
                        <ArrowRight size={14} aria-hidden="true" />
                      </span>
                      <span className="cb-wiki-pager-title">
                        {nextPage.title}
                      </span>
                    </ClickableTile>
                  )}
                </Column>
              </Grid>
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
